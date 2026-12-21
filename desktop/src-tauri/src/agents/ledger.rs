//! One row per billable event until reconciliation. Grouping happens last.
use super::{collect::Event, Source};
use chrono::{Local, NaiveDate, NaiveDateTime, TimeZone};
use serde::Serialize;
use serde_json::Value;
use std::{
    collections::{HashMap, HashSet},
    fs,
    io::{BufRead, BufReader, Read},
    path::{Path, PathBuf},
    time::SystemTime,
};

#[derive(Clone, Default, Eq, PartialEq, Hash, Serialize)]
struct PathKey {
    day: String,
    agent: String,
    service: String,
    account: String,
    model: String,
    requested: String,
    via: String,
    route: String,
    entry: bool,
    origin: &'static str,
    reason: &'static str,
    currency: String,
    #[serde(skip)]
    priced: bool,
}
#[derive(Clone, Default, Serialize)]
pub struct Flow {
    #[serde(flatten)]
    key: PathKey,
    requests: i64,
    failed: i64,
    calls: Option<i64>,
    input: i64,
    output: i64,
    read: i64,
    write: i64,
    tokens: i64,
    cost: Option<f64>,
    speed: Option<f64>,
    #[serde(skip)]
    seconds: f64,
    #[serde(rename = "timedOutput")]
    timed_output: i64,
}
#[derive(Clone, Default)]
pub struct Proxy {
    row: Flow,
    time: i64,
    response: String,
    request: String,
    id: String,
    conflict: bool,
}
fn field<'a>(r: &'a Value, name: &str) -> &'a str {
    r[name].as_str().unwrap_or_default()
}
fn timestamp(r: &Value) -> Option<i64> {
    let stamp = field(r, "timestamp");
    if let Ok(t) = chrono::DateTime::parse_from_rfc3339(stamp) {
        return Some(t.timestamp());
    }
    let t = NaiveDateTime::parse_from_str(stamp, "%Y-%m-%dT%H:%M:%S%.f").ok()?;
    Local
        .from_local_datetime(&t)
        .earliest()
        .map(|v| v.timestamp())
}
#[derive(Default)]
struct Pricing {
    book: Value,
    currency: String,
    names: HashMap<String, String>,
    subscriptions: HashSet<String>,
    entry: String,
}
impl Pricing {
    fn event(&self, r: &Value, day: &str, running: &mut HashMap<String, i64>) -> Proxy {
        let s = |k| field(r, k).to_owned();
        let n = |k: &str| {
            r[k].as_i64()
                .unwrap_or_default()
                .clamp(0, 1_000_000_000_000)
        };
        let account = s("account");
        let service = match field(r, "service_id") {
            "__entry__" => self.entry.clone(),
            v => v.to_string(),
        };
        let no_cost = r["no_cost"]
            .as_bool()
            .unwrap_or_else(|| self.subscriptions.contains(&service));
        let cum = running.entry(account.clone()).or_default();
        let mut row = Flow {
            requests: 1,
            failed: i64::from(field(r, "status") == "error" || !r["error"].is_null()),
            calls: r["upstream_calls"].as_i64(),
            input: n("input_tokens"),
            read: n("cache_read_tokens"),
            write: n("cache_write_tokens"),
            output: n("output_tokens"),
            ..Default::default()
        };
        row.tokens = row.input + row.read + row.write + row.output;
        let value = o2a_stats::replay_cost_opt(
            r,
            &o2a_stats::ReplayCtx {
                account: &account,
                account_name: self.names.get(&account).map(String::as_str).unwrap_or(""),
                service_id: &service,
                cumulative_tokens: *cum,
                no_cost,
                pricing: &self.book,
            },
        );
        *cum += row.tokens;
        row.cost = value.filter(|cost| cost.is_finite());
        let conflict = r["agent_conflict"].as_bool().unwrap_or(false);
        let agent = if conflict {
            String::new()
        } else {
            s("agent_id")
        };
        let first = |keys: &[&str]| {
            keys.iter()
                .map(|k| field(r, k))
                .find(|v| !v.is_empty())
                .unwrap_or("")
                .to_string()
        };
        row.key = PathKey {
            day: day.into(),
            entry: match field(r, "route_kind") {
                "service" => false,
                "reuse" | "direct" => true,
                _ => service == self.entry || service == o2a_config::ENTRY_SERVICE_ID,
            },
            service,
            account,
            model: first(&["response_model", "upstream_model", "model"]),
            requested: first(&["client_model", "model"]),
            via: s("route_service_id"),
            route: s("route_kind"),
            reason: if conflict {
                "来源冲突"
            } else if agent.is_empty() {
                "未识别"
            } else {
                "客户端标签推断"
            },
            agent,
            origin: "proxy",
            currency: self.currency.clone(),
            priced: row.cost.is_some(),
        };
        if let Some(speed) = o2a_stats::output_tokens_per_sec(
            r["duration_ms"].as_f64().unwrap_or_default(),
            r["first_token_ms"].as_f64(),
            row.output,
        ) {
            row.seconds = row.output as f64 / speed;
            row.timed_output = row.output;
        }
        Proxy {
            time: timestamp(r).unwrap_or(0),
            response: s("response_id"),
            request: s("request_id"),
            id: s("event_id"),
            conflict,
            row,
        }
    }
}

