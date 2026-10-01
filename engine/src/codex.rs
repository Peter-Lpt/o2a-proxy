//! codex 模式 handler（对齐 Python engine.py `handle_passthrough` /
//! `handle_openai_stream` / `handle_openai_non_stream`）。
//! 三条路径：
//! - Chat 整包透传（api=openai-completions）：不重建请求体，仅 model 注入
//! - Responses 整包透传（api=responses + upstream=responses）：usage 从
//!   response.completed 事件提取
//! - Responses → Chat 转换（含 Chat 入直通分支）：流式按入参方向分派
//!   （Responses 入走 ResponsesStreamTranslator / Chat 入 SSE 原样透传）

use std::sync::Arc;
use std::time::Instant;

use axum::http::{header, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use serde_json::{json, Value};
use tokio::sync::mpsc;

use o2a_config::Service;
use o2a_convert::{chat_to_responses_json, convert_usage, ResponsesStreamTranslator};

use crate::handlers::openai_error_response;
use crate::proxy::{build_target, stats_meta, upstream_headers};
use crate::sse_pump::{
    raw_line, send_openai_stream_error, split_line, sse_response, sse_send, PumpOutcome, SseTx,
};
use crate::state::{classify, py_truthy, ServiceState, STREAM_TIMEOUT};
use crate::upstream::{clip, next_chunk_bounded, read_body_timed, send_timed};

/// codex 请求的统计模型名（对齐 Python：override ? svc.model : req.model or svc.model）。
fn stats_model(svc: &Service, req: &Value) -> String {
    if svc.override_model {
        return svc.model.clone();
    }
    req.get("model")
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
        .unwrap_or(&svc.model)
        .to_string()
}

/// 非流式路径判断"这次请求是否产生了用量"。
///
/// 判据不能只看 `input_tokens`：`convert_usage` 返回的是**扣除缓存后**的输入
/// （`prompt_total - cached - cache_write`），整段 prompt 命中缓存时它是 0，但
/// `cache_read_input_tokens` / `output_tokens` 仍是真实用量。只看 `input_tokens`
/// 会让这类请求在统计、费用与模型明细里整条消失，而流式路径是无条件记录的，
/// 于是同一账号 `stream=true/false` 口径不一致。改为任一用量字段为正即视为有用量。
fn has_usage_tokens(converted: &Value) -> bool {
    [
        "input_tokens",
        "output_tokens",
        "cache_read_input_tokens",
        "cache_creation_input_tokens",
    ]
    .iter()
    .any(|k| converted.get(*k).and_then(|v| v.as_i64()).unwrap_or(0) > 0)
}

// ---------------------------------------------------------------------------
// 整包透传（Chat / Responses 共用；对齐 handle_passthrough）
// ---------------------------------------------------------------------------

#[allow(clippy::too_many_arguments)]
pub async fn passthrough(
    st: Arc<ServiceState>,
    svc: &Service,
    body: Vec<u8>,
    stream: bool,
    req_start: Instant,
    target_override: Option<String>,
    responses_usage: bool,
    query: Option<&str>,
) -> Response {
    // model 注入（对齐 Python：解析 → 注入 → 仅缺失/需覆盖时重序列化）
    let mut payload: Value = match serde_json::from_slice(&body) {
        Ok(p) => p,
        Err(_) => return openai_error_response(StatusCode::BAD_REQUEST, "invalid json"),
    };

    let mut body = body;
    let model: String = if svc.override_model {
        let cur = payload.get("model").and_then(|v| v.as_str()).unwrap_or("");
        if cur != svc.model {
            if let Some(obj) = payload.as_object_mut() {
                obj.insert("model".into(), json!(svc.model));
            }
            body = serde_json::to_vec(&payload).unwrap_or(body);
        }
        svc.model.clone()
    } else {
        let has_model = payload
            .get("model")
            .and_then(|v| v.as_str())
            .map(|s| !s.is_empty())
            .unwrap_or(false);
        if !has_model && !svc.model.is_empty() {
            if let Some(obj) = payload.as_object_mut() {
                obj.insert("model".into(), json!(svc.model));
            }
            body = serde_json::to_vec(&payload).unwrap_or(body);
        }
        payload
            .get("model")
            .and_then(|v| v.as_str())
            .unwrap_or(&svc.model)
            .to_string()
    };

    let target = target_override.unwrap_or_else(|| build_target(svc, query));
    tracing::info!(
        "[FWD][passthrough] stream={stream} model={model} url={target} payload_bytes={}",
        body.len()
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
            tracing::error!("[codex] {msg}");
            st.stats.record(
                svc,
                &model,
                &json!({}),
                Some(&msg),
                stats_meta(req_start, None, 0),
            );
            return openai_error_response(fail.status(), &format!("upstream error: {msg}"));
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
                // 原样透传上游错误体，避免丢失 type/code/param（如 429 Retry-After）
                let status = ex.status;
                let err = ex.body;
                tracing::error!("[codex] upstream HTTP {status}: {}", clip(&err, 500));
                o2a_retry::record_retry_decision(status, &err, o2a_retry::qianwen::classify);
                let mut resp = openai_error_response(
                    StatusCode::from_u16(status.as_u16()).unwrap_or(StatusCode::BAD_GATEWAY),
                    &format!("upstream error: {err}"),
                );
                o2a_retry::attach_retry_after_if_missing(
                    status,
                    &err,
                    resp.headers_mut(),
                    o2a_retry::qianwen::classify,
                );
                st.stats.record(
                    svc,
                    &model,
                    &json!({}),
                    Some(&format!("upstream HTTP {status}")),
                    stats_meta(req_start, None, 0),
                );
                return resp;
            }
        }
    };

    if !stream {
        // 读失败必须显式失败：不能把上游断流伪装成 200 + 空 body
        // （状态码先取出：`up` 随后按值交给 read_body_timed，日志要报真实上游状态码）
        let up_status = up.status();
        let raw = match read_body_timed(up).await {
            Ok(b) => b,
            Err(fail) => {
                let msg = fail.message();
                tracing::error!("[codex][passthrough] {msg}");
                st.stats.record(
                    svc,
                    &model,
                    &json!({}),
                    Some(&msg),
                    stats_meta(req_start, None, 0),
                );
                return openai_error_response(fail.status(), &format!("upstream error: {msg}"));
            }
        };
        // 旁路提取 usage / 任务状态（解析失败不影响原样返回）
        if let Ok(data) = serde_json::from_slice::<Value>(&raw) {
            let converted = convert_usage(data.get("usage"));
            if has_usage_tokens(&converted) {
                st.stats.record(
                    svc,
                    data.get("model").and_then(|v| v.as_str()).unwrap_or(&model),
                    &converted,
                    None,
                    stats_meta(req_start, None, 0),
                );
            }
            let choice = data
                .get("choices")
                .and_then(|v| v.as_array())
                .and_then(|a| a.first())
                .cloned()
                .unwrap_or(json!({}));
            let fr = choice.get("finish_reason").and_then(|v| v.as_str());
            let has_tool = choice
                .get("message")
                .and_then(|m| m.get("tool_calls"))
                .and_then(|v| v.as_array())
                .is_some_and(|a| !a.is_empty());
            st.task_finish(classify(fr, has_tool));
        } else {
            // 上游 200 但响应体不是 JSON：客户端可见行为不变（仍原样透传 body 与 200），
            // 但这次失败不能静默——日志 + 统计各留一条，否则整条请求在统计里完全不存在。
            // 统计必须带 error：usage 为空且 error 为 None 时 stats_sink 会短路，什么都不会落盘。
            let snippet = String::from_utf8_lossy(&raw);
            tracing::error!(
                "[codex][passthrough] upstream returned {up_status} but response body is not JSON: \
                 model={model} url={target} body={}",
                clip(&snippet, 500)
            );
            st.stats.record(
                svc,
                &model,
                &json!({}),
                Some("upstream returned 200 with non-JSON body"),
                stats_meta(req_start, None, 0),
            );
        }
        tracing::info!("[passthrough] completed bytes={}", raw.len());
        return (
            StatusCode::OK,
            [(
                header::CONTENT_TYPE,
                HeaderValue::from_static("application/json"),
            )],
            raw,
        )
            .into_response();
    }

    // 流式：逐行原样透传（含非 data 行），旁路抓 usage / 任务状态
    let (tx, rx) = mpsc::channel::<Result<axum::body::Bytes, std::io::Error>>(32);
    let svc_c = svc.clone();
    let stats = st.stats.clone();
    let task_st = st.clone();
    let model_c = model;

    tokio::spawn(async move {
        {
            task_st.task_begin();
        }
        let mut latest_usage: Option<Value> = None;
        let mut finish_reason: Option<String> = None;
        let mut first_chunk_ts: Option<Instant> = None;
        let outcome = pump_passthrough(
            up,
            &tx,
            responses_usage,
            &mut latest_usage,
            &mut finish_reason,
            &mut first_chunk_ts,
            &task_st,
        )
        .await;
        // 三路收尾都要留记录：读错误与客户端断连不能静默
        let error = match &outcome {
            PumpOutcome::Error(msg) => Some(msg.as_str()),
            PumpOutcome::ClientGone => Some("client disconnected"),
            PumpOutcome::Completed => None,
        };
        stats.record(
            &svc_c,
            &model_c,
            latest_usage.as_ref().unwrap_or(&json!({})),
            error,
            stats_meta(
                req_start,
                first_chunk_ts,
                latest_usage
                    .as_ref()
                    .and_then(|u| u.get("output_tokens"))
                    .and_then(|v| v.as_i64())
                    .unwrap_or(0),
            ),
        );
        // responses_usage 的任务状态在 response.completed 事件内判定（对齐 Python）
        if !responses_usage {
            task_st.task_finish(classify(finish_reason.as_deref(), false));
        }
        task_st.task_end();
    });

    sse_response(rx)
}

