//! 路由与 GET 端点（请求路由 + /models 的模型条目展开）。
//! POST 转发统一交给 [`crate::proxy::handle_proxy`] 按分发模式派发。

use std::sync::Arc;

use axum::extract::{DefaultBodyLimit, Request, State};
use axum::http::{header, HeaderMap, HeaderValue, Method, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::any;
use axum::Router;
use serde_json::{json, Value};

use crate::auth;
use crate::reload;
use crate::state::{ServiceState, MAX_BODY_SIZE};

pub fn build_router(st: Arc<ServiceState>) -> Router {
    Router::new()
        .route("/", any(handle_any))
        .route("/{*tail}", any(handle_any))
        .layer(DefaultBodyLimit::max(MAX_BODY_SIZE))
        .with_state(st)
}

pub fn json_response(v: &Value, status: StatusCode) -> Response {
    (
        status,
        [(header::CONTENT_TYPE, "application/json")],
        serde_json::to_vec(v).unwrap_or_default(),
    )
        .into_response()
}

/// Anthropic 风格错误体（M3 流式/上游错误使用）。
pub fn error_response(status: StatusCode, message: &str) -> Response {
    json_response(
        &json!({"type": "error", "error": {"type": "api_error", "message": message}}),
        status,
    )
}

/// OpenAI 风格错误体。
pub fn openai_error_response(status: StatusCode, message: &str) -> Response {
    json_response(
        &json!({"error": {"message": message, "type": "api_error"}}),
        status,
    )
}

async fn handle_any(State(st): State<Arc<ServiceState>>, mut req: Request) -> Response {
    if crate::attribution::strip_agent_prefix(&mut req).is_err() {
        return json_response(
            &json!({"error":"invalid local agent path"}),
            StatusCode::BAD_REQUEST,
        );
    }
    let path = req.uri().path().to_string();
    let method = req.method().clone();

    // 1) 鉴权
    if !auth::check(&st, req.headers(), &path) {
        return auth::error_response();
    }
    // 2) POST /_reload：触发热重载（异步执行，立即返回）
    if method == Method::POST && path == "/_reload" {
        return match st.engine.as_ref().and_then(|w| w.upgrade()) {
            Some(engine) => {
                tokio::spawn(reload::do_reload(engine));
                json_response(&json!({"status": "reloading"}), StatusCode::OK)
            }
            None => json_response(&json!({"error": "reload not supported"}), StatusCode::OK),
        };
    }
    // 3) POST /pricing-reload：清定价缓存（下次读取按新 pricing.json 重算）
    if method == Method::POST && path == "/pricing-reload" {
        if let Some(reg) = &st.stats_registry {
            reg.clear_pricing_cache();
        }
        return json_response(&json!({"status": "pricing reloaded"}), StatusCode::OK);
    }
    // 4) 方法门禁：独立端口只承载 GET 查询与 POST 转发。
    //    PUT/DELETE/OPTIONS/HEAD 等此前会一路落到下面的代理分发：空 body 被当成一次
    //    真实转发打给上游（OPTIONS 预检也会变成模型请求），还会写进统计。这里直接
    //    405 + JSON 错误体，不读 body、不碰上游、不记统计。
    //    位置在 /_reload、/pricing-reload（POST 管理端点）与 GET 分支之前：放行集合
    //    只有 GET/POST，既有管理端点与 /health、/models 等 GET 语义都不受影响。
    //    错误体形状跟同文件同类错误（body 解析失败）一致，按服务当前 mode 选：
    //    codex（OpenAI 客户端）收 {"error":{"message":…}}，其余收 Anthropic 的
    //    {"type":"error","error":…}。形状固定成 Anthropic 时，OpenAI 形状的客户端
    //    读不出 error.message，会把门禁错误当成无法解析的响应。
    if method != Method::POST && method != Method::GET {
        tracing::warn!("[engine] 不支持的方法 {method}：仅支持 GET/POST，返回 405 不转发");
        let mode = st.service.read().unwrap_or_else(|e| e.into_inner()).mode();
        return if matches!(
            mode,
            o2a_config::DispatchMode::Codex
                | o2a_config::DispatchMode::Images
                | o2a_config::DispatchMode::Videos
                | o2a_config::DispatchMode::Audio
        ) {
            openai_error_response(
                StatusCode::METHOD_NOT_ALLOWED,
                "method not allowed: only GET and POST are supported",
            )
        } else {
            error_response(
                StatusCode::METHOD_NOT_ALLOWED,
                "method not allowed: only GET and POST are supported",
            )
        };
    }
    // 5) 重载期间请求明确 503 + Retry-After（/health 保持探活）。
    //    引擎级标记。
    let engine_reloading = st
        .engine
        .as_ref()
        .and_then(|w| w.upgrade())
        .map(|e| e.reloading.active())
        .unwrap_or(false);
    if engine_reloading && path != "/health" {
        // 与同类错误一致：形状按客户端协议选（Anthropic 客户端要求顶层 type=error，
        // 否则读不出错误内容）；Retry-After 头与响应体里的字段都给出重试提示。
        let msg = "service is reloading, retry shortly";
        let body = match st.service.read().unwrap_or_else(|e| e.into_inner()).mode() {
            o2a_config::DispatchMode::Codex
            | o2a_config::DispatchMode::Images
            | o2a_config::DispatchMode::Videos
            | o2a_config::DispatchMode::Audio => json!({
                "error": {"type": "api_error", "message": msg, "retry_after": 2},
            }),
            _ => json!({
                "type": "error",
                "error": {"type": "api_error", "message": msg, "retry_after": 2},
            }),
        };
        let mut resp = json_response(&body, StatusCode::SERVICE_UNAVAILABLE);
        resp.headers_mut()
            .insert(header::RETRY_AFTER, HeaderValue::from_static("2"));
        return resp;
    }
    // 6) GET 端点（/quota 含 await，且不应持有 svc 读锁跨 await —— 在 handle_get 之外分流）
    if method == Method::GET {
        if path == "/quota" {
            return crate::m5_quota::handle_quota(&st, req.uri().query()).await;
        }
        if path == "/pricing-meta" {
            return crate::m5_quota::handle_pricing_meta(&st);
        }
        // 视频任务查询：没有 model 可以按请求体路由，按路径处理（独立端口就是本服务）。
        if crate::video::is_video_path(&path) {
            let req_start = std::time::Instant::now();
            let svc = st.service.read().unwrap_or_else(|e| e.into_inner()).clone();
            return match crate::video::video_get_parts(&path) {
                Some(parts) => {
                    crate::video::handle_get(
                        crate::attribution::RequestState::new(
                            st.clone(),
                            req.headers(),
                            "",
                            crate::attribution::Route::Service,
                        ),
                        &svc,
                        &parts.id,
                        parts.content,
                        None,
                        req_start,
                    )
                    .await
                }
                None => openai_error_response(
                    StatusCode::NOT_FOUND,
                    &format!(
                        "endpoint '{path}' is not supported; use GET /v1/videos/{{id}} \
                         or GET /v1/videos/{{id}}/content"
                    ),
                ),
            };
        }
        // headers 供 /v1/models 判定响应形状。
        let query = req.uri().query().map(str::to_string);
        let headers = req.headers().clone();
        return handle_get(&st, &path, query.as_deref(), &headers);
    }
    // 7) POST 代理分发（按分发模式分派到 claude / codex / direct 三条转发路径）
    crate::proxy::handle_proxy(st, req).await
}

fn client_str(c: o2a_config::ClientKind) -> &'static str {
    match c {
        o2a_config::ClientKind::Anthropic => "anthropic",
        o2a_config::ClientKind::Openai => "openai",
        o2a_config::ClientKind::Auto => "auto",
    }
}

