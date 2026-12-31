//! config.json 主体加载：旧结构迁移、服务装配与（可选的）service_ids 惰性写回。

use super::auth::{parse_auth, resolve_api_key};
use super::parse::{
    new_service_id, parse_accounts, parse_openai_api, parse_service_enabled, parse_thinking_mode,
    value_to_string,
};
use super::registry::ensure_service_ids;
use super::settings::{is_reserved_service_id, string_list, DEFAULT_ENTRY_PORT, ENTRY_SERVICE_ID};
use crate::model::{
    coerce_int, entry_placeholder_account, normalize_pricing_value, truthy, Account, ClientKind,
    ModelPolicy, ModelsMap, PricingMode, Service, ServiceKind, ThinkingMode, UpstreamApi,
};
use crate::paths::{
    normalize_image_url, normalize_openai_url, normalize_speech_url, normalize_transcription_url,
    normalize_video_url, resolve_auth_path, resolve_config_path,
};
use crate::storage::ConfigStore;
use serde_json::{Map, Value};
use std::collections::HashMap;
use std::path::Path;

fn read_pair(path: &Path) -> Result<(Value, HashMap<String, String>), String> {
    let (config, auth) = ConfigStore::read_current(path, &resolve_auth_path(path))?;
    Ok((
        config.unwrap_or_default(),
        parse_auth(auth.unwrap_or_default()),
    ))
}

/// One generation of raw settings, resolved accounts and services. Do not derive
/// Debug or Serialize here: the snapshot contains credential material.
pub struct ConfigSnapshot {
    pub raw: Value,
    pub accounts: Vec<Account>,
    pub services: Vec<Service>,
}

pub fn load_snapshot_at(path: &Path) -> Result<ConfigSnapshot, String> {
    let (mut raw, auth) = read_pair(path)?;
    ensure_service_ids(path, &mut raw);
    let accounts = parse_accounts(&raw, &auth);
    let services = services_from(&raw, auth);
    Ok(ConfigSnapshot {
        raw,
        accounts,
        services,
    })
}

/// 读取配置里的账号列表（含 auth.json 密钥解析），按配置顺序返回。
pub fn load_accounts_at(config_path: &Path) -> Vec<Account> {
    let Ok((config, auth)) = read_pair(config_path) else {
        return Vec::new();
    };
    parse_accounts(&config, &auth)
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
    let (mut config, auth) = match read_pair(config_path) {
        Ok(pair) => pair,
        Err(error) => {
            tracing::error!("[config] {error}");
            return Vec::new();
        }
    };
    if writeback {
        ensure_service_ids(config_path, &mut config);
    }
    services_from(&config, auth)
}