/// passthrough 泵：逐行转发 + 旁路提取。结束语义由调用方统一收尾
/// （ClientGone / Error / Done 三路都记统计），映射为 Completed/ClientGone。
async fn pump_passthrough(
    mut up: reqwest::Response,
    tx: &SseTx,
    responses_usage: bool,
    latest_usage: &mut Option<Value>,
    finish_reason: &mut Option<String>,
    first_chunk_ts: &mut Option<Instant>,
    task_st: &Arc<ServiceState>,
) -> PumpOutcome {
    let mut line_buf: Vec<u8> = Vec::new();
    let mut first_seen = false;
    // 空流判据：只有见过真实 `data:` 行才算有产出（空行与 `:` 注释行不算）。
    // 与 direct / claude 收尾路径统一口径；只用「是否转发了任意行」会把
    // 只发心跳注释的流误判成成功，且空 usage 会被 stats_sink 短路成零记录。
    let mut saw_data = false;
    // Responses 整包透传的终止事件账本（仅 responses_usage=true 时填写）：
    // - saw_terminal：上游自己发过终止事件（response.completed / response.failed /
    //   response.incomplete）就不再补发，正常流的帧序列一个字都不变；
    // - resp_base：上游首个 Response 对象（通常来自 response.created）的快照，
    //   补发事件以它为基底，id / created_at / model 等字段与上游保持一致；
    // - output_items：上游自己发过的 response.output_item.done 条目，原样收进补发
    //   事件的 response.output，item id 与客户端已收到的增量事件对得上；
    // - raw_usage：上游 response.usage 原样（Responses 形状）留存，供补发事件回填。
    let mut saw_terminal = false;
    let mut resp_base: Option<Value> = None;
    let mut output_items: Vec<Value> = Vec::new();
    let mut raw_usage: Option<Value> = None;
    loop {
        let chunk = match next_chunk_bounded(&mut up, first_seen, STREAM_TIMEOUT).await {
            Ok(Some(bytes)) => bytes,
            Ok(None) => {
                if !saw_data {
                    // 200 + 零数据行：上游没产出任何东西，不能当成功
                    let msg = "upstream returned 200 with empty stream".to_string();
                    tracing::error!("[codex][passthrough] {msg}");
                    send_openai_stream_error(tx, &msg).await;
                    return PumpOutcome::Error(msg);
                }
                // Responses 整包透传的 EOF 兜底：上游自己没发终止事件就关流
                // （网关超时截断、上游实现只发 response.output_text.delta 等）时，
                // 客户端会一直等终止事件。补一个与转换路径
                // `ResponsesStreamTranslator::finish()` 同形状的 response.completed——
                // 帧结构与上游自己发的 completed 一致（type + response.status=completed），
                // 让客户端能正常收尾。上游发过终止事件时这里一个字都不发。
                if responses_usage && !saw_terminal {
                    let ev =
                        responses_completed(resp_base.as_ref(), &output_items, raw_usage.as_ref());
                    if !sse_send(tx, &ev).await {
                        return PumpOutcome::ClientGone;
                    }
                }
                return PumpOutcome::Completed;
            }
            Err(fail) => {
                let msg = fail.message();
                tracing::error!("[codex][passthrough] upstream failed: {msg}");
                send_openai_stream_error(tx, &msg).await;
                return PumpOutcome::Error(msg);
            }
        };
        first_seen = true;
        line_buf.extend_from_slice(&chunk);
        while let Some(line) = split_line(&mut line_buf) {
            // 逐行原样转发（含非 data 行），对齐 Python stream_write(resp, line)
            if !raw_line(tx, &line).await {
                return PumpOutcome::ClientGone; // 客户端断连：静默退出，取消上游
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
                *first_chunk_ts = Some(Instant::now());
            }
            let piece = line[5..].trim();
            if piece == "[DONE]" {
                continue;
            }
            if piece.is_empty() {
                continue;
            }
            let Ok(chunk) = serde_json::from_str::<Value>(piece) else {
                continue;
            };
            if responses_usage {
                // EOF 补发终止事件所需的素材（只在 responses_usage 时有意义，见本函数 EOF 分支）
                if let Some(resp) = chunk.get("response").filter(|v| v.is_object()) {
                    if resp_base.is_none() {
                        resp_base = Some(resp.clone());
                    }
                    if let Some(u) = resp
                        .get("usage")
                        .filter(|v| v.as_object().is_some_and(|o| !o.is_empty()))
                    {
                        raw_usage = Some(u.clone());
                    }
                }
                let ty = chunk.get("type").and_then(|v| v.as_str());
                // 上游自己发过的终止事件：记下来，EOF 时不再补发
                if matches!(
                    ty,
                    Some("response.completed" | "response.failed" | "response.incomplete")
                ) {
                    saw_terminal = true;
                }
                // 上游自己收尾的 item：原样收进补发事件的 response.output
                if ty == Some("response.output_item.done") {
                    if let Some(item) = chunk.get("item").filter(|v| v.is_object()) {
                        output_items.push(item.clone());
                    }
                }
                // Responses：usage 在 response.completed 事件中
                if ty == Some("response.completed") {
                    let resp = chunk.get("response").cloned().unwrap_or(json!({}));
                    let u = resp.get("usage").cloned().unwrap_or(Value::Null);
                    if u.as_object().is_some_and(|o| !o.is_empty()) {
                        *latest_usage = Some(convert_usage(Some(&u)));
                    }
                    // 任务状态：output 无 function_call 视为最终答复
                    let has_tool = resp
                        .get("output")
                        .and_then(|v| v.as_array())
                        .map(|a| {
                            a.iter().any(|i| {
                                i.get("type").and_then(|t| t.as_str()) == Some("function_call")
                            })
                        })
                        .unwrap_or(false);
                    task_st.task_finish(classify(None, has_tool));
                }
            } else {
                if let Some(u) = chunk.get("usage") {
                    if u.as_object().is_some_and(|o| !o.is_empty()) {
                        *latest_usage = Some(convert_usage(Some(u)));
                    }
                }
                // Chat 流式：finish_reason 在最后一个 delta 块出现
                if let Some(fr) = chunk
                    .get("choices")
                    .and_then(|v| v.as_array())
                    .and_then(|a| a.first())
                    .and_then(|c| c.get("finish_reason"))
                    .and_then(|v| v.as_str())
                {
                    *finish_reason = Some(fr.to_string());
                }
            }
        }
    }
}

