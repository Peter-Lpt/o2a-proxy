//! SSE 流式泵共享骨架：字节读取、行切分、事件写出、错误帧、响应头。
//! 四路流式（claude 转换 / codex passthrough / codex 转换 / direct 透传）共用这段 I/O
//! 骨架；协议差异（翻译器、旁路提取、错误帧门控）留在各自的泵循环里。
//! 读取上限（首字节 / 读间隔）由 [`crate::upstream::next_chunk_bounded`] 统一施加。

use axum::body::Bytes;
use axum::http::{header, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use serde_json::{json, Value};
use tokio::sync::mpsc;

use o2a_convert::sse_event;

/// 客户端 SSE 通道（接收端被 drop = 客户端断连，send 失败 → 泵退出）。
pub(crate) type SseTx = mpsc::Sender<Result<Bytes, std::io::Error>>;

/// 泵结束语义。
pub(crate) enum PumpOutcome {
    /// 正常收尾（[DONE]/EOF/总超时）
    Completed,
    /// 流内异常（读超时/读错误）
    Error(String),
    /// 客户端断连：静默退出，取消上游
    ClientGone,
}

/// 发送一个 SSE 事件帧；false = 客户端断连。
pub(crate) async fn sse_send(tx: &SseTx, ev: &Value) -> bool {
    tx.send(Ok(Bytes::from(sse_event(ev)))).await.is_ok()
}

/// 流内错误事件（Anthropic 形状：`event: error` + `type=error`）。
pub(crate) async fn send_stream_error(tx: &SseTx, msg: &str) -> bool {
    sse_send(
        tx,
        &json!({"type": "error", "error": {"type": "api_error", "message": msg}}),
    )
    .await
}

/// 流内错误帧（OpenAI 形状：无 event 名，`data: {"error": …}`）。
/// Codex / OpenAI SDK 按体解析，不认 Anthropic 的 `type=error` 外形。
pub(crate) async fn send_openai_stream_error(tx: &SseTx, msg: &str) -> bool {
    let frame = format!(
        "data: {}\n\n",
        serde_json::json!({"error": {"message": msg, "type": "api_error"}})
    );
    tx.send(Ok(Bytes::from(frame))).await.is_ok()
}

/// 原样转发一行（补回换行符）。
pub(crate) async fn raw_line(tx: &SseTx, line: &[u8]) -> bool {
    let mut out = line.to_vec();
    out.push(b'\n');
    tx.send(Ok(Bytes::from(out))).await.is_ok()
}

/// 从行缓冲切出一个完整行（去除行尾 \n / \r\n）。无完整行返回 None，
/// 尾部不完整行留待下一个 chunk。
pub(crate) fn split_line(buf: &mut Vec<u8>) -> Option<Vec<u8>> {
    let pos = buf.iter().position(|&b| b == b'\n')?;
    let mut line: Vec<u8> = buf.drain(..=pos).collect();
    line.pop(); // \n
    if line.last() == Some(&b'\r') {
        line.pop();
    }
    Some(line)
}

/// 客户端 SSE 响应（禁缓冲 + 不缓存：缺任一环客户端会等到流结束才出字）。
pub(crate) fn sse_response(rx: mpsc::Receiver<Result<Bytes, std::io::Error>>) -> Response {
    let stream_body =
        axum::body::Body::from_stream(tokio_stream::wrappers::ReceiverStream::new(rx));
    (
        StatusCode::OK,
        [
            (
                header::CONTENT_TYPE,
                HeaderValue::from_static("text/event-stream; charset=utf-8"),
            ),
            (header::CACHE_CONTROL, HeaderValue::from_static("no-cache")),
            (
                header::HeaderName::from_static("x-accel-buffering"),
                HeaderValue::from_static("no"),
            ),
        ],
        stream_body,
    )
        .into_response()
}
