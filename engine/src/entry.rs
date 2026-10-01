//! 统一入口（`--entry`）：一个端口 + 一份凭证，按 `model` 字段选服务，
//! 并按**入站协议**适配各账号不同的上游协议。
//! 行为基准：docs/one-entry-handover.md §4.4（名字解析算法）、§4.5（未知模型名策略）、
//! §4.3（入口路径不做静默改写）与 §4.9（/v1/models 双形状）。
//! ## 名字四类
//! - 钉选形式（服务名/id 整串，仅 `override_model=true` 的服务）：模型字段被服务自身忽略
//! - 账号命名空间（`账号名/对外名`）：跨账号重名的消歧形式
//! - 服务命名空间（`服务名/对外名`）：精确到具体服务的逃生门（同账号多服务同名时用）
//! - 唯一裸名 / 别名（models_map 键，沿用服务自身的别名改写链路）
//!
//! 解析规则（§4.4 的账号化扩展，顺序即契约）：
//!   0) 整串精确命中账号裸名表（`acct_bare`）→ 一律按模型名解析：唯一归属 → 命名路由，
//!      跨账号重名 → 400 + `账号名/模型名` 候选。模型名优先于服务名 —— 同一个字符串
//!      既是某账号的真实模型名、又是某个服务名时，它首先是模型名，服务名不得抢占
//!      模型名的命名空间
//!   1) 整串 trim 后与服务名集合精确比对 → 命中即钉选形式
//!   2) 否则按服务名取 `名 + "/"` 前缀（最长优先）→ 服务命名空间；余下部分必须在
//!      该服务对外名集合内；校验失败不立即报错（账号名可能与服务名同名，
//!      账号前缀仍可解析），记住错误继续；多个服务前缀命中必须报错（不猜）
//!   3) 否则按账号名取 `名 + "/"` 前缀（最长优先，账号 id 或显示名均可）→
//!      余下部分必须在该账号对外名集合内（不在 → 400 + 候选，不落回裸名）
//!   4) 否则整串按裸名做账号级唯一性匹配；跨账号重名 → 400 + `账号名/名` 候选
//!   5) 全部不命中 → 若第 2 步留有 pending 错误则返回它，否则 400 + 最接近候选
//!
//! 聚合单位 = 账号：裸名按账号归并（`acct_bare`），同账号多服务同名不算重名；名字来源 =
//! 服务发布对外名 ∪ 账号上游 `/models`（引擎启动/热载时拉取，失败回退服务发布名）。
//! 跨账号同名才是重名，消歧用 `账号名/模型名`；重名提供方指定（entry.providers）值为
//! 账号 id/显示名（兼容旧服务值，折算所属账号）。账号没有服务也参与（账号直达）。
//! ## 协议适配（本轮新增）
//! 入口是**唯一**端口，同一地址上要同时服务三类客户端：
//! | 客户端 | 常规路径 | 入站协议 |
//! |---|---|---|
//! | Claude Code / pi(anthropic) | `/v1/messages`（含 `/count_tokens`） | Anthropic Messages |
//! | pi(openai) / 通用 SDK | `/v1/chat/completions` | OpenAI Chat |
//! | Codex | `/v1/responses` | OpenAI Responses |
//! 服务侧上游协议由账号与服务声明决定（与独立端口今天的行为一一对应）：
//! | 服务声明 | 上游 | Anthropic 入站 | Chat 入站 | Responses 入站 |
//! |---|---|---|---|---|
//! | `api: anthropic-messages` + anthropic 端点 | Anthropic 原生 | Direct 透传 | 转 Codex | 转 Codex |
//! | `api: openai-completions` | OpenAI Chat | Claude 转换 | Chat 透传 | Responses→Chat |
//! | `api: openai-responses` | OpenAI Responses | ✗（无 Anthropic→Responses） | ✗（无 Chat→Responses） | Responses 透传 |
//! | `api: openai-responses` + `upstream_api: openai-completions` | OpenAI Chat | Claude 转换 | Chat 透传 | Responses→Chat |
//! | 未声明 `api`（auto） | 按端点推导 | 与独立端口一致 | 与独立端口一致 | 与独立端口一致 |
//! 关键不变式：**服务自身配置已经能服务的协议一字不改**（`adapt` 只在
//! 「服务自己解析出来的模式与入站协议不匹配」时才追加 `api` + `mode_override` 覆盖），
//! 因此入口转发与独立端口直连在共同支持的路由上语义等价（差分测试保护）。
//! ## 入口路径上的模型策略（§4.3 / 决策 D2）
//! 入口路径不静默改写模型名：白名单外的名字拒绝（400 + 最接近候选），
//! 服务名（对非钉选服务）也不再被 clamp 成主模型 —— 缺省 `reject`。
//! ## 鉴权
//! 一份凭证 —— 请求 token 匹配任一服务的 auth_token 即放行；
//! 全部服务未配置 token 时放行（与独立端口行为一致）。
//! ## 参与账号与模型策略（entry.accounts / models / model / override_model）
//! - `entry.accounts`：参与聚合的账号（id 或显示名），空 = 全部；桌面端写入、引擎在
//!   启动与 `/_reload` 时按它过滤账号与服务（`--entry-accounts` 仅作回退）。账号没有
//!   服务照样参与：入口为它合成账号直达服务（`acct-` 前缀，按账号端点 + 密钥转发）。
//! - `entry.models`：聚合层模型白名单（入口的对外名集合由它说了算）。非空时 `/v1/models`
//!   原样列出它、模型名路由只认它；白名单按**解析后的目标**判定，故裸名 / `账号名/模型名` /
//!   `服务名/模型名` 三种写法算同一条目。空 = 不限制（对外名 = 各服务对外名 ∪ 参与账号
//!   上游模型，跨账号同名展开为 `账号名/模型名`）。
//!   条目不要求某个服务已发布：没发布的名字按**账号归属**落到该账号配置顺序第一个非钉选服务
//!   （`Route::Passthrough`，转发副本清空服务级 `models` 以免被二次拦截）；多账号都能兜底时
//!   要求用 `账号名/模型名` 声明（不猜）。
//!   主模型恒放行，不必重复写进白名单。

use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, RwLock};

