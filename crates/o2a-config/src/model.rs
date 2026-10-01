//! Account / Service 数据模型与 mode 推导。

use serde_json::{Map, Value};

/// 账号端点类型（对齐 `Account.kind` property）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AccountKind {
    Both,
    Openai,
    Anthropic,
    Invalid,
}

/// 旧 client 字段（api 未声明时的兼容入口）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClientKind {
    Anthropic,
    Openai,
    Auto,
}

/// 入口协议显式声明（对齐 `services[].api` 合法值）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OpenaiApi {
    AnthropicMessages,
    OpenaiCompletions,
    OpenaiResponses,
}

/// 上游原生协议（配合 api=openai-responses 使用）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum UpstreamApi {
    #[default]
    OpenaiCompletions,
    OpenaiResponses,
}

/// 思考深度透传模式（对齐 `_THINKING_MODES`）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ThinkingMode {
    #[default]
    Auto,
    Passthrough,
    Effort,
    EnableThinking,
    None,
}

/// 模型白名单外请求处理策略（对齐 `MODEL_POLICIES`）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ModelPolicy {
    #[default]
    Clamp,
    Reject,
    Passthrough,
}

/// 分派模式（对齐 `Service.mode`）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DispatchMode {
    Claude,
    Codex,
    Direct,
    Auto,
}

impl DispatchMode {
    pub fn as_str(&self) -> &'static str {
        match self {
            DispatchMode::Claude => "claude",
            DispatchMode::Codex => "codex",
            DispatchMode::Direct => "direct",
            DispatchMode::Auto => "auto",
        }
    }
}

/// 计价模式（对齐 `PRICING_MODES`）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PricingMode {
    Token,
    Subscription,
    Free,
}

/// 账号级转发默认值：账号直达与兜底转发使用，服务层同名字段优先。
///
/// 账号是聚合的单位，"这个账号的输出上限 / 思考参数 / 计价方式"属于账号本身，
/// 不该借某个服务来表达。
#[derive(Debug, Clone, Default)]
pub struct AccountDefaults {
    /// 客户端未指定 max_tokens 时的输出上限
    pub max_tokens: Option<i64>,
    /// 1M 上下文标记：未显式给 max_tokens 时按 1_000_000 兜底
    pub context_1m: bool,
    /// 思考参数透传方式；None = 按端点与模型自动推断
    pub thinking_mode: Option<ThinkingMode>,
    /// pricing 原值（对象 / "none"）；None = 未声明，按 quota_source 推断
    pub pricing_raw: Option<Value>,
}

/// 账号：凭证 + 端点（对齐 `Account`）。
#[derive(Debug, Clone)]
pub struct Account {
    pub id: String,
    pub name: String,
    pub api_key: String,
    pub openai_url: String,
    pub anthropic_url: String,
    /// 账号级默认入口协议（可被 services[].api 覆盖），空 = 未声明
    pub api: String,
    /// 额度来源：auto | openrouter | anthropic | codex | zen | local | manual | none
    pub quota_source: String,
    /// manual 适配器手填额度（冷启动兜底）
    pub quota: Option<Map<String, Value>>,
    /// 账号级转发默认值（输出上限 / 上下文标记 / 思考参数 / 计价）
    pub defaults: AccountDefaults,
}

impl Account {
    pub fn kind(&self) -> AccountKind {
        let has_o = !self.openai_url.is_empty();
        let has_a = !self.anthropic_url.is_empty();
        match (has_o, has_a) {
            (true, true) => AccountKind::Both,
            (true, false) => AccountKind::Openai,
            (false, true) => AccountKind::Anthropic,
            (false, false) => AccountKind::Invalid,
        }
    }

    /// 账号是否可服务：有 key 且至少一个端点。
    pub fn valid(&self) -> bool {
        self.kind() != AccountKind::Invalid && !self.api_key.is_empty()
    }
}

/// 服务种类：普通上游服务 / 统一入口（聚合）。
///
/// 两者共用同一份装载、启动、热重载与状态上报代码，仅在路由装配处按种类分派：
/// 普通服务转发到账号上游，入口按模型名在参与账号之间选路。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ServiceKind {
    /// 独立端口 + 引用账号的上游服务（历史语义）。
    #[default]
    Upstream,
    /// 统一入口（聚合）：一个端口 + 一份凭证，按模型名选服务、按账号聚合。
    Entry,
}

impl ServiceKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Upstream => "upstream",
            Self::Entry => "entry",
        }
    }

    /// 配置里的写法："entry" = 入口，其余（含缺失）= 普通服务。
    pub fn parse(v: Option<&str>) -> Self {
        match v.map(str::trim) {
            Some("entry") => Self::Entry,
            _ => Self::Upstream,
        }
    }

    pub fn is_entry(self) -> bool {
        matches!(self, Self::Entry)
    }
}

