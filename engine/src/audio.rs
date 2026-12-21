//! 音频入口：OpenAI Audio 兼容协议（`/v1/audio/speech`、`/v1/audio/transcriptions`、
//! `/v1/audio/translations`）。
//!
//! 上游两种：
//! - `openai-audio`（或未显式声明时的缺省上游）：按 OpenAI Audio 协议透传（speech JSON、
//!   transcriptions / translations multipart 原样转发）
//! - `dashscope-audio`：语音合成转百炼 TTS，语音识别转百炼 ASR（multimodal-generation），
//!   并把返回结果转回 OpenAI Audio 形状。
//!
//! multipart 不引 axum multipart 特性：transcriptions/translations 只需要读 file/model
//! 等几个表单字段并可能改写 model，按 boundary 手工解析、必要时原样重建即可。

use std::sync::Arc;
use std::time::Instant;

use axum::http::{header, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use base64::engine::general_purpose::{STANDARD, STANDARD_NO_PAD};
use base64::Engine as _;
use o2a_config::{Service, UpstreamApi};
use serde_json::{json, Map, Value};

use crate::forward::{forward_with_retry, ErrorShape, Forward, Forwarded};
use crate::handlers::{json_response, openai_error_response};
use crate::proxy::{stats_meta, upstream_headers};
use crate::state::ServiceState;
use crate::upstream::{clip, read_body_timed};

pub fn is_audio_path(path: &str) -> bool {
    let p = path.trim_end_matches('/').to_ascii_lowercase();
    p.contains("/audio/") || p.ends_with("/audio")
}

pub fn is_audio_speech_path(path: &str) -> bool {
    path.trim_end_matches('/')
        .to_ascii_lowercase()
        .ends_with("/audio/speech")
}

pub fn is_audio_transcription_path(path: &str) -> bool {
    path.trim_end_matches('/')
        .to_ascii_lowercase()
        .ends_with("/audio/transcriptions")
}

pub fn is_audio_translation_path(path: &str) -> bool {
    path.trim_end_matches('/')
        .to_ascii_lowercase()
        .ends_with("/audio/translations")
}

pub fn is_audio_multipart_path(path: &str) -> bool {
    is_audio_transcription_path(path) || is_audio_translation_path(path)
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

fn with_query(url: &str, query: Option<&str>) -> String {
    match query.map(str::trim).filter(|q| !q.is_empty()) {
        None => url.to_string(),
        Some(q) => {
            if url.contains('?') {
                format!("{url}&{q}")
            } else {
                format!("{url}?{q}")
            }
        }
    }
}

fn content_type_for_format(fmt: &str) -> &'static str {
    match fmt.trim().to_ascii_lowercase().as_str() {
        "mp3" => "audio/mpeg",
        "wav" => "audio/wav",
        "opus" => "audio/ogg",
        "aac" => "audio/aac",
        "flac" => "audio/flac",
        "pcm" => "audio/pcm",
        _ => "application/octet-stream",
    }
}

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

/// OpenAI `/v1/audio/speech` 请求 → DashScope TTS 请求。
/// 兼容 SpeechSynthesizer（Qwen-Audio-TTS/CosyVoice）与 multimodal-generation（Qwen-TTS）
/// 共同使用的 `{model, input:{text, voice, ...}}` 形状；格式字段 `response_format` 映射为
/// `format`，`instructions` 映射为 `instruction`，`speed` 映射为 `rate`。
pub fn build_dashscope_speech_request(payload: &Value, model: &str) -> Result<Value, String> {
    let obj = payload
        .as_object()
        .ok_or_else(|| "request body must be a JSON object".to_string())?;
    let text = obj
        .get("input")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "input is required and must be a non-empty string".to_string())?;
    let voice = obj
        .get("voice")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "voice is required and must be a non-empty string".to_string())?;

    let mut input = Map::new();
    input.insert("text".into(), json!(text));
    input.insert("voice".into(), json!(voice));
    if let Some(fmt) = obj.get("response_format").and_then(Value::as_str) {
        if !fmt.trim().is_empty() {
            input.insert("format".into(), json!(fmt));
        }
    }
    if let Some(ins) = obj.get("instructions").and_then(Value::as_str) {
        if !ins.trim().is_empty() {
            input.insert("instruction".into(), json!(ins));
        }
    }
    if let Some(speed) = obj.get("speed") {
        if !speed.is_null() {
            input.insert("rate".into(), speed.clone());
        }
    }
    // 部分模型特有字段（sample_rate / language_type / seed …）按原样透传到 input。
    for key in [
        "sample_rate",
        "bit_rate",
        "volume",
        "pitch",
        "language",
        "language_type",
        "language_hints",
        "seed",
        "enable_ssml",
    ] {
        if let Some(v) = obj.get(key) {
            if !v.is_null() {
                input.entry(key.to_string()).or_insert_with(|| v.clone());
            }
        }
    }
    if let Some(extra) = obj.get("input_options").and_then(Value::as_object) {
        for (k, v) in extra {
            input.entry(k.clone()).or_insert_with(|| v.clone());
        }
    }

    let mut root = Map::new();
    root.insert("model".into(), json!(model));
    root.insert("input".into(), Value::Object(input));
    if let Some(params) = obj.get("parameters").and_then(Value::as_object) {
        if !params.is_empty() {
            root.insert("parameters".into(), Value::Object(params.clone()));
        }
    }
    Ok(Value::Object(root))
}

