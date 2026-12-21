//! POST 代理分发主链路（模型策略 / 目标构造 / 上游请求头）。
//! 三条分发模式都在本模块下派发：`claude` → [`crate::claude`]、`codex` → [`crate::codex`]、
//! `direct` → [`crate::direct`]；统计挂点是 [`StatsSink`]，上游失败模型见 [`crate::upstream`]。

use std::sync::Arc;

use axum::extract::Request;
use axum::http::{header, HeaderMap, HeaderValue, StatusCode};
use axum::response::Response;
use serde_json::{json, Value};

use o2a_config::{DispatchMode, ModelPolicy, OpenaiApi, Service, UpstreamApi};
use o2a_convert::{
    convert_request, normalize_roles, resolve_mode, responses_to_chat, strip_cache_control,
};

use crate::claude;
use crate::codex;
use crate::direct;
use crate::handlers::{error_response, json_response, openai_error_response};
use crate::state::{ServiceState, MAX_BODY_SIZE};

// 超时常量定义在 state.rs（引擎级共享，ServiceState 构造客户端时使用）
pub use crate::state::STREAM_TIMEOUT;

// ---------------------------------------------------------------------------

/// 请求级统计元信息。
#[derive(Debug, Default, Clone)]
pub struct StatsMeta {
    pub route: serde_json::Map<String, Value>,
    pub duration_ms: Option<f64>,
    pub first_token_ms: Option<f64>,
    pub output_tokens_per_sec: Option<f64>,
}

/// 统计 meta 构造（duration / first_token / 速度计算；
/// 供 claude/codex/direct 三处流式泵共用）。
///
/// 速度口径统一在 [`o2a_stats::speed`]：有可信生成窗口（首 chunk → 结束，且不低于
/// [`o2a_stats::MIN_GEN_WINDOW_MS`]）时用生成窗口，否则退回整请求耗时——上游把整条流
/// 攒到最后一并送达时窗口会塌缩到毫秒级，旧口径会算出 20 万 tok/s 的假值。
pub fn stats_meta(
    req_start: std::time::Instant,
    first_chunk_ts: Option<std::time::Instant>,
    output_tokens: i64,
) -> StatsMeta {
    // 取同一个 now，保证 duration_ms - first_token_ms 严格等于 now - first_chunk_ts。
    let now = std::time::Instant::now();
    let duration_ms = (now - req_start).as_secs_f64() * 1000.0;
    let first_token_ms = first_chunk_ts.map(|t| (t - req_start).as_secs_f64() * 1000.0);
    let output_tokens_per_sec =
        o2a_stats::output_tokens_per_sec(duration_ms, first_token_ms, output_tokens);
    StatsMeta {
        route: Default::default(),
        duration_ms: Some(duration_ms),
        first_token_ms,
        output_tokens_per_sec,
    }
}

///
/// 统计接收端。
/// `model` 是调用点看到的原始模型名（上游名）：对外名/upstream_model 的别名
/// 反查由实现内部完成。
pub trait StatsSink: Send + Sync {
    fn record(
        &self,
        svc: &Service,
        model: &str,
        usage: &Value,
        error: Option<&str>,
        meta: StatsMeta,
    );
}

/// no-op 实现（测试注入用；生产路径见 `stats_sink::O2aStatsSink`）。
pub struct NoopSink;

impl StatsSink for NoopSink {
    fn record(
        &self,
        _svc: &Service,
        _model: &str,
        _usage: &Value,
        _error: Option<&str>,
        _meta: StatsMeta,
    ) {
    }
}

/// 统计用的模型别名反查：
/// 上游名 → 对外名（用户认知名）；未命中保持原样。
pub fn display_model(service: &Service, model: &str) -> String {
    for (alias, upstream) in &service.models_map.0 {
        if upstream == model && !alias.is_empty() {
            return alias.clone();
        }
    }
    model.to_string()
}

// ---------------------------------------------------------------------------
// 上游请求构造（目标 URL / 请求头 / 请求体）
// ---------------------------------------------------------------------------