#[derive(Default)]
pub struct Index {
    files: HashMap<PathBuf, Day>,
    config: Vec<(PathBuf, u64, Option<SystemTime>)>,
}
struct Day {
    guard: String,
    stamp: Option<SystemTime>,
    len: u64,
    position: u64,
    rows: Vec<Proxy>,
    bad: usize,
    before: HashMap<String, i64>,
    after: HashMap<String, i64>,
}
impl Index {
    // Only newly appended lines are decoded. Recompute later days if a monthly tier seed changes.
    pub fn load(
        &mut self,
        dir: &Path,
        config: &Path,
        price: &Path,
        entry: String,
        warnings: &mut Vec<String>,
    ) -> Vec<Proxy> {
        let sig = [config, price].map(|p| {
            let m = p.metadata().ok();
            (
                p.to_owned(),
                m.as_ref().map_or(0, fs::Metadata::len),
                m.and_then(|v| v.modified().ok()),
            )
        });
        if self.config != sig {
            self.files.clear();
            self.config = sig.to_vec()
        }
        let book = super::read_json(price).unwrap_or_default();
        let mut ctx = Pricing {
            currency: book["_meta"]["currency"]
                .as_str()
                .unwrap_or("CNY")
                .to_owned(),
            book,
            entry,
            ..Default::default()
        };
        // Usage replay never needs the credentials merged by the full service loader.
        let cfg = super::read_json(config).unwrap_or_default();
        for a in cfg["accounts"].as_array().into_iter().flatten() {
            ctx.names
                .insert(field(a, "id").to_string(), field(a, "name").to_string());
        }
        for s in cfg["services"].as_array().into_iter().flatten() {
            let id = field(s, "id");
            if !id.is_empty()
                && field(s, "kind") != "entry"
                && o2a_config::normalize_pricing_value(&s["pricing"]).0
                    != o2a_config::PricingMode::Token
            {
                ctx.subscriptions.insert(id.to_owned());
            }
        }
        let mut files = Vec::new();
        if let Ok(ls) = fs::read_dir(dir) {
            for item in ls.flatten() {
                let p = item.path();
                if p.extension().is_some_and(|x| x == "jsonl")
                    && item.file_type().is_ok_and(|f| f.is_file())
                {
                    let day = p.file_stem().unwrap().to_string_lossy().to_string();
                    if day.len() == 10 && NaiveDate::parse_from_str(&day, "%Y-%m-%d").is_ok() {
                        files.push((day, p))
                    }
                }
            }
        } else if dir.exists() {
            warnings.push("无法读取代理统计目录".into());
        }
        files.sort();
        let mut prev = String::new();
        let mut running = HashMap::new();
        let mut out = Vec::new();
        let mut seen = HashSet::new();
        let mut old = std::mem::take(&mut self.files);
        let mut bad = 0;
        // If an older file changes, later files can contain previously seen IDs.
        let mut rebuild_tail = false;
        for (day, path) in files {
            if prev != day[..7] {
                prev = day[..7].to_string();
                running.clear()
            }
            let Ok(meta) = path.metadata() else {
                bad += 1;
                continue;
            };
            let stamp = meta.modified().ok();
            let len = meta.len();
            let mut cached = old
                .remove(&path)
                .filter(|d| {
                    !rebuild_tail
                        && d.before == running
                        && ((d.len == len && d.stamp == stamp)
                            || (d.len < len
                                && fs::File::open(&path)
                                    .and_then(|mut f| super::collect::guard(&mut f, d.len, &mut 0))
                                    .is_ok_and(|sig| sig == d.guard)))
                })
                .unwrap_or_else(|| Day {
                    guard: String::new(),
                    len: 0,
                    position: 0,
                    stamp: None,
                    rows: Vec::new(),
                    bad: 0,
                    before: running.clone(),
                    after: running.clone(),
                });
            // Restore the prefix IDs too, to keep duplicated append records out of tier seeds.
            for row in &cached.rows {
                if !row.id.is_empty() {
                    seen.insert(row.id.clone());
                }
            }
            if cached.stamp != stamp || cached.len != len {
                rebuild_tail = true;
                use std::io::{Seek, SeekFrom};
                let Ok(mut f) = fs::File::open(&path) else {
                    bad += 1;
                    continue;
                };
                cached.guard = super::collect::guard(&mut f, len, &mut 0).unwrap_or_default();
                if f.seek(SeekFrom::Start(cached.position)).is_err() {
                    bad += 1;
                    continue;
                }
                let mut reader = BufReader::new(f.take(len - cached.position));
                let mut line = Vec::new();
                loop {
                    line.clear();
                    match reader
                        .by_ref()
                        .take(1024 * 1024)
                        .read_until(b'\n', &mut line)
                    {
                        Ok(0) => break,
                        Err(_) => {
                            bad += 1;
                            break;
                        }
                        _ => {}
                    }
                    if !line.ends_with(b"\n") {
                        if line.len() < 1024 * 1024 {
                            break;
                        }
                        cached.bad += 1;
                        cached.position +=
                            line.len() as u64 + reader.skip_until(b'\n').unwrap_or(0) as u64;
                        continue;
                    }
                    cached.position += line.len() as u64;
                    match serde_json::from_slice::<Value>(&line) {
                        Ok(r)
                            if r.is_object()
                                && [
                                    "input_tokens",
                                    "output_tokens",
                                    "cache_read_tokens",
                                    "cache_write_tokens",
                                ]
                                .iter()
                                .all(|k| {
                                    r.get(k).is_none_or(|v| {
                                        v.as_i64()
                                            .is_some_and(|n| (0..=1_000_000_000_000).contains(&n))
                                    })
                                }) =>
                        {
                            let id = field(&r, "event_id");
                            if !id.is_empty() && !seen.insert(id.to_owned()) {
                                continue;
                            }
                            cached.rows.push(ctx.event(&r, &day, &mut cached.after))
                        }
                        _ => cached.bad += 1,
                    }
                }
                cached.len = len;
                cached.stamp = stamp;
            }
            bad += cached.bad;
            running = cached.after.clone();
            out.extend(cached.rows.iter().cloned());
            self.files.insert(path, cached);
        }
        if bad > 0 {
            warnings.push(format!("代理统计中有 {bad} 个不可读文件或异常行"))
        }
        out
    }
}