/// 入口（聚合）服务的占位账号：入口本身不直接持有上游凭证，凭证来自参与账号。
/// 保留该字段是为了与普通服务共用同一个结构；凡涉及计价/额度之处一律按种类分派。
pub fn entry_placeholder_account(name: &str) -> Account {
    Account {
        id: "entry".to_string(),
        name: if name.trim().is_empty() {
            "聚合".to_string()
        } else {
            name.trim().to_string()
        },
        api_key: String::new(),
        openai_url: String::new(),
        anthropic_url: String::new(),
        api: String::new(),
        quota_source: "none".to_string(),
        quota: None,
        defaults: Default::default(),
    }
}

/// 入口（聚合）身份：入口的稳定 id、显示名，以及客户端原始请求的模型名。
///
/// 配置加载恒为 None；仅存在于入口每请求克隆出的 Service 副本上，
/// 供统计落"这条请求从哪个入口进来、客户端当初要的是哪个名字"。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EntryRef {
    pub id: String,
    pub name: String,
    pub requested_model: String,
}

/// 服务别名映射：保持插入顺序（/models 列表输出顺序依赖），提供查询辅助。
#[derive(Debug, Clone, Default)]
pub struct ModelsMap(pub Vec<(String, String)>);

impl ModelsMap {
    pub fn get(&self, key: &str) -> Option<&str> {
        self.0
            .iter()
            .find(|(k, _)| k == key)
            .map(|(_, v)| v.as_str())
    }

    pub fn keys(&self) -> impl Iterator<Item = &String> {
        self.0.iter().map(|(k, _)| k)
    }

    /// {上游名: 对外名}（统计按对外名记录用），对齐 `reverse_models_map`。
    /// Python dict 推导后同名上游后者覆盖前者，此处保持一致（后者覆盖）。
    pub fn reverse(&self) -> Vec<(String, String)> {
        let mut out: Vec<(String, String)> = Vec::new();
        for (external, upstream) in &self.0 {
            if upstream.is_empty() {
                continue;
            }
            if let Some(pair) = out.iter_mut().find(|(u, _)| u == upstream) {
                pair.1 = external.clone();
            } else {
                out.push((upstream.clone(), external.clone()));
            }
        }
        out
    }
}

/// 单个服务（接入点）：独立端口 + 引用账号 + 客户端类型 + 入口协议（对齐 `Service`）。
#[derive(Debug, Clone)]
pub struct Service {
    /// 稳定身份（svc-<8hex>），生成后终生不变
    pub id: String,
    /// 显示名（comment）
    pub name: String,
    /// 服务种类：普通上游服务 / 统一入口（聚合）
    pub kind: ServiceKind,
    pub account: Account,
    pub client: ClientKind,
    pub host: String,
    pub port: i64,
    pub model: String,
    pub override_model: bool,
    pub max_tokens: i64,
    /// 入口协议显式声明；None = 未声明（回退 client/auto 识别）
    pub api: Option<OpenaiApi>,
    pub upstream_api: UpstreamApi,
    pub thinking_mode: ThinkingMode,
    /// 计价模式（"" = token；"none" = subscription 别名；对象形式按 mode）
    pub pricing_mode: PricingMode,
    /// 对象形式 pricing 的附加字段（plan / quota_source / batch 等）
    pub pricing_extra: Option<Map<String, Value>>,
    /// 原始 pricing 值（"none" 字符串 / 对象 / 空串原样保留，写回不丢字段）
    pub pricing_raw: Value,
    /// 客户端凭证（接入层鉴权）：非空时校验 Authorization: Bearer / x-api-key
    pub auth_token: String,
    pub enabled: bool,
    pub autostart: bool,
    /// 服务级模型白名单（对外名）；空 = 不限制
    pub models: Vec<String>,
    /// {对外名: 上游名} 别名映射
    pub models_map: ModelsMap,
    pub model_policy: ModelPolicy,
    /// auto 服务每次请求识别后的模式覆盖（对齐 `_mode_override` / `with_mode`）
    pub mode_override: Option<DispatchMode>,
    /// 引擎每请求计算的运行时归因头（当前：opencode.ai 会话归因 x-opencode-session）。
    /// 配置加载恒为空；仅存在于 handle_proxy 每请求克隆出的 Service 副本上。
    pub extra_upstream_headers: Vec<(String, String)>,
    /// 运行时标记：本副本由统一入口转发（统计记 via=entry，与独立端口直连区分）。
    /// 配置加载恒为 false；仅存在于入口每请求克隆出的 Service 副本上。
    pub via_entry: bool,
    /// 运行时入口身份（id / 显示名 / 客户端原始模型名）；配置加载恒为 None。
    pub entry: Option<EntryRef>,
    /// 仅入口：参与聚合的账号（id 或显示名）；空 = 已配置账号全部参与。
    pub members: Vec<String>,
    /// 仅入口：跨账号重名收窄（对外名 → 账号 id 或显示名）。
    pub providers: Vec<(String, String)>,
}