use axum::extract::{DefaultBodyLimit, Request, State};
use axum::http::{header, HeaderMap, Method, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::any;
use axum::Router;
use serde_json::{json, Value};

use o2a_config::{
    Account, AccountKind, ClientKind, DispatchMode, EntrySettings, ModelPolicy, ModelsMap,
    OpenaiApi, PricingMode, Service, ServiceKind, ThinkingMode, UpstreamApi, DEFAULT_ENTRY_PORT,
};

use crate::auth;
use crate::handlers::json_response;
use crate::proxy::dispatch_request_as;
use crate::state::{EngineState, ServiceState, MAX_BODY_SIZE};

// ---------------------------------------------------------------------------
// 名字表
// ---------------------------------------------------------------------------

/// 账号单元：参与聚合的一个账号（按 account.id 优先、否则 account.name 归并服务）。
struct AccountUnit {
    /// 归并键：account.id 非空用 id，否则 account.name
    key: String,
    /// 展示与调用前缀：account.name 非空用 name，否则 id
    display: String,
}

/// 账号内一个对外名的归属：账号下标 + 兜底下标（配置顺序第一个提供该名字的服务；
/// `published=false` 表示名字只来自上游模型列表，`svc` 是该账号的兜底转发服务）。
#[derive(Clone, Copy)]
struct AcctName {
    acct: usize,
    svc: usize,
    published: bool,
}

/// 入口聚合状态：服务状态表 + 名字表（可整体热替换，见 [`EntryApp`]）。
///
/// 聚合单位 = 账号：裸名（模型名）按账号归并（`acct_bare` = 服务发布名 ∪ 上游 `/models`），
/// 同账号多服务同名不算重名；跨账号同名才是重名，消歧用 `账号名/模型名`。
/// 服务名/钉选/服务前缀保持原语义；没有服务的账号靠账号直达服务转发。
pub struct EntryState {
    pub states: Vec<Arc<ServiceState>>,
    /// 接入凭证集合（非空的服务 auth_token 去重；空 = 全部未配置，放行）
    pub token_set: Vec<String>,
    /// 服务名/id → 服务下标（一个服务可同时以 id 与 name 命中）
    pub service_names: BTreeMap<String, Vec<usize>>,
    /// 账号单元（下标即账号下标）
    accounts: Vec<AccountUnit>,
    /// 账号级裸名表：对外名 → 各账号归属（每账号至多一个；多账号 = 歧义重名）。
    acct_bare: HashMap<String, Vec<AcctName>>,
    /// 每个账号的对外名集合（账号前缀解析校验用）
    acct_name_sets: Vec<std::collections::HashSet<String>>,
    /// 可用名字全集（候选提示与 /v1/models 用，确定性顺序；白名单非空时即白名单）
    pub candidates: Vec<String>,
    /// 聚合模型白名单（canonical 对外名）；None = 不限制（entry.models 为空）
    whitelist: Option<std::collections::HashSet<String>>,
    /// 每个账号的兜底转发服务下标（配置顺序第一个非钉选服务；没有服务的账号 = 账号直达
    /// 服务）。entry.models 声明的、以及只出现在上游模型列表的名字都按账号归属落到它。
    passthrough: Vec<Option<usize>>,
    /// 聚合主模型（对外名，可空）
    pub model: String,
    /// 覆盖客户端模型：true = 忽略客户端模型名，一律按主模型路由
    pub override_model: bool,
}

/// 对外名集合（非钉选服务）：白名单 ∪ 别名键 ∪ 主模型，去重保序。
fn external_names(svc: &Service) -> Vec<String> {
    let mut out = svc.models.clone();
    for k in svc.models_map.keys() {
        if !out.contains(k) {
            out.push(k.clone());
        }
    }
    if !svc.model.is_empty() && !out.contains(&svc.model) {
        out.insert(0, svc.model.clone());
    }
    out
}

/// 账号直达服务的 id 前缀：入口为「没有非钉选服务的参与账号」合成（[`account_direct_service`]）。
/// 它不进服务名表 —— 不是可配置服务，钉选/服务前缀语义对它不适用。
pub const ACCOUNT_DIRECT_ID_PREFIX: &str = "acct-";

/// 账号归并键：id 非空用 id，否则 name（与服务侧账号归并同一口径）。
fn account_key(id: &str, name: &str) -> String {
    let id = id.trim();
    if id.is_empty() {
        name.trim().to_string()
    } else {
        id.to_string()
    }
}

/// 账号展示与调用前缀：name 非空用 name，否则 id。
fn account_display(id: &str, name: &str) -> String {
    let name = name.trim();
    if name.is_empty() {
        id.trim().to_string()
    } else {
        name.to_string()
    }
}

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
    let max_tokens =
        defaults
            .max_tokens
            .unwrap_or(if defaults.context_1m { 1_000_000 } else { 4096 });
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
        via_entry: false,
        entry: None,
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

/// 账号归并键 → 上游 `/models` 模型名：并发拉取，单账号失败只告警并缺席
/// （该账号退回「只认服务发布名」），不阻塞入口启动。
pub async fn fetch_upstream_names(accounts: &[Account]) -> HashMap<String, Vec<String>> {
    let mut jobs = Vec::new();
    for a in accounts {
        let Some(url) = models_url(&a.openai_url) else {
            continue;
        };
        if a.api_key.trim().is_empty() {
            continue;
        }
        let key = account_key(&a.id, &a.name);
        let label = account_display(&a.id, &a.name);
        let api_key = a.api_key.clone();
        let job = tokio::spawn(async move { fetch_models_once(&url, &api_key).await });
        jobs.push((key, label, job));
    }
    let mut out = HashMap::new();
    for (key, label, job) in jobs {
        match job.await {
            Ok(Some(names)) => {
                tracing::info!("[ENTRY] 账号 '{label}' 上游模型 {} 个", names.len());
                out.insert(key, names);
            }
            Ok(None) => {
                tracing::warn!("[ENTRY] 账号 '{label}' 上游模型列表拉取失败，该账号回退服务发布名")
            }
            Err(e) => tracing::warn!("[ENTRY] 账号 '{label}' 上游模型任务失败: {e}"),
        }
    }
    out
}

/// 与桌面端 `models_url` 同口径：去掉 `/chat/completions` 后请求 `/models`。
fn models_url(base: &str) -> Option<String> {
    let mut u = base.trim().trim_end_matches('/').to_string();
    if u.is_empty() {
        return None;
    }
    if let Some(stripped) = u.strip_suffix("/chat/completions") {
        u = stripped.to_string();
    }
    Some(format!("{u}/models"))
}

/// 拉一个账号的上游模型列表（不设 UA：部分网关按 UA 拦截；失败返回 None）。
async fn fetch_models_once(url: &str, api_key: &str) -> Option<Vec<String>> {
    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(5))
        .build()
        .ok()?;
    let resp = client
        .get(url)
        .bearer_auth(api_key.trim())
        .send()
        .await
        .ok()?;
    if !resp.status().is_success() {
        tracing::warn!("[ENTRY] GET {url} → {}", resp.status());
        return None;
    }
    let body: Value = resp.json().await.ok()?;
    let arr = if body.is_array() {
        body.as_array()?.clone()
    } else {
        body.get("data")
            .or_else(|| body.get("models"))?
            .as_array()?
            .clone()
    };
    let mut out: Vec<String> = Vec::new();
    for m in arr {
        let id = if m.is_string() {
            m.as_str().map(str::to_string)
        } else {
            m.get("id")
                .and_then(Value::as_str)
                .or_else(|| m.get("name").and_then(Value::as_str))
                .map(str::to_string)
        };
        if let Some(id) = id {
            let id = id.trim().to_string();
            if !id.is_empty() && !out.contains(&id) {
                out.push(id);
            }
        }
    }
    out.sort();
    (!out.is_empty()).then_some(out)
}

impl EntryState {
    /// 兼容入口：只按服务表建名字表（账号清单与上游模型表为空，测试用）。
    #[cfg(test)]
    pub fn build(states: Vec<Arc<ServiceState>>, cfg: &EntrySettings) -> Self {
        Self::build_with(states, Vec::new(), HashMap::new(), cfg)
    }