// —— opencode.ai 会话归因（x-opencode-session 注入链）——
//
// 背景：pi / opencode 等原生客户端对 opencode 网关会自带 `x-opencode-session`
// （值=客户端自己的会话 id）；经 o2a 转发时若丢弃该头，全部客户端会被网关
// 归为同一"匿名"流量。注入链（首个命中即止）：
//
// ① 客户端已带 `x-opencode-session` → 原样透传（连同 `x-opencode-client`）
// ② 亲和类头 `x-session-affinity` / `X-Session-Id` / `session_id`
//    （opencode CLI 指向自定义 provider 时的行为）→ 转为 x-opencode-session
// ③ 请求体会话字段：`metadata.user_id`（Claude Code：JSON 串内取 session_id）
//    → `prompt_cache_key`（Codex / 亲和客户端）→ `user`（OpenAI 形态）
// ④ 内容指纹（sha256(model+system+首轮)）：客户端零配合下按会话打散
//    （zen 网关用它做 sticky provider 亲和，服务级共享 id 会退化，见服务端源码注）
// ⑤ 全落空 → 稳定的服务级兜底 `o2a-<service-id>`
//
// ②③ 的派生值经 `clean_session_value` 消毒（可打印 ASCII、截断 128）。
// 仅对 opencode.ai 账号生效（判定见 `is_opencode_account`）。

/// URL host 提取（无依赖极简实现：剥离 scheme / userinfo / port）。
pub fn url_host(u: &str) -> Option<&str> {
    let after = u.split_once("://").map(|(_, r)| r).unwrap_or(u);
    let authority = after.split('/').next().unwrap_or("");
    let host = authority
        .rsplit('@')
        .next()
        .unwrap_or("")
        .split(':')
        .next()
        .unwrap_or("");
    (!host.is_empty()).then_some(host)
}

/// 账号上游端点主机是否 opencode.ai（含子域，如 api.opencode.ai）。
pub fn is_opencode_account(svc: &Service) -> bool {
    [
        svc.account.openai_url.as_str(),
        svc.account.anthropic_url.as_str(),
    ]
    .into_iter()
    .filter_map(url_host)
    .any(|h| {
        let h = h.to_ascii_lowercase();
        h == "opencode.ai" || h.ends_with(".opencode.ai")
    })
}

/// 会话归因值消毒：仅保留可打印 ASCII、截断 128；消毒后为空 → None。
fn clean_session_value(v: &str) -> Option<String> {
    let t: String = v
        .chars()
        .filter(|c| c.is_ascii_graphic())
        .take(128)
        .collect();
    (!t.is_empty()).then_some(t)
}

/// 计算本请求的 opencode.ai 会话归因头（返回 (名, 值) 对；非 opencode 账号为空）。
/// 优先级链与理由见模块级文档。`client` 为客户端请求头，`payload` 为
/// 模型策略改写前的原始请求体（claude 形态含 metadata.user_id，codex 形态含
/// prompt_cache_key / user）。
pub(crate) fn opencode_session_headers(
    svc: &Service,
    client: &HeaderMap,
    payload: &Value,
) -> Vec<(String, String)> {
    if !is_opencode_account(svc) {
        return Vec::new();
    }
    // ① 原生头透传：值来自合法 HTTP 头，原样保留（不消毒、不改写）
    if let Some(v) = client
        .get("x-opencode-session")
        .and_then(|v| v.to_str().ok())
        .filter(|s| !s.trim().is_empty())
    {
        let mut out = vec![("x-opencode-session".to_string(), v.to_string())];
        if let Some(c) = client
            .get("x-opencode-client")
            .and_then(|v| v.to_str().ok())
            .filter(|s| !s.trim().is_empty())
        {
            out.push(("x-opencode-client".to_string(), c.to_string()));
        }
        return out;
    }
    // ② 亲和类头（opencode CLI 对非 opencode provider 发 x-session-affinity/X-Session-Id）
    for name in ["x-session-affinity", "x-session-id", "session_id"] {
        if let Some(v) = client
            .get(name)
            .and_then(|v| v.to_str().ok())
            .and_then(clean_session_value)
        {
            return vec![("x-opencode-session".to_string(), v)];
        }
    }
    // ③-1 Anthropic 形态 metadata.user_id：Claude Code 实为 JSON 串
    //（实测格式 {device_id, account_uuid, session_id, ...}），优先取内层 session_id；
    // 非 JSON 形态整串作会话值
    if let Some(uid) = payload.pointer("/metadata/user_id").and_then(Value::as_str) {
        let extracted = serde_json::from_str::<Value>(uid)
            .ok()
            .and_then(|v| {
                v.get("session_id")
                    .and_then(Value::as_str)
                    .map(str::to_string)
            })
            .unwrap_or_else(|| uid.to_string());
        if let Some(v) = clean_session_value(&extracted) {
            return vec![("x-opencode-session".to_string(), v)];
        }
    }
    // ③-2 OpenAI 形态：prompt_cache_key（Codex 等）→ user
    for key in ["prompt_cache_key", "user"] {
        if let Some(v) = payload
            .get(key)
            .and_then(Value::as_str)
            .and_then(clean_session_value)
        {
            return vec![("x-opencode-session".to_string(), v)];
        }
    }
    // ④ 内容指纹：无任何会话字段时，从"模型 + system/instructions + 首个 user 轮"
    // 派生稳定指纹。同一会话逐轮重放前缀 → 恒定命中同一指纹；不同会话相互隔离。
    // 语义依据（sst/opencode packages/console/app/src/routes/zen/util/handler.ts）：
    //   stickyId = x-opencode-session ?? workspaceID ?? ip → (model/stickyId) → 上游账号
    //   持久映射（sticky provider 亲和，命中不了时按 hash(stickyId) 散到池子）。
    //   服务级共享一个 id 会退化成"全服务钉死一个上游账号"，指纹按会话打散。
    if let Some(fp) = conversation_fingerprint(payload) {
        let stable = if svc.id.is_empty() {
            &svc.name
        } else {
            &svc.id
        };
        return vec![(
            "x-opencode-session".to_string(),
            format!("o2a-{stable}-{fp}"),
        )];
    }
    // ⑤ 最后兜底：服务级稳定 id（连对话内容都没有的极端请求）
    let stable = if svc.id.is_empty() {
        &svc.name
    } else {
        &svc.id
    };
    vec![("x-opencode-session".to_string(), format!("o2a-{stable}"))]
}

