//! 图片生成入口（OpenAI Images 兼容协议，`POST /v1/images/generations`，同步非流式）。
//!
//! 上游两种：
//! - `openai-images`（缺省）：OpenAI Images 兼容协议整包透传（OpenAI / 百炼 compatible-mode 等）
//! - `dashscope-images`：转成阿里云百炼 DashScope 原生 `multimodal-generation` 协议，并把
//!   响应转回 OpenAI Images 形状（`url` / `b64_json`）。

use std::sync::Arc;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use axum::http::{header, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use o2a_config::{Service, UpstreamApi};
use serde_json::{json, Map, Value};

use crate::forward::{forward_with_retry, ErrorShape, Forward, Forwarded};
use crate::handlers::{json_response, openai_error_response};
use crate::proxy::{stats_meta, upstream_headers};
use crate::state::ServiceState;
use crate::upstream::{clip, read_body_timed};

/// 仅接受 OpenAI Images 的生成端点（带不带尾斜杠均可）。
pub fn is_images_path(path: &str) -> bool {
    path.trim_end_matches('/')
        .to_ascii_lowercase()
        .ends_with("/images/generations")
}

/// 图片端点族（`/images/...`）：用于对 edits / variations 等未支持端点给出明确提示。
pub fn is_image_family_path(path: &str) -> bool {
    let p = path.trim_end_matches('/').to_ascii_lowercase();
    p.contains("/images/") || p.ends_with("/images")
}

/// 参数错误用 OpenAI 的 `invalid_request_error` 形状（带 param/code 空字段，对齐官方 API）。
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

/// OpenAI Images 的 `image`：单张 = 字符串，多张 = 字符串数组（URL 或 data URL）。
fn payload_images(payload: &Value) -> Result<Vec<String>, String> {
    match payload.get("image") {
        None | Some(Value::Null) => Ok(Vec::new()),
        Some(Value::String(s)) if !s.trim().is_empty() => Ok(vec![s.clone()]),
        Some(Value::Array(arr)) => {
            if arr.is_empty() {
                return Err("image must not be an empty array".to_string());
            }
            arr.iter()
                .map(|v| match v {
                    Value::String(s) if !s.trim().is_empty() => Ok(s.clone()),
                    _ => {
                        Err("image array entries must be non-empty URL/base64 strings".to_string())
                    }
                })
                .collect()
        }
        Some(_) => Err("image must be a URL/base64 string or an array of strings".to_string()),
    }
}

/// 只把 DashScope 原生支持的字段搬进 `parameters`；未识别的 OpenAI 字段静默不转发。
fn dashscope_parameters(payload: &Value) -> Result<Map<String, Value>, String> {
    const PARAMS: [&str; 8] = [
        "response_format",
        "n",
        "negative_prompt",
        "seed",
        "prompt_extend",
        "prompt_extend_mode",
        "enable_thinking",
        "watermark",
    ];
    let mut parameters = Map::new();
    for key in PARAMS {
        if let Some(v) = payload.get(key).filter(|v| !v.is_null()) {
            parameters.insert(key.into(), v.clone());
        }
    }
    if let Some(size) = payload.get("size").filter(|v| !v.is_null()) {
        let Some(s) = size.as_str() else {
            return Err("size must be a string like \"1024x1024\"".to_string());
        };
        // OpenAI 用字母 x，DashScope 原生用星号
        parameters.insert("size".into(), Value::String(s.replace(['x', 'X'], "*")));
    }
    Ok(parameters)
}

/// OpenAI Images 请求 → DashScope 原生 multimodal-generation 请求。
pub fn build_dashscope_request(payload: &Value, model: &str) -> Result<Value, String> {
    let prompt = payload
        .get("prompt")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let images = payload_images(payload)?;
    let mut content: Vec<Value> = images
        .into_iter()
        .map(|img| json!({ "image": img }))
        .collect();
    content.push(json!({ "text": prompt }));

    let mut root = Map::new();
    root.insert("model".into(), json!(model));
    root.insert(
        "input".into(),
        json!({ "messages": [{ "role": "user", "content": content }] }),
    );
    let parameters = dashscope_parameters(payload)?;
    if !parameters.is_empty() {
        root.insert("parameters".into(), Value::Object(parameters));
    }
    Ok(Value::Object(root))
}

/// DashScope 原生成功响应 → OpenAI Images 响应。
///
/// DashScope 的 `b64_json` 返回带 `data:image/...;base64,` 前缀的 Data URL，
/// OpenAI Images 的 `data[].b64_json` 不带前缀，这里按请求的 response_format 去掉。
pub fn convert_dashscope_response(
    response: &Value,
    requested_format: Option<&str>,
) -> Result<Value, String> {
    let mut data: Vec<Value> = Vec::new();
    let choices = response
        .pointer("/output/choices")
        .and_then(Value::as_array)
        .ok_or_else(|| "upstream response is missing output.choices".to_string())?;
    for choice in choices {
        let Some(content) = choice.pointer("/message/content").and_then(Value::as_array) else {
            continue;
        };
        for item in content {
            let Some(image) = item.get("image").and_then(Value::as_str) else {
                continue;
            };
            if requested_format == Some("b64_json") {
                let b64 = image.split_once(',').map(|(_, b)| b).unwrap_or(image);
                data.push(json!({ "b64_json": b64 }));
            } else {
                data.push(json!({ "url": image }));
            }
        }
    }
    if data.is_empty() {
        return Err("upstream response has no generated image".to_string());
    }
    let created = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let mut out = Map::new();
    out.insert("created".into(), json!(created));
    out.insert("data".into(), Value::Array(data));
    if let Some(usage) = response.get("usage").filter(|u| u.is_object()) {
        out.insert("usage".into(), usage.clone());
    }
    Ok(Value::Object(out))
}

/// 图片生成请求主流程（在 `dispatch_request_as` 已做过鉴权、白名单/别名改写后调用）。
pub async fn handle(
    st: Arc<ServiceState>,
    svc: &Service,
    payload: Value,
    req_start: Instant,
) -> Response {
    let dashscope = match svc.upstream_api {
        UpstreamApi::DashscopeImages => true,
        UpstreamApi::OpenaiResponses => {
            return invalid_request(
                "upstream_api=openai-responses 不支持图片生成；请改用 openai-images 或 dashscope-images",
            )
        }
        _ => false,
    };

    let target = o2a_config::normalize_image_url(&svc.account.image_url, &svc.account.openai_url);
    if target.is_empty() {
        return invalid_request(
            "该账号没有图片端点：请为账号配置 image_url（或配置 openai_url 以推导 /images/generations）",
        );
    }

    let mut payload = payload;
    if !payload.is_object() {
        return invalid_request("request body must be a JSON object");
    }

    // model 缺口/覆盖：与 codex passthrough 同口径（override_model 优先，其次请求值，再退服务主模型）
    let given_model = payload
        .get("model")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let model = if svc.override_model && !svc.model.is_empty() {
        if given_model != svc.model {
            if let Some(obj) = payload.as_object_mut() {
                obj.insert("model".into(), json!(svc.model));
            }
        }
        svc.model.clone()
    } else if !given_model.trim().is_empty() {
        given_model
    } else if !svc.model.is_empty() {
        if let Some(obj) = payload.as_object_mut() {
            obj.insert("model".into(), json!(svc.model));
        }
        svc.model.clone()
    } else {
        return invalid_request("model is required");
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
        return invalid_request("stream is not supported by /v1/images/generations");
    }

    let requested_format = payload
        .get("response_format")
        .and_then(Value::as_str)
        .map(str::to_string);
    let body = if dashscope {
        match build_dashscope_request(&payload, &model) {
            Ok(v) => serde_json::to_vec(&v).unwrap_or_default(),
            Err(msg) => return invalid_request(msg),
        }
    } else {
        serde_json::to_vec(&payload).unwrap_or_default()
    };

    tracing::info!(
        "[REQ][images] model={model} upstream={} has_image={} n={} bytes={} elapsed={:.3}s",
        if dashscope {
            "dashscope-images"
        } else {
            "openai-images"
        },
        payload.get("image").is_some_and(|v| !v.is_null()),
        payload.get("n").and_then(|v| v.as_i64()).unwrap_or(1),
        body.len(),
        req_start.elapsed().as_secs_f64(),
    );

    // 请求重放必须重建 RequestBuilder（不是 Clone）
    let rebuild = || {
        st.client
            .post(&target)
            .headers(upstream_headers(svc))
            .body(body.clone())
    };
    let classify: fn(StatusCode, &str, &str) -> o2a_retry::Retry = if dashscope {
        o2a_retry::qianwen::classify
    } else {
        o2a_retry::classify
    };
    let tag = if dashscope {
        "[images][dashscope]"
    } else {
        "[images][openai]"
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
        // OpenAI Images 透传：上游字节原样返回；解析仅用于日志/统计。
        let parsed = serde_json::from_slice::<Value>(&raw).ok();
        match parsed {
            Some(v) => {
                if let Some(usage) = v.get("usage") {
                    tracing::info!(
                        "[images][openai] completed usage={}",
                        clip(&usage.to_string(), 300)
                    );
                } else {
                    tracing::info!("[images][openai] completed bytes={}", raw.len());
                }
                st.task_finish(true);
            }
            None => {
                let snippet = String::from_utf8_lossy(&raw);
                tracing::error!(
                    "[images][openai] upstream returned 200 but response body is not JSON: \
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

    // DashScope 原生：成功响应转回 OpenAI Images 形状；HTTP 200 携带 code 的失败也如实转错。
    let data: Value = match serde_json::from_slice(&raw) {
        Ok(v) => v,
        Err(_) => {
            let snippet = String::from_utf8_lossy(&raw);
            tracing::error!(
                "[images][dashscope] upstream returned 200 but response body is not JSON: \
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
            .unwrap_or("DashScope image generation failed");
        let request_id = data.get("request_id").and_then(Value::as_str).unwrap_or("");
        tracing::error!(
            "[images][dashscope] upstream error code={code} message={} request_id={request_id}",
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
    match convert_dashscope_response(&data, requested_format.as_deref()) {
        Ok(converted) => {
            tracing::info!(
                "[images][dashscope] completed images={}",
                converted
                    .get("data")
                    .and_then(|v| v.as_array())
                    .map(|a| a.len())
                    .unwrap_or(0)
            );
            st.task_finish(true);
            json_response(&converted, StatusCode::OK)
        }
        Err(msg) => {
            tracing::error!("[images][dashscope] {msg}");
            st.stats.record(
                svc,
                &model,
                &json!({}),
                Some(&msg),
                stats_meta(req_start, None, 0),
            );
            json_response(
                &json!({
                    "error": {
                        "message": msg,
                        "type": "upstream_error",
                        "code": null,
                    }
                }),
                StatusCode::BAD_GATEWAY,
            )
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn path_detection() {
        assert!(is_images_path("/v1/images/generations"));
        assert!(is_images_path("/v1/images/generations/"));
        assert!(is_images_path("/openai/v1/images/generations"));
        assert!(!is_images_path("/v1/images/edits"));
        assert!(!is_images_path("/v1/images"));
        assert!(is_image_family_path("/v1/images/edits"));
        assert!(is_image_family_path("/v1/images/variations"));
        assert!(!is_image_family_path("/v1/messages"));
    }

    #[test]
    fn dashscope_request_text_to_image() {
        let req = build_dashscope_request(
            &json!({
                "model": "qwen-image-3.0",
                "prompt": "一只猫",
                "prompt_extend": true,
                "n": 2,
                "size": "1024x1024",
                "response_format": "b64_json",
                "watermark": false,
                "quality": "high"
            }),
            "qwen-image-3.0",
        )
        .unwrap();
        assert_eq!(req["model"], "qwen-image-3.0");
        assert_eq!(
            req["input"]["messages"][0]["content"],
            json!([{ "text": "一只猫" }])
        );
        assert_eq!(req["input"]["messages"][0]["role"], "user");
        assert_eq!(req["parameters"]["prompt_extend"], true);
        assert_eq!(req["parameters"]["n"], 2);
        assert_eq!(req["parameters"]["size"], "1024*1024");
        assert_eq!(req["parameters"]["response_format"], "b64_json");
        assert_eq!(req["parameters"]["watermark"], false);
        assert!(req["parameters"].get("quality").is_none());
    }

    #[test]
    fn dashscope_request_with_images() {
        let req = build_dashscope_request(
            &json!({
                "model": "qwen-image-3.0",
                "prompt": "编辑",
                "image": ["https://a/1.png", "data:image/png;base64,AAAA"]
            }),
            "qwen-image-3.0",
        )
        .unwrap();
        let content = req["input"]["messages"][0]["content"].as_array().unwrap();
        assert_eq!(content.len(), 3);
        assert_eq!(content[0], json!({ "image": "https://a/1.png" }));
        assert_eq!(content[1], json!({ "image": "data:image/png;base64,AAAA" }));
        assert_eq!(content[2], json!({ "text": "编辑" }));
        assert!(req.get("parameters").is_none());
    }

    #[test]
    fn dashscope_request_rejects_bad_image() {
        assert!(build_dashscope_request(&json!({"prompt": "x", "image": []}), "m").is_err());
        assert!(build_dashscope_request(&json!({"prompt": "x", "image": 123}), "m").is_err());
    }

    #[test]
    fn dashscope_response_url() {
        let resp = json!({
            "output": {
                "choices": [{
                    "finish_reason": "stop",
                    "message": {
                        "role": "assistant",
                        "content": [{ "image": "https://a/1.png" }, { "image": "https://a/2.png" }]
                    }
                }]
            },
            "request_id": "req-1",
            "usage": { "output_image_count": 2 }
        });
        let out = convert_dashscope_response(&resp, Some("url")).unwrap();
        assert_eq!(out["data"][0]["url"], "https://a/1.png");
        assert_eq!(out["data"][1]["url"], "https://a/2.png");
        assert_eq!(out["usage"]["output_image_count"], 2);
        assert!(out["created"].as_u64().is_some());
    }

    #[test]
    fn dashscope_response_b64() {
        let resp = json!({
            "output": { "choices": [{
                "message": { "content": [{ "image": "data:image/png;base64,QUJD" }] }
            }] }
        });
        let out = convert_dashscope_response(&resp, Some("b64_json")).unwrap();
        assert_eq!(out["data"][0]["b64_json"], "QUJD");
        assert!(out["data"][0].get("url").is_none());
    }

    #[test]
    fn dashscope_response_empty_is_error() {
        assert!(convert_dashscope_response(&json!({}), None).is_err());
        assert!(convert_dashscope_response(&json!({"output": {"choices": []}}), None).is_err());
    }
}
