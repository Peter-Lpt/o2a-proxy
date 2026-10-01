//! direct 模式 handler（对齐 Python engine.py `handle_direct_stream` /
//! `handle_direct_non_stream` / `upstream_direct_headers`）。
//! Anthropic 原生透传：请求体除 model/max_tokens 契约注入外原样转发，
//! 响应原样返回，旁路抓 usage 记统计（message_start / message_delta 的
//! Anthropic usage、其余事件的 OpenAI usage、prompt_tokens 存在则转换）。

use std::sync::Arc;
use std::time::Instant;

use axum::http::{header, HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use serde_json::{json, Value};
use tokio::sync::mpsc;

use o2a_config::Service;
use o2a_convert::convert_usage;

use crate::handlers::error_response;
use crate::proxy::{build_target_with_path, merge_request_attribution, stats_meta};
use crate::sse_pump::{raw_line, send_stream_error, split_line, sse_response};
use crate::state::STREAM_TIMEOUT;
use crate::state::{classify, ServiceState};
use crate::upstream::{clip, next_chunk_bounded, read_body_timed, send_timed};

/// 上游请求头（对齐 `upstream_direct_headers`）：
/// Bearer + x-api-key + anthropic-version + 转发客户端 anthropic-beta + 归因头。
pub fn upstream_direct_headers(svc: &Service, client: Option<&axum::http::HeaderMap>) -> HeaderMap {
    let mut headers = HeaderMap::new();
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/json"),
    );
    if let Ok(v) = HeaderValue::from_str(&format!("Bearer {}", svc.api_key())) {
        headers.insert(header::AUTHORIZATION, v);
    }
    if let Ok(v) = HeaderValue::from_str(svc.api_key()) {
        headers.insert(header::HeaderName::from_static("x-api-key"), v);
    }
    headers.insert(
        header::HeaderName::from_static("anthropic-version"),
        HeaderValue::from_static("2023-06-01"),
    );
    // 转发客户端 anthropic-beta（prompt caching / web search 等门控特性）
    if let Some(h) = client {
        if let Some(beta) = h.get("anthropic-beta") {
            headers.insert(
                header::HeaderName::from_static("anthropic-beta"),
                beta.clone(),
            );
        }
    }
    // opencode.ai 会话归因等每请求头（handle_proxy 已在原始 payload 上派生；
    // 非 opencode 账号为空，等价原行为）
    merge_request_attribution(&mut headers, svc);
    headers
}

fn merge_usage(latest: &mut Value, u: &Value) {
    if !u.is_object() || u.as_object().is_some_and(|m| m.is_empty()) {
        return;
    }
    if !latest.is_object() {
        *latest = json!({});
    }
    if let (Some(dst), Some(src)) = (latest.as_object_mut(), u.as_object()) {
        for (k, v) in src {
            dst.insert(k.clone(), v.clone());
        }
    }
}

