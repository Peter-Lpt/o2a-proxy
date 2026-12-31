//! direct 模式 handler（流式 / 非流式透传 + 上游请求头）。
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

use crate::attribution::RequestState;
use crate::forward::{forward_with_retry, ErrorShape, Forward, Forwarded};
use crate::handlers::error_response;
use crate::proxy::{build_target_with_path, merge_request_attribution, stats_meta};
use crate::sse_pump::{raw_line, send_stream_error, split_line, sse_response};
use crate::state::classify;
use crate::state::STREAM_TIMEOUT;
use crate::upstream::{next_chunk_bounded, read_body_timed};

/// 上游请求头：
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
    st: Arc<RequestState>,
    svc: &Service,
    path: &str,
    body: Vec<u8>,
    query: Option<&str>,
    req_start: Instant,
    client_headers: &axum::http::HeaderMap,
) -> Response {
    let target = build_target_with_path(svc, path, query);
    tracing::info!("[direct][stream] forwarding bytes={}", body.len());

    // 请求重放必须重建：reqwest::RequestBuilder 不是 Clone
    let rebuild = || {
        st.client
            .post(&target)
            .headers(upstream_direct_headers(svc, Some(client_headers)))
            .body(body.clone())
    };
    // direct 为 Anthropic 透传，用通用分类；千问特有判据见 o2a_retry::qianwen
    let mut up = match forward_with_retry(
        &st,
        svc,
        Forward {
            tag: "[direct][stream]",
            shape: ErrorShape::Anthropic,
            classify: o2a_retry::classify,
            model: &svc.model,
            req_start,
            extra_log: None,
            rebuild: &rebuild,
        },
    )
    .await
    {
        Forwarded::Upstream(up) => up,
        Forwarded::Failed(resp) => return resp,
    };

    let (tx, rx) = mpsc::channel::<Result<axum::body::Bytes, std::io::Error>>(32);
    let svc_c = svc.clone();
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
            let read = tokio::select! {
                biased;
                _ = tx.closed() => {client_gone=true;break 'pump;},
                value = next_chunk_bounded(&mut up, first_seen, STREAM_TIMEOUT, line_buf.len()) => value,
            };
            let chunk = match read {
                Ok(Some(bytes)) => bytes,
                Ok(None) => {
                    if !saw_data {
                        // 200 + 零数据行：上游没产出任何东西，不能当成功
                        let msg = "upstream returned 200 with empty stream".to_string();
                        tracing::error!("[direct][stream] {msg}");
                        send_stream_error(&tx, &msg).await;
                        pump_error = Some(msg);
                    }
                    break 'pump;
                }
                Err(fail) => {
                    let msg = fail.message();
                    tracing::error!("[direct][stream] upstream failed: {msg}");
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
                        task_st.observe_response(&u);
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
            task_st.record(
                &svc_c,
                &svc_c.model,
                &u,
                error,
                stats_meta(req_start, first_chunk_ts, out_tokens),
            );
        } else if error.is_some() {
            // 无 usage 的失败也留一条：否则请求在统计里完全不存在
            task_st.record(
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
    st: Arc<RequestState>,
    svc: &Service,
    path: &str,
    body: Vec<u8>,
    query: Option<&str>,
    req_start: Instant,
    client_headers: &axum::http::HeaderMap,
) -> Response {
    let target = build_target_with_path(svc, path, query);
    tracing::info!(
        "[direct][nonstream] forwarding bytes={} elapsed={:.3}s",
        body.len(),
        req_start.elapsed().as_secs_f64()
    );

    // 请求重放必须重建：reqwest::RequestBuilder 不是 Clone
    let rebuild = || {
        st.client
            .post(&target)
            .headers(upstream_direct_headers(svc, Some(client_headers)))
            .body(body.clone())
    };
    // direct 为 Anthropic 透传，用通用分类；千问特有判据见 o2a_retry::qianwen
    let up = match forward_with_retry(
        &st,
        svc,
        Forward {
            tag: "[direct][nonstream]",
            shape: ErrorShape::Anthropic,
            classify: o2a_retry::classify,
            model: &svc.model,
            req_start,
            extra_log: None,
            rebuild: &rebuild,
        },
    )
    .await
    {
        Forwarded::Upstream(up) => up,
        Forwarded::Failed(resp) => return resp,
    };
    // 状态码先取出：`up` 随后按值交给 read_body_timed，非 JSON 日志要报真实上游状态码
    let up_status = up.status();
    let raw = match read_body_timed(up).await {
        Ok(b) => b,
        Err(fail) => {
            let msg = fail.message();
            tracing::error!("[direct][nonstream] {msg}");
            st.record(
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
        st.observe_response(&data);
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
            st.record(svc, &model, &usage, None, stats_meta(req_start, None, 0));
        }
        // 任务状态：Anthropic stop_reason == end_turn 视为最终答复
        let stop_reason = data.get("stop_reason").and_then(|v| v.as_str());
        st.task_finish(classify(stop_reason, false));
    } else {
        // 上游 200 但响应体不是 JSON：客户端可见行为不变（仍原样透传 body 与 200），
        // 但必须留痕——日志 + 统计，且统计带 error（空 usage 且 error 为 None 会被
        // stats_sink 短路），否则整条请求在统计里完全不存在。

        tracing::error!(
            "[direct][nonstream] upstream returned {up_status} but response body is not JSON: \
             model={} body_bytes={}",
            svc.model,
            raw.len()
        );
        st.record(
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

    use serde_json::{json, Value};

    use o2a_config::{ClientKind, OpenaiApi};

    use crate::testutil::{
        records, service_fixture, spawn_raw_upstream, spawn_service_with_sink, spawn_sse_upstream,
        CapturingSink,
    };

    /// direct 模式服务：Anthropic 端点账号 + api=anthropic-messages、override_model 关闭。
    fn direct_service(anthropic_url: String) -> o2a_config::Service {
        let mut svc = service_fixture(
            "svc-direct-t",
            ClientKind::Anthropic,
            Some(OpenaiApi::AnthropicMessages),
            String::new(),
            anthropic_url,
        );
        svc.override_model = false;
        svc
    }

    /// 起被测引擎服务，返回端口；统计落到传入的 sink。
    async fn spawn_engine(svc: o2a_config::Service, sink: Arc<CapturingSink>) -> u16 {
        spawn_service_with_sink(svc, sink).await.0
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

    #[tokio::test]
    async fn disconnect_cancels_silent_upstream_before_read_timeout() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let upstream = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut buf = [0u8; 4096];
            assert!(stream.read(&mut buf).await.unwrap() > 0);
            stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: 2048\r\n\r\ndata: {}\n\n").await.unwrap();
            // Simulate a server that stops sending and never closes its half.
            loop {
                match stream.read(&mut buf).await {
                    Ok(0) => break,
                    Err(e) if e.kind() == std::io::ErrorKind::ConnectionReset => break,
                    Err(e) => panic!("upstream read failed: {e}"),
                    Ok(_) => continue,
                }
            }
        });
        let sink = Arc::new(CapturingSink(Mutex::new(Vec::new())));
        let port = spawn_engine(direct_service(format!("{base}/v1/messages")), sink.clone()).await;
        let mut response = post_messages(port, messages_body(true))
            .send()
            .await
            .unwrap();
        assert!(response.chunk().await.unwrap().is_some());
        drop(response);
        tokio::time::timeout(Duration::from_secs(3), upstream)
            .await
            .expect("silent upstream must be closed")
            .unwrap();
        let recs = records(&sink).await;
        assert_eq!(recs.len(), 1);
        assert_eq!(recs[0].2.as_deref(), Some("client disconnected"));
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