fn decode_audio_b64(s: &str) -> Result<Vec<u8>, String> {
    let data = s.split_once(',').map(|(_, b)| b).unwrap_or(s).trim();
    STANDARD
        .decode(data)
        .or_else(|_| STANDARD_NO_PAD.decode(data))
        .map_err(|e| format!("invalid base64 audio data: {e}"))
}

/// `POST /v1/audio/speech` 主流程。
pub async fn handle_speech(
    st: Arc<ServiceState>,
    svc: &Service,
    payload: Value,
    req_start: Instant,
) -> Response {
    if !payload.is_object() {
        return invalid_request("request body must be a JSON object");
    }
    let dashscope = match svc.upstream_api {
        UpstreamApi::DashscopeAudio => true,
        UpstreamApi::OpenaiAudio | UpstreamApi::OpenaiCompletions => false,
        _ => {
            return invalid_request(
                "upstream_api 不支持语音合成；请改用 openai-audio 或 dashscope-audio",
            )
        }
    };
    let target = o2a_config::normalize_speech_url(&svc.account.speech_url, &svc.account.openai_url);
    if target.is_empty() {
        return invalid_request(
            "该账号没有语音合成端点：请为账号配置 speech_url（或配置 openai_url 以推导 /audio/speech）",
        );
    }
    let mut payload = payload;
    let model = match resolve_model(svc, &mut payload) {
        Ok(m) => m,
        Err(msg) => return invalid_request(msg),
    };
    if payload
        .get("input")
        .and_then(Value::as_str)
        .map(|s| s.trim().is_empty())
        .unwrap_or(true)
    {
        return invalid_request("input is required and must be a non-empty string");
    }
    if payload
        .get("voice")
        .and_then(Value::as_str)
        .map(|s| s.trim().is_empty())
        .unwrap_or(true)
    {
        return invalid_request("voice is required and must be a non-empty string");
    }
    let fmt = payload
        .get("response_format")
        .and_then(Value::as_str)
        .unwrap_or("mp3")
        .to_string();
    if dashscope && payload.get("stream_format").and_then(Value::as_str) == Some("sse") {
        return invalid_request("stream_format=sse is not supported by dashscope-audio");
    }

    let body = if dashscope {
        match build_dashscope_speech_request(&payload, &model) {
            Ok(v) => serde_json::to_vec(&v).unwrap_or_default(),
            Err(msg) => return invalid_request(msg),
        }
    } else {
        serde_json::to_vec(&payload).unwrap_or_default()
    };

    tracing::info!(
        "[REQ][audio] speech model={model} upstream={} format={fmt} bytes={} elapsed={:.3}s",
        if dashscope {
            "dashscope-audio"
        } else {
            "openai-audio"
        },
        body.len(),
        req_start.elapsed().as_secs_f64(),
    );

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
        "[audio][dashscope]"
    } else {
        "[audio][openai]"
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
    let upstream_ct = up.headers().get(header::CONTENT_TYPE).cloned();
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
        st.task_finish(true);
        let ct =
            upstream_ct.unwrap_or_else(|| HeaderValue::from_static(content_type_for_format(&fmt)));
        return (StatusCode::OK, [(header::CONTENT_TYPE, ct)], raw).into_response();
    }

    let data: Value = match serde_json::from_slice(&raw) {
        Ok(v) => v,
        Err(_) => {
            let snippet = String::from_utf8_lossy(&raw);
            tracing::error!(
                "[audio][dashscope] upstream returned 200 but response body is not JSON: \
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
                &json!({"error": {"message": "upstream returned 200 with non-JSON body", "type": "upstream_error", "code": null}}),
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
            .unwrap_or("DashScope speech synthesis failed");
        let request_id = data.get("request_id").and_then(Value::as_str).unwrap_or("");
        tracing::error!(
            "[audio][dashscope] upstream error code={code} message={} request_id={request_id}",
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
            &json!({"error": {"message": msg, "type": "upstream_error", "code": code, "request_id": request_id}}),
            StatusCode::BAD_GATEWAY,
        );
    }

    let audio = data
        .pointer("/output/audio")
        .cloned()
        .unwrap_or(Value::Null);
    let mut mime = content_type_for_format(&fmt).to_string();
    let bytes: Vec<u8> = if let Some(b64) = audio
        .get("data")
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
    {
        match decode_audio_b64(b64) {
            Ok(b) => b,
            Err(msg) => {
                tracing::error!("[audio][dashscope] {msg}");
                return json_response(
                    &json!({"error": {"message": msg, "type": "upstream_error", "code": null}}),
                    StatusCode::BAD_GATEWAY,
                );
            }
        }
    } else if let Some(url) = audio
        .get("url")
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
    {
        let resp = match st.client.get(url).send().await {
            Ok(r) => r,
            Err(e) => {
                let msg = format!("audio download failed: {e}");
                tracing::error!("[audio][dashscope] {msg}");
                return openai_error_response(StatusCode::BAD_GATEWAY, &msg);
            }
        };
        if !resp.status().is_success() {
            return openai_error_response(
                StatusCode::BAD_GATEWAY,
                &format!("audio download returned HTTP {}", resp.status()),
            );
        }
        if let Some(ct) = resp
            .headers()
            .get(header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
        {
            if !ct.is_empty() {
                mime = ct.to_string();
            }
        }
        match read_body_timed(resp).await {
            Ok(b) => b.to_vec(),
            Err(fail) => return openai_error_response(fail.status(), &fail.message()),
        }
    } else {
        return json_response(
            &json!({"error": {"message": "DashScope speech response has neither audio.url nor audio.data", "type": "upstream_error", "code": null}}),
            StatusCode::BAD_GATEWAY,
        );
    };

    st.task_finish(true);
    let ct = HeaderValue::from_str(&mime)
        .unwrap_or_else(|_| HeaderValue::from_static("application/octet-stream"));
    (StatusCode::OK, [(header::CONTENT_TYPE, ct)], bytes).into_response()
}

// ---------------------------------------------------------------------------
// multipart 解析 / 改写（transcriptions / translations）
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct MultipartPart {
    pub name: String,
    pub filename: Option<String>,
    pub content_type: Option<String>,
    pub data: Vec<u8>,
}

fn find_subslice(haystack: &[u8], needle: &[u8], from: usize) -> Option<usize> {
    if needle.is_empty() || from > haystack.len() {
        return None;
    }
    haystack[from..]
        .windows(needle.len())
        .position(|w| w == needle)
        .map(|i| i + from)
}

fn find_headers_end(body: &[u8], from: usize) -> Option<(usize, usize)> {
    let rest = &body[from..];
    let a = find_subslice(rest, b"\r\n\r\n", 0).map(|i| (from + i, 4));
    let b = find_subslice(rest, b"\n\n", 0).map(|i| (from + i, 2));
    match (a, b) {
        (Some(x), Some(y)) => Some(if x.0 <= y.0 { x } else { y }),
        (Some(x), None) | (None, Some(x)) => Some(x),
        (None, None) => None,
    }
}

fn boundary_value(content_type: &str) -> Option<String> {
    for seg in content_type.split(';').skip(1) {
        let seg = seg.trim();
        if let Some(eq) = seg.find('=') {
            let k = seg[..eq].trim();
            if k.eq_ignore_ascii_case("boundary") {
                let v = seg[eq + 1..].trim().trim_matches('"');
                if !v.is_empty() {
                    return Some(v.to_string());
                }
            }
        }
    }
    None
}

fn header_value(headers: &str, key: &str) -> Option<String> {
    for line in headers.lines() {
        if let Some((n, v)) = line.split_once(':') {
            if n.trim().eq_ignore_ascii_case(key) {
                return Some(v.trim().to_string());
            }
        }
    }
    None
}

/// 从一组 `Content-Disposition` 参数中取 `name=` / `filename=`（支持带引号写法）。
fn cd_param(cd: &str, key: &str) -> Option<String> {
    let lower = cd.to_ascii_lowercase();
    let key_lower = key.to_ascii_lowercase();
    let mut search = 0;
    while search < lower.len() {
        let i = lower[search..].find(&key_lower)? + search;
        let after = i + key_lower.len();
        let boundary_ok =
            i == 0 || matches!(lower.as_bytes()[i - 1], b' ' | b';' | b'\t' | b'\r' | b'\n');
        if boundary_ok && lower.as_bytes().get(after) == Some(&b'=') {
            let rest = cd[after + 1..].trim_start();
            if let Some(q) = rest.strip_prefix('"') {
                let mut out = String::new();
                let mut escaped = false;
                for ch in q.chars() {
                    if escaped {
                        out.push(ch);
                        escaped = false;
                    } else if ch == '\\' {
                        escaped = true;
                    } else if ch == '"' {
                        break;
                    } else {
                        out.push(ch);
                    }
                }
                return Some(out);
            }
            let end = rest.find(';').unwrap_or(rest.len());
            return Some(rest[..end].trim().to_string());
        }
        search = after;
    }
    None
}

/// 解析 multipart/form-data；返回的 part 保持原始顺序。
pub fn parse_multipart(content_type: &str, body: &[u8]) -> Result<Vec<MultipartPart>, String> {
    let boundary = boundary_value(content_type)
        .ok_or_else(|| "multipart content-type is missing boundary".to_string())?;
    let marker = format!("--{boundary}").into_bytes();
    let mut out = Vec::new();
    let mut pos = find_subslice(body, &marker, 0)
        .ok_or_else(|| "invalid multipart body: missing boundary".to_string())?;

    loop {
        let after = pos + marker.len();
        if body
            .get(after..)
            .map(|r| r.starts_with(b"--"))
            .unwrap_or(false)
        {
            break;
        }
        let mut cursor = after;
        if body
            .get(cursor..)
            .map(|r| r.starts_with(b"\r\n"))
            .unwrap_or(false)
        {
            cursor += 2;
        } else if body
            .get(cursor..)
            .map(|r| r.starts_with(b"\n"))
            .unwrap_or(false)
        {
            cursor += 1;
        } else {
            return Err("invalid multipart body: missing line break after boundary".to_string());
        }
        let (head_end, sep_len) = find_headers_end(body, cursor)
            .ok_or_else(|| "invalid multipart body: missing part header terminator".to_string())?;
        let head = String::from_utf8_lossy(&body[cursor..head_end]).to_string();
        let data_start = head_end + sep_len;
        let next = find_subslice(body, &marker, data_start)
            .ok_or_else(|| "invalid multipart body: missing closing boundary".to_string())?;
        let mut data_end = next;
        if data_end >= 2 && &body[data_end - 2..data_end] == b"\r\n" {
            data_end -= 2;
        } else if data_end >= 1 && body[data_end - 1] == b'\n' {
            data_end -= 1;
        }
        let cd = header_value(&head, "content-disposition").unwrap_or_default();
        let name = cd_param(&cd, "name").unwrap_or_default();
        let filename = cd_param(&cd, "filename").filter(|s| !s.is_empty());
        let ct = header_value(&head, "content-type");
        out.push(MultipartPart {
            name,
            filename,
            content_type: ct,
            data: body[data_start..data_end].to_vec(),
        });
        pos = next;
    }
    Ok(out)
}

fn part_text(parts: &[MultipartPart], name: &str) -> Option<String> {
    parts
        .iter()
        .find(|p| p.name.eq_ignore_ascii_case(name))
        .and_then(|p| String::from_utf8(p.data.clone()).ok())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

/// 取 multipart 里的 model 字段（入口在 JSON 解析前做协议判定用）。
pub fn multipart_model(content_type: &str, body: &[u8]) -> Option<String> {
    let parts = parse_multipart(content_type, body).ok()?;
    part_text(&parts, "model")
}

/// 把 multipart 的 model 字段改写成新值（入口别名映射 / override_model 用）。
/// 找不到 model 字段或 boundary 不合法时返回 None（调用方保留原 body）。
pub fn rewrite_multipart_model(
    content_type: &str,
    body: &[u8],
    new_model: &str,
) -> Option<Vec<u8>> {
    let boundary = boundary_value(content_type)?;
    let mut parts = parse_multipart(content_type, body).ok()?;
    let mut found = false;
    for p in &mut parts {
        if p.name.eq_ignore_ascii_case("model") {
            p.data = new_model.as_bytes().to_vec();
            found = true;
        }
    }
    if !found {
        return None;
    }
    let mut out = Vec::new();
    for p in &parts {
        out.extend_from_slice(format!("--{boundary}\r\n").as_bytes());
        out.extend_from_slice(
            format!("Content-Disposition: form-data; name=\"{}\"", p.name).as_bytes(),
        );
        if let Some(f) = &p.filename {
            out.extend_from_slice(format!("; filename=\"{f}\"").as_bytes());
        }
        out.extend_from_slice(b"\r\n");
        if let Some(ct) = &p.content_type {
            out.extend_from_slice(format!("Content-Type: {ct}\r\n").as_bytes());
        }
        out.extend_from_slice(b"\r\n");
        out.extend_from_slice(&p.data);
        out.extend_from_slice(b"\r\n");
    }
    out.extend_from_slice(format!("--{boundary}--\r\n").as_bytes());
    Some(out)
}

// ---------------------------------------------------------------------------
// ASR：multipart 入站 → DashScope multimodal-generation 或 OpenAI 透传
// ---------------------------------------------------------------------------

fn file_format(filename: &str, content_type: Option<&str>) -> Option<String> {
    if let Some((_, ext)) = filename.rsplit_once('.') {
        let e = ext.trim().to_ascii_lowercase();
        if !e.is_empty() && e.len() <= 8 {
            return Some(e);
        }
    }
    let ct = content_type?.split(';').next()?.trim().to_ascii_lowercase();
    match ct.as_str() {
        "audio/mpeg" | "audio/mp3" => Some("mp3".to_string()),
        "audio/wav" | "audio/x-wav" | "audio/wave" => Some("wav".to_string()),
        "audio/ogg" => Some("ogg".to_string()),
        "audio/webm" => Some("webm".to_string()),
        "audio/mp4" | "audio/m4a" | "audio/x-m4a" => Some("m4a".to_string()),
        "audio/flac" | "audio/x-flac" => Some("flac".to_string()),
        other => other.strip_prefix("audio/").map(|s| s.to_string()),
    }
}

fn asr_text(data: &Value) -> String {
    if let Some(t) = data.pointer("/output/text").and_then(Value::as_str) {
        if !t.is_empty() {
            return t.to_string();
        }
    }
    if let Some(t) = data
        .pointer("/output/sentence/text")
        .and_then(Value::as_str)
    {
        return t.to_string();
    }
    if let Some(arr) = data.pointer("/output/sentences").and_then(Value::as_array) {
        return arr
            .iter()
            .filter_map(|s| s.get("text").and_then(Value::as_str))
            .collect::<String>();
    }
    String::new()
}

fn asr_sentences(data: &Value) -> Vec<&Value> {
    if let Some(arr) = data.pointer("/output/sentences").and_then(Value::as_array) {
        if !arr.is_empty() {
            return arr.iter().collect();
        }
    }
    data.pointer("/output/sentence").into_iter().collect()
}

fn ms_to_secs(v: Option<&Value>) -> Option<f64> {
    v.and_then(Value::as_f64).map(|n| n / 1000.0)
}

fn verbose_json(data: &Value, translation: bool) -> Value {
    let sents = asr_sentences(data);
    let mut segments = Vec::new();
    let mut words = Vec::new();
    let mut last_end: f64 = 0.0;
    for (i, s) in sents.iter().enumerate() {
        let start = ms_to_secs(s.get("begin_time")).unwrap_or(0.0);
        let end = ms_to_secs(s.get("end_time")).unwrap_or(start);
        last_end = last_end.max(end);
        let text = s.get("text").and_then(Value::as_str).unwrap_or("");
        segments.push(json!({
            "id": i,
            "seek": 0,
            "start": start,
            "end": end,
            "text": text,
            "tokens": [],
            "temperature": 0.0,
            "avg_logprob": 0.0,
            "compression_ratio": 0.0,
            "no_speech_prob": 0.0,
        }));
        if let Some(arr) = s.get("words").and_then(Value::as_array) {
            for w in arr {
                let ws = ms_to_secs(w.get("begin_time")).unwrap_or(0.0);
                let we = ms_to_secs(w.get("end_time")).unwrap_or(ws);
                words.push(json!({
                    "word": w.get("text").and_then(Value::as_str).unwrap_or(""),
                    "start": ws,
                    "end": we,
                }));
            }
        }
    }
    let text = asr_text(data);
    if segments.is_empty() && !text.is_empty() {
        segments.push(json!({
            "id": 0, "seek": 0, "start": 0.0, "end": last_end, "text": text,
            "tokens": [], "temperature": 0.0, "avg_logprob": 0.0,
            "compression_ratio": 0.0, "no_speech_prob": 0.0,
        }));
    }
    let duration = data
        .pointer("/usage/duration")
        .and_then(Value::as_f64)
        .unwrap_or(last_end);
    let mut obj = Map::new();
    obj.insert(
        "task".into(),
        json!(if translation {
            "translate"
        } else {
            "transcribe"
        }),
    );
    obj.insert("language".into(), json!("unknown"));
    obj.insert("duration".into(), json!(duration));
    obj.insert("text".into(), json!(text));
    obj.insert("segments".into(), json!(segments));
    obj.insert("words".into(), json!(words));
    if let Some(usage) = data.get("usage").filter(|u| u.is_object()) {
        obj.insert("usage".into(), usage.clone());
    }
    Value::Object(obj)
}

fn format_clock(secs: f64, sep: char) -> String {
    let total = (secs.max(0.0) * 1000.0).round() as u64;
    let h = total / 3_600_000;
    let m = (total % 3_600_000) / 60_000;
    let s = (total % 60_000) / 1000;
    let ms = total % 1000;
    format!("{h:02}:{m:02}:{s:02}{sep}{ms:03}")
}

fn subtitles(data: &Value, vtt: bool) -> String {
    let sents = asr_sentences(data);
    let mut out = String::new();
    if vtt {
        out.push_str("WEBVTT\n\n");
    }
    for (i, s) in sents.iter().enumerate() {
        let start = ms_to_secs(s.get("begin_time")).unwrap_or(0.0);
        let end = ms_to_secs(s.get("end_time")).unwrap_or(start);
        let text = s.get("text").and_then(Value::as_str).unwrap_or("");
        if vtt {
            out.push_str(&format!(
                "{} --> {}\n{}\n\n",
                format_clock(start, '.'),
                format_clock(end, '.'),
                text
            ));
        } else {
            out.push_str(&format!(
                "{}\n{} --> {}\n{}\n\n",
                i + 1,
                format_clock(start, ','),
                format_clock(end, ','),
                text
            ));
        }
    }
    out
}

/// multipart 音频识别主流程（transcriptions / translations）。
pub async fn handle_multipart(
    st: Arc<ServiceState>,
    svc: &Service,
    path: &str,
    query: Option<&str>,
    content_type: &str,
    body: Vec<u8>,
    req_start: Instant,
) -> Response {
    let parts = match parse_multipart(content_type, &body) {
        Ok(p) => p,
        Err(msg) => return invalid_request(msg),
    };
    let file = match parts.iter().find(|p| p.name.eq_ignore_ascii_case("file")) {
        Some(f) => f,
        None => return invalid_request("multipart field 'file' is required"),
    };
    if file.data.is_empty() {
        return invalid_request("file must not be empty");
    }
    let model = part_text(&parts, "model").unwrap_or_default();
    let response_format = part_text(&parts, "response_format")
        .unwrap_or_else(|| "json".to_string())
        .to_ascii_lowercase();
    let prompt = part_text(&parts, "prompt");
    let language = part_text(&parts, "language");
    if part_text(&parts, "stream").as_deref() == Some("true") {
        return invalid_request("stream is not supported for audio transcription");
    }

    let dashscope = match svc.upstream_api {
        UpstreamApi::DashscopeAudio => true,
        UpstreamApi::OpenaiAudio | UpstreamApi::OpenaiCompletions => false,
        _ => {
            return invalid_request(
                "upstream_api 不支持语音识别；请改用 openai-audio 或 dashscope-audio",
            )
        }
    };

    if !dashscope {
        let mut target = o2a_config::normalize_transcription_url(
            &svc.account.transcription_url,
            &svc.account.openai_url,
        );
        if is_audio_translation_path(path) && target.ends_with("/audio/transcriptions") {
            target = format!(
                "{}/audio/translations",
                &target[..target.len() - "/audio/transcriptions".len()]
            );
        }
        if target.is_empty() {
            return invalid_request(
                "该账号没有语音识别端点：请为账号配置 transcription_url（或配置 openai_url 以推导 /audio/transcriptions）",
            );
        }
        let target = with_query(&target, query);
        let mut headers = upstream_headers(svc);
        match HeaderValue::from_str(content_type) {
            Ok(v) => {
                headers.insert(header::CONTENT_TYPE, v);
            }
            Err(_) => return invalid_request("invalid multipart content-type"),
        }
        let body_for_send = body.clone();
        let rebuild = || {
            st.client
                .post(&target)
                .headers(headers.clone())
                .body(body_for_send.clone())
        };
        tracing::info!(
            "[REQ][audio] multipart model={model} upstream=openai-audio path={path} bytes={} elapsed={:.3}s",
            body.len(),
            req_start.elapsed().as_secs_f64(),
        );
        let up = match forward_with_retry(
            &st,
            svc,
            Forward {
                tag: "[audio][openai]",
                shape: ErrorShape::Openai,
                classify: o2a_retry::classify,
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
        let ct = up.headers().get(header::CONTENT_TYPE).cloned();
        let raw = match read_body_timed(up).await {
            Ok(b) => b,
            Err(fail) => {
                let msg = fail.message();
                tracing::error!("[audio][openai] {msg}: {}", fail.detail());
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
        st.task_finish(true);
        let ct = ct.unwrap_or_else(|| HeaderValue::from_static("application/json"));
        return (StatusCode::OK, [(header::CONTENT_TYPE, ct)], raw).into_response();
    }

    if is_audio_translation_path(path) {
        return invalid_request(
            "dashscope-audio 不支持 /v1/audio/translations；该端点仅支持 openai-audio 透传",
        );
    }
    let target = o2a_config::normalize_transcription_url(
        &svc.account.transcription_url,
        &svc.account.openai_url,
    );
    if target.is_empty() {
        return invalid_request(
            "该账号没有语音识别端点：请为账号配置 transcription_url（DashScope ASR 的 multimodal-generation 地址）",
        );
    }
    let target = with_query(&target, query);

    let fmt = match file_format(file.filename.as_deref().unwrap_or(""), file.content_type.as_deref()) {
        Some(f) => f,
        None => {
            return invalid_request(
                "cannot determine audio format from the uploaded file; use a filename with an extension such as .wav or .mp3",
            )
        }
    };
    let mime = file
        .content_type
        .clone()
        .unwrap_or_else(|| content_type_for_format(&fmt).to_string());
    let data_uri = format!("data:{mime};base64,{}", STANDARD.encode(&file.data));
    let mut content = vec![json!({
        "type": "input_audio",
        "input_audio": { "data": data_uri }
    })];
    if let Some(p) = prompt.filter(|s| !s.is_empty()) {
        content.push(json!({"type": "input_text", "text": p}));
    }
    let mut params = Map::new();
    params.insert("format".into(), json!(fmt));
    if let Some(sr) = part_text(&parts, "sample_rate") {
        params.insert("sample_rate".into(), json!(sr));
    }
    if let Some(lang) = language.as_deref() {
        params.insert("language".into(), json!(lang));
    }
    let req = json!({
        "model": model,
        "input": { "messages": [{ "role": "user", "content": content }] },
        "parameters": Value::Object(params),
    });
    let body_send = serde_json::to_vec(&req).unwrap_or_default();
    tracing::info!(
        "[REQ][audio] transcription model={model} upstream=dashscope-audio format={fmt} bytes={} elapsed={:.3}s",
        body_send.len(),
        req_start.elapsed().as_secs_f64(),
    );
    let rebuild = || {
        st.client
            .post(&target)
            .headers(upstream_headers(svc))
            .body(body_send.clone())
    };
    let up = match forward_with_retry(
        &st,
        svc,
        Forward {
            tag: "[audio][dashscope]",
            shape: ErrorShape::Openai,
            classify: o2a_retry::qianwen::classify,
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
            tracing::error!("[audio][dashscope] {msg}: {}", fail.detail());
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
    let data: Value = match serde_json::from_slice(&raw) {
        Ok(v) => v,
        Err(_) => {
            let snippet = String::from_utf8_lossy(&raw);
            tracing::error!(
                "[audio][dashscope] upstream returned 200 but response body is not JSON: \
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
                &json!({"error": {"message": "upstream returned 200 with non-JSON body", "type": "upstream_error", "code": null}}),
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
            .unwrap_or("DashScope audio transcription failed");
        let request_id = data.get("request_id").and_then(Value::as_str).unwrap_or("");
        tracing::error!(
            "[audio][dashscope] upstream error code={code} message={} request_id={request_id}",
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
            &json!({"error": {"message": msg, "type": "upstream_error", "code": code, "request_id": request_id}}),
            StatusCode::BAD_GATEWAY,
        );
    }

    let text = asr_text(&data);
    st.task_finish(true);
    match response_format.as_str() {
        "text" => (
            StatusCode::OK,
            [(
                header::CONTENT_TYPE,
                HeaderValue::from_static("text/plain; charset=utf-8"),
            )],
            text,
        )
            .into_response(),
        "srt" => (StatusCode::OK, text_body(subtitles(&data, false))).into_response(),
        "vtt" => (StatusCode::OK, text_body(subtitles(&data, true))).into_response(),
        "verbose_json" => json_response(
            &verbose_json(&data, is_audio_translation_path(path)),
            StatusCode::OK,
        ),
        _ => json_response(&json!({"text": text}), StatusCode::OK),
    }
}

fn text_body(s: String) -> impl IntoResponse {
    (
        StatusCode::OK,
        [(header::CONTENT_TYPE, "text/plain; charset=utf-8")],
        s,
    )
}