impl Service {
    pub fn is_entry(&self) -> bool {
        self.kind.is_entry()
    }
}

impl Service {
    /// api_key 快捷访问（对齐 `Service.api_key` property）。
    pub fn api_key(&self) -> &str {
        &self.account.api_key
    }

    pub fn kind(&self) -> AccountKind {
        self.account.kind()
    }

    /// 推导出的分派模式（对齐 `Service.mode` property）。
    pub fn mode(&self) -> DispatchMode {
        if let Some(m) = self.mode_override {
            return m;
        }
        if let Some(api) = self.api {
            return match api {
                OpenaiApi::AnthropicMessages => {
                    if matches!(self.kind(), AccountKind::Anthropic | AccountKind::Both) {
                        DispatchMode::Direct
                    } else {
                        DispatchMode::Claude
                    }
                }
                OpenaiApi::OpenaiCompletions | OpenaiApi::OpenaiResponses => DispatchMode::Codex,
            };
        }
        match self.client {
            ClientKind::Openai => DispatchMode::Codex,
            ClientKind::Anthropic => {
                if matches!(self.kind(), AccountKind::Anthropic | AccountKind::Both) {
                    DispatchMode::Direct
                } else {
                    DispatchMode::Claude
                }
            }
            ClientKind::Auto => DispatchMode::Auto,
        }
    }

    /// 出口端点（完整 URL）。direct 用 anthropic 端点，其余用 openai 端点。
    pub fn target_url(&self) -> &str {
        if self.mode() == DispatchMode::Direct {
            &self.account.anthropic_url
        } else {
            &self.account.openai_url
        }
    }

    /// 返回模式确定的服务拷贝（auto 服务每个请求用），对齐 `with_mode`。
    /// 其余字段（含 auth_token / 白名单 / 计价）全部保留。
    pub fn with_mode(&self, mode: DispatchMode) -> Service {
        let mut s = self.clone();
        s.mode_override = Some(mode);
        s
    }
}

/// Python truthiness：None/False/0/空串/空容器 → false。
pub(crate) fn truthy(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().map(|f| f != 0.0).unwrap_or(false),
        Value::String(s) => !s.is_empty(),
        Value::Array(a) => !a.is_empty(),
        Value::Object(o) => !o.is_empty(),
    }
}

/// best-effort int 强转。
pub(crate) fn coerce_int(v: &Value, default: i64) -> i64 {
    match v {
        Value::Number(n) => {
            if let Some(i) = n.as_i64() {
                i
            } else if let Some(f) = n.as_f64() {
                f.trunc() as i64
            } else {
                default
            }
        }
        Value::Bool(b) => {
            if *b {
                1
            } else {
                0
            }
        }
        Value::String(s) => s.trim().parse::<i64>().unwrap_or(default),
        _ => default,
    }
}

/// 归一化 services[].pricing → (mode, extra)（对齐 `normalize_pricing_value`）。
///
/// - ""（缺省）→ Token；"none" → Subscription 兼容别名
/// - 对象 → mode 必填合法；可附 plan / quota_source / batch 等
/// - 非法值回退 Token 并警告（extra 一并丢弃，与 Python 一致）
pub fn normalize_pricing_value(raw: &Value) -> (PricingMode, Option<Map<String, Value>>) {
    const PRICING_MODES: [&str; 3] = ["token", "subscription", "free"];
    if let Value::Object(obj) = raw {
        let mode = obj.get("mode").and_then(Value::as_str).unwrap_or("token");
        if !PRICING_MODES.contains(&mode) {
            tracing::warn!("[config] pricing.mode '{}' 非法，回退 token", mode);
            return (PricingMode::Token, None);
        }
        let extra: Map<String, Value> = obj
            .iter()
            .filter(|(k, _)| k.as_str() != "mode")
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        let pm = match mode {
            "subscription" => PricingMode::Subscription,
            "free" => PricingMode::Free,
            _ => PricingMode::Token,
        };
        return (pm, if extra.is_empty() { None } else { Some(extra) });
    }
    let s = match raw {
        Value::Null => String::new(),
        Value::String(s) => s.trim().to_string(),
        other => other.to_string(),
    };
    if s == "none" {
        return (PricingMode::Subscription, None);
    }
    if s.is_empty() {
        return (PricingMode::Token, None);
    }
    tracing::warn!(
        "[config] pricing '{}' 非法，回退 token（仅支持 none / 对象形式）",
        s
    );
    (PricingMode::Token, None)
}
