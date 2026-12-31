//! Local-only summary. Session ordinals are scoped to one source snapshot.
//! No session IDs, transcript paths, account prices or credential data cross IPC.
use super::collect::{Event, Scan};
use chrono::{DateTime, Local, Timelike};
use serde::Serialize;
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet, HashMap};

#[derive(Default, Serialize)]
struct Cost {
    // None of the current local adapters supplies verified billing amounts.
    actual: BTreeMap<String, f64>,
    estimated: BTreeMap<String, f64>,
    free: usize,
    unknown: usize,
}

#[derive(Default, Serialize)]
#[serde(rename_all = "camelCase")]
struct Usage {
    parts: [i64; 4],
    missing: [bool; 4],
    hours: [i64; 24],
    hour_parts: BTreeMap<usize, [i64; 4]>,
    sessions: BTreeSet<usize>,
    session_tokens: BTreeMap<usize, i64>,
    unknown_session_tokens: i64,
    events: usize,
    last: i64,
    cost: Cost,
}

fn estimate<'a>(pricing: &'a Value, e: &Event, time: &DateTime<Local>) -> Option<(&'a str, f64)> {
    if e.model.is_empty() || e.missing.contains(&true) || !pricing.is_object() {
        return None;
    }
    // A v3 historical miss must not fall back to today's provider price.
    let ts = time.format("%Y-%m-%dT%H:%M:%S").to_string();
    let entry = if pricing["rules"].as_array().is_some_and(|r| !r.is_empty()) {
        o2a_pricing::resolve_entry_at(pricing, &e.model, &[], "", Some(&ts))?
    } else {
        // No account/provider identity in a transcript. Refuse ambiguous offers.
        let mut matches = pricing
            .as_object()?
            .iter()
            .filter(|(k, _)| {
                !k.starts_with('_') && !matches!(k.as_str(), "services" | "accounts" | "rules")
            })
            .filter_map(|(_, v)| v["models"].get(&e.model))
            .chain(pricing["models"].get(&e.model));
        let first = matches.next()?;
        if matches.next().is_some() {
            return None;
        }
        first
    };
    let currency = entry
        .get("currency")
        .or_else(|| pricing.get("currency"))
        .or_else(|| pricing["_meta"].get("currency"))
        .map_or(Some(o2a_pricing::DEFAULT_CURRENCY), Value::as_str)?;
    if currency.len() != 3 || !currency.bytes().all(|c| c.is_ascii_uppercase()) {
        return None;
    }
    let (components, modifiers) = o2a_pricing::entry_to_v2(entry)?;
    // Usage records are not requests. Quota balances, batch status and cumulative
    // tiers cannot be inferred from a local session or an account-less event.
    // An input total cannot reconstruct the request's context length or the
    // number of reasoning tokens. Never silently charge the first tier.
    if components["request"].as_f64().is_some_and(|n| n != 0.0)
        || (e.output > 0 && components.get("output_thinking").is_some())
        || entry["tiers"]
            .as_array()
            .is_some_and(|tiers| tiers.len() > 1)
        || (entry.get("components").is_none()
            && ((e.read > 0 && !entry["tiers"][0]["cache_hit"].is_number())
                || (e.write > 0 && !entry["tiers"][0]["cache_miss"].is_number())))
        || modifiers
            .iter()
            .any(|m| !matches!(m["type"].as_str(), Some("discount" | "schedule")))
        || (entry.get("components").is_none()
            && (!entry["tiers"][0]["input"].is_number()
                || !entry["tiers"][0]["output"].is_number()))
    {
        return None;
    }
    for (k, n) in [
        ("input", e.input),
        ("output", e.output),
        ("cache_read", e.read),
        ("cache_write", e.write),
    ] {
        if n != 0 && !components[k].as_f64().is_some_and(|v| v >= 0.0) {
            return None;
        }
    }
    let amount = o2a_pricing::evaluate(
        entry,
        e.input,
        e.read,
        e.write,
        e.output,
        0,
        Some(&json!({"timestamp": ts})),
    );
    (amount.is_finite() && amount >= 0.).then_some((currency, amount))
}