/// Responses 整包透传在 EOF 缺终止事件时补发的 `response.completed`。
///
/// 形状对齐转换路径 `ResponsesStreamTranslator::finish()` 的最后一个事件
/// （`{"type": "response.completed", "response": {…}}`），因此与上游自己发的
/// completed 同形：`response` 以上游首个 Response 对象（通常来自 `response.created`）
/// 为基底，`status` 置 completed，`output` 用上游自己的 `response.output_item.done`
/// 条目，`usage` 用上游原样 Responses usage（上游从未报过则为 null，与 translator
/// 缺省 usage 一致）。上游一个 Response 对象都没发时退回最小骨架，只保证
/// 客户端能认出的终止事件外形。
fn responses_completed(base: Option<&Value>, output: &[Value], usage: Option<&Value>) -> Value {
    let mut resp = match base {
        Some(v) if v.is_object() => v.clone(),
        _ => json!({"id": "", "object": "response", "model": "", "output": []}),
    };
    resp["object"] = json!("response");
    resp["status"] = json!("completed");
    resp["output"] = Value::Array(output.to_vec());
    resp["usage"] = usage.cloned().unwrap_or(Value::Null);
    json!({"type": "response.completed", "response": resp})
}

// ---------------------------------------------------------------------------
// Responses → Chat 转换路径（对齐 handle_openai_stream / handle_openai_non_stream）
// ---------------------------------------------------------------------------

