//! auth.json / config.json 加载、旧结构迁移、service_ids 惰性写回。

use std::collections::HashMap;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use serde_json::{Map, Value};

use crate::model::{
    coerce_int, entry_placeholder_account, normalize_pricing_value, truthy, Account,
    AccountDefaults, ClientKind, ModelPolicy, ModelsMap, OpenaiApi, PricingMode, Service,
    ServiceKind, ThinkingMode, UpstreamApi,
};
use crate::paths::{normalize_openai_url, resolve_auth_path, resolve_config_path};

/// 生成稳定服务 id：svc-<8 位十六进制随机>（对齐 `new_service_id`）。
pub fn new_service_id() -> String {
    use rand::Rng;
    let n: u32 = rand::thread_rng().gen();
    format!("svc-{:08x}", n)
}

/// 账号级转发默认值：输出上限、1M 上下文标记、思考参数与计价声明。
///
/// 缺失即"未声明"（由消费方按端点/额度来源推断），类型非法只告警不猜测。
pub fn parse_account_defaults(a: &Value, label: &str) -> AccountDefaults {
    let max_tokens = a.get("max_tokens").and_then(|v| match v {
        Value::Number(n) => n.as_i64(),
        Value::String(s) => s.trim().parse::<i64>().ok(),
        _ => None,
    });
    if let Some(mt) = max_tokens {
        if mt <= 0 {
            tracing::warn!("[config] 账号 {label} 的 max_tokens 非法（{mt}），按未声明处理");
        }
    }
    let context_1m = a.get("context_1m").map(truthy).unwrap_or(false);
    let thinking_mode = parse_optional_thinking_mode(a.get("thinking_mode"), label);
    let pricing_raw = match a.get("pricing") {
        Some(v @ Value::Object(_)) => {
            normalize_pricing_value(v); // 校验（非法 mode 回退 token）
            Some(v.clone())
        }
        Some(v @ Value::String(ref raw)) if raw.trim().is_empty() || raw.trim() == "none" => {
            Some(v.clone())
        }
        Some(other) => {
            tracing::warn!(
                "[config] 账号 {label} 的 pricing '{}' 非法，忽略（仅支持 none / 对象形式）",
                other
            );
            None
        }
        None => None,
    };
    AccountDefaults {
        max_tokens: max_tokens.filter(|mt| *mt > 0),
        context_1m,
        thinking_mode,
        pricing_raw,
    }
}

/// `services[].enabled` / `entry.enabled` 的统一解析（引擎与桌面端必须同口径）。
///
/// - 缺失 / null → 默认启用（老配置一字不变）
/// - 布尔 → 原值
/// - 字符串 → 仅 `"false"`（大小写/空白不敏感）视为停用，其余字符串视为启用
/// - 其它类型（数字/数组/对象）→ 默认启用并告警
///
/// 这条规则过去只在引擎侧生效（`load.rs`），桌面端用 `as_bool().unwrap_or(true)`，
/// 于是字符串 `"false"` 在引擎=不加载、桌面=启用 → 桌面 spawn 后引擎
/// `select_services` 为空直接退出 1。两端现在共用本函数。
pub fn parse_service_enabled(v: Option<&Value>) -> bool {
    match v {
        None | Some(Value::Null) => true,
        Some(Value::Bool(b)) => *b,
        Some(Value::String(s)) => {
            let t = s.trim();
            !t.eq_ignore_ascii_case("false")
        }
        Some(_) => {
            tracing::warn!("[config] enabled 非法类型，回退默认 true");
            true
        }
    }
}

/// 从 auth.json 读取账号密钥（对齐 `load_auth`）。
///
/// 格式（键可为账号 id 或 name，兼容 dict {"type","key"} 与纯字符串两形态）；
/// `_` 前缀元键（如 _readme）跳过。文件不存在或解析失败返回空 map。
pub fn load_auth_from(path: &Path) -> HashMap<String, String> {
    let raw = match fs::read_to_string(path) {
        Ok(s) => s,
        Err(_) => return HashMap::new(),
    };
    let data: Value = match serde_json::from_str(&raw) {
        Ok(v) => v,
        Err(_) => return HashMap::new(),
    };
    let mut out = HashMap::new();
    if let Value::Object(obj) = data {
        for (k, v) in obj {
            if k.starts_with('_') {
                continue;
            }
            match v {
                Value::Object(inner) => {
                    let key = inner.get("key").and_then(Value::as_str).unwrap_or("");
                    out.insert(k, key.to_string());
                }
                Value::String(s) => {
                    out.insert(k, s);
                }
                _ => {}
            }
        }
    }
    out
}

/// 解析账号 api_key：auth.json 优先（按 id，再按 name），回退配置内嵌（对齐 `_resolve_api_key`）。
pub fn resolve_api_key(
    auth: &HashMap<String, String>,
    acc_id: &str,
    acc_name: &str,
    embedded: &str,
) -> String {
    if !acc_id.is_empty() {
        if let Some(k) = auth.get(acc_id) {
            if !k.is_empty() {
                return k.clone();
            }
        }
    }
    if !acc_name.is_empty() {
        if let Some(k) = auth.get(acc_name) {
            if !k.is_empty() {
                return k.clone();
            }
        }
    }
    embedded.to_string()
}

fn service_id_registry_path(config_path: &Path) -> PathBuf {
    config_path
        .parent()
        .unwrap_or(Path::new("."))
        .join("service_ids.json")
}

