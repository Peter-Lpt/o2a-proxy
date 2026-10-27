//! 账号直达服务：为没有非钉选服务的参与账号合成可转发的服务。

use serde_json::{json, Value};

use o2a_config::{
    Account, ClientKind, ModelPolicy, ModelsMap, PricingMode, Service, ServiceKind, ThinkingMode,
    UpstreamApi,
};

use super::state::{account_display, account_key};

/// 账号直达服务的 id 前缀：入口为「没有非钉选服务的参与账号」合成（[`account_direct_service`]）。
/// 它不进服务名表 —— 不是可配置服务，钉选/服务前缀语义对它不适用。
pub const ACCOUNT_DIRECT_ID_PREFIX: &str = "acct-";

/// 账号直达服务：账号名下没有（非钉选）服务时，入口用它的端点 + 密钥直接转发。
///
/// - `models` 留空：模型名门禁交给 entry.models 白名单，转发副本不再被服务级白名单二次拦截
/// - `api` 取账号级声明（空 = 按入站协议与端点自动适配，与独立端口 auto 语义一致）
/// - 计价：额度型 quota_source（非 auto/none）按订阅不记价，否则按 token 计价走 pricing.json
/// - `auth_token` 取顶层全局兜底（与配置加载给普通服务的回退口径一致）
pub fn account_direct_service(acct: &Account, top_auth_token: &str) -> Service {
    let display = account_display(&acct.id, &acct.name);
    let quota_based = {
        let q = acct.quota_source.trim();
        !q.is_empty() && q != "auto" && q != "none"
    };
    // 账号级参数优先：输出上限/上下文标记/思考参数/计价方式属于账号本身，
    // 不再借某个服务的字段表达（缺省才按额度来源推断）。
    let defaults = &acct.defaults;
    // 账号未声明输出上限且未标 1M 上下文 → None（不注入，交上游缺省），不再兜 4096
    let max_tokens = defaults.max_tokens.or(if defaults.context_1m {
        Some(1_000_000)
    } else {
        None
    });
    let (pricing_mode, pricing_extra, pricing_raw) = match &defaults.pricing_raw {
        Some(raw) => {
            let (mode, extra) = o2a_config::normalize_pricing_value(raw);
            (mode, extra, raw.clone())
        }
        None if quota_based => (
            PricingMode::Subscription,
            None,
            json!({"mode": "subscription"}),
        ),
        None => (PricingMode::Token, None, Value::String(String::new())),
    };
    Service {
        id: format!(
            "{}{}",
            ACCOUNT_DIRECT_ID_PREFIX,
            account_key(&acct.id, &acct.name)
        ),
        name: display.clone(),
        account: acct.clone(),
        client: ClientKind::Auto,
        host: "127.0.0.1".to_string(),
        port: 0, // 只在入口进程内转发，不绑定独立端口
        model: String::new(),
        override_model: false,
        // 客户端显式带 max_tokens 时以其为准
        max_tokens,
        api: o2a_config::parse_openai_api(acct.api.trim(), &display),
        upstream_api: UpstreamApi::OpenaiCompletions,
        thinking_mode: defaults.thinking_mode.unwrap_or(ThinkingMode::Auto),
        pricing_mode,
        pricing_extra,
        pricing_raw,
        auth_token: top_auth_token.trim().to_string(),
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
    }
}

/// 为「没有非钉选服务」的参与账号生成账号直达服务；有服务的账号仍走服务自身的策略与计价。
pub fn account_direct_services(
    accounts: &[Account],
    services: &[Service],
    top_auth_token: &str,
) -> Vec<Service> {
    let holder = |a: &Account| {
        let key = account_key(&a.id, &a.name);
        services
            .iter()
            .any(|s| !s.override_model && account_key(&s.account.id, &s.account.name) == key)
    };
    accounts
        .iter()
        .filter(|a| a.valid() && !holder(a))
        .map(|a| account_direct_service(a, top_auth_token))
        .collect()
}