fn add(groups: &mut HashMap<PathKey, Flow>, r: Flow) {
    let g = groups.entry(r.key.clone()).or_insert_with(|| Flow {
        key: r.key,
        calls: Some(0),
        ..Default::default()
    });
    g.requests += r.requests;
    g.failed += r.failed;
    g.input += r.input;
    g.read += r.read;
    g.write += r.write;
    g.output += r.output;
    g.tokens += r.tokens;
    g.calls = g.calls.zip(r.calls).map(|(a, b)| a + b);
    if let Some(cost) = r.cost {
        *g.cost.get_or_insert(0.) += cost;
    }
    g.seconds += r.seconds;
    g.timed_output += r.timed_output;
    if g.seconds > 0. {
        g.speed = Some(g.timed_output as f64 / g.seconds)
    }
}
fn shape(r: &Flow) -> (i64, i64, i64, i64) {
    (r.input, r.read, r.write, r.output)
}
#[derive(Clone, Copy, Debug, PartialEq)]
enum Match {
    None,
    One(usize, bool),
    Ambiguous,
    ConflictingId,
}

type Shape = (i64, i64, i64, i64);
type Times<'a> = HashMap<(Shape, &'a str), Vec<(i64, usize)>>;
fn model_key(model: &str) -> &str {
    model.rsplit('/').next().unwrap_or_default()
}
fn models(p: &Proxy) -> impl Iterator<Item = &str> {
    let actual = model_key(&p.row.key.model);
    let requested = model_key(&p.row.key.requested);
    std::iter::once(actual)
        .chain((actual != requested).then_some(requested))
        .filter(|m| !m.is_empty())
}
fn near(times: &[(i64, usize)], at: i64) -> &[(i64, usize)] {
    let start = times.partition_point(|&(t, _)| t < at.saturating_sub(120));
    let end = times.partition_point(|&(t, _)| t <= at.saturating_add(120));
    &times[start..end]
}