fn load_service_id_registry(config_path: &Path) -> Map<String, Value> {
    let raw = match fs::read_to_string(service_id_registry_path(config_path)) {
        Ok(s) => s,
        Err(_) => return Map::new(),
    };
    match serde_json::from_str::<Value>(&raw) {
        Ok(Value::Object(m)) => m,
        _ => Map::new(),
    }
}

fn save_service_id_registry(config_path: &Path, reg: &Map<String, Value>) {
    // 写回格式：两空格缩进、非 ASCII 原样输出（不转义）
    if let Ok(s) = serde_json::to_string_pretty(&Value::Object(reg.clone())) {
        atomic_write_json(&service_id_registry_path(config_path), &s);
    }
}

/// 原子写 JSON：同目录临时文件 → `sync_all` → 备份 `.bak` → `rename`。
///
/// 这两个文件都经不起"写了一半"：`service_ids.json` 是「显示名 → 稳定 id」的唯一找回
/// 依据（损坏后服务会重新生成 id、历史统计归属永久失联，桌面端还会因此拒绝保存配置），
/// `config.json` 更是唯一事实来源。截断式的 `File::create` + `write_all` 在进程于写窗口
/// 内被 kill 时会留下半个 JSON，所以统一走临时文件 + 原子替换。
///
/// 备份与替换失败都只尽力而为：调用方是加载期的惰性写回，不能让它阻塞启动。
/// 返回是否真的完成了替换。
fn atomic_write_json(path: &Path, content: &str) -> bool {
    /// 同进程内的序号：避免并发写回时互相踩掉对方的临时文件
    /// （桌面端同目录也有同名临时文件，所以文件名里带 pid）。
    static SEQ: AtomicU64 = AtomicU64::new(0);
    let dir = path.parent().unwrap_or(Path::new("."));
    let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("o2a");
    let tmp = dir.join(format!(
        ".{name}.{}.{}.tmp",
        std::process::id(),
        SEQ.fetch_add(1, Ordering::Relaxed)
    ));
    let staged = (|| -> std::io::Result<()> {
        let mut f = fs::File::create(&tmp)?;
        f.write_all(content.as_bytes())?;
        f.sync_all()
    })();
    if staged.is_err() {
        let _ = fs::remove_file(&tmp);
        return false;
    }
    // 备份取的是"替换前的旧内容"
    if let Ok(raw) = fs::read_to_string(path) {
        let _ = fs::write(path.with_extension("json.bak"), raw);
    }
    if fs::rename(&tmp, path).is_err() {
        let _ = fs::remove_file(&tmp);
        return false;
    }
    true
}

