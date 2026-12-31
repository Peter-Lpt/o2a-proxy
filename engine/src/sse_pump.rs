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

// Bound backpressure when a client leaves the socket open without reading.
const SEND_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(60);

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
    tx.send_timeout(Ok(Bytes::from(sse_event(ev))), SEND_TIMEOUT)
        .await
        .is_ok()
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
///
/// 体里同时带 `type: "error"`：Responses 协议的事件约定是靠顶层 `type` 分派的
/// （`{"type":"error","error":{…}}`），只带 `error` 的帧会被按事件类型读取的客户端
/// （Codex/Responses）当成未知事件忽略，中流错误因此不可见。原有的 `error` 对象
/// 一个字都没改，按 `error.message` 读的 OpenAI SDK 读法继续成立——两种读法都能认。
pub(crate) async fn send_openai_stream_error(tx: &SseTx, msg: &str) -> bool {
    let frame = format!(
        "data: {}\n\n",
        serde_json::json!({"type": "error", "error": {"message": msg, "type": "api_error"}})
    );
    tx.send_timeout(Ok(Bytes::from(frame)), SEND_TIMEOUT)
        .await
        .is_ok()
}

/// 原样转发一行（补回换行符）。
pub(crate) async fn raw_line(tx: &SseTx, line: &[u8]) -> bool {
    let mut out = line.to_vec();
    out.push(b'\n');
    tx.send_timeout(Ok(Bytes::from(out)), SEND_TIMEOUT)
        .await
        .is_ok()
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

#[cfg(test)]
mod tests {
    use super::*;

    /// 中流错误帧必须两种读法都成立：Responses 事件分派读顶层 `type`，
    /// OpenAI SDK 读 `error.message`。修复前帧体只有 `error`，前一种读法读不到，
    /// 按事件类型解析的客户端会把错误帧当未知事件忽略。
    #[tokio::test]
    async fn openai_stream_error_frame_carries_type_and_error() {
        let (tx, mut rx) = mpsc::channel::<Result<Bytes, std::io::Error>>(4);
        assert!(send_openai_stream_error(&tx, "upstream read failed: boom").await);
        drop(tx);
        let frame = rx.recv().await.unwrap().unwrap();
        let text = String::from_utf8(frame.to_vec()).unwrap();
        let body = text
            .strip_prefix("data: ")
            .unwrap_or_else(|| panic!("错误帧必须是 data: 帧: {text}"));
        let v: Value = serde_json::from_str(body.trim()).unwrap();
        // 新增的事件类型字段（Responses 读法）
        assert_eq!(v["type"], "error");
        // 既有字段原样保留（OpenAI SDK 读法）
        assert_eq!(v["error"]["type"], "api_error");
        assert_eq!(v["error"]["message"], "upstream read failed: boom");
        // 顶层只有 type 与 error，没有夹带别的字段
        assert_eq!(v.as_object().unwrap().len(), 2, "{v}");
    }
}
