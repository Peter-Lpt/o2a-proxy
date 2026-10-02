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
//! 拉取超时 `entry.upstream_timeout_ms`（缺省 5000ms，夹取 500..60000）；失败账号在装配日志
//! 与 `/status` 的 `upstream_failed` 可见，唯一裸名会额外告警「可能还有没取到列表的提供方」。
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
//! ## 未知 POST 路径
//! 明确不支持的上游端点族（embeddings / audio / images / files / batches / moderations …）
//! 直接 404，不按请求体形状转发；其余未知路径维持「按请求体形状判定」的兼容行为，
//! 但记一条 warn（路径 + 判定结果），不再静默改写。
//! ## 鉴权
//! 一份凭证 —— 请求 token 匹配任一服务的 auth_token 即放行；
//! 全部服务未配置 token 时放行（与独立端口行为一致）。集合非空时逐 token
//! **常量时间**比较（`auth::constant_time_eq`），避免短路比较泄露 token 前缀。
//! ## 参与账号与模型策略（entry.accounts / models / model / override_model）
//! - `entry.accounts`：参与聚合的账号（id 或显示名），空 = 全部；桌面端写入、引擎在
//!   启动与 `/_reload` 时按它过滤账号与服务（`--entry-accounts` 仅作回退）。账号没有
//!   服务照样参与：入口为它合成账号直达服务（`acct-` 前缀，按账号端点 + 密钥转发）。
//! - `entry.models`：聚合层模型白名单（入口的对外名集合由它说了算）。非空时 `/v1/models`
//!   只列**能调通的条目**（条目顺序即返回顺序；解析必然失败的条目剔除并 warn）、模型名路由
//!   只认它；白名单按**解析后的目标**判定 —— 条目与请求都归一成 `(账号, 对外名)` 再比较，
//!   故裸名 / `账号名/模型名` / `服务名/模型名` 三种写法算同一条目（写裸名 = 各账号的同名
//!   目标都放行；写 `账号名/模型名` = 只放行该账号的这个模型，裸名调用只要解析目标就是
//!   该账号同样放行）。
//!   条目不要求某个服务已发布：没发布的名字按**账号归属**落到该账号配置顺序第一个非钉选服务
//!   （`Route::Passthrough`，转发副本清空服务级 `models` 以免被二次拦截）；多账号都能兜底时
//!   要求用 `账号名/模型名` 声明（不猜），错误信息只给配置侧可操作的指引。
//!   主模型恒放行，不必重复写进白名单；`entry.models` 为空时主模型同样出现在 `/v1/models`
//!   并能解析（未发布时按账号归属兜底）。`override_model=true` 时客户端模型名被忽略，
//!   主模型必须能由配置唯一确定：若裸名解析不了，`resolve` 用的内部写法自动退到
//!   `entry.models` 里指向同一模型的 `账号名/模型名` 条目（客户端发不出前缀）。
//! - `entry.providers`：只收窄**裸名**归属（`narrowed`），不裁剪完整的账号裸名表 ——
//!   其余账号仍可经 `账号名/模型名` 调用，并落到真正发布该名字的服务（别名链照常生效）；
//!   值匹配不到账号/服务时 warn 并忽略。

use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, RwLock};
use std::time::Duration;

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

/// `entry.models` 解析后的白名单：条目与请求都归一成同一形状再比较。
///
/// - 裸名条目进 `bare`：各账号的同名目标都放行（历史语义），命中钉选服务名/id 时
///   同时登记 `pinned`
/// - `账号名/对外名` 与 `服务名/对外名` 归一成 `(账号下标, 对外名)` 进 `targets`：
///   前缀是账号名（id 或显示名）按账号认，认不出账号再按服务名折算其所属账号
#[derive(Default)]
struct Whitelist {
    bare: std::collections::HashSet<String>,
    targets: std::collections::HashSet<(usize, String)>,
    pinned: std::collections::HashSet<usize>,
}

