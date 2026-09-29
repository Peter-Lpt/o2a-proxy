//! 上游调用的失败模型与超时边界。
//! 每一次上游调用都必须有界，且失败必须可观测：
//! | 边界 | 上限 | 常量 |
//! |---|---|---|
//! | 响应头（含建连后的等待） | 120s | [`HEADERS_TIMEOUT`] |
//! | 流式首字节 | 120s | [`FIRST_BYTE_TIMEOUT`] |
//! | 流式读间隔 | 600s | [`crate::state::STREAM_TIMEOUT`] |
//! | 非流式响应体整体 | 300s | [`BODY_TIMEOUT`] |
//! 失败一律落到 [`UpstreamFailure`]：日志、统计 error 字段、客户端状态码三处
//! 取自同一分类，不再由各 handler 各自发明文案。

use std::time::Duration;

use axum::body::Bytes;
use axum::http::StatusCode;

/// 上游响应头超时：从 `send()` 发出到收到响应头。
pub const HEADERS_TIMEOUT: Duration = Duration::from_secs(120);

/// 流式首字节超时：响应头已到、第一个数据块仍未到。
pub const FIRST_BYTE_TIMEOUT: Duration = Duration::from_secs(120);

/// 非流式响应体整体读取上限。
pub const BODY_TIMEOUT: Duration = Duration::from_secs(300);

/// 上游调用失败（请求级统一分类）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UpstreamFailure {
    /// 响应头等待超时（上游接受连接但不回响应）。
    Headers,
    /// 非流式响应体读取超时（上游开始回但不再推进）。
    Body,
    /// 流式首字节超时（连接建立但流不启动）。
    FirstByte,
    /// 响应体读取失败（连接被重置、压缩流损坏等）。
    Read(String),
    /// 建连/发送阶段失败（DNS、TLS、连接被拒等）。
    Send(String),
}

impl UpstreamFailure {
    /// 客户端可见文案；同一字符串进统计 `error` 字段，便于日志与账单对齐。
    pub fn message(&self) -> String {
        match self {
            Self::Headers => "upstream response header timeout (120s)".to_string(),
            Self::Body => "upstream body read timeout (300s)".to_string(),
            Self::FirstByte => "upstream stream first byte timeout (120s)".to_string(),
            Self::Read(e) => format!("upstream read failed: {e}"),
            Self::Send(e) => format!("upstream request failed: {e}"),
        }
    }

    /// 客户端状态码：请求已发出但未得到可用响应 → 502。
    pub fn status(&self) -> StatusCode {
        StatusCode::BAD_GATEWAY
    }
}

/// 发出上游请求，带响应头超时。不覆盖响应体（流式由各自的读间隔/首字节上限约束）。
pub async fn send_timed(rb: reqwest::RequestBuilder) -> Result<reqwest::Response, UpstreamFailure> {
    match tokio::time::timeout(HEADERS_TIMEOUT, rb.send()).await {
        Ok(Ok(resp)) => Ok(resp),
        Ok(Err(e)) => Err(UpstreamFailure::Send(e.to_string())),
        Err(_) => Err(UpstreamFailure::Headers),
    }
}

/// 非流式响应体整体读取，带总时长上限。
pub async fn read_body_timed(up: reqwest::Response) -> Result<Bytes, UpstreamFailure> {
    match tokio::time::timeout(BODY_TIMEOUT, up.bytes()).await {
        Ok(Ok(b)) => Ok(b),
        Ok(Err(e)) => Err(UpstreamFailure::Read(e.to_string())),
        Err(_) => Err(UpstreamFailure::Body),
    }
}

/// 按字符边界截断（`&s[..n]` 在非 ASCII 上是 panic 源，日志截断不该崩请求）。
pub fn clip(s: &str, max: usize) -> &str {
    if s.len() <= max {
        return s;
    }
    let mut end = max;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    &s[..end]
}

/// 流式首块读取：首个数据块用 [`FIRST_BYTE_TIMEOUT`]，其后用 `interval`。
pub async fn next_chunk_bounded(
    up: &mut reqwest::Response,
    first_chunk_seen: bool,
    interval: Duration,
) -> Result<Option<Bytes>, UpstreamFailure> {
    let timeout = if first_chunk_seen {
        interval
    } else {
        FIRST_BYTE_TIMEOUT
    };
    match tokio::time::timeout(timeout, up.chunk()).await {
        Ok(Ok(None)) => Ok(None),
        Ok(Ok(Some(b))) => Ok(Some(b)),
        Ok(Err(e)) => Err(UpstreamFailure::Read(e.to_string())),
        Err(_) => Err(if first_chunk_seen {
            UpstreamFailure::Read("upstream read timeout".to_string())
        } else {
            UpstreamFailure::FirstByte
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clip_respects_char_boundaries() {
        // 48 字节处恰好切开多字节字符：必须回退到边界而不是 panic
        let s = "测".repeat(30);
        assert_eq!(clip(&s, 1), "");
        assert_eq!(clip(&s, 6), "测测");
        assert_eq!(clip("ascii", 3), "asc");
        assert_eq!(clip("ascii", 99), "ascii");
    }

    #[test]
    fn failure_messages_and_status_are_stable() {
        assert_eq!(
            UpstreamFailure::Headers.message(),
            "upstream response header timeout (120s)"
        );
        assert_eq!(UpstreamFailure::Headers.status(), StatusCode::BAD_GATEWAY);
        assert_eq!(
            UpstreamFailure::Read("reset".into()).message(),
            "upstream read failed: reset"
        );
    }
}