// Public summaries must not expose URL credentials, signed queries or custom
// provider paths containing a token. Keep the conventional endpoint for clients.
fn public_target(target: &str) -> String {
    let Ok(url) = reqwest::Url::parse(target) else {
        return String::new();
    };
    if !matches!(url.scheme(), "http" | "https") {
        return String::new();
    }
    let origin = url.origin().ascii_serialization();
    match url.path() {
        "/v1/chat/completions" | "/v1/messages" | "/v1/responses" => {
            format!("{origin}{}", url.path())
        }
        _ => origin,
    }
}

#[test]
fn summary_never_echoes_endpoint_credentials() {
    assert_eq!(
        public_target("https://user:secret@example.org/key/token?api_key=private#sensitive"),
        "https://example.org"
    );
    assert_eq!(
        public_target("https://example.org/v1/messages?secret"),
        "https://example.org/v1/messages"
    );
    assert!(public_target("invalid sk-credential").is_empty());
}

/// GET 端点分发。
/// /quota 与 /pricing-meta 属 M5；未知 GET 路径回退根摘要。
fn handle_get(st: &ServiceState, path: &str, query: Option<&str>, headers: &HeaderMap) -> Response {
    let svc = st.service.read().unwrap_or_else(|e| e.into_inner());
    match path {
        // 与入口端口共用形状判定与渲染。
        "/models" | "/v1/models" => {
            let shape = crate::models::shape_of(headers, query);
            json_response(
                &crate::models::render(shape, &model_metas(&svc)),
                StatusCode::OK,
            )
        }
        "/status" => {
            let t = st.task_snapshot();
            json_response(
                &json!({
                    "active": t.active,
                    "active_streams": t.active_streams,
                    "last_finish": t.last_finish,
                    "last_activity": t.last_activity,
                    "service": svc.name,
                    "port": svc.port,
                    "mode": svc.mode().as_str(),
                }),
                StatusCode::OK,
            )
        }
        "/stats" => {
            // 统计禁用时明确报错（不 501）
            if !o2a_stats::is_cache_stats_enabled() {
                return json_response(&json!({"error": "cache stats is disabled"}), StatusCode::OK);
            }
            let Some(registry) = &st.stats_registry else {
                return openai_error_response(
                    StatusCode::NOT_IMPLEMENTED,
                    "stats registry unavailable",
                );
            };
            let qp = query_params(query);
            let period = qp.get("period").map(String::as_str).unwrap_or("day");
            let svc = st.service.read().unwrap_or_else(|e| e.into_inner());
            match qp.get("account") {
                // 账号级聚合：归并该账号下所有服务的 summary（load_config 反查）。
                // 另外必须带上入口服务：经聚合转发的流量记在入口名下、账号是真实转发账号，
                // 不带入口就查不到这部分（读取端按「服务 + 账号」过滤，不会串到别的账号）。
                Some(account_id) => {
                    let services = o2a_config::load_config();
                    let mut refs: Vec<o2a_stats::ServiceSummaryRef> = services
                        .iter()
                        .filter(|s| s.account.id == *account_id)
                        .map(|s| o2a_stats::ServiceSummaryRef {
                            name: s.name.clone(),
                            service_id: s.id.clone(),
                        })
                        .collect();
                    if let Some(entry) = services.iter().find(|s| s.is_entry()) {
                        if !refs.iter().any(|r| r.service_id == entry.id) {
                            refs.push(o2a_stats::ServiceSummaryRef {
                                name: entry.name.clone(),
                                service_id: entry.id.clone(),
                            });
                        }
                    }
                    json_response(
                        &o2a_stats::get_account_summary(registry.env(), account_id, &refs, period),
                        StatusCode::OK,
                    )
                }
                None => {
                    let no_cost = svc.pricing_mode != o2a_config::PricingMode::Token;
                    let stats = registry.get(
                        &svc.name,
                        &svc.id,
                        &svc.account.id,
                        &svc.account.name,
                        no_cost,
                    );
                    json_response(&stats.get_summary(period), StatusCode::OK)
                }
            }
        }
        "/quota" | "/pricing-meta" => unreachable!("由 handle_any 分流到 m5_quota"),
        _ => json_response(
            &json!({
                "status": "ok",
                "mode": svc.mode().as_str(),
                "client": client_str(svc.client),
                "account": svc.account.name,
                "target": public_target(svc.target_url()),
                "endpoints": [
                    "/stats?period=hour|day|all",
                    "/stats?account=<账号id>&period=day",
                    "/quota?account=<账号id>",
                    "/health",
                    "/status",
                ],
            }),
            StatusCode::OK,
        ),
    }
}

