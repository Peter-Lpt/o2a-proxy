//! 顶层设置块解析：统计、重试与统一入口（`entry`）的缺省与非法值回退。

use crate::model::{coerce_int, truthy, Service};
use serde_json::Value;
use std::path::PathBuf;

/// 统计设置（显式解析，环境变量优先于 config 顶层字段）。
#[derive(Debug, Clone, PartialEq)]
pub struct StatsSettings {
    pub enabled: bool,
    pub dir: PathBuf,
    pub retention_days: i64,
}

/// 从 config 顶层字段 + 环境变量解析统计设置（env 已设置时优先，等价 setdefault 语义）。
pub fn resolve_stats_settings(config: &Value) -> StatsSettings {
    let enabled = crate::paths::env_value("CACHE_STATS_ENABLED")
        .map(|v| matches!(v.to_lowercase().as_str(), "true" | "1" | "yes"))
        .unwrap_or_else(|| {
            config
                .get("cache_stats_enabled")
                .map(truthy)
                .unwrap_or(true)
        });
    let dir = crate::paths::env_value("CACHE_STATS_DIR")
        .map(PathBuf::from)
        .or_else(|| {
            config
                .get("cache_stats_dir")
                .and_then(Value::as_str)
                .map(|s| {
                    if s.is_empty() {
                        PathBuf::from("data/cache_stats")
                    } else {
                        PathBuf::from(s)
                    }
                })
        })
        .unwrap_or_else(|| PathBuf::from("data/cache_stats"));
    let retention_days = crate::paths::env_value("CACHE_STATS_RETENTION_DAYS")
        .and_then(|v| v.parse::<i64>().ok())
        .or_else(|| {
            config
                .get("cache_stats_retention_days")
                .map(|v| coerce_int(v, 30))
        })
        .unwrap_or(30);
    StatsSettings {
        enabled,
        dir,
        retention_days,
    }
}

/// 顶层可选 `retry` 块(引擎侧自动重试配置;缺省全部默认且 `enabled=false` = 保持透传语义)。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RetrySettings {
    /// 是否启用引擎侧自动重试(缺省 false:下游 CLI 自带退避,代理不改语义)。
    pub enabled: bool,
    /// 最大重试次数(初始请求外的追加次数;0 = 不限制)。
    pub max_attempts: usize,
    /// 指数退避基数(ms)。
    pub base_ms: u64,
    /// 单次等待上限(ms);小于 base_ms 时回退为 base_ms。
    pub max_ms: u64,
}

impl Default for RetrySettings {
    fn default() -> Self {
        Self {
            enabled: false,
            max_attempts: 5,
            base_ms: 1000,
            max_ms: 30000,
        }
    }
}

/// 解析顶层 `retry` 块;字段非法(类型错/越界)一律警告 + 回退默认,对齐本项目「非法字段回退默认」风格。
/// 缺省整体关闭,不改变现有透传行为。
pub fn resolve_retry_settings(config: &Value) -> RetrySettings {
    let Some(obj) = config.get("retry").and_then(Value::as_object) else {
        return RetrySettings::default();
    };

    let enabled = match obj.get("enabled") {
        Some(v) => v.as_bool().unwrap_or_else(|| {
            tracing::warn!("[config] retry.enabled 非法，回退默认 false");
            false
        }),
        None => false,
    };
    let max_attempts = match obj.get("max_attempts") {
        Some(v) => v
            .as_u64()
            .and_then(|n| usize::try_from(n).ok())
            .unwrap_or_else(|| {
                tracing::warn!("[config] retry.max_attempts 非法，回退默认 5");
                5
            }),
        None => 5,
    };
    let base_ms = match obj.get("base_ms") {
        Some(v) => v.as_u64().filter(|&n| n > 0).unwrap_or_else(|| {
            tracing::warn!("[config] retry.base_ms 非法，回退默认 1000");
            1000
        }),
        None => 1000,
    };
    let max_ms = match obj.get("max_ms") {
        Some(v) => v.as_u64().filter(|&n| n > 0).unwrap_or_else(|| {
            tracing::warn!("[config] retry.max_ms 非法，回退默认 30000");
            30000
        }),
        None => 30000,
    };
    if max_ms < base_ms {
        tracing::warn!("[config] retry.max_ms({max_ms}) < base_ms({base_ms})，回退 max_ms=base_ms");
        RetrySettings {
            enabled,
            max_attempts,
            base_ms,
            max_ms: base_ms,
        }
    } else {
        RetrySettings {
            enabled,
            max_attempts,
            base_ms,
            max_ms,
        }
    }
}

