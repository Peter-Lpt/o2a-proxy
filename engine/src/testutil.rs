//! 引擎测试的共享夹具：假上游、SSE 收集器、统计记录器、服务构造器。
//!
//! 这些夹具原先在 `direct` / `claude` / `codex` / `proxy_tests` / `m4_tests` /
//! `handlers` 各自的测试模块里逐字重复，给 `Service` 加字段时要手改多处字面量。
//! 这里集中一份，各测试按需取用。

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::http::StatusCode;
use axum::response::Response;
use serde_json::Value;
use tokio::sync::mpsc;

use o2a_config::{ClientKind, ModelsMap, OpenaiApi, PricingMode, ServiceKind, UpstreamApi};

use crate::handlers::build_router;
use crate::proxy::{StatsMeta, StatsSink};
use crate::state::ServiceState;

// ---------------------------------------------------------------------------
// 统计记录器
// ---------------------------------------------------------------------------

/// 捕获型统计 sink：(model, usage, error)。
pub(crate) type Captured = (String, Value, Option<String>);

pub(crate) struct CapturingSink(pub(crate) Mutex<Vec<Captured>>);

impl StatsSink for CapturingSink {
    fn record(
        &self,
        _svc: &o2a_config::Service,
        model: &str,
        usage: &Value,
        error: Option<&str>,
        _meta: StatsMeta,
    ) {
        self.0
            .lock()
            .unwrap()
            .push((model.to_string(), usage.clone(), error.map(String::from)));
    }
}

/// 等一小段缓冲余量后取出捕获到的记录。
pub(crate) async fn records(sink: &Arc<CapturingSink>) -> Vec<Captured> {
    tokio::time::sleep(Duration::from_millis(30)).await;
    sink.0.lock().unwrap().clone()
}

// ---------------------------------------------------------------------------
// 服务构造器
// ---------------------------------------------------------------------------

/// 测试服务的最小公共形状：id/name 同名、账号 acc-1、模型 m-main、override_model 打开。
/// 差异项（override_model=false、额外 api 等）由调用方在返回值上改。
pub(crate) fn service_fixture(
    id: &str,
    client: ClientKind,
    api: Option<OpenaiApi>,
    openai_url: String,
    anthropic_url: String,
) -> o2a_config::Service {
    o2a_config::Service {
        id: id.to_string(),
        name: id.to_string(),
        account: o2a_config::Account {
            id: "acc-1".to_string(),
            name: "账号A".to_string(),
            api_key: "sk-test".to_string(),
            openai_url,
            anthropic_url,
            image_url: String::new(),
            video_url: String::new(),
            speech_url: String::new(),
            transcription_url: String::new(),
            api: String::new(),
            quota_source: "auto".to_string(),
            quota: None,
            defaults: Default::default(),
        },
        client,
        host: "127.0.0.1".into(),
        port: 0,
        model: "m-main".to_string(),
        override_model: true,
        max_tokens: Some(4096),
        api,
        upstream_api: UpstreamApi::OpenaiCompletions,
        thinking_mode: o2a_config::ThinkingMode::Auto,
        pricing_mode: PricingMode::Token,
        pricing_extra: None,
        pricing_raw: Value::String(String::new()),
        auth_token: String::new(),
        enabled: true,
        autostart: false,
        models: Vec::new(),
        models_map: ModelsMap::default(),
        model_policy: o2a_config::ModelPolicy::Clamp,
        mode_override: None,
        extra_upstream_headers: Vec::new(),
        kind: ServiceKind::Upstream,
        members: Vec::new(),
        providers: Vec::new(),
    }
}

// ---------------------------------------------------------------------------
// 假上游与 SSE 收集
// ---------------------------------------------------------------------------

/// 绑定随机端口并起服务，返回 base url。
pub(crate) async fn serve_router(router: axum::Router) -> String {
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
        .await
        .unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, router).await.unwrap();
    });
    format!("http://{addr}")
}

/// mock 上游：任何路径都回固定原始字节（非流式只读整包 body）。
pub(crate) async fn spawn_raw_upstream(content_type: &'static str, body: Vec<u8>) -> String {
    let handler = move |_req: axum::extract::Request| {
        let body = body.clone();
        async move {
            Response::builder()
                .status(StatusCode::OK)
                .header("content-type", content_type)
                .body(axum::body::Body::from(body))
                .unwrap()
        }
    };
    serve_router(
        axum::Router::new()
            .route("/{*tail}", axum::routing::post(handler))
            .with_state(()),
    )
    .await
}

/// mock 上游：按行下发 SSE（每行间隔 delay），发完即关闭连接。
pub(crate) async fn spawn_sse_upstream(lines: Vec<String>, delay: Duration) -> String {
    let handler = move |_req: axum::extract::Request| {
        let lines = lines.clone();
        async move {
            let (tx, rx) = tokio::sync::mpsc::channel::<Result<Vec<u8>, std::io::Error>>(8);
            tokio::spawn(async move {
                for line in lines {
                    if tx.send(Ok(line.into_bytes())).await.is_err() {
                        return;
                    }
                    tokio::time::sleep(delay).await;
                }
            });
            Response::builder()
                .status(StatusCode::OK)
                .header("content-type", "text/event-stream")
                .body(axum::body::Body::from_stream(
                    tokio_stream::wrappers::ReceiverStream::new(rx),
                ))
                .unwrap()
        }
    };
    serve_router(
        axum::Router::new()
            .route("/{*tail}", axum::routing::post(handler))
            .with_state(()),
    )
    .await
}

// ---------------------------------------------------------------------------
// 可编程 SSE mock（proxy_tests / m4_tests 共用）
// ---------------------------------------------------------------------------

