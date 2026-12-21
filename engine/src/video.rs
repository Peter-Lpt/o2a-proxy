//! 视频生成入口（OpenAI Videos 兼容协议：`/v1/videos` 系列）。
//!
//! 上游两种：
//! - `openai-videos`（或未显式声明时的缺省上游）：OpenAI Videos 兼容协议整包透传
//! - `dashscope-videos`：按百炼 DashScope 异步视频生成协议创建任务、查询任务，
//!   并把任务状态/视频地址转回 OpenAI Video 对象。
//!
//! 统一入口下单条视频任务没有 `model` 可用来路由后续 GET，因此入口会给返回的
//! `video.id` 加上 `<成员服务 id>__o2a__` 前缀，并在入口的 GET 分支拆前缀找回成员。

use std::sync::Arc;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use axum::http::{header, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use o2a_config::{OpenaiApi, Service, UpstreamApi};
use serde_json::{json, Map, Value};

use crate::forward::{forward_with_retry, ErrorShape, Forward, Forwarded};
use crate::handlers::{json_response, openai_error_response};
use crate::proxy::{stats_meta, upstream_headers};
use crate::state::ServiceState;
use crate::upstream::{clip, read_body_timed};

/// 入口给 video.id 加的服务归属前缀分隔符。
pub const ENTRY_ID_SEP: &str = "__o2a__";

/// 视频端点族（`/videos` / `/videos/...`）。
pub fn is_video_path(path: &str) -> bool {
    let p = path.trim_end_matches('/').to_ascii_lowercase();
    p.ends_with("/videos") || p.contains("/videos/")
}

/// OpenAI Videos 的创建端点（`POST .../videos`）。
pub fn is_video_create_path(path: &str) -> bool {
    path.trim_end_matches('/')
        .to_ascii_lowercase()
        .ends_with("/videos")
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VideoGetParts {
    pub id: String,
    pub content: bool,
}

/// 解析 `.../videos/{id}` 或 `.../videos/{id}/content`。不认识的子路径返回 None。
pub fn video_get_parts(path: &str) -> Option<VideoGetParts> {
    let p = path.trim_end_matches('/');
    let lower = p.to_ascii_lowercase();
    let idx = lower.find("/videos/")?;
    let rest = &p[idx + "/videos/".len()..];
    if rest.is_empty() {
        return None;
    }
    let mut segs = rest.split('/');
    let id = segs.next().unwrap_or("");
    let tail = segs.next();
    if segs.next().is_some() || id.is_empty() {
        return None;
    }
    let content = match tail {
        None | Some("") => false,
        Some(t) if t.eq_ignore_ascii_case("content") => true,
        _ => return None,
    };
    Some(VideoGetParts {
        id: id.to_string(),
        content,
    })
}

/// 给 OpenAI 兼容的视频任务 id 附上入口成员归属前缀。
pub fn entry_video_id(service_key: &str, id: &str) -> String {
    format!("{service_key}{ENTRY_ID_SEP}{id}")
}

/// 拆入口返回的 `<service_key>__o2a__<upstream_id>`。
pub fn split_entry_video_id(id: &str) -> Option<(&str, &str)> {
    let (key, rest) = id.split_once(ENTRY_ID_SEP)?;
    if key.is_empty() || rest.is_empty() {
        return None;
    }
    Some((key, rest))
}

fn invalid_request(message: impl Into<String>) -> Response {
    let message = message.into();
    json_response(
        &json!({
            "error": {
                "message": message,
                "type": "invalid_request_error",
                "param": null,
                "code": null,
            }
        }),
        StatusCode::BAD_REQUEST,
    )
}

fn now_unix() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

fn parse_timestamp(v: Option<&Value>) -> Option<i64> {
    let v = v?;
    if let Some(n) = v.as_i64() {
        return Some(n);
    }
    let s = v.as_str()?.trim();
    if s.is_empty() {
        return None;
    }
    if let Ok(dt) = chrono::DateTime::parse_from_rfc3339(s) {
        return Some(dt.timestamp());
    }
    if let Ok(dt) = chrono::NaiveDateTime::parse_from_str(s, "%Y-%m-%d %H:%M:%S%.f") {
        return Some(dt.and_utc().timestamp());
    }
    None
}

fn parse_size(size: &str) -> Option<(u64, u64)> {
    let low = size.trim().to_ascii_lowercase();
    let (w, h) = low.split_once('x')?;
    let w: u64 = w.trim().parse().ok()?;
    let h: u64 = h.trim().parse().ok()?;
    (w > 0 && h > 0).then_some((w, h))
}

fn ratio_label(w: u64, h: u64) -> &'static str {
    let r = w as f64 / h as f64;
    if (r - 1.0).abs() < 0.02 {
        "1:1"
    } else if (r - 16.0 / 9.0).abs() < 0.02 {
        "16:9"
    } else if (r - 9.0 / 16.0).abs() < 0.02 {
        "9:16"
    } else if (r - 4.0 / 3.0).abs() < 0.02 {
        "4:3"
    } else if (r - 3.0 / 4.0).abs() < 0.02 {
        "3:4"
    } else if r > 1.0 {
        "16:9"
    } else {
        "9:16"
    }
}

fn resolution_label(w: u64, h: u64) -> &'static str {
    if w.max(h) >= 1700 {
        "1080P"
    } else {
        "720P"
    }
}