/// ④ 的会话指纹：sha256(model ‖ system/instructions ‖ 首个 user 轮)，取前 8 字节 hex。
/// 三种请求形态统一：Anthropic（system + messages）/ OpenAI Chat（messages）/
/// Responses（instructions + input）。无 user 轮可取 → None。
fn conversation_fingerprint(payload: &Value) -> Option<String> {
    use sha2::{Digest, Sha256};

    // 首个 user 轮（messages 形态取第一条 role=user；input 数组同理；input 字符串整取）
    let first_user = payload
        .get("messages")
        .and_then(Value::as_array)
        .and_then(|msgs| {
            msgs.iter()
                .find(|m| m.get("role").and_then(Value::as_str) == Some("user"))
        })
        .or_else(|| {
            payload
                .get("input")
                .and_then(Value::as_array)
                .and_then(|items| {
                    items.iter().find(|m| {
                        m.get("role").and_then(Value::as_str) == Some("user")
                            || m.get("type").and_then(Value::as_str) == Some("input_text")
                    })
                })
        })
        .or_else(|| payload.get("input").filter(|v| v.is_string()))?;

    let mut h = Sha256::new();
    if let Some(m) = payload.get("model").and_then(Value::as_str) {
        h.update(m.as_bytes());
    }
    h.update([0u8; 1]);
    for key in ["system", "instructions"] {
        if let Some(v) = payload.get(key) {
            h.update(serde_json::to_string(v).unwrap_or_default().as_bytes());
        }
        h.update([0u8; 1]);
    }
    h.update(
        serde_json::to_string(first_user)
            .unwrap_or_default()
            .as_bytes(),
    );
    let digest = h.finalize();
    let fp: String = digest.iter().take(8).map(|b| format!("{b:02x}")).collect();
    (!fp.is_empty()).then_some(fp)
}

/// 拼接引擎每请求的归因头（`Service::extra_upstream_headers`）。
/// 非法头名/头值静默丢弃。
pub(crate) fn merge_request_attribution(headers: &mut HeaderMap, svc: &Service) {
    for (k, v) in &svc.extra_upstream_headers {
        let mut name = k.as_bytes().to_vec();
        name.make_ascii_lowercase();
        if let (Ok(kn), Ok(vv)) = (
            header::HeaderName::from_bytes(&name),
            HeaderValue::from_str(v),
        ) {
            headers.insert(kn, vv);
        }
    }
}

/// 拼接上游地址与客户端查询参数（如 ?beta=true）。
pub fn build_target(service: &Service, query: Option<&str>) -> String {
    append_query(service.target_url().to_string(), query)
}