impl Whitelist {
    /// 该路由的目标是否被条目覆盖。
    fn allows(&self, es: &EntryState, route: &Route) -> bool {
        match route {
            // 钉选服务：白名单条目写服务名或服务 id 都算命中（历史写法）
            Route::Pinned(i) => {
                self.pinned.contains(i) || {
                    let svc = es.service(*i);
                    self.bare.contains(&svc.name) || self.bare.contains(&svc.id)
                }
            }
            Route::Named(i, ext) | Route::Passthrough(i, ext) => {
                self.bare.contains(ext)
                    || es
                        .svc_acct
                        .get(*i)
                        .is_some_and(|a| self.targets.contains(&(*a, ext.clone())))
            }
        }
    }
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
    /// **保持完整**：providers 收窄只写进 [`EntryState::narrowed`]，这样其余账号仍可经
    /// `账号名/对外名` 调到自己真正的发布服务（而不是退化到它的兜底服务）。
    acct_bare: HashMap<String, Vec<AcctName>>,
    /// providers 收窄后的裸名归属：只影响裸名解析（第 ⓪ 步）与账号级歧义判定。
    narrowed: HashMap<String, AcctName>,
    /// 服务下标 → 账号下标（路由目标归一化用：白名单条目与请求都按账号比对）
    svc_acct: Vec<usize>,
    /// 每个账号的对外名集合（账号前缀解析校验用）
    acct_name_sets: Vec<std::collections::HashSet<String>>,
    /// 可用名字全集（候选提示与 /v1/models 用，确定性顺序；白名单非空时即过滤后的白名单）
    pub candidates: Vec<String>,
    /// 聚合模型白名单（解析后的目标集合）；None = 不限制（entry.models 为空）
    whitelist: Option<Whitelist>,
    /// 每个账号的兜底转发服务下标（配置顺序第一个非钉选服务；没有服务的账号 = 账号直达
    /// 服务）。entry.models 声明的、以及只出现在上游模型列表的名字都按账号归属落到它。
    passthrough: Vec<Option<usize>>,
    /// 聚合主模型（对外名，可空）
    pub model: String,
    /// 主模型的内部解析写法：`override_model=true` 或客户端没传模型名时用它路由。
    /// 裸名解析不了（未发布 + 多账号可兜底）时退到 `entry.models` 里指向同一模型的
    /// `账号名/模型名` 条目 —— 客户端发不出前缀，只能由配置指定提供方。
    primary_spelling: String,
    /// 覆盖客户端模型：true = 忽略客户端模型名，一律按主模型路由
    pub override_model: bool,
    /// 上游模型列表拉取：实际发起拉取的账号数（没有端点或密钥的账号不计入）
    pub upstream_total: usize,
    /// 上游模型列表拉取失败的账号显示名（配置顺序；日志与 `/status` 可见）
    pub upstream_failed: Vec<String>,
    /// 拉取失败的账号归并键（与 `upstream_failed` 同序）：退化留痕判断用，
    /// 与「唯一裸名的既有提供方」比对，避免对不构成退化的名字误报。
    upstream_failed_keys: Vec<String>,
    /// 成功拉到的上游模型名去重总数（跨账号同名只算一个）
    pub upstream_names: usize,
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

/// 上游 `/models` 拉取超时的缺省值与夹取区间（毫秒）：太小会把慢网关误判成失败，
/// 太大则入口启动/热重载被一个坏账号拖住。配置项 `entry.upstream_timeout_ms`。
const UPSTREAM_TIMEOUT_DEFAULT_MS: u64 = 5_000;
const UPSTREAM_TIMEOUT_MIN_MS: u64 = 500;
const UPSTREAM_TIMEOUT_MAX_MS: u64 = 60_000;

/// 从磁盘配置的 `entry.upstream_timeout_ms` 解析拉取超时。
///
/// 缺失 = [`UPSTREAM_TIMEOUT_DEFAULT_MS`]；数值越界夹取到
/// [`UPSTREAM_TIMEOUT_MIN_MS`]..[`UPSTREAM_TIMEOUT_MAX_MS`]；类型非法（字符串 / 负数 /
/// 小数等）告警并按默认值回退 —— 一个笔误的超时值不该让整个入口装配失败。
/// 只在装配时（[`assemble_entry_state`]）解析，热重载走同一条路径，因此也自动生效。
fn upstream_timeout(cfg_raw: &Value) -> Duration {
    let Some(raw) = cfg_raw.pointer("/entry/upstream_timeout_ms") else {
        return Duration::from_millis(UPSTREAM_TIMEOUT_DEFAULT_MS);
    };
    let Some(ms) = raw.as_u64() else {
        tracing::warn!(
            "[ENTRY] entry.upstream_timeout_ms={raw} 非法（需为非负整数毫秒），回退默认 {UPSTREAM_TIMEOUT_DEFAULT_MS}ms"
        );
        return Duration::from_millis(UPSTREAM_TIMEOUT_DEFAULT_MS);
    };
    let clamped = ms.clamp(UPSTREAM_TIMEOUT_MIN_MS, UPSTREAM_TIMEOUT_MAX_MS);
    if clamped != ms {
        tracing::warn!(
            "[ENTRY] entry.upstream_timeout_ms={ms} 超出 [{UPSTREAM_TIMEOUT_MIN_MS}, {UPSTREAM_TIMEOUT_MAX_MS}]，夹取为 {clamped}ms"
        );
    }
    Duration::from_millis(clamped)
}

/// 上游 `/models` 拉取结果：名字表 + 可见性计数（装配日志与 `/status` 用）。
///
/// 拉取失败的账号**缺席** `names`（该账号退回「只认服务发布名」）；失败清单单独带出来，
/// 让日志与 `/status` 能说清「哪个账号没取到」，而不是只剩名字表的静默变化。
pub struct UpstreamFetch {
    /// 账号归并键 → 上游模型名；失败的账号缺席
    pub names: HashMap<String, Vec<String>>,
    /// 实际发起拉取的账号数（没有端点或密钥、压根没发请求的账号不计入）
    pub total: usize,
    /// 拉取失败的账号显示名（配置顺序；供日志与 `/status` 列出）
    pub failed: Vec<String>,
    /// 拉取失败的账号归并键（与 `failed` 同序）：退化留痕时用来排除
    /// 「唯一裸名的既有提供方自己就是失败账号」这种不构成退化的情形。
    pub failed_keys: Vec<String>,
}

/// 账号归并键 → 上游 `/models` 模型名：并发拉取，单账号失败只告警并缺席
/// （该账号退回「只认服务发布名」），不阻塞入口启动。
///
/// `timeout` 由 [`upstream_timeout`] 从 `entry.upstream_timeout_ms` 解析；拉取结束后按账号
/// 汇总一条结论（成功 N / 失败 M，失败时列出显示名），失败可见性不靠调用方拼装。
pub async fn fetch_upstream_names(accounts: &[Account], timeout: Duration) -> UpstreamFetch {
    let mut jobs = Vec::new();
    let mut skipped: Vec<String> = Vec::new();
    for a in accounts {
        let key = account_key(&a.id, &a.name);
        let label = account_display(&a.id, &a.name);
        // 端点优先 OpenAI（同一账号通常两者都配），只有 Anthropic 的账号用
        // `{anthropic_url}/models`：Anthropic 协议同样提供模型列表，此前只认 openai_url，
        // 导致纯 Claude 账号在入口里贡献不了名字（裸名缺提供方 → 静默少一个可选账号）。
        let (url, anthropic) = match models_url(&a.openai_url) {
            Some(u) => (u, false),
            None => match models_url(&a.anthropic_url) {
                Some(u) => (u, true),
                None => {
                    skipped.push(label);
                    continue;
                }
            },
        };
        if a.api_key.trim().is_empty() {
            skipped.push(label);
            continue;
        }
        let api_key = a.api_key.clone();
        let job =
            tokio::spawn(
                async move { fetch_models_once(&url, &api_key, timeout, anthropic).await },
            );
        jobs.push((key, label, job));
    }
    let total = jobs.len();
    let mut names = HashMap::new();
    let mut failed: Vec<String> = Vec::new();
    let mut failed_keys: Vec<String> = Vec::new();
    for (key, label, job) in jobs {
        match job.await {
            Ok(Some(list)) => {
                tracing::info!("[ENTRY] 账号 '{label}' 上游模型 {} 个", list.len());
                names.insert(key, list);
            }
            Ok(None) => {
                tracing::warn!("[ENTRY] 账号 '{label}' 上游模型列表拉取失败，该账号回退服务发布名");
                failed_keys.push(key);
                failed.push(label);
            }
            Err(e) => {
                tracing::warn!("[ENTRY] 账号 '{label}' 上游模型任务失败: {e}");
                failed_keys.push(key);
                failed.push(label);
            }
        }
    }
    // 装配/重载时按账号汇总：成功 N / 失败 M，失败时把账号显示名列全（避免只打一行
    // 「某账号失败」，用户看不出名字表里少了谁）。
    let ok = names.len();
    if failed.is_empty() {
        tracing::info!(
            "[ENTRY] 上游模型列表：成功 {ok} / 尝试 {total} 个账号，跳过 {} 个（无端点或密钥）",
            skipped.len()
        );
    } else {
        tracing::warn!(
            "[ENTRY] 上游模型列表：成功 {ok} / 失败 {} 个账号（尝试 {total}，跳过 {}），失败账号：{}",
            failed.len(),
            skipped.len(),
            failed.join(", ")
        );
    }
    UpstreamFetch {
        names,
        total,
        failed,
        failed_keys,
    }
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

/// Anthropic 协议取模型列表要带的头（`GET {anthropic_url}/models`；值固定用稳定版标识）。
const ANTHROPIC_VERSION: &str = "2023-06-01";

/// 拉一个账号的上游模型列表（不设 UA：部分网关按 UA 拦截；失败返回 None）。
/// `timeout` 由调用方传入（`entry.upstream_timeout_ms` 解析结果），不再写死。
/// `anthropic` = 用 Anthropic 形状请求（`x-api-key` + `anthropic-version`），否则 Bearer。
async fn fetch_models_once(
    url: &str,
    api_key: &str,
    timeout: Duration,
    anthropic: bool,
) -> Option<Vec<String>> {
    let client = reqwest::Client::builder().timeout(timeout).build().ok()?;
    let mut req = client.get(url);
    req = if anthropic {
        req.header("x-api-key", api_key.trim())
            .header("anthropic-version", ANTHROPIC_VERSION)
    } else {
        req.bearer_auth(api_key.trim())
    };
    let resp = req.send().await.ok()?;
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
        // 上游名字的可见计数：跨账号同名只算一个（`/status` 的 upstream_names 口径）。
        let upstream_names: usize = {
            let mut uniq: std::collections::HashSet<&str> = std::collections::HashSet::new();
            for names in upstream.values() {
                for n in names {
                    let n = n.trim();
                    if !n.is_empty() {
                        uniq.insert(n);
                    }
                }
            }
            uniq.len()
        };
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
        let svc_acct: Vec<usize> = svc_owner.iter().map(|(a, _)| *a).collect();
        // 提供方指定：重名裸名收窄到指定账号。收窄**只**写进 `narrowed`（只作用于裸名解析
        // 与账号级歧义判定），`acct_bare` 保持完整 —— 其余账号仍可经 账号名/模型名 调到自己
        // 真正的发布服务（别名链 models_map 随之生效），而不是退化到它的第一个非钉选服务。
        // 值匹配优先级：账号 id → 账号显示名 → 服务 id/显示名（折算所属账号）。
        let mut narrowed: HashMap<String, AcctName> = HashMap::new();
        for (model, prov) in providers {
            let Some(slots) = acct_bare.get(model) else {
                tracing::warn!(
                    "[ENTRY] entry.providers 条目 '{model}' → '{prov}' 未生效：对外名 '{model}' 不在名字表里"
                );
                continue;
            };
            let owner = slots
                .iter()
                .copied()
                .find(|&s| accounts[s.acct].key == *prov || accounts[s.acct].display == *prov)
                .or_else(|| {
                    // 兼容旧的服务值：服务 id/显示名 → 折算所属账号，再在该账号的槽里定位
                    service_names
                        .get(prov)
                        .and_then(|idxs| idxs.first())
                        .map(|&i| svc_acct[i])
                        .and_then(|a| slots.iter().copied().find(|s| s.acct == a))
                });
            match owner {
                Some(o) if slots.len() > 1 => {
                    narrowed.insert(model.clone(), o);
                }
                Some(_) => tracing::warn!(
                    "[ENTRY] entry.providers 条目 '{model}' → '{prov}' 未生效：该名字只有唯一提供方，无需收窄"
                ),
                None => tracing::warn!(
                    "[ENTRY] entry.providers 条目 '{model}' → '{prov}' 未生效：提供方既不是参与账号也不是服务名（或该账号不提供这个名字）"
                ),
            }
        }
        if !token_override.is_empty() {
            token_set = vec![token_override.to_string()];
        }
        let primary = cfg.model.trim().to_string();
        let mut es = Self {
            states,
            token_set,
            service_names,
            accounts,
            acct_bare,
            narrowed,
            svc_acct,
            acct_name_sets,
            candidates: Vec::new(),
            whitelist: None,
            passthrough,
            model: primary.clone(),
            primary_spelling: primary,
            override_model: cfg.override_model,
            // 上游拉取计数在装配路径（assemble_entry_state）里按本次拉取结果回填；
            // build_with 只负责成功名单（`upstream_names`），失败清单默认空。
            upstream_total: 0,
            upstream_failed: Vec::new(),
            upstream_failed_keys: Vec::new(),
            upstream_names,
        };
        // 白名单（entry.models）非空 = 入口的对外名集合由它说了算：条目先解析成目标集合，
        // 再据此判定哪些条目真的能调通（/v1/models 里不挂调不通的名字）。
        if !cfg.models.is_empty() {
            es.whitelist = Some(es.build_whitelist(&cfg.models));
        }
        // 主模型恒放行；override_model=true 时客户端模型名被忽略，主模型必须能由配置唯一
        // 确定 —— 裸名解析不了就退到 entry.models 里指向同一模型的 `账号名/模型名` 写法。
        let spelling = es.pick_primary_spelling(&cfg.models);
        es.primary_spelling = spelling;
        let candidates = es.build_candidates(&cfg.models);
        es.candidates = candidates;
        // 配置级可见性：override 模式下主模型解析不了 = 每个请求都会 400，构建时就报错，
        // 不让它看起来像一份正常配置。
        if cfg.override_model && !es.model.is_empty() {
            if let Err(e) = resolve(&es, es.primary_spelling.as_str()) {
                tracing::error!(
                    "[ENTRY] entry.override_model=true 但主模型 '{}' 无法唯一确定（每个请求都会 400）：{}；请在 entry.models 写 `账号名/{}` 指定提供方",
                    es.model,
                    e.message,
                    es.model
                );
            }
        }
        es
    }

    /// 账号前缀 → 账号下标（账号 id 或显示名均可；空串不匹配）。
    fn account_index(&self, label: &str) -> Option<usize> {
        if label.is_empty() {
            return None;
        }
        self.accounts
            .iter()
            .position(|a| a.key == label || a.display == label)
    }

    /// 服务是否钉选式（忽略客户端模型名）。
    fn is_pinned(&self, i: usize) -> bool {
        self.states[i]
            .service
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .override_model
    }

    /// 该名字是否是聚合主模型（主模型恒放行）。
    fn is_primary(&self, name: &str) -> bool {
        !self.model.is_empty() && name == self.model
    }

    /// 裸名的**有效**归属：providers 收窄优先；未收窄时用完整的账号裸名表。
    fn effective_slots(&self, m: &str) -> Option<Vec<AcctName>> {
        if let Some(s) = self.narrowed.get(m) {
            return Some(vec![*s]);
        }
        self.acct_bare.get(m).cloned()
    }

    /// 解析 entry.models 条目 → 白名单目标集合。条目与请求归一成同一形状：
    /// - `账号名/对外名` 或 `服务名/对外名` → (账号下标, 对外名)
    /// - 裸名 → 任意账号的同名目标；命中钉选服务名/id 时同时登记该钉选服务
    fn build_whitelist(&self, entries: &[String]) -> Whitelist {
        let mut wl = Whitelist::default();
        for raw in entries {
            let name = raw.trim();
            if name.is_empty() {
                continue;
            }
            if let Some((prefix, rest)) = name.split_once('/') {
                if rest.is_empty() {
                    tracing::warn!("[ENTRY] entry.models 条目 '{name}' 不可解析：模型名为空");
                    continue;
                }
                // 前缀优先按**账号**认：`账号名/模型名` 是 entry.models 的主用法，而同一个
                // 字符串也可能正好是别账号的服务名 —— 按账号归一才不会把目标算到别账号头上。
                if let Some(a) = self.account_index(prefix) {
                    wl.targets.insert((a, rest.to_string()));
                    continue;
                }
                match self.service_names.get(prefix) {
                    Some(idxs) if idxs.len() == 1 => {
                        wl.targets.insert((self.svc_acct[idxs[0]], rest.to_string()));
                    }
                    Some(idxs) => {
                        let accounts: std::collections::BTreeSet<usize> =
                            idxs.iter().map(|&i| self.svc_acct[i]).collect();
                        match accounts.iter().next() {
                            // 重名服务但同属一个账号：目标相同，仍能唯一定位
                            Some(&a) if accounts.len() == 1 => {
                                wl.targets.insert((a, rest.to_string()));
                            }
                            _ => tracing::warn!(
                                "[ENTRY] entry.models 条目 '{name}' 不可解析：服务名 '{prefix}' 由 {} 个服务共用且分属不同账号",
                                idxs.len()
                            ),
                        }
                    }
                    None => tracing::warn!(
                        "[ENTRY] entry.models 条目 '{name}' 不可解析：'{prefix}' 既不是参与账号也不是服务名"
                    ),
                }
                continue;
            }
            // 裸名条目：各账号的同名目标都放行（历史语义）
            wl.bare.insert(name.to_string());
            if let Some(idxs) = self.service_names.get(name) {
                if idxs.len() == 1 && self.is_pinned(idxs[0]) {
                    wl.pinned.insert(idxs[0]);
                }
            }
        }
        // 主模型恒放行（对齐服务层 apply_model_policy）：不必重复写进 entry.models
        if !self.model.is_empty() {
            wl.bare.insert(self.model.clone());
        }
        wl
    }

    /// 主模型的内部解析写法：裸名解析不了时，退到 entry.models 里指向同一模型的
    /// `账号名/模型名` 条目（override_model 模式下客户端发不出前缀，只能由配置指定提供方）。
    fn pick_primary_spelling(&self, entries: &[String]) -> String {
        if self.model.is_empty() {
            return String::new();
        }
        if resolve(self, self.model.as_str()).is_ok() {
            return self.model.clone();
        }
        for raw in entries {
            let name = raw.trim();
            let Some((_, rest)) = name.split_once('/') else {
                continue;
            };
            if rest == self.model && resolve(self, name).is_ok() {
                return name.to_string();
            }
        }
        self.model.clone()
    }

    /// 候选列表（/v1/models 的对外名集合）。
    ///
    /// 白名单模式：条目顺序即返回顺序，但剔除**名字解析阶段必然失败**的条目（列出去等于挂一个
    /// 调不通的名字），每条剔除都给 warn。非白名单：钉选服务名 + 唯一裸名（歧义裸名展开成
    /// `账号名/模型名`；重复服务名无法唯一定位，不列入）。两种模式都保证主模型出现。
    fn build_candidates(&self, entries: &[String]) -> Vec<String> {
        let mut out: Vec<String> = Vec::new();
        if self.whitelist.is_some() {
            for raw in entries {
                let name = raw.trim();
                if name.is_empty() || out.iter().any(|c| c == name) {
                    continue;
                }
                match resolve(self, name) {
                    Ok(_) => out.push(name.to_string()),
                    Err(e) => tracing::warn!(
                        "[ENTRY] entry.models 条目 '{name}' 不可解析，已从 /v1/models 剔除：{}",
                        e.message
                    ),
                }
            }
            self.push_primary_candidate(&mut out);
            return out;
        }
        // 钉选服务的服务名（只有钉选式能用服务名调用）；内部 id（svc-*）可路由但不作候选。
        // 非钉选服务的服务名不列入（入口判它是服务名而不是模型名）；重复服务名无法唯一定位。
        for (name, idxs) in &self.service_names {
            if name.starts_with("svc-") || out.iter().any(|c| c == name) {
                continue;
            }
            if idxs.len() == 1 && self.is_pinned(idxs[0]) {
                out.push(name.clone());
            } else if idxs.len() > 1 {
                tracing::warn!(
                    "[ENTRY] 服务名 '{name}' 由 {} 个服务共用，无法唯一定位，不列入 /v1/models",
                    idxs.len()
                );
            }
        }
        let mut bare_sorted: Vec<(&String, &Vec<AcctName>)> = self.acct_bare.iter().collect();
        bare_sorted.sort_by(|a, b| a.0.cmp(b.0));
        for (e, slots) in bare_sorted {
            if self.narrowed.contains_key(e) || slots.len() == 1 {
                if !out.contains(e) {
                    out.push(e.clone());
                }
            } else {
                for s in slots {
                    let c = format!("{}/{}", self.accounts[s.acct].display, e);
                    if !out.contains(&c) {
                        out.push(c);
                    }
                }
            }
        }
        self.push_primary_candidate(&mut out);
        out
    }

    /// 主模型恒出现在候选里（entry.models 为空时也一样），且只列能解析的写法：
    /// 裸名解析不了（未发布 + 多账号可兜底）时改列各账号的 `账号名/主模型`。
    fn push_primary_candidate(&self, out: &mut Vec<String>) {
        if self.model.is_empty() {
            return;
        }
        let spelling = &self.primary_spelling;
        if resolve(self, spelling.as_str()).is_ok() {
            if !out.iter().any(|c| c == spelling) {
                out.push(spelling.clone());
            }
            return;
        }
        let mut any = false;
        for a in 0..self.accounts.len() {
            let c = format!("{}/{}", self.accounts[a].display, self.model);
            if resolve(self, &c).is_ok() {
                any = true;
                if !out.contains(&c) {
                    out.push(c);
                }
            }
        }
        if !any {
            tracing::warn!(
                "[ENTRY] 主模型 '{}' 当前无法解析，未列入 /v1/models；请把它写进 entry.models（未发布时写 账号名/模型名 指定提供方）",
                self.model
            );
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

    /// 歧义裸名清单（跨账号重名且未经 providers 收窄）：(模型名, 提供账号显示名列表)。
    pub fn ambiguous_names(&self) -> Vec<(String, Vec<String>)> {
        let mut out: Vec<(String, Vec<String>)> = self
            .acct_bare
            .keys()
            .filter_map(|k| {
                let slots = self.effective_slots(k)?;
                (slots.len() > 1).then(|| {
                    (
                        k.clone(),
                        slots
                            .iter()
                            .map(|s| self.accounts[s.acct].display.clone())
                            .collect(),
                    )
                })
            })
            .collect();
        out.sort_by(|a, b| a.0.cmp(&b.0));
        out
    }

    /// 退化路由留痕：本次装配有账号拉取失败时，逐个提示**唯一裸名**。
    ///
    /// 为什么需要：某名字本来两个账号都提供（应报歧义 400），其中一个账号的 `/models`
    /// 拉取失败后就只剩一个槽，裸名会静默路由到剩下那个账号 —— 用户从界面上看不出发生过
    /// 这件事。这里把「该名字可能也由失败账号提供，它们本次列表未取到」写进日志，
    /// 并给出消歧写法。**只写日志，不改路由结果**：失败账号仍按既有语义回退服务发布名。
    ///
    /// 失败账号自己就是这个唯一裸名的提供方时不提示：它的发布名本来就在表里，
    /// 不存在「名单少了一个提供方」的静默变化。
    pub fn warn_degraded_bare_routes(&self) {
        if self.upstream_failed.is_empty() {
            return;
        }
        let mut names: Vec<&String> = self
            .acct_bare
            .iter()
            .filter(|(name, slots)| {
                slots.len() == 1
                    && !self.narrowed.contains_key(*name)
                    && !self
                        .upstream_failed_keys
                        .contains(&self.accounts[slots[0].acct].key)
            })
            .map(|(name, _)| name)
            .collect();
        // HashMap 顺序不定：排序保证日志可读、可断言。
        names.sort();
        let failed = self.upstream_failed.join(", ");
        // 大名单 + 少量失败账号时逐条打会刷屏：只列前若干条，其余给总数
        const DETAIL_LIMIT: usize = 10;
        let total = names.len();
        for name in names.iter().take(DETAIL_LIMIT) {
            let owner = self.accounts[self.acct_bare[*name][0].acct].display.clone();
            tracing::warn!(
                "[ENTRY] 裸名 '{name}' 本次只命中账号 '{owner}'；账号 {failed} 的上游模型列表拉取失败，\
                 '{name}' 可能也由它们提供，如需明确指定请用 账号名/{name}"
            );
        }
        if total > DETAIL_LIMIT {
            tracing::warn!(
                "[ENTRY] 另有 {} 个唯一裸名同样可能由失败账号 {failed} 提供（未逐条列出）；如需明确指定请用 账号名/模型名",
                total - DETAIL_LIMIT
            );
        }
    }

    /// 服务当前配置的拷贝（适配时按请求改写副本，不落库）。
    pub fn service(&self, i: usize) -> Service {
        self.states[i]
            .service
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// 路由目标的规范对外名（错误信息用）：钉选服务 = 服务显示名；命名/兜底 = 唯一裸名，
    /// 跨账号重名 = `账号显示名/裸名`（与 candidates 的构造口径一致）。
    fn target_label(&self, route: &Route) -> String {
        match route {
            Route::Pinned(i) => {
                let svc = self.service(*i);
                if svc.name.is_empty() {
                    svc.id
                } else {
                    svc.name
                }
            }
            Route::Named(i, ext) | Route::Passthrough(i, ext) => match self.effective_slots(ext) {
                Some(slots) if slots.len() > 1 => self
                    .svc_acct
                    .get(*i)
                    .map(|a| format!("{}/{}", self.accounts[*a].display, ext))
                    .unwrap_or_else(|| ext.clone()),
                _ => ext.clone(),
            },
        }
    }

    /// 该裸名可以按账号归属兜底的账号列表（确定性顺序）：用于第 ④ 步的「唯一/歧义」判定。
    fn declared_owners(&self, name: &str) -> Vec<usize> {
        let mut owners: Vec<usize> = Vec::new();
        // 带前缀条目（账号名/服务名 + `/`）直接指定了提供方 → 只有它算候选
        if let Some(wl) = &self.whitelist {
            for (a, n) in &wl.targets {
                if n == name && self.passthrough.get(*a).is_some_and(|t| t.is_some()) {
                    owners.push(*a);
                }
            }
        }
        if owners.is_empty()
            && (self.is_primary(name)
                || self
                    .whitelist
                    .as_ref()
                    .is_some_and(|wl| wl.bare.contains(name)))
        {
            // 裸名条目 / 主模型：所有能兜底的账号都算候选
            // （唯一 → 直接兜底；多个 → 要求把提供方写进配置）
            for (a, t) in self.passthrough.iter().enumerate() {
                if t.is_some() {
                    owners.push(a);
                }
            }
        }
        owners.sort_unstable();
        owners.dedup();
        owners
    }

    /// 该账号能否兜底转发这个名字（白名单模式下，名字没有任何服务发布时按账号归属落到
    /// 它的兜底服务）：要求条目的目标就是 `(账号, 名字)`（或该名字是主模型）。
    fn entry_passthrough(&self, acct: usize, name: &str) -> Option<usize> {
        let allowed = match &self.whitelist {
            Some(wl) => {
                wl.bare.contains(name)
                    || wl.targets.contains(&(acct, name.to_string()))
                    || self.is_primary(name)
            }
            // 白名单未启用：只有主模型能按账号归属兜底，其余名字维持「未知模型」
            None => self.is_primary(name),
        };
        if !allowed {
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
    // 上游拉取超时从磁盘配置现读（缺失 = 5000ms，越界夹取，非法值告警回退默认）：
    // 热重载与启动共用本函数，所以配置改动随热重载自动生效。
    let timeout = upstream_timeout(&cfg_raw);

    let loaded_accounts = o2a_config::load_accounts_at(&engine.config_path);
    let configured_total = loaded_accounts.len();
    let accounts = crate::pick_accounts(loaded_accounts, &cfg.accounts);
    // 普通服务（入口自身不参与转发单元的装载），再按参与账号收窄。
    let services: Vec<Service> =
        crate::select_services(o2a_config::load_config_at(&engine.config_path), None)
            .into_iter()
            .filter(|s| !s.is_entry())
            .collect();
    let members = crate::pick_by_accounts(services, &cfg.accounts);
    let upstream = fetch_upstream_names(&accounts, timeout).await;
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
    // 名字表为空要给出明确结论（入口照样绑端口，但 /v1/models 空、所有请求 400）：
    // 按「没有参与账号 / 账号被 entry.accounts 过滤 / 账号都没有可用服务且上游也没取到」
    // 分别说清原因，并给出可操作建议。这里只记 error，不改既有启动语义。
    if accounts.is_empty() || states.is_empty() {
        let reason = if accounts.is_empty() {
            if configured_total == 0 {
                "config.json 里没有配置任何账号"
            } else {
                "配置里有账号，但都不在参与清单 entry.accounts（或启动参数 --entry-accounts）里"
            }
        } else {
            "参与账号都没有可用服务（缺端点或密钥），上游模型列表也没取到"
        };
        tracing::error!(
            "[ENTRY] 入口名字表为空（{reason}）：入口仍会绑定端口，但 /v1/models 返回空、所有请求都会 400。\
             请检查 entry.accounts 参与账号勾选、账号端点（openai_url/anthropic_url）与 Key（auth.json 或 accounts[].api_key）"
        );
    }
    let UpstreamFetch {
        names,
        total,
        failed,
        failed_keys,
    } = upstream;
    let mut es = EntryState::build_with(states, accounts, names, cfg);
    es.upstream_total = total;
    es.upstream_failed = failed;
    es.upstream_failed_keys = failed_keys;
    // 退化路由留痕：本次有账号拉取失败时，唯一裸名可能还有没取到列表的提供方（只写日志）。
    es.warn_degraded_bare_routes();
    let es = Arc::new(es);
    // 有转发单元但一个可调用名字都没有（上游列表没取到、服务也没发布名字）：
    // 与"没有账号/没有服务"同样致命，单独说清，避免只看到空 /v1/models 不知所以。
    if !es.states.is_empty() && es.candidates.is_empty() {
        tracing::error!(
            "[ENTRY] 入口没有任何可调用的对外名（转发单元 {} 个）：/v1/models 会返回空、所有请求都会 400。\
             请检查参与账号的上游 /models 是否可达（entry.upstream_timeout_ms 当前配置）、\
             以及服务是否发布了对外名或配置 entry.models 白名单",
            es.states.len()
        );
    }
    // 重名检测提示（启用门禁在桌面端；引擎侧把歧义裸名打出来）
    for (name, accounts) in es.ambiguous_names() {
        tracing::warn!(
            "[重名检测] 裸名 '{name}' 由 {} 个账号提供（{}）；入口调用需用 账号名/{name}",
            accounts.len(),
            accounts.join(", ")
        );
    }
    tracing::info!(
        "[ENTRY] 装配完成：{} 个转发单元 / {} 个对外名；上游模型成功拉取 {} 个名字，拉取失败 {} 个账号",
        es.states.len(),
        es.candidates.len(),
        es.upstream_names,
        es.upstream_failed.len()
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
    let cfg = entry_settings_for(engine, Some(entry_svc), &engine.entry_cli_members);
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

/// 解析本次生效的入口设置（启动与热重载共用，避免两条路径各写一遍而走样）。
///
/// 顺序即契约：入口服务的字段优先；拿不到入口服务（配置里既没有 `kind = entry`
/// 的服务、顶层 `entry` 块也没编译出服务）时回退解析顶层 `entry` 块；
/// `accounts_fallback` 只在配置未指定参与账号时兜底（启动传 `--entry-accounts`，
/// 热重载传构建时那份，二者同源）。
fn entry_settings_for(
    engine: &Arc<EngineState>,
    entry_svc: Option<&Service>,
    accounts_fallback: &[String],
) -> EntrySettings {
    let mut cfg = match entry_svc {
        Some(svc) => EntrySettings::from_service(svc),
        None => {
            let raw: Value = std::fs::read_to_string(&engine.config_path)
                .ok()
                .and_then(|s| serde_json::from_str(&s).ok())
                .unwrap_or_else(|| json!({}));
            o2a_config::resolve_entry_settings(&raw)
        }
    };
    if cfg.accounts.is_empty() && !accounts_fallback.is_empty() {
        cfg.accounts = accounts_fallback.to_vec();
    }
    cfg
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

/// 入口明确不支持的上游端点族（路径关键字）：它们不是对话协议，转发只会把请求塞错链路。
const UNSUPPORTED_ENDPOINT_MARKERS: [&str; 10] = [
    "embedding",
    "audio",
    "image",
    "files",
    "batches",
    "moderations",
    "finetune",
    "uploads",
    "vector_store",
    "assistants",
];

/// 路径是否命中明确不支持的上游端点族（返回命中的关键字，供日志说明）。
fn unsupported_endpoint(path: &str) -> Option<&'static str> {
    let p = path.to_ascii_lowercase();
    UNSUPPORTED_ENDPOINT_MARKERS
        .iter()
        .copied()
        .find(|m| p.contains(m))
}

/// 入口认识的对话端点路径族（与 [`proto_of`] 的路径线索同一口径）：
/// 其余路径维持「按请求体形状判定」的兼容行为，但会记一条 warn（不再静默）。
fn entry_known_path(path: &str) -> bool {
    let p = path.to_ascii_lowercase();
    p.contains("/messages")
        || p.contains("/responses")
        || p.contains("/completions")
        || p.contains("/chat")
}

/// 逐 token 常量时间比较：任一命中即放行（语义与单服务 auth 一致）。
///
/// 不用 `Vec::contains`：短路比较会按 token 顺序提前返回，把凭证前缀泄露给本机监听者。
/// 集合为空 = 不校验，由调用方判断（与 [`auth::check`] 的口径一致）。
pub(crate) fn token_matches(tokens: &[String], supplied: &str) -> bool {
    if supplied.is_empty() {
        return false;
    }
    let mut ok = false;
    for t in tokens {
        ok |= auth::constant_time_eq(supplied, t);
    }
    ok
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

/// 名字解析 + 聚合白名单门禁：解析出的**目标**（钉选服务，或 `(账号, 对外名)`）
/// 必须被 entry.models 的条目覆盖。
///
/// 条目与请求都归一成同一形状再比较，所以 `deepseek`、`aliyun/deepseek`、
/// `oc-go/deepseek` 三种写法算同一条目 —— 勾一次，三种调用方式同时放行 / 同时拒绝。
pub(crate) fn resolve(es: &EntryState, model: &str) -> Result<Route, ResolveError> {
    let route = resolve_raw(es, model)?;
    let Some(wl) = &es.whitelist else {
        return Ok(route);
    };
    // 按**目标**判定：条目与请求都归一成「钉选服务」或「(账号, 对外名)」再比较，
    // 不再有「原始请求串相等」这条子句（它会把别账号的同名目标也放行）。
    if wl.allows(es, &route) {
        return Ok(route);
    }
    Err(candidates_message(
        es,
        model,
        Some(format!(
            "model '{}' is not in the entry whitelist (entry.models).",
            es.target_label(&route)
        )),
    ))
}

/// 整串精确命中账号裸名表（`acct_bare`）时的模型名路由：`None` = 未命中，继续后续步骤。
///
/// 与第 ④ 步（裸名账号级唯一匹配）同一口径，抽成小函数复用，避免两处判断走样：
/// 该账号发布了这个名字 → 归属服务直连（`Named`）；只在上游模型列表里 → 兜底转发
/// （`Passthrough`）；跨账号重名 → 400 + `账号名/模型名` 候选（不猜账号）。
/// providers 收窄只影响这里的归属（`effective_slots`），账号前缀解析仍用完整表。
fn bare_route(es: &EntryState, m: &str) -> Option<Result<Route, ResolveError>> {
    match es.effective_slots(m) {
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

/// 「多账号可兜底、无法唯一确定提供方」的错误：给**配置侧**可操作的指引。
///
/// `override_model=true` 时客户端模型名被忽略，请求里发不出 `账号名/模型名` —— 只能让配置
/// （entry.models 的带前缀条目，或 entry.providers）把提供方定下来，所以这里不引导客户端改请求。
fn provider_guide(es: &EntryState, m: &str, owners: &[usize]) -> ResolveError {
    let alts: Vec<String> = owners
        .iter()
        .map(|a| format!("{}/{}", es.acct_display(*a), m))
        .collect();
    let hint = format!(
        "declare the provider in entry.models (e.g. \"{}\") or entry.providers",
        alts.first().cloned().unwrap_or_default()
    );
    let msg = if m == es.model && es.override_model {
        format!(
            "entry.override_model=true pins every request to the primary model '{m}', but it is not published by any service and {} accounts can serve it; the request model is ignored, so {hint}",
            owners.len()
        )
    } else if m == es.model {
        format!(
            "primary model '{m}' is not published by any service and {} accounts can serve it; {hint}",
            owners.len()
        )
    } else {
        format!(
            "model '{m}' is not published by any service and {} accounts can serve it; {hint} (an entry.models bare name matches every account, rewrite it as \"{}\" to fix the provider)",
            owners.len(),
            alts.first().cloned().unwrap_or_default()
        )
    };
    err(StatusCode::BAD_REQUEST, msg)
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
            if let Some(svc) = es.entry_passthrough(*a, rest) {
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
        // 账号前缀用**完整**的账号裸名表：providers 收窄不裁剪它，所以这里总能找到该账号
        // 真正发布这个对外名的服务（别名链 models_map 照常生效），不会退化到兜底服务。
        let slot = es
            .acct_bare
            .get(rest)
            .and_then(|slots| slots.iter().find(|s| s.acct == *a))
            .copied();
        return Ok(match slot {
            // 该账号的服务发布了这个名字 → 归属服务直连；只在上游模型列表里 → 兜底转发
            Some(s) if s.published => Route::Named(s.svc, rest.clone()),
            Some(s) => Route::Passthrough(s.svc, rest.clone()),
            // 该账号的表里没有这个名字（理论上被上面的集合校验挡住）：兜底转发，不猜错账号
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
    //    走到这里 = 裸名表里没有这个名字。看 entry.models / 主模型是否声明了它（按账号归属
    //    兜底）；多账号都能兜底时给配置侧的提供方指引（不猜账号），不引导客户端改请求。
    let owners = es.declared_owners(m);
    match owners.len() {
        1 => {
            return Ok(Route::Passthrough(
                es.passthrough[owners[0]].unwrap(),
                m.to_string(),
            ))
        }
        n if n > 1 => return Err(provider_guide(es, m, &owners)),
        _ => {}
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

    /// 入口监听端口：构造时由入口服务声明（0 = 未指定，按缺省端口取 DEFAULT_ENTRY_PORT），
    /// 与 `state::start_service` 实际绑定的端口同源（绑定后不再回写）。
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
        // 重载基准 = 磁盘上那条入口服务（顶层 `entry` 块已在加载期编译成服务）。
        let entry_svc = o2a_config::load_config_at(&ctx.engine.config_path)
            .into_iter()
            .find(|s| s.is_entry());
        let entry_cfg = entry_settings_for(&ctx.engine, entry_svc.as_ref(), &ctx.accounts);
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
        // 提交：装配成功之后才写名字表与身份。此前先写 identity 再装配，装配失败会留下
        // 「名字表是旧的、身份已是新的」半提交态（/status、/health 与记账身份都会短暂混合）。
        if let Some(svc) = &entry_svc {
            *self.identity.write().unwrap_or_else(|e| e.into_inner()) =
                (svc.id.clone(), svc.name.clone());
        }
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

/// 入口对外提供的人读端点清单（根路径的发现响应与未知路径 404 共用同一份）。
pub const ENTRY_ENDPOINTS: [&str; 9] = [
    "/v1/messages",
    "/v1/messages/count_tokens",
    "/v1/chat/completions",
    "/v1/responses",
    "/v1/models",
    "/quota",
    "/stats",
    "/health",
    "/status",
];

/// 根路径的发现响应：列出可用端点与当前装载计数。
fn discovery_response(es: &EntryState, app: &EntryApp) -> Response {
    let (id, name) = app.identity();
    json_response(
        &json!({
            "status": "ok",
            "mode": "entry",
            "port": app.port(),
            "entry_id": id,
            "entry_name": name,
            "services": es.states.len(),
            "names": es.candidates.len(),
            "endpoints": ENTRY_ENDPOINTS,
        }),
        StatusCode::OK,
    )
}

/// 入口的 `/stats`：该入口名下**全部账号**的汇总（聚合视图同口径）。
///
/// 记录里的 `service` 就是入口服务本身，所以取一个"只按服务过滤"的读取实例
/// （account 留空 → 读取端不按账号过滤）即可一次拿到全账号口径；
/// 定价目录、保留期、统计目录都取任一成员单元（同一进程、同一统计目录、同一份配置）。
fn stats_response(es: &EntryState, app: &EntryApp, query: Option<&str>) -> Response {
    // 与普通服务端口的 `/stats`、`/quota` 共用同一套查询串解析（含 %XX 与 '+' 反转义）
    let q = crate::handlers::query_params(query);
    let period = match q.get("period").map(String::as_str) {
        Some("hour") => "hour",
        Some("day") => "day",
        Some("all") => "all",
        _ => "day",
    }
    .to_string();
    let account = q
        .get("account")
        .map(|a| a.trim().to_string())
        .filter(|a| !a.is_empty());
    let Some(st) = es.states.first() else {
        return json_response(&json!({"error": "no service in entry"}), StatusCode::OK);
    };
    let Some(registry) = st.stats_registry.clone() else {
        return json_response(
            &json!({"error": "stats registry unavailable"}),
            StatusCode::OK,
        );
    };
    let (id, name) = app.identity();
    // `?account=<id>` 与普通服务端口同一语义：只看该账号在该入口名下的记录。
    // 不认这个参数的话，指向聚合端口按账号取数会静默拿到全账号口径。
    let mut out = match &account {
        Some(acc) => {
            let refs = vec![o2a_stats::ServiceSummaryRef {
                name: name.clone(),
                service_id: id.clone(),
            }];
            o2a_stats::get_account_summary(registry.env(), acc, &refs, &period)
        }
        None => registry.get(&name, &id, "", "", false).get_summary(&period),
    };
    if let Some(obj) = out.as_object_mut() {
        obj.insert("service".into(), json!(name));
        obj.insert("service_id".into(), json!(id));
        obj.insert("entry_id".into(), json!(id));
        obj.insert("scope".into(), json!("entry"));
    }
    json_response(&out, StatusCode::OK)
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
            // 上游模型列表拉取的可见性（桌面端与用户据此判断名字表是否完整）：
            // 失败账号缺席会让裸名静默退化，所以失败清单必须看得见。
            "upstream_total": es.upstream_total,
            "upstream_failed": es.upstream_failed,
            "upstream_names": es.upstream_names,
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
    // 一份凭证：匹配任一服务 auth_token 即放行（管理端点同样在鉴权之后）。
    // 逐 token 常量时间比较，不用 Vec::contains（短路比较会泄露 token 前缀）。
    if !es.token_set.is_empty() {
        let supplied = auth::extract_client_token(&headers);
        if !token_matches(&es.token_set, &supplied) {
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
            // 聚合就是一条服务，它的端口同样提供 /stats：口径 = 该入口名下全部账号的记录
            // （桌面端「聚合」视图与之一致）。period 仍走 ?period=hour|day|all。
            "/stats" => stats_response(&es, &app, query.as_deref()),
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
            // 只把根路径当"发现"响应；其它未知 GET 如实 404（此前一律 200 + 摘要，
            // 会让按 /stats 之类探活/取数的外部工具拿到"看起来正常"的空结果）。
            "/" => discovery_response(&es, &app),
            _ => json_response(
                &json!({
                    "error": {
                        "type": "not_found_error",
                        "message": format!("unknown path '{path}'"),
                    },
                    "mode": "entry",
                    "endpoints": ENTRY_ENDPOINTS,
                }),
                StatusCode::NOT_FOUND,
            ),
        };
    }
    if method != Method::POST {
        return json_response(
            &json!({"type": "error", "error": {"type": "api_error", "message": "method not allowed"}}),
            StatusCode::METHOD_NOT_ALLOWED,
        );
    }
    // 明确不支持的上游端点族（embeddings / audio / images / files / batches / moderations …）：
    // 入口没有这些协议，若继续走「未知路径 → 按请求体形状」会把非对话请求静默当成
    // chat/responses 打到上游（客户端只会拿到上游的怪异报错，统计里还多一条无意义记录）。
    if let Some(marker) = unsupported_endpoint(&path) {
        tracing::warn!(
            "[ENTRY] 不支持的上游端点 POST '{path}'（命中 '{marker}'）：直接 404，不转发"
        );
        return entry_error(err(
            StatusCode::NOT_FOUND,
            format!(
                "endpoint '{path}' is not supported by the unified entry; supported endpoints: \
                 /v1/messages, /v1/chat/completions, /v1/responses"
            ),
        ));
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
    // 遗留的文本补全端点（`/v1/completions` 带 `prompt`）：入口不做 prompt→messages 转换，
    // 此前会被当成 Chat 请求、原样把 `prompt` 打到上游的 /chat/completions（真上游多半 400，
    // 有些还会回一个 Chat 形状的 200，客户端按 text_completion 解析就错了）。这里如实拒绝，
    // 并告诉客户端该用哪个端点 —— 宁可报清楚，也不要静默转发错形状。
    if payload.get("prompt").is_some() && payload.get("messages").is_none() {
        tracing::warn!(
            "[ENTRY] 遗留文本补全请求 POST '{path}'（body 带 prompt、无 messages）：不支持，返回 404"
        );
        return entry_error(err(
            StatusCode::NOT_FOUND,
            format!(
                "legacy text completion on '{path}' is not supported by the unified entry; \
use /v1/chat/completions (or /v1/messages)"
            ),
        ));
    }
    let model = payload
        .get("model")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    // 主模型策略（对齐单层服务）：override_model 开 = 忽略客户端模型名、一律钉主模型；
    // 关 = 按名路由，主模型只在客户端没传模型名时兜底。用 `primary_spelling`：主模型裸名
    // 解析不了时它已经退到 entry.models 里指向同一模型的 `账号名/模型名` 写法。
    let want = if (es.override_model || model.trim().is_empty()) && !es.model.is_empty() {
        es.primary_spelling.clone()
    } else {
        model.clone()
    };
    let proto = proto_of(&path, &payload);
    // 其它未知路径保持「按请求体形状判定」的兼容行为，但不再静默：记路径与判定结果。
    if !entry_known_path(&path) {
        tracing::warn!(
            "[ENTRY] 未知 POST 路径 '{path}'：按请求体形状判定为入站协议 {}，按兼容行为转发",
            proto.as_str()
        );
    }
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
    // 转发副本改用**入口自己的身份**：客户端连的是入口，记录里的服务就该是入口。
    // 账号 / 端点 / 参数 / 计价仍取成员，真正转发与额度归属不变；上游调用、日志与
    // 统计都跟着这份副本走，于是"入口服务 + 真实成员账号"自然落成一条记录。
    // 成员名另存一份，只用于路由日志 —— 排查时需要知道这次落在哪个转发单元上。
    let member = adapted.name.clone();
    let (entry_id, entry_name) = app.identity();
    adapted.id = entry_id;
    adapted.name = entry_name.clone();
    if passthrough {
        // 该名字靠 entry.models 声明放行、不在服务自己的对外名里：跳过服务层模型策略
        // （清服务级 models + 置 Passthrough，理由见 [`passthrough_copy`]），
        // 免得被服务层白名单二次拦下后 clamp 成主模型（别名映射与协议适配照旧生效）。
        passthrough_copy(&mut adapted);
    }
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
            "[ENTRY] {proto_s} model='{model}' → 入口 '{entry_name}' 转发单元 '{member}' 对外名 '{ext}' mode={} api={}",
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
            "[ENTRY] {proto_s} model='{model}' → 入口 '{entry_name}' 转发单元 '{member}'（钉选）mode={}",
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