fn dashscope_status(raw: &str) -> (&'static str, i64) {
    match raw.trim().to_ascii_uppercase().as_str() {
        "PENDING" => ("queued", 0),
        "RUNNING" => ("in_progress", 50),
        "SUCCEEDED" | "SUCCESS" => ("completed", 100),
        "FAILED" | "CANCELED" | "CANCELLED" | "UNKNOWN" => ("failed", 100),
        _ => ("in_progress", 50),
    }
}

/// OpenAI Videos 请求 → DashScope 原生视频生成请求。
/// 通用映射 prompt / input_reference.image_url / seconds→duration / size→ratio+resolution；
/// 也允许通过 `input` / `parameters` 直通型号特有字段（不覆盖上面已推出的字段）。
pub fn build_dashscope_request(payload: &Value, model: &str) -> Result<Value, String> {
    let obj = payload
        .as_object()
        .ok_or_else(|| "request body must be a JSON object".to_string())?;
    let prompt = obj
        .get("prompt")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "prompt is required and must be a non-empty string".to_string())?;

    let mut input = Map::new();
    input.insert("prompt".into(), json!(prompt));
    if let Some(np) = obj.get("negative_prompt").and_then(Value::as_str) {
        input.insert("negative_prompt".into(), json!(np));
    }
    if let Some(reference) = obj.get("input_reference").filter(|v| !v.is_null()) {
        let map = reference.as_object().ok_or_else(|| {
            "input_reference must be an object with image_url or file_id".to_string()
        })?;
        if let Some(image_url) = map.get("image_url").and_then(Value::as_str) {
            if image_url.trim().is_empty() {
                return Err("input_reference.image_url must not be empty".to_string());
            }
            input.insert("image_url".into(), json!(image_url));
        } else if map.contains_key("file_id") {
            return Err(
                "input_reference.file_id is not supported by dashscope-videos; use input_reference.image_url (URL or data URL)"
                    .to_string(),
            );
        } else {
            return Err(
                "input_reference must contain image_url (file_id is not supported)".to_string(),
            );
        }
    }
    if let Some(extra) = obj.get("input").and_then(Value::as_object) {
        for (k, v) in extra {
            if k != "prompt" {
                input.entry(k.clone()).or_insert_with(|| v.clone());
            }
        }
    }

    let mut params = Map::new();
    if let Some(p) = obj.get("parameters").and_then(Value::as_object) {
        for (k, v) in p {
            params.insert(k.clone(), v.clone());
        }
    }
    if let Some(secs) = obj.get("seconds").filter(|v| !v.is_null()) {
        let secs_i = match secs {
            Value::String(s) => s
                .trim()
                .parse::<i64>()
                .map_err(|_| "seconds must be an integer duration (e.g. \"4\")".to_string())?,
            Value::Number(n) => n
                .as_i64()
                .ok_or_else(|| "seconds must be an integer duration (e.g. \"4\")".to_string())?,
            _ => return Err("seconds must be an integer duration (e.g. \"4\")".to_string()),
        };
        params
            .entry("duration".to_string())
            .or_insert_with(|| json!(secs_i));
    }
    if let Some(size) = obj
        .get("size")
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
    {
        if !params.contains_key("resolution") || !params.contains_key("ratio") {
            let (w, h) = parse_size(size).ok_or_else(|| {
                format!("invalid size '{size}': expected WIDTHxHEIGHT (e.g. 1280x720)")
            })?;
            params
                .entry("ratio".to_string())
                .or_insert_with(|| json!(ratio_label(w, h)));
            params
                .entry("resolution".to_string())
                .or_insert_with(|| json!(resolution_label(w, h)));
        }
    }
    for k in ["seed", "watermark", "prompt_extend"] {
        if let Some(v) = obj.get(k) {
            params.entry(k.to_string()).or_insert_with(|| v.clone());
        }
    }

    let mut root = Map::new();
    root.insert("model".into(), json!(model));
    root.insert("input".into(), Value::Object(input));
    if !params.is_empty() {
        root.insert("parameters".into(), Value::Object(params));
    }
    Ok(Value::Object(root))
}

