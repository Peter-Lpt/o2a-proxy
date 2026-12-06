//! Anthropic Messages → OpenAI Chat 请求转换（含 thinking 五态映射）。

use o2a_config::{Service, ThinkingMode};
use serde_json::{json, Map, Value};

use crate::common::{
    budget_to_effort, extract_text, extract_text_quiet, infer_thinking_style_with_model, key,
    obj_or_empty, tool_choice_any, truthy,
};

/// tool_result 的 content → 文本。文本照旧提取；非文本块（截图类图片最典型）此前被
/// 静默丢弃，这里补一条带 tool_use_id 与下标的告警。用 quiet 提取是为了让一次丢弃
/// 只报一条：`extract_text` 会逐块各报一次，且拿不到工具调用 id。
fn tool_result_text(tool_use_id: &str, content: &Value) -> String {
    let text = extract_text_quiet(content);
    let Some(blocks) = content.as_array() else {
        return text;
    };
    let dropped: Vec<String> = blocks
        .iter()
        .enumerate()
        .filter(|(_, b)| b.get("type").and_then(Value::as_str) != Some("text"))
        .map(|(i, b)| {
            format!(
                "content[{i}] type={:?}",
                b.get("type").and_then(Value::as_str)
            )
        })
        .collect();
    if !dropped.is_empty() {
        tracing::warn!(
            "[convert] tool_result(tool_use_id={tool_use_id}) 含不产生文本的块，内容被丢弃（{}）",
            dropped.join("、")
        );
    }
    text
}