    /// `cfg_accounts`：参与聚合的账号（配置顺序，调用方按 entry.accounts 过滤）。服务未
    /// 引用的账号也在这里 —— 账号没有服务照样参与，靠 [`account_direct_service`] 直达。
    /// `upstream`：账号归并键 → 上游 `/models` 模型名（拉取失败的账号缺席）。
    /// `cfg`：顶层 entry 块（providers 重名指定 / auth_token 凭证覆盖 / models 白名单 /
    /// model+override_model 主模型策略）。
    pub fn build_with(
        states: Vec<Arc<ServiceState>>,
        cfg_accounts: Vec<Account>,
        upstream: HashMap<String, Vec<String>>,
        cfg: &EntrySettings,
    ) -> Self {
        let providers = &cfg.providers;
        let token_override = &cfg.auth_token;
        if cfg.override_model && cfg.model.is_empty() {
            tracing::warn!(
                "[ENTRY] entry.override_model=true 但 entry.model 为空：无主模型可钉，仍按客户端模型名路由"
            );
        }
        let mut service_names: BTreeMap<String, Vec<usize>> = BTreeMap::new();
        let mut token_set: Vec<String> = Vec::new();
        let mut accounts: Vec<AccountUnit> = Vec::new();
        for a in &cfg_accounts {
            let key = account_key(&a.id, &a.name);
            if key.is_empty() || accounts.iter().any(|u| u.key == key) {
                continue;
            }
            accounts.push(AccountUnit {
                key,
                display: account_display(&a.id, &a.name),
            });
        }
        let mut acct_bare: HashMap<String, Vec<AcctName>> = HashMap::new();
        let mut svc_owner: Vec<(usize, bool)> = Vec::with_capacity(states.len()); // (账号下标, 钉选)
        for (i, st) in states.iter().enumerate() {
            let svc = st.service.read().unwrap_or_else(|e| e.into_inner()).clone();
            // 账号直达服务不进服务名表：它不是可配置服务，钉选/服务前缀语义对它不适用
            if !svc.id.starts_with(ACCOUNT_DIRECT_ID_PREFIX) {
                for n in [&svc.id, &svc.name] {
                    if !n.is_empty()
                        && !service_names
                            .get(n)
                            .map(|v| v.contains(&i))
                            .unwrap_or(false)
                    {
                        service_names.entry(n.clone()).or_default().push(i);
                    }
                }
            }
            // 账号归并键与展示名（两者都空时回退服务名，避免所有空账号堆进一个桶）
            let id = svc.account.id.trim();
            let name = svc.account.name.trim();
            let mut key = if id.is_empty() {
                name.to_string()
            } else {
                id.to_string()
            };
            let mut display = if name.is_empty() {
                id.to_string()
            } else {
                name.to_string()
            };
            if key.is_empty() {
                key = svc.name.clone();
                display = svc.name.clone();
            }
            let acct_idx = match accounts.iter().position(|a| a.key == key) {
                Some(a) => a,
                None => {
                    accounts.push(AccountUnit {
                        key: key.clone(),
                        display: display.clone(),
                    });
                    accounts.len() - 1
                }
            };
            if !svc.override_model {
                for e in external_names(&svc) {
                    let slots = acct_bare.entry(e).or_default();
                    // 每账号只记一次；归属服务 = 配置顺序第一个提供该名字的服务
                    if !slots.iter().any(|s| s.acct == acct_idx) {
                        slots.push(AcctName {
                            acct: acct_idx,
                            svc: i,
                            published: true,
                        });
                    }
                }
            }
            svc_owner.push((acct_idx, svc.override_model));
            if !svc.auth_token.is_empty() && !token_set.contains(&svc.auth_token) {
                token_set.push(svc.auth_token.clone());
            }
        }
        // 兜底服务 = 配置顺序第一个非钉选服务（钉选服务会忽略客户端模型名，不能拿来透传）
        let mut passthrough: Vec<Option<usize>> = vec![None; accounts.len()];
        for (i, (a, pinned)) in svc_owner.iter().enumerate() {
            if !pinned && passthrough[*a].is_none() {
                passthrough[*a] = Some(i);
            }
        }
        // 账号上游模型列表（账号聚合的名字来源）：该账号的服务没发布的名字，挂到它的
        // 兜底转发目标（第一个非钉选服务；没有服务的账号 = 账号直达服务）。发布名优先。
        for (a, unit) in accounts.iter().enumerate() {
            let Some(names) = upstream.get(&unit.key) else {
                continue;
            };
            let Some(target) = passthrough.get(a).copied().flatten() else {
                tracing::warn!(
                    "[ENTRY] 账号 '{}' 没有可转发的服务，忽略其 {} 个上游模型",
                    unit.display,
                    names.len()
                );
                continue;
            };
            for n in names {
                let n = n.trim();
                if n.is_empty() {
                    continue;
                }
                let slots = acct_bare.entry(n.to_string()).or_default();
                if !slots.iter().any(|s| s.acct == a) {
                    slots.push(AcctName {
                        acct: a,
                        svc: target,
                        published: false,
                    });
                }
            }
        }
        let acct_name_sets: Vec<std::collections::HashSet<String>> = {
            let mut sets: Vec<std::collections::HashSet<String>> =
                (0..accounts.len()).map(|_| Default::default()).collect();
            for (e, slots) in &acct_bare {
                for s in slots {
                    sets[s.acct].insert(e.clone());
                }
            }
            sets
        };
        // 提供方指定：重名裸名收窄到指定账号（占用裸名），其余账号仍可经 账号名/模型名 调用。
        // 值匹配优先级：账号 id → 账号显示名 → 服务 id → 服务显示名（折算所属账号）；都不匹配则忽略。
        for (model, prov) in providers {
            let Some(slots) = acct_bare.get_mut(model) else {
                continue;
            };
            if slots.len() <= 1 {
                continue;
            }
            let owner = slots
                .iter()
                .copied()
                .find(|&s| accounts[s.acct].key == *prov || accounts[s.acct].display == *prov)
                .or_else(|| {
                    slots.iter().copied().find(|&s| {
                        let svc = states[s.svc]
                            .service
                            .read()
                            .unwrap_or_else(|e| e.into_inner());
                        svc.id == *prov || svc.name == *prov
                    })
                });
            if let Some(o) = owner {
                *slots = vec![o];
            }
        }
        if !token_override.is_empty() {
            token_set = vec![token_override.to_string()];
        }
        // 候选全集：先钉选服务的服务名（只有钉选式能用服务名调用），再每个对外名
        // （歧义裸名展开为 账号名/模型名 形式）；内部 id（svc-*）可路由但不作为候选。
        // 非钉选服务的服务名**不列入**：入口会把它判成「是服务名而不是模型名」，
        // 列出去等于在 /v1/models 里挂一个调不通的名字。
        let mut candidates: Vec<String> = Vec::new();
        for (name, idxs) in &service_names {
            if name.starts_with("svc-") || candidates.contains(name) {
                continue;
            }
            if idxs.iter().any(|&i| {
                states[i]
                    .service
                    .read()
                    .unwrap_or_else(|e| e.into_inner())
                    .override_model
            }) {
                candidates.push(name.clone());
            }
        }
        let mut bare_sorted: Vec<(&String, &Vec<AcctName>)> = acct_bare.iter().collect();
        bare_sorted.sort_by(|a, b| a.0.cmp(b.0));
        for (e, slots) in bare_sorted {
            if slots.len() == 1 {
                if !candidates.contains(e) {
                    candidates.push(e.clone());
                }
            } else {
                for s in slots {
                    let c = format!("{}/{}", accounts[s.acct].display, e);
                    if !candidates.contains(&c) {
                        candidates.push(c);
                    }
                }
            }
        }
        // 白名单（entry.models）非空 = 入口的对外名集合由它说了算：/v1/models 原样列出它、
        // 路由只认它。条目不要求某个服务已发布 —— 没发布的名字走账号兜底归属（Route::Passthrough）。
        let (candidates, whitelist) = if cfg.models.is_empty() {
            (candidates, None)
        } else {
            let mut list: Vec<String> = Vec::new();
            for name in &cfg.models {
                if !name.is_empty() && !list.contains(name) {
                    list.push(name.clone());
                }
            }
            // 主模型恒放行（对齐服务层 apply_model_policy）
            if !cfg.model.is_empty() && !list.contains(&cfg.model) {
                list.push(cfg.model.clone());
            }
            let wl: std::collections::HashSet<String> = list.iter().cloned().collect();
            (list, Some(wl))
        };
        Self {
            states,
            token_set,
            service_names,
            accounts,
            acct_bare,
            acct_name_sets,
            candidates,
            whitelist,
            passthrough,
            model: cfg.model.clone(),
            override_model: cfg.override_model,
        }
    }

    fn svc_display(&self, i: usize) -> String {
        self.states[i]
            .service
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .name
            .clone()
    }

    fn acct_display(&self, a: usize) -> &str {
        &self.accounts[a].display
    }

    /// 歧义裸名清单（跨账号重名）：(模型名, 提供账号显示名列表)，确定性排序。
    pub fn ambiguous_names(&self) -> Vec<(String, Vec<String>)> {
        let mut out: Vec<(String, Vec<String>)> = self
            .acct_bare
            .iter()
            .filter(|(_, slots)| slots.len() > 1)
            .map(|(k, slots)| {
                (
                    k.clone(),
                    slots
                        .iter()
                        .map(|s| self.accounts[s.acct].display.clone())
                        .collect(),
                )
            })
            .collect();
        out.sort_by(|a, b| a.0.cmp(&b.0));
        out
    }