pub async fn direct_stream(
    st: Arc<ServiceState>,
    svc: &Service,
    path: &str,
    body: Vec<u8>,
    query: Option<&str>,
    req_start: Instant,
    client_headers: &axum::http::HeaderMap,
) -> Response {
    let target = build_target_with_path(svc, path, query);
    tracing::info!(
        "[FWD][direct] forwarding stream url={target} bytes={}",
        body.len()
    );

    let rb = st
        .client
        .post(&target)
        .headers(upstream_direct_headers(svc, Some(client_headers)))
        .body(body.clone());
    let up = match send_timed(rb).await {
        Ok(r) => r,
        Err(fail) => {
            let msg = fail.message();
            tracing::error!("[direct] {msg}");
            st.stats.record(
                svc,
                &svc.model,
                &json!({}),
                Some(&msg),
                stats_meta(req_start, None, 0),
            );
            return error_response(fail.status(), &format!("upstream error: {msg}"));
        }
    };
    // 引擎侧自动重试（st.retry.enabled 时）：可重试错误按退避重放；成功则继续正常处理，失败走透传
    // (direct 为 Anthropic 透传，用通用分类；千问特有判据见 o2a_retry::qianwen)
    let mut up = if up.status() == StatusCode::OK {
        up
    } else {
        let settings = st.retry.clone();
        let outcome = if settings.enabled {
            o2a_retry::retry_upstream(&settings, o2a_retry::classify, up, || {
                let rb = st
                    .client
                    .post(&target)
                    .headers(upstream_direct_headers(svc, Some(client_headers)))
                    .body(body.clone());
                async move { send_timed(rb).await.map_err(|e| e.message()) }
            })
            .await
        } else {
            Err(o2a_retry::RetryExhausted::from_response(up).await)
        };
        match outcome {
            Ok(ok) => ok,
            Err(ex) => {
                let status = ex.status;
                let err = ex.body;
                tracing::error!("[direct] upstream HTTP {status}: {}", clip(&err, 500));
                o2a_retry::record_retry_decision(status, &err, o2a_retry::classify);
                let mut resp = error_response(
                    StatusCode::from_u16(status.as_u16()).unwrap_or(StatusCode::BAD_GATEWAY),
                    &format!("upstream error: {err}"),
                );
                o2a_retry::attach_retry_after_if_missing(
                    status,
                    &err,
                    resp.headers_mut(),
                    o2a_retry::classify,
                );
                st.stats.record(
                    svc,
                    &svc.model,
                    &json!({}),
                    Some(&format!("upstream HTTP {status}")),
                    stats_meta(req_start, None, 0),
                );
                return resp;
            }
        }
    };

    let (tx, rx) = mpsc::channel::<Result<axum::body::Bytes, std::io::Error>>(32);
    let svc_c = svc.clone();
    let stats = st.stats.clone();
    let task_st = st.clone();

    tokio::spawn(async move {
        {
            task_st.task_begin();
        }
        let mut latest_usage: Option<Value> = None;
        let mut stop_reason: Option<String> = None;
        let mut first_chunk_ts: Option<Instant> = None;

        let mut line_buf: Vec<u8> = Vec::new();
        let mut first_seen = false;
        // 空流判据：只有见过真实 `data:` 行才算有产出（空行与 `:` 注释行不算）。
        // 与 codex passthrough / chat 直通统一口径；只用「转发过任意行」会把只发
        // 心跳注释的流误判成功，而空 usage 又会被 stats_sink 短路成零记录。
        let mut saw_data = false;
        // 客户端断连单独记：不能因为这次请求没抓到 usage 就在统计里消失
        let mut client_gone = false;
        let mut pump_error: Option<String> = None;
        'pump: loop {
            let chunk = match next_chunk_bounded(&mut up, first_seen, STREAM_TIMEOUT).await {
                Ok(Some(bytes)) => bytes,
                Ok(None) => {
                    if !saw_data {
                        // 200 + 零数据行：上游没产出任何东西，不能当成功
                        let msg = "upstream returned 200 with empty stream".to_string();
                        tracing::error!("[direct] {msg}");
                        send_stream_error(&tx, &msg).await;
                        pump_error = Some(msg);
                    }
                    break 'pump;
                }
                Err(fail) => {
                    let msg = fail.message();
                    tracing::error!("[direct] upstream failed: {msg}");
                    send_stream_error(&tx, &msg).await;
                    pump_error = Some(msg);
                    break 'pump;
                }
            };
            first_seen = true;
            line_buf.extend_from_slice(&chunk);
            while let Some(line) = split_line(&mut line_buf) {
                // 原样透传
                if !raw_line(&tx, &line).await {
                    // ClientGone：静默返回客户端侧，但收尾仍要留一条统计
                    client_gone = true;
                    break 'pump;
                }
                let Ok(line) = std::str::from_utf8(&line) else {
                    continue;
                };
                let line = line.trim();
                if !line.starts_with("data:") {
                    continue;
                }
                saw_data = true;
                if first_chunk_ts.is_none() {
                    first_chunk_ts = Some(Instant::now());
                }
                let data = line[5..].trim();
                if data == "[DONE]" {
                    break 'pump;
                }
                let Ok(ev) = serde_json::from_str::<Value>(data) else {
                    continue;
                };
                // Anthropic 全量 usage 在 message_start / message_delta
                match ev.get("type").and_then(|v| v.as_str()) {
                    Some("message_start") => {
                        let u = ev.get("message").cloned().unwrap_or(json!({}));
                        let u = u.get("usage").cloned().unwrap_or(Value::Null);
                        if u.as_object().is_some_and(|o| !o.is_empty()) {
                            latest_usage = Some(u);
                        }
                    }
                    Some("message_delta") => {
                        let u = ev.get("usage").cloned().unwrap_or(Value::Null);
                        if u.as_object().is_some_and(|o| !o.is_empty()) {
                            latest_usage.get_or_insert_with(|| json!({}));
                            if let Some(l) = latest_usage.as_mut() {
                                merge_usage(l, &u);
                            }
                        }
                        if let Some(sr) = ev
                            .get("delta")
                            .and_then(|d| d.get("stop_reason"))
                            .and_then(|v| v.as_str())
                        {
                            stop_reason = Some(sr.to_string());
                        }
                    }
                    // OpenAI 兼容流式：usage 通常出现在最后一个 chunk
                    _ => {
                        if let Some(u) = ev.get("usage") {
                            if u.as_object().is_some_and(|o| !o.is_empty()) {
                                latest_usage.get_or_insert_with(|| json!({}));
                                if let Some(l) = latest_usage.as_mut() {
                                    merge_usage(l, u);
                                }
                            }
                        }
                    }
                }
            }
        }

        // usage 兼容两种格式（prompt_tokens 存在 → 转换）。
        // 失败/断连路径即使没抓到 usage 也记一条：否则这次请求在统计里完全不存在。
        // 断连与 codex / claude 的口径一致，统一记 "client disconnected"。
        let error = match (pump_error.as_deref(), client_gone) {
            (Some(msg), _) => Some(msg),
            (None, true) => Some("client disconnected"),
            (None, false) => None,
        };
        if let Some(mut u) = latest_usage {
            let is_openai_style =
                u.get("prompt_tokens").is_some() || u.get("completion_tokens").is_some();
            if is_openai_style {
                u = convert_usage(Some(&u));
            }
            let out_tokens = u.get("output_tokens").and_then(|v| v.as_i64()).unwrap_or(0);
            stats.record(
                &svc_c,
                &svc_c.model,
                &u,
                error,
                stats_meta(req_start, first_chunk_ts, out_tokens),
            );
        } else if error.is_some() {
            // 无 usage 的失败也留一条：否则请求在统计里完全不存在
            stats.record(
                &svc_c,
                &svc_c.model,
                &json!({}),
                error,
                stats_meta(req_start, first_chunk_ts, 0),
            );
        }
        {
            task_st.task_finish(classify(stop_reason.as_deref(), false));
            task_st.task_end();
        }
    });

    sse_response(rx)
}