pub(super) fn summarize(scan: Scan, kind: &str, pricing: &Value) -> Value {
    let mut ids = HashMap::new();
    let mut days = BTreeMap::new();
    for e in &scan.events {
        let Some(t) = DateTime::from_timestamp(e.timestamp, 0) else {
            continue;
        };
        let time = t.with_timezone(&Local);
        let models = days.entry(time.date_naive()).or_insert_with(BTreeMap::new);
        let model = if e.model.is_empty() {
            "未知模型"
        } else {
            &e.model
        };
        let usage = models.entry(model).or_insert_with(Usage::default);
        let parts = [e.input, e.output, e.read, e.write];
        let total = parts.iter().sum::<i64>();
        if e.session.is_empty() {
            usage.unknown_session_tokens += total;
        } else {
            let next = ids.len();
            let id = *ids.entry(&e.session).or_insert(next);
            usage.sessions.insert(id);
            *usage.session_tokens.entry(id).or_default() += total;
        }
        usage.last = usage.last.max(e.timestamp);
        usage.events += 1;
        let hour = time.hour() as usize;
        usage.hours[hour] += total;
        let hourly = usage.hour_parts.entry(hour).or_default();
        for (i, n) in parts.into_iter().enumerate() {
            usage.parts[i] += n;
            hourly[i] += n;
            usage.missing[i] |= e.missing[i];
        }
        let price = if kind == "hermes" {
            None
        } else {
            estimate(pricing, e, &time)
        };
        match price {
            None => usage.cost.unknown += 1,
            Some((_, 0.0)) => usage.cost.free += 1,
            Some((currency, amount)) => {
                *usage.cost.estimated.entry(currency.into()).or_default() += amount
            }
        }
    }
    json!({"days":days,"warning":scan.warning})
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    fn event() -> Event {
        Event {
            model: "fixture".into(),
            session: "private-session".into(),
            timestamp: Local
                .with_ymd_and_hms(2026, 1, 1, 11, 0, 0)
                .single()
                .unwrap()
                .timestamp(),
            input: 1_000_000_000,
            output: 2_000_000,
            read: 500_000,
            write: 0,
            ..Default::default()
        }
    }

    #[test]
    fn totals_conserve_hours_sessions_and_currency_without_session_ids() {
        let mut unknown = event();
        unknown.session.clear();
        unknown.missing[3] = true;
        unknown.timestamp += 3600;
        let result = summarize(
            Scan {
                events: vec![event(), event(), unknown],
                ..Default::default()
            },
            "pi",
            &json!({"currency":"USD","provider":{"models":{"fixture":{"components":{"input":1,"output":2,"cache_read":0.5}}}}}),
        );
        assert!(!result.to_string().contains("private-session"));
        let row = &result["days"]["2026-01-01"]["fixture"];
        assert_eq!(
            row["parts"],
            json!([3_000_000_000u64, 6_000_000, 1_500_000, 0])
        );
        assert_eq!(
            row["hourParts"]["11"],
            json!([2_000_000_000, 4_000_000, 1_000_000, 0])
        );
        assert_eq!(row["sessionTokens"]["0"], 2_005_000_000);
        assert_eq!(row["unknownSessionTokens"], 1_002_500_000);
        assert_eq!(row["cost"]["estimated"]["USD"], 2008.5);
        assert_eq!(row["cost"]["unknown"], 1);
        assert_eq!(row["cost"]["actual"], json!({}));
        assert_eq!(row["missing"], json!([false, false, false, true]));
    }

    #[test]
    fn historical_miss_ambiguous_provider_and_unobserved_quota_are_not_free() {
        let mut pricing = json!({
            "one":{"models":{"fixture":{"components":{"input":0,"output":0,"cache_read":0}}}},
            "rules":[{"model":"fixture","effective_from":"2027-01-01T00:00:00","components":{"input":3,"output":2,"cache_read":1}}]
        });
        let e = event();
        let t = Local.timestamp_opt(e.timestamp, 0).unwrap();
        assert_eq!(estimate(&pricing, &e, &t), None);
        pricing["rules"] = json!([]);
        assert_eq!(estimate(&pricing, &e, &t), Some(("CNY", 0.)));
        pricing["two"] = pricing["one"].clone();
        assert_eq!(estimate(&pricing, &e, &t), None);
        pricing["two"] = Value::Null;
        pricing["one"]["models"]["fixture"]["modifiers"] = json!([{"type":"context_tier"}]);
        assert_eq!(estimate(&pricing, &e, &t), None);
        pricing["one"]["models"]["fixture"]["modifiers"] = json!([{"type":"free_quota"}]);
        assert_eq!(estimate(&pricing, &e, &t), None);
    }
}