    /// 服务当前配置的拷贝（适配时按请求改写副本，不落库）。
    pub fn service(&self, i: usize) -> Service {
        self.states[i]
            .service
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// 路由目标的规范对外名（白名单口径）：钉选服务 = 服务显示名；唯一裸名 = 裸名；
    /// 跨账号重名 = `账号显示名/裸名`（与 candidates 的构造口径一致）。
    fn canonical_name(&self, route: &Route) -> String {
        match route {
            Route::Pinned(i) => {
                let svc = self.service(*i);
                if svc.name.is_empty() {
                    svc.id
                } else {
                    svc.name
                }
            }
            Route::Named(i, ext) => match self.acct_bare.get(ext) {
                Some(slots) if slots.len() > 1 => slots
                    .iter()
                    .find(|s| s.svc == *i)
                    .map(|s| format!("{}/{}", self.accounts[s.acct].display, ext))
                    .unwrap_or_else(|| ext.clone()),
                _ => ext.clone(),
            },
            Route::Passthrough(_, ext) => ext.clone(),
        }
    }

    /// 请求串是否在 entry.models 白名单内（白名单未启用恒 false：兜底归属只在白名单模式下生效）
    fn entry_allows(&self, requested: &str) -> bool {
        self.whitelist
            .as_ref()
            .map(|w| w.contains(requested))
            .unwrap_or(false)
    }

    /// 该账号能否兜底转发这个名字（白名单模式下，名字没有任何服务发布时按账号归属落到
    /// 它的兜底服务）：请求串或余下部分任一在 entry.models 内即可。
    fn entry_passthrough(&self, acct: usize, requested: &str, rest: &str) -> Option<usize> {
        if !(self.entry_allows(requested) || self.entry_allows(rest)) {
            return None;
        }
        self.passthrough.get(acct).copied().flatten()
    }
}

// ---------------------------------------------------------------------------
// 运行态装配（启动与热重载共用同一条路径）
// ---------------------------------------------------------------------------

/// 装配入口运行态：参与账号 → 转发单元 → 上游模型名 → 名字表。
///
/// - 参与账号：`cfg.accounts` 为空 = 全部已配置账号（动态全集，不做启动快照）
/// - 转发单元：参与账号下 enabled 的普通服务；没有非钉选服务的账号合成"账号直达"
/// - 名字来源：各参与账号上游 `/models`（单账号失败回退该账号的服务发布名）
async fn assemble_entry_state(
    engine: &Arc<EngineState>,
    cfg: &EntrySettings,
) -> anyhow::Result<Arc<EntryState>> {
    let cfg_raw: Value = std::fs::read_to_string(&engine.config_path)
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_else(|| json!({}));
    let top_token = cfg_raw
        .get("auth_token")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_string();

    let accounts = crate::pick_accounts(
        o2a_config::load_accounts_at(&engine.config_path),
        &cfg.accounts,
    );
    // 普通服务（入口自身不参与转发单元的装载），再按参与账号收窄。
    let services: Vec<Service> =
        crate::select_services(o2a_config::load_config_at(&engine.config_path), None)
            .into_iter()
            .filter(|s| !s.is_entry())
            .collect();
    let members = crate::pick_by_accounts(services, &cfg.accounts);
    let upstream = fetch_upstream_names(&accounts).await;
    let directs = account_direct_services(&accounts, &members, &top_token);

    let mut states: Vec<Arc<ServiceState>> = Vec::new();
    for svc in &members {
        tracing::info!(
            "入口装载: {} mode={} model={}",
            svc.name,
            svc.mode().as_str(),
            svc.model
        );
        states.push(engine.build_service_state(svc.clone()));
    }
    for d in directs {
        tracing::info!("入口装载(账号直达): {}", d.name);
        states.push(engine.build_service_state(d));
    }
    let es = Arc::new(EntryState::build_with(states, accounts, upstream, cfg));
    // 重名检测提示（启用门禁在桌面端；引擎侧把歧义裸名打出来）
    for (name, accounts) in es.ambiguous_names() {
        tracing::warn!(
            "[重名检测] 裸名 '{name}' 由 {} 个账号提供（{}）；入口调用需用 账号名/{name}",
            accounts.len(),
            accounts.join(", ")
        );
    }
    tracing::info!(
        "[ENTRY] 装配完成：{} 个转发单元 / {} 个对外名",
        es.states.len(),
        es.candidates.len()
    );
    Ok(es)
}

/// 由入口服务装配可运行的入口实例（`state::start_service` 调用）。
///
/// 入口服务是唯一事实来源：参与账号、白名单、主模型、重名收窄都从它的字段来，
/// 顶层 `entry` 块只在配置加载期被编译成这条服务。
pub async fn build_entry_app(
    engine: &Arc<EngineState>,
    entry_svc: &Service,
) -> anyhow::Result<Arc<EntryApp>> {
    let mut cfg = EntrySettings::from_service(entry_svc);
    // 启动参数 `--entry-accounts` 仅在配置未指定参与账号时作为兜底。
    if cfg.accounts.is_empty() && !engine.entry_cli_members.is_empty() {
        cfg.accounts = engine.entry_cli_members.clone();
    }
    let port = cfg.port;
    let es = assemble_entry_state(engine, &cfg).await?;
    // 热重载兜底只保留启动参数：配置里的参与账号留空 = 全部账号的动态全集，
    // 不能把构建时那份配置快照固化下来（否则新增/改名账号永远进不来）。
    Ok(EntryApp::new(
        es,
        engine.clone(),
        engine.entry_cli_members.clone(),
        port,
        (entry_svc.id.clone(), entry_svc.name.clone()),
    ))
}

// ---------------------------------------------------------------------------
// 入站协议与上游协议适配
// ---------------------------------------------------------------------------

/// 入站协议（由路径 + 请求体形状判定，顺序即契约）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Proto {
    Anthropic,
    Chat,
    Responses,
}

impl Proto {
    pub fn as_str(self) -> &'static str {
        match self {
            Proto::Anthropic => "anthropic-messages",
            Proto::Chat => "openai-chat",
            Proto::Responses => "openai-responses",
        }
    }
}

/// 从路径（首选）与请求体形状（无路径线索时）判定入站协议。
pub fn proto_of(path: &str, payload: &Value) -> Proto {
    let p = path.to_ascii_lowercase();
    if p.contains("/messages") {
        return Proto::Anthropic; // /v1/messages、/v1/messages/count_tokens、/anthropic/v1/messages
    }
    if p.contains("/responses") {
        return Proto::Responses;
    }
    if p.contains("/completions") || p.contains("/chat") {
        return Proto::Chat;
    }
    // 无路径线索（自定义端点）：按请求体形状，复用 detect_client 的判定族
    if payload.get("input").is_some() && payload.get("messages").is_none() {
        return Proto::Responses;
    }
    if o2a_convert::detect_client(path, Some(payload)) == "anthropic" {
        return Proto::Anthropic;
    }
    Proto::Chat
}

/// 上游协议能力 → (分派模式, 声明 api)。Err = 该账号的上游协议接不了这种入站协议。
fn target(svc: &Service, proto: Proto) -> Result<(DispatchMode, OpenaiApi), ResolveError> {
    let has_openai = !svc.account.openai_url.is_empty();
    let has_anthropic = matches!(svc.kind(), AccountKind::Anthropic | AccountKind::Both);
    let resp_upstream = svc.upstream_api == UpstreamApi::OpenaiResponses;
    match proto {
        Proto::Anthropic => {
            // 原生 Anthropic 端点可用，且服务没有明确声明「走 OpenAI chat 上游」→ 直连透传
            if has_anthropic && svc.api != Some(OpenaiApi::OpenaiCompletions) {
                return Ok((DispatchMode::Direct, OpenaiApi::AnthropicMessages));
            }
            if !has_openai {
                return Err(err(
                    StatusCode::BAD_REQUEST,
                    format!(
                        "服务 '{}' 的账号没有可用端点（openai_url / anthropic_url 均为空），无法接 Anthropic /v1/messages",
                        svc.name
                    ),
                ));
            }
            if resp_upstream {
                return Err(err(
                    StatusCode::BAD_REQUEST,
                    format!(
                        "服务 '{}' 的上游是 OpenAI Responses 协议，没有 Anthropic→Responses 的请求转换；\
                         该服务请改用 /v1/responses，或把模型挂到 chat 上游的服务上",
                        svc.name
                    ),
                ));
            }
            Ok((DispatchMode::Claude, OpenaiApi::AnthropicMessages))
        }
        Proto::Chat => {
            if !has_openai {
                return Err(err(
                    StatusCode::BAD_REQUEST,
                    format!(
                        "服务 '{}' 的账号没有 OpenAI 端点，无法接 /v1/chat/completions",
                        svc.name
                    ),
                ));
            }
            if resp_upstream {
                return Err(err(
                    StatusCode::BAD_REQUEST,
                    format!(
                        "服务 '{}' 的上游只接受 OpenAI Responses 协议，没有 Chat→Responses 的请求转换；\
                         请改用 /v1/responses",
                        svc.name
                    ),
                ));
            }
            Ok((DispatchMode::Codex, OpenaiApi::OpenaiCompletions))
        }
        Proto::Responses => {
            if !has_openai {
                return Err(err(
                    StatusCode::BAD_REQUEST,
                    format!(
                        "服务 '{}' 的账号没有 OpenAI 端点，无法接 /v1/responses",
                        svc.name
                    ),
                ));
            }
            Ok((DispatchMode::Codex, OpenaiApi::OpenaiResponses))
        }
    }
}

