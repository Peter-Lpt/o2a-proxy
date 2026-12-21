//! 路径解析与 URL 归一化。

use std::env;
use std::path::{Path, PathBuf};

/// 读取环境变量并 trim；空串视为未设置（trim 后为空即不返回）。
pub fn env_value(key: &str) -> Option<String> {
    env::var(key)
        .ok()
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty())
}

/// 环境变量值 → 具体路径：指向已存在目录或以分隔符结尾 → 目录下 filename；否则当作文件。
pub fn resolve_env_path(env_val: &str, filename: &str) -> PathBuf {
    let p = Path::new(env_val);
    if p.is_dir() || env_val.ends_with('/') || env_val.ends_with('\\') {
        p.join(filename)
    } else {
        p.to_path_buf()
    }
}

/// config.json 路径：O2A_CONFIG（文件或目录），未设置时回退当前工作目录。
/// （默认回退当前工作目录：桌面端总是显式传 O2A_CONFIG，
/// CLI 单独使用时回退 cwd。）
pub fn resolve_config_path() -> PathBuf {
    match env_value("O2A_CONFIG") {
        Some(v) => resolve_env_path(&v, "config.json"),
        None => PathBuf::from("config.json"),
    }
}

/// auth.json 路径：O2A_AUTH（文件或目录）优先；缺省跟随 config.json 所在目录。
pub fn resolve_auth_path(config_path: &Path) -> PathBuf {
    match env_value("O2A_AUTH") {
        Some(v) => resolve_env_path(&v, "auth.json"),
        None => config_path
            .parent()
            .unwrap_or(Path::new("."))
            .join("auth.json"),
    }
}

/// 数据文件路径通用解析：env（文件或目录）> config.json 同目录 > 当前工作目录。
/// pricing.json / plans.json 依赖此规则。
pub fn resolve_data_file_path(
    env_key: &str,
    filename: &str,
    config_path: Option<&Path>,
) -> PathBuf {
    if let Some(v) = env_value(env_key) {
        return resolve_env_path(&v, filename);
    }
    if let Some(cp) = config_path {
        if let Some(dir) = cp.parent() {
            return dir.join(filename);
        }
    }
    PathBuf::from(filename)
}

/// pricing.json 路径：O2A_PRICING > config 同目录 > cwd。
pub fn resolve_pricing_path(config_path: Option<&Path>) -> PathBuf {
    resolve_data_file_path("O2A_PRICING", "pricing.json", config_path)
}

/// plans.json 路径：O2A_PLANS > config 同目录 > cwd。
pub fn resolve_plans_path(config_path: Option<&Path>) -> PathBuf {
    resolve_data_file_path("O2A_PLANS", "plans.json", config_path)
}

/// OpenAI 端点归一化为完整 chat/completions 地址（对齐 `_normalize_openai_url`）。
///
/// - "https://api.deepseek.com"        -> "https://api.deepseek.com/chat/completions"
/// - "https://.../compatible-mode/v1"  -> "https://.../compatible-mode/v1/chat/completions"
/// - "https://.../v1/chat/completions" -> 原样
pub fn normalize_openai_url(url: &str) -> String {
    let u = url.trim().trim_end_matches('/');
    if u.is_empty() || u.ends_with("/chat/completions") {
        u.to_string()
    } else {
        format!("{u}/chat/completions")
    }
}

/// 图片生成端点归一化。
///
/// - 显式 `image_url` 原样使用（DashScope 原生完整端点不要猜）；`/chat/completions`
///   后缀换成 `/images/generations`，`/v1` 这类 base 自动补 `/images/generations`
/// - 空 → 由 openai_url 推导（去掉 `/chat/completions` 后接 `/images/generations`）
pub fn normalize_image_url(image_url: &str, openai_url: &str) -> String {
    let u = image_url.trim().trim_end_matches('/');
    if !u.is_empty() {
        if let Some(base) = u.strip_suffix("/chat/completions") {
            return format!("{base}/images/generations");
        }
        if u.ends_with("/v1") || u.ends_with("/v1beta") {
            return format!("{u}/images/generations");
        }
        return u.to_string();
    }
    let base = openai_url.trim().trim_end_matches('/');
    if base.is_empty() {
        return String::new();
    }
    let base = base.strip_suffix("/chat/completions").unwrap_or(base);
    format!("{base}/images/generations")
}

/// 媒体端点（视频 / 语音合成 / 语音识别）通用归一化：
/// 显式 URL 原样使用（`/chat/completions` 换对应后缀，`/v1` 这类 base 自动补后缀）；
/// 空 → 由 openai_url 推导。DashScope 原生完整地址保持原样。
fn normalize_media_url(explicit: &str, openai_url: &str, suffix: &str) -> String {
    let u = explicit.trim().trim_end_matches('/');
    if !u.is_empty() {
        if let Some(base) = u.strip_suffix("/chat/completions") {
            return format!("{base}{suffix}");
        }
        if u.ends_with("/v1") || u.ends_with("/v1beta") {
            return format!("{u}{suffix}");
        }
        return u.to_string();
    }
    let base = openai_url.trim().trim_end_matches('/');
    if base.is_empty() {
        return String::new();
    }
    let base = base.strip_suffix("/chat/completions").unwrap_or(base);
    format!("{base}{suffix}")
}

/// 视频生成端点归一化（OpenAI 兼容的 `/videos` 集合地址)。
pub fn normalize_video_url(video_url: &str, openai_url: &str) -> String {
    normalize_media_url(video_url, openai_url, "/videos")
}

/// 语音合成端点归一化（`/audio/speech`）。
pub fn normalize_speech_url(speech_url: &str, openai_url: &str) -> String {
    normalize_media_url(speech_url, openai_url, "/audio/speech")
}

/// 语音识别端点归一化（`/audio/transcriptions`）。
pub fn normalize_transcription_url(transcription_url: &str, openai_url: &str) -> String {
    normalize_media_url(transcription_url, openai_url, "/audio/transcriptions")
}

/// 从归一化的 chat/completions 地址推导同基座 responses 端点（对齐 `_responses_url`）。
///
/// - https://api.deepseek.com/chat/completions -> https://api.deepseek.com/v1/responses
/// - https://x.com/v1/chat/completions         -> https://x.com/v1/responses
pub fn responses_url(chat_url: &str) -> String {
    let base = chat_url
        .strip_suffix("/chat/completions")
        .unwrap_or_else(|| chat_url.trim_end_matches('/'));
    if base.ends_with("/v1") {
        format!("{base}/responses")
    } else {
        format!("{base}/v1/responses")
    }
}