fn services_from(config: &Value, auth: HashMap<String, String>) -> Vec<Service> {
    let mut services = Vec::new();
    if config.as_object().is_some_and(|o| !o.is_empty()) {
        let services_raw = config
            .get("services")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();

        let top_auth_token = config
            .get("auth_token")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_string();

        // 账号解析（提取为 parse_accounts，供入口按账号装载复用）
        let mut accounts: HashMap<String, Account> = HashMap::new();
        for acc in parse_accounts(config, &auth) {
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
                    let openai_url = normalize_openai_url(
                        svc.get("openai_base_url")
                            .and_then(Value::as_str)
                            .unwrap_or(""),
                    );
                    let acc = Account {
                        api_key: resolve_api_key(&auth, &id, &name, embedded),
                        image_url: normalize_image_url(
                            svc.get("image_url").and_then(Value::as_str).unwrap_or(""),
                            &openai_url,
                        ),
                        video_url: normalize_video_url(
                            svc.get("video_url").and_then(Value::as_str).unwrap_or(""),
                            &openai_url,
                        ),
                        speech_url: normalize_speech_url(
                            svc.get("speech_url").and_then(Value::as_str).unwrap_or(""),
                            &openai_url,
                        ),
                        transcription_url: normalize_transcription_url(
                            svc.get("transcription_url")
                                .and_then(Value::as_str)
                                .unwrap_or(""),
                            &openai_url,
                        ),
                        openai_url,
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
                "openai-images" => UpstreamApi::OpenaiImages,
                "dashscope-images" => UpstreamApi::DashscopeImages,
                "openai-videos" => UpstreamApi::OpenaiVideos,
                "dashscope-videos" => UpstreamApi::DashscopeVideos,
                "openai-audio" => UpstreamApi::OpenaiAudio,
                "dashscope-audio" => UpstreamApi::DashscopeAudio,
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

            // 输出上限声明：显式 max_tokens > 未声明（None，不注入，交上游缺省）。
            // 不再凭空给 4096 或 1M：前者会把上游缺省输出预算压小，后者是拿
            // 上下文窗口当输出上限（上游输出上限另有硬限制，如 393216），都会 400。
            let max_tokens = match svc.get("max_tokens") {
                Some(v) => {
                    let raw = coerce_int(v, 0);
                    if raw > 0 {
                        Some(raw)
                    } else {
                        tracing::warn!(
                            "[config] 服务 {} 的 max_tokens 非法（{v}），按未声明处理",
                            svc_name_for_warn
                        );
                        None
                    }
                }
                None => None,
            };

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
                    // 入口服务被旧版本写成了前端选择键（`__entry__`）：那不是合法 id，
                    // 与前端回退的 ENTRY_SERVICE_ID 对不上会让聚合统计永远查不到。
                    if kind.is_entry() && is_reserved_service_id(raw) {
                        ENTRY_SERVICE_ID.to_string()
                    } else if !raw.is_empty() {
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
            // env 未声明 PROXY_MAX_TOKENS → None（不注入，交上游缺省）
            let max_tokens = crate::paths::env_value("PROXY_MAX_TOKENS")
                .and_then(|v| v.trim().parse::<i64>().ok())
                .filter(|v| *v > 0);
            services.push(Service {
                id: new_service_id(),
                name: "default".to_string(),
                account: Account {
                    id: "acc-env".to_string(),
                    name: "环境变量账号".to_string(),
                    api_key,
                    openai_url: normalize_openai_url(&target),
                    anthropic_url: String::new(),
                    image_url: String::new(),
                    video_url: String::new(),
                    speech_url: String::new(),
                    transcription_url: String::new(),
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
        if let Some(entry_svc) = entry_service_from_block(config) {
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

    // 入口自身不参与转发（成员服务副本才带 max_tokens），此处仍按声明口径解析：
    // 未声明 → None，不再硬编码 4096，也不再把 context_1m 当输出上限兜底。
    let max_tokens_declared = match e.get("max_tokens") {
        Some(v) => {
            let raw = coerce_int(v, 0);
            if raw > 0 {
                Some(raw)
            } else {
                tracing::warn!("[config] 入口的 max_tokens 非法（{v}），按未声明处理");
                None
            }
        }
        None => None,
    };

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
        max_tokens: max_tokens_declared,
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

/// 入口（聚合）统一按“服务形状”派生：桌面端与统计口径读的是同一份字段，故放在配置 crate。
///
/// 两种配置形状都认：
/// - `services[]` 里已有 `kind: "entry"`（引擎在加载期会把顶层 `entry` 块编译成这种服务，
///   用户也可以手写成服务）→ 直接用那一条；
/// - 只有顶层 `entry` 块 → 按同一字段名派生成服务对象（id 固定 `svc-entry`）。
///
/// 返回对象字段：`id` / `kind` / `comment` / `listen_address` / `listen_host` /
/// `members`（参与账号）/ `models` / `model` / `override_model` / `providers` /
/// `auth_token` / `enabled` / `autostart`（= 顶层 `listen`）。
///
/// 与 [`entry_service_from_block`] 的关系：后者产出强类型 [`Service`] 供引擎装载，
/// 本函数产出 JSON 形状供桌面端直接读写配置（启动/热重载/账号直达）与统计口径使用。
/// 形状识别只此一份，避免“两处各写一遍必然漂移”。
pub fn entry_service(cfg: &Value) -> Option<Value> {
    let from_services = cfg
        .get("services")
        .and_then(|v| v.as_array())
        .and_then(|list| {
            list.iter()
                .find(|s| s.get("kind").and_then(|k| k.as_str()) == Some("entry"))
        });
    if let Some(svc) = from_services {
        let mut out = svc.clone();
        normalize_entry_service(&mut out, None);
        return Some(out);
    }
    let e = cfg.get("entry")?.as_object()?;
    let mut out = serde_json::json!({
        "id": ENTRY_SERVICE_ID,
        "kind": "entry",
        "comment": e.get("comment").and_then(|v| v.as_str()).unwrap_or("聚合"),
        "listen_address": e.get("port").cloned().unwrap_or(serde_json::json!(DEFAULT_ENTRY_PORT)),
        "listen_host": "127.0.0.1",
        "members": e.get("accounts").cloned().unwrap_or(serde_json::json!([])),
        "models": e.get("models").cloned().unwrap_or(serde_json::json!([])),
        "model": e.get("model").cloned().unwrap_or(serde_json::json!("")),
        "override_model": e.get("override_model").cloned().unwrap_or(serde_json::json!(false)),
        "providers": e.get("providers").cloned().unwrap_or(serde_json::json!({})),
        "auth_token": e.get("auth_token").cloned().unwrap_or(serde_json::json!("")),
        "enabled": e.get("enabled").cloned().unwrap_or(serde_json::json!(false)),
        // 顶层 `listen` 的语义 = 随应用自动监听，对应服务的 autostart
        "autostart": e.get("listen").cloned().unwrap_or(serde_json::json!(true)),
    });
    normalize_entry_service(&mut out, Some(e));
    Some(out)
}

/// 统一入口服务对象的字段兜底（缺 id/comment/端口时给默认值，端口非法时回退缺省）。
///
/// id 是前端选择键（`__entry__` / `__all__`）时同样回退 [`ENTRY_SERVICE_ID`]：
/// 这类保留串不是合法服务 id，留着它会让聚合统计按 id、按名都对不上。
pub fn normalize_entry_service(svc: &mut Value, entry_block: Option<&Map<String, Value>>) {
    let Some(obj) = svc.as_object_mut() else {
        return;
    };
    let id = obj
        .get("id")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty() && !is_reserved_service_id(s))
        .map(str::to_string)
        .unwrap_or_else(|| ENTRY_SERVICE_ID.to_string());
    obj.insert("id".into(), serde_json::json!(id));
    obj.insert("kind".into(), serde_json::json!("entry"));
    if !obj
        .get("comment")
        .and_then(|v| v.as_str())
        .map(|s| !s.trim().is_empty())
        .unwrap_or(false)
    {
        obj.insert("comment".into(), serde_json::json!("聚合"));
    }
    let port_ok = obj
        .get("listen_address")
        .and_then(|p| p.as_u64())
        .map(|p| p > 0 && p <= 65535)
        .unwrap_or(false);
    if !port_ok {
        // 旧写法可能把端口放在顶层 entry.port（这里已由派生逻辑带入），非法就回退缺省
        let fallback = entry_block
            .and_then(|e| e.get("port"))
            .and_then(|p| p.as_u64())
            .filter(|p| *p > 0 && *p <= 65535)
            .unwrap_or(DEFAULT_ENTRY_PORT as u64);
        obj.insert("listen_address".into(), serde_json::json!(fallback));
    }
    if obj.get("members").is_none() {
        obj.insert("members".into(), serde_json::json!([]));
    }
}

/// 生产入口：按 O2A_CONFIG（缺省 cwd/config.json）加载。
pub fn load_config() -> Vec<Service> {
    load_config_at(&resolve_config_path())
}