/// direct 透传目标地址：入站路径相对 upstream 基址的后缀拼回地址上。
///
/// `anthropic_url` 通常写成完整端点（如 `http://h/v1/messages`），此前一律按字面
/// 地址转发，导致同级端点 `/v1/messages/count_tokens` 被上游当成普通对话处理。
/// 路径不同源（无法安全判定后缀）时退回 `build_target` 原行为。
pub fn build_target_with_path(service: &Service, path: &str, query: Option<&str>) -> String {
    let base = service.target_url();
    let target = path_suffix_join(base, path).unwrap_or_else(|| base.to_string());
    append_query(target, query)
}

fn append_query(target: String, query: Option<&str>) -> String {
    match query {
        Some(q) if !q.is_empty() => {
            let sep = if target.contains('?') { "&" } else { "?" };
            format!("{target}{sep}{q}")
        }
        _ => target,
    }
}

/// `path` 与 `base` 的路径部分同源时返回 `base + 剩余后缀`，否则 None。
///
/// 例：`http://h/v1/messages` + `/v1/messages/count_tokens` →
/// `http://h/v1/messages/count_tokens`；`http://h/v1` + `/v1/messages` →
/// `http://h/v1/messages`。
pub fn path_suffix_join(base: &str, path: &str) -> Option<String> {
    if base.contains('?') || path.is_empty() {
        return None;
    }
    let scheme_end = base.find("://")? + 3;
    let base_path = match base[scheme_end..].find('/') {
        Some(i) => &base[scheme_end + i..],
        None => "",
    };
    let suffix = path.strip_prefix(base_path)?;
    if suffix.is_empty() {
        return Some(base.to_string());
    }
    // 只在路径边界上拼接，避免 /v1/mess + ages 这类半截匹配
    if !suffix.starts_with('/') && !base_path.ends_with('/') {
        return None;
    }
    Some(format!("{base}{suffix}"))
}

/// 上游 JSON 请求头（Content-Type + Bearer + 归因头）。
pub fn upstream_headers(service: &Service) -> HeaderMap {
    let mut headers = HeaderMap::new();
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/json"),
    );
    if let Ok(v) = HeaderValue::from_str(&format!("Bearer {}", service.api_key())) {
        headers.insert(header::AUTHORIZATION, v);
    }
    // opencode.ai 会话归因等每请求头（非 opencode 账号为空，等价原行为）
    merge_request_attribution(&mut headers, service);
    headers
}

/// 请求元信息日志（只记元数据，不输出对话内容）。
pub(crate) fn payload_summary(openai_request: &Value, body_len: usize) -> String {
    let msgs = openai_request
        .get("messages")
        .and_then(|v| v.as_array())
        .map(|a| a.len())
        .unwrap_or(0);
    let tools = openai_request
        .get("tools")
        .and_then(|v| v.as_array())
        .map(|a| a.len())
        .unwrap_or(0);
    format!(
        "model={} messages={msgs} tools={tools} has_thinking={} bytes={body_len}",
        openai_request
            .get("model")
            .and_then(|v| v.as_str())
            .unwrap_or(""),
        openai_request.get("thinking").is_some(),
    )
}

// ---------------------------------------------------------------------------
// 模型白名单 / 别名映射
// ---------------------------------------------------------------------------

/// 白名单与别名映射（转换/透传前施加）。返回 Some(resp) 表示直接回该响应。
///
/// - 别名命中（对外名 → 上游名）：重写 payload["model"] 供转发（白名单内外均映射）
/// - 白名单（对外名）非空时：白名单外请求按 model_policy 处理
///   clamp=强转主模型（默认）/ reject=400 列出可用模型 / passthrough=照旧
/// - 主模型恒放行（allowed 集合补入主模型）
/// - 白名单为空：仅做别名映射，其余照旧
pub fn apply_model_policy(service: &Service, payload: &mut Value) -> Option<Response> {
    let req = payload.get("model").and_then(|v| v.as_str()).unwrap_or("");
    let mut allowed: Vec<String> = service.models.clone();
    for k in service.models_map.0.iter().map(|(k, _)| k) {
        if !allowed.contains(k) {
            allowed.push(k.clone());
        }
    }
    let has_whitelist = !allowed.is_empty();
    if has_whitelist && !service.model.is_empty() && !allowed.contains(&service.model) {
        allowed.push(service.model.clone());
    }

    // 别名命中（先于白名单判断）
    if !req.is_empty() {
        if let Some((_, upstream)) = service.models_map.0.iter().find(|(k, _)| k == req) {
            if !has_whitelist || allowed.iter().any(|a| a == req) {
                if let Some(obj) = payload.as_object_mut() {
                    obj.insert("model".into(), Value::String(upstream.clone()));
                }
                return None;
            }
        }
    }
    if !has_whitelist {
        return None;
    }
    if allowed.iter().any(|a| a == req) {
        return None;
    }
    // 白名单外
    match service.model_policy {
        ModelPolicy::Reject => {
            let mut sorted = allowed.clone();
            sorted.sort();
            let sample = sorted.into_iter().take(10).collect::<Vec<_>>().join(", ");
            Some(json_response(
                &json!({
                    "type": "error",
                    "error": {
                        "type": "invalid_request_error",
                        "message": format!("model '{req}' is not allowed for this service. available models: {sample}"),
                    },
                }),
                StatusCode::BAD_REQUEST,
            ))
        }
        ModelPolicy::Clamp => {
            if let Some(obj) = payload.as_object_mut() {
                obj.insert("model".into(), Value::String(service.model.clone()));
            }
            None
        }
        ModelPolicy::Passthrough => None,
    }
}

