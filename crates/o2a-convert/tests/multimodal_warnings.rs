//! 多模态内容丢弃的可见性契约：
//! - `tool_result.content[]` 里的图片（Claude Code 截图类工具结果的形状）与 assistant
//!   消息里的非文本块，都不得静默丢弃；
//! - 同一次丢弃只留一条 WARN（纯图片消息此前会"块级 + 整条"各报一条）；
//! - 只加可见性：转发内容与过滤决定保持不变。
//!
//! 日志捕获不依赖 tracing-subscriber（o2a-convert 没有这个依赖，测试也不引入新依赖）：
//! 这里实现一个最小 Subscriber，只收集事件消息，用 `set_default` 安装到当前线程作用域
//! （与 engine 的 capture_logs 同一手法，但是本 crate 自己的局部实现）。

use std::sync::{Arc, Mutex};

use o2a_config::{Service, ThinkingMode};
use o2a_convert::{convert_request, extract_text};
use serde_json::{json, Value};
use tracing::field::{Field, Visit};
use tracing::span::{Attributes, Id, Record};
use tracing::{Event, Metadata, Subscriber};

mod common;
use common::make_service;

/// 事件缓冲：(级别, 消息)。
#[derive(Clone, Default)]
struct LogBuffer(Arc<Mutex<Vec<(String, String)>>>);

impl LogBuffer {
    fn clear(&self) {
        self.0.lock().unwrap().clear();
    }

    fn push(&self, level: String, msg: String) {
        self.0.lock().unwrap().push((level, msg));
    }

    fn warns(&self) -> Vec<String> {
        self.0
            .lock()
            .unwrap()
            .iter()
            .filter(|(lvl, _)| lvl == "WARN")
            .map(|(_, msg)| msg.clone())
            .collect()
    }
}

/// 最小 Subscriber：只关心事件消息文本，其余生命周期钩子都是空实现。
struct Collector(LogBuffer);

impl Subscriber for Collector {
    fn enabled(&self, _metadata: &Metadata<'_>) -> bool {
        true
    }

    fn new_span(&self, _span: &Attributes<'_>) -> Id {
        Id::from_u64(1)
    }

    fn record(&self, _span: &Id, _values: &Record<'_>) {}

    fn record_follows_from(&self, _span: &Id, _follows: &Id) {}

    fn event(&self, event: &Event<'_>) {
        struct Msg(Option<String>);
        impl Visit for Msg {
            fn record_debug(&mut self, field: &Field, value: &dyn std::fmt::Debug) {
                if field.name() == "message" {
                    self.0 = Some(format!("{value:?}"));
                }
            }
            fn record_str(&mut self, field: &Field, value: &str) {
                if field.name() == "message" {
                    self.0 = Some(value.to_string());
                }
            }
        }
        let mut v = Msg(None);
        event.record(&mut v);
        if let Some(msg) = v.0 {
            self.0.push(event.metadata().level().to_string(), msg);
        }
    }

    fn enter(&self, _span: &Id) {}

    fn exit(&self, _span: &Id) {}
}

fn install() -> (LogBuffer, tracing::subscriber::DefaultGuard) {
    let buf = LogBuffer::default();
    let guard = tracing::subscriber::set_default(Collector(buf.clone()));
    (buf, guard)
}

fn image_block() -> Value {
    json!({"type": "image", "source": {"type": "base64", "media_type": "image/png", "data": "aGk="}})
}

fn service() -> Service {
    make_service(
        "https://api.example.com/v1",
        "qwen-plus",
        ThinkingMode::None,
    )
}

#[test]
fn multimodal_drops_are_visible_and_not_duplicated() {
    let svc = service();
    let (logs, _guard) = install();

    // 1) 纯图片消息：整条不转发，且只报一条告警（修复前"块级丢弃"与"整条未转发"各报一条）
    let out = convert_request(
        &json!({"messages": [{"role": "user", "content": [image_block()]}]}),
        &svc,
    );
    let warns = logs.warns();
    assert_eq!(warns.len(), 1, "纯图片消息应只报一条告警：{warns:?}");
    assert!(warns[0].contains("整条消息未转发"), "{warns:?}");
    assert!(
        out["messages"].as_array().unwrap().is_empty(),
        "整条消息未转发的行为不变：{out}"
    );

    // 2) 文本 + 图片：消息照常转发，被丢的图片要留痕（含下标），且只一条
    logs.clear();
    let out = convert_request(
        &json!({"messages": [{"role": "user", "content": [
            {"type": "text", "text": "看这个"}, image_block()
        ]}]}),
        &svc,
    );
    let warns = logs.warns();
    assert_eq!(warns.len(), 1, "{warns:?}");
    assert!(
        warns[0].contains("image") && warns[0].contains("下标=1"),
        "{warns:?}"
    );
    assert_eq!(out["messages"][0]["content"], "看这个");

    // 3) tool_result.content[] 里的图片：此前只收 text、图片静默丢弃
    logs.clear();
    let out = convert_request(
        &json!({"messages": [{"role": "user", "content": [
            {"type": "tool_result", "tool_use_id": "toolu_1", "content": [image_block()]}
        ]}]}),
        &svc,
    );
    let warns = logs.warns();
    assert_eq!(warns.len(), 1, "{warns:?}");
    assert!(warns[0].contains("tool_use_id=toolu_1"), "{warns:?}");
    assert!(warns[0].contains("image"), "{warns:?}");
    assert_eq!(out["messages"][0]["role"], "tool");
    assert_eq!(out["messages"][0]["content"], "");

    // 4) assistant(tool_use + 图片)：裸 `_ => {}` 分支同样不得静默
    logs.clear();
    let out = convert_request(
        &json!({"messages": [{"role": "assistant", "content": [
            {"type": "text", "text": "调工具"},
            {"type": "tool_use", "id": "toolu_2", "name": "f", "input": {}},
            image_block(),
        ]}]}),
        &svc,
    );
    let warns = logs.warns();
    assert_eq!(warns.len(), 1, "{warns:?}");
    assert!(
        warns[0].contains("role=assistant") && warns[0].contains("下标=2"),
        "{warns:?}"
    );
    assert_eq!(
        out["messages"][0]["tool_calls"].as_array().unwrap().len(),
        1
    );

    // 5) 公共 API `extract_text` 的 tool_result 分支：直接喂消息级 content 也要留痕
    logs.clear();
    let _ = extract_text(&json!([{"type": "tool_result", "tool_use_id": "toolu_3",
                                  "content": [{"type": "document", "source": {}}]}]));
    let warns = logs.warns();
    assert_eq!(warns.len(), 1, "{warns:?}");
    assert!(
        warns[0].contains("toolu_3") && warns[0].contains("document"),
        "{warns:?}"
    );
}