pub async fn direct_non_stream(
    st: Arc<ServiceState>,
    svc: &Service,
    path: &str,
    body: Vec<u8>,
    query: Option<&str>,
    req_start: Instant,
    client_headers: &axum::http::HeaderMap,
) -> Response {
    let target = build_target_with_path(svc, path, query);
    tracing::info!(
        "[FWD][direct] forwarding(non-stream) url={target} bytes={} elapsed={:.3}s",
        body.len(),
        req_start.elapsed().as_secs_f64()
    );

    let rb = st
        .client
        .post(&target)
        .headers(upstream_direct_headers(svc, Some(client_headers)))
        .body(body.clone());
    let up = match send_timed(rb).await {
        Ok(r) => r,
        Err(fail) => {
            let msg = fail.message();
            tracing::error!("[direct] {msg}");
            st.stats.record(
                svc,
                &svc.model,
                &json!({}),
                Some(&msg),
                stats_meta(req_start, None, 0),
            );
            return error_response(fail.status(), &format!("upstream error: {msg}"));
        }
    };
    // 引擎侧自动重试（st.retry.enabled 时）：可重试错误按退避重放；成功则继续正常处理，失败走透传
    // (direct 为 Anthropic 透传，用通用分类；千问特有判据见 o2a_retry::qianwen)
    let up = if up.status() == StatusCode::OK {
        up
    } else {
        let settings = st.retry.clone();
        let outcome = if settings.enabled {
            o2a_retry::retry_upstream(&settings, o2a_retry::classify, up, || {
                let rb = st
                    .client
                    .post(&target)
                    .headers(upstream_direct_headers(svc, Some(client_headers)))
                    .body(body.clone());
                async move { send_timed(rb).await.map_err(|e| e.message()) }
            })
            .await
        } else {
            Err(o2a_retry::RetryExhausted::from_response(up).await)
        };
        match outcome {
            Ok(ok) => ok,
            Err(ex) => {
                let status = ex.status;
                let err = ex.body;
                tracing::error!("[direct] upstream error {status}: {err}");
                o2a_retry::record_retry_decision(status, &err, o2a_retry::classify);
                let mut resp = error_response(
                    StatusCode::from_u16(status.as_u16()).unwrap_or(StatusCode::BAD_GATEWAY),
                    &format!("upstream error: {err}"),
                );
                o2a_retry::attach_retry_after_if_missing(
                    status,
                    &err,
                    resp.headers_mut(),
                    o2a_retry::classify,
                );
                st.stats.record(
                    svc,
                    &svc.model,
                    &json!({}),
                    Some(&format!("upstream HTTP {status}")),
                    stats_meta(req_start, None, 0),
                );
                return resp;
            }
        }
    };
    // 状态码先取出：`up` 随后按值交给 read_body_timed，非 JSON 日志要报真实上游状态码
    let up_status = up.status();
    let raw = match read_body_timed(up).await {
        Ok(b) => b,
        Err(fail) => {
            let msg = fail.message();
            tracing::error!("[direct] {msg}");
            st.stats.record(
                svc,
                &svc.model,
                &json!({}),
                Some(&msg),
                stats_meta(req_start, None, 0),
            );
            return error_response(fail.status(), &format!("upstream error: {msg}"));
        }
    };
    // 旁路提取 usage / 任务状态（解析失败不影响原样返回）
    if let Ok(data) = serde_json::from_slice::<Value>(&raw) {
        let model = data
            .get("model")
            .and_then(|v| v.as_str())
            .unwrap_or(&svc.model)
            .to_string();
        let mut usage = data.get("usage").cloned().unwrap_or(Value::Null);
        // 兼容 Anthropic(input_tokens) 与 OpenAI(prompt_tokens/completion_tokens) 两种 usage 格式
        let is_openai_style =
            usage.get("prompt_tokens").is_some() || usage.get("completion_tokens").is_some();
        if is_openai_style {
            usage = convert_usage(Some(&usage));
        }
        let has_tokens = usage
            .get("input_tokens")
            .and_then(|v| v.as_i64())
            .unwrap_or(0)
            > 0
            || usage
                .get("output_tokens")
                .and_then(|v| v.as_i64())
                .unwrap_or(0)
                > 0;
        if has_tokens {
            st.stats
                .record(svc, &model, &usage, None, stats_meta(req_start, None, 0));
        }
        // 任务状态：Anthropic stop_reason == end_turn 视为最终答复
        let stop_reason = data.get("stop_reason").and_then(|v| v.as_str());
        st.task_finish(classify(stop_reason, false));
    } else {
        // 上游 200 但响应体不是 JSON：客户端可见行为不变（仍原样透传 body 与 200），
        // 但必须留痕——日志 + 统计，且统计带 error（空 usage 且 error 为 None 会被
        // stats_sink 短路），否则整条请求在统计里完全不存在。
        let snippet = String::from_utf8_lossy(&raw);
        tracing::error!(
            "[direct] upstream returned {up_status} but response body is not JSON: \
             model={} url={target} body={}",
            svc.model,
            clip(&snippet, 500)
        );
        st.stats.record(
            svc,
            &svc.model,
            &json!({}),
            Some("upstream returned 200 with non-JSON body"),
            stats_meta(req_start, None, 0),
        );
    }

    tracing::info!("[direct][nonstream] completed bytes={}", raw.len());
    (
        StatusCode::OK,
        [(
            header::CONTENT_TYPE,
            HeaderValue::from_static("application/json"),
        )],
        raw,
    )
        .into_response()
}