// ---------------------------------------------------------------------------
// POST 分发主链路
// ---------------------------------------------------------------------------
/// 是否为 Anthropic 的 token 计数端点（带尾斜杠的写法同样命中）。
fn is_count_tokens(path: &str) -> bool {
    path.trim_end_matches('/').ends_with("/count_tokens")
}

pub async fn handle_proxy(st: Arc<ServiceState>, req: Request) -> Response {
    let path = req.uri().path().to_string();
    let query = req.uri().query().map(|q| q.to_string());
    // 客户端请求头（direct 模式转发 anthropic-beta 用；body 消费前先克隆）
    let client_headers = req.headers().clone();
    let body: Vec<u8> = match axum::body::to_bytes(req.into_body(), MAX_BODY_SIZE).await {
        Ok(b) => b.into(),
        Err(_) => return error_response(StatusCode::BAD_REQUEST, "read error"),
    };
    dispatch_request_as(st, client_headers, &path, query.as_deref(), body, None).await
}

/// 请求分发管线（body 已就绪；统一入口在解析出目标服务后也走这里，
/// 保证入口转发与独立端口直连共享同一条转换/统计/重试链路）。允许调用方（统一入口的
/// 协议适配）传入**按请求改写过的服务副本**（`api` / `mode_override`）：共享态
/// `ServiceState.service` 不动，因此同一个服务可被不同协议入站同时使用。
pub async fn dispatch_request_as(
    st: Arc<ServiceState>,
    client_headers: HeaderMap,
    path: &str,
    query: Option<&str>,
    body: Vec<u8>,
    service_override: Option<(Service, String, crate::attribution::Route)>,
) -> Response {
    let req_start = std::time::Instant::now();

    // 音频转写 / 翻译是 multipart：不能先按 JSON 解析（也不能先做模型策略改写，
    // 模型名在表单里）。这里提前用 multipart 的 model 字段走同一条路由与策略链。
    let multipart = crate::audio::is_audio_multipart_path(path);

    // JSON 解析失败的错误风格按服务当前 mode 区分：
    // codex 模式 → OpenAI 风格，否则 Anthropic 风格
    let payload: Value = if multipart {
        // 先占位，multipart 分支会用表单里的 model 重算路由；下面不会走到 JSON 解析。
        json!({})
    } else {
        match serde_json::from_slice(&body) {
            Ok(p) => p,
            Err(_) => {
                let mode = st.service.read().unwrap_or_else(|e| e.into_inner()).mode();
                return if matches!(
                    mode,
                    DispatchMode::Codex
                        | DispatchMode::Images
                        | DispatchMode::Videos
                        | DispatchMode::Audio
                ) {
                    openai_error_response(StatusCode::BAD_REQUEST, "invalid json")
                } else {
                    error_response(StatusCode::BAD_REQUEST, "invalid json")
                };
            }
        }
    };

    // 分派模式（api 显式时直接采用推导，不再按请求体识别）
    let (locked, client_model, route) = service_override.unwrap_or_else(|| {
        (
            st.service.read().unwrap_or_else(|e| e.into_inner()).clone(),
            payload
                .get("model")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned(),
            crate::attribution::Route::Service,
        )
    });
    let st = crate::attribution::RequestState::new(st, &client_headers, &client_model, route);
    let mode_payload = if multipart { None } else { Some(&payload) };
    let mode = match resolve_mode(&locked, path, mode_payload) {
        Some(m) => m,
        None => {
            return openai_error_response(
                StatusCode::BAD_REQUEST,
                "该账号没有 OpenAI 端点，无法服务 OpenAI 客户端（Codex）。\
                 请为该账号配置 openai_url，或改用 Claude Code / Anthropic 客户端。",
            )
        }
    };
    // auto 服务：本请求用模式确定的拷贝（不回写共享态）
    let mut svc = if locked.client == o2a_config::ClientKind::Auto && locked.api.is_none() {
        locked.with_mode(mode)
    } else {
        locked
    };

    if multipart {
        if mode != DispatchMode::Audio {
            return openai_error_response(
                StatusCode::BAD_REQUEST,
                &format!(
                    "服务 '{}' 未声明音频入口协议，不能接音频转写；请把服务 api 设为 openai-audio",
                    svc.name
                ),
            );
        }
        let content_type = client_headers
            .get(axum::http::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .to_string();
        let old_model = crate::audio::multipart_model(&content_type, &body);
        let mut synthetic = json!({"model": old_model.clone().unwrap_or_default()});
        svc.extra_upstream_headers = opencode_session_headers(&svc, &client_headers, &synthetic);
        if let Some(resp) = apply_model_policy(&svc, &mut synthetic) {
            return resp;
        }
        let mut new_model = synthetic
            .get("model")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        if svc.override_model && !svc.model.is_empty() {
            new_model = svc.model.clone();
        }
        let mut body = body;
        if old_model.as_deref() != Some(new_model.as_str()) {
            match crate::audio::rewrite_multipart_model(&content_type, &body, &new_model) {
                Some(nb) => body = nb,
                None if old_model.is_none() => {
                    // 无 model 字段：交给上游报缺参（不伪造字段）。
                }
                None => {
                    return openai_error_response(
                        StatusCode::BAD_REQUEST,
                        "failed to rewrite multipart model field",
                    )
                }
            }
        }
        return crate::audio::handle_multipart(
            st,
            &svc,
            path,
            query,
            &content_type,
            body,
            req_start,
        )
        .await;
    }
    // opencode.ai 会话归因头（每请求计算一次，随 svc 副本流到各模式的 upstream_headers；
    // 注入链与理由见 opencode_session_headers）。必须在模型策略改写前基于原始 payload 派生。
    svc.extra_upstream_headers = opencode_session_headers(&svc, &client_headers, &payload);
    if let Some((name, value)) = svc.extra_upstream_headers.first() {
        tracing::debug!("[oc-session] {name}={value}");
    }

    // 模型白名单 / 别名映射（所有分派模式统一施加）
    let mut payload = payload;
    if let Some(resp) = apply_model_policy(&svc, &mut payload) {
        return resp;
    }

    // `/v1/messages/count_tokens` 是上下文预算查询，不是生成请求：上游是 OpenAI chat 时
    // 没有对应端点，若按普通对话转发，客户端会白花一次付费调用、并把这次用量写进账单。
    // 改为本地估算直接回答；上游本身就是 Anthropic 原生（Direct）时照旧透传。
    if is_count_tokens(path) && mode != DispatchMode::Direct {
        let input_tokens = o2a_convert::estimate_input_tokens(&payload);
        tracing::info!("[count_tokens] 本地估算 input_tokens={input_tokens}");
        return json_response(&json!({ "input_tokens": input_tokens }), StatusCode::OK);
    }

    // 图片生成协议只接入 /v1/images/generations（JSON，同步非流式）。
    // edits / variations 是 multipart 端点，不按请求体形状猜，明确拒绝。
    if crate::image::is_image_family_path(path) && !crate::image::is_images_path(path) {
        return openai_error_response(
            StatusCode::NOT_FOUND,
            &format!(
                "endpoint '{path}' is not supported; only /v1/images/generations is supported \
                 (pass 'image' in the generation request for editing)"
            ),
        );
    }
    // 图片路径打到了非图片服务：提示改 api（而非按 chat 转换把 prompt 字段丢掉）
    if crate::image::is_images_path(path) && mode != DispatchMode::Images {
        return openai_error_response(
            StatusCode::BAD_REQUEST,
            &format!(
                "服务 '{}' 未声明图片入口协议，不能接 /v1/images/generations；请把服务 api 设为 openai-images",
                svc.name
            ),
        );
    }

    // 视频 / 音频的路径族守门：不支持的子路径明确 404，专用服务不被别的路径借走。
    if crate::video::is_video_path(path) && !crate::video::is_video_create_path(path) {
        return openai_error_response(
            StatusCode::NOT_FOUND,
            &format!(
                "endpoint '{path}' is not supported on POST; use POST /v1/videos, \
                 GET /v1/videos/{{id}} or GET /v1/videos/{{id}}/content"
            ),
        );
    }
    if crate::video::is_video_create_path(path) && mode != DispatchMode::Videos {
        return openai_error_response(
            StatusCode::BAD_REQUEST,
            &format!(
                "服务 '{}' 未声明视频入口协议，不能接 /v1/videos；请把服务 api 设为 openai-videos",
                svc.name
            ),
        );
    }
    if crate::audio::is_audio_path(path)
        && !crate::audio::is_audio_speech_path(path)
        && !crate::audio::is_audio_multipart_path(path)
    {
        return openai_error_response(
            StatusCode::NOT_FOUND,
            &format!(
                "endpoint '{path}' is not supported; use /v1/audio/speech, \
                 /v1/audio/transcriptions or /v1/audio/translations"
            ),
        );
    }
    if crate::audio::is_audio_speech_path(path) && mode != DispatchMode::Audio {
        return openai_error_response(
            StatusCode::BAD_REQUEST,
            &format!(
                "服务 '{}' 未声明音频入口协议，不能接 /v1/audio/speech；请把服务 api 设为 openai-audio",
                svc.name
            ),
        );
    }

    match mode {
        DispatchMode::Claude => {
            let stream = payload
                .get("stream")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            tracing::info!(
                "[REQ] received model={} stream={stream} bytes={} messages={} tools={} has_thinking={} elapsed={:.3}s",
                payload.get("model").and_then(|v| v.as_str()).unwrap_or(""),
                body.len(),
                payload.get("messages").and_then(|v| v.as_array()).map(|a| a.len()).unwrap_or(0),
                payload.get("tools").and_then(|v| v.as_array()).map(|a| a.len()).unwrap_or(0),
                payload.get("thinking").is_some(),
                req_start.elapsed().as_secs_f64(),
            );
            let openai_req = strip_cache_control(&convert_request(&payload, &svc));
            if stream {
                claude::handle_stream(st, &svc, &openai_req, query, req_start).await
            } else {
                claude::handle_non_stream(st, &svc, &openai_req, query, req_start).await
            }
        }
        // codex / direct 分支（分发顺序与上游错误语义保持一致）
        DispatchMode::Codex => {
            if svc.account.openai_url.is_empty() {
                return openai_error_response(
                    StatusCode::BAD_REQUEST,
                    "该账号没有 OpenAI 端点，无法服务 OpenAI 客户端（Codex）。\
                     请为该账号配置 openai_url，或改用 Claude Code / Anthropic 客户端。",
                );
            }
            let stream = payload
                .get("stream")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            let req_model = payload
                .get("model")
                .and_then(|v| v.as_str())
                .filter(|s| !s.is_empty())
                .unwrap_or(&svc.model);
            let upstream_str = match svc.upstream_api {
                UpstreamApi::OpenaiCompletions => "openai-completions",
                UpstreamApi::OpenaiResponses => "openai-responses",
                UpstreamApi::OpenaiImages => "openai-images",
                UpstreamApi::DashscopeImages => "dashscope-images",
                UpstreamApi::OpenaiVideos => "openai-videos",
                UpstreamApi::DashscopeVideos => "dashscope-videos",
                UpstreamApi::OpenaiAudio => "openai-audio",
                UpstreamApi::DashscopeAudio => "dashscope-audio",
            };
            tracing::info!(
                "[REQ][codex] model={req_model} stream={stream} api={} upstream={upstream_str} bytes={} elapsed={:.3}s",
                svc.api.map(|_| "set").unwrap_or("auto"),
                body.len(),
                req_start.elapsed().as_secs_f64(),
            );
            // api=openai-completions：Chat 整包透传（直连上游，零转换）
            if svc.api == Some(OpenaiApi::OpenaiCompletions) {
                // developer 角色降级为 system（DeepSeek 等上游不接受 developer）；
                // 未修改时透传原始 body 字节（因此别名改写仅在该分支 normalize_roles
                // 命中、或 override=false 且角色有降级时，才随重序列化生效）
                let mut p = payload;
                let body = if normalize_roles(&mut p) {
                    serde_json::to_vec(&p).unwrap_or(body)
                } else {
                    body
                };
                return codex::passthrough(
                    st,
                    &svc,
                    body,
                    req_start,
                    query,
                    codex::PassthroughOpts {
                        stream,
                        target_override: None,
                        responses_usage: false,
                    },
                )
                .await;
            }
            // api=openai-responses + upstream=responses：Responses 整包透传（如 DeepSeek 官方）
            if svc.api == Some(OpenaiApi::OpenaiResponses)
                && svc.upstream_api == UpstreamApi::OpenaiResponses
            {
                let target = o2a_config::responses_url(&svc.account.openai_url);
                let mut p = payload;
                let body = if normalize_roles(&mut p) {
                    serde_json::to_vec(&p).unwrap_or(body)
                } else {
                    body
                };
                return codex::passthrough(
                    st,
                    &svc,
                    body,
                    req_start,
                    None,
                    codex::PassthroughOpts {
                        stream,
                        target_override: Some(target),
                        responses_usage: true,
                    },
                )
                .await;
            }
            // 其余：Responses → Chat 转换（含 Chat 入直通分支）
            let chat = responses_to_chat(&payload, &svc);
            let chat_body = serde_json::to_vec(&chat).unwrap_or_default();
            if stream {
                codex::openai_stream(st, &svc, &payload, chat_body, query, req_start).await
            } else {
                codex::openai_non_stream(st, &svc, &payload, chat_body, query, req_start).await
            }
        }
        DispatchMode::Direct => {
            let stream = payload
                .get("stream")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            tracing::info!(
                "[REQ][direct] model={} stream={stream} bytes={} elapsed={:.3}s",
                payload.get("model").and_then(|v| v.as_str()).unwrap_or(""),
                body.len(),
                req_start.elapsed().as_secs_f64(),
            );
            // direct 透传也遵循 override_model / max_tokens 默认值契约
            let mut p = payload;
            let mut modified = false;
            if svc.override_model
                && p.get("model").cloned().unwrap_or(Value::Null) != json!(svc.model)
            {
                if let Some(obj) = p.as_object_mut() {
                    obj.insert("model".into(), json!(svc.model));
                }
                modified = true;
            }
            // 客户端已用任一上限字段（max_tokens / max_completion_tokens /
            // max_output_tokens）声明过，就不再注入服务上限：两个上限字段并存时
            // 上游可能判参数冲突，且客户端显式值本就优先。
            let cap_declared = p
                .as_object()
                .map(o2a_convert::client_declared_output_cap)
                .unwrap_or(false);
            if !cap_declared {
                // 仅服务显式声明了上限才注入；未声明则原样透传，交上游缺省
                if let Some(mt) = svc.max_tokens {
                    if let Some(obj) = p.as_object_mut() {
                        obj.insert("max_tokens".into(), json!(mt));
                        modified = true;
                    }
                }
            }
            let body = if modified {
                serde_json::to_vec(&p).unwrap_or(body)
            } else {
                body
            };
            if stream {
                direct::direct_stream(st, &svc, path, body, query, req_start, &client_headers).await
            } else {
                direct::direct_non_stream(st, &svc, path, body, query, req_start, &client_headers)
                    .await
            }
        }
        DispatchMode::Images => {
            if !crate::image::is_images_path(path) {
                return openai_error_response(
                    StatusCode::BAD_REQUEST,
                    &format!("图片服务 '{}' 仅支持 POST /v1/images/generations", svc.name),
                );
            }
            crate::image::handle(st, &svc, payload, req_start).await
        }
        DispatchMode::Videos => {
            if !crate::video::is_video_create_path(path) {
                return openai_error_response(
                    StatusCode::BAD_REQUEST,
                    &format!(
                        "视频服务 '{}' 仅支持 POST /v1/videos；查询走 GET /v1/videos/{{id}}",
                        svc.name
                    ),
                );
            }
            crate::video::handle_create(st, &svc, payload, req_start).await
        }
        DispatchMode::Audio => {
            if !crate::audio::is_audio_speech_path(path) {
                return openai_error_response(
                    StatusCode::BAD_REQUEST,
                    &format!(
                        "音频服务 '{}' 的 JSON 入口仅支持 POST /v1/audio/speech；\
                         转写请用 multipart /v1/audio/transcriptions",
                        svc.name
                    ),
                );
            }
            crate::audio::handle_speech(st, &svc, payload, req_start).await
        }
        DispatchMode::Auto => {
            // resolve_mode 已把 auto 归约为具体模式；防御分支（不可达）
            openai_error_response(StatusCode::BAD_REQUEST, "invalid json")
        }
    }
}
