//! claude 模式 handler：Anthropic Messages 入站 → OpenAI Chat 上游。
//! 流式：上游 Chat SSE 按行切分 → [`o2a_convert::ChunkTranslator`] 翻译 →
//! 客户端 SSE 逐事件写出。收尾路径（[DONE] / EOF / 总超时 / 读错误 / 客户端断连）
//! 全部幂等，且**每一路都把终态写进统计**（失败不得静默）。
//! 客户端断连：body 接收端被 drop → channel send 失败 → 泵退出并 drop 上游响应
//! → 上游连接取消。

use std::sync::Arc;
use std::time::Instant;

use axum::http::{HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use serde_json::{json, Value};
use tokio::sync::mpsc;

use o2a_config::Service;
use o2a_convert::{anthropic_stop_reason, ChunkTranslator};

use crate::handlers::error_response;
use crate::proxy::{build_target, upstream_headers, StatsMeta, STREAM_TIMEOUT};
use crate::sse_pump::{split_line, sse_response, sse_send, PumpOutcome, SseTx};
use crate::state::{classify, ServiceState};
use crate::upstream::{clip, next_chunk_bounded, read_body_timed, send_timed};
/// 请求截止：总超时按"距请求开始的耗时"判定。
struct Clock {
    req_start: Instant,
    first_chunk_ts: Option<Instant>,
}

impl Clock {
    fn new(req_start: Instant) -> Self {
        Self {
            req_start,
            first_chunk_ts: None,
        }
    }

    fn note_first_chunk(&mut self) {
        if self.first_chunk_ts.is_none() {
            self.first_chunk_ts = Some(Instant::now());
        }
    }

    fn total_elapsed_exceeded(&self) -> bool {
        self.req_start.elapsed() > STREAM_TIMEOUT
    }

    fn meta(&self, output_tokens: i64) -> StatsMeta {
        crate::proxy::stats_meta(self.req_start, self.first_chunk_ts, output_tokens)
    }
}

/// 流式 handler 主入口。
pub async fn handle_stream(
    st: Arc<ServiceState>,
    svc: &Service,
    openai_req: &Value,
    query: Option<&str>,
    req_start: Instant,
) -> Response {
    let target = build_target(svc, query);
    let body = serde_json::to_vec(openai_req).unwrap_or_default();
    let body_len = body.len();
    tracing::info!(
        "[FWD] forwarding stream model={} url={target} payload_bytes={body_len} elapsed_since_req={:.3}s",
        openai_req.get("model").and_then(|v| v.as_str()).unwrap_or(""),
        req_start.elapsed().as_secs_f64()
    );

    let rb = st
        .client
        .post(&target)
        .headers(upstream_headers(svc))
        .body(body.clone());
    let up = match send_timed(rb).await {
        Ok(r) => r,
        Err(fail) => {
            let msg = fail.message();
            tracing::error!("[FWD] {msg}");
            tracing::error!(
                "Sent request: {}",
                crate::proxy::payload_summary(openai_req, body_len)
            );
            st.stats.record(
                svc,
                openai_req
                    .get("model")
                    .and_then(|v| v.as_str())
                    .unwrap_or(&svc.model),
                &json!({}),
                Some(&msg),
                crate::proxy::stats_meta(req_start, None, 0),
            );
            // 响应头尚未发出，按失败分类回 502
            return error_response(fail.status(), &format!("upstream error: {msg}"));
        }
    };

    // 引擎侧自动重试（st.retry.enabled 时）：可重试错误按退避重放；成功则继续正常处理，失败走透传
    let up = if up.status() == StatusCode::OK {
        up
    } else {
        let settings = st.retry.clone();
        let outcome = if settings.enabled {
            o2a_retry::retry_upstream(&settings, o2a_retry::qianwen::classify, up, || {
                let rb = st
                    .client
                    .post(&target)
                    .headers(upstream_headers(svc))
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
                let err_body = ex.body;
                tracing::error!("Upstream error {status}: {}", clip(&err_body, 500));
                o2a_retry::record_retry_decision(status, &err_body, o2a_retry::qianwen::classify);
                let mut resp = error_response(
                    StatusCode::from_u16(status.as_u16()).unwrap_or(StatusCode::BAD_GATEWAY),
                    &format!("upstream error: {err_body}"),
                );
                o2a_retry::attach_retry_after_if_missing(
                    status,
                    &err_body,
                    resp.headers_mut(),
                    o2a_retry::qianwen::classify,
                );
                st.stats.record(
                    svc,
                    openai_req
                        .get("model")
                        .and_then(|v| v.as_str())
                        .unwrap_or(&svc.model),
                    &json!({}),
                    Some(&format!("upstream HTTP {status}")),
                    crate::proxy::stats_meta(req_start, None, 0),
                );
                return resp;
            }
        }
    };
    tracing::info!(
        "[FWD] upstream connected status=200 connect_time={:.2}s",
        req_start.elapsed().as_secs_f64()
    );

    // 客户端 SSE 响应通道：接收端被 drop（客户端断连）时 send 失败 → pump 退出
    let (tx, rx) = mpsc::channel::<Result<axum::body::Bytes, std::io::Error>>(32);
    let stats = st.stats.clone();
    let svc_model = svc.model.clone();
    let svc_for_stats = svc.clone();
    let task_st = st.clone();
    let pump_req_start = req_start;

    tokio::spawn(async move {
        {
            task_st.task_begin();
        }
        let mut clock = Clock::new(pump_req_start);
        let mut tr = ChunkTranslator::new(&svc_model);
        let end = pump_loop(up, tx, &mut tr, &mut clock).await;
        // 对齐 Python finally：_task_finish(_classify(pending_finish_reason, had_tool_calls))
        // + _task_end（ClientGone 同样走 finally）
        {
            task_st.task_finish(tr.is_final_answer());
            task_st.task_end();
        }
        match end {
            PumpOutcome::Completed => {
                stats.record(
                    &svc_for_stats,
                    tr.model(),
                    tr.usage(),
                    None,
                    clock.meta(
                        tr.usage()
                            .get("output_tokens")
                            .and_then(|v| v.as_i64())
                            .unwrap_or(0),
                    ),
                );
            }
            PumpOutcome::Error(msg) => {
                stats.record(
                    &svc_for_stats,
                    tr.model(),
                    tr.usage(),
                    Some(&msg),
                    clock.meta(
                        tr.usage()
                            .get("output_tokens")
                            .and_then(|v| v.as_i64())
                            .unwrap_or(0),
                    ),
                );
            }
            PumpOutcome::ClientGone => {
                // 客户端自己断了：不是上游故障，但仍必须留一条记录
                stats.record(
                    &svc_for_stats,
                    tr.model(),
                    tr.usage(),
                    Some("client disconnected"),
                    clock.meta(
                        tr.usage()
                            .get("output_tokens")
                            .and_then(|v| v.as_i64())
                            .unwrap_or(0),
                    ),
                );
            }
        }
        tracing::info!(
            "[STREAM] ended finished={} total_elapsed={:.2}s",
            tr.is_finished(),
            pump_req_start.elapsed().as_secs_f64()
        );
    });

    sse_response(rx)
}

/// SSE 行缓冲 + chunk 消费循环：翻译上游 chunk；收尾路径（[DONE]/EOF/超时/读错误）
/// 在这里统一判定，每一路都返回明确的 [`PumpOutcome`]。
async fn pump_loop(
    mut up: reqwest::Response,
    tx: SseTx,
    tr: &mut ChunkTranslator,
    clock: &mut Clock,
) -> PumpOutcome {
    let mut line_buf: Vec<u8> = Vec::new();
    let mut first_seen = false;
    loop {
        let chunk = match next_chunk_bounded(&mut up, first_seen, STREAM_TIMEOUT).await {
            Ok(Some(bytes)) => bytes,
            Ok(None) => {
                // 空流判据这里保持 `tr.is_started()`（需要一条真正被翻译器消费的 choices chunk），
                // 不跟着其它路径放宽成「见过 data: 行」：上游只发无法翻译的 data 行时，
                // 放宽后 `on_eof()` 在未开块的情况下一个事件都不发、统计还会被记成成功，
                // 客户端由「可解析的错误帧」变成「什么都没有」——属于客户端可见行为变化，
                // 因此只统一日志/统计的"留痕"要求，不动这里的判据。
                if !tr.is_started() {
                    // 200 + 零事件不是「空回复」，是协议违规：不能上报成功
                    let msg = "upstream returned 200 with empty stream".to_string();
                    tracing::error!("[STREAM] {msg}");
                    for ev in tr.on_error(&msg) {
                        if !sse_send(&tx, &ev).await {
                            return PumpOutcome::ClientGone;
                        }
                    }
                    return PumpOutcome::Error(msg);
                }
                // 上游 EOF 未收 [DONE]：补发终止事件，避免客户端挂起
                for ev in tr.on_eof() {
                    if !sse_send(&tx, &ev).await {
                        return PumpOutcome::ClientGone;
                    }
                }
                return PumpOutcome::Completed;
            }
            Err(fail) => {
                let msg = fail.message();
                tracing::error!("[STREAM] upstream failed: {msg}");
                // 无论是否已开块都要发终止帧：未 started 时先补 message_start，
                // 否则客户端会收到一个没有起始事件的流。
                for ev in tr.on_error(&msg) {
                    if !sse_send(&tx, &ev).await {
                        return PumpOutcome::ClientGone;
                    }
                }
                return PumpOutcome::Error(msg);
            }
        };
        first_seen = true;
        clock.note_first_chunk();

        // 总超时：关全部开块 → 已开始则 max_tokens 停止 + message_stop（graceful 而非 error）
        if clock.total_elapsed_exceeded() {
            tracing::warn!(
                "[STREAM] timeout after {:.1}s (limit={}s)",
                clock.req_start.elapsed().as_secs_f64(),
                STREAM_TIMEOUT.as_secs()
            );
            for ev in tr.on_timeout() {
                if !sse_send(&tx, &ev).await {
                    return PumpOutcome::ClientGone;
                }
            }
            return PumpOutcome::Completed;
        }

        line_buf.extend_from_slice(&chunk);
        while let Some(line) = split_line(&mut line_buf) {
            let Ok(line) = std::str::from_utf8(&line) else {
                continue;
            };
            let line = line.trim();
            if !line.starts_with("data:") {
                continue;
            }
            let data = line[5..].trim();
            if data == "[DONE]" {
                for ev in tr.on_done() {
                    if !sse_send(&tx, &ev).await {
                        return PumpOutcome::ClientGone;
                    }
                }
                return PumpOutcome::Completed;
            }
            if data.is_empty() {
                continue;
            }
            let Ok(chunk) = serde_json::from_str::<Value>(data) else {
                continue;
            };
            for ev in tr.on_chunk(&chunk) {
                if !sse_send(&tx, &ev).await {
                    return PumpOutcome::ClientGone;
                }
            }
        }
    }
}

// ---- 非流式 ----

pub async fn handle_non_stream(
    st: Arc<ServiceState>,
    svc: &Service,
    openai_req: &Value,
    query: Option<&str>,
    req_start: Instant,
) -> Response {
    let target = build_target(svc, query);
    let body = serde_json::to_vec(openai_req).unwrap_or_default();
    let body_len = body.len();
    tracing::info!(
        "[FWD] forwarding(non-stream) model={} url={target} payload_bytes={body_len} elapsed_since_req={:.3}s",
        openai_req.get("model").and_then(|v| v.as_str()).unwrap_or(""),
        req_start.elapsed().as_secs_f64()
    );

    let rb = st
        .client
        .post(&target)
        .headers(upstream_headers(svc))
        .body(body.clone());
    let up = match send_timed(rb).await {
        Ok(r) => r,
        Err(fail) => {
            let msg = fail.message();
            tracing::error!("[FWD] {msg}");
            tracing::error!(
                "Sent request: {}",
                crate::proxy::payload_summary(openai_req, body_len)
            );
            st.stats.record(
                svc,
                openai_req
                    .get("model")
                    .and_then(|v| v.as_str())
                    .unwrap_or(&svc.model),
                &json!({}),
                Some(&msg),
                crate::proxy::stats_meta(req_start, None, 0),
            );
            return error_response(fail.status(), &format!("upstream error: {msg}"));
        }
    };

    // 引擎侧自动重试（st.retry.enabled 时）：可重试错误按退避重放；成功则继续正常处理，失败走透传
    let up = if up.status() == StatusCode::OK {
        up
    } else {
        let settings = st.retry.clone();
        let outcome = if settings.enabled {
            o2a_retry::retry_upstream(&settings, o2a_retry::qianwen::classify, up, || {
                let rb = st
                    .client
                    .post(&target)
                    .headers(upstream_headers(svc))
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
                let err_body = ex.body;
                tracing::error!("Upstream error {status}: {err_body}");
                tracing::error!(
                    "Sent request: {}",
                    crate::proxy::payload_summary(openai_req, body_len)
                );
                o2a_retry::record_retry_decision(status, &err_body, o2a_retry::qianwen::classify);
                let mut resp = error_response(
                    StatusCode::from_u16(status.as_u16()).unwrap_or(StatusCode::BAD_GATEWAY),
                    &format!("upstream error: {err_body}"),
                );
                o2a_retry::attach_retry_after_if_missing(
                    status,
                    &err_body,
                    resp.headers_mut(),
                    o2a_retry::qianwen::classify,
                );
                st.stats.record(
                    svc,
                    openai_req
                        .get("model")
                        .and_then(|v| v.as_str())
                        .unwrap_or(&svc.model),
                    &json!({}),
                    Some(&format!("upstream HTTP {status}")),
                    crate::proxy::stats_meta(req_start, None, 0),
                );
                return resp;
            }
        }
    };
    // 读失败必须显式失败：上游返回 200 但连接中断时，绝不能回一个空的 200
    let raw_text = match read_body_timed(up).await {
        Ok(b) => String::from_utf8_lossy(&b).into_owned(),
        Err(fail) => {
            let msg = fail.message();
            tracing::error!("[NONSTREAM] {msg}");
            st.stats.record(
                svc,
                openai_req
                    .get("model")
                    .and_then(|v| v.as_str())
                    .unwrap_or(&svc.model),
                &json!({}),
                Some(&msg),
                crate::proxy::stats_meta(req_start, None, 0),
            );
            return error_response(fail.status(), &format!("upstream error: {msg}"));
        }
    };
    let Ok(raw) = serde_json::from_str::<Value>(&raw_text) else {
        tracing::error!("[NONSTREAM] upstream 200 but body is not json");
        st.stats.record(
            svc,
            openai_req
                .get("model")
                .and_then(|v| v.as_str())
                .unwrap_or(&svc.model),
            &json!({}),
            Some("upstream 200 with non-json body"),
            crate::proxy::stats_meta(req_start, None, 0),
        );
        return error_response(StatusCode::BAD_GATEWAY, "upstream error: invalid json body");
    };

    tracing::info!(
        "[NONSTREAM] completed elapsed={:.2}s model={} usage={}",
        req_start.elapsed().as_secs_f64(),
        raw.get("model").and_then(|v| v.as_str()).unwrap_or(""),
        raw.get("usage").map(|v| v.to_string()).unwrap_or_default()
    );

    let mut content = String::new();
    let mut finish_reason = "stop";
    let mut tool_calls: Vec<Value> = Vec::new();
    let mut reasoning_content = String::new();
    if let Some(choice) = raw
        .get("choices")
        .and_then(|v| v.as_array())
        .and_then(|a| a.first())
    {
        let message = choice.get("message").cloned().unwrap_or(json!({}));
        if let Some(c) = message.get("content").and_then(|v| v.as_str()) {
            content = c.to_string();
        }
        if let Some(fr) = choice.get("finish_reason").and_then(|v| v.as_str()) {
            if !fr.is_empty() {
                finish_reason = fr;
            }
        }
        if let Some(rc) = message.get("reasoning_content").and_then(|v| v.as_str()) {
            reasoning_content = rc.to_string();
        }
        if let Some(tcs) = message.get("tool_calls").and_then(|v| v.as_array()) {
            for tc in tcs {
                let args_raw = tc
                    .get("function")
                    .and_then(|f| f.get("arguments"))
                    .cloned()
                    .unwrap_or(json!("{}"));
                // 对齐 Python：arguments 解析失败时保留原始字符串
                let input = match &args_raw {
                    Value::String(s) => serde_json::from_str::<Value>(s)
                        .unwrap_or_else(|_| Value::String(s.clone())),
                    other => other.clone(),
                };
                tool_calls.push(json!({
                    "type": "tool_use",
                    "id": tc.get("id").and_then(|v| v.as_str()).unwrap_or(""),
                    "name": tc.get("function").and_then(|f| f.get("name")).and_then(|v| v.as_str()).unwrap_or(""),
                    "input": input,
                }));
            }
        }
    }

    let converted = o2a_convert::convert_usage(raw.get("usage"));
    let usage_body = json!({
        "input_tokens": converted["input_tokens"],
        "output_tokens": converted["output_tokens"],
        "cache_creation_input_tokens": converted["cache_creation_input_tokens"],
        "cache_read_input_tokens": converted["cache_read_input_tokens"],
    });

    let mut content_list: Vec<Value> = Vec::new();
    if !reasoning_content.is_empty() {
        content_list.push(json!({"type": "thinking", "thinking": reasoning_content}));
    }
    if !content.is_empty() {
        content_list.push(json!({"type": "text", "text": content}));
    }
    content_list.extend(tool_calls.iter().cloned());

    let has_tool = !tool_calls.is_empty();
    let stop_reason = anthropic_stop_reason(Some(finish_reason), has_tool);
    // 任务状态（对齐 Python：非流式单次响应，finish_reason 判定）
    {
        st.task_finish(classify(Some(finish_reason), has_tool));
    }
    // 统计（对齐 record_stats：usage 全量 + req_start 计时；模型取 raw.model）
    let stats_model = raw
        .get("model")
        .and_then(|v| v.as_str())
        .unwrap_or(&svc.model)
        .to_string();
    st.stats.record(
        svc,
        &stats_model,
        &json!({
            "input_tokens": converted["input_tokens"],
            "output_tokens": converted["output_tokens"],
            "cache_read_input_tokens": converted["cache_read_input_tokens"],
            "cache_creation_input_tokens": converted["cache_creation_input_tokens"],
            "reasoning_tokens": converted.get("reasoning_tokens").cloned().unwrap_or(json!(0)),
        }),
        None,
        crate::proxy::stats_meta(
            req_start,
            None,
            converted
                .get("output_tokens")
                .and_then(|v| v.as_i64())
                .unwrap_or(0),
        ),
    );

    (
        StatusCode::OK,
        [(
            axum::http::header::CONTENT_TYPE,
            HeaderValue::from_static("application/json"),
        )],
        serde_json::to_vec(&json!({
            "id": raw.get("id").and_then(|v| v.as_str()).unwrap_or("proxy-msg"),
            "type": "message",
            "role": "assistant",
            "content": content_list,
            "model": raw.get("model").and_then(|v| v.as_str()).unwrap_or(&svc.model),
            "stop_reason": stop_reason,
            "stop_sequence": null,
            "usage": usage_body,
        }))
        .unwrap_or_default(),
    )
        .into_response()
}

#[cfg(test)]
mod tests {
    //! claude 模式的最小端到端：axum mock 上游 + 捕获型 StatsSink。
    //! 覆盖空流留痕、正常流对照组，以及"200 + 非 JSON 直接 502 + 记录"这一
    //! 作为对照参考、本次不改语义的行为。

    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    use axum::http::StatusCode;
    use axum::response::Response;
    use serde_json::{json, Value};

    use o2a_config::{ClientKind, ModelsMap, PricingMode, ServiceKind, UpstreamApi};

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

    /// claude 模式服务：anthropic 客户端 + openai 端点 + 未声明 api。
    fn claude_service(openai_url: String) -> o2a_config::Service {
        o2a_config::Service {
            id: "svc-claude-t".into(),
            name: "svc-claude-t".into(),
            kind: ServiceKind::Upstream,
            members: Vec::new(),
            providers: Vec::new(),
            account: o2a_config::Account {
                id: "acc-1".into(),
                name: "账号A".into(),
                api_key: "sk-test".into(),
                openai_url,
                anthropic_url: String::new(),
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
            api: None,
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

    /// mock 上游：任何路径都回固定原始字节。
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

    fn anthropic_body(stream: bool) -> Value {
        json!({
            "model": "claude-x",
            "max_tokens": 100,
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

    /// 空流：上游 200 但只有空行/注释行 → 保持 `is_started()` 判据，走错误收尾
    /// （错误帧 + 一条 error 统计）。此处锁定"无产出必有记录"这一不变式。
    #[tokio::test]
    async fn stream_without_data_lines_records_error() {
        let base = spawn_sse_upstream(
            vec![": ping\n\n".to_string(), "\n".to_string()],
            Duration::from_millis(5),
        )
        .await;
        let sink = Arc::new(CapturingSink(Mutex::new(Vec::new())));
        let port = spawn_engine(
            claude_service(format!("{base}/v1/chat/completions")),
            sink.clone(),
        )
        .await;

        let resp = post_messages(port, anthropic_body(true))
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status().as_u16(), 200);
        let text = String::from_utf8_lossy(&resp.bytes().await.unwrap()).into_owned();
        assert!(text.contains("empty stream"), "{text}");
        assert!(text.contains("event: error"), "{text}");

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

    /// 对照组：正常流式仍只记一条、error 为空、usage 抓取不变。
    #[tokio::test]
    async fn normal_stream_records_once_without_error() {
        let lines = vec![
            format!(
                "data: {}\n\n",
                json!({"id": "c1", "model": "up-m",
                       "choices": [{"delta": {"content": "hi"}, "finish_reason": null}]})
            ),
            format!(
                "data: {}\n\n",
                json!({"choices": [], "usage": {"prompt_tokens": 10, "completion_tokens": 4}})
            ),
            "data: [DONE]\n\n".to_string(),
        ];
        let base = spawn_sse_upstream(lines, Duration::from_millis(5)).await;
        let sink = Arc::new(CapturingSink(Mutex::new(Vec::new())));
        let port = spawn_engine(
            claude_service(format!("{base}/v1/chat/completions")),
            sink.clone(),
        )
        .await;

        let resp = post_messages(port, anthropic_body(true))
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status().as_u16(), 200);
        let text = String::from_utf8_lossy(&resp.bytes().await.unwrap()).into_owned();
        assert!(text.contains("message_stop"), "{text}");

        let recs = records(&sink).await;
        assert_eq!(recs.len(), 1, "正常流式不应新增记录: {recs:?}");
        assert!(recs[0].2.is_none());
        assert_eq!(recs[0].1["input_tokens"], 10);
        assert_eq!(recs[0].1["output_tokens"], 4);
    }

    /// 对照参考：claude 非流式「200 + 非 JSON」保持原有的 502 + 记录语义（本次不改）。
    #[tokio::test]
    async fn nonstream_non_json_keeps_502_and_records_error() {
        let raw = b"<html>upstream gateway error</html>".to_vec();
        let base = spawn_raw_upstream("text/html", raw).await;
        let sink = Arc::new(CapturingSink(Mutex::new(Vec::new())));
        let port = spawn_engine(
            claude_service(format!("{base}/v1/chat/completions")),
            sink.clone(),
        )
        .await;

        let resp = post_messages(port, anthropic_body(false))
            .send()
            .await
            .unwrap();
        assert_eq!(
            resp.status().as_u16(),
            502,
            "claude 路径保持 502（不经客户端透传非 JSON body）"
        );
        let _ = resp.bytes().await.unwrap();

        let recs = records(&sink).await;
        assert_eq!(recs.len(), 1, "必须留一条统计: {recs:?}");
        assert!(recs[0].2.is_some(), "claude 非 JSON 记录带 error: {recs:?}");
    }
}
