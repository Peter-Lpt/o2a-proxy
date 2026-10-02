//! 上游转发的公共收尾：发请求 → 失败分类 → 自动重试 → 错误形状与统计落账。
//!
//! 三条转发路径（claude / codex / direct，共 7 个调用点）此前各自抄了一遍这段控制流：
//! 任何一处调整都要改 7 遍，而且已经漂移过——direct 非流式的日志漏了裁剪、claude 的错误
//! 日志少了模块标签、claude 流式与非流式的观测面不对称。这里收成一个函数，调用方只负责
//! 拼请求构造闭包与下面这几项差异。

use std::time::Instant;

use axum::http::StatusCode;
use axum::response::Response;
use o2a_config::Service;
use serde_json::json;

use crate::handlers::{error_response, openai_error_response};
use crate::proxy::stats_meta;
use crate::state::ServiceState;
use crate::upstream::{clip, send_timed};

/// 失败响应的形状：三条链路各自的错误体风格。
#[derive(Clone, Copy)]
pub enum ErrorShape {
    /// Anthropic 风格错误体（`claude.rs`）
    Anthropic,
    /// OpenAI 风格错误体（`codex.rs` / `direct.rs`）
    Openai,
}

impl ErrorShape {
    fn response(self, status: StatusCode, message: &str) -> Response {
        match self {
            Self::Anthropic => error_response(status, message),
            Self::Openai => openai_error_response(status, message),
        }
    }
}

/// 一次上游转发的差异项（7 个调用点只有这几项不同，其余全是公共收尾）。
pub struct Forward<'a> {
    /// 日志前缀（模块标签，如 `[claude]` / `[codex]` / `[direct]`）
    pub tag: &'a str,
    /// 失败响应的形状
    pub shape: ErrorShape,
    /// 失败分类器：厂商表（`o2a_retry::qianwen::classify`）或通用 `o2a_retry::classify`
    pub classify: fn(StatusCode, &str, &str) -> o2a_retry::Retry,
    /// 进统计的模型名（各调用点的口径不同，由调用方算好）
    pub model: &'a str,
    /// 请求开始时间（统计的耗时口径）
    pub req_start: Instant,
    /// 失败时补打的观测行（如 `proxy::payload_summary` 的摘要），`None` 不打
    pub extra_log: Option<String>,
    /// 重建请求：`RequestBuilder` 不是 `Clone`，重放必须重新构造。
    /// 闭包会被 `retry_upstream` 跨 await 持有，因此必须 `Send + Sync`。
    pub rebuild: &'a (dyn Fn() -> reqwest::RequestBuilder + Send + Sync),
}

/// 转发结果。
///
/// 用枚举而不是 `Result<_, Response>`：`Failed` 不是一个"错误值"，而是一份**已经构造好的
/// 响应**（错误形状、`Retry-After`、统计都已收尾），调用方直接返回给客户端即可；而且
/// `Response` 很大，塞进 `Err` 会让每个成功路径都背上它的体积。
pub enum Forwarded {
    /// 上游 200，交调用方继续读体或起泵
    Upstream(reqwest::Response),
    /// 已收尾的失败响应，直接返回客户端
    Failed(Response),
}

/// 发一次上游请求；失败按分类收尾，可重试就退避重放。
///
/// 首字节下发前的两类失败（发送失败、重试耗尽）都在这里落账，任何一条链路都不会漏统计。
pub async fn forward_with_retry(st: &ServiceState, svc: &Service, f: Forward<'_>) -> Forwarded {
    let up = match send_timed((f.rebuild)()).await {
        Ok(r) => r,
        Err(fail) => {
            let msg = fail.message();
            tracing::error!("{} {msg}", f.tag);
            log_extra(&f);
            // 响应头尚未发出，按失败分类回 502
            st.stats.record(
                svc,
                f.model,
                &json!({}),
                Some(&msg),
                stats_meta(f.req_start, None, 0),
            );
            return Forwarded::Failed(
                f.shape
                    .response(fail.status(), &format!("upstream error: {msg}")),
            );
        }
    };
    if up.status() == StatusCode::OK {
        return Forwarded::Upstream(up);
    }

    // 引擎侧自动重试（st.retry.enabled 时）：可重试错误按退避重放；成功则继续正常处理，
    // 失败按上游最后一帧透传。
    let settings = st.retry.clone();
    let outcome = if settings.enabled {
        o2a_retry::retry_upstream(&settings, f.classify, up, || {
            let rb = (f.rebuild)();
            async move { send_timed(rb).await.map_err(|e| e.message()) }
        })
        .await
    } else {
        Err(o2a_retry::RetryExhausted::from_response(up).await)
    };
    match outcome {
        Ok(ok) => Forwarded::Upstream(ok),
        Err(ex) => {
            // 原样透传上游错误体，避免丢失 type/code/param（如 429 的 Retry-After）
            let status = ex.status;
            let body = ex.body;
            tracing::error!("{} upstream HTTP {status}: {}", f.tag, clip(&body, 500));
            log_extra(&f);
            o2a_retry::record_retry_decision(status, &body, f.classify);
            let mut resp = f.shape.response(status, &format!("upstream error: {body}"));
            o2a_retry::attach_retry_after_if_missing(status, &body, resp.headers_mut(), f.classify);
            st.stats.record(
                svc,
                f.model,
                &json!({}),
                Some(&format!("upstream HTTP {status}")),
                stats_meta(f.req_start, None, 0),
            );
            Forwarded::Failed(resp)
        }
    }
}

/// 失败时补打的观测行（`Sent request: <payload 摘要>`），未传则不打。
fn log_extra(f: &Forward<'_>) {
    if let Some(summary) = &f.extra_log {
        tracing::error!("Sent request: {summary}");
    }
}