#[cfg(test)]
mod tests {
    //! direct 模式的最小端到端：axum mock 上游 + 捕获型 StatsSink。
    //! 覆盖「上游 200 + 非 JSON」留痕、空流判据统一、客户端断连留痕与正常流对照组。

    use std::sync::{Arc, Mutex};
    use std::time::{Duration, Instant};

    use axum::http::StatusCode;
    use axum::response::Response;
    use serde_json::{json, Value};

    use o2a_config::{ClientKind, ModelsMap, OpenaiApi, PricingMode, ServiceKind, UpstreamApi};

    use crate::handlers::build_router;
    use crate::proxy::StatsMeta;
    use crate::state::ServiceState;

    /// 捕获型统计 sink：(model, usage, error)。
    type Captured = (String, Value, Option<String>);

    struct CapturingSink(Mutex<Vec<Captured>>);

    impl crate::proxy::StatsSink for CapturingSink {
        fn record(
            &self,
            _svc: &o2a_config::Service,
            model: &str,
            usage: &Value,
            error: Option<&str>,
            _meta: StatsMeta,
        ) {
            self.0.lock().unwrap().push((
                model.to_string(),
                usage.clone(),
                error.map(String::from),
            ));
        }
    }

    /// direct 模式服务：Anthropic 端点账号 + api=anthropic-messages。
    fn direct_service(anthropic_url: String) -> o2a_config::Service {
        o2a_config::Service {
            id: "svc-direct-t".into(),
            name: "svc-direct-t".into(),
            kind: ServiceKind::Upstream,
            members: Vec::new(),
            providers: Vec::new(),
            account: o2a_config::Account {
                id: "acc-1".into(),
                name: "账号A".into(),
                api_key: "sk-test".into(),
                openai_url: String::new(),
                anthropic_url,
                api: String::new(),
                quota_source: "auto".into(),
                quota: None,
                defaults: Default::default(),
            },
            client: ClientKind::Anthropic,
            host: "127.0.0.1".into(),
            port: 0,
            model: "m-main".into(),
            override_model: false,
            max_tokens: 4096,
            api: Some(OpenaiApi::AnthropicMessages),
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
            via_entry: false,
            entry: None,
        }
    }