pub(crate) struct MockUpstream {
    /// 上游根地址：`http://host:port`。
    pub(crate) addr: String,
    /// 以 `/v1/chat/completions` 结尾的完整 openai_url。
    pub(crate) base: String,
    /// 客户端断连（body 流被 drop）时置位。
    pub(crate) cancelled: Arc<AtomicBool>,
    /// (uri, body) 记录。
    pub(crate) captured: Arc<Mutex<Vec<(String, Value)>>>,
}

/// 起可编程 mock 上游：注册 chat / responses / messages / count_tokens 四个 POST 路由。
/// `raw_body` 为 Some 时任何状态码都回该原始 body（content-type=application/json）；
/// 否则 status != 200 回 `boom`，status == 200 按 `lines`（完整 SSE 行）逐行下发、
/// 每行间隔 `delay`，客户端断连时置位 `cancelled`。
pub(crate) async fn spawn_mock(
    status: u16,
    lines: Vec<String>,
    raw_body: Option<Vec<u8>>,
    delay: Duration,
) -> MockUpstream {
    let cancelled = Arc::new(AtomicBool::new(false));
    let captured: Arc<Mutex<Vec<(String, Value)>>> = Arc::new(Mutex::new(Vec::new()));
    let cancelled_h = cancelled.clone();
    let captured_h = captured.clone();

    let handler = move |req: axum::extract::Request| async move {
        let uri = req.uri().to_string();
        let body = axum::body::to_bytes(req.into_body(), 1 << 20)
            .await
            .unwrap_or_default();
        let payload: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
        captured_h.lock().unwrap().push((uri, payload));

        if let Some(raw) = &raw_body {
            return Response::builder()
                .status(StatusCode::from_u16(status).unwrap())
                .header("content-type", "application/json")
                .body(axum::body::Body::from(raw.clone()))
                .unwrap();
        }
        if status != 200 {
            return Response::builder()
                .status(StatusCode::from_u16(status).unwrap())
                .body(axum::body::Body::from("boom"))
                .unwrap();
        }
        let (tx, rx) = mpsc::channel::<Result<Vec<u8>, std::io::Error>>(4);
        let cancelled_t = cancelled_h.clone();
        tokio::spawn(async move {
            for line in lines {
                if tx.send(Ok(line.into_bytes())).await.is_err() {
                    // 接收端被 drop：客户端断连，上游被取消
                    cancelled_t.store(true, Ordering::SeqCst);
                    return;
                }
                tokio::time::sleep(delay).await;
            }
            // 正常结束不置位 cancelled
        });
        Response::builder()
            .status(StatusCode::OK)
            .header("content-type", "text/event-stream")
            .body(axum::body::Body::from_stream(
                tokio_stream::wrappers::ReceiverStream::new(rx),
            ))
            .unwrap()
    };

    let app = axum::Router::new()
        .route("/v1/chat/completions", axum::routing::post(handler.clone()))
        .route("/v1/responses", axum::routing::post(handler.clone()))
        .route("/v1/messages", axum::routing::post(handler.clone()))
        .route("/v1/messages/count_tokens", axum::routing::post(handler))
        .with_state(());

    let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
        .await
        .unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    MockUpstream {
        addr: format!("http://{addr}"),
        base: format!("http://{addr}/v1/chat/completions"),
        cancelled,
        captured,
    }
}

// ---------------------------------------------------------------------------
// 被测服务启动
// ---------------------------------------------------------------------------

/// 起被测引擎服务（随机端口），返回 (端口, 服务状态)。
pub(crate) async fn spawn_service(mut svc: o2a_config::Service) -> (u16, Arc<ServiceState>) {
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
        .await
        .unwrap();
    let port = listener.local_addr().unwrap().port();
    svc.host = "127.0.0.1".into();
    svc.port = port as i64;
    let st = Arc::new(ServiceState::new(svc, None));
    let router = build_router(st.clone());
    tokio::spawn(async move {
        axum::serve(listener, router).await.unwrap();
    });
    (port, st)
}

/// 同上，但统计落到传入的 sink。
pub(crate) async fn spawn_service_with_sink(
    mut svc: o2a_config::Service,
    sink: Arc<dyn StatsSink>,
) -> (u16, Arc<ServiceState>) {
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
        .await
        .unwrap();
    let port = listener.local_addr().unwrap().port();
    svc.host = "127.0.0.1".into();
    svc.port = port as i64;
    let st = Arc::new(ServiceState::with_sink(svc, None, sink));
    let router = build_router(st.clone());
    tokio::spawn(async move {
        axum::serve(listener, router).await.unwrap();
    });
    (port, st)
}

// ---------------------------------------------------------------------------
// SSE 文本解析
// ---------------------------------------------------------------------------

/// 解析客户端收到的 SSE 文本为 (事件类型, JSON)：
/// 类型优先取 `event:` 行，退化为帧体 `type` 字段（整包透传的上游帧只有 data 行）。
pub(crate) fn parse_sse(text: &str) -> Vec<(String, Value)> {
    let mut out = Vec::new();
    let mut cur_type: Option<String> = None;
    for line in text.lines() {
        if let Some(t) = line.strip_prefix("event: ") {
            cur_type = Some(t.to_string());
        } else if let Some(d) = line.strip_prefix("data: ") {
            let v: Value = serde_json::from_str(d.trim()).unwrap_or(Value::Null);
            let ty = cur_type
                .clone()
                .or_else(|| v.get("type").and_then(|t| t.as_str()).map(String::from))
                .unwrap_or_default();
            out.push((ty, v));
            cur_type = None;
        }
    }
    out
}

/// 把 JSON payload 包成一行 `data: ...` SSE（含空行结尾）。
pub(crate) fn data_line(v: &Value) -> String {
    format!("data: {v}\n\n")
}