/// 最小查询串解析（k=v&…；值做 %XX 与 '+' 反转义）。
pub(crate) fn query_params(query: Option<&str>) -> std::collections::BTreeMap<String, String> {
    fn decode(s: &str) -> String {
        let s = s.replace('+', " ");
        let bytes = s.as_bytes();
        let mut out = Vec::with_capacity(bytes.len());
        let mut i = 0;
        while i < bytes.len() {
            if bytes[i] == b'%' && i + 2 < bytes.len() {
                let hex = |b: u8| (b as char).to_digit(16).map(|d| d as u8);
                if let (Some(h), Some(l)) = (hex(bytes[i + 1]), hex(bytes[i + 2])) {
                    out.push(h * 16 + l);
                    i += 3;
                    continue;
                }
            }
            out.push(bytes[i]);
            i += 1;
        }
        String::from_utf8_lossy(&out).into_owned()
    }
    let mut out = std::collections::BTreeMap::new();
    if let Some(q) = query {
        for pair in q.split('&') {
            if pair.is_empty() {
                continue;
            }
            let (k, v) = match pair.split_once('=') {
                Some((k, v)) => (k, v),
                None => (pair, ""),
            };
            out.insert(decode(k), decode(v));
        }
    }
    out
}

/// 单服务端口的模型条目元数据（渲染在 [`crate::models`]）。
///
/// 白名单为空 → 单条主模型；非空 → 白名单 ∪ 别名键，主模型恒在列。
pub fn model_metas(svc: &o2a_config::Service) -> Vec<crate::models::ModelMeta> {
    let mut names: Vec<String> = svc.models.clone();
    for k in svc.models_map.keys() {
        if !names.contains(k) {
            names.push(k.clone());
        }
    }
    let main = svc.model.clone();
    if names.is_empty() {
        return vec![
            crate::models::ModelMeta::new(main, svc.account.name.clone())
                .context(svc.max_tokens)
                .required(svc.override_model),
        ];
    }
    let upstream_values: std::collections::HashSet<&String> =
        svc.models_map.0.iter().map(|(_, v)| v).collect();
    if !main.is_empty() && !names.contains(&main) && !upstream_values.contains(&main) {
        names.insert(0, main.clone());
    }
    names
        .iter()
        .map(|m| {
            crate::models::ModelMeta::new(m.clone(), svc.account.name.clone())
                .context(svc.max_tokens)
                .required(svc.override_model && m == &main)
                .default_model(m == &main)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use axum::http::StatusCode;
    use serde_json::{json, Value};

    use crate::handlers::build_router;
    use crate::state::ServiceState;
    use crate::testutil::service_fixture;
    use o2a_config::ClientKind;

    /// mock 上游：记录每个到达的请求（"方法 路径"），用于断言方法门禁没有转发。
    struct MockUpstream {
        base: String,
        hits: Arc<Mutex<Vec<String>>>,
    }

    /// 任意方法都回一份非流式 chat completion。刻意用 `any` 路由：门禁失效时请求
    /// 会真的打到这里，`hits` 就能把它暴露出来（而不是连接错误之类的间接信号）。
    async fn spawn_mock() -> MockUpstream {
        let hits: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
        let hits_h = hits.clone();
        let app = axum::Router::new().route(
            "/v1/chat/completions",
            axum::routing::any(move |req: axum::extract::Request| {
                let hits = hits_h.clone();
                async move {
                    hits.lock()
                        .unwrap()
                        .push(format!("{} {}", req.method(), req.uri()));
                    axum::response::Response::builder()
                        .status(StatusCode::OK)
                        .header("content-type", "application/json")
                        .body(axum::body::Body::from(
                            json!({
                                "id": "chat-1",
                                "model": "m-main",
                                "choices": [{"message": {"role": "assistant", "content": "ok"},
                                             "finish_reason": "stop"}],
                                "usage": {"prompt_tokens": 3, "completion_tokens": 2},
                            })
                            .to_string(),
                        ))
                        .unwrap()
                }
            }),
        );
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
            .await
            .unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        MockUpstream {
            base: format!("http://{addr}/v1/chat/completions"),
            hits,
        }
    }

    /// anthropic 客户端 + OpenAI 上游 → claude 模式（与 proxy_tests 同一构造口径）。
    fn service(id: &str, openai_url: String) -> o2a_config::Service {
        service_fixture(id, ClientKind::Anthropic, None, openai_url, String::new())
    }

    async fn spawn_service(svc: o2a_config::Service) -> u16 {
        crate::testutil::spawn_service(svc).await.0
    }

    async fn call(
        method: &str,
        port: u16,
        path: &str,
        token: Option<&str>,
        body: Option<Value>,
    ) -> (StatusCode, Value) {
        let mut req = reqwest::Client::new().request(
            reqwest::Method::from_bytes(method.as_bytes()).unwrap(),
            format!("http://127.0.0.1:{port}{path}"),
        );
        if let Some(t) = token {
            req = req.bearer_auth(t);
        }
        if let Some(b) = body {
            req = req.json(&b);
        }
        let resp = req.send().await.unwrap();
        let status = resp.status();
        (status, resp.json::<Value>().await.unwrap_or(Value::Null))
    }

    /// 重载期间的 503 同样按客户端协议分形状（Anthropic 客户端需顶层 type=error），
    /// 并带 Retry-After 头与 retry_after 字段。
    #[tokio::test]
    async fn reloading_503_body_follows_client_protocol() {
        let dir = tempfile::tempdir().unwrap();
        let cfg_path = dir.path().join("config.json");
        std::fs::write(&cfg_path, "{}").unwrap();
        let engine = Arc::new(crate::state::EngineState::new(cfg_path, None).unwrap());
        // 占住重载标记：守卫 drop 之前引擎一直处于 reloading
        let _guard = engine.reloading.try_begin().expect("取得重载标记");

        for (client, openai_shape) in [(ClientKind::Anthropic, false), (ClientKind::Openai, true)] {
            let mut svc = service("svc-503", "http://127.0.0.1:1/v1/chat/completions".into());
            svc.client = client;
            let st = Arc::new(ServiceState::with_sink(
                svc,
                Some(Arc::downgrade(&engine)),
                Arc::new(crate::proxy::NoopSink),
            ));
            let router = build_router(st);
            let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
                .await
                .unwrap();
            let port = listener.local_addr().unwrap().port();
            tokio::spawn(async move {
                axum::serve(listener, router).await.unwrap();
            });

            let (status, body) = call(
                "POST",
                port,
                "/v1/chat/completions",
                Some("tok"),
                Some(json!({"model": "m", "messages": [{"role": "user", "content": "hi"}]})),
            )
            .await;
            assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{body}");
            assert_eq!(body["error"]["retry_after"], 2);
            if openai_shape {
                assert!(
                    body.get("type").is_none(),
                    "OpenAI 形状不带顶层 type: {body}"
                );
            } else {
                assert_eq!(body["type"], "error", "Anthropic 形状需顶层 type: {body}");
            }
        }
    }

    /// 方法门禁的两种错误体形状：状态码恒为 405、message 恒为门禁提示，形状随服务
    /// 当前 mode 变——Anthropic 服务收 `{"type":"error","error":{…}}`，
    /// `api=openai-completions` 服务收 `{"error":{"message":…}}`。
    async fn assert_method_gate_shape(port: u16, token: &str, openai_shape: bool) {
        for method in ["PUT", "DELETE", "OPTIONS"] {
            let (status, body) = call(
                method,
                port,
                "/v1/chat/completions",
                Some(token),
                Some(json!({"model": "m", "messages": [{"role": "user", "content": "hi"}]})),
            )
            .await;
            assert_eq!(status, StatusCode::METHOD_NOT_ALLOWED, "{method}: {body}");
            assert_eq!(body["error"]["type"], "api_error", "{method}: {body}");
            assert!(
                body["error"]["message"]
                    .as_str()
                    .unwrap_or("")
                    .contains("method not allowed"),
                "{method}: {body}"
            );
            if openai_shape {
                // OpenAI 形状：错误只挂在 error 下，没有 Anthropic 的顶层 type
                assert!(body["type"].is_null(), "{method}: {body}");
            } else {
                assert_eq!(body["type"], "error", "{method}: {body}");
            }
        }
    }

    /// 独立端口的方法门禁：非 GET/POST 一律 405，且不转发到上游；错误体形状按服务
    /// mode 选（Anthropic / OpenAI 两种都覆盖）；GET /health 与 POST 转发保持原语义。
    #[tokio::test]
    async fn non_get_post_methods_are_405_without_upstream_call() {
        let mock = spawn_mock().await;

        // Anthropic 形状服务（client=anthropic → claude 模式）
        let mut svc = service("svc-gate", mock.base.clone());
        svc.auth_token = "tk-gate".into();
        let port = spawn_service(svc).await;
        assert_method_gate_shape(port, "tk-gate", false).await;

        // OpenAI 形状服务（api=openai-completions → codex 模式）：同一个门禁，形状不同
        let mut svc_openai = service("svc-gate-openai", mock.base.clone());
        svc_openai.api = Some(o2a_config::OpenaiApi::OpenaiCompletions);
        svc_openai.auth_token = "tk-gate-openai".into();
        let port_openai = spawn_service(svc_openai).await;
        assert_method_gate_shape(port_openai, "tk-gate-openai", true).await;

        // OPTIONS 预检打到 /health 也不放行（GET 豁免只针对 GET 语义）
        let (status, _) = call("OPTIONS", port, "/health", None, None).await;
        assert_eq!(status, StatusCode::METHOD_NOT_ALLOWED);
        // 鉴权在门禁之前：无凭证的 PUT 是 401，不会被 405 掩盖
        let (status, _) = call("PUT", port, "/v1/chat/completions", None, None).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
        assert!(
            mock.hits.lock().unwrap().is_empty(),
            "非 GET/POST 不得转发到上游: {:?}",
            mock.hits.lock().unwrap()
        );

        // GET /health：鉴权豁免 + 200，不变
        let (status, body) = call("GET", port, "/health", None, None).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["status"], "ok");
        assert!(mock.hits.lock().unwrap().is_empty());

        // POST 转发：正常打到上游一次
        let (status, _) = call(
            "POST",
            port,
            "/v1/chat/completions",
            Some("tk-gate"),
            Some(
                json!({"model": "client-m", "max_tokens": 16, "stream": false,
                        "messages": [{"role": "user", "content": "hi"}]}),
            ),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        let hits = mock.hits.lock().unwrap().clone();
        assert_eq!(hits.len(), 1, "{hits:?}");
        assert!(hits[0].starts_with("POST "), "{hits:?}");
    }
}