/// 惰性写回：为缺失 id 的服务生成稳定 id 并写回 config.json（对齐 `_ensure_service_ids`）。
///
/// 生成前优先按显示名从登记表（service_ids.json）找回历史 id；写回前备份 config.json.bak。
/// 仅在解析成功且确有缺失（含重复 id）时写一次。
pub fn ensure_service_ids(config_path: &Path, config: &mut Value) {
    let Some(services) = config.get_mut("services").and_then(Value::as_array_mut) else {
        return;
    };
    let mut seen = std::collections::HashSet::new();
    let mut missing = false;
    for svc in services.iter_mut() {
        let Some(obj) = svc.as_object_mut() else {
            continue;
        };
        let sid = obj
            .get("id")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_string();
        if sid.is_empty() {
            missing = true;
        } else if !seen.insert(sid) {
            missing = true; // 重复 id：保留首个，后续重新生成
        }
    }
    if !missing {
        return;
    }

    let mut reg = load_service_id_registry(config_path);
    let mut reg_changed = false;
    let mut assigned = std::collections::HashSet::new();
    for svc in services.iter_mut() {
        let Some(obj) = svc.as_object_mut() else {
            continue;
        };
        let comment = obj
            .get("comment")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let sid = obj
            .get("id")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_string();
        if !sid.is_empty() && assigned.insert(sid.clone()) {
            continue;
        }
        // 缺失或重复：优先按显示名从登记表找回同一 id，找不到才重新生成
        let mut new_sid = String::new();
        if !comment.is_empty() {
            if let Some(reg_id) = reg.get(&comment).and_then(Value::as_str) {
                if !reg_id.is_empty() && assigned.insert(reg_id.to_string()) {
                    new_sid = reg_id.to_string();
                }
            }
        }
        if new_sid.is_empty() {
            loop {
                let candidate = new_service_id();
                if assigned.insert(candidate.clone()) {
                    new_sid = candidate;
                    break;
                }
            }
        }
        obj.insert("id".to_string(), Value::String(new_sid.clone()));
        if !comment.is_empty() {
            let reg_same = reg.get(&comment).and_then(Value::as_str) == Some(new_sid.as_str());
            if !reg_same {
                reg.insert(comment, Value::String(new_sid));
                reg_changed = true;
            }
        }
    }
    if reg_changed {
        save_service_id_registry(config_path, &reg);
    }

    // 原子写回（2 空格缩进、非 ASCII 不转义；`.bak` 备份由 atomic_write_json 一并做）
    if let Ok(pretty) = serde_json::to_string_pretty(config) {
        if atomic_write_json(config_path, &pretty) {
            tracing::info!(
                "[config] 已为缺失 id 的服务生成稳定 id 并写回 config.json（备份: {}）",
                config_path.with_extension("json.bak").display()
            );
        }
    }
}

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
fn string_list(v: Option<&Value>) -> Vec<String> {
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

/// 解析入口协议声明（对齐 `_OPENAI_API_VALUES` 校验）。
pub fn parse_openai_api(s: &str, svc_name: &str) -> Option<OpenaiApi> {
    match s {
        "" => None,
        "anthropic-messages" => Some(OpenaiApi::AnthropicMessages),
        "openai-completions" => Some(OpenaiApi::OpenaiCompletions),
        "openai-responses" => Some(OpenaiApi::OpenaiResponses),
        _ => {
            tracing::warn!(
                "[config] 服务 {} 的 api '{}' 不是已知协议，回退 auto",
                svc_name,
                s
            );
            None
        }
    }
}

/// 解析 config 的 `accounts` 数组（保留配置顺序；id/name 缺省回退；api_key 经 auth.json 解析）。
///
/// 与 `load_config_at` 的账号解析同一实现：入口聚合按账号装载（账号直达）时走这里。
pub fn parse_accounts(config: &Value, auth: &HashMap<String, String>) -> Vec<Account> {
    let Some(raw) = config.get("accounts").and_then(Value::as_array) else {
        return Vec::new();
    };
    raw.iter()
        .enumerate()
        .map(|(i, a)| {
            let id = a
                .get("id")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .map(|s| s.to_string())
                .unwrap_or_else(|| format!("acc-{}", i + 1));
            let name = a
                .get("name")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .map(|s| s.to_string())
                .unwrap_or_else(|| {
                    a.get("id")
                        .and_then(Value::as_str)
                        .filter(|s| !s.is_empty())
                        .map(|s| s.to_string())
                        .unwrap_or_else(|| format!("账号{}", i + 1))
                });
            let embedded = a.get("api_key").and_then(Value::as_str).unwrap_or("");
            let name_for_warn = name.clone();
            Account {
                api_key: resolve_api_key(auth, &id, &name, embedded),
                openai_url: normalize_openai_url(
                    a.get("openai_url").and_then(Value::as_str).unwrap_or(""),
                ),
                anthropic_url: a
                    .get("anthropic_url")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .trim()
                    .to_string(),
                api: a
                    .get("api")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .trim()
                    .to_string(),
                quota_source: a
                    .get("quota_source")
                    .and_then(Value::as_str)
                    .unwrap_or("auto")
                    .trim()
                    .to_string(),
                quota: a.get("quota").and_then(Value::as_object).cloned(),
                defaults: parse_account_defaults(a, &name_for_warn),
                id,
                name,
            }
        })
        .collect()
}

/// 读取配置里的账号列表（含 auth.json 密钥解析），按配置顺序返回。
pub fn load_accounts_at(config_path: &Path) -> Vec<Account> {
    let raw = fs::read_to_string(config_path).unwrap_or_default();
    let config: Value = serde_json::from_str(&raw).unwrap_or(Value::Object(Map::new()));
    let auth = load_auth_from(&resolve_auth_path(config_path));
    parse_accounts(&config, &auth)
}

/// 账号级 thinking_mode：只把合法取值当"已声明"；空串/非法值/null 一律视为未声明
/// （与 `max_tokens`、`pricing` 的处理一致，便于消费端用 `is_some()` 判断声明与否）。
fn parse_optional_thinking_mode(v: Option<&Value>, label: &str) -> Option<ThinkingMode> {
    let v = v.filter(|v| !v.is_null())?;
    let raw = match v {
        Value::String(s) => s.trim().to_string(),
        other => other.to_string(),
    };
    match raw.as_str() {
        // 取值判定与映射都走服务层同一套解析（大小写敏感，与服务级一致）
        "auto" | "passthrough" | "effort" | "enable_thinking" | "none" => {
            Some(parse_thinking_mode(Some(&Value::String(raw)), label))
        }
        _ => {
            tracing::warn!("[config] 账号 {label} 的 thinking_mode '{raw}' 非法，按未声明处理");
            None
        }
    }
}

fn parse_thinking_mode(v: Option<&Value>, svc_name: &str) -> ThinkingMode {
    let raw = v
        .map(|x| match x {
            Value::String(s) => s.clone(),
            other => other.to_string(),
        })
        .unwrap_or_else(|| "auto".to_string());
    let raw = if raw.is_empty() {
        "auto".to_string()
    } else {
        raw
    };
    match raw.as_str() {
        "auto" => ThinkingMode::Auto,
        "passthrough" => ThinkingMode::Passthrough,
        "effort" => ThinkingMode::Effort,
        "enable_thinking" => ThinkingMode::EnableThinking,
        "none" => ThinkingMode::None,
        _ => {
            tracing::warn!(
                "[config] 服务 {} 的 thinking_mode '{}' 非法，回退 auto",
                svc_name,
                raw
            );
            ThinkingMode::Auto
        }
    }
}

/// 从指定路径加载服务列表（对齐 `load_config` 主体；路径解析差异见 crate 文档）。
///
/// 行为要点：
/// - config.json 不存在/解析失败 → 空服务列表；仅配 DASHSCOPE_API_KEY 时回退单服务
/// - 旧结构（services 内嵌 openai_base_url/key）与账号引用缺失 → 自动迁移生成账号
/// - 字段非法一律警告 + 回退默认；services[].mode 非法 → 该服务整体跳过
/// - 有写盘副作用：缺失的服务 id 会被补全并写回 config.json / service_ids.json
pub fn load_config_at(config_path: &Path) -> Vec<Service> {
    load_config_at_inner(config_path, true)
}

/// 只读版本：解析规则与 [`load_config_at`] 完全一致，但**不触发 service_ids 惰性写回**。
///
/// 读取端不得有写盘副作用——桌面端每次统计查询都会读一遍配置，用 [`load_config_at`]
/// 会让一次"看统计"顺带改写用户的 config.json。写回只发生在引擎启动与桌面端保存配置
/// 这两条显式路径上。
pub fn load_config_readonly_at(config_path: &Path) -> Vec<Service> {
    load_config_at_inner(config_path, false)
}

fn load_config_at_inner(config_path: &Path, writeback: bool) -> Vec<Service> {
    let mut services: Vec<Service> = Vec::new();

    let raw = fs::read_to_string(config_path).unwrap_or_default();
    let mut config: Value = serde_json::from_str(&raw).unwrap_or(Value::Object(Map::new()));

    if config.as_object().map(|o| !o.is_empty()).unwrap_or(false) {
        if writeback {
            ensure_service_ids(config_path, &mut config);
        }

        let services_raw = config
            .get("services")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        let auth = load_auth_from(&resolve_auth_path(config_path));
        let top_auth_token = config
            .get("auth_token")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_string();

        // 账号解析（提取为 parse_accounts，供入口按账号装载复用）
        let mut accounts: HashMap<String, Account> = HashMap::new();
        for acc in parse_accounts(&config, &auth) {
            accounts.insert(acc.id.clone(), acc);
        }

        let mode_to_client = |mode: &str| match mode {
            "claude" | "direct" => "anthropic",
            "codex" => "openai",
            _ => "auto",
        };

        for (i, svc_raw) in services_raw.iter().enumerate() {
            // mode 字段：仅作旧结构 client 推导与非法跳过判定
            let mode_str = svc_raw
                .get("mode")
                .and_then(Value::as_str)
                .unwrap_or("claude");
            if !matches!(mode_str, "claude" | "codex" | "direct" | "auto") {
                continue; // 未知模式跳过
            }
            let Some(svc) = svc_raw.as_object() else {
                continue;
            };
            let svc_name_for_warn = svc
                .get("comment")
                .and_then(Value::as_str)
                .unwrap_or("（未命名）")
                .to_string();
            // 服务种类：`kind: "entry"` = 统一入口（聚合），其余为普通上游服务。
            let kind = ServiceKind::parse(svc.get("kind").and_then(Value::as_str));

            let acc_id = svc.get("account").and_then(Value::as_str).unwrap_or("");
            let account = match accounts.get(acc_id) {
                // 入口不引用账号：凭证来自参与账号，占位账号只为与普通服务共用同一个结构。
                _ if kind.is_entry() => entry_placeholder_account(&svc_name_for_warn),
                Some(a) => a.clone(),
                None => {
                    // 自动迁移：旧格式（services 内嵌 url/key）或引用缺失时按服务生成账号
                    let id = format!("acc-{}", i + 1);
                    let name = svc
                        .get("comment")
                        .and_then(Value::as_str)
                        .filter(|s| !s.is_empty())
                        .map(|s| s.to_string())
                        .unwrap_or_else(|| format!("账号{}", i + 1));
                    let embedded = svc
                        .get("openai_api_key")
                        .and_then(Value::as_str)
                        .unwrap_or("");
                    let acc = Account {
                        api_key: resolve_api_key(&auth, &id, &name, embedded),
                        openai_url: normalize_openai_url(
                            svc.get("openai_base_url")
                                .and_then(Value::as_str)
                                .unwrap_or(""),
                        ),
                        anthropic_url: svc
                            .get("anthropic_base_url")
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .to_string(),
                        api: svc
                            .get("api")
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .to_string(),
                        quota_source: "auto".to_string(),
                        quota: None,
                        defaults: Default::default(),
                        id: id.clone(),
                        name,
                    };
                    accounts.insert(id, acc.clone());
                    acc
                }
            };

            // 入口协议：服务级 api 优先，回退账号级 api
            let svc_api = svc.get("api").and_then(Value::as_str).unwrap_or("").trim();
            let api_str = if !svc_api.is_empty() {
                svc_api
            } else {
                account.api.trim()
            };
            let api = parse_openai_api(api_str, &svc_name_for_warn);

            let upstream_api = match svc
                .get("upstream_api")
                .and_then(Value::as_str)
                .unwrap_or("openai-completions")
            {
                "openai-responses" => UpstreamApi::OpenaiResponses,
                "openai-completions" => UpstreamApi::OpenaiCompletions,
                other => {
                    tracing::warn!(
                        "[config] 服务 {} 的 upstream_api '{}' 非法，回退 openai-completions",
                        svc_name_for_warn,
                        other
                    );
                    UpstreamApi::OpenaiCompletions
                }
            };

            let thinking_mode = parse_thinking_mode(svc.get("thinking_mode"), &svc_name_for_warn);

            let client_raw = svc
                .get("client")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| mode_to_client(mode_str));
            let client = match client_raw {
                "anthropic" => ClientKind::Anthropic,
                "openai" => ClientKind::Openai,
                _ => ClientKind::Auto,
            };

            // pricing：对象形式校验后原样保留；字符串仅 "" / "none" 合法
            let pricing_raw = svc
                .get("pricing")
                .cloned()
                .unwrap_or(Value::String(String::new()));
            match &pricing_raw {
                Value::Object(_) => {
                    normalize_pricing_value(&pricing_raw); // 校验（非法 mode 回退 token）
                }
                Value::String(s) if s.trim().is_empty() || s.trim() == "none" => {}
                Value::Null => {}
                Value::String(s) => {
                    tracing::warn!(
                        "[config] 服务 {} 的 pricing '{}' 非法，忽略（仅支持 none / 对象形式）",
                        svc_name_for_warn,
                        s
                    );
                }
                _ => {}
            }
            let (pricing_mode, pricing_extra) = normalize_pricing_value(&pricing_raw);

            let auth_token = svc
                .get("auth_token")
                .map(|v| match v {
                    Value::String(s) => s.trim().to_string(),
                    Value::Null => String::new(),
                    other => other.to_string().trim().to_string(),
                })
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| top_auth_token.clone());

            let model_policy = match svc
                .get("model_policy")
                .and_then(Value::as_str)
                .unwrap_or("clamp")
            {
                "reject" => ModelPolicy::Reject,
                "passthrough" => ModelPolicy::Passthrough,
                "clamp" => ModelPolicy::Clamp,
                other => {
                    tracing::warn!(
                        "[config] 服务 {} 的 model_policy '{}' 非法，回退 clamp",
                        svc_name_for_warn,
                        other
                    );
                    ModelPolicy::Clamp
                }
            };

            let context_1m = svc.get("context_1m").map(truthy).unwrap_or(false);
            let max_tokens = svc
                .get("max_tokens")
                .map(|v| coerce_int(v, if context_1m { 1_000_000 } else { 4096 }))
                .unwrap_or(if context_1m { 1_000_000 } else { 4096 });

            let models = svc
                .get("models")
                .and_then(Value::as_array)
                .map(|arr| {
                    arr.iter()
                        .map(value_to_string)
                        .filter(|s| !s.trim().is_empty())
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default();
            let models_map = svc
                .get("models_map")
                .and_then(Value::as_object)
                .map(|obj| {
                    obj.iter()
                        .filter(|(_, v)| !value_to_string(v).trim().is_empty())
                        .map(|(k, v)| (k.clone(), value_to_string(v)))
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default();

            // 入口（聚合）专属：参与账号与跨账号重名收窄。
            let members = svc
                .get("members")
                .and_then(Value::as_array)
                .map(|arr| {
                    arr.iter()
                        .map(value_to_string)
                        .filter(|s| !s.trim().is_empty())
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default();
            let providers = svc
                .get("providers")
                .and_then(Value::as_object)
                .map(|obj| {
                    obj.iter()
                        .filter(|(_, v)| !value_to_string(v).trim().is_empty())
                        .map(|(k, v)| (k.clone(), value_to_string(v)))
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default();

            let name = svc
                .get("comment")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .map(|s| s.to_string())
                .unwrap_or_else(|| {
                    svc.get("model")
                        .and_then(Value::as_str)
                        .filter(|s| !s.is_empty())
                        .map(|s| s.to_string())
                        .unwrap_or_else(|| mode_str.to_string())
                });

            services.push(Service {
                id: {
                    let raw = svc.get("id").and_then(Value::as_str).unwrap_or("").trim();
                    if !raw.is_empty() {
                        raw.to_string()
                    } else if kind.is_entry() {
                        ENTRY_SERVICE_ID.to_string()
                    } else {
                        String::new()
                    }
                },
                kind,
                members,
                providers,
                enabled: parse_service_enabled(svc.get("enabled")),
                autostart: svc
                    .get("autostart")
                    .map(|v| v == &Value::Bool(true) || v == &Value::String("true".to_string()))
                    .unwrap_or(false),
                models,
                models_map: ModelsMap(models_map),
                model_policy,
                name,
                port: svc
                    .get("listen_address")
                    .map(|v| {
                        coerce_int(
                            v,
                            if kind.is_entry() {
                                DEFAULT_ENTRY_PORT as i64
                            } else {
                                8317
                            },
                        )
                    })
                    .unwrap_or(if kind.is_entry() {
                        DEFAULT_ENTRY_PORT as i64
                    } else {
                        8317
                    }),
                host: svc
                    .get("listen_host")
                    .and_then(Value::as_str)
                    .unwrap_or("127.0.0.1")
                    .to_string(),
                model: svc
                    .get("model")
                    .and_then(Value::as_str)
                    .unwrap_or(if kind.is_entry() { "" } else { "qwen-plus" })
                    .to_string(),
                override_model: svc
                    .get("override_model")
                    .map(truthy)
                    .unwrap_or(!kind.is_entry()),
                max_tokens,
                api,
                upstream_api,
                thinking_mode,
                pricing_mode,
                pricing_extra,
                pricing_raw,
                auth_token,
                account,
                client,
                mode_override: None,
                extra_upstream_headers: Vec::new(),
            });
        }
    }

    if services.is_empty() {
        // 回退：环境变量配置（单服务）
        let api_key = crate::paths::env_value("DASHSCOPE_API_KEY").unwrap_or_default();
        if !api_key.is_empty() {
            let target = crate::paths::env_value("DASHSCOPE_URL").unwrap_or_else(|| {
                "https://dashscope.aliyuncs.com/compatible-mode/v1/chat/completions".to_string()
            });
            let host =
                crate::paths::env_value("PROXY_HOST").unwrap_or_else(|| "127.0.0.1".to_string());
            let port = crate::paths::env_value("PROXY_PORT")
                .and_then(|v| v.parse::<i64>().ok())
                .unwrap_or(8317);
            let model =
                crate::paths::env_value("PROXY_MODEL").unwrap_or_else(|| "qwen-plus".to_string());
            let max_tokens = crate::paths::env_value("PROXY_MAX_TOKENS")
                .and_then(|v| v.parse::<i64>().ok())
                .unwrap_or(4096);
            services.push(Service {
                id: new_service_id(),
                name: "default".to_string(),
                account: Account {
                    id: "acc-env".to_string(),
                    name: "环境变量账号".to_string(),
                    api_key,
                    openai_url: normalize_openai_url(&target),
                    anthropic_url: String::new(),
                    api: String::new(),
                    quota_source: "auto".to_string(),
                    quota: None,
                    defaults: Default::default(),
                },
                client: ClientKind::Auto,
                host,
                port,
                model,
                override_model: true,
                max_tokens,
                api: None,
                upstream_api: UpstreamApi::OpenaiCompletions,
                thinking_mode: ThinkingMode::Auto,
                pricing_mode: PricingMode::Token,
                pricing_extra: None,
                pricing_raw: Value::String(String::new()),
                auth_token: String::new(),
                enabled: true,
                autostart: false,
                models: Vec::new(),
                models_map: ModelsMap::default(),
                model_policy: ModelPolicy::Clamp,
                mode_override: None,
                extra_upstream_headers: Vec::new(),
                kind: ServiceKind::Upstream,
                members: Vec::new(),
                providers: Vec::new(),
            });
        }
    }

    // 顶层 `entry` 块 → 一条 kind=entry 的服务：老配置零改动即可让入口走服务装载路径。
    // `services[]` 里已经有入口时以它为准，不重复合成。
    if !services.iter().any(|s| s.is_entry()) {
        if let Some(entry_svc) = entry_service_from_block(&config) {
            services.push(entry_svc);
        }
    }
    services
}

/// 从顶层 `entry` 块合成入口服务（旧格式兼容入口）。
///
/// 字段映射与 [`resolve_entry_settings`] 同口径：
/// `accounts`→members、`listen`→autostart、`enabled` 缺省 false（与桌面端 `entry_enabled` 一致）。
pub fn entry_service_from_block(config: &Value) -> Option<Service> {
    let e = config.get("entry")?.as_object()?;
    let name = e
        .get("comment")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("聚合")
        .to_string();
    let port = e
        .get("port")
        .map(|v| coerce_int(v, DEFAULT_ENTRY_PORT as i64))
        .filter(|p| *p > 0 && u16::try_from(*p).is_ok())
        .unwrap_or(DEFAULT_ENTRY_PORT as i64);
    // 入口缺省不启动（与桌面端 entry_enabled 同口径）；`listen` = 随应用自动监听。
    let enabled = e.get("enabled").and_then(Value::as_bool).unwrap_or(false);
    let autostart = e.get("listen").and_then(Value::as_bool).unwrap_or(true);
    let auth_token = e
        .get("auth_token")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_string();
    let members = string_list(e.get("accounts"));
    let models = string_list(e.get("models"));
    let model = e
        .get("model")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_string();
    let override_model = e
        .get("override_model")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let providers: Vec<(String, String)> = e
        .get("providers")
        .and_then(Value::as_object)
        .map(|obj| {
            obj.iter()
                .map(|(k, v)| (k.trim().to_string(), value_to_string(v).trim().to_string()))
                .filter(|(k, v)| !k.is_empty() && !v.is_empty())
                .collect()
        })
        .unwrap_or_default();

    Some(Service {
        id: ENTRY_SERVICE_ID.to_string(),
        name: name.clone(),
        kind: ServiceKind::Entry,
        account: entry_placeholder_account(&name),
        client: ClientKind::Auto,
        host: "127.0.0.1".to_string(),
        port,
        model,
        override_model,
        max_tokens: 4096,
        api: None,
        upstream_api: UpstreamApi::OpenaiCompletions,
        thinking_mode: ThinkingMode::Auto,
        pricing_mode: PricingMode::Token,
        pricing_extra: None,
        pricing_raw: Value::String(String::new()),
        auth_token,
        enabled,
        autostart,
        models,
        models_map: ModelsMap::default(),
        model_policy: ModelPolicy::Clamp,
        mode_override: None,
        extra_upstream_headers: Vec::new(),
        members,
        providers,
    })
}

fn value_to_string(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        other => other.to_string(),
    }
}

/// 生产入口：按 O2A_CONFIG（缺省 cwd/config.json）加载。
pub fn load_config() -> Vec<Service> {
    load_config_at(&resolve_config_path())
}

#[cfg(test)]
mod tests {
    #[test]
    fn resolve_entry_settings_defaults_and_parse() {
        use super::*;
        // 无 entry 块 → 全默认（老配置向后兼容）
        let cfg: Value = serde_json::json!({"services": []});
        let e = resolve_entry_settings(&cfg);
        assert_eq!(e.port, 11010);
        assert!(e.auth_token.is_empty());
        assert!(e.providers.is_empty());
        assert!(e.accounts.is_empty());
        assert!(e.models.is_empty());
        assert!(e.model.is_empty());
        assert!(!e.override_model); // 缺省 = 按名路由，不覆盖客户端模型名

        let cfg: Value = serde_json::json!({
            "entry": {
                "port": 12000,
                "auth_token": " tok ",
                "providers": {"deepseek-v4.1-flash": "svc-a", "": "x", "q": "  "},
            }
        });
        let e = resolve_entry_settings(&cfg);
        assert_eq!(e.port, 12000);
        assert_eq!(e.auth_token, "tok");
        assert_eq!(
            e.providers,
            vec![("deepseek-v4.1-flash".to_string(), "svc-a".to_string())]
        );

        // 非法值回退默认
        let cfg: Value = serde_json::json!({"entry": {"port": 99999, "providers": "x"}});
        let e = resolve_entry_settings(&cfg);
        assert_eq!(e.port, 11010);
        assert!(e.providers.is_empty());
    }

    #[test]
    fn resolve_entry_settings_accounts_and_model_whitelist() {
        use super::*;
        let cfg: Value = serde_json::json!({
            "entry": {
                "accounts": [" acc-1 ", "acc-1", "", "aliyun"],
                "models": ["deepseek-v4.1-flash", "aliyun/qwen3.8-flash", "deepseek-v4.1-flash"],
                "model": " deepseek-v4.1-flash ",
                "override_model": true
            }
        });
        let e = resolve_entry_settings(&cfg);
        // 逐项 trim + 丢空 + 去重保序（白名单顺序 = /v1/models 展示顺序）
        assert_eq!(e.accounts, vec!["acc-1".to_string(), "aliyun".to_string()]);
        assert_eq!(
            e.models,
            vec![
                "deepseek-v4.1-flash".to_string(),
                "aliyun/qwen3.8-flash".to_string()
            ]
        );
        assert_eq!(e.model, "deepseek-v4.1-flash");
        assert!(e.override_model);

        // 写错类型（字符串/对象）= 空，不报错
        let cfg: Value = serde_json::json!({"entry": {"accounts": "acc-1", "models": {"a": 1}, "override_model": "x"}});
        let e = resolve_entry_settings(&cfg);
        assert!(e.accounts.is_empty());
        assert!(e.models.is_empty());
        assert!(!e.override_model);
    }

    use super::*;

    #[test]
    fn new_service_id_shape() {
        let id = new_service_id();
        assert!(id.starts_with("svc-"));
        assert_eq!(id.len(), 12);
        assert!(id[4..].chars().all(|c| c.is_ascii_hexdigit()));
    }

    #[test]
    fn pricing_mode_default_is_token() {
        let (m, e) = normalize_pricing_value(&Value::String(String::new()));
        assert_eq!(m, PricingMode::Token);
        assert!(e.is_none());
    }

    #[test]
    fn load_auth_missing_file_is_empty() {
        let auth = load_auth_from(Path::new("/nonexistent/auth.json"));
        assert!(auth.is_empty());
    }

    /// 顶层 `entry` 块 → 一条 kind=entry 的服务：字段映射与设置解析同口径。
    #[test]
    fn entry_block_compiles_into_entry_service() {
        let cfg: Value = serde_json::json!({
            "entry": {
                "enabled": true,
                "listen": false,
                "port": 19100,
                "auth_token": " tok ",
                "accounts": ["acc-1", " acc-2 ", ""],
                "models": ["m1", "m2", "m1"],
                "model": "m2",
                "override_model": false,
                "providers": {"m1": "acc-1", "bad": ""},
            }
        });
        let svc = entry_service_from_block(&cfg).expect("entry 块应编译出服务");
        assert_eq!(svc.id, ENTRY_SERVICE_ID);
        assert_eq!(svc.kind, ServiceKind::Entry);
        assert!(svc.is_entry());
        assert_eq!(svc.name, "聚合");
        assert_eq!(svc.port, 19100);
        assert_eq!(svc.host, "127.0.0.1");
        assert_eq!(svc.auth_token, "tok");
        assert_eq!(svc.members, vec!["acc-1", "acc-2"]);
        assert_eq!(svc.models, vec!["m1", "m2"]);
        assert_eq!(svc.model, "m2");
        assert!(!svc.override_model);
        assert_eq!(svc.providers, vec![("m1".to_string(), "acc-1".to_string())]);
        // `listen: false` = 不随应用自动监听；enabled 显式为 true
        assert!(svc.enabled);
        assert!(!svc.autostart);
        // 占位账号：结构要求，不参与计价与额度
        assert_eq!(svc.account.id, "entry");
        assert!(!svc.account.valid());

        // 反向：入口设置的默认值与服务字段一致（enabled 缺省不启动）
        let bare: Value = serde_json::json!({"entry": {}});
        let svc = entry_service_from_block(&bare).unwrap();
        assert!(!svc.enabled, "entry 块缺省不启动");
        assert!(svc.autostart, "listen 缺省 = 随应用监听");
        assert_eq!(svc.port, DEFAULT_ENTRY_PORT as i64);
        assert!(svc.members.is_empty());
        assert!(svc.models.is_empty());
        assert_eq!(svc.name, "聚合");
        // 无 entry 块 → 不合成入口服务（老配置一字不变）
        assert!(entry_service_from_block(&serde_json::json!({"services": []})).is_none());
    }

    /// 服务字段 → 入口设置往返一致：服务是唯一事实来源。
    #[test]
    fn entry_settings_round_trip_from_service() {
        let cfg: Value = serde_json::json!({
            "entry": {
                "port": 19101,
                "auth_token": "tok",
                "accounts": ["acc-2"],
                "models": ["m1"],
                "model": "m1",
                "override_model": true,
                "providers": {"m1": "acc-2"},
            }
        });
        let svc = entry_service_from_block(&cfg).unwrap();
        let parsed = resolve_entry_settings(&cfg);
        let from_svc = EntrySettings::from_service(&svc);
        assert_eq!(from_svc, parsed, "两条解析路径必须给出同一份设置");
    }

    // ---------- parse_account_defaults：账号级参数解析矩阵 ----------

    /// max_tokens：数字 / 数字字符串（trim 后）合法；<=0、非数字字符串、null、bool、数组、小数 → 未声明。
    #[test]
    fn parse_account_defaults_max_tokens_matrix() {
        use serde_json::json;
        let d = parse_account_defaults(&json!({"max_tokens": 123456}), "acc-1");
        assert_eq!(d.max_tokens, Some(123456));
        let d = parse_account_defaults(&json!({"max_tokens": "  2048  "}), "acc-1");
        assert_eq!(d.max_tokens, Some(2048), "数字字符串 trim 后解析");
        for (raw, why) in [
            (json!(0), "0"),
            (json!(-1), "负数"),
            (json!("0"), "字符串 0"),
            (json!("-9"), "字符串负数"),
            (json!("abc"), "非数字字符串"),
            (json!(1.5), "小数"),
            (json!(null), "null"),
            (json!(true), "bool"),
            (json!([1]), "数组"),
        ] {
            let d = parse_account_defaults(&json!({"max_tokens": raw}), "acc-1");
            assert_eq!(d.max_tokens, None, "max_tokens={why} 应视为未声明");
        }
        assert_eq!(
            parse_account_defaults(&json!({}), "acc-1").max_tokens,
            None,
            "字段缺失 → 未声明"
        );
    }

    /// context_1m：真值判断（真值 / 假值全覆盖；缺失 = false）。
    #[test]
    fn parse_account_defaults_context_1m_truthy_matrix() {
        use serde_json::json;
        for raw in [
            json!(true),
            json!(1),
            json!("true"),
            json!([1]),
            json!({"a": 1}),
        ] {
            assert!(
                parse_account_defaults(&json!({"context_1m": raw.clone()}), "acc-1").context_1m,
                "context_1m={raw} 应为真"
            );
        }
        for raw in [
            json!(false),
            json!(0),
            json!(""),
            json!([]),
            json!({}),
            json!(null),
        ] {
            assert!(
                !parse_account_defaults(&json!({"context_1m": raw.clone()}), "acc-1").context_1m,
                "context_1m={raw} 应为假"
            );
        }
        assert!(!parse_account_defaults(&json!({}), "acc-1").context_1m);
    }

    /// thinking_mode：合法五态才当"已声明"；非法/空串/null/缺失一律 None（不覆盖推断）。
    #[test]
    fn parse_account_defaults_thinking_mode_matrix() {
        use serde_json::json;
        for (raw, want) in [
            ("auto", ThinkingMode::Auto),
            ("passthrough", ThinkingMode::Passthrough),
            ("effort", ThinkingMode::Effort),
            ("enable_thinking", ThinkingMode::EnableThinking),
            ("none", ThinkingMode::None),
        ] {
            let d = parse_account_defaults(&json!({"thinking_mode": raw}), "acc-1");
            assert_eq!(d.thinking_mode, Some(want), "thinking_mode={raw}");
        }
        // 非法值 / 空串 / null → 未声明（与 max_tokens、pricing 的处理一致）
        for raw in [json!("bogus"), json!(""), json!(null), json!(7)] {
            let d = parse_account_defaults(&json!({"thinking_mode": raw}), "acc-1");
            assert_eq!(d.thinking_mode, None, "thinking_mode={raw} 应视为未声明");
        }
        // 前后空白容错；大小写与服务级同口径（必须小写）
        let d = parse_account_defaults(&json!({"thinking_mode": " passthrough "}), "acc-1");
        assert_eq!(d.thinking_mode, Some(ThinkingMode::Passthrough));
        let d = parse_account_defaults(&json!({"thinking_mode": "Passthrough"}), "acc-1");
        assert_eq!(d.thinking_mode, None, "大小写敏感，与服务级口径一致");
        // 键缺失 → None
        assert_eq!(
            parse_account_defaults(&json!({}), "acc-1").thinking_mode,
            None
        );
    }

    /// pricing：对象原样保留（含非法 mode：校验只告警不改写）；"none"/空串原样；其它类型忽略。
    #[test]
    fn parse_account_defaults_pricing_matrix() {
        use serde_json::json;
        for raw in [
            json!({"mode": "subscription", "plan": "glm"}),
            json!({"mode": "free"}),
            json!({"plan": "no-mode"}),            // mode 缺省 = token
            json!({"mode": "bogus", "plan": "p"}), // 非法 mode 仍原样保留，由消费方回退 token
        ] {
            let d = parse_account_defaults(&json!({"pricing": raw.clone()}), "acc-1");
            assert_eq!(d.pricing_raw, Some(raw.clone()), "pricing 对象应原样保留");
        }
        for raw in [json!("none"), json!("")] {
            let d = parse_account_defaults(&json!({"pricing": raw.clone()}), "acc-1");
            assert_eq!(d.pricing_raw, Some(raw.clone()));
        }
        // 非法类型 → 忽略（None）
        for raw in [json!(123), json!(true), json!(["none"]), json!(null)] {
            let d = parse_account_defaults(&json!({"pricing": raw.clone()}), "acc-1");
            assert!(d.pricing_raw.is_none(), "pricing={raw} 应被忽略");
        }
        assert!(parse_account_defaults(&json!({}), "acc-1")
            .pricing_raw
            .is_none());
    }

    /// 无任何账号级字段 → 全"未声明"（与 AccountDefaults::default() 同形）。
    #[test]
    fn parse_account_defaults_absent_fields_are_all_defaults() {
        use serde_json::json;
        let d = parse_account_defaults(&json!({}), "acc-1");
        assert_eq!(d.max_tokens, None);
        assert!(!d.context_1m);
        assert_eq!(d.thinking_mode, None);
        assert!(d.pricing_raw.is_none());
    }

    /// 四个字段同时声明 → 各自独立生效（互不干扰）。
    #[test]
    fn parse_account_defaults_all_fields_together() {
        use serde_json::json;
        let d = parse_account_defaults(
            &json!({
                "max_tokens": "131072",
                "context_1m": true,
                "thinking_mode": "effort",
                "pricing": {"mode": "subscription", "plan": "glm"}
            }),
            "acc-1",
        );
        assert_eq!(d.max_tokens, Some(131072));
        assert!(d.context_1m);
        assert_eq!(d.thinking_mode, Some(ThinkingMode::Effort));
        assert_eq!(
            d.pricing_raw,
            Some(json!({"mode": "subscription", "plan": "glm"}))
        );
    }
}