    /// 绑定随机端口并起服务，返回 base url。
    async fn serve_router(router: axum::Router) -> String {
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
    async fn spawn_raw_upstream(content_type: &'static str, body: Vec<u8>) -> String {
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
    async fn spawn_sse_upstream(lines: Vec<String>, delay: Duration) -> String {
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

    /// 起被测引擎服务，返回端口；统计落到传入的 sink。
    async fn spawn_engine(svc: o2a_config::Service, sink: Arc<CapturingSink>) -> u16 {
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
            .await
            .unwrap();
        let port = listener.local_addr().unwrap().port();
        let st = Arc::new(ServiceState::with_sink(svc, None, sink));
        let router = build_router(st);
        tokio::spawn(async move {
            axum::serve(listener, router).await.unwrap();
        });
        port
    }

    fn messages_body(stream: bool) -> Value {
        json!({
            "model": "claude-x",
            "max_tokens": 64,
            "stream": stream,
            "messages": [{"role": "user", "content": "hi"}],
        })
    }

    fn post_messages(port: u16, body: Value) -> reqwest::RequestBuilder {
        reqwest::Client::new()
            .post(format!("http://127.0.0.1:{port}/v1/messages"))
            .json(&body)
    }

    async fn records(sink: &Arc<CapturingSink>) -> Vec<Captured> {
        tokio::time::sleep(Duration::from_millis(30)).await;
        sink.0.lock().unwrap().clone()
    }

    /// 非流式「上游 200 + 非 JSON」：客户端行为不变（200 + 原 body），但必须留一条
    /// 带 error 的统计。修复前该分支不调用 stats.record，记录数为 0。
    #[tokio::test]
    async fn nonstream_non_json_body_is_reported_and_passed_through() {
        let raw = b"<html>upstream gateway error</html>".to_vec();
        let base = spawn_raw_upstream("text/html", raw.clone()).await;
        let sink = Arc::new(CapturingSink(Mutex::new(Vec::new())));
        let port = spawn_engine(direct_service(format!("{base}/v1/messages")), sink.clone()).await;

        let resp = post_messages(port, messages_body(false))
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status().as_u16(), 200);
        assert_eq!(
            resp.bytes().await.unwrap().to_vec(),
            raw,
            "必须原样透传 body"
        );

        let recs = records(&sink).await;
        assert_eq!(recs.len(), 1, "必须留一条统计: {recs:?}");
        assert_eq!(
            recs[0].2.as_deref(),
            Some("upstream returned 200 with non-JSON body")
        );
        assert!(recs[0].1.as_object().is_some_and(|m| m.is_empty()));
    }

    /// 对照组：非流式正常 JSON 仍只记一条、error 为空、usage 不变。
    #[tokio::test]
    async fn nonstream_normal_json_records_once_without_error() {
        let raw = serde_json::to_vec(&json!({
            "id": "m1",
            "model": "up-m",
            "stop_reason": "end_turn",
            "usage": {"input_tokens": 10, "output_tokens": 4},
        }))
        .unwrap();
        let base = spawn_raw_upstream("application/json", raw.clone()).await;
        let sink = Arc::new(CapturingSink(Mutex::new(Vec::new())));
        let port = spawn_engine(direct_service(format!("{base}/v1/messages")), sink.clone()).await;

        let resp = post_messages(port, messages_body(false))
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status().as_u16(), 200);
        assert_eq!(resp.bytes().await.unwrap().to_vec(), raw);

        let recs = records(&sink).await;
        assert_eq!(recs.len(), 1, "正常非流式不应新增记录: {recs:?}");
        assert!(recs[0].2.is_none());
        assert_eq!(recs[0].1["input_tokens"], 10);
        assert_eq!(recs[0].1["output_tokens"], 4);
    }

    /// 流式「上游 200 + 只有空行/注释行后关闭」：判据统一为 data: 行后必须留一条
    /// error 记录。修复前「见过任意行」判成有产出 → 正常收尾 + 空 usage → 零记录。
    #[tokio::test]
    async fn stream_without_data_lines_records_error() {
        let base = spawn_sse_upstream(
            vec![": ping\n\n".to_string(), "\n".to_string()],
            Duration::from_millis(5),
        )
        .await;
        let sink = Arc::new(CapturingSink(Mutex::new(Vec::new())));
        let port = spawn_engine(direct_service(format!("{base}/v1/messages")), sink.clone()).await;

        let resp = post_messages(port, messages_body(true))
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status().as_u16(), 200);
        let text = String::from_utf8_lossy(&resp.bytes().await.unwrap()).into_owned();
        // 沿用本路径现有的 Anthropic 形状错误收尾（`event: error` + type=error 载荷）
        assert!(text.contains("event: error"), "{text}");
        assert!(text.contains("empty stream"), "{text}");

        let recs = records(&sink).await;
        assert_eq!(recs.len(), 1, "空流必须留一条记录: {recs:?}");
        assert!(
            recs[0]
                .2
                .as_deref()
                .unwrap_or_default()
                .contains("empty stream"),
            "{recs:?}"
        );
    }

