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

/// error chain 拼接深度上限（防病态自引用链把日志打爆）。
const ERROR_CHAIN_DEPTH: usize = 8;

/// 上游调用失败（请求级统一分类）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UpstreamFailure {
    /// 响应头等待超时（上游接受连接但不回响应）。
    Headers,
    InvalidRequest,
    /// 非流式响应体读取超时（上游开始回但不再推进）。
    Body,
    /// 流式首字节超时（连接建立但流不启动）。
    FirstByte,
    /// 响应体读取失败（连接被重置、压缩流损坏等）。
    Read(String),
    /// 建连/发送阶段失败（DNS、TLS、连接被拒等）。
    ///
    /// 分两段是因为它们服务不同读者：`msg` 是 reqwest 顶层文案（客户端与统计沿用旧口径，不变），
    /// `chain` 是 `.source()` 递归链（只进日志）。只留顶层文案时，
    /// 「error sending request for url (…)」看不出是 DNS、TLS 还是连接被拒，
    /// 这类失败只能靠外部抓包才能定位。
    Send {
        msg: String,
        chain: String,
    },
}

impl UpstreamFailure {
    /// 客户端可见文案；同一字符串进统计 `error` 字段，便于日志与账单对齐。
    pub fn message(&self) -> String {
        match self {
            Self::InvalidRequest => "invalid upstream request".to_string(),
            Self::Headers => "upstream response header timeout (120s)".to_string(),
            Self::Body => "upstream body read timeout (300s)".to_string(),
            Self::FirstByte => "upstream stream first byte timeout (120s)".to_string(),
            Self::Read(e) => format!("upstream read failed: {e}"),
            Self::Send { msg, .. } => format!("upstream request failed: {msg}"),
        }
    }

    /// 日志文案：比 [`Self::message`] 更详细（带 error chain），客户端与统计不占用这份细节。
    pub fn detail(&self) -> String {
        match self {
            Self::Send { chain, .. } => format!("upstream request failed: {chain}"),
            other => other.message(),
        }
    }

    /// 是否属于连接层瞬态失败（可安全重放）。
    ///
    /// 只认 [`Self::Send`]：它发生在请求尚未得到任何响应时。`Headers` 超时的重放会把下游等待
    /// 翻倍（上游已经卡了 120s），`Read`/`FirstByte`/`Body` 都发生在响应头到达之后，语义不同。
    pub fn transient(&self) -> bool {
        matches!(self, Self::Send { .. })
    }

    /// 从 reqwest 错误构造：顶层文案进 `msg`，递归 source 链进 `chain`。
    pub fn from_send(e: reqwest::Error) -> Self {
        if e.is_builder() || e.is_redirect() {
            return Self::InvalidRequest;
        }
        // Do not log query strings, signed media URLs or proxy userinfo.
        let e = e.without_url();
        Self::Send {
            msg: e.to_string(),
            chain: clip(&error_chain(&e), 512).to_owned(),
        }
    }

    /// 客户端状态码：请求已发出但未得到可用响应 → 502。
    pub fn status(&self) -> StatusCode {
        StatusCode::BAD_GATEWAY
    }
}