/// 按入站协议适配服务副本。
///
/// **只在需要时改写**：服务自身解析出的模式已匹配、且 codex 分支选择正确时原样返回，
/// 保证「入口 ≡ 独立端口直连」在共同支持的路由上语义等价。
pub(crate) fn adapt(
    svc: &Service,
    path: &str,
    payload: &Value,
    proto: Proto,
) -> Result<Service, ResolveError> {
    let (mode, api) = target(svc, proto)?;
    let already = o2a_convert::resolve_mode(svc, path, Some(payload));
    // codex 分支选择：api=openai-responses 才是 Responses 入站；chat 入站不能被它接走
    let branch_ok = match proto {
        Proto::Anthropic => true,
        Proto::Chat => svc.api != Some(OpenaiApi::OpenaiResponses),
        Proto::Responses => svc.api != Some(OpenaiApi::OpenaiCompletions),
    };
    if already == Some(mode) && branch_ok {
        return Ok(svc.clone());
    }
    let mut out = svc.clone();
    out.api = Some(api);
    out.mode_override = Some(mode);
    Ok(out)
}

// ---------------------------------------------------------------------------
// 名字解析
// ---------------------------------------------------------------------------

/// 解析结果。
pub(crate) enum Route {
    /// 钉选形式：模型字段原样交给服务自身策略（clamp / 别名 / 白名单）
    Pinned(usize),
    /// 命名空间或唯一裸名：ext 为该服务的对外名，转发前写回 payload["model"]
    Named(usize, String),
    /// 兜底转发：名字没有被该账号的服务发布（白名单声明放行、或只存在于上游模型列表）
    /// 时按账号归属落到兜底服务（无服务的账号 = 账号直达服务）；转发副本跳过服务层
    /// 模型策略（见 [`passthrough_copy`]），否则会被 `apply_model_policy` 二次拦下
    /// 并改写客户端请求的名字。
    Passthrough(usize, String),
}

/// 解析失败（handler 转 HTTP 响应；测试断言用）。
#[derive(Debug)]
pub(crate) struct ResolveError {
    pub status: StatusCode,
    pub message: String,
}

fn err(status: StatusCode, message: String) -> ResolveError {
    ResolveError { status, message }
}

/// 最接近候选：先按「同首段前缀」再按长度差，各档内保持全集顺序（确定性）。
fn closest(m: &str, candidates: &[String], n: usize) -> Vec<String> {
    let head = m.split('/').next().unwrap_or(m);
    let mut scored: Vec<(u8, usize, usize)> = candidates
        .iter()
        .enumerate()
        .map(|(i, c)| {
            let c_head = c.split('/').next().unwrap_or(c);
            let near = (c.starts_with(head) || head.starts_with(c_head)) as u8;
            (1 - near, c.len().abs_diff(m.len()), i)
        })
        .collect();
    scored.sort();
    scored
        .into_iter()
        .take(n)
        .map(|(_, _, i)| candidates[i].clone())
        .collect()
}

fn candidates_message(es: &EntryState, m: &str, extra: Option<String>) -> ResolveError {
    let sample = closest(m, &es.candidates, 3).join(", ");
    let msg = match extra {
        Some(e) => format!("{e} closest candidates: {sample}"),
        None => format!("unknown model '{m}'. closest candidates: {sample}"),
    };
    err(StatusCode::BAD_REQUEST, msg)
}

/// 名字解析 + 聚合白名单门禁：解析出的目标（canonical 对外名）必须在 entry.models 内。
///
/// 按**目标**而非请求字符串判定，所以 `deepseek`、`aliyun/deepseek`、`oc-go/deepseek`
/// 三种写法算同一条目 —— 勾一次，三种调用方式同时放行 / 同时拒绝。
pub(crate) fn resolve(es: &EntryState, model: &str) -> Result<Route, ResolveError> {
    let route = resolve_raw(es, model)?;
    let Some(wl) = &es.whitelist else {
        return Ok(route);
    };
    // 目标名（canonical）或请求串任一命中即放行：白名单条目可能写成「账号名/模型名」
    // 整串（目标名是裸名时靠请求串命中），也可能写成裸名（目标名带前缀时靠裸名命中）——
    // 三种写法按同一条目处理。想只放行重名里的一个账号，把条目写成 账号名/模型名。
    let name = es.canonical_name(&route);
    // 钉选服务兼容历史写法：白名单里填服务 id 也算命中
    let pinned_id_ok = matches!(&route, Route::Pinned(i) if wl.contains(&es.service(*i).id));
    let ext = match &route {
        Route::Named(_, e) | Route::Passthrough(_, e) => Some(e.as_str()),
        _ => None,
    };
    if wl.contains(&name)
        || ext.is_some_and(|e| wl.contains(e))
        || wl.contains(model.trim())
        || pinned_id_ok
    {
        return Ok(route);
    }
    Err(candidates_message(
        es,
        model,
        Some(format!(
            "model '{name}' is not in the entry whitelist (entry.models)."
        )),
    ))
}

/// 整串精确命中账号裸名表（`acct_bare`）时的模型名路由：`None` = 未命中，继续后续步骤。
///
/// 与第 ④ 步（裸名账号级唯一匹配）同一口径，抽成小函数复用，避免两处判断走样：
/// 该账号发布了这个名字 → 归属服务直连（`Named`）；只在上游模型列表里 → 兜底转发
/// （`Passthrough`）；跨账号重名 → 400 + `账号名/模型名` 候选（不猜账号）。
fn bare_route(es: &EntryState, m: &str) -> Option<Result<Route, ResolveError>> {
    match es.acct_bare.get(m) {
        Some(slots) if slots.len() == 1 => Some(Ok(if slots[0].published {
            Route::Named(slots[0].svc, m.to_string())
        } else {
            Route::Passthrough(slots[0].svc, m.to_string())
        })),
        Some(slots) => {
            let alts: Vec<String> = slots
                .iter()
                .map(|s| format!("{}/{}", es.acct_display(s.acct), m))
                .collect();
            Some(Err(err(
                StatusCode::BAD_REQUEST,
                format!(
                    "model '{m}' is ambiguous ({} accounts); use one of: {}",
                    slots.len(),
                    alts.join(", ")
                ),
            )))
        }
        None => None,
    }
}

