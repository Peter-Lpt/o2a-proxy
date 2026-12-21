//! 统一入口（`--entry`）：一个端口 + 一份凭证，按 `model` 字段选服务，
//! 并按**入站协议**适配各账号不同的上游协议。
//! 契约就写在下面：名字解析的顺序即契约，端点形状见 `build_router` 与 `handle_entry`。
//! ## 名字四类
//! - 钉选形式（服务名/id 整串，仅 `override_model=true` 的服务）：模型字段被服务自身忽略
//! - 账号命名空间（`账号名/对外名`）：跨账号重名的消歧形式
//! - 服务命名空间（`服务名/对外名`）：精确到具体服务的逃生门（同账号多服务同名时用）
//! - 唯一裸名 / 别名（models_map 键，沿用服务自身的别名改写链路）
//!
//! 解析规则（顺序即契约）：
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
//! 名字表有落盘缓存（`models-cache.json`，`O2A_MODELS_CACHE` 可覆盖）：失败账号沿用缓存里的
//! 名字并记进 `upstream_cached`，全失败不写盘。只重拉名字用 `POST /_refresh_models`。
//! 跨账号同名才是重名，消歧用 `账号名/模型名`；重名提供方指定（entry.providers）值为
//! 账号 id/显示名（兼容旧服务值，折算所属账号）。账号没有服务也参与（账号直达）。
//! ## 协议适配
//! 入口是**唯一**端口，同一地址上要同时服务三类客户端：
//! | 客户端 | 常规路径 | 入站协议 |
//! |---|---|---|
//! | Claude Code / pi(anthropic) | `/v1/messages`（含 `/count_tokens`） | Anthropic Messages |
//! | pi(openai) / 通用 SDK | `/v1/chat/completions` | OpenAI Chat |
//! | Codex | `/v1/responses` | OpenAI Responses |
//! | 图片客户端（OpenAI Images 兼容） | `/v1/images/generations` | OpenAI Images |
//! | 视频客户端（OpenAI Videos 兼容） | `/v1/videos`、`/v1/videos/{id}`、`/v1/videos/{id}/content` | OpenAI Videos |
//! | 语音客户端（OpenAI Audio 兼容） | `/v1/audio/speech`、`/v1/audio/transcriptions`、`/v1/audio/translations` | OpenAI Audio |
//! 服务侧上游协议由账号与服务声明决定（与独立端口今天的行为一一对应）：
//! | 服务声明 | 上游 | Anthropic 入站 | Chat 入站 | Responses 入站 |
//! |---|---|---|---|---|
//! | `api: anthropic-messages` + anthropic 端点 | Anthropic 原生 | Direct 透传 | 转 Codex | 转 Codex |
//! | `api: openai-completions` | OpenAI Chat | Claude 转换 | Chat 透传 | Responses→Chat |
//! | `api: openai-responses` | OpenAI Responses | ✗（无 Anthropic→Responses） | ✗（无 Chat→Responses） | Responses 透传 |
//! | `api: openai-responses` + `upstream_api: openai-completions` | OpenAI Chat | Claude 转换 | Chat 透传 | Responses→Chat |
//! | 未声明 `api`（auto） | 按端点推导 | 与独立端口一致 | 与独立端口一致 | 与独立端口一致 |
//! 媒体协议各占一条：服务必须声明 `api: openai-images` 才接 `/v1/images/generations`
//! （上游 `openai-images` 透传或 `dashscope-images` 转原生）；`api: openai-videos` 才接
//! `/v1/videos`（`openai-videos` / `dashscope-videos`）；`api: openai-audio` 才接
//! `/v1/audio/*`（`openai-audio` / `dashscope-audio`），其它服务收到这些路径 400。
//! `/v1/images/edits`、`/v1/images/variations` 等未接入路径明确 404。
//! 入口的视频查询没有 model 字段：创建响应里的 `video.id` 带成员服务 id / 显示名 +
//! `__o2a__` 前缀，`GET /v1/videos/{id}[/content]` 靠前缀回找服务后去掉前缀请求上游。
//! 关键不变式：**服务自身配置已经能服务的协议一字不改**（`adapt` 只在
//! 「服务自己解析出来的模式与入站协议不匹配」时才追加 `api` + `mode_override` 覆盖），
//! 因此入口转发与独立端口直连在共同支持的路由上语义等价（差分测试保护）。
//! ## 入口路径上的模型策略
//! 入口路径不静默改写模型名：白名单外的名字拒绝（400 + 最接近候选），
//! 服务名（对非钉选服务）也不再被 clamp 成主模型 —— 缺省 `reject`。
//! ## 未知 POST 路径
//! 明确不支持的上游端点族（embeddings / files / batches / moderations …）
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

mod app;
mod direct;
mod http;
mod proto;
mod route;
mod state;
mod upstream;

// 重导出只为保持 `crate::entry::*` 这个路径继续可用（引擎是二进制 crate，没有 crate 外使用者）：
// 非测试构建用得着的按需导出，**只被 entry_tests.rs 用到的放进 `cfg(test)` 组** ——
// 这样既不用 `#[allow(unused_imports)]`，发布构建里也不会留一堆死导出。
pub(crate) use app::{build_entry_app, EntryApp};
pub(crate) use http::build_router;

#[cfg(test)]
pub(crate) use direct::{
    account_direct_service, account_direct_services, ACCOUNT_DIRECT_ID_PREFIX,
};
#[cfg(test)]
pub(crate) use proto::{adapt, proto_of, token_matches, Proto};
#[cfg(test)]
pub(crate) use route::{passthrough_copy, resolve, resolve_raw, Route};
#[cfg(test)]
pub(crate) use state::EntryState;
#[cfg(test)]
pub(crate) use upstream::{fetch_upstream_names, fetch_upstream_names_with_cache};