/// 把 DashScope 的异步任务响应（创建 / 查询同一形状）转成 OpenAI Video 对象。
pub fn convert_dashscope_task(
    response: &Value,
    model: &str,
    fallback_size: Option<&str>,
    fallback_seconds: Option<&str>,
    prefix_service: Option<&str>,
) -> Result<Value, String> {
    let out = response
        .get("output")
        .and_then(Value::as_object)
        .ok_or_else(|| "DashScope video response missing output".to_string())?;
    let task_id = out
        .get("task_id")
        .and_then(Value::as_str)
        .or_else(|| response.get("task_id").and_then(Value::as_str))
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "DashScope video response missing task_id".to_string())?;
    let raw_status = out
        .get("task_status")
        .and_then(Value::as_str)
        .unwrap_or("PENDING");
    let (status, progress) = dashscope_status(raw_status);

    let id = match prefix_service {
        Some(p) => entry_video_id(p, task_id),
        None => task_id.to_string(),
    };
    let created = parse_timestamp(out.get("submit_time")).unwrap_or_else(now_unix);
    let completed = parse_timestamp(out.get("end_time"));
    let seconds = fallback_seconds
        .map(str::to_string)
        .or_else(|| {
            out.get("duration")
                .and_then(Value::as_i64)
                .map(|n| n.to_string())
        })
        .or_else(|| {
            response
                .pointer("/usage/duration")
                .and_then(Value::as_i64)
                .map(|n| n.to_string())
        });
    let size = fallback_size
        .map(str::to_string)
        .or_else(|| out.get("size").and_then(Value::as_str).map(str::to_string));

    let mut v = Map::new();
    v.insert("id".into(), json!(id));
    v.insert("object".into(), json!("video"));
    v.insert("model".into(), json!(model));
    v.insert("status".into(), json!(status));
    v.insert("progress".into(), json!(progress));
    v.insert("created_at".into(), json!(created));
    v.insert(
        "completed_at".into(),
        completed.map(|n| json!(n)).unwrap_or(Value::Null),
    );
    let expires = parse_timestamp(out.get("expires_at"));
    v.insert(
        "expires_at".into(),
        expires.map(|n| json!(n)).unwrap_or(Value::Null),
    );
    if let Some(s) = size {
        v.insert("size".into(), json!(s));
    }
    if let Some(s) = seconds {
        v.insert("seconds".into(), json!(s));
    }
    v.insert("quality".into(), json!("standard"));

    if status == "failed" {
        let code = out
            .get("code")
            .and_then(Value::as_str)
            .unwrap_or("video_generation_failed");
        let message = out
            .get("message")
            .and_then(Value::as_str)
            .unwrap_or("video generation failed");
        v.insert("error".into(), json!({"code": code, "message": message}));
    }
    if let Some(url) = out.get("video_url").and_then(Value::as_str) {
        if !url.is_empty() {
            // 额外透出结果地址：有些客户端不取 /content，直接读 video_url 更省一步。
            v.insert("video_url".into(), json!(url));
        }
    }
    Ok(Value::Object(v))
}

/// 请求 model 的缺口补齐与 override_model 覆盖（与 image 同口径）。
fn resolve_model(svc: &Service, payload: &mut Value) -> Result<String, String> {
    let given = payload
        .get("model")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    if svc.override_model && !svc.model.is_empty() {
        if given != svc.model {
            if let Some(obj) = payload.as_object_mut() {
                obj.insert("model".into(), json!(svc.model));
            }
        }
        return Ok(svc.model.clone());
    }
    if !given.trim().is_empty() {
        return Ok(given);
    }
    if !svc.model.is_empty() {
        if let Some(obj) = payload.as_object_mut() {
            obj.insert("model".into(), json!(svc.model));
        }
        return Ok(svc.model.clone());
    }
    Err("model is required".to_string())
}