    /// 客户端断连且全程没有 usage：修复前既无 usage 也无读错误 → 零记录；
    /// 修复后按 "client disconnected" 留一条，与 codex / claude 口径一致。
    #[tokio::test]
    async fn stream_client_disconnect_records_without_usage() {
        // 50 行纯文本增量（无 usage），间隔 50ms：客户端读首块后断连
        let lines: Vec<String> = (0..50)
            .map(|i| {
                format!(
                    "data: {}\n\n",
                    json!({"type": "content_block_delta", "index": 0,
                           "delta": {"type": "text_delta", "text": format!("c{i}")}})
                )
            })
            .collect();
        let base = spawn_sse_upstream(lines, Duration::from_millis(50)).await;
        let sink = Arc::new(CapturingSink(Mutex::new(Vec::new())));
        let port = spawn_engine(direct_service(format!("{base}/v1/messages")), sink.clone()).await;

        let resp = post_messages(port, messages_body(true))
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status().as_u16(), 200);
        let mut resp = resp;
        assert!(resp.chunk().await.unwrap().is_some(), "应能读到首块");
        drop(resp);

        let deadline = Instant::now() + Duration::from_secs(5);
        let recs = loop {
            let recs = sink.0.lock().unwrap().clone();
            if !recs.is_empty() || Instant::now() >= deadline {
                break recs;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        };
        assert_eq!(recs.len(), 1, "客户端断连也必须留一条记录: {recs:?}");
        assert_eq!(recs[0].2.as_deref(), Some("client disconnected"));
    }

    /// 对照组：正常流式仍只记一条、error 为空、usage 抓取不变。
    #[tokio::test]
    async fn normal_stream_records_once_without_error() {
        let lines = vec![
            format!(
                "data: {}\n\n",
                json!({"type": "message_start",
                       "message": {"id": "msg_1", "usage": {"input_tokens": 100, "output_tokens": 0}}})
            ),
            format!(
                "data: {}\n\n",
                json!({"type": "message_delta",
                       "delta": {"stop_reason": "end_turn"}, "usage": {"output_tokens": 5}})
            ),
            format!("data: {}\n\n", json!({"type": "message_stop"})),
        ];
        let base = spawn_sse_upstream(lines, Duration::from_millis(5)).await;
        let sink = Arc::new(CapturingSink(Mutex::new(Vec::new())));
        let port = spawn_engine(direct_service(format!("{base}/v1/messages")), sink.clone()).await;

        let resp = post_messages(port, messages_body(true))
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status().as_u16(), 200);
        let text = String::from_utf8_lossy(&resp.bytes().await.unwrap()).into_owned();
        assert!(text.contains("\"type\":\"message_stop\""), "{text}");

        let recs = records(&sink).await;
        assert_eq!(recs.len(), 1, "正常流式不应新增记录: {recs:?}");
        assert!(recs[0].2.is_none());
        assert_eq!(recs[0].1["input_tokens"], 100);
        assert_eq!(recs[0].1["output_tokens"], 5);
    }
}
