//! On-demand summary of default client directories, independent of proxy routing.
use super::{analytics::summarize, collect, preferences, ADAPTERS};
use chrono::Local;
use serde_json::{json, Value};
use std::{
    path::{Path, PathBuf},
    sync::{LazyLock, Mutex},
    time::{Duration, Instant},
};
use tauri::Manager;

const SNAPSHOT_TTL: Duration = Duration::from_secs(20);
const SCAN_WORKERS: usize = 3;
type Paths = Vec<(&'static super::Adapter, PathBuf)>;

struct Snapshot {
    root: PathBuf,
    paths: Vec<(&'static str, PathBuf)>,
    finished: Instant,
    paused: preferences::Paused,
    rows: Vec<Value>,
}
static SNAPSHOT: LazyLock<Mutex<Option<Snapshot>>> = LazyLock::new(Default::default);

fn snapshot_reusable(finished: Instant, requested: Instant, force: bool) -> bool {
    // A second window waiting for an in-flight scan shares that scan, including
    // an explicit refresh. Normal tab re-entry gets a short-lived snapshot.
    finished >= requested || (!force && finished.elapsed() < SNAPSHOT_TTL)
}

#[cfg(test)]
fn source_row(a: &super::Adapter, path: &Path, root: &Path, prior: Option<&Value>) -> Value {
    priced_row(a, path, root, prior, &Value::Null)
}

fn priced_row(
    a: &super::Adapter,
    path: &Path,
    root: &Path,
    prior: Option<&Value>,
    pricing: &Value,
) -> Value {
    let start = Instant::now();
    let exists = path.try_exists();
    let detected = exists.as_ref().copied().unwrap_or(false);
    let scan = match exists {
        Ok(false) => Ok(collect::Scan::default()),
        Ok(true) => collect::scan(a.kind, path, &root.join(a.kind)),
        Err(_) => Err("无法访问本地目录".into()),
    };
    let checked = Local::now().timestamp();
    let mut row = match scan {
        Ok(scan) => {
            let mut row = summarize(scan, a.kind, pricing);
            row["scannedAt"] = json!(checked);
            row["stale"] = json!(false);
            row
        }
        Err(warning) => {
            let mut row = prior
                .cloned()
                .unwrap_or_else(|| summarize(collect::Scan::default(), a.kind, pricing));
            row["warning"] = json!(warning);
            row["stale"] = json!(true);
            row
        }
    };
    row["detected"] = json!(detected);
    row["official"] = json!(a.official.is_some());
    row["checkedAt"] = json!(checked);
    row["scanMs"] = json!(start.elapsed().as_millis().min(u128::from(u64::MAX)) as u64);
    if a.kind == "doubaowork" && row["days"].as_object().is_some_and(|d| !d.is_empty()) {
        row["warning"] = json!(format!(
            "来自 VibeBar，仅记录输入量，输出及缓存未知。{}",
            row["warning"].as_str().unwrap_or_default()
        ));
    }
    row["kind"] = json!(a.kind);
    row["name"] = json!(a.name);
    row
}

// Report each settled source while independent scans are still running. The
// final vector retains adapter order; progress is keyed by kind, not position.
fn scan_sources_with(
    paths: &Paths,
    root: &Path,
    prior: &[Value],
    mut publish: impl FnMut(usize, &Value),
    read: impl Fn(&super::Adapter, &Path, &Path, Option<&Value>) -> Value + Sync,
) -> Vec<Value> {
    use std::sync::{
        atomic::{AtomicUsize, Ordering},
        mpsc,
    };
    let next = AtomicUsize::new(0);
    let mut rows = vec![None; paths.len()];
    let mut order: Vec<_> = (0..paths.len()).collect();
    // Start historically slow DSH promptly while other workers service the
    // commonly used sources. The final display remains ranked by usage.
    order.sort_by_key(|&i| match paths[i].0.kind {
        "dsh" => 0,
        "codex" => 1,
        "claude" => 2,
        "pi" => 3,
        "hermes" => 4,
        _ => 5,
    });
    let mut completed = 0;
    std::thread::scope(|scope| {
        let (tx, rx) = mpsc::channel();
        let workers: Vec<_> = (0..SCAN_WORKERS.min(paths.len()))
            .map(|_| {
                let (next, order, read, tx) = (&next, &order, &read, tx.clone());
                scope.spawn(move || loop {
                    let slot = next.fetch_add(1, Ordering::Relaxed);
                    let Some(&index) = order.get(slot) else { break };
                    let (a, path) = &paths[index];
                    let cached = prior.iter().find(|row| row["kind"] == a.kind);
                    if tx.send((index, read(a, path, root, cached))).is_err() {
                        break;
                    }
                })
            })
            .collect();
        drop(tx);
        for (index, row) in rx {
            completed += 1;
            publish(completed, &row);
            rows[index] = Some(row);
        }
        for worker in workers {
            let _ = worker.join();
        }
    });
    rows.into_iter()
        .zip(paths)
        .map(|(row, (a, _))| {
            row.unwrap_or_else(|| {
                let mut stale = prior
                    .iter()
                    .find(|row| row["kind"] == a.kind)
                    .cloned()
                    .unwrap_or_else(|| json!({"days":{}}));
                stale["kind"] = json!(a.kind);
                stale["name"] = json!(a.name);
                stale["warning"] = json!("扫描工作线程失败");
                stale["stale"] = json!(true);
                stale["official"] = json!(a.official.is_some());
                completed += 1;
                publish(completed, &stale);
                stale
            })
        })
        .collect()
}

#[cfg(test)]
fn scan_sources(paths: &Paths, root: &Path, prior: &[Value]) -> Vec<Value> {
    scan_sources_with(paths, root, prior, |_, _| {}, source_row)
}

#[derive(Clone, serde::Serialize)]
pub struct ScanProgress {
    completed: usize,
    total: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    row: Option<Value>,
}

async fn change_source(
    app: tauri::AppHandle,
    kind: String,
    pause: Option<bool>,
) -> Result<(), String> {
    tauri::async_runtime::spawn_blocking(move || {
        let root = crate::base_dir(&app.state::<crate::AppState>()).join("data/agents/local");
        let _guard = preferences::lock(&root)?;
        let mut cache = SNAPSHOT.lock().map_err(|_| "无法访问本地汇总")?;
        let prior = cache.as_ref().filter(|s| s.root == root).and_then(|s| {
            s.rows
                .iter()
                .find(|row| row["kind"] == kind && row["paused"] != true)
        });
        let result = preferences::change(&root, &kind, pause, prior);
        if let Some(snapshot) = cache.as_mut().filter(|s| s.root == root) {
            snapshot.rows.retain(|r| r["kind"] != kind);
            snapshot.paths.clear();
        }
        result
    })
    .await
    .map_err(|_| "更新采集设置任务中断")?
}

#[tauri::command]
pub async fn set_agent_paused(
    app: tauri::AppHandle,
    kind: String,
    paused: bool,
) -> Result<(), String> {
    change_source(app, kind, Some(paused)).await
}

#[tauri::command]
pub async fn clear_agent_index(app: tauri::AppHandle, kind: String) -> Result<(), String> {
    change_source(app, kind, None).await
}

fn load_prices(path: &Path) -> Result<Value, String> {
    let Some(raw) = crate::read_json_opt(path)? else {
        return Ok(Value::Null);
    };
    if !raw.is_object()
        || raw.get("rules").is_some_and(|rules| {
            !rules
                .as_array()
                .is_some_and(|rows| rows.iter().all(Value::is_object))
        })
    {
        return Err("定价目录格式无效".into());
    }
    // Validate the catalog once per refresh, before distributing it to workers.
    o2a_pricing::validate_pricing_rules(&raw).map_err(|_| "定价规则时间范围重叠")?;
    Ok(raw)
}

#[test]
fn unknown_cost_on_missing_or_conflicting_catalog() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("pricing.json");
    assert!(load_prices(&path).unwrap().is_null());
    std::fs::write(&path, r#"{"rules":[{"model":"test"},{"model":"test"}]}"#).unwrap();
    assert!(load_prices(&path).is_err());
    std::fs::write(&path, r#"{"rules":[{"model":"test"}]}"#).unwrap();
    assert!(load_prices(&path).is_ok());
}

#[tauri::command]
pub async fn local_agent_usage(
    app: tauri::AppHandle,
    force: Option<bool>,
    include_rows: Option<bool>,
    on_progress: tauri::ipc::Channel<ScanProgress>,
) -> Result<Vec<Value>, String> {
    let requested = Instant::now();
    tauri::async_runtime::spawn_blocking(move || {
        let root = crate::base_dir(&app.state::<crate::AppState>()).join("data/agents/local");
        let _guard = preferences::lock(&root)?;
        let paused = preferences::load(&root)?;
        let paths: Paths = ADAPTERS
            .iter()
            // Even path resolution can stat a source directory (WorkBuddy).
            .filter_map(|a| {
                if paused.contains_key(a.kind) {
                    Some((a, PathBuf::new()))
                } else {
                    a.path().map(|path| (a, path))
                }
            })
            .collect();
        let keys: Vec<_> = paths
            .iter()
            .map(|(a, path)| (a.kind, path.clone()))
            .collect();
        let mut cache = SNAPSHOT.lock().map_err(|_| "扫描失败")?;
        let same = cache
            .as_ref()
            .filter(|s| s.root == root && s.paths == keys && s.paused == paused);
        if let Some(s) =
            same.filter(|s| snapshot_reusable(s.finished, requested, force.unwrap_or(false)))
        {
            return Ok(s.rows.clone());
        }
        let prices = load_prices(&crate::pricing_path(&app.state::<crate::AppState>()));
        let price_error = prices.is_err();
        let pricing = prices.unwrap_or(Value::Null);
        let rows = scan_sources_with(
            &paths,
            &root,
            cache
                .as_ref()
                .filter(|s| s.root == root)
                .map_or(&[], |s| s.rows.as_slice()),
            |completed, row| {
                let _ = on_progress.send(ScanProgress {
                    completed,
                    total: paths.len(),
                    row: include_rows.unwrap_or(false).then(|| row.clone()),
                });
            },
            |a, path, root, prior| {
                paused.get(a.kind).cloned().unwrap_or_else(|| {
                    let mut row = priced_row(
                        a,
                        path,
                        root,
                        prior.filter(|r| r["paused"] != true),
                        &pricing,
                    );
                    if price_error && row["days"].as_object().is_some_and(|d| !d.is_empty()) {
                        row["warning"] = format!(
                            "定价目录无法读取或规则冲突，请检查价格。{}",
                            row["warning"].as_str().unwrap_or("")
                        )
                        .into();
                    }
                    row
                })
            },
        );
        *cache = Some(Snapshot {
            root,
            paths: keys,
            paused,
            finished: Instant::now(),
            rows: rows.clone(),
        });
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
    let r = summarize(
        collect::Scan {
            events: events.into(),
            ..Default::default()
        },
        "pi",
        &Value::Null,
    );
    let days = r["days"].as_object().unwrap();
    assert_eq!(days.len(), 5);
    let current = &days[&today.date_naive().to_string()]["m"];
    assert_eq!(current["hours"][12], 20);
    assert_eq!(current["parts"], json!([2, 4, 6, 8]));
    assert!(days.values().all(|d| d["m"]["sessions"] == json!([0])));
}

#[test]
fn snapshot_refresh_coalesces_and_manual_refresh_bypasses_ttl() {
    let now = Instant::now();
    assert!(snapshot_reusable(now, now - Duration::from_secs(1), true));
    assert!(!snapshot_reusable(now - Duration::from_secs(1), now, true));
    assert!(snapshot_reusable(now - Duration::from_secs(1), now, false));
    assert!(!snapshot_reusable(now - SNAPSHOT_TTL, now, false));
}

#[test]
fn source_failure_retains_previous_usage_and_marks_stale() {
    let root = tempfile::tempdir().unwrap();
    let invalid = root.path().join("not-a-log.txt");
    std::fs::write(&invalid, "invalid").unwrap();
    let a = super::adapter("codex").unwrap();
    let prior =
        json!({"kind":"codex","days":{"2026-12-27":{"m":{"parts":[1,2,3,4]}}},"scannedAt":123});
    let row = source_row(a, &invalid, root.path(), Some(&prior));
    assert_eq!(row["days"], prior["days"]);
    assert_eq!(row["scannedAt"], 123);
    assert_eq!(row["stale"], true);
    assert!(row["warning"].as_str().is_some_and(|s| !s.is_empty()));
}

#[test]
fn parallel_sources_preserve_adapter_order_and_empty_status() {
    let root = tempfile::tempdir().unwrap();
    let paths: Paths = ADAPTERS
        .iter()
        .map(|a| (a, root.path().join(a.kind)))
        .collect();
    let rows = scan_sources(&paths, root.path(), &[]);
    assert_eq!(rows.len(), paths.len());
    for (row, (adapter, _)) in rows.iter().zip(paths) {
        assert_eq!(row["kind"], adapter.kind);
        assert_eq!(row["detected"], false);
        assert_eq!(row["stale"], false);
        assert_eq!(row["days"], json!({}));
    }
}

#[test]
fn progress_arrives_before_slow_source_and_preserves_final_order() {
    use std::sync::atomic::{AtomicBool, Ordering};
    let root = tempfile::tempdir().unwrap();
    let paths: Paths = ["dsh", "codex", "pi"]
        .iter()
        .map(|k| (super::adapter(k).unwrap(), root.path().join(k)))
        .collect();
    let released = AtomicBool::new(false);
    let mut observed = Vec::new();
    let rows = scan_sources_with(
        &paths,
        root.path(),
        &[],
        |n, row| {
            observed.push((n, row["kind"].as_str().unwrap().to_owned()));
            if row["kind"] == "codex" {
                released.store(true, Ordering::Release);
            }
        },
        |a, _, _, _| {
            if a.kind == "dsh" {
                let deadline = Instant::now() + Duration::from_secs(2);
                while !released.load(Ordering::Acquire) && Instant::now() < deadline {
                    std::thread::sleep(Duration::from_millis(1));
                }
                assert!(
                    released.load(Ordering::Acquire),
                    "fast source not published before slow source"
                );
            }
            json!({"kind": a.kind, "days": {}})
        },
    );
    assert_eq!(observed.len(), 3);
    assert!(
        observed.iter().position(|(_, k)| k == "codex")
            < observed.iter().position(|(_, k)| k == "dsh")
    );
    assert_eq!(
        rows.iter()
            .map(|r| r["kind"].as_str().unwrap())
            .collect::<Vec<_>>(),
        ["dsh", "codex", "pi"]
    );
    assert!(rows.iter().all(|r| r.get("stale").is_none()));
}

// Opt-in benchmark, like collect::tests::installed_sources. Reads usage
// metadata from configured local roots, never modifies the client histories.
#[test]
#[ignore = "benchmarks installed local usage metadata with independent temporary caches"]
fn benchmark_installed_source_scans() {
    let root = tempfile::tempdir().unwrap();
    let paths: Paths = ADAPTERS
        .iter()
        .filter_map(|a| a.path().filter(|p| p.exists()).map(|p| (a, p)))
        .collect();
    assert!(!paths.is_empty());
    let start = Instant::now();
    let serial: Vec<_> = paths
        .iter()
        .map(|(a, p)| source_row(a, p, &root.path().join("serial"), None))
        .collect();
    let serial_ms = start.elapsed().as_millis();
    let start = Instant::now();
    let mut first_visible = None;
    let parallel = scan_sources_with(
        &paths,
        &root.path().join("parallel"),
        &[],
        |_, row| {
            if row["detected"] == true && row["days"].as_object().is_some_and(|d| !d.is_empty()) {
                first_visible.get_or_insert(start.elapsed().as_millis());
            }
        },
        source_row,
    );
    let parallel_ms = start.elapsed().as_millis();
    let start = Instant::now();
    let warm = scan_sources(&paths, &root.path().join("parallel"), &parallel);
    let warm_ms = start.elapsed().as_millis();
    let start = Instant::now();
    let snapshot = warm.clone();
    let snapshot_us = start.elapsed().as_micros();
    assert_eq!(serial.len(), parallel.len());
    assert_eq!(warm.len(), snapshot.len());
    if let Ok(expected) = std::env::var("O2A_BENCH_EXPECTED_TOKENS") {
        for scan in [&serial, &parallel, &warm] {
            let mut total = 0_i64;
            for source in scan {
                assert_eq!(source["stale"], false);
                for day in source["days"].as_object().unwrap().values() {
                    for model in day.as_object().unwrap().values() {
                        for n in model["parts"].as_array().unwrap() {
                            total += n.as_i64().unwrap();
                        }
                    }
                }
            }
            assert_eq!(total, expected.parse::<i64>().unwrap());
        }
    }
    println!("adapter_count={} serial_cold_ms={serial_ms} parallel_cold_ms={parallel_ms} parallel_warm_ms={warm_ms} snapshot_clone_us={snapshot_us}",paths.len());
    println!("first_visible_ms={first_visible:?}");
    println!(
        "parallel_scans={:?}",
        parallel
            .iter()
            .map(|row| (&row["kind"], &row["scanMs"], &row["stale"]))
            .collect::<Vec<_>>()
    );
}