/// 递归 `.source()` 拼出完整错误链（`: ` 连接，重复层去重，深度封顶 [`ERROR_CHAIN_DEPTH`]）。
pub fn error_chain(err: &(dyn std::error::Error + 'static)) -> String {
    let mut parts = vec![err.to_string()];
    let mut cur = err.source();
    let mut depth = 0;
    while let Some(e) = cur {
        if depth >= ERROR_CHAIN_DEPTH {
            parts.push("...".to_string());
            break;
        }
        let text = e.to_string();
        // reqwest 的 Display 常已包含 source 文案，重复层不再堆叠
        if parts.last().map(|p| *p == text).unwrap_or(false) {
            cur = e.source();
            depth += 1;
            continue;
        }
        parts.push(text);
        cur = e.source();
        depth += 1;
    }
    parts.join(": ")
}

/// 发出上游请求，带响应头超时。不覆盖响应体（流式由各自的读间隔/首字节上限约束）。
pub async fn send_timed(rb: reqwest::RequestBuilder) -> Result<reqwest::Response, UpstreamFailure> {
    match tokio::time::timeout(HEADERS_TIMEOUT, rb.send()).await {
        Ok(Ok(resp)) => Ok(resp),
        Ok(Err(e)) => Err(UpstreamFailure::from_send(e)),
        Err(_) => Err(UpstreamFailure::Headers),
    }
}

/// 非流式响应体整体读取，带总时长上限。
pub async fn read_body_timed(up: reqwest::Response) -> Result<Bytes, UpstreamFailure> {
    match tokio::time::timeout(BODY_TIMEOUT, up.bytes()).await {
        Ok(Ok(b)) => Ok(b),
        Ok(Err(e)) => Err(UpstreamFailure::Read(e.without_url().to_string())),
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
    pending: usize,
) -> Result<Option<Bytes>, UpstreamFailure> {
    let timeout = if first_chunk_seen {
        interval
    } else {
        FIRST_BYTE_TIMEOUT
    };
    match tokio::time::timeout(timeout, up.chunk()).await {
        Ok(Ok(None)) => Ok(None),
        Ok(Ok(Some(b))) => {
            // Avoid unbounded allocation on a peer that never sends a newline.
            const MAX_LINE: usize = 16 * 1024 * 1024;
            if pending.saturating_add(b.len()) > MAX_LINE {
                let mut lines = b.split(|&byte| byte == b'\n');
                if pending + lines.next().unwrap_or_default().len() > MAX_LINE
                    || lines.any(|line| line.len() > MAX_LINE)
                {
                    return Err(UpstreamFailure::Read("SSE line exceeds 16 MiB".into()));
                }
            }
            Ok(Some(b))
        }
        Ok(Err(e)) => Err(UpstreamFailure::Read(e.without_url().to_string())),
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

    #[tokio::test]
    async fn failed_requests_exclude_signed_urls_and_invalid_headers_are_permanent() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!(
            "http://{}/sensitive-path?token=sk-test-secret",
            listener.local_addr().unwrap()
        );
        drop(listener);
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let failure = send_timed(client.get(&url)).await.unwrap_err();
        for text in [failure.message(), failure.detail()] {
            assert!(!text.contains("sensitive-path"));
            assert!(!text.contains("sk-test-secret"));
        }
        let invalid = send_timed(client.get(&url).header("bad", "illegal\nheader"))
            .await
            .unwrap_err();
        assert!(!invalid.transient());
    }

    #[tokio::test]
    async fn unfinished_oversized_sse_line_is_rejected() {
        let mut response = reqwest::Response::from(axum::http::Response::new("x"));
        let result = next_chunk_bounded(
            &mut response,
            true,
            Duration::from_secs(1),
            16 * 1024 * 1024,
        )
        .await;
        assert!(matches!(result, Err(UpstreamFailure::Read(_))));
    }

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
        // Send 的客户端文案口径保持不变（只换了内部结构）
        let send = UpstreamFailure::Send {
            msg: "error sending request for url (https://example.com)".into(),
            chain: "error sending request for url (https://example.com): tls handshake eof".into(),
        };
        assert_eq!(
            send.message(),
            "upstream request failed: error sending request for url (https://example.com)"
        );
        // 只有 Send 算连接层瞬态，可重放
        assert!(send.transient());
        assert!(!UpstreamFailure::Headers.transient());
        assert!(!UpstreamFailure::Read("reset".into()).transient());
        assert!(!UpstreamFailure::FirstByte.transient());
    }

    /// error chain 递归拼接：顶层 → 最深 source，重复层去重
    #[test]
    fn error_chain_walks_sources() {
        #[derive(Debug)]
        struct E {
            msg: &'static str,
            src: Option<Box<E>>,
        }
        impl std::fmt::Display for E {
            fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str(self.msg)
            }
        }
        impl std::error::Error for E {
            fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
                self.src
                    .as_ref()
                    .map(|b| b.as_ref() as &(dyn std::error::Error + 'static))
            }
        }

        let err = E {
            msg: "outer",
            src: Some(Box::new(E {
                msg: "mid",
                src: Some(Box::new(E {
                    msg: "root",
                    src: None,
                })),
            })),
        };
        assert_eq!(error_chain(&err), "outer: mid: root");
    }
}
