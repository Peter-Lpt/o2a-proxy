//! 入站协议与上游协议适配：入站协议判定、上游能力分派与转发副本改写。

use axum::http::StatusCode;

use serde_json::Value;

use o2a_config::{AccountKind, DispatchMode, OpenaiApi, Service, UpstreamApi};

use crate::auth;

use super::route::{err, ResolveError};

/// 入站协议（由路径 + 请求体形状判定，顺序即契约）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Proto {
    Anthropic,
    Chat,
    Responses,
    Images,
    Videos,
    Audio,
}

impl Proto {
    pub fn as_str(self) -> &'static str {
        match self {
            Proto::Anthropic => "anthropic-messages",
            Proto::Chat => "openai-chat",
            Proto::Responses => "openai-responses",
            Proto::Images => "openai-images",
            Proto::Videos => "openai-videos",
            Proto::Audio => "openai-audio",
        }
    }
}

/// 从路径（首选）与请求体形状（无路径线索时）判定入站协议。
pub fn proto_of(path: &str, payload: &Value) -> Proto {
    let p = path.to_ascii_lowercase();
    if p.contains("/messages") {
        return Proto::Anthropic; // /v1/messages、/v1/messages/count_tokens、/anthropic/v1/messages
    }
    if p.contains("/responses") {
        return Proto::Responses;
    }
    if p.contains("/completions") || p.contains("/chat") {
        return Proto::Chat;
    }
    if crate::image::is_images_path(path) {
        return Proto::Images;
    }
    if crate::video::is_video_path(path) {
        return Proto::Videos;
    }
    if crate::audio::is_audio_path(path) {
        return Proto::Audio;
    }
    // 无路径线索（自定义端点）：按请求体形状，复用 detect_client 的判定族
    if payload.get("input").is_some() && payload.get("messages").is_none() {
        return Proto::Responses;
    }
    if o2a_convert::detect_client(path, Some(payload)) == "anthropic" {
        return Proto::Anthropic;
    }
    Proto::Chat
}

/// 入口明确不支持的上游端点族（路径关键字）：它们不是对话协议，转发只会把请求塞错链路。
const UNSUPPORTED_ENDPOINT_MARKERS: [&str; 10] = [
    "embedding",
    "audio",
    "image",
    "files",
    "batches",
    "moderations",
    "finetune",
    "uploads",
    "vector_store",
    "assistants",
];

/// 路径是否命中明确不支持的上游端点族（返回命中的关键字，供日志说明）。
pub(super) fn unsupported_endpoint(path: &str) -> Option<&'static str> {
    // Images 生成协议已接入；它的 edits / variations 等由入口单独提示。
    if crate::image::is_images_path(path)
        || crate::video::is_video_path(path)
        || crate::audio::is_audio_path(path)
    {
        return None;
    }
    let p = path.to_ascii_lowercase();
    UNSUPPORTED_ENDPOINT_MARKERS
        .iter()
        .copied()
        .find(|m| p.contains(m))
}

/// 入口认识的对话端点路径族（与 [`proto_of`] 的路径线索同一口径）：
/// 其余路径维持「按请求体形状判定」的兼容行为，但会记一条 warn（不再静默）。
pub(super) fn entry_known_path(path: &str) -> bool {
    let p = path.to_ascii_lowercase();
    p.contains("/messages")
        || p.contains("/responses")
        || p.contains("/completions")
        || p.contains("/chat")
        || crate::image::is_images_path(path)
        || crate::video::is_video_path(path)
        || crate::audio::is_audio_path(path)
}

/// 逐 token 常量时间比较：任一命中即放行（语义与单服务 auth 一致）。
///
/// 不用 `Vec::contains`：短路比较会按 token 顺序提前返回，把凭证前缀泄露给本机监听者。
/// 集合为空 = 不校验，由调用方判断（与 [`auth::check`] 的口径一致）。
pub(crate) fn token_matches(tokens: &[String], supplied: &str) -> bool {
    if supplied.is_empty() {
        return false;
    }
    let mut ok = false;
    for t in tokens {
        ok |= auth::constant_time_eq(supplied, t);
    }
    ok
}

