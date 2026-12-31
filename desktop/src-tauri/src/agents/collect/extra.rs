use super::{digest, is_log, label, Event, Index, MAX_EVENTS, MIB};
use serde_json::Value;
use std::{
    fs::File,
    io::{self, Read},
    path::Path,
};

pub(super) fn accepts(kind: &str, path: &Path) -> bool {
    let parent = path
        .parent()
        .and_then(Path::file_name)
        .and_then(|p| p.to_str());
    let ext = path.extension().and_then(|s| s.to_str());
    match kind {
        "antigravity" => ext == Some("db"),
        "gemini" => parent == Some("chats") && matches!(ext, Some("json" | "jsonl")),
        "qwen" => parent == Some("chats") && is_log(path),
        "kimi" => path.ends_with("wire.jsonl"),
        "openclaw" => parent == Some("sessions") && is_log(path),
        _ => is_log(path),
    }
}
pub(super) fn gemini(path: &Path, idx: &mut Index, bytes: &mut u64) -> io::Result<()> {
    let mut buf = Vec::new();
    File::open(path)?.take(16 * MIB + 1).read_to_end(&mut buf)?;
    *bytes += buf.len() as u64;
    if buf.len() as u64 > 16 * MIB {
        return Err(io::Error::other("large session"));
    }
    let doc: Value = serde_json::from_slice(&buf)?;
    let messages = doc["messages"]
        .as_array()
        .ok_or_else(|| io::Error::other("no messages"))?;
    if messages.len() > MAX_EVENTS {
        return Err(io::Error::other("too many messages"));
    }
    let session = digest(
        doc["sessionId"]
            .as_str()
            .unwrap_or_else(|| path.to_str().unwrap_or_default()),
    );
    *idx = Index::default();
    for m in messages {
        if let Some(e) = event("gemini", m, &session) {
            idx.events.push(e)
        }
    }
    Ok(())
}
pub(super) fn line(kind: &str, line: &[u8], session: &str, events: &mut Vec<Event>) -> bool {
    let Ok(row) = serde_json::from_slice::<Value>(line) else {
        return false;
    };
    if let Some(e) = event(kind, &row, session) {
        events.push(e)
    }
    true
}
fn event(kind: &str, r: &Value, fallback: &str) -> Option<Event> {
    let pd = &r["providerData"];
    let msg = &r["message"];
    let session = r["sessionId"]
        .as_str()
        .map(digest)
        .unwrap_or_else(|| fallback.into());
    let t = if kind == "kimi" {
        &r["time"]
    } else {
        &r["timestamp"]
    };
    let timestamp = if let Some(n) = t.as_i64() {
        if n > 1_000_000_000_000 {
            n / 1000
        } else {
            n
        }
    } else {
        chrono::DateTime::parse_from_rfc3339(t.as_str()?)
            .ok()?
            .timestamp()
    };
    let model = [
        &pd["model"],
        &pd["requestModelId"],
        &r["model"],
        &msg["model"],
        &r["modelName"],
    ]
    .into_iter()
    .find_map(Value::as_str)
    .unwrap_or_default();
    let id = [
        &r["uuid"],
        &r["id"],
        &msg["id"],
        &pd["messageId"],
        &pd["traceId"],
    ]
    .into_iter()
    .find_map(Value::as_str)
    .map(str::to_string)
    .unwrap_or_else(|| digest(r.to_string()));
    let mut e = Event {
        id: digest(format!("{kind}:{session}:{id}")),
        timestamp,
        session,
        model: label(model),
        ..Default::default()
    };
    let n = |v: &Value| v.as_i64().unwrap_or_default();
    match kind {
        "kimi" if r["type"] == "usage.record" => {
            let u = &r["usage"];
            e.missing = [
                "inputOther",
                "output",
                "inputCacheRead",
                "inputCacheCreation",
            ]
            .map(|k| !u[k].is_i64());
            e.input = n(&u["inputOther"]);
            e.output = n(&u["output"]);
            e.read = n(&u["inputCacheRead"]);
            e.write = n(&u["inputCacheCreation"]);
        }
        "workbuddy" if !matches!(r["role"].as_str(), Some("user" | "system" | "tool")) => {
            let u = &msg["usage"];
            let raw = &pd["rawUsage"];
            let usage = &pd["usage"];
            let (input, output, read) = if u["input_tokens"].is_number() {
                e.missing = [
                    false,
                    !u["output_tokens"].is_i64(),
                    !u["cache_read_input_tokens"].is_i64(),
                    !u["cache_creation_input_tokens"].is_i64(),
                ];
                e.write = n(&u["cache_creation_input_tokens"]);
                (
                    n(&u["input_tokens"]),
                    n(&u["output_tokens"]),
                    n(&u["cache_read_input_tokens"]),
                )
            } else if raw["prompt_tokens"].is_number() {
                e.missing = [
                    false,
                    !raw["completion_tokens"].is_i64(),
                    !raw["prompt_cache_hit_tokens"].is_i64(),
                    true,
                ];
                (
                    n(&raw["prompt_tokens"]),
                    n(&raw["completion_tokens"]),
                    n(&raw["prompt_cache_hit_tokens"]),
                )
            } else {
                (
                    {
                        e.missing = [
                            !usage["inputTokens"].is_i64(),
                            !usage["outputTokens"].is_i64(),
                            !usage["inputTokensDetails"].is_array(),
                            true,
                        ];
                        n(&usage["inputTokens"])
                    },
                    n(&usage["outputTokens"]),
                    usage["inputTokensDetails"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .map(|v| n(&v["cached_tokens"]))
                        .fold(0i64, i64::saturating_add),
                )
            };
            // WorkBuddy reports the gross input count, including cached tokens.
            e.read = read.min(input);
            e.input = input.checked_sub(e.read)?.checked_sub(e.write)?;
            e.output = output;
        }
        "qwen" if r["type"] == "assistant" => {
            let u = &r["usageMetadata"];
            let prompt = n(&u["promptTokenCount"]);
            e.read = n(&u["cachedContentTokenCount"]);
            e.input = prompt.checked_sub(e.read)?;
            let candidates = n(&u["candidatesTokenCount"]);
            let total = n(&u["totalTokenCount"]);
            e.missing = [
                !u["promptTokenCount"].is_i64(),
                total == 0 && !u["candidatesTokenCount"].is_i64(),
                !u["cachedContentTokenCount"].is_i64(),
                true,
            ];
            e.output = if total > 0 {
                total.checked_sub(prompt)?.max(candidates)
            } else {
                candidates
            };
        }
        "gemini" if r["type"] == "gemini" => {
            let u = &r["tokens"];
            e.missing = [
                !u["input"].is_i64(),
                !u["output"].is_i64(),
                !u["cached"].is_i64(),
                true,
            ];
            e.read = n(&u["cached"]);
            e.input = n(&u["input"]).checked_sub(e.read)?;
            e.output = n(&u["output"]).checked_add(n(&u["thoughts"]))?;
        }
        _ => return None,
    }
    e.valid().then_some(e)
}