// Only retain unique matches. Two sorted time indexes avoid building the
// Cartesian product of simultaneous equal-token calls in either direction.
fn associate(proxy: &[Proxy], local: &[(&Source, &Event)]) -> Vec<Match> {
    let mut ids = HashMap::new();
    let mut forward = Times::new();
    for (i, p) in proxy.iter().enumerate() {
        for id in [&p.request, &p.response] {
            if !id.is_empty() {
                let m = ids.entry(id.as_str()).or_insert(Match::One(i, true));
                if *m != Match::One(i, true) {
                    *m = Match::Ambiguous
                }
            }
        }
        if p.row.failed == 0 && p.time > 0 {
            for model in models(p) {
                forward
                    .entry((shape(&p.row), model))
                    .or_default()
                    .push((p.time, i));
            }
        }
    }
    let mut claimed = vec![0usize; proxy.len()];
    let mut reverse = Times::new();
    let mut result = vec![Match::None; local.len()];
    for (j, (_, e)) in local.iter().enumerate() {
        if e.aggregate {
            continue;
        }
        if let Some(&m) = ids.get(e.request_id.as_str()) {
            if let Match::One(i, _) = m {
                // Local adapters put the response ID in request_id. A matching
                // client header cannot override a different upstream response.
                if !proxy[i].response.is_empty() && proxy[i].response != e.request_id {
                    result[j] = Match::ConflictingId;
                    continue;
                }
                claimed[i] += 1
            }
            result[j] = m;
        } else if e.output > 0 && e.input + e.read + e.write > 0 && !e.model.is_empty() {
            let key = ((e.input, e.read, e.write, e.output), model_key(&e.model));
            reverse.entry(key).or_default().push((e.timestamp, j));
        }
    }
    for list in forward.values_mut().chain(reverse.values_mut()) {
        list.sort_unstable()
    }
    for (key, events) in &reverse {
        let Some(list) = forward.get(key) else {
            continue;
        };
        for &(at, j) in events {
            result[j] = match near(list, at) {
                [] => Match::None,
                &[(_, i)] if claimed[i] == 0 => {
                    let p = &proxy[i];
                    let count: usize = models(p)
                        .filter_map(|m| reverse.get(&(key.0, m)))
                        .map(|v| near(v, p.time).len())
                        .sum();
                    // Both sides exposed a response ID, but the lookup above
                    // found no match. Token equality cannot override that.
                    if !p.response.is_empty() && !local[j].1.request_id.is_empty() {
                        Match::ConflictingId
                    } else if count == 1 {
                        Match::One(i, false)
                    } else {
                        Match::Ambiguous
                    }
                }
                _ => Match::Ambiguous,
            };
        }
    }
    for m in &mut result {
        if let Match::One(i, true) = *m {
            if claimed[i] > 1 {
                *m = Match::Ambiguous
            }
        }
    }
    result
}
pub fn reconcile(
    mut proxy: Vec<Proxy>,
    locals: Vec<(&Source, &Event)>,
    warnings: &mut Vec<String>,
) -> Vec<Flow> {
    // Bidirectional uniqueness. Never allocate equal parallel calls by iteration order.
    let mut dedup = HashMap::new();
    let mut unique = Vec::new();
    let mut collisions = HashSet::new();
    for (s, e) in locals {
        if !e.id.is_empty() {
            let idx = dedup.entry((&s.kind, &e.id)).or_insert(unique.len());
            if *idx != unique.len() {
                collisions.insert(*idx);
                continue;
            }
        }
        unique.push((s, e));
    }
    if !collisions.is_empty() {
        warnings.push(format!(
            "{} 条本地事件被多个来源重复收录，已去重并保留待核对",
            collisions.len()
        ));
    }
    let candidates = associate(&proxy, &unique);
    let mut groups = HashMap::new();
    for (j, ((s, e), matched)) in unique.into_iter().zip(candidates).enumerate() {
        let duplicate = collisions.contains(&j);
        let mut reason = if duplicate {
            "来源重复"
        } else if matched == Match::ConflictingId {
            "响应 ID 不一致"
        } else if matched != Match::None {
            "并发或多重候选"
        } else if s.direct {
            "用户确认直连"
        } else {
            "未确认直连"
        };
        if !duplicate {
            if let Match::One(i, exact) = matched {
                let p = &mut proxy[i];
                if !p.conflict && (p.row.key.agent.is_empty() || p.row.key.agent == s.id) {
                    p.row.key.agent = s.id.clone();
                    p.row.key.reason = if exact {
                        "已关联 · 请求 ID"
                    } else {
                        "已关联 · 模型、时间及四项 Token 推断"
                    };
                    continue;
                }
                p.row.key.agent.clear();
                p.row.key.reason = "来源冲突";
                reason = "代理标签与本地来源冲突";
            }
        }
        let Some(t) = Local.timestamp_opt(e.timestamp, 0).single() else {
            continue;
        };
        let local = s.direct && matched == Match::None && !duplicate;
        add(
            &mut groups,
            Flow {
                key: PathKey {
                    day: t.date_naive().to_string(),
                    agent: if duplicate {
                        String::new()
                    } else {
                        s.id.clone()
                    },
                    model: e.model.clone(),
                    origin: if local { "local" } else { "pending" },
                    reason,
                    currency: "USD".into(),
                    priced: e.cost.is_some(),
                    ..Default::default()
                },
                requests: e.calls.max(1),
                input: e.input,
                read: e.read,
                write: e.write,
                output: e.output,
                tokens: e.input + e.read + e.write + e.output,
                cost: e.cost,
                ..Default::default()
            },
        );
    }
    for p in proxy {
        add(&mut groups, p.row)
    }
    let mut rows: Vec<_> = groups.into_values().collect();
    rows.sort_by(|a, b| {
        b.key
            .day
            .cmp(&a.key.day)
            .then(b.tokens.cmp(&a.tokens))
            .then(a.key.agent.cmp(&b.key.agent))
    });
    rows
}
impl Flow {
    pub fn day(&self) -> &str {
        &self.key.day
    }
    #[cfg(test)]
    pub fn agent(&self) -> &str {
        &self.key.agent
    }
    #[cfg(test)]
    pub fn tokens(&self) -> i64 {
        if self.key.origin == "pending" {
            0
        } else {
            self.tokens
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::io::Write;
    #[test]
    fn replay_distinguishes_zero_from_missing_prices() {
        let pricing = Pricing {
            book: json!({"accounts":{"a":{"models":{
                "free":{"tiers":[{"input":0}]},
                "paid":{"tiers":[{"input":2}]}
            }}}}),
            subscriptions: HashSet::from(["sub".to_owned()]),
            ..Default::default()
        };
        let mut running = HashMap::new();
        let mut cost = |account, model, service, day| {
            let r = json!({"account":account,"model":model,"service_id":service,"input_tokens":1000000});
            pricing.event(&r, day, &mut running).row.cost
        };
        assert_eq!(cost("a", "paid", "svc", "2026-01-01"), Some(2.));
        assert_eq!(cost("a", "free", "svc", "2026-01-02"), Some(0.));
        assert_eq!(cost("b", "paid", "svc", "2026-01-02"), None);
        assert_eq!(cost("b", "missing", "sub", "2026-01-02"), Some(0.));
    }

    fn source(id: &str) -> Source {
        Source {
            id: id.into(),
            kind: "pi".into(),
            enabled: true,
            ..Default::default()
        }
    }
    fn proxy() -> Proxy {
        let mut p = Pricing::default().event(
            &json!({"service_id":"gateway","account":"a","client_model":"a/m",
                "upstream_model":"m","route_kind":"reuse","route_service_id":"p1",
                "input_tokens":2,"cache_read_tokens":10,"output_tokens":3,"upstream_calls":2}),
            "2026-12-01",
            &mut HashMap::new(),
        );
        p.time = 1234;
        p
    }
    fn event() -> Event {
        Event {
            timestamp: 1250,
            model: "m".into(),
            id: "ev".into(),
            input: 2,
            read: 10,
            output: 3,
            ..Default::default()
        }
    }
    #[test]
    fn one_to_one_or_pending() {
        let s = source("one");
        let t = source("two");
        let e = event();
        let p = proxy();
        let rows = reconcile(vec![p.clone()], vec![(&s, &e)], &mut vec![]);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].agent(), "one");
        assert_eq!(rows[0].calls, Some(2));
        let rows = reconcile(vec![p.clone(), p.clone()], vec![(&s, &e)], &mut vec![]);
        assert_eq!(rows.iter().map(Flow::tokens).sum::<i64>(), 30);
        assert!(rows.iter().any(|r| r.key.origin == "pending"));
        let other = Event {
            id: "second".into(),
            ..event()
        };
        let rows = reconcile(vec![p.clone()], vec![(&s, &e), (&t, &other)], &mut vec![]);
        assert!(rows
            .iter()
            .all(|r| r.key.origin == "pending" || r.agent().is_empty()));
        let mut q = p.clone();
        q.response = "rid".into();
        let exact = Event {
            request_id: "rid".into(),
            ..event()
        };
        let rows = reconcile(vec![q.clone(), p], vec![(&s, &exact)], &mut vec![]);
        assert_eq!(
            rows.iter().find(|r| r.agent() == "one").unwrap().key.reason,
            "已关联 · 请求 ID"
        );
        q.row.key.agent = t.id.clone();
        let rows = reconcile(vec![q], vec![(&s, &exact)], &mut vec![]);
        assert!(rows
            .iter()
            .any(|r| r.agent().is_empty() && r.key.reason == "来源冲突"));
    }
    #[test]
    fn client_request_id_cannot_override_a_conflicting_response() {
        let mut p = proxy();
        p.request = "client".into();
        p.response = "server".into();
        let mut e = event();
        e.request_id = "client".into();
        let s = source("one");
        assert_eq!(associate(&[p], &[(&s, &e)]), vec![Match::ConflictingId]);
    }
    #[test]
    fn different_response_ids_cannot_match_by_time_or_be_counted_as_direct() {
        let mut p = proxy();
        p.response = "response-a".into();
        let mut e = event();
        e.request_id = "response-b".into();
        let mut s = source("one");
        s.direct = true;
        let rows = reconcile(vec![p], vec![(&s, &e)], &mut vec![]);
        assert!(rows
            .iter()
            .any(|r| r.key.origin == "proxy" && r.agent().is_empty()));
        assert!(rows
            .iter()
            .any(|r| r.key.origin == "pending" && r.key.reason == "响应 ID 不一致"));
    }
    #[test]
    fn parallel_duplicates_and_reused_ids_stay_unattributed() {
        let s = source("one");
        let event = event();
        let mut record = proxy();
        let simultaneous = vec![record.clone(); 10_000];
        let locals = vec![(&s, &event); 10_000];
        assert!(associate(&simultaneous, &locals)
            .iter()
            .all(|m| *m == Match::Ambiguous));
        record.request = "reused".into();
        let exact = Event {
            request_id: "reused".into(),
            ..event.clone()
        };
        assert_eq!(
            associate(&[record.clone(), record.clone()], &[(&s, &exact)]),
            vec![Match::Ambiguous]
        );
        let late = Event {
            timestamp: record.time + 121,
            ..event.clone()
        };
        assert_eq!(
            associate(&[record.clone()], &[(&s, &late)]),
            vec![Match::None]
        );
        let aggregate = Event {
            aggregate: true,
            ..exact
        };
        assert_eq!(associate(&[record], &[(&s, &aggregate)]), vec![Match::None]);
    }
    #[test]
    fn pi_link_keeps_route_after_rename_and_rebind() {
        let temp = tempfile::tempdir().unwrap();
        let d = temp.path();
        let path = d.join("pi.jsonl");
        fs::write(&path, r#"{"type":"message","timestamp":"2026-12-01T00:00:00Z","id":"p","message":{"role":"assistant","model":"m","responseId":"chatcmpl-p","usage":{"input":2,"cacheRead":10,"output":3}}}"#).unwrap();
        let scan = super::super::collect::scan("pi", &path, &d.join("index")).unwrap();
        let mut i = Index::default();
        let s = Source {
            direct: true,
            ..source("pi")
        };
        let log = json!({"event_id":"e1","response_id":"chatcmpl-p","account":"old","service_id":"sid","service":"original","model":"m","input_tokens":2,"cache_read_tokens":10,"output_tokens":3,"route_kind":"service"});
        fs::write(d.join("2026-12-01.jsonl"), format!("{log}\n")).unwrap();
        for (name, account) in [("original", "old"), ("renamed", "new")] {
            let cfg = json!({"services":[{"id":"sid","comment":name,"account":account,"listen_address":34567,"model":"m"}]});
            fs::write(d.join("config.json"), cfg.to_string()).unwrap();
            let proxy = i.load(
                d,
                &d.join("config.json"),
                &d.join("pricing.json"),
                "gateway".into(),
                &mut vec![],
            );
            let rows = reconcile(proxy, vec![(&s, &scan.events[0])], &mut vec![]);
            assert_eq!(rows.len(), 1);
            assert_eq!(rows[0].key.account, "old");
            assert_eq!(rows[0].key.service, "sid");
            assert_eq!(rows[0].key.agent, "pi");
            assert_eq!(rows[0].tokens(), 15);
        }
    }
    #[test]
    fn accounting_matrix() {
        let mut records = vec![];
        for (service, account, agent, route) in [
            ("p1", "a", "x", "service"),
            ("p2", "a", "x", "service"),
            ("p1", "a", "y", "service"),
            ("gateway", "a", "y", "reuse"),
            ("gateway", "b", "x", "direct"),
            ("", "", "", ""),
        ] {
            let mut p = proxy();
            let k = &mut p.row.key;
            k.entry = service == "gateway";
            k.service = service.into();
            k.account = account.into();
            k.agent = agent.into();
            k.route = route.into();
            if route != "reuse" {
                k.via.clear()
            }
            records.push(p);
        }
        let direct = Source {
            direct: true,
            ..source("x")
        };
        let other = source("z");
        let e = Event {
            timestamp: 4000,
            ..event()
        };
        let e2 = Event {
            id: "other".into(),
            ..e.clone()
        };
        let rows = reconcile(records, vec![(&direct, &e), (&other, &e2)], &mut vec![]);
        for key in ["agent", "account", "service", "model"] {
            let mut counts = HashMap::new();
            for f in &rows {
                *counts.entry(json!(f)[key].to_string()).or_insert(0) += f.tokens()
            }
            assert_eq!(counts.values().sum::<i64>(), 105);
        }
        assert_eq!(
            rows.iter()
                .filter(|r| r.key.entry)
                .map(Flow::tokens)
                .sum::<i64>(),
            30
        );
        assert_eq!(
            rows.iter()
                .filter(|r| r.key.service == "p1")
                .map(Flow::tokens)
                .sum::<i64>(),
            30
        );
        assert_eq!(
            rows.iter()
                .filter(|r| r.key.account == "a")
                .map(Flow::tokens)
                .sum::<i64>(),
            60
        );
    }
    #[test]
    fn append_partial_replace_and_duplicate() {
        let temp = tempfile::tempdir().unwrap();
        let d = temp.path();
        let f = d.join("2026-12-01.jsonl");
        let load = |i: &mut Index| {
            i.load(
                d,
                &d.join("config.json"),
                &d.join("pricing.json"),
                "entry".into(),
                &mut vec![],
            )
        };
        let mut i = Index::default();
        let a = "{\"event_id\":\"a\",\"input_tokens\":3}\n";
        fs::write(&f, format!("{a}{a}{{")).unwrap();
        assert_eq!(load(&mut i).len(), 1);
        fs::OpenOptions::new()
            .append(true)
            .open(&f)
            .unwrap()
            .write_all(b"\"output_tokens\":2}\n")
            .unwrap();
        assert_eq!(load(&mut i).len(), 2);
        assert_eq!(load(&mut i).len(), 2);
        // A replacement file may even be longer than the previous file.
        fs::write(
            &f,
            format!(
                "{{\"event_id\":\"new\",\"input_tokens\":19,\"model\":\"{}\"}}\n",
                "x".repeat(100)
            ),
        )
        .unwrap();
        let replaced = load(&mut i);
        assert_eq!(replaced.len(), 1);
        assert_eq!(replaced[0].row.tokens, 19);
        fs::write(&f, a).unwrap();
        assert_eq!(load(&mut i).len(), 1);
    }
    #[test]
    #[ignore = "opt-in read-only comparison against the installed clients and proxy JSONL"]
    fn installed_reconciliation() {
        let root = PathBuf::from(std::env::var("O2A_VERIFY_ROOT").expect("set O2A_VERIFY_ROOT"));
        let temp = tempfile::tempdir().unwrap();
        let mut index = Index::default();
        let dir = root.join("data/cache_stats");
        let mut dates = fs::read_dir(&dir)
            .unwrap()
            .flatten()
            .filter_map(|e| {
                let path = e.path();
                if path.extension()?.to_str()? != "jsonl" {
                    return None;
                }
                let day = path.file_stem()?.to_str()?;
                NaiveDate::parse_from_str(day, "%Y-%m-%d")
                    .ok()
                    .map(|d| d.to_string())
            })
            .collect::<Vec<_>>();
        dates.sort();
        let legacy = o2a_stats::get_stats(&o2a_stats::StatsQuery {
            dir: &dir,
            service: "",
            service_id: "",
            primary: "",
            range: "custom",
            start: dates.first().map(String::as_str),
            end: dates.last().map(String::as_str),
            model: "",
        })
        .unwrap();
        let overview = &legacy["rangeAgg"];
        for _ in 0..2 {
            let started = std::time::Instant::now();
            let mut warnings = vec![];
            let all = index.load(
                &root.join("data/cache_stats"),
                &root.join("config.json"),
                &root.join("pricing.json"),
                "svc-entry".into(),
                &mut warnings,
            );
            let total = all.iter().map(|p| p.row.tokens).sum::<i64>();
            assert_eq!(overview["requests"], all.len());
            for key in ["input", "output", "read", "write", "errors"] {
                let count: i64 = all
                    .iter()
                    .map(|p| match key {
                        "input" => p.row.input,
                        "output" => p.row.output,
                        "read" => p.row.read,
                        "write" => p.row.write,
                        _ => p.row.failed,
                    })
                    .sum();
                assert_eq!(overview[key], count, "{key}");
            }
            let amount = all.iter().filter_map(|p| p.row.cost).sum::<f64>();
            assert!(
                (overview["cost"].as_f64().unwrap() - amount).abs() < 0.001,
                "proxy pricing mismatch"
            );
            println!(
                "proxy={} tokens={total} warnings={}",
                all.len(),
                warnings.len()
            );
            let mut data = Vec::new();
            let mut bytes = 0;
            for kind in ["dsh", "pi", "codex", "claude", "hermes"] {
                if let Some(path) = super::super::collect::default_path(kind).filter(|p| p.exists())
                {
                    let scan =
                        super::super::collect::scan(kind, &path, &temp.path().join(kind)).unwrap();
                    bytes += scan.bytes;
                    data.push((
                        Source {
                            kind: kind.into(),
                            ..source(kind)
                        },
                        scan.events,
                    ));
                }
            }
            let locals = data
                .iter()
                .flat_map(|(s, v)| v.iter().map(move |e| (s, e)))
                .collect();
            let rows = reconcile(all, locals, &mut warnings);
            assert_eq!(rows.iter().map(Flow::tokens).sum::<i64>(), total);
            for (src, events) in data {
                let group: Vec<_> = rows.iter().filter(|r| r.agent() == src.id).collect();
                println!(
                    "{} events={} matched={} tokens={} pending={} entry={}",
                    src.kind,
                    events.len(),
                    group
                        .iter()
                        .filter(|r| r.key.reason.starts_with("已关联"))
                        .map(|r| r.requests)
                        .sum::<i64>(),
                    group.iter().map(|r| r.tokens()).sum::<i64>(),
                    group
                        .iter()
                        .filter(|r| r.key.origin == "pending")
                        .map(|r| r.tokens)
                        .sum::<i64>(),
                    group
                        .iter()
                        .filter(|r| r.key.entry)
                        .map(|r| r.tokens())
                        .sum::<i64>()
                );
            }
            println!(
                "groups={} bytes={bytes} time={:?}",
                rows.len(),
                started.elapsed()
            );
        }
    }
}