/// §4.4 名字解析（顺序即契约，见模块文档）。
pub(crate) fn resolve_raw(es: &EntryState, model: &str) -> Result<Route, ResolveError> {
    let m = model.trim();
    if m.is_empty() {
        return Err(err(StatusCode::BAD_REQUEST, "missing model".into()));
    }
    // 0) 整串精确命中账号裸名表 → 一律按模型名解析。
    //    该字符串是某个账号已发布的真实模型名时，不得被服务名匹配抢走：钉选服务名会变成
    //    Pinned（客户端要的模型被忽略），非钉选服务名会被判成「是服务名而不是模型名」。
    if let Some(r) = bare_route(es, m) {
        return r;
    }
    // 1) 整串精确命中服务名/id
    if let Some(idxs) = es.service_names.get(m) {
        if idxs.len() == 1 {
            let svc = es.service(*idxs.first().unwrap());
            // 钉选式：模型名本来就被忽略，按服务名调用是它的正常用法
            if svc.override_model {
                return Ok(Route::Pinned(idxs[0]));
            }
            // 非钉选式：服务名不是模型名。入口路径不做静默改写（§4.3 / D2）——
            // 若该字符串本身也是这个服务的对外名（服务名与模型名重名），按模型名走。
            let names = external_names(&svc);
            if names.iter().any(|n| n == m) {
                return Ok(Route::Named(idxs[0], m.to_string()));
            }
            return Err(err(
                StatusCode::BAD_REQUEST,
                format!(
                    "'{m}' 是服务名而不是模型名（服务 '{}' 不是钉选式）。可用模型: {}",
                    svc.name,
                    names.join(", ")
                ),
            ));
        }
        let names: Vec<String> = idxs.iter().map(|&i| es.svc_display(i)).collect();
        return Err(err(
            StatusCode::BAD_REQUEST,
            format!("service name '{m}' is ambiguous: {}", names.join(", ")),
        ));
    }
    // 2) 服务名 + "/" 最长前缀 → 命名空间形式；多个命中必须报错（不猜）。
    // rest 校验失败不立即报错（见下方 pending）：账号名可能与服务名同名，账号前缀仍可解析。
    let mut pending: Option<ResolveError> = None;
    let mut hits: Vec<(usize, usize, String)> = Vec::new(); // (前缀长度, 服务下标, 余下对外名)
    for (name, idxs) in &es.service_names {
        let with_sep = format!("{name}/");
        if let Some(rest) = m.strip_prefix(with_sep.as_str()) {
            for &i in idxs {
                hits.push((name.len(), i, rest.to_string()));
            }
        }
    }
    if !hits.is_empty() {
        hits.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)).then(a.2.cmp(&b.2)));
        let best_len = hits[0].0;
        let unique: Vec<&(usize, usize, String)> =
            hits.iter().filter(|(l, _, _)| *l == best_len).collect();
        if unique.len() > 1 {
            let names: Vec<String> = unique.iter().map(|(_, i, _)| es.svc_display(*i)).collect();
            return Err(err(
                StatusCode::BAD_REQUEST,
                format!("ambiguous service prefix in '{m}': {}", names.join(", ")),
            ));
        }
        let (_, idx, rest) = unique[0];
        // §4.4 第 6 条：余下部分必须在该服务的对外名集合内
        let svc = es.service(*idx);
        let allowed = if svc.override_model {
            vec![svc.model.clone()]
        } else {
            external_names(&svc)
        };
        if !allowed.iter().any(|a| a == rest) {
            // 服务前缀命中但 rest 不在该服务对外名集合内：不立即报错（账号名可能与服务名同名，
            // 账号前缀形式仍可解析），先继续尝试账号前缀与裸名；都不命中才返回该错误。
            pending = Some(candidates_message(
                es,
                rest,
                Some(format!(
                    "model '{rest}' is not offered by service '{}'.",
                    svc.name
                )),
            ));
        } else {
            return Ok(Route::Named(*idx, rest.clone()));
        }
    }
    // 3) 账号名 + "/" 最长前缀 → 账号命名空间（聚合单位 = 账号）；同长多命中报错（不猜）。
    //    余下部分必须在该账号对外名集合内（不在 → 400 + 候选，不落回裸名匹配）。
    let mut acct_hits: Vec<(usize, usize, String)> = Vec::new(); // (前缀长度, 账号下标, 余下对外名)
    for (a, acct) in es.accounts.iter().enumerate() {
        for label in [&acct.display, &acct.key] {
            let with_sep = format!("{label}/");
            if let Some(rest) = m.strip_prefix(with_sep.as_str()) {
                acct_hits.push((label.len(), a, rest.to_string()));
            }
        }
    }
    if !acct_hits.is_empty() {
        acct_hits.sort_by(|x, y| y.0.cmp(&x.0).then(x.1.cmp(&y.1)).then(x.2.cmp(&y.2)));
        let best_len = acct_hits[0].0;
        let mut seen = std::collections::HashSet::new();
        let unique: Vec<&(usize, usize, String)> = acct_hits
            .iter()
            .filter(|(l, _, _)| *l == best_len)
            .filter(|(_, a, _)| seen.insert(*a))
            .collect();
        if unique.len() > 1 {
            let names: Vec<String> = unique
                .iter()
                .map(|(_, a, _)| es.acct_display(*a).to_string())
                .collect();
            return Err(err(
                StatusCode::BAD_REQUEST,
                format!("ambiguous account prefix in '{m}': {}", names.join(", ")),
            ));
        }
        let (_, a, rest) = unique[0];
        if !es.acct_name_sets[*a].contains(rest) {
            // entry.models 声明了该名字但该账号没有任何服务发布它 → 按账号归属落到兜底服务
            if let Some(svc) = es.entry_passthrough(*a, m, rest) {
                return Ok(Route::Passthrough(svc, rest.clone()));
            }
            // 账号前缀也失败：若此前服务前缀已命中但校验失败（账号名==服务名场景），
            // 服务前缀优先，返回那个错误；否则按账号口径报错（不落回裸名，审计 S2）。
            return Err(pending.take().unwrap_or_else(|| {
                candidates_message(
                    es,
                    rest,
                    Some(format!(
                        "model '{rest}' is not offered by account '{}'.",
                        es.acct_display(*a)
                    )),
                )
            }));
        }
        // 集合成员可能因「providers 指定」收窄而缺席裸名表：该账号仍可按前缀调用
        let slot = es
            .acct_bare
            .get(rest)
            .and_then(|slots| slots.iter().find(|s| s.acct == *a))
            .copied();
        return Ok(match slot {
            // 该账号的服务发布了这个名字 → 归属服务直连；只在上游模型列表里 → 兜底转发
            Some(s) if s.published => Route::Named(s.svc, rest.clone()),
            Some(s) => Route::Passthrough(s.svc, rest.clone()),
            // providers 收窄摘掉了该账号：仍按账号前缀落到它的兜底服务（不猜错账号）
            None => match es.passthrough.get(*a).copied().flatten() {
                Some(t) => Route::Passthrough(t, rest.clone()),
                None => {
                    return Err(pending.take().unwrap_or_else(|| {
                        candidates_message(
                            es,
                            rest,
                            Some(format!(
                                "model '{rest}' is not offered by account '{}'.",
                                es.acct_display(*a)
                            )),
                        )
                    }))
                }
            },
        });
    }
    // 4) 裸名账号级唯一匹配：整串命中裸名表的情况已由第 ⓪ 步（[`bare_route`]）处理并返回，
    //    走到这里 = 裸名表里没有这个名字。先看 entry.models 是否声明了它（按账号归属兜底），
    //    再回退到「服务前缀曾命中但校验失败」的原错误（不猜）
    if es.entry_allows(m) {
        let owners: Vec<usize> = es
            .passthrough
            .iter()
            .enumerate()
            .filter(|(_, s)| s.is_some())
            .map(|(a, _)| a)
            .collect();
        match owners.len() {
            1 => {
                return Ok(Route::Passthrough(
                    es.passthrough[owners[0]].unwrap(),
                    m.to_string(),
                ))
            }
            n if n > 1 => {
                let alts: Vec<String> = owners
                    .iter()
                    .map(|a| format!("{}/{}", es.acct_display(*a), m))
                    .collect();
                return Err(err(
                    StatusCode::BAD_REQUEST,
                    format!(
                        "model '{m}' is not published by any service; {} accounts can serve it, declare one of these in entry.models and call it by that name: {}",
                        n,
                        alts.join(", ")
                    ),
                ));
            }
            _ => {}
        }
    }
    match pending {
        Some(e) => Err(e),
        None => Err(candidates_message(es, m, None)),
    }
}