pub async fn openai_stream(
    st: Arc<ServiceState>,
    svc: &Service,
    req: &Value,
    chat_body: Vec<u8>,
    query: Option<&str>,
    req_start: Instant,
) -> Response {
    let target = build_target(svc, query);
    tracing::info!(
        "[FWD][codex] forwarding stream model={} url={target} payload_bytes={}",
        svc.model,
        chat_body.len()
    );

    // 请求格式决定响应方向：Responses 入（input 真值）→ 转 Responses 出；
    // Chat Completions 入（messages）→ 上游 SSE 原样透传
    let is_responses = req.get("input").map(py_truthy).unwrap_or(false);
    let model = stats_model(svc, req);

    let rb = st
        .client
        .post(&target)
        .headers(upstream_headers(svc))
        .body(chat_body.clone());
    let up = match send_timed(rb).await {
        Ok(r) => r,
        Err(fail) => {
            let msg = fail.message();
            tracing::error!("[codex] {msg}");
            st.stats.record(
                svc,
                &model,
                &json!({}),
                Some(&msg),
                stats_meta(req_start, None, 0),
            );
            return openai_error_response(fail.status(), &format!("upstream error: {msg}"));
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
                    .body(chat_body.clone());
                async move { send_timed(rb).await.map_err(|e| e.message()) }
            })
            .await
        } else {
            Err(o2a_retry::RetryExhausted::from_response(up).await)
        };
        match outcome {
            Ok(ok) => ok,
            Err(ex) => {
                // 原样透传上游错误体，避免丢失 type/code/param（如 429 Retry-After）
                let status = ex.status;
                let err = ex.body;
                tracing::error!("[codex] upstream HTTP {status}: {}", clip(&err, 500));
                o2a_retry::record_retry_decision(status, &err, o2a_retry::qianwen::classify);
                let mut resp = openai_error_response(
                    StatusCode::from_u16(status.as_u16()).unwrap_or(StatusCode::BAD_GATEWAY),
                    &format!("upstream error: {err}"),
                );
                o2a_retry::attach_retry_after_if_missing(
                    status,
                    &err,
                    resp.headers_mut(),
                    o2a_retry::qianwen::classify,
                );
                st.stats.record(
                    svc,
                    &model,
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
    let model_c = model;

    tokio::spawn(async move {
        {
            task_st.task_begin();
        }
        let mut translator = is_responses.then(|| ResponsesStreamTranslator::new(&model_c));
        let mut latest_usage: Option<Value> = None;
        let mut finish_reason: Option<String> = None;
        let mut first_chunk_ts: Option<Instant> = None;
        let mut had_tool = false;

        let outcome = pump_openai(
            up,
            &tx,
            is_responses,
            translator.as_mut(),
            &mut latest_usage,
            &mut finish_reason,
            &mut first_chunk_ts,
            &mut had_tool,
            &task_st,
        )
        .await;
        // 三路收尾都留记录
        let error = match &outcome {
            PumpOutcome::Error(msg) => Some(msg.as_str()),
            PumpOutcome::ClientGone => Some("client disconnected"),
            PumpOutcome::Completed => None,
        };

        // finally：统计 + Chat 入的任务状态收尾
        // ClientGone 同样记统计
        let out_tokens = latest_usage
            .as_ref()
            .and_then(|u| u.get("output_tokens"))
            .and_then(|v| v.as_i64())
            .unwrap_or(0);
        stats.record(
            &svc_c,
            &model_c,
            latest_usage.as_ref().unwrap_or(&json!({})),
            error,
            stats_meta(req_start, first_chunk_ts, out_tokens),
        );
        if !is_responses {
            task_st.task_finish(classify(finish_reason.as_deref(), false));
        }
        task_st.task_end();
    });

    sse_response(rx)
}

/// openai_stream 泵：Responses 入走翻译器 / Chat 入逐行透传。
/// 结束语义在调用方 finally 统一处理（三路都记统计），仅 ClientGone 需感知。
#[allow(clippy::too_many_arguments)]
async fn pump_openai(
    mut up: reqwest::Response,
    tx: &SseTx,
    is_responses: bool,
    mut translator: Option<&mut ResponsesStreamTranslator>,
    latest_usage: &mut Option<Value>,
    finish_reason: &mut Option<String>,
    first_chunk_ts: &mut Option<Instant>,
    had_tool: &mut bool,
    task_st: &Arc<ServiceState>,
) -> PumpOutcome {
    let mut line_buf: Vec<u8> = Vec::new();
    let mut first_seen = false;
    // Responses 转换路径的产出判据：翻译器是否真的产出过事件。这一路**故意比
    // “见过 data: 行”更严**——放宽后，上游只发无效 data 行的流会走 tr.finish()
    // 正常收尾，客户端由“错误帧”变成“静默成功”，属于客户端可见行为变化，故保持现状。
    let mut forwarded = false;
    // Chat 直通路径的产出判据：只有见过真实 `data:` 行才算有产出，
    // 与 passthrough / direct / claude 统一（空行与 `:` 注释行不算）。
    let mut saw_data = false;
    loop {
        let chunk = match next_chunk_bounded(&mut up, first_seen, STREAM_TIMEOUT).await {
            Ok(Some(bytes)) => bytes,
            Ok(None) => {
                // 各路径沿用各自判据，但“无产出”都必须进入错误收尾（错误帧 + 统计）
                let produced = if is_responses { forwarded } else { saw_data };
                if !produced {
                    // 200 + 零事件：上游什么都没产出
                    let msg = "upstream returned 200 with empty stream".to_string();
                    tracing::error!("[codex] {msg}");
                    send_openai_stream_error(tx, &msg).await;
                    return PumpOutcome::Error(msg);
                }
                // EOF 兜底：补发剩余事件 + response.completed，避免客户端挂起
                if let Some(tr) = translator {
                    for ev in tr.finish() {
                        if ev.get("type").and_then(|v| v.as_str())
                            == Some("response.output_item.added")
                            && ev["item"]["type"] == json!("function_call")
                        {
                            *had_tool = true;
                        }
                        if !sse_send(tx, &ev).await {
                            return PumpOutcome::ClientGone;
                        }
                    }
                    task_st.task_finish(classify(None, *had_tool));
                }
                return PumpOutcome::Completed;
            }
            Err(fail) => {
                let msg = fail.message();
                tracing::error!("[codex] upstream failed: {msg}");
                send_openai_stream_error(tx, &msg).await;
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
            if !is_responses {
                // Chat 直通：原样转发每行（含非 data 行，对齐 Python stream_write(resp, line)），
                // 仅旁路抓 usage / finish_reason
                if !raw_line(tx, line.as_bytes()).await {
                    return PumpOutcome::ClientGone;
                }
                if !line.starts_with("data:") {
                    continue;
                }
                saw_data = true;
                if first_chunk_ts.is_none() {
                    *first_chunk_ts = Some(Instant::now());
                }
                let data = line[5..].trim();
                if data == "[DONE]" || data.is_empty() {
                    continue;
                }
                if let Ok(chunk) = serde_json::from_str::<Value>(data) {
                    if let Some(u) = chunk.get("usage") {
                        if u.as_object().is_some_and(|o| !o.is_empty()) {
                            *latest_usage = Some(convert_usage(Some(u)));
                        }
                    }
                    if let Some(fr) = chunk
                        .get("choices")
                        .and_then(|v| v.as_array())
                        .and_then(|a| a.first())
                        .and_then(|c| c.get("finish_reason"))
                        .and_then(|v| v.as_str())
                    {
                        *finish_reason = Some(fr.to_string());
                    }
                }
                continue;
            }
            if !line.starts_with("data:") {
                continue;
            }
            if first_chunk_ts.is_none() {
                *first_chunk_ts = Some(Instant::now());
            }
            let data = line[5..].trim();
            let Some(tr) = translator.as_deref_mut() else {
                continue;
            };
            if data == "[DONE]" {
                // 流结束：补发 done 事件 + response.completed（幂等，usage 尾块已到达）
                for ev in tr.finish() {
                    if ev.get("type").and_then(|v| v.as_str()) == Some("response.output_item.added")
                        && ev["item"]["type"] == json!("function_call")
                    {
                        *had_tool = true;
                    }
                    if !sse_send(tx, &ev).await {
                        return PumpOutcome::ClientGone;
                    }
                }
                task_st.task_finish(classify(None, *had_tool));
                return PumpOutcome::Completed;
            }
            if data.is_empty() {
                continue;
            }
            let Ok(chunk) = serde_json::from_str::<Value>(data) else {
                continue;
            };
            if let Some(u) = chunk.get("usage") {
                if u.as_object().is_some_and(|o| !o.is_empty()) {
                    *latest_usage = Some(convert_usage(Some(u)));
                }
            }
            // Responses 流：response.completed 事件判定是否最终
            if chunk.get("type").and_then(|v| v.as_str()) == Some("response.completed") {
                let has_tool = chunk["response"]["output"]
                    .as_array()
                    .map(|a| {
                        a.iter().any(|i| {
                            i.get("type").and_then(|t| t.as_str()) == Some("function_call")
                        })
                    })
                    .unwrap_or(false);
                task_st.task_finish(classify(None, has_tool));
            }
            for ev in tr.translate(&chunk) {
                if ev.get("type").and_then(|v| v.as_str()) == Some("response.output_item.added")
                    && ev["item"]["type"] == json!("function_call")
                {
                    *had_tool = true;
                }
                forwarded = true;
                if !sse_send(tx, &ev).await {
                    return PumpOutcome::ClientGone;
                }
            }
        }
    }
}

pub async fn openai_non_stream(
    st: Arc<ServiceState>,
    svc: &Service,
    req: &Value,
    chat_body: Vec<u8>,
    query: Option<&str>,
    req_start: Instant,
) -> Response {
    let target = build_target(svc, query);
    let model = stats_model(svc, req);
    tracing::info!(
        "[FWD][codex] forwarding(non-stream) model={model} url={target} payload_bytes={}",
        chat_body.len()
    );

    let rb = st
        .client
        .post(&target)
        .headers(upstream_headers(svc))
        .body(chat_body.clone());
    let up = match send_timed(rb).await {
        Ok(r) => r,
        Err(fail) => {
            let msg = fail.message();
            tracing::error!("[codex] {msg}");
            st.stats.record(
                svc,
                &model,
                &json!({}),
                Some(&msg),
                stats_meta(req_start, None, 0),
            );
            return openai_error_response(fail.status(), &format!("upstream error: {msg}"));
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
                    .body(chat_body.clone());
                async move { send_timed(rb).await.map_err(|e| e.message()) }
            })
            .await
        } else {
            Err(o2a_retry::RetryExhausted::from_response(up).await)
        };
        match outcome {
            Ok(ok) => ok,
            Err(ex) => {
                // 原样透传上游错误体，避免丢失 type/code/param（如 429 Retry-After）
                let status = ex.status;
                let err = ex.body;
                tracing::error!("[codex] upstream HTTP {status}: {}", clip(&err, 500));
                o2a_retry::record_retry_decision(status, &err, o2a_retry::qianwen::classify);
                let mut resp = openai_error_response(
                    StatusCode::from_u16(status.as_u16()).unwrap_or(StatusCode::BAD_GATEWAY),
                    &format!("upstream error: {err}"),
                );
                o2a_retry::attach_retry_after_if_missing(
                    status,
                    &err,
                    resp.headers_mut(),
                    o2a_retry::qianwen::classify,
                );
                st.stats.record(
                    svc,
                    &model,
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
            tracing::error!("[codex] {msg}");
            st.stats.record(
                svc,
                &model,
                &json!({}),
                Some(&msg),
                stats_meta(req_start, None, 0),
            );
            return openai_error_response(fail.status(), &format!("upstream error: {msg}"));
        }
    };

    let is_responses = req.get("input").map(py_truthy).unwrap_or(false);
    let parsed = serde_json::from_slice::<Value>(&raw);
    match parsed {
        Ok(data) => {
            let converted = convert_usage(data.get("usage"));
            if has_usage_tokens(&converted) {
                st.stats.record(
                    svc,
                    &model,
                    &converted,
                    None,
                    stats_meta(req_start, None, 0),
                );
            }
            if !is_responses {
                // Chat 直通：上游本就是 chat.completion，原样返回
                let choice = data
                    .get("choices")
                    .and_then(|v| v.as_array())
                    .and_then(|a| a.first())
                    .cloned()
                    .unwrap_or(json!({}));
                let fr = choice.get("finish_reason").and_then(|v| v.as_str());
                let has_tool = choice
                    .get("message")
                    .and_then(|m| m.get("tool_calls"))
                    .and_then(|v| v.as_array())
                    .is_some_and(|a| !a.is_empty());
                st.task_finish(classify(fr, has_tool));
                return (
                    StatusCode::OK,
                    [(
                        header::CONTENT_TYPE,
                        HeaderValue::from_static("application/json"),
                    )],
                    raw,
                )
                    .into_response();
            }
            let out = chat_to_responses_json(
                &data,
                req.get("model")
                    .and_then(|v| v.as_str())
                    .filter(|s| !s.is_empty())
                    .unwrap_or(&svc.model),
            );
            // Responses 转换：output 无 function_call 视为最终答复
            let has_tool = out
                .get("output")
                .and_then(|v| v.as_array())
                .map(|a| {
                    a.iter()
                        .any(|i| i.get("type").and_then(|t| t.as_str()) == Some("function_call"))
                })
                .unwrap_or(false);
            st.task_finish(classify(None, has_tool));
            (
                StatusCode::OK,
                [(
                    header::CONTENT_TYPE,
                    HeaderValue::from_static("application/json"),
                )],
                serde_json::to_vec(&out).unwrap_or_default(),
            )
                .into_response()
        }
        Err(e) => {
            if !is_responses {
                // Chat 直通：任何解析异常都原样返回上游响应（客户端可见行为不变），
                // 但必须留痕——日志 + 统计，且统计带 error，否则空 usage 会被 stats_sink 短路。
                let snippet = String::from_utf8_lossy(&raw);
                tracing::error!(
                    "[codex] upstream returned {up_status} but response body is not JSON: \
                     model={model} url={target} body={}",
                    clip(&snippet, 500)
                );
                st.stats.record(
                    svc,
                    &model,
                    &json!({}),
                    Some("upstream returned 200 with non-JSON body"),
                    stats_meta(req_start, None, 0),
                );
                return (
                    StatusCode::OK,
                    [(
                        header::CONTENT_TYPE,
                        HeaderValue::from_static("application/json"),
                    )],
                    raw,
                )
                    .into_response();
            }
            // Responses 转换失败：返回明确错误，不能把 Chat 结构错位地当作 Responses 返回
            st.stats.record(
                svc,
                &model,
                &json!({}),
                Some(&format!("response convert failed: {e}")),
                stats_meta(req_start, None, 0),
            );
            openai_error_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                &format!("response convert failed: {e}"),
            )
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    use axum::http::StatusCode;
    use axum::response::Response;
    use serde_json::{json, Value};

    use o2a_config::{ClientKind, ModelsMap, OpenaiApi, PricingMode, ServiceKind, UpstreamApi};

    use crate::handlers::build_router;
    use crate::proxy::{StatsMeta, StatsSink};
    use crate::state::ServiceState;

    use super::has_usage_tokens;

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

    /// mock 上游：任意路径都回固定的 JSON 体（非流式分支只读整包 body）。
    async fn spawn_json_upstream(body: Value) -> String {
        let raw = serde_json::to_vec(&body).unwrap();
        let handler = move |_req: axum::extract::Request| {
            let raw = raw.clone();
            async move {
                Response::builder()
                    .status(StatusCode::OK)
                    .header("content-type", "application/json")
                    .body(axum::body::Body::from(raw))
                    .unwrap()
            }
        };
        let app = axum::Router::new()
            .route("/{*tail}", axum::routing::post(handler))
            .with_state(());
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
            .await
            .unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        format!("http://{addr}")
    }

    fn service(api: OpenaiApi) -> o2a_config::Service {
        o2a_config::Service {
            id: "svc-cx-t".into(),
            name: "svc-cx-t".into(),
            kind: ServiceKind::Upstream,
            members: Vec::new(),
            providers: Vec::new(),
            account: o2a_config::Account {
                id: "acc-1".into(),
                name: "账号A".into(),
                api_key: "sk-test".into(),
                openai_url: String::new(),
                anthropic_url: String::new(),
                api: String::new(),
                quota_source: "auto".into(),
                quota: None,
                defaults: Default::default(),
            },
            client: ClientKind::Openai,
            host: "127.0.0.1".into(),
            port: 0,
            model: "m-main".into(),
            override_model: true,
            max_tokens: 4096,
            api: Some(api),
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

    /// 起服务并打一次请求，返回 (状态码, 响应体字节, 落到的统计记录)。
    async fn post_full(
        mut svc: o2a_config::Service,
        upstream_base: &str,
        inbound_path: &str,
        inbound_body: Value,
    ) -> (u16, Vec<u8>, Vec<Captured>) {
        svc.account.openai_url = format!("{upstream_base}/v1/chat/completions");
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
            .await
            .unwrap();
        let port = listener.local_addr().unwrap().port();
        let sink = Arc::new(CapturingSink(Mutex::new(Vec::new())));
        let st = Arc::new(ServiceState::with_sink(svc, None, sink.clone()));
        let router = build_router(st);
        tokio::spawn(async move {
            axum::serve(listener, router).await.unwrap();
        });

        let resp = reqwest::Client::new()
            .post(format!("http://127.0.0.1:{port}{inbound_path}"))
            .json(&inbound_body)
            .send()
            .await
            .unwrap();
        let status = resp.status().as_u16();
        let body = resp.bytes().await.unwrap().to_vec();
        // 统计 sink 为进程内捕获（同步 record），稍等只作缓冲余量
        tokio::time::sleep(Duration::from_millis(30)).await;
        let out = sink.0.lock().unwrap().clone();
        (status, body, out)
    }

    /// 起服务并打一次请求，断言 200，返回落到的统计记录。
    async fn post_and_collect(
        svc: o2a_config::Service,
        upstream_base: &str,
        inbound_path: &str,
        inbound_body: Value,
    ) -> Vec<Captured> {
        let (status, _body, recs) = post_full(svc, upstream_base, inbound_path, inbound_body).await;
        assert_eq!(status, 200);
        recs
    }

    /// 通用 mock 上游：注册好的 router 绑定随机端口。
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

    /// mock 上游：任何路径都回固定的原始字节（用于 200 + 非 JSON 场景）。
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

    /// Chat 整包透传的非流式分支（api=openai-completions）。
    async fn run_passthrough(upstream_body: Value) -> Vec<Captured> {
        let base = spawn_json_upstream(upstream_body).await;
        post_and_collect(
            service(OpenaiApi::OpenaiCompletions),
            &base,
            "/chat/completions",
            json!({"model": "x", "messages": [{"role": "user", "content": "hi"}]}),
        )
        .await
    }

    /// Responses 整包透传（api=openai-responses + upstream=responses）的服务副本：
    /// 只有这个组合才走 `passthrough(..., responses_usage=true)`。
    fn responses_passthrough_service() -> o2a_config::Service {
        let mut svc = service(OpenaiApi::OpenaiResponses);
        svc.upstream_api = UpstreamApi::OpenaiResponses;
        svc
    }

    /// mock 上游：先下发一条 SSE 行，随后让 body 流返回错误（连接中途断开，
    /// 客户端读到的是读错误而不是干净 EOF，用于验证流内错误帧）。
    /// 首帧与错误之间留一点间隔：body 第一帧就报错时 hyper 会在写出响应头之前
    /// 终止整个请求，客户端看到的是连接失败而不是"中流断开"。
    async fn spawn_broken_sse_upstream(first_line: String) -> String {
        let handler = move |_req: axum::extract::Request| {
            let first = first_line.clone();
            async move {
                let (tx, rx) = tokio::sync::mpsc::channel::<Result<Vec<u8>, std::io::Error>>(4);
                tokio::spawn(async move {
                    if tx.send(Ok(first.into_bytes())).await.is_err() {
                        return;
                    }
                    tokio::time::sleep(Duration::from_millis(20)).await;
                    let _ = tx
                        .send(Err(std::io::Error::other("upstream connection reset")))
                        .await;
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

    /// 解析客户端收到的 SSE 文本为 (事件类型, JSON)：
    /// 类型优先取 `event:` 行，退化为帧体 `type` 字段（整包透传的上游帧只有 data 行）。
    fn parse_sse(text: &str) -> Vec<(String, Value)> {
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

    /// Responses→Chat 转换后的非流式分支（api=openai-responses + upstream=completions）。
    async fn run_responses_nonstream(upstream_body: Value) -> Vec<Captured> {
        let base = spawn_json_upstream(upstream_body).await;
        post_and_collect(
            service(OpenaiApi::OpenaiResponses),
            &base,
            "/v1/responses",
            json!({"model": "x", "input": "hi"}),
        )
        .await
    }

    fn chat_completion(usage: Option<Value>) -> Value {
        let mut v = json!({
            "id": "c1",
            "model": "m-up",
            "choices": [{
                "index": 0,
                "finish_reason": "stop",
                "message": {"role": "assistant", "content": "hi"},
            }],
        });
        if let Some(u) = usage {
            v["usage"] = u;
        }
        v
    }

    /// 判据纯函数：任一用量字段为正即为真，覆盖"整段 prompt 命中缓存"。
    #[test]
    fn has_usage_tokens_any_positive_field() {
        // 整段命中缓存：扣除缓存后的 input 为 0，但 cache_read 是真实用量
        assert!(has_usage_tokens(&json!({
            "input_tokens": 0, "output_tokens": 0,
            "cache_read_input_tokens": 100, "cache_creation_input_tokens": 0,
        })));
        // 只有输出
        assert!(has_usage_tokens(
            &json!({"input_tokens": 0, "output_tokens": 3})
        ));
        // 只有缓存写入
        assert!(has_usage_tokens(&json!({"cache_creation_input_tokens": 5})));
        // 只有普通输入
        assert!(has_usage_tokens(&json!({"input_tokens": 1})));
        // 全零 / 缺失 → 不记录
        assert!(!has_usage_tokens(&json!({
            "input_tokens": 0, "output_tokens": 0,
            "cache_read_input_tokens": 0, "cache_creation_input_tokens": 0,
        })));
        assert!(!has_usage_tokens(&json!({})));
    }

    /// 核心场景：prompt_tokens 全部命中缓存（input_tokens=0）仍必须产生统计记录。
    #[tokio::test]
    async fn cache_hit_only_prompt_records_in_both_nonstream_branches() {
        let upstream = chat_completion(Some(json!({
            "prompt_tokens": 100,
            "completion_tokens": 0,
            "prompt_tokens_details": {"cached_tokens": 100},
        })));

        for recs in [
            run_passthrough(upstream.clone()).await,
            run_responses_nonstream(upstream.clone()).await,
        ] {
            assert_eq!(recs.len(), 1, "整段命中缓存也必须记录一条统计: {recs:?}");
            let (_, usage, err) = &recs[0];
            assert!(err.is_none());
            assert_eq!(usage["input_tokens"], 0);
            assert_eq!(usage["cache_read_input_tokens"], 100);
        }
    }

    /// 上游 usage 完全没有 input 语义（只有 completion_tokens）→ 仍必须记录。
    #[tokio::test]
    async fn output_only_usage_records_in_both_nonstream_branches() {
        let upstream = chat_completion(Some(json!({"completion_tokens": 7})));

        for recs in [
            run_passthrough(upstream.clone()).await,
            run_responses_nonstream(upstream.clone()).await,
        ] {
            assert_eq!(recs.len(), 1, "只有输出用量也必须记录: {recs:?}");
            let (_, usage, err) = &recs[0];
            assert!(err.is_none());
            assert_eq!(usage["output_tokens"], 7);
        }
    }

    /// 对照组：usage 全为 0 或缺失 → 不产生空记录（沿用现有行为）。
    #[tokio::test]
    async fn zero_or_missing_usage_records_nothing_in_both_nonstream_branches() {
        let zero = chat_completion(Some(json!({"prompt_tokens": 0, "completion_tokens": 0})));
        let missing = chat_completion(None);

        for upstream in [zero, missing] {
            for recs in [
                run_passthrough(upstream.clone()).await,
                run_responses_nonstream(upstream.clone()).await,
            ] {
                assert!(recs.is_empty(), "全零/缺失 usage 不应产生记录: {recs:?}");
            }
        }
    }

    // -----------------------------------------------------------------------
    // 200 + 非 JSON 留痕 / 空流判据统一
    // -----------------------------------------------------------------------

    /// 非流式「上游 200 + 非 JSON 体」：客户端可见行为不变（仍 200、body 逐字节原样），
    /// 但两条此前静默透传的分支都必须留下恰好一条带 error 的统计。
    /// （修复前该断言失败：两条分支都不调用 stats.record，记录数为 0。）
    #[tokio::test]
    async fn nonstream_non_json_body_is_reported_and_passed_through() {
        let raw = b"<html><body>upstream gateway error</body></html>".to_vec();
        // (分支说明, 服务 api, 入站路径, 入站 body)
        let cases: Vec<(&str, OpenaiApi, &str, Value)> = vec![
            (
                "Chat 整包透传",
                OpenaiApi::OpenaiCompletions,
                "/chat/completions",
                json!({"model": "x", "messages": [{"role": "user", "content": "hi"}]}),
            ),
            (
                "Responses 入的 Chat 直通",
                OpenaiApi::OpenaiResponses,
                "/v1/responses",
                json!({"model": "x", "messages": [{"role": "user", "content": "hi"}]}),
            ),
        ];
        for (label, api, path, body) in cases {
            let base = spawn_raw_upstream("text/html", raw.clone()).await;
            let (status, resp_body, recs) = post_full(service(api), &base, path, body).await;
            assert_eq!(status, 200, "{label}");
            assert_eq!(resp_body, raw, "{label}: 必须原样透传上游 body");
            assert_eq!(recs.len(), 1, "{label}: 必须留一条统计 {recs:?}");
            assert_eq!(
                recs[0].2.as_deref(),
                Some("upstream returned 200 with non-JSON body"),
                "{label}"
            );
            assert!(
                recs[0].1.as_object().is_some_and(|m| m.is_empty()),
                "{label}: usage 应为空对象"
            );
        }
    }

    /// 流式「上游 200 + 只有空行/注释行后关闭」：三条收尾路径都必须留一条记录。
    /// 修复前 Chat 整包透传 / Chat 直通把「见过任意行」当有产出 → 正常收尾 + 空 usage
    /// → stats_sink 短路 → 记录数为 0；统一为 data: 行判据后记录数为 1 且 error 非空。
    #[tokio::test]
    async fn stream_without_data_lines_records_error() {
        let cases: Vec<(&str, OpenaiApi, &str, Value)> = vec![
            (
                "Chat 整包透传",
                OpenaiApi::OpenaiCompletions,
                "/chat/completions",
                json!({"model": "x", "stream": true,
                       "messages": [{"role": "user", "content": "hi"}]}),
            ),
            (
                "Responses 入的 Chat 直通",
                OpenaiApi::OpenaiResponses,
                "/v1/responses",
                json!({"model": "x", "stream": true,
                       "messages": [{"role": "user", "content": "hi"}]}),
            ),
            (
                "Responses 转换",
                OpenaiApi::OpenaiResponses,
                "/v1/responses",
                json!({"model": "x", "stream": true, "input": "hi"}),
            ),
        ];
        for (label, api, path, body) in cases {
            let base = spawn_sse_upstream(
                vec![": ping\n\n".to_string(), "\n".to_string()],
                Duration::from_millis(5),
            )
            .await;
            let (status, resp_body, recs) = post_full(service(api), &base, path, body).await;
            assert_eq!(status, 200, "{label}");
            assert_eq!(recs.len(), 1, "{label}: 空流必须留一条记录 {recs:?}");
            assert!(
                recs[0]
                    .2
                    .as_deref()
                    .unwrap_or_default()
                    .contains("empty stream"),
                "{label}: {recs:?}"
            );
            // 各路径沿用自己现有的错误收尾：OpenAI 形状错误帧仍然可见
            let text = String::from_utf8_lossy(&resp_body);
            assert!(text.contains("empty stream"), "{label}: {text}");
        }
    }

    /// 对照组：正常 JSON 非流式与正常流式仍各自只记一条、error 为空、usage 不变
    /// （证明本次修复没有引入多余记录或改写记录内容）。
    #[tokio::test]
    async fn normal_json_and_normal_stream_records_stay_unchanged() {
        let base = spawn_json_upstream(chat_completion(Some(
            json!({"prompt_tokens": 5, "completion_tokens": 2}),
        )))
        .await;
        let (_, _, recs) = post_full(
            service(OpenaiApi::OpenaiCompletions),
            &base,
            "/chat/completions",
            json!({"model": "x", "messages": [{"role": "user", "content": "hi"}]}),
        )
        .await;
        assert_eq!(recs.len(), 1, "正常非流式不应新增记录: {recs:?}");
        assert!(recs[0].2.is_none());
        assert_eq!(recs[0].1["output_tokens"], 2);

        let lines = vec![
            format!(
                "data: {}\n\n",
                json!({"choices": [{"delta": {"content": "hi"}, "finish_reason": null}]})
            ),
            format!(
                "data: {}\n\n",
                json!({"choices": [], "usage": {"prompt_tokens": 7, "completion_tokens": 3}})
            ),
            "data: [DONE]\n\n".to_string(),
        ];
        let base = spawn_sse_upstream(lines, Duration::from_millis(5)).await;
        let (_, _, recs) = post_full(
            service(OpenaiApi::OpenaiCompletions),
            &base,
            "/chat/completions",
            json!({"model": "x", "stream": true,
                   "messages": [{"role": "user", "content": "hi"}]}),
        )
        .await;
        assert_eq!(recs.len(), 1, "正常流式不应新增记录: {recs:?}");
        assert!(recs[0].2.is_none());
        assert_eq!(recs[0].1["output_tokens"], 3);
    }

    /// 确认"空 usage 会被 stats_sink 短路"这一前提成立，从而证明本修复必须带 error：
    /// 真实 sink 下「空 usage + 无 error」不落盘，「空 usage + error」落盘一条。
    #[test]
    fn stats_sink_persists_empty_usage_only_with_error() {
        // CACHE_STATS_ENABLED 是进程级 env，m5 的 env 测试会并发改写，串行化
        let _env = crate::m5_quota::tests::env_lock();
        let dir = tempfile::tempdir().unwrap();
        let sink = crate::stats_sink::O2aStatsSink {
            registry: Arc::new(o2a_stats::StatsRegistry::new(
                dir.path().to_path_buf(),
                30,
                None,
            )),
        };
        let svc = service(OpenaiApi::OpenaiCompletions);

        // 空 usage 且 error 为 None → 短路，什么都不写
        sink.record(&svc, "m-main", &json!({}), None, StatsMeta::default());
        // 空 usage 但带 error → 必须落盘（本次新增的三处记录正是这个形状）
        sink.record(
            &svc,
            "m-main",
            &json!({}),
            Some("upstream returned 200 with non-JSON body"),
            StatsMeta::default(),
        );

        let mut text = String::new();
        for f in std::fs::read_dir(dir.path()).unwrap().flatten() {
            text.push_str(&std::fs::read_to_string(f.path()).unwrap_or_default());
        }
        assert_eq!(
            text.matches("upstream returned 200 with non-JSON body")
                .count(),
            1,
            "空 usage 只有带 error 才落盘: {text}"
        );
    }

    // -----------------------------------------------------------------------
    // 流式收尾：Responses 整包透传的 EOF 终止事件 / 中流错误帧形状
    // -----------------------------------------------------------------------

    /// 整包透传（上游即 Responses 形状）上游只发 created + 文本增量就关流、
    /// 没有 `response.completed`：EOF 必须补一个终止事件，客户端才收得了尾。
    /// 修复前该断言失败——流里一个 `response.completed` 都没有（`events` 只剩
    /// created 与 delta），客户端只能一直等终止事件。
    #[tokio::test]
    async fn responses_passthrough_eof_synthesizes_terminal_event() {
        let lines = vec![
            format!(
                "data: {}\n\n",
                json!({"type": "response.created", "response": {
                    "id": "resp_up", "object": "response", "model": "m-up",
                    "created_at": 7, "status": "in_progress", "output": []}})
            ),
            format!(
                "data: {}\n\n",
                json!({"type": "response.output_text.delta", "item_id": "msg_0",
                       "output_index": 0, "content_index": 0, "delta": "Hi"})
            ),
        ];
        let base = spawn_sse_upstream(lines, Duration::from_millis(5)).await;
        let (status, body, recs) = post_full(
            responses_passthrough_service(),
            &base,
            "/v1/responses",
            json!({"model": "x", "input": "hi", "stream": true}),
        )
        .await;
        assert_eq!(status, 200);

        let events = parse_sse(&String::from_utf8_lossy(&body));
        let completed: Vec<&Value> = events
            .iter()
            .filter(|(t, _)| t == "response.completed")
            .map(|(_, v)| v)
            .collect();
        assert_eq!(
            completed.len(),
            1,
            "EOF 必须补发且只补一个终止事件: {events:?}"
        );
        // 形状与转换路径 tr.finish() 的 response.completed 一致；基底取上游 created
        let ev = completed[0];
        assert_eq!(ev["response"]["status"], "completed");
        assert_eq!(ev["response"]["id"], "resp_up");
        assert_eq!(ev["response"]["model"], "m-up");
        assert!(ev["response"]["output"].is_array(), "{ev}");
        assert!(ev["response"]["usage"].is_null(), "{ev}");
        // 这次流仍然只留一条统计、不算错误
        assert_eq!(recs.len(), 1, "补发终止事件后仍要留一条统计: {recs:?}");
        assert!(recs[0].2.is_none(), "{recs:?}");
    }

    /// 对照组：上游自己发完 `response.completed` → 整包透传的帧序列必须逐字节
    /// 不变，不许重复补发（终止事件只出现一次）。这条同时钉住"正常路径一个字都不改"。
    #[tokio::test]
    async fn responses_passthrough_upstream_completed_is_not_duplicated() {
        let lines = vec![
            format!(
                "data: {}\n\n",
                json!({"type": "response.created", "response": {
                    "id": "resp_up", "object": "response", "model": "m-up",
                    "created_at": 7, "status": "in_progress", "output": []}})
            ),
            format!(
                "data: {}\n\n",
                json!({"type": "response.output_text.delta", "item_id": "msg_0",
                       "output_index": 0, "content_index": 0, "delta": "Hi"})
            ),
            format!(
                "data: {}\n\n",
                json!({"type": "response.completed", "response": {
                    "id": "resp_up", "object": "response", "model": "m-up",
                    "status": "completed",
                    "output": [{"id": "msg_0", "type": "message", "role": "assistant",
                                "status": "completed", "content": []}],
                    "usage": {"input_tokens": 3, "output_tokens": 1}}})
            ),
        ];
        let expected: String = lines.concat();
        let base = spawn_sse_upstream(lines, Duration::from_millis(5)).await;
        let (status, body, recs) = post_full(
            responses_passthrough_service(),
            &base,
            "/v1/responses",
            json!({"model": "x", "input": "hi", "stream": true}),
        )
        .await;
        assert_eq!(status, 200);
        assert_eq!(
            String::from_utf8_lossy(&body),
            expected,
            "正常路径的帧序列必须逐字节不变"
        );
        let events = parse_sse(&expected);
        assert_eq!(
            events
                .iter()
                .filter(|(t, _)| t == "response.completed")
                .count(),
            1,
            "上游已发终止事件时不许再补: {events:?}"
        );
        assert_eq!(recs.len(), 1, "{recs:?}");
        assert!(recs[0].2.is_none(), "{recs:?}");
        assert_eq!(recs[0].1["output_tokens"], 1);
    }

    /// 转换路径对照（Responses 入 → Chat 上游）：上游发完 finish_reason 就关流、
    /// 没有 `[DONE]`，EOF 补全行为不受本次改动影响——done 事件照旧补出，
    /// `response.completed` 恰好出现一次且带上 usage 尾块。
    #[tokio::test]
    async fn responses_conversion_eof_still_completes_once() {
        let lines = vec![
            format!(
                "data: {}\n\n",
                json!({"choices": [{"delta": {"content": "Hi"}, "finish_reason": null}]})
            ),
            format!(
                "data: {}\n\n",
                json!({"choices": [{"delta": {}, "finish_reason": "stop"}]})
            ),
            // usage 尾块（choices 空）：EOF 补全的 completed 必须取到它
            format!(
                "data: {}\n\n",
                json!({"choices": [], "usage": {"prompt_tokens": 4, "completion_tokens": 2}})
            ),
        ];
        let base = spawn_sse_upstream(lines, Duration::from_millis(5)).await;
        let (status, body, recs) = post_full(
            service(OpenaiApi::OpenaiResponses),
            &base,
            "/v1/responses",
            json!({"model": "x", "input": "hi", "stream": true}),
        )
        .await;
        assert_eq!(status, 200);
        let events = parse_sse(&String::from_utf8_lossy(&body));
        let types: Vec<&str> = events.iter().map(|(t, _)| t.as_str()).collect();
        assert_eq!(
            types,
            vec![
                "response.created",
                "response.output_item.added",
                "response.content_part.added",
                "response.output_text.delta",
                "response.output_text.done",
                "response.content_part.done",
                "response.output_item.done",
                "response.completed",
            ],
            "转换路径的 EOF 补全序列不应变化: {events:?}"
        );
        let completed = events
            .iter()
            .find(|(t, _)| t == "response.completed")
            .unwrap();
        assert_eq!(completed.1["response"]["status"], "completed");
        assert_eq!(completed.1["response"]["usage"]["input_tokens"], 4);
        assert_eq!(completed.1["response"]["usage"]["output_tokens"], 2);
        assert_eq!(recs.len(), 1, "{recs:?}");
        assert!(recs[0].2.is_none(), "{recs:?}");
    }

    /// 上游中流断开 → 引擎发流内错误帧。Responses 协议靠顶层 `type` 分派事件，
    /// 修复前帧体只有 `{"error":{…}}`，按事件类型读的客户端（Codex/Responses）
    /// 会把它当成未知事件忽略、错误不可见；修复后同一帧必须同时含
    /// `type:"error"` 与原有的 `error` 对象。
    #[tokio::test]
    async fn midstream_upstream_error_frame_carries_type_and_error() {
        let first = format!(
            "data: {}\n\n",
            json!({"choices": [{"delta": {"content": "Hi"}, "finish_reason": null}]})
        );
        let base = spawn_broken_sse_upstream(first).await;
        let (status, body, recs) = post_full(
            service(OpenaiApi::OpenaiCompletions),
            &base,
            "/chat/completions",
            json!({"model": "x", "messages": [{"role": "user", "content": "hi"}],
                   "stream": true}),
        )
        .await;
        assert_eq!(status, 200);
        let text = String::from_utf8_lossy(&body).to_string();
        let events = parse_sse(&text);
        let err = events
            .iter()
            .find(|(t, _)| t == "error")
            .unwrap_or_else(|| panic!("必须收到流内错误帧: {text}"));
        assert_eq!(err.1["type"], "error");
        assert_eq!(err.1["error"]["type"], "api_error");
        let msg = err.1["error"]["message"].as_str().unwrap_or_default();
        assert!(msg.contains("upstream read failed"), "{text}");
        // 三路收尾都要留记录：读错误同样不能静默
        assert_eq!(recs.len(), 1, "{recs:?}");
        assert!(recs[0].2.is_some(), "{recs:?}");
    }
}