/// Anthropic Messages → OpenAI chat completions。
pub fn convert_request(req: &Value, service: &Service) -> Value {
    let Some(req_obj) = req.as_object() else {
        // 非 object 的 req：引擎恒传 object，此处安全兜底
        let mut out = json!({
            "model": service.model,
            "messages": [],
            "stream": false,
        });
        if let Some(mt) = service.max_tokens {
            out["max_tokens"] = json!(mt);
        }
        return out;
    };
    let empty = Vec::new();
    let raw_messages = req_obj
        .get("messages")
        .and_then(|m| m.as_array())
        .unwrap_or(&empty);

    let mut messages: Vec<Value> = Vec::new();
    for msg in raw_messages {
        let Some(m) = msg.as_object() else {
            continue; // 非 object 的项：安全化跳过
        };
        // role：键缺失回退 "user"；键存在（含 null）原样保留（键存在语义）
        let role = m.get("role").cloned().unwrap_or(json!("user"));
        let empty_content = Value::String(String::new());
        let content = m.get("content").unwrap_or(&empty_content);

        if let Some(blocks) = content.as_array() {
            let has_tool_results = blocks
                .iter()
                .any(|b| b.get("type").and_then(|t| t.as_str()) == Some("tool_result"));
            if has_tool_results {
                // tool_result 块转 role=tool 消息；交错的 text 块按出现顺序冲刷为 user 消息
                let mut orphan_text_parts: Vec<String> = Vec::new();
                for block in blocks {
                    let Some(b) = block.as_object() else {
                        continue;
                    };
                    let btype = b.get("type").and_then(|t| t.as_str()).unwrap_or("");
                    if btype == "tool_result" {
                        if !orphan_text_parts.is_empty() {
                            messages.push(json!({
                                "role": "user",
                                "content": orphan_text_parts.join("\n"),
                            }));
                            orphan_text_parts.clear();
                        }
                        // tool_use_id 缺失时回退 block.id（键存在语义）；两者皆无才跳过
                        let tool_id = match b.get("tool_use_id") {
                            Some(v) => value_as_str_or_empty(v),
                            None => b.get("id").map(value_as_str_or_empty).unwrap_or_default(),
                        };
                        if tool_id.is_empty() {
                            // 缺 tool_use_id 无法形成合法 tool 消息（上游会 400）：跳过
                            continue;
                        }
                        let text =
                            tool_result_text(&tool_id, b.get("content").unwrap_or(&json!("")));
                        messages.push(json!({
                            "role": "tool",
                            "tool_call_id": tool_id,
                            "content": text,
                        }));
                    } else if btype == "text" {
                        // 与 tool_result 同行的文本块没有 tool_use_id，收集后作为 user 消息
                        orphan_text_parts
                            .push(b.get("text").and_then(|t| t.as_str()).unwrap_or("").into());
                    }
                }
                if !orphan_text_parts.is_empty() {
                    messages.push(json!({
                        "role": "user",
                        "content": orphan_text_parts.join("\n"),
                    }));
                }
                continue;
            }
            if role.as_str() == Some("assistant") {
                let has_tool_uses = blocks
                    .iter()
                    .any(|b| b.get("type").and_then(|t| t.as_str()) == Some("tool_use"));
                if has_tool_uses {
                    let mut text_parts: Vec<String> = Vec::new();
                    let mut tool_calls: Vec<Value> = Vec::new();
                    // 非 text/tool_use 的块（图片/文档/thinking 等）不会被转发：原先的
                    // 裸 `_ => {}` 把它们静默吞掉，这里连下标一起留痕。
                    // 其中 thinking 属于有意丢弃（不属于 OpenAI 消息形状），多轮回传时每轮都会
                    // 出现，按 info 级别留痕；真正会丢用户内容的 image/document 才升到 warn。
                    let mut dropped: Vec<String> = Vec::new();
                    let mut dropped_media = false;
                    for (i, block) in blocks.iter().enumerate() {
                        let Some(b) = block.as_object() else {
                            continue;
                        };
                        match b.get("type").and_then(|t| t.as_str()) {
                            Some("text") => text_parts
                                .push(b.get("text").and_then(|t| t.as_str()).unwrap_or("").into()),
                            Some("tool_use") => tool_calls.push(json!({
                                "id": b.get("id").cloned().unwrap_or(Value::Null),
                                "type": "function",
                                "function": {
                                    "name": b.get("name").cloned().unwrap_or(Value::Null),
                                    "arguments": serde_json::to_string(
                                        b.get("input").unwrap_or(&json!({})),
                                    )
                                    .unwrap_or_else(|_| "{}".into()),
                                },
                            })),
                            other => {
                                if matches!(other, Some("image") | Some("document")) {
                                    dropped_media = true;
                                }
                                dropped.push(format!(
                                    "下标={i} type={:?}",
                                    other.unwrap_or("<无 type>")
                                ));
                            }
                        }
                    }
                    if !dropped.is_empty() {
                        // 整条消息仍会转发（文本与 tool_use 都在），丢的只是这几个块：
                        // 一条消息只报一条，避免与消息级告警重复。
                        let detail = dropped.join("、");
                        if dropped_media {
                            tracing::warn!(
                                "[convert] role=assistant 的消息块不产生文本，图片/文档内容被丢弃（{detail}）"
                            );
                        } else {
                            tracing::info!(
                                "[convert] role=assistant 的消息块不产生文本（{detail}）"
                            );
                        }
                    }
                    let mut oai_msg = json!({"role": "assistant", "content": null});
                    if !tool_calls.is_empty() {
                        oai_msg["tool_calls"] = Value::Array(tool_calls);
                    }
                    if !text_parts.is_empty() {
                        oai_msg["content"] = Value::String(text_parts.join("\n"));
                    }
                    messages.push(oai_msg);
                    continue;
                }
            }
        }

        // 普通文本消息 - 转为纯文本（DashScope 不支持 content blocks 格式）。
        // 用 quiet 提取：块级丢弃与"整条消息未转发"由下面按消息维度二选一告警，
        // 否则纯图片消息会被 extract_text 与这里各报一次（同一次丢弃两条 WARN）。
        let text = extract_text_quiet(content);
        if text.is_empty() {
            // 纯 thinking 等空 content 消息直接跳过（部分上游拒绝空 content）；
            // 但「有块却转不出文本」（如图片专发一轮）必须留痕。
            if content.as_array().is_some_and(|blocks| !blocks.is_empty()) {
                tracing::warn!(
                    "[convert] role={} 的消息只含无法转为文本的块（图片/文档等），整条消息未转发",
                    role
                );
            }
            continue;
        }
        // 消息会转发，但同一条消息里的非文本块没有跟着过去：逐块留痕。
        // 这条与上面的"整条未转发"互斥（text 为空/非空），同一条消息只会命中一条。
        if let Some(blocks) = content.as_array() {
            for (i, b) in blocks.iter().enumerate() {
                let Some(t) = b.get("type").and_then(Value::as_str) else {
                    continue;
                };
                if t != "text" {
                    tracing::warn!(
                        "[convert] role={role} 的消息块 type={t:?} 不产生文本，内容被丢弃（下标={i}）"
                    );
                }
            }
        }
        messages.push(json!({"role": role, "content": text}));
    }

    // system：truthy 检查（空串/空列表不动），提取为纯文本插到首条
    if let Some(system) = key(req_obj, "system") {
        if truthy(system) {
            let system_content = extract_text(system);
            messages.insert(0, json!({"role": "system", "content": system_content}));
        }
    }

    let is_stream = key(req_obj, "stream").map(truthy).unwrap_or(false);

    // 模型覆盖：override_model=true 强转服务模型；false 透传客户端名（缺失/空回退）
    let client_model = req_obj
        .get("model")
        .and_then(|m| m.as_str())
        .unwrap_or("")
        .to_string();
    let model = if service.override_model {
        service.model.clone()
    } else if !client_model.is_empty() {
        client_model
    } else {
        service.model.clone()
    };

    let mut openai_req = json!({
        "model": model,
        "messages": messages,
        "stream": key(req_obj, "stream").cloned().unwrap_or(json!(false)),
    });
    // max_tokens：键存在即命中（null 保留）；缺失时仅在客户端没有用任何别名
    // 声明过输出上限（max_completion_tokens / max_output_tokens）且服务声明了
    // 上限时才补，避免客户端上限与服务上限两个字段并存。
    match key(req_obj, "max_tokens") {
        Some(v) => openai_req["max_tokens"] = v.clone(),
        None => {
            if !crate::common::client_declared_output_cap(req_obj) {
                if let Some(mt) = service.max_tokens {
                    openai_req["max_tokens"] = json!(mt);
                }
            }
        }
    }
    if is_stream {
        openai_req["stream_options"] = json!({"include_usage": true});
    }

    // 转发采样参数（子 agent 可能设置特定 temperature；键存在即复制，含 null）
    for k in ["temperature", "top_p"] {
        if let Some(v) = key(req_obj, k) {
            openai_req[k] = v.clone();
        }
    }

    // thinking 参数：按服务 thinking_mode 映射到上游（键存在即调用；null 由映射函数忽略）
    if let Some(thinking) = key(req_obj, "thinking") {
        apply_thinking_to_chat(&mut openai_req, Some(thinking), service);
    }

    // tools: Anthropic → OpenAI
    let empty_arr = Vec::new();
    let tools = req_obj
        .get("tools")
        .and_then(|t| t.as_array())
        .unwrap_or(&empty_arr);
    let mut openai_tools: Vec<Value> = Vec::new();
    for tool in tools {
        let Some(t) = tool.as_object() else {
            continue;
        };
        openai_tools.push(json!({
            "type": "function",
            "function": {
                "name": t.get("name").cloned().unwrap_or(json!("")),
                "description": t.get("description").cloned().unwrap_or(json!("")),
                "parameters": convert_tool_input(t.get("input_schema").unwrap_or(&json!({}))),
                "strict": false,
            },
        }));
    }
    if !openai_tools.is_empty() {
        openai_req["tools"] = Value::Array(openai_tools);
    }

    // tool_choice（truthy 检查：null/空串/空对象不动）
    if let Some(tc) = req_obj.get("tool_choice") {
        if truthy(tc) {
            match tc {
                Value::String(s) => match s.as_str() {
                    "any" => {
                        openai_req["tool_choice"] =
                            tool_choice_any(openai_req.get("tools").unwrap_or(&Value::Null))
                    }
                    "auto" | "none" => openai_req["tool_choice"] = tc.clone(),
                    _ => {}
                },
                Value::Object(obj) => {
                    match obj.get("type").and_then(|t| t.as_str()).unwrap_or("") {
                        "tool" => {
                            openai_req["tool_choice"] = json!({
                                "type": "function",
                                "function": {"name": obj.get("name").cloned().unwrap_or(Value::Null)},
                            });
                        }
                        "any" => {
                            openai_req["tool_choice"] =
                                tool_choice_any(openai_req.get("tools").unwrap_or(&Value::Null))
                        }
                        "auto" | "none" => openai_req["tool_choice"] = tc.clone(),
                        _ => {}
                    }
                }
                _ => {}
            }
        }
    }

    openai_req
}

