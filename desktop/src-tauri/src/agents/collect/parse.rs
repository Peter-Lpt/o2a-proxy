//! JSONL codecs. Serde skips unlisted fields (notably prompts, tool output and
//! text blocks). Only inspect the dsh stream if final usage is absent.
use super::{digest, label, Event};
use chrono::DateTime;
use serde::{Deserialize, Serialize};

#[derive(Default, Deserialize, Serialize)]
pub(super) struct State {
    pub session: String,
    pub quota: Vec<Window>,
    model: String,
    codex_pair: Option<Usage>,
    codex_total: Option<Usage>,
    dsh_attempt: Option<(u64, u64, usize)>,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Window {
    pub label: String,
    pub updated_at: i64,
    used_percent: f64,
    reset_at: i64,
}

#[derive(Clone, Copy, Default, Deserialize, Serialize, PartialEq)]
#[serde(default)]
struct Usage {
    #[serde(alias = "input", alias = "inputTokens")]
    input_tokens: i64,
    #[serde(alias = "output", alias = "outputTokens")]
    output_tokens: i64,
    #[serde(
        alias = "cacheRead",
        alias = "cacheReadTokens",
        alias = "cached_input_tokens"
    )]
    cache_read_input_tokens: i64,
    #[serde(
        alias = "cacheWrite",
        alias = "cacheWriteTokens",
        alias = "cache_write_input_tokens"
    )]
    cache_creation_input_tokens: i64,
    #[serde(alias = "totalTokens")]
    total_tokens: i64,
}
impl Usage {
    fn delta(self, previous: Self) -> Self {
        Self {
            input_tokens: self.input_tokens.saturating_sub(previous.input_tokens),
            output_tokens: self.output_tokens.saturating_sub(previous.output_tokens),
            cache_read_input_tokens: self
                .cache_read_input_tokens
                .saturating_sub(previous.cache_read_input_tokens),
            cache_creation_input_tokens: self
                .cache_creation_input_tokens
                .saturating_sub(previous.cache_creation_input_tokens),
            total_tokens: self.total_tokens.saturating_sub(previous.total_tokens),
        }
    }
}

fn identifier(s: &str) -> String {
    if s.len() <= 128
        && !s.starts_with("sk-")
        && s.bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"-_".contains(&c))
    {
        s.to_owned()
    } else {
        String::new()
    }
}

#[derive(Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
struct Row {
    #[serde(rename = "type")]
    kind: String,
    id: String,
    timestamp: String,
    session_id: String,
    message: Option<Message>,
}

#[derive(Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
struct Message {
    id: String,
    role: String,
    model: String,
    usage: Option<Usage>,
    response_id: Option<String>,
    source: Option<Route>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Route {
    model: Option<String>,
    replay_state: Option<Replay>,
}
#[derive(Deserialize)]
struct Replay {
    response: Option<Response>,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Response {
    response_id: Option<String>,
}

// Pi embeds the estimated USD charge in usage. The other codecs don't use it.
#[derive(Deserialize)]
struct PiCost {
    message: CostMessage,
}
#[derive(Deserialize)]
struct CostMessage {
    usage: CostUsage,
}
#[derive(Deserialize)]
struct CostUsage {
    cost: Cost,
}
#[derive(Deserialize)]
struct Cost {
    total: f64,
}

#[derive(Deserialize)]
struct Dsh {
    #[serde(rename = "type")]
    kind: String,
    #[serde(default)]
    time: i64,
    #[serde(default)]
    data: Data,
}
#[derive(Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
struct Data {
    model: Option<String>,
    turn: Option<u64>,
    step: Option<u64>,
    message: Option<Message>,
    usage: Option<Usage>,
    llm_stream_call: Option<bool>,
    compaction_id: Option<String>,
}
#[derive(Deserialize)]
struct StreamRow {
    data: Stream,
}
#[derive(Deserialize)]
struct Stream {
    #[serde(deserialize_with = "last_usage")]
    stream: Option<Usage>,
}
fn last_usage<'de, D: serde::Deserializer<'de>>(decoder: D) -> Result<Option<Usage>, D::Error> {
    struct Last;
    impl<'de> serde::de::Visitor<'de> for Last {
        type Value = Option<Usage>;
        fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
            f.write_str("array of stream fragments")
        }
        fn visit_seq<A: serde::de::SeqAccess<'de>>(
            self,
            mut seq: A,
        ) -> Result<Self::Value, A::Error> {
            let mut last = None;
            while let Some(piece) = seq.next_element::<Piece>()? {
                if let Some(c) = piece.chunk.filter(|c| c.kind == "usage") {
                    last = c.usage
                }
            }
            Ok(last)
        }
    }
    decoder.deserialize_seq(Last)
}
#[derive(Deserialize)]
struct Piece {
    chunk: Option<Chunk>,
}
#[derive(Deserialize)]
struct Chunk {
    #[serde(rename = "type")]
    kind: String,
    usage: Option<Usage>,
}