/// 统一入口缺省监听端口（handover §0：http://127.0.0.1:11010）。
pub const DEFAULT_ENTRY_PORT: u16 = 11010;

/// 统一入口（聚合）作为一条服务参与装载时的稳定 id：
/// 顶层 `entry` 块没有自己的 id，固定值保证改名/重启后统计与热重载仍能对上。
pub const ENTRY_SERVICE_ID: &str = "svc-entry";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EntrySettings {
    /// 入口监听端口（缺省 11010）。
    pub port: u16,
    /// 入口接入凭证；非空时作为唯一凭证，空 = 沿用各服务 auth_token 集合。
    pub auth_token: String,
    /// 重名提供方指定：对外名 → 服务 id 或显示名；提供方占用裸名，其余加前缀。
    pub providers: Vec<(String, String)>,
    /// 参与聚合的账号（账号 id 或显示名）；空 = 全部账号（与引擎 --entry-accounts 同语义）。
    pub accounts: Vec<String>,
    /// 聚合模型白名单（对外名）；空 = 不限制。非空时 /v1/models 与模型名路由都只认它。
    pub models: Vec<String>,
    /// 聚合主模型（对外名）；override_model 开时所有请求钉到它，关时只兜底空模型名。
    pub model: String,
    /// 覆盖客户端模型：true = 忽略客户端模型名、一律按主模型路由（缺省 false = 按名路由）。
    pub override_model: bool,
}

/// 字符串数组字段：逐项 trim、丢空、去重保序；缺失或非数组 = 空。
pub(super) fn string_list(v: Option<&Value>) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    if let Some(list) = v.and_then(Value::as_array) {
        for item in list {
            let s = item.as_str().unwrap_or("").trim().to_string();
            if !s.is_empty() && !out.contains(&s) {
                out.push(s);
            }
        }
    }
    out
}

impl Default for EntrySettings {
    fn default() -> Self {
        Self {
            port: DEFAULT_ENTRY_PORT,
            auth_token: String::new(),
            providers: Vec::new(),
            accounts: Vec::new(),
            models: Vec::new(),
            model: String::new(),
            override_model: false,
        }
    }
}

impl EntrySettings {
    /// 由入口服务（`kind: "entry"`）反推入口设置：服务是唯一事实来源，
    /// 顶层 `entry` 块只在加载期被编译成这条服务。
    pub fn from_service(svc: &Service) -> Self {
        Self {
            port: u16::try_from(svc.port)
                .ok()
                .filter(|p| *p > 0)
                .unwrap_or(DEFAULT_ENTRY_PORT),
            auth_token: svc.auth_token.clone(),
            providers: svc.providers.clone(),
            accounts: svc.members.clone(),
            models: svc.models.clone(),
            model: svc.model.clone(),
            override_model: svc.override_model,
        }
    }
}

/// 从 config 顶层 `entry` 块解析统一入口设置（缺省全部默认）。
pub fn resolve_entry_settings(config: &Value) -> EntrySettings {
    let Some(obj) = config.get("entry").and_then(Value::as_object) else {
        return EntrySettings::default();
    };
    let port = match obj.get("port") {
        Some(v) => v
            .as_u64()
            .and_then(|n| u16::try_from(n).ok())
            .filter(|&n| n > 0)
            .unwrap_or_else(|| {
                tracing::warn!("[config] entry.port 非法，回退默认 {DEFAULT_ENTRY_PORT}");
                DEFAULT_ENTRY_PORT
            }),
        None => DEFAULT_ENTRY_PORT,
    };
    let auth_token = obj
        .get("auth_token")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_string();
    let mut providers: Vec<(String, String)> = Vec::new();
    if let Some(map) = obj.get("providers").and_then(Value::as_object) {
        for (k, v) in map {
            let target = v.as_str().unwrap_or("").trim().to_string();
            let name = k.trim().to_string();
            if name.is_empty() || target.is_empty() {
                continue;
            }
            providers.push((name, target));
        }
    }
    EntrySettings {
        port,
        auth_token,
        providers,
        accounts: string_list(obj.get("accounts")),
        models: string_list(obj.get("models")),
        model: obj
            .get("model")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_string(),
        // 只认 JSON 布尔（不走服务层的 truthy：字符串 "false" 会被当成真）；非布尔 = false
        override_model: obj
            .get("override_model")
            .and_then(Value::as_bool)
            .unwrap_or(false),
    }
}
