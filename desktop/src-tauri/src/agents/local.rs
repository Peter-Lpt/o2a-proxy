//! On-demand summary of default client directories, independent of proxy routing.
use super::{collect, ADAPTERS};
use chrono::{DateTime, Local, Timelike};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use tauri::Manager;

#[derive(Default, serde::Serialize)]
struct Usage {
    parts: [i64; 4],
    hours: [i64; 24],
    sessions: BTreeSet<usize>,
    last: i64,
}

// Keep session identifiers local. A scan-scoped ordinal permits exact unions
// across dates and models without sending client session IDs to the WebView.
fn summarize(scan: collect::Scan) -> Value {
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
            e.model.as_str()
        };
        let usage = models.entry(model).or_insert_with(Usage::default);
        if !e.session.is_empty() {
            let next = ids.len();
            usage
                .sessions
                .insert(*ids.entry(&e.session).or_insert(next));
        }
        let parts = [e.input, e.output, e.read, e.write];
        usage.last = usage.last.max(e.timestamp);
        usage.hours[time.hour() as usize] += parts.iter().sum::<i64>();
        for (sum, n) in usage.parts.iter_mut().zip(parts) {
            *sum += n;
        }
    }
    json!({"days":days,"warning":scan.warning})
}

#[tauri::command]
pub async fn local_agent_usage(app: tauri::AppHandle) -> Result<Vec<Value>, String> {
    static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
    tauri::async_runtime::spawn_blocking(move || {
        let _guard = LOCK.lock().map_err(|_| "扫描失败")?;
        let root = crate::base_dir(&app.state::<crate::AppState>()).join("data/agents/local");

        let mut rows = Vec::new();
        for a in ADAPTERS.iter() {
            let (Some(local), Some(path)) = (&a.local, a.path()) else {
                continue;
            };
            let scan = match path.try_exists() {
                Ok(false) => Ok(collect::Scan::default()),
                Ok(true) => collect::scan(local.codec, &path, &root.join(a.kind)),
                Err(_) => Err("无法访问本地目录".into()),
            };
            let mut row = summarize(scan.unwrap_or_else(|warning| collect::Scan {
                warning,
                ..Default::default()
            }));
            row["detected"] = json!(path.exists());
            row["official"] = json!(a.official.is_some());
            if a.kind == "doubaowork" && !row["days"].as_object().unwrap().is_empty() {
                row["warning"] = json!(format!(
                    "来自 VibeBar，仅记录输入量，输出及缓存未知。{}",
                    row["warning"].as_str().unwrap_or_default()
                ));
            }
            row["kind"] = json!(a.kind);
            row["name"] = json!(a.name);
            rows.push(row);
        }
        Ok(rows)
    })
    .await
    .map_err(|e| e.to_string())?
}

#[test]
fn local_ranges_count_cache_once_and_deduplicate_sessions() {
    let today = Local::now();
    let events = [0, 0, 6, 7, 29, 30].map(|age| collect::Event {
        timestamp: (today.date_naive() - chrono::Days::new(age))
            .and_hms_opt(12, 0, 0)
            .unwrap()
            .and_local_timezone(Local)
            .unwrap()
            .timestamp(),
        session: "one".into(),
        model: "m".into(),
        input: 1,
        output: 2,
        read: 3,
        write: 4,
        ..Default::default()
    });
    let r = summarize(collect::Scan {
        events: events.into(),
        ..Default::default()
    });
    let days = r["days"].as_object().unwrap();
    assert_eq!(days.len(), 5);
    let current = &days[&today.date_naive().to_string()]["m"];
    assert_eq!(current["hours"][12], 20);
    assert_eq!(current["parts"], json!([2, 4, 6, 8]));
    assert!(days.values().all(|d| d["m"]["sessions"] == json!([0])));
}