/// 兜底转发副本：跳过服务层模型策略，客户端请求的名字原样转发。
///
/// 兜底名字必然不在该服务的对外名集合内（`models ∪ models_map 键 ∪ 主模型`，见
/// [`external_names`]）：服务配了任意别名，服务层 `apply_model_policy` 判定的白名单就
/// 「非空」，兜底名落在白名单外被 `ModelPolicy::Clamp` 改写成服务主模型 —— 客户端以为调的是
/// 自己请求的模型，实际换了模型。别名映射也因同一理由不可能命中，故 `models_map` 无需改动；
/// 只清服务级 `models`（本就没有服务级门禁语义）并置 `Passthrough` 让服务层改写短路。
pub(crate) fn passthrough_copy(svc: &mut Service) {
    svc.models.clear();
    svc.model_policy = ModelPolicy::Passthrough;
}

/// 统一入口错误体：同时兼容 Anthropic / OpenAI 客户端解析（对齐 auth::error_response 形态）。
fn entry_error(e: ResolveError) -> Response {
    (
        e.status,
        [(axum::http::header::CONTENT_TYPE, "application/json")],
        serde_json::to_vec(&json!({
            "type": "error",
            "error": {"type": "invalid_request_error", "message": e.message},
        }))
        .unwrap_or_default(),
    )
        .into_response()
}

// ---------------------------------------------------------------------------
// 运行态（名字表热替换）
// ---------------------------------------------------------------------------

/// 入口运行态：名字表可整体热替换（`/_reload`），监听端口本身不变。
pub struct EntryApp {
    inner: RwLock<Arc<EntryState>>,
    reload: Option<ReloadCtx>,
    port: u16,
    /// 入口身份（服务 id + 显示名）：统计落 entry 维度、日志与响应标注用。
    /// 重载时按磁盘上的入口服务刷新（id 稳定，名称可改）。
    identity: RwLock<(String, String)>,
}

struct ReloadCtx {
    engine: Arc<EngineState>,
    /// 参与聚合的账号（桌面端启动时按已配置账号传入；空 = 全部）
    accounts: Vec<String>,
}

impl EntryApp {
    /// 静态入口（仅测试用：无热重载上下文）。
    #[cfg(test)]
    pub fn stateless(es: Arc<EntryState>) -> Arc<Self> {
        Arc::new(Self {
            inner: RwLock::new(es),
            reload: None,
            port: 0,
            identity: RwLock::new((String::new(), String::new())),
        })
    }

    /// 可热重载的入口（由入口服务装配时使用）。
    ///
    /// `identity` = 入口服务的 (id, 显示名)，随请求写入统计的入口维度。
    pub fn new(
        es: Arc<EntryState>,
        engine: Arc<EngineState>,
        accounts: Vec<String>,
        port: u16,
        identity: (String, String),
    ) -> Arc<Self> {
        let port = if port > 0 { port } else { DEFAULT_ENTRY_PORT };
        Arc::new(Self {
            inner: RwLock::new(es),
            reload: Some(ReloadCtx { engine, accounts }),
            port,
            identity: RwLock::new(identity),
        })
    }

