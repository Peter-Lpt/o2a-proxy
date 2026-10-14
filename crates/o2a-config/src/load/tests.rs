use crate::model::{normalize_pricing_value, PricingMode, ServiceKind, ThinkingMode};
use serde_json::Value;
use std::path::Path;

// 各用例内部另有 `use super::*;`：那拿到的是 `load/mod.rs` 的公开项。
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

/// 无 `proxy` 块、无环境变量 → 缺省关闭（老配置语义一字不变），但回环恒在 no_proxy 里。
#[test]
fn resolve_proxy_settings_defaults_off_with_loopback_no_proxy() {
    let cfg = serde_json::json!({"services": []});
    let p = super::settings::resolve_proxy_settings_with(&cfg, |_| None);
    assert!(!p.enabled);
    assert!(p.url.is_empty());
    assert_eq!(p.no_proxy, vec!["127.0.0.1", "localhost", "::1"]);
}

/// 合法配置块：地址 trim、no_proxy 去重且回环自动补齐（用户写漏也不会把本地上游代理掉）。
#[test]
fn resolve_proxy_settings_parses_block_and_fills_loopback() {
    let cfg = serde_json::json!({
        "proxy": {
            "enabled": true,
            "url": "  http://127.0.0.1:6789  ",
            "no_proxy": ["api.internal", " 10.0.0.0/8 ", "", "127.0.0.1"]
        }
    });
    let p = super::settings::resolve_proxy_settings_with(&cfg, |_| None);
    assert!(p.enabled);
    assert_eq!(p.url, "http://127.0.0.1:6789");
    // 空项丢弃、重复项不出现；缺的 localhost / ::1 补在尾部
    assert_eq!(
        p.no_proxy,
        vec![
            "api.internal",
            "10.0.0.0/8",
            "127.0.0.1",
            "localhost",
            "::1"
        ]
    );
}

/// 非法值回退默认：类型错的字段告警后按未配置处理，不 panic、不半启用。
#[test]
fn resolve_proxy_settings_invalid_fields_fall_back() {
    // enabled 类型错 → false；url 类型错 → 空
    let cfg = serde_json::json!({"proxy": {"enabled": "yes", "url": 6789}});
    let p = super::settings::resolve_proxy_settings_with(&cfg, |_| None);
    assert!(!p.enabled);
    assert!(p.url.is_empty());

    // enabled=true 但 url 缺失/为空 → 按直连处理（半启用比没配更难排查）
    let cfg = serde_json::json!({"proxy": {"enabled": true, "url": "   "}});
    let p = super::settings::resolve_proxy_settings_with(&cfg, |_| None);
    assert!(!p.enabled);
}

/// 环境变量优先于配置块：`O2A_PROXY_URL` > `HTTPS_PROXY`，命中即启用。
#[test]
fn resolve_proxy_settings_env_url_wins() {
    let cfg = serde_json::json!({
        "proxy": {"enabled": true, "url": "http://from-config:1"}
    });
    let p = super::settings::resolve_proxy_settings_with(&cfg, |k| match k {
        "O2A_PROXY_URL" => Some("http://from-o2a:2".to_string()),
        "HTTPS_PROXY" => Some("http://from-https:3".to_string()),
        _ => None,
    });
    assert!(p.enabled);
    assert_eq!(p.url, "http://from-o2a:2");

    // 只有 HTTPS_PROXY 时也启用（代理软件常用 env 派发，配置块可以留空）
    let cfg = serde_json::json!({"proxy": {"enabled": false}});
    let p = super::settings::resolve_proxy_settings_with(&cfg, |k| match k {
        "HTTPS_PROXY" => Some("http://from-https:3".to_string()),
        _ => None,
    });
    assert!(p.enabled);
    assert_eq!(p.url, "http://from-https:3");
}

/// 配置块里没写 no_proxy 时沿用 NO_PROXY 环境变量（显式 .proxy 会丢 reqwest 自带的 env 解析），
/// 逗号切分 + 去空 + 补回环。
#[test]
fn resolve_proxy_settings_no_proxy_from_env() {
    let cfg = serde_json::json!({"proxy": {"enabled": true, "url": "http://p:1"}});
    let p = super::settings::resolve_proxy_settings_with(&cfg, |k| match k {
        "NO_PROXY" => Some("a.com, b.com ,, ::1".to_string()),
        _ => None,
    });
    assert_eq!(
        p.no_proxy,
        vec!["a.com", "b.com", "::1", "127.0.0.1", "localhost"]
    );

    // 配置块显式写了 no_proxy → 环境变量不参与（本地覆盖明确写下的意图）
    let cfg = serde_json::json!({
        "proxy": {"enabled": true, "url": "http://p:1", "no_proxy": ["only.local"]}
    });
    let p = super::settings::resolve_proxy_settings_with(&cfg, |k| match k {
        "NO_PROXY" => Some("a.com".to_string()),
        _ => None,
    });
    assert_eq!(
        p.no_proxy,
        vec!["only.local", "127.0.0.1", "localhost", "::1"]
    );
}
