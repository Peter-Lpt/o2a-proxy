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

use crate::attribution::RequestState;
use crate::handlers::{error_response, openai_error_response};
use crate::proxy::stats_meta;
use crate::upstream::{clip, send_timed, UpstreamFailure};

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
pub async fn forward_with_retry(st: &RequestState, svc: &Service, f: Forward<'_>) -> Forwarded {
    let up = match send_with_connection_retry(st, &f).await {
        Ok(r) => r,
        Err(fail) => {
            let msg = fail.message();
            // 日志打完整 error chain（DNS/TLS/reset 分得清）；客户端文案与统计口径不变
            tracing::error!("{} {}", f.tag, fail.detail());
            log_extra(&f);
            // 响应头尚未发出，按失败分类回 502
            st.record(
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
            st.attempt();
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
            st.record(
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

/// 发一次上游请求：连接层瞬态失败按 `retry` 预算退避重放。
///
/// 与 [`o2a_retry::retry_upstream`]（面向 HTTP 状态码）互补：那条路径的前提是「已经拿到响应」，
/// 而连接层失败（DNS / TLS / 连接被拒 / 对端 reset）此前是**直接 502、不重试**的——今天线上
/// 那 10 次 `error sending request` 全部落在这条无重试路径上。两者共用同一份 `RetrySettings`
/// 与同一套退避口径（[`o2a_retry::Backoff`]），但各自独立计算预算：HTTP 级重放意味着上游已经
/// 答复过，连接层重放意味着连答复都没有，混在一起计数会掩盖各自的真实次数。
///
/// 只重放连接层失败：`Headers` 重放会把下游等待翻倍（上游已经卡满 120s），`Read` / `FirstByte`
/// / `Body` 均发生在响应头到达之后，重放语义不同。重放的前提也仍是「尚未向客户端下发任何字节」
/// （本函数返回前不写响应体），因此按 POST 重放也安全。
async fn send_with_connection_retry(
    st: &RequestState,
    f: &Forward<'_>,
) -> Result<reqwest::Response, UpstreamFailure> {
    let settings = st.retry.clone();
    let backoff = o2a_retry::Backoff::from_settings(&settings);
    let mut retries = 0usize;
    loop {
        st.attempt();
        match send_timed((f.rebuild)()).await {
            Ok(resp) => return Ok(resp),
            Err(fail) => {
                if !settings.enabled || !fail.transient() {
                    return Err(fail);
                }
                // 与 retry_upstream 同口径：next_attempt = retries + 1，exhausted 即放弃
                let next_attempt = retries + 1;
                if backoff.exhausted(next_attempt) {
                    tracing::warn!(
                        "{} 连接层失败，重试预算已耗尽（max_attempts={}）：{}",
                        f.tag,
                        settings.max_attempts,
                        fail.detail()
                    );
                    return Err(fail);
                }
                let wait = backoff.delay(next_attempt, None);
                tracing::warn!(
                    "{} 连接层失败，{}ms 后重放（第 {}/{} 次）：{}",
                    f.tag,
                    wait.as_millis(),
                    next_attempt,
                    settings.max_attempts,
                    fail.detail()
                );
                tokio::time::sleep(wait).await;
                retries += 1;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    /// 桩上游：前 `fail_first` 个连接建立后立即断开（制造连接层失败），其后回 200 空 JSON。
    /// 返回 (base_url, accept 计数)——计数即「上游看到的发送次数」，是重放行为的直接证据。
    async fn spawn_flaky_upstream(fail_first: usize) -> (String, Arc<AtomicUsize>) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let accepts = Arc::new(AtomicUsize::new(0));
        let counter = accepts.clone();
        tokio::spawn(async move {
            loop {
                let Ok((mut sock, _)) = listener.accept().await else {
                    return;
                };
                let n = counter.fetch_add(1, Ordering::SeqCst);
                if n < fail_first {
                    // 立刻断开：客户端在发送阶段拿到连接层错误（UpstreamFailure::Send）
                    drop(sock);
                    continue;
                }
                let mut buf = vec![0u8; 4096];
                let _ = sock.read(&mut buf).await;
                let _ = sock
                    .write_all(
                        b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\n\
                          Content-Length: 2\r\nConnection: close\r\n\r\n{}",
                    )
                    .await;
            }
        });
        (format!("http://{addr}"), accepts)
    }

    /// 退避取最小档（1ms），让重放用例毫秒级跑完。
    fn tiny_retry(enabled: bool, max_attempts: usize) -> o2a_config::RetrySettings {
        o2a_config::RetrySettings {
            enabled,
            max_attempts,
            base_ms: 1,
            max_ms: 2,
        }
    }

    fn fixture_state(retry: o2a_config::RetrySettings) -> (Arc<RequestState>, Service) {
        let svc = crate::testutil::service_fixture(
            "svc-fwd",
            o2a_config::ClientKind::Openai,
            Some(o2a_config::OpenaiApi::OpenaiCompletions),
            String::new(),
            String::new(),
        );
        let st = Arc::new(crate::state::ServiceState::with_retry(
            svc.clone(),
            None,
            retry,
        ));
        (
            RequestState::new(
                st,
                &Default::default(),
                "m",
                crate::attribution::Route::Service,
            ),
            svc,
        )
    }

    /// 直连（不吃环境变量里的代理）：测试目标恒为回环。
    fn direct_client() -> reqwest::Client {
        reqwest::Client::builder().no_proxy().build().unwrap()
    }

    /// 连接层瞬态失败 → 退避重放 → 成功：下游拿到 200，上游共收到 3 次（2 失败 + 1 成功）。
    #[tokio::test]
    async fn connection_failure_is_replayed_and_succeeds() {
        let (addr, accepts) = spawn_flaky_upstream(2).await;
        let (st, svc) = fixture_state(tiny_retry(true, 3));
        let client = direct_client();
        let url = format!("{addr}/v1/chat/completions");
        let rebuild = move || client.get(&url);
        let f = Forward {
            tag: "[test]",
            shape: ErrorShape::Openai,
            classify: o2a_retry::classify,
            model: "m",
            req_start: Instant::now(),
            extra_log: None,
            rebuild: &rebuild,
        };
        match forward_with_retry(&st, &svc, f).await {
            Forwarded::Upstream(r) => assert_eq!(r.status(), StatusCode::OK),
            Forwarded::Failed(r) => panic!("重放后应成功，实际 {}", r.status()),
        }
        assert_eq!(
            accepts.load(Ordering::SeqCst),
            3,
            "上游应收到 2 次失败 + 1 次成功"
        );
    }

    /// 重试关闭（缺省语义）：连接层失败仍是单发 502，不改变透传行为。
    #[tokio::test]
    async fn connection_failure_without_retry_is_single_shot_502() {
        let (addr, accepts) = spawn_flaky_upstream(1).await;
        let (st, svc) = fixture_state(tiny_retry(false, 3));
        let client = direct_client();
        let url = format!("{addr}/v1/chat/completions");
        let rebuild = move || client.get(&url);
        let f = Forward {
            tag: "[test]",
            shape: ErrorShape::Openai,
            classify: o2a_retry::classify,
            model: "m",
            req_start: Instant::now(),
            extra_log: None,
            rebuild: &rebuild,
        };
        match forward_with_retry(&st, &svc, f).await {
            Forwarded::Failed(r) => assert_eq!(r.status(), StatusCode::BAD_GATEWAY),
            Forwarded::Upstream(_) => panic!("连接层失败不该被当成成功"),
        }
        assert_eq!(accepts.load(Ordering::SeqCst), 1, "重试关闭时只发一次");
    }

    /// 预算耗尽：一直连接层失败时，总发送次数 = 1 + max_attempts（与 HTTP 级重试同口径），
    /// 不无限重放。
    #[tokio::test]
    async fn connection_retry_budget_is_bounded() {
        let (addr, accepts) = spawn_flaky_upstream(usize::MAX).await;
        let (st, svc) = fixture_state(tiny_retry(true, 3));
        let client = direct_client();
        let url = format!("{addr}/v1/chat/completions");
        let rebuild = move || client.get(&url);
        let f = Forward {
            tag: "[test]",
            shape: ErrorShape::Openai,
            classify: o2a_retry::classify,
            model: "m",
            req_start: Instant::now(),
            extra_log: None,
            rebuild: &rebuild,
        };
        match forward_with_retry(&st, &svc, f).await {
            Forwarded::Failed(r) => assert_eq!(r.status(), StatusCode::BAD_GATEWAY),
            Forwarded::Upstream(_) => panic!("桩上游从不回 200"),
        }
        assert_eq!(
            accepts.load(Ordering::SeqCst),
            4,
            "1 次首发 + max_attempts=3 次重放"
        );
    }
}