    /// 当前名字表（每请求取一次；重载期间的请求仍走旧表，天然无锁竞争）。
    pub fn state(&self) -> Arc<EntryState> {
        self.inner.read().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// 真实监听端口（绑定后由装配方写入；0 = 未指定，按缺省端口）。
    pub fn port(&self) -> u16 {
        self.port
    }

    /// 重载上下文里的引擎（无热重载的静态实例返回 None）。
    pub fn engine(&self) -> Option<Arc<EngineState>> {
        self.reload.as_ref().map(|c| c.engine.clone())
    }

    /// 用另一份已装配好的运行态就地替换名字表与身份。
    ///
    /// 热重载的提交阶段调用：正在服务的 router 持有本实例的 Arc，替换实例本身
    /// 不会影响它，必须把新表装进同一个实例（在途请求仍按各自持有的旧 Arc 收尾）。
    pub fn install_state(&self, other: &EntryApp) {
        *self.inner.write().unwrap_or_else(|e| e.into_inner()) = other.state();
        *self.identity.write().unwrap_or_else(|e| e.into_inner()) = other.identity();
    }

    /// 入口身份 (id, 显示名)；未命名时 id 兜底。
    pub fn identity(&self) -> (String, String) {
        self.identity
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// 按磁盘上的最新 config.json 重建服务状态与名字表并原子切换。
    ///
    /// 端口绑定不在重载范围（监听 socket 已建立）：端口变更只告警，
    /// 由服务的换端口重启路径落地（`kind = entry` 与普通服务同一套 diff）。
    pub async fn reload(&self) -> anyhow::Result<usize> {
        let Some(ctx) = &self.reload else {
            anyhow::bail!("该入口实例不支持热重载");
        };
        let cfg_raw: Value = std::fs::read_to_string(&ctx.engine.config_path)
            .ok()
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_else(|| json!({}));
        // 重载基准 = 磁盘上那条入口服务（顶层 `entry` 块已在加载期编译成服务）。
        let entry_svc = o2a_config::load_config_at(&ctx.engine.config_path)
            .into_iter()
            .find(|s| s.is_entry());
        let mut entry_cfg = match &entry_svc {
            Some(svc) => EntrySettings::from_service(svc),
            None => o2a_config::resolve_entry_settings(&cfg_raw),
        };
        if entry_cfg.accounts.is_empty() && !ctx.accounts.is_empty() {
            entry_cfg.accounts = ctx.accounts.clone();
        }
        if let Some(svc) = &entry_svc {
            *self.identity.write().unwrap_or_else(|e| e.into_inner()) =
                (svc.id.clone(), svc.name.clone());
        }
        if entry_cfg.port != self.port {
            tracing::warn!(
                "[ENTRY] 端口 {} → {}：端口变更需换端口重启（本次仍监听 {}）",
                self.port,
                entry_cfg.port,
                self.port
            );
        }
        let es = assemble_entry_state(&ctx.engine, &entry_cfg).await?;
        let n = es.states.len();
        let names = es.candidates.len();
        *self.inner.write().unwrap_or_else(|e| e.into_inner()) = es;
        tracing::info!("[ENTRY] 热重载完成：{n} 个转发单元 / {names} 个对外名");
        Ok(n)
    }
}

// ---------------------------------------------------------------------------
// GET 端点
// ---------------------------------------------------------------------------

/// 请求方是不是 Anthropic 形状（Claude Code / pi-anthropic 会带 `anthropic-version`）。
fn wants_anthropic_shape(headers: &HeaderMap, _query: Option<&str>) -> bool {
    if headers.contains_key("anthropic-version") {
        return true;
    }
    headers.contains_key("x-api-key") && !headers.contains_key(header::AUTHORIZATION)
}

/// `/v1/models` 双形状（§4.9）：Anthropic 形状给 Claude Code 这类网关模型发现，
/// OpenAI 形状给其余客户端。
///
/// 注意：Claude Code 的发现过滤器只保留 id 里含 `claude` / `anthropic` 的条目，
/// 所以要让它下拉可见，需给对应服务的 `models_map` 加一个含 `claude` 的别名键
/// （别名本来就是「接客户端固定发的名字」的机制，零新增配置）。
fn models_response(es: &EntryState, anthropic: bool) -> Response {
    if anthropic {
        let created_at = chrono::Utc::now().format("%Y-%m-%dT%H:%M:%SZ").to_string();
        let data: Vec<Value> = es
            .candidates
            .iter()
            .map(|id| {
                json!({
                    "type": "model",
                    "id": id,
                    "display_name": id,
                    "created_at": created_at,
                })
            })
            .collect();
        json_response(
            &json!({
                "data": data,
                "has_more": false,
                "first_id": es.candidates.first(),
                "last_id": es.candidates.last(),
            }),
            StatusCode::OK,
        )
    } else {
        json_response(
            &json!({
                "object": "list",
                "data": es.candidates.iter()
                    .map(|c| json!({"id": c, "object": "model"}))
                    .collect::<Vec<_>>(),
            }),
            StatusCode::OK,
        )
    }
}

/// 聚合级任务快照：任一参与服务有在途流即 active（悬浮窗/状态条驱动）。
fn status_response(app: &EntryApp, es: &EntryState) -> Response {
    let mut active = false;
    let mut streams = 0i64;
    for st in &es.states {
        let t = st.task_snapshot();
        active |= t.active;
        streams += t.active_streams;
    }
    let (id, name) = app.identity();
    json_response(
        &json!({
            "active": active,
            "active_streams": streams,
            // 运行事实：真实监听端口与装载计数（桌面端据此显示与对账，
            // 不再用配置里的端口猜）
            "mode": "entry",
            "port": app.port(),
            "entry_id": id,
            "entry_name": name,
            "services": es.states.len(),
            "names": es.candidates.len(),
            "selectable": true,
        }),
        StatusCode::OK,
    )
}

// ---------------------------------------------------------------------------
// 路由
// ---------------------------------------------------------------------------

pub fn build_router(app: Arc<EntryApp>) -> Router {
    Router::new()
        .route("/", any(handle_entry))
        .route("/{*tail}", any(handle_entry))
        .layer(DefaultBodyLimit::max(MAX_BODY_SIZE))
        .with_state(app)
}

async fn handle_entry(State(app): State<Arc<EntryApp>>, req: Request) -> Response {
    let es = app.state();
    let method = req.method().clone();
    let path = req.uri().path().to_string();
    let query = req.uri().query().map(|q| q.to_string());
    let headers = req.headers().clone();

    if path == "/health" {
        let (id, name) = app.identity();
        return json_response(
            &json!({
                "status": "ok",
                "mode": "entry",
                "port": app.port(),
                "entry_id": id,
                "entry_name": name,
                "services": es.states.len(),
                "names": es.candidates.len(),
            }),
            StatusCode::OK,
        );
    }
    // 一份凭证：匹配任一服务 auth_token 即放行（管理端点同样在鉴权之后）
    if !es.token_set.is_empty() {
        let supplied = auth::extract_client_token(&headers);
        if supplied.is_empty() || !es.token_set.contains(&supplied) {
            return auth::error_response();
        }
    }
    // 热重载：作为服务的入口走引擎级 diff（名字表重建 + 端口变更换绑），
    // 与普通服务同一套语义；静态实例/独立入口进程退化为名字表重载。
    if method == Method::POST && path == "/_reload" {
        let result = match app.engine() {
            Some(engine) => crate::reload::do_reload_result(engine).await,
            None => app.reload().await,
        };
        return match result {
            Ok(n) => json_response(
                &json!({"status": "reloaded", "services": n}),
                StatusCode::OK,
            ),
            Err(e) => json_response(
                &json!({"status": "error", "error": e.to_string()}),
                StatusCode::INTERNAL_SERVER_ERROR,
            ),
        };
    }
    // 定价缓存清理（对齐独立端口 /pricing-reload）
    if method == Method::POST && path == "/pricing-reload" {
        if let Some(st) = es.states.first() {
            if let Some(reg) = &st.stats_registry {
                reg.clear_pricing_cache();
            }
        }
        return json_response(&json!({"status": "pricing reloaded"}), StatusCode::OK);
    }
    if method == Method::GET {
        return match path.as_str() {
            "/models" | "/v1/models" => {
                models_response(&es, wants_anthropic_shape(&headers, query.as_deref()))
            }
            "/status" => status_response(&app, &es),
            // 额度/定价是账号维度，与当前服务无关（§4.6）：入口端口也提供，
            // 这样「仅入口」模式下桌面端仍能取到额度与费用依据。
            "/quota" => match es.states.first() {
                Some(st) => crate::m5_quota::handle_quota(st, query.as_deref()).await,
                None => json_response(&json!({"error": "no service in entry"}), StatusCode::OK),
            },
            "/pricing-meta" => match es.states.first() {
                Some(st) => crate::m5_quota::handle_pricing_meta(st),
                None => json_response(&json!({"error": "no service in entry"}), StatusCode::OK),
            },
            _ => json_response(
                &json!({
                    "status": "ok",
                    "mode": "entry",
                    "services": es.states.len(),
                    "endpoints": ["/v1/messages", "/v1/chat/completions", "/v1/responses",
                                  "/v1/models", "/quota", "/health", "/status"],
                }),
                StatusCode::OK,
            ),
        };
    }
    if method != Method::POST {
        return json_response(
            &json!({"type": "error", "error": {"type": "api_error", "message": "method not allowed"}}),
            StatusCode::METHOD_NOT_ALLOWED,
        );
    }

    let body: Vec<u8> = match axum::body::to_bytes(req.into_body(), MAX_BODY_SIZE).await {
        Ok(b) => b.into(),
        Err(_) => {
            return json_response(
                &json!({"type": "error", "error": {"type": "api_error", "message": "read error"}}),
                StatusCode::BAD_REQUEST,
            )
        }
    };
    let mut payload: Value = match serde_json::from_slice(&body) {
        Ok(p) => p,
        Err(_) => {
            return json_response(
                &json!({"type": "error", "error": {"type": "api_error", "message": "invalid json"}}),
                StatusCode::BAD_REQUEST,
            )
        }
    };
    let model = payload
        .get("model")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    // 主模型策略（对齐单层服务）：override_model 开 = 忽略客户端模型名、一律钉主模型；
    // 关 = 按名路由，主模型只在客户端没传模型名时兜底。
    let want = if (es.override_model || model.trim().is_empty()) && !es.model.is_empty() {
        es.model.clone()
    } else {
        model.clone()
    };
    let proto = proto_of(&path, &payload);
    let (idx, ext, passthrough) = match resolve(&es, &want) {
        Ok(Route::Pinned(i)) => (i, None, false),
        Ok(Route::Named(i, ext)) => (i, Some(ext), false),
        Ok(Route::Passthrough(i, ext)) => (i, Some(ext), true),
        Err(e) => return entry_error(e),
    };
    let base = es.service(idx);
    let mut adapted = match adapt(&base, &path, &payload, proto) {
        Ok(s) => s,
        Err(e) => return entry_error(e),
    };
    // 入站标记：统计同时记入口维度（entry / entry_id / 原始请求名）与老口径 via，
    // 独立端口直连的记录两者皆无。
    adapted.via_entry = true;
    let (entry_id, entry_name) = app.identity();
    adapted.entry = Some(o2a_config::EntryRef {
        id: entry_id,
        name: entry_name,
        requested_model: model.trim().to_string(),
    });
    if passthrough {
        // 该名字靠 entry.models 声明放行、不在服务自己的对外名里：跳过服务层模型策略
        // （清服务级 models + 置 Passthrough，理由见 [`passthrough_copy`]），
        // 免得被服务层白名单二次拦下后 clamp 成主模型（别名映射与协议适配照旧生效）。
        passthrough_copy(&mut adapted);
    }
    let name = adapted.name.clone();
    let body = match &ext {
        Some(ext) => {
            if payload.get("model").and_then(Value::as_str) != Some(ext.as_str()) {
                if let Some(obj) = payload.as_object_mut() {
                    obj.insert("model".into(), Value::String(ext.clone()));
                }
            }
            serde_json::to_vec(&payload).unwrap_or(body)
        }
        None => body,
    };
    let proto_s = proto.as_str();
    match &ext {
        Some(ext) => tracing::info!(
            "[ENTRY] {proto_s} model='{model}' → 服务 '{name}' 对外名 '{ext}' mode={} api={}",
            adapted.mode().as_str(),
            adapted
                .api
                .map(|a| match a {
                    OpenaiApi::AnthropicMessages => "anthropic-messages",
                    OpenaiApi::OpenaiCompletions => "openai-completions",
                    OpenaiApi::OpenaiResponses => "openai-responses",
                })
                .unwrap_or("auto"),
        ),
        None => tracing::info!(
            "[ENTRY] {proto_s} model='{model}' → 服务 '{name}'（钉选）mode={}",
            adapted.mode().as_str()
        ),
    }
    dispatch_request_as(
        es.states[idx].clone(),
        headers,
        &path,
        query.as_deref(),
        body,
        Some(adapted),
    )
    .await
}