/// 上游协议能力 → (分派模式, 声明 api)。Err = 该账号的上游协议接不了这种入站协议。
fn target(svc: &Service, proto: Proto) -> Result<(DispatchMode, OpenaiApi), ResolveError> {
    let has_openai = !svc.account.openai_url.is_empty();
    let has_anthropic = matches!(svc.kind(), AccountKind::Anthropic | AccountKind::Both);
    let resp_upstream = svc.upstream_api == UpstreamApi::OpenaiResponses;
    // 图片服务只接图片端点；不要拿它的账号凭证把 chat/Anthropic 请求顺手转发出去。
    if proto != Proto::Images && svc.api == Some(OpenaiApi::OpenaiImages) {
        return Err(err(
            StatusCode::BAD_REQUEST,
            format!(
                "服务 '{}' 声明的是图片入口协议（api=openai-images），只接 /v1/images/generations；\
                 请改用聊天服务，或为这个服务另建一条文本协议的转发单元",
                svc.name
            ),
        ));
    }
    if proto != Proto::Videos && svc.api == Some(OpenaiApi::OpenaiVideos) {
        return Err(err(
            StatusCode::BAD_REQUEST,
            format!(
                "服务 '{}' 声明的是视频入口协议（api=openai-videos），只接 /v1/videos；\
                 请改用其他服务或为视频另建一条转发单元",
                svc.name
            ),
        ));
    }
    if proto != Proto::Audio && svc.api == Some(OpenaiApi::OpenaiAudio) {
        return Err(err(
            StatusCode::BAD_REQUEST,
            format!(
                "服务 '{}' 声明的是音频入口协议（api=openai-audio），只接 /v1/audio/*；\
                 请改用其他服务或为音频另建一条转发单元",
                svc.name
            ),
        ));
    }
    match proto {
        Proto::Anthropic => {
            // 原生 Anthropic 端点可用，且服务没有明确声明「走 OpenAI chat 上游」→ 直连透传
            if has_anthropic && svc.api != Some(OpenaiApi::OpenaiCompletions) {
                return Ok((DispatchMode::Direct, OpenaiApi::AnthropicMessages));
            }
            if !has_openai {
                return Err(err(
                    StatusCode::BAD_REQUEST,
                    format!(
                        "服务 '{}' 的账号没有可用端点（openai_url / anthropic_url 均为空），无法接 Anthropic /v1/messages",
                        svc.name
                    ),
                ));
            }
            if resp_upstream {
                return Err(err(
                    StatusCode::BAD_REQUEST,
                    format!(
                        "服务 '{}' 的上游是 OpenAI Responses 协议，没有 Anthropic→Responses 的请求转换；\
                         该服务请改用 /v1/responses，或把模型挂到 chat 上游的服务上",
                        svc.name
                    ),
                ));
            }
            Ok((DispatchMode::Claude, OpenaiApi::AnthropicMessages))
        }
        Proto::Chat => {
            if !has_openai {
                return Err(err(
                    StatusCode::BAD_REQUEST,
                    format!(
                        "服务 '{}' 的账号没有 OpenAI 端点，无法接 /v1/chat/completions",
                        svc.name
                    ),
                ));
            }
            if resp_upstream {
                return Err(err(
                    StatusCode::BAD_REQUEST,
                    format!(
                        "服务 '{}' 的上游只接受 OpenAI Responses 协议，没有 Chat→Responses 的请求转换；\
                         请改用 /v1/responses",
                        svc.name
                    ),
                ));
            }
            Ok((DispatchMode::Codex, OpenaiApi::OpenaiCompletions))
        }
        Proto::Responses => {
            if !has_openai {
                return Err(err(
                    StatusCode::BAD_REQUEST,
                    format!(
                        "服务 '{}' 的账号没有 OpenAI 端点，无法接 /v1/responses",
                        svc.name
                    ),
                ));
            }
            Ok((DispatchMode::Codex, OpenaiApi::OpenaiResponses))
        }
        Proto::Images => {
            if svc.api != Some(OpenaiApi::OpenaiImages) {
                return Err(err(
                    StatusCode::BAD_REQUEST,
                    format!(
                        "服务 '{}' 没有声明图片入口协议（api=openai-images），无法接 /v1/images/generations；\
                         请在服务配置里把 api 设为 openai-images",
                        svc.name
                    ),
                ));
            }
            Ok((DispatchMode::Images, OpenaiApi::OpenaiImages))
        }
        Proto::Videos => {
            if svc.api != Some(OpenaiApi::OpenaiVideos) {
                return Err(err(
                    StatusCode::BAD_REQUEST,
                    format!(
                        "服务 '{}' 没有声明视频入口协议（api=openai-videos），无法接 /v1/videos；\
                         请在服务配置里把 api 设为 openai-videos",
                        svc.name
                    ),
                ));
            }
            Ok((DispatchMode::Videos, OpenaiApi::OpenaiVideos))
        }
        Proto::Audio => {
            if svc.api != Some(OpenaiApi::OpenaiAudio) {
                return Err(err(
                    StatusCode::BAD_REQUEST,
                    format!(
                        "服务 '{}' 没有声明音频入口协议（api=openai-audio），无法接 /v1/audio/*；\
                         请在服务配置里把 api 设为 openai-audio",
                        svc.name
                    ),
                ));
            }
            Ok((DispatchMode::Audio, OpenaiApi::OpenaiAudio))
        }
    }
}

/// 按入站协议适配服务副本。
///
/// **只在需要时改写**：服务自身解析出的模式已匹配、且 codex 分支选择正确时原样返回，
/// 保证「入口 ≡ 独立端口直连」在共同支持的路由上语义等价。
pub(crate) fn adapt(
    svc: &Service,
    path: &str,
    payload: &Value,
    proto: Proto,
) -> Result<Service, ResolveError> {
    let (mode, api) = target(svc, proto)?;
    let already = o2a_convert::resolve_mode(svc, path, Some(payload));
    // codex 分支选择：api=openai-responses 才是 Responses 入站；chat 入站不能被它接走
    let branch_ok = match proto {
        Proto::Anthropic => true,
        Proto::Chat => svc.api != Some(OpenaiApi::OpenaiResponses),
        Proto::Responses => svc.api != Some(OpenaiApi::OpenaiCompletions),
        Proto::Images => svc.api == Some(OpenaiApi::OpenaiImages),
        Proto::Videos => svc.api == Some(OpenaiApi::OpenaiVideos),
        Proto::Audio => svc.api == Some(OpenaiApi::OpenaiAudio),
    };
    if already == Some(mode) && branch_ok {
        return Ok(svc.clone());
    }
    let mut out = svc.clone();
    out.api = Some(api);
    out.mode_override = Some(mode);
    Ok(out)
}
