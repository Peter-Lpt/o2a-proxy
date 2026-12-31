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

use crate::attribution::RequestState;
use crate::forward::{forward_with_retry, ErrorShape, Forward, Forwarded};
use crate::handlers::error_response;
use crate::proxy::{build_target, upstream_headers, StatsMeta, STREAM_TIMEOUT};
use crate::sse_pump::{split_line, sse_response, sse_send, PumpOutcome, SseTx};
use crate::state::classify;
use crate::upstream::{next_chunk_bounded, read_body_timed};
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

    fn meta(&self, output_tokens: i64) -> StatsMeta {
        crate::proxy::stats_meta(self.req_start, self.first_chunk_ts, output_tokens)
    }
}

/// 流式 handler 主入口。
pub async fn handle_stream(
    st: Arc<RequestState>,
    svc: &Service,
    openai_req: &Value,
    query: Option<&str>,
    req_start: Instant,
) -> Response {
    let target = build_target(svc, query);
    let body = serde_json::to_vec(openai_req).unwrap_or_default();
    let body_len = body.len();
    tracing::info!(
        "[claude][stream] forwarding model={} payload_bytes={body_len} elapsed_since_req={:.3}s",
        openai_req
            .get("model")
            .and_then(|v| v.as_str())
            .unwrap_or(""),
        req_start.elapsed().as_secs_f64()
    );

    // 请求重放必须重建：reqwest::RequestBuilder 不是 Clone
    let rebuild = || {
        st.client
            .post(&target)
            .headers(upstream_headers(svc))
            .body(body.clone())
    };
    let model = openai_req
        .get("model")
        .and_then(|v| v.as_str())
        .unwrap_or(&svc.model);
    let up = match forward_with_retry(
        &st,
        svc,
        Forward {
            tag: "[claude][stream]",
            shape: ErrorShape::Anthropic,
            classify: o2a_retry::qianwen::classify,
            model,
            req_start,
            extra_log: Some(crate::proxy::payload_summary(openai_req, body_len)),
            rebuild: &rebuild,
        },
    )
    .await
    {
        Forwarded::Upstream(up) => up,
        Forwarded::Failed(resp) => return resp,
    };
    tracing::info!(
        "[claude][stream] upstream connected status=200 connect_time={:.2}s",
        req_start.elapsed().as_secs_f64()
    );

    // 客户端 SSE 响应通道：接收端被 drop（客户端断连）时 send 失败 → pump 退出
    let (tx, rx) = mpsc::channel::<Result<axum::body::Bytes, std::io::Error>>(32);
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
        let end = pump_loop(up, tx, &mut tr, &mut clock, &task_st).await;
        // 结束路径统一收尾（ClientGone 也一样）：按待定 finish_reason 与是否出现
        // 工具调用判定任务状态后再 task_end
        {
            task_st.task_finish(tr.is_final_answer());
            task_st.task_end();
        }
        match end {
            PumpOutcome::Completed => {
                task_st.record(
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
                task_st.record(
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
                task_st.record(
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
            "[claude][stream] ended finished={} total_elapsed={:.2}s",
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
    task_st: &RequestState,
) -> PumpOutcome {
    let mut line_buf: Vec<u8> = Vec::new();
    let mut first_seen = false;
    // The total deadline must fire even if no more chunks arrive.
    let deadline = tokio::time::sleep_until((clock.req_start + STREAM_TIMEOUT).into());
    tokio::pin!(deadline);
    loop {
        let read = tokio::select! {
            biased;
            _ = tx.closed() => return PumpOutcome::ClientGone,
            _ = &mut deadline => {
                tracing::warn!("[claude][stream] total timeout after {:.1}s", clock.req_start.elapsed().as_secs_f64());
                // Keep the legacy max_tokens/message_stop wire contract but
                // attribute the timeout to the failed request in local stats.
                for ev in tr.on_timeout() {
                    if !sse_send(&tx, &ev).await {
                        return PumpOutcome::ClientGone;
                    }
                }
                return PumpOutcome::Error("upstream stream timeout".into());
            },
            value = next_chunk_bounded(&mut up, first_seen, STREAM_TIMEOUT, line_buf.len()) => value,
        };
        let chunk = match read {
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
                    tracing::error!("[claude][stream] {msg}");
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
                tracing::error!("[claude][stream] upstream failed: {msg}");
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

        line_buf.extend_from_slice(&chunk);
        while let Some(line) = split_line(&mut line_buf) {
            let Ok(line) = std::str::from_utf8(&line) else {
                continue;
            };
            let line = line.trim();
            if !line.starts_with("data:") {
                continue;
            }
            // 首字时刻口径与 direct/codex 对齐：首个 `data:` 行（SSE 事件），
            // 不再用原始字节（上游可能先发 `:` 心跳/注释，会把首字提前、把速度压低）。
            clock.note_first_chunk();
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
            task_st.observe_response(&chunk);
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
    st: Arc<RequestState>,
    svc: &Service,
    openai_req: &Value,
    query: Option<&str>,
    req_start: Instant,
) -> Response {
    let target = build_target(svc, query);
    let body = serde_json::to_vec(openai_req).unwrap_or_default();
    let body_len = body.len();
    tracing::info!(
        "[claude][nonstream] forwarding model={} payload_bytes={body_len} elapsed_since_req={:.3}s",
        openai_req
            .get("model")
            .and_then(|v| v.as_str())
            .unwrap_or(""),
        req_start.elapsed().as_secs_f64()
    );

    // 请求重放必须重建：reqwest::RequestBuilder 不是 Clone
    let rebuild = || {
        st.client
            .post(&target)
            .headers(upstream_headers(svc))
            .body(body.clone())
    };
    let model = openai_req
        .get("model")
        .and_then(|v| v.as_str())
        .unwrap_or(&svc.model);
    let up = match forward_with_retry(
        &st,
        svc,
        Forward {
            tag: "[claude][nonstream]",
            shape: ErrorShape::Anthropic,
            classify: o2a_retry::qianwen::classify,
            model,
            req_start,
            extra_log: Some(crate::proxy::payload_summary(openai_req, body_len)),
            rebuild: &rebuild,
        },
    )
    .await
    {
        Forwarded::Upstream(up) => up,
        Forwarded::Failed(resp) => return resp,
    };
    // 读失败必须显式失败：上游返回 200 但连接中断时，绝不能回一个空的 200
    let raw_text = match read_body_timed(up).await {
        Ok(b) => String::from_utf8_lossy(&b).into_owned(),
        Err(fail) => {
            let msg = fail.message();
            tracing::error!("[claude][nonstream] {msg}");
            st.record(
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
        tracing::error!("[claude][nonstream] upstream 200 but body is not json");
        st.record(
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
        "[claude][nonstream] completed elapsed={:.2}s model={} usage={}",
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
                // arguments 解析失败时保留原始字符串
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
    // 任务状态（非流式单次响应，按 finish_reason 判定）
    {
        st.task_finish(classify(Some(finish_reason), has_tool));
    }
    st.observe_response(&raw);
    // 统计（usage 全量 + req_start 计时；模型取 raw.model）
    let stats_model = raw
        .get("model")
        .and_then(|v| v.as_str())
        .unwrap_or(&svc.model)
        .to_string();
    st.record(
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
        // 非流式不记速度：整请求耗时里含 DNS/TLS、排队、上传与 prefill，
        // output/总耗时 不是解码速度（短输出会被系统性低估），与 direct/codex
        // 非流式一样只在有流式生成窗口时才有 output_tokens_per_sec。
        crate::proxy::stats_meta(req_start, None, 0),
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
    //! 作为对照参考的既有行为。

    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    use serde_json::{json, Value};

    use o2a_config::ClientKind;

    use crate::testutil::{
        records, service_fixture, spawn_raw_upstream, spawn_service_with_sink, spawn_sse_upstream,
        CapturingSink,
    };

    /// claude 模式服务：anthropic 客户端 + openai 端点 + 未声明 api、override_model 关闭。
    fn claude_service(openai_url: String) -> o2a_config::Service {
        let mut svc = service_fixture(
            "svc-claude-t",
            ClientKind::Anthropic,
            None,
            openai_url,
            String::new(),
        );
        svc.override_model = false;
        svc
    }

    async fn spawn_engine(svc: o2a_config::Service, sink: Arc<CapturingSink>) -> u16 {
        spawn_service_with_sink(svc, sink).await.0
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

    #[tokio::test]
    async fn total_timeout_closes_silent_stream_and_records_failure_once() {
        use crate::attribution::{RequestState, Route};
        use crate::state::ServiceState;
        let base =
            spawn_sse_upstream(vec![": heartbeat\n\n".into()], Duration::from_secs(30)).await;
        let svc = claude_service(format!("{base}/v1/chat/completions"));
        let sink = Arc::new(CapturingSink(Mutex::new(Vec::new())));
        let state = Arc::new(ServiceState::with_sink(svc.clone(), None, sink.clone()));
        let request = RequestState::new(state, &Default::default(), "m", Route::Service);
        let started = std::time::Instant::now() - super::STREAM_TIMEOUT;
        let response = super::handle_stream(
            request,
            &svc,
            &json!({"model":"m","stream":true}),
            None,
            started,
        )
        .await;
        let bytes = tokio::time::timeout(
            Duration::from_secs(3),
            axum::body::to_bytes(response.into_body(), 65536),
        )
        .await
        .expect("total deadline must not wait for the next chunk")
        .unwrap();
        let text = std::str::from_utf8(&bytes).unwrap();
        assert!(text.contains("max_tokens"), "{text}");
        assert_eq!(text.matches("event: message_stop").count(), 1);
        let entries = records(&sink).await;
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].2.as_deref(), Some("upstream stream timeout"));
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

    /// 对照参考：claude 非流式「200 + 非 JSON」保持 502 + 记录语义。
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
