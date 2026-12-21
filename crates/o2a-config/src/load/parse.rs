//! 配置字段解析：服务 id、账号默认值、账号列表与协议/思考模式取值。

use super::auth::resolve_api_key;
use crate::model::{
    normalize_pricing_value, truthy, Account, AccountDefaults, OpenaiApi, ThinkingMode,
};
use crate::paths::{
    normalize_image_url, normalize_openai_url, normalize_speech_url, normalize_transcription_url,
    normalize_video_url,
};
use serde_json::Value;
use std::collections::HashMap;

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

/// 解析入口协议声明（对齐 `_OPENAI_API_VALUES` 校验）。
pub fn parse_openai_api(s: &str, svc_name: &str) -> Option<OpenaiApi> {
    match s {
        "" => None,
        "anthropic-messages" => Some(OpenaiApi::AnthropicMessages),
        "openai-completions" => Some(OpenaiApi::OpenaiCompletions),
        "openai-responses" => Some(OpenaiApi::OpenaiResponses),
        "openai-images" => Some(OpenaiApi::OpenaiImages),
        "openai-videos" => Some(OpenaiApi::OpenaiVideos),
        "openai-audio" => Some(OpenaiApi::OpenaiAudio),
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
            let openai_url =
                normalize_openai_url(a.get("openai_url").and_then(Value::as_str).unwrap_or(""));
            Account {
                api_key: resolve_api_key(auth, &id, &name, embedded),
                image_url: normalize_image_url(
                    a.get("image_url").and_then(Value::as_str).unwrap_or(""),
                    &openai_url,
                ),
                video_url: normalize_video_url(
                    a.get("video_url").and_then(Value::as_str).unwrap_or(""),
                    &openai_url,
                ),
                speech_url: normalize_speech_url(
                    a.get("speech_url").and_then(Value::as_str).unwrap_or(""),
                    &openai_url,
                ),
                transcription_url: normalize_transcription_url(
                    a.get("transcription_url")
                        .and_then(Value::as_str)
                        .unwrap_or(""),
                    &openai_url,
                ),
                openai_url,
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

pub(super) fn parse_thinking_mode(v: Option<&Value>, svc_name: &str) -> ThinkingMode {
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

pub(super) fn value_to_string(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        other => other.to_string(),
    }
}