#[derive(Deserialize)]
struct Codex {
    #[serde(rename = "type")]
    kind: String,
    timestamp: String,
    payload: Payload,
}
#[derive(Deserialize, Default)]
#[serde(default)]
struct Payload {
    #[serde(rename = "type")]
    kind: String,
    id: Option<String>,
    thread_id: Option<String>,
    model: Option<String>,
    thread_settings: Option<Settings>,
    usage: Option<Usage>,
    response_id: Option<String>,
    info: Option<Info>,
    rate_limits: Option<Limits>,
}
#[derive(Deserialize)]
struct Settings {
    model: Option<String>,
}
#[derive(Deserialize)]
struct Info {
    model: Option<String>,
    last_token_usage: Option<Usage>,
    total_token_usage: Option<Usage>,
}
#[derive(Deserialize)]
struct Limits {
    limit_id: Option<String>,
    primary: Option<Limit>,
    secondary: Option<Limit>,
}
#[derive(Deserialize)]
struct Limit {
    used_percent: Option<f64>,
    window_minutes: Option<u64>,
    resets_at: Option<i64>,
}

fn timestamp(s: &str) -> i64 {
    DateTime::parse_from_rfc3339(s)
        .map(|d| d.timestamp())
        .unwrap_or_default()
}
fn prefix(line: &[u8], types: &[&str]) -> bool {
    line.trim_ascii_start()
        .strip_prefix(br#"{"type":""#)
        .is_none_or(|suffix| {
            types
                .iter()
                .any(|k| suffix.starts_with(k.as_bytes()) && suffix.get(k.len()) == Some(&b'"'))
        })
}

impl State {
    fn event(
        &self,
        kind: &str,
        time: i64,
        key: &str,
        model: &str,
        response: &str,
        u: Usage,
    ) -> Event {
        let mut ev = Event {
            id: digest(format!("{kind}|{key}")),
            model: label(if model.is_empty() { &self.model } else { model }),
            session: self.session.clone(),
            timestamp: time,
            request_id: identifier(response),
            input: u.input_tokens,
            output: u.output_tokens,
            read: u.cache_read_input_tokens,
            write: u.cache_creation_input_tokens,
            calls: 1,
            ..Default::default()
        };
        if kind == "codex" {
            ev.input = ev.input.saturating_sub(ev.read);
            if u.total_tokens == 0
                || u.total_tokens <= u.input_tokens.saturating_add(u.output_tokens)
            {
                ev.input = ev.input.saturating_sub(ev.write)
            }
        }
        ev
    }
    pub fn parse(&mut self, kind: &str, line: &[u8], events: &mut Vec<Event>) -> bool {
        if line.trim_ascii_start().is_empty() {
            return true;
        }
        match kind {
            "dsh" => self.dsh(line, events),
            "codex" => self.codex(line, events),
            "openclaw" => self.message("pi", line, events),
            "workbuddy" | "kimi" | "qwen" | "gemini" => {
                super::extra::line(kind, line, &self.session, events)
            }
            "pi" | "claude" => self.message(kind, line, events),
            _ => false,
        }
    }
    fn message(&mut self, kind: &str, line: &[u8], events: &mut Vec<Event>) -> bool {
        if !prefix(line, &["session", "message", "assistant"]) {
            return true;
        }
        let Ok(row) = serde_json::from_slice::<Row>(line) else {
            return false;
        };
        if kind == "pi" && row.kind == "session" && !row.id.is_empty() {
            self.session = digest(&row.id)
        }
        if kind == "claude" && !row.session_id.is_empty() {
            self.session = digest(&row.session_id)
        }
        if row.kind != if kind == "pi" { "message" } else { "assistant" } {
            return true;
        }
        let Some(m) = row.message else { return true };
        if m.role != "assistant" {
            return true;
        }
        let Some(usage) = m.usage else { return true };
        let (id, response) = if kind == "pi" {
            (
                format!("{}|{}", row.id, row.timestamp),
                m.response_id.unwrap_or_default(),
            )
        } else {
            (m.id.clone(), m.id)
        };
        if id.is_empty() {
            return false;
        }
        let mut ev = self.event(
            kind,
            timestamp(&row.timestamp),
            &id,
            &m.model,
            &response,
            usage,
        );
        if kind == "pi" {
            ev.cost = serde_json::from_slice::<PiCost>(line)
                .ok()
                .map(|p| p.message.usage.cost.total)
                .filter(|n| *n > 0.0);
        }
        if ev.valid() {
            events.push(ev)
        }
        true
    }
    fn dsh(&mut self, line: &[u8], events: &mut Vec<Event>) -> bool {
        if !prefix(
            line,
            &[
                "request/context",
                "assistant/message",
                "assistant/attempt",
                "compaction/summary",
                "llm/retry-started",
                "session/end-seed",
            ],
        ) {
            return true;
        }
        let Ok(row) = serde_json::from_slice::<Dsh>(line) else {
            return false;
        };
        let d = row.data;
        let summary = row.kind == "compaction/summary";
        match row.kind.as_str() {
            "request/context" => {
                self.model = label(&d.model.unwrap_or_default());
                return true;
            }
            "session/end-seed" | "llm/retry-started" => {
                self.dsh_attempt = None;
                return true;
            }
            "assistant/message" | "assistant/attempt" => {}
            "compaction/summary" if d.llm_stream_call != Some(false) => {}
            _ => return true,
        }
        let Some(usage) = d
            .usage
            .or_else(|| serde_json::from_slice::<StreamRow>(line).ok()?.data.stream)
        else {
            return true;
        };
        let m = d.message.unwrap_or_default();
        let route = m.source.as_ref();
        let model = route
            .and_then(|r| r.model.as_deref())
            .or(d.model.as_deref())
            .unwrap_or_default();
        let response = route
            .and_then(|r| r.replay_state.as_ref())
            .and_then(|r| r.response.as_ref())
            .and_then(|r| r.response_id.as_deref())
            .unwrap_or_default();
        let slot = d.turn.zip(d.step);
        let id = if summary {
            d.compaction_id.unwrap_or_default()
        } else {
            m.id
        };
        let key = if id.is_empty() {
            format!(
                "{}:{response}:{}:{slot:?}:{summary}",
                self.session, row.time
            )
        } else {
            id
        };
        let ev = self.event("dsh", row.time / 1000, &key, model, response, usage);
        if !ev.valid() {
            return true;
        }
        if usage.total_tokens != 0
            && usage.total_tokens != ev.input + ev.read + ev.write + ev.output
        {
            return false;
        }
        if !summary {
            if let Some((turn, step, n)) = self.dsh_attempt.take() {
                if slot == Some((turn, step)) && n < events.len() {
                    events[n] = ev;
                    self.dsh_attempt = Some((turn, step, n));
                    return true;
                }
            }
            if row.kind == "assistant/attempt" {
                self.dsh_attempt = slot.map(|(t, s)| (t, s, events.len()));
            }
        }
        events.push(ev);
        true
    }
    fn codex(&mut self, line: &[u8], events: &mut Vec<Event>) -> bool {
        // Rollout rows start with timestamp, optional ordinal, then type.
        let head = &line[..line.len().min(256)];
        if head.windows(15).any(|w| w == b"\"response_item\"") {
            return true;
        }
        let Ok(row) = serde_json::from_slice::<Codex>(line) else {
            return false;
        };
        let d = row.payload;
        let ts = timestamp(&row.timestamp);
        let (usage, response, key) = match row.kind.as_str() {
            "session_meta" => {
                if let Some(id) = d.id.or(d.thread_id) {
                    self.session = digest(id)
                }
                return true;
            }
            "turn_context" => {
                self.model = label(&d.model.unwrap_or_default());
                return true;
            }
            "token_usage_record" => {
                let Some(usage) = d.usage else { return true };
                if let Some(m) = d.model {
                    self.model = label(&m)
                }
                self.codex_pair = Some(usage);
                if d.thread_id.is_some_and(|t| digest(t) != self.session) {
                    return true;
                }
                let response = d.response_id.unwrap_or_default();
                let key = if response.is_empty() {
                    format!("{}|{}", self.session, row.timestamp)
                } else {
                    response.clone()
                };
                (usage, response, key)
            }
            "event_msg" if d.kind == "thread_settings_applied" => {
                if let Some(m) = d.thread_settings.and_then(|s| s.model) {
                    self.model = label(&m)
                }
                return true;
            }
            "event_msg" if d.kind == "token_count" => {
                if let Some(limits) = d.rate_limits {
                    let id = label(&limits.limit_id.unwrap_or_else(|| "codex".into()));
                    for (name, limit) in [("主窗口", limits.primary), ("次窗口", limits.secondary)]
                    {
                        let Some(Limit {
                            used_percent: Some(p),
                            window_minutes,
                            resets_at,
                        }) = limit
                        else {
                            continue;
                        };
                        if !(0.0..=100.0).contains(&p) || ts <= 0 {
                            continue;
                        }
                        let window = match window_minutes {
                            Some(n) if n % 1440 == 0 => format!("{} 天", n / 1440),
                            Some(n) if n % 60 == 0 => format!("{} 小时", n / 60),
                            Some(n) => format!("{n} 分钟"),
                            None => name.into(),
                        };
                        let label = format!("{id} · {window}");
                        self.quota.retain(|q| q.label != label);
                        if self.quota.len() >= 16 {
                            self.quota.remove(0);
                        }
                        self.quota.push(Window {
                            label,
                            used_percent: p,
                            updated_at: ts,
                            reset_at: resets_at.unwrap_or_default(),
                        });
                    }
                }
                let Some(info) = d.info else { return true };
                if let Some(m) = info.model.or(d.model) {
                    self.model = label(&m)
                }
                let previous = self.codex_total;
                let paired = self.codex_pair.take();
                if let Some(total) = info.total_token_usage {
                    if Some(total) == previous {
                        return true;
                    }
                    self.codex_total = Some(total);
                }
                let Some(usage) = info.last_token_usage.or_else(|| {
                    info.total_token_usage
                        .map(|t| t.delta(previous.unwrap_or_default()))
                }) else {
                    return true;
                };
                if paired.is_some_and(|p| {
                    p.input_tokens == usage.input_tokens
                        && p.output_tokens == usage.output_tokens
                        && p.cache_read_input_tokens == usage.cache_read_input_tokens
                }) {
                    return true;
                }
                let key = format!(
                    "{}|{}|{}",
                    row.timestamp,
                    usage.input_tokens,
                    info.total_token_usage.unwrap_or_default().total_tokens
                );
                (usage, String::new(), key)
            }
            _ => return true,
        };
        let ev = self.event("codex", ts, &key, "", &response, usage);
        if ev.valid() {
            events.push(ev)
        }
        true
    }
}