/// JSON 值 → 字符串 best-effort（tool_use_id / id 取值用）。
fn value_as_str_or_empty(v: &Value) -> String {
    v.as_str().unwrap_or("").to_string()
}

/// Anthropic input_schema → OpenAI function parameters。
pub fn convert_tool_input(input_schema: &Value) -> Value {
    match input_schema {
        Value::Object(obj) => {
            let mut params = obj.clone();
            if !params.contains_key("type") {
                params.insert("type".into(), Value::String("object".into()));
            }
            Value::Object(params)
        }
        other => other.clone(),
    }
}

/// Anthropic thinking → Chat 请求参数。
pub fn apply_thinking_to_chat(chat: &mut Value, thinking: Option<&Value>, service: &Service) {
    if service.thinking_mode == ThinkingMode::None {
        return;
    }
    let Some(Value::Object(t)) = thinking else {
        return; // not thinking or not isinstance(dict)
    };
    let mut mode = service.thinking_mode;
    if mode == ThinkingMode::Auto {
        let hint = chat.get("model").and_then(|v| v.as_str()).unwrap_or("");
        mode = infer_thinking_style_with_model(service, hint);
    }
    let enabled = t.get("type").and_then(|v| v.as_str()) != Some("disabled");
    match mode {
        ThinkingMode::Passthrough => {
            // 原样保留 type 与 budget_tokens（Kimi 支持 budget 控制深度）
            let mut out = Map::new();
            out.insert(
                "type".into(),
                t.get("type").cloned().unwrap_or(json!("enabled")),
            );
            if enabled {
                if let Some(budget) = t.get("budget_tokens") {
                    if truthy(budget) {
                        out.insert("budget_tokens".into(), budget.clone());
                    }
                }
            }
            chat["thinking"] = Value::Object(out);
        }
        ThinkingMode::EnableThinking => {
            // DashScope / Qwen 兼容模式：布尔开关
            chat["enable_thinking"] = json!(enabled);
        }
        ThinkingMode::Effort => {
            // OpenAI 档位：budget → low/medium/high；enabled 无预算时 medium 兜底
            let effort = if enabled {
                budget_to_effort(t.get("budget_tokens")).or(Some("medium"))
            } else {
                None
            };
            if let Some(e) = effort {
                chat["reasoning_effort"] = json!(e);
            }
            // disabled 时 OpenAI 系无关闭语义，忽略（由模型默认决定）
        }
        ThinkingMode::Auto | ThinkingMode::None => {}
    }
}