fn seconds_string(payload: &Value) -> Option<String> {
    match payload.get("seconds") {
        Some(Value::String(s)) => Some(s.clone()),
        Some(Value::Number(n)) => Some(n.to_string()),
        _ => None,
    }
}

/// DashScope 任务查询地址：`{origin}/api/v1/tasks/{task_id}`。
fn dashscope_task_url(video_api: &str, task_id: &str) -> Option<String> {
    let mut u = reqwest::Url::parse(video_api).ok()?;
    u.set_path(&format!("/api/v1/tasks/{task_id}"));
    u.set_query(None);
    Some(u.to_string())
}

fn build_task_url(base: &str, id: &str, content: bool) -> String {
    let b = base.trim_end_matches('/');
    if content {
        format!("{b}/{id}/content")
    } else {
        format!("{b}/{id}")
    }
}

/// 视频生成请求主流程（POST .../videos）。
pub async fn handle_create(
    st: Arc<ServiceState>,
    svc: &Service,
    payload: Value,
    req_start: Instant,
) -> Response {
    if !payload.is_object() {
        return invalid_request("request body must be a JSON object");
    }
    let dashscope = match svc.upstream_api {
        UpstreamApi::DashscopeVideos => true,
        UpstreamApi::OpenaiVideos | UpstreamApi::OpenaiCompletions => false,
        _ => {
            return invalid_request(
                "upstream_api 不支持视频生成；请改用 openai-videos 或 dashscope-videos",
            )
        }
    };

    let target = o2a_config::normalize_video_url(&svc.account.video_url, &svc.account.openai_url);
    if target.is_empty() {
        return invalid_request(
            "该账号没有视频端点：请为账号配置 video_url（或配置 openai_url 以推导 /videos）",
        );
    }

    let mut payload = payload;
    let model = match resolve_model(svc, &mut payload) {
        Ok(m) => m,
        Err(msg) => return invalid_request(msg),
    };
    if payload
        .get("prompt")
        .and_then(Value::as_str)
        .map(|s| s.trim().is_empty())
        .unwrap_or(true)
    {
        return invalid_request("prompt is required and must be a non-empty string");
    }
    if payload.get("stream").and_then(Value::as_bool) == Some(true) {
        return invalid_request("stream is not supported by /v1/videos");
    }

    let req_size = payload
        .get("size")
        .and_then(Value::as_str)
        .map(str::to_string);
    let req_seconds = seconds_string(&payload);

    let body = if dashscope {
        match build_dashscope_request(&payload, &model) {
            Ok(v) => serde_json::to_vec(&v).unwrap_or_default(),
            Err(msg) => return invalid_request(msg),
        }
    } else {
        serde_json::to_vec(&payload).unwrap_or_default()
    };

    tracing::info!(
        "[REQ][videos] model={model} upstream={} has_reference={} seconds={:?} bytes={} elapsed={:.3}s",
        if dashscope { "dashscope-videos" } else { "openai-videos" },
        payload.get("input_reference").is_some_and(|v| !v.is_null()),
        req_seconds,
        body.len(),
        req_start.elapsed().as_secs_f64(),
    );

    let rebuild = || {
        let rb = st
            .client
            .post(&target)
            .headers(upstream_headers(svc))
            .body(body.clone());
        if dashscope {
            rb.header("X-DashScope-Async", "enable")
        } else {
            rb
        }
    };
    let classify: fn(StatusCode, &str, &str) -> o2a_retry::Retry = if dashscope {
        o2a_retry::qianwen::classify
    } else {
        o2a_retry::classify
    };
    let tag = if dashscope {
        "[videos][dashscope]"
    } else {
        "[videos][openai]"
    };
    let up = match forward_with_retry(
        &st,
        svc,
        Forward {
            tag,
            shape: ErrorShape::Openai,
            classify,
            model: &model,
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

    let raw = match read_body_timed(up).await {
        Ok(b) => b,
        Err(fail) => {
            let msg = fail.message();
            tracing::error!("{tag} {msg}: {}", fail.detail());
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

    if !dashscope {
        let parsed = serde_json::from_slice::<Value>(&raw).ok();
        match parsed {
            Some(v) => {
                if let Some(id) = v.get("id").and_then(Value::as_str) {
                    tracing::info!("[videos][openai] created id={id}");
                }
                st.task_finish(true);
            }
            None => {
                let snippet = String::from_utf8_lossy(&raw);
                tracing::error!(
                    "[videos][openai] upstream returned 200 but response body is not JSON: \
                     model={model} body={}",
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
        }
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

    let data: Value = match serde_json::from_slice(&raw) {
        Ok(v) => v,
        Err(_) => {
            let snippet = String::from_utf8_lossy(&raw);
            tracing::error!(
                "[videos][dashscope] upstream returned 200 but response body is not JSON: \
                 model={model} body={}",
                clip(&snippet, 500)
            );
            st.stats.record(
                svc,
                &model,
                &json!({}),
                Some("upstream returned 200 with non-JSON body"),
                stats_meta(req_start, None, 0),
            );
            return json_response(
                &json!({
                    "error": {
                        "message": "upstream returned 200 with non-JSON body",
                        "type": "upstream_error",
                        "code": null,
                    }
                }),
                StatusCode::BAD_GATEWAY,
            );
        }
    };
    if data.get("output").is_none() {
        let code = data
            .get("code")
            .and_then(Value::as_str)
            .unwrap_or("upstream_error");
        let msg = data
            .get("message")
            .and_then(Value::as_str)
            .unwrap_or("DashScope video generation failed");
        let request_id = data.get("request_id").and_then(Value::as_str).unwrap_or("");
        tracing::error!(
            "[videos][dashscope] upstream error code={code} message={} request_id={request_id}",
            clip(msg, 500)
        );
        st.stats.record(
            svc,
            &model,
            &json!({}),
            Some(&format!("upstream code {code}: {msg}")),
            stats_meta(req_start, None, 0),
        );
        return json_response(
            &json!({
                "error": {
                    "message": msg,
                    "type": "upstream_error",
                    "code": code,
                    "request_id": request_id,
                }
            }),
            StatusCode::BAD_GATEWAY,
        );
    }
    match convert_dashscope_task(
        &data,
        &model,
        req_size.as_deref(),
        req_seconds.as_deref(),
        None,
    ) {
        Ok(converted) => {
            let id = converted.get("id").and_then(Value::as_str).unwrap_or("");
            tracing::info!("[videos][dashscope] task id={id} converted");
            st.task_finish(true);
            json_response(&converted, StatusCode::OK)
        }
        Err(msg) => {
            tracing::error!("[videos][dashscope] invalid response: {msg}");
            st.stats.record(
                svc,
                &model,
                &json!({}),
                Some(&msg),
                stats_meta(req_start, None, 0),
            );
            json_response(
                &json!({"error": {"message": msg, "type": "upstream_error", "code": null}}),
                StatusCode::BAD_GATEWAY,
            )
        }
    }
}

/// 通过 OpenAI 兼容 GET 取原始响应。
async fn openai_get(
    st: &ServiceState,
    svc: &Service,
    url: &str,
    model: &str,
    tag: &str,
    req_start: Instant,
) -> Result<reqwest::Response, Response> {
    let rebuild = || st.client.get(url).headers(upstream_headers(svc));
    match forward_with_retry(
        st,
        svc,
        Forward {
            tag,
            shape: ErrorShape::Openai,
            classify: o2a_retry::classify,
            model,
            req_start,
            extra_log: None,
            rebuild: &rebuild,
        },
    )
    .await
    {
        Forwarded::Upstream(up) => Ok(up),
        Forwarded::Failed(resp) => Err(resp),
    }
}

async fn dashscope_task_json(
    st: &ServiceState,
    svc: &Service,
    url: &str,
    model: &str,
    tag: &str,
    req_start: Instant,
) -> Result<Value, Response> {
    let up = match openai_get(st, svc, url, model, tag, req_start).await {
        Ok(u) => u,
        Err(r) => return Err(r),
    };
    let raw = match read_body_timed(up).await {
        Ok(b) => b,
        Err(fail) => {
            let msg = fail.message();
            tracing::error!("{tag} {msg}: {}", fail.detail());
            st.stats.record(
                svc,
                model,
                &json!({}),
                Some(&msg),
                stats_meta(req_start, None, 0),
            );
            return Err(openai_error_response(
                fail.status(),
                &format!("upstream error: {msg}"),
            ));
        }
    };
    let data: Value = match serde_json::from_slice(&raw) {
        Ok(v) => v,
        Err(_) => {
            let snippet = String::from_utf8_lossy(&raw);
            tracing::error!(
                "{tag} upstream returned 200 but response body is not JSON: body={}",
                clip(&snippet, 500)
            );
            st.stats.record(
                svc,
                model,
                &json!({}),
                Some("upstream returned 200 with non-JSON body"),
                stats_meta(req_start, None, 0),
            );
            return Err(json_response(
                &json!({"error": {"message": "upstream returned 200 with non-JSON body", "type": "upstream_error", "code": null}}),
                StatusCode::BAD_GATEWAY,
            ));
        }
    };
    if data.get("output").is_none() {
        let code = data
            .get("code")
            .and_then(Value::as_str)
            .unwrap_or("upstream_error");
        let msg = data
            .get("message")
            .and_then(Value::as_str)
            .unwrap_or("DashScope video task query failed");
        let request_id = data.get("request_id").and_then(Value::as_str).unwrap_or("");
        tracing::error!(
            "{tag} upstream error code={code} message={} request_id={request_id}",
            clip(msg, 500)
        );
        st.stats.record(
            svc,
            model,
            &json!({}),
            Some(&format!("upstream code {code}: {msg}")),
            stats_meta(req_start, None, 0),
        );
        return Err(json_response(
            &json!({"error": {"message": msg, "type": "upstream_error", "code": code, "request_id": request_id}}),
            StatusCode::BAD_GATEWAY,
        ));
    }
    Ok(data)
}

/// GET `/v1/videos/{id}` 或 `/v1/videos/{id}/content`。
pub async fn handle_get(
    st: Arc<ServiceState>,
    svc: &Service,
    video_id: &str,
    content: bool,
    prefix_service: Option<&str>,
    req_start: Instant,
) -> Response {
    if svc.api != Some(OpenaiApi::OpenaiVideos) {
        return invalid_request(format!(
            "服务 '{}' 未声明视频入口协议，不能接 /v1/videos；请把服务 api 设为 openai-videos",
            svc.name
        ));
    }
    if video_id.trim().is_empty() {
        return invalid_request("video id is required");
    }
    let dashscope = match svc.upstream_api {
        UpstreamApi::DashscopeVideos => true,
        UpstreamApi::OpenaiVideos | UpstreamApi::OpenaiCompletions => false,
        _ => {
            return invalid_request(
                "upstream_api 不支持视频任务查询；请改用 openai-videos 或 dashscope-videos",
            )
        }
    };
    let base = o2a_config::normalize_video_url(&svc.account.video_url, &svc.account.openai_url);
    if base.is_empty() {
        return invalid_request(
            "该账号没有视频端点：请为账号配置 video_url（或配置 openai_url 以推导 /videos）",
        );
    }
    let model = if svc.model.is_empty() {
        ""
    } else {
        svc.model.as_str()
    };
    let tag = if dashscope {
        "[videos][dashscope]"
    } else {
        "[videos][openai]"
    };

    if dashscope {
        let task_url = match dashscope_task_url(&base, video_id) {
            Some(u) => u,
            None => {
                return invalid_request("invalid video_url: cannot derive DashScope task endpoint")
            }
        };
        let data = match dashscope_task_json(&st, svc, &task_url, model, tag, req_start).await {
            Ok(v) => v,
            Err(r) => return r,
        };
        let out = match data.get("output").and_then(Value::as_object) {
            Some(o) => o,
            None => return invalid_request("DashScope video response missing output"),
        };
        if content {
            let status = out.get("task_status").and_then(Value::as_str).unwrap_or("");
            if !status.eq_ignore_ascii_case("SUCCEEDED") {
                return json_response(
                    &json!({
                        "error": {
                            "message": format!("video task is not ready (task_status={status})"),
                            "type": "invalid_request_error",
                            "code": "video_not_ready",
                        }
                    }),
                    StatusCode::CONFLICT,
                );
            }
            let url = match out
                .get("video_url")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
            {
                Some(u) => u,
                None => {
                    return json_response(
                        &json!({"error": {"message": "DashScope video task has no video_url", "type": "upstream_error", "code": null}}),
                        StatusCode::BAD_GATEWAY,
                    )
                }
            };
            let resp = match st.client.get(url).send().await {
                Ok(r) => r,
                Err(e) => {
                    let msg = format!("video download failed: {e}");
                    tracing::error!("{tag} {msg}");
                    st.stats.record(
                        svc,
                        model,
                        &json!({}),
                        Some(&msg),
                        stats_meta(req_start, None, 0),
                    );
                    return openai_error_response(StatusCode::BAD_GATEWAY, &msg);
                }
            };
            if !resp.status().is_success() {
                let status = resp.status();
                return openai_error_response(
                    StatusCode::BAD_GATEWAY,
                    &format!("video download returned HTTP {status}"),
                );
            }
            let ct = resp
                .headers()
                .get(header::CONTENT_TYPE)
                .cloned()
                .unwrap_or_else(|| HeaderValue::from_static("video/mp4"));
            let raw = match read_body_timed(resp).await {
                Ok(b) => b,
                Err(fail) => return openai_error_response(fail.status(), &fail.message()),
            };
            st.task_finish(true);
            return (StatusCode::OK, [(header::CONTENT_TYPE, ct)], raw).into_response();
        }
        match convert_dashscope_task(&data, model, None, None, prefix_service) {
            Ok(v) => {
                st.task_finish(true);
                json_response(&v, StatusCode::OK)
            }
            Err(msg) => json_response(
                &json!({"error": {"message": msg, "type": "upstream_error", "code": null}}),
                StatusCode::BAD_GATEWAY,
            ),
        }
    } else {
        let up = match openai_get(
            &st,
            svc,
            &build_task_url(&base, video_id, content),
            model,
            tag,
            req_start,
        )
        .await
        {
            Ok(u) => u,
            Err(r) => return r,
        };
        let ct = up.headers().get(header::CONTENT_TYPE).cloned();
        let raw = match read_body_timed(up).await {
            Ok(b) => b,
            Err(fail) => return openai_error_response(fail.status(), &fail.message()),
        };
        if content {
            let ct = ct.unwrap_or_else(|| HeaderValue::from_static("application/octet-stream"));
            st.task_finish(true);
            return (StatusCode::OK, [(header::CONTENT_TYPE, ct)], raw).into_response();
        }
        let mut v: Value = match serde_json::from_slice(&raw) {
            Ok(v) => v,
            Err(_) => {
                let snippet = String::from_utf8_lossy(&raw);
                tracing::error!(
                    "[videos][openai] retrieve returned non-JSON body: {}",
                    clip(&snippet, 500)
                );
                return openai_error_response(
                    StatusCode::BAD_GATEWAY,
                    "upstream returned 200 with non-JSON body",
                );
            }
        };
        if let Some(p) = prefix_service {
            if let Some(id) = v.get("id").and_then(Value::as_str).map(str::to_string) {
                if !id.contains(ENTRY_ID_SEP) {
                    v["id"] = json!(entry_video_id(p, &id));
                }
            }
        }
        st.task_finish(true);
        json_response(&v, StatusCode::OK)
    }
}

/// 入口创建视频成功响应：给 `id` 补成员归属前缀，后续入口 GET 才能找回成员。
pub async fn prefix_video_response(resp: Response, service_key: &str) -> Response {
    if !resp.status().is_success() {
        return resp;
    }
    let status = resp.status();
    let bytes = match axum::body::to_bytes(resp.into_body(), crate::state::MAX_BODY_SIZE).await {
        Ok(b) => b,
        Err(_) => {
            return openai_error_response(
                StatusCode::BAD_GATEWAY,
                "failed to read upstream response",
            )
        }
    };
    let mut v: Value = match serde_json::from_slice(&bytes) {
        Ok(v) => v,
        Err(_) => {
            return openai_error_response(
                StatusCode::BAD_GATEWAY,
                "upstream returned non-JSON video response",
            )
        }
    };
    if let Some(id) = v.get("id").and_then(Value::as_str).map(str::to_string) {
        if !id.contains(ENTRY_ID_SEP) {
            v["id"] = json!(entry_video_id(service_key, &id));
        }
    }
    json_response(&v, status)
}