/// OpenAI Responses reasoning（effort 档位）→ Chat 请求参数。
pub fn apply_reasoning_to_chat(chat: &mut Value, req: &Value, service: &Service) {
    if service.thinking_mode == ThinkingMode::None {
        return;
    }
    // reasoning 取值：truthy 且为 object 才采用，否则按缺失处理
    let reasoning = obj_or_empty(req.get("reasoning"));
    let mut effort: Option<&Value> = reasoning
        .and_then(|r| key(r, "effort"))
        .filter(|v| truthy(v));
    if effort.is_none() {
        effort = req.get("reasoning_effort").filter(|v| truthy(v));
    }
    let Some(effort) = effort else {
        return;
    };
    let mut mode = service.thinking_mode;
    if mode == ThinkingMode::Auto {
        let hint = chat.get("model").and_then(|v| v.as_str()).unwrap_or("");
        mode = infer_thinking_style_with_model(service, hint);
    }
    match mode {
        ThinkingMode::Effort => chat["reasoning_effort"] = effort.clone(),
        ThinkingMode::Passthrough => {
            // Responses 无 token 预算概念，effort 存在即开启思考（深度由上游默认）
            chat["thinking"] = json!({"type": "enabled"});
        }
        ThinkingMode::EnableThinking => {
            chat["enable_thinking"] = json!(true);
        }
        ThinkingMode::Auto | ThinkingMode::None => {}
    }
}
