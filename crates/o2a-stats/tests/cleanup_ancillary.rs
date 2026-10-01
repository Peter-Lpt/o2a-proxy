//! 保留期清理的边角覆盖：`.lock`（跨进程锁）与 `.tmp`（崩溃残留的原子写临时文件）
//! 也要清理，但不能误删可能正在被使用的文件；同时钉死数据文件（`.jsonl` / `.json`）
//! 的原有保留期行为与 `get_all_summary` 的日期列表口径。
//!
//! 时间戳用标准库 `File::set_times`（Rust 1.75+）显式设置，不引入新依赖。

use std::fs::{self, FileTimes, OpenOptions};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use o2a_stats::stats::{CacheStats, CacheStatsConfig};

fn tmp_dir(tag: &str) -> PathBuf {
    let dir =
        std::env::temp_dir().join(format!("o2a-stats-ancillary-{tag}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn cfg(dir: &Path) -> CacheStatsConfig {
    CacheStatsConfig {
        stats_dir: dir.to_path_buf(),
        retention_days: 30,
        service: "svc".into(),
        service_id: "svc-id".into(),
        account: "acc-1".into(),
        account_name: String::new(),
        no_cost: true,
        pricing_path: None,
    }
}

/// 建一个空文件并把 mtime / atime 一起拨到 `*_age_days` 天前。
fn make_file(path: &Path, mtime_age_days: u64, atime_age_days: u64) -> PathBuf {
    fs::write(path, b"").unwrap();
    let now = SystemTime::now();
    let f = OpenOptions::new().write(true).open(path).unwrap();
    f.set_times(
        FileTimes::new()
            .set_modified(now - Duration::from_secs(mtime_age_days * 86400))
            .set_accessed(now - Duration::from_secs(atime_age_days * 86400)),
    )
    .unwrap();
    path.to_path_buf()
}

/// 陈旧的 `.lock` / `.tmp` 被清理；新鲜的、以及"mtime 旧但最近被访问过"的锁文件保留。
#[test]
fn stale_lock_and_tmp_cleaned_fresh_kept() {
    let dir = tmp_dir("stale");
    let sub = dir.join("summary").join("svc-id");
    fs::create_dir_all(&sub).unwrap();

    // 明显陈旧（40 天）：锁文件 mtime/atime 都旧，临时文件同理
    let stale_lock = make_file(&dir.join("2026-01-01.json.lock"), 40, 40);
    let stale_tmp = make_file(&sub.join(".2026-01-01.json.999.0.tmp"), 40, 40);
    // 新鲜：mtime/atime 都是现在 → 不动（可能是当前进程正在用的锁）
    let fresh_lock = make_file(&dir.join("2026-02-02.json.lock"), 0, 0);
    let fresh_tmp = make_file(&sub.join(".2026-02-02.json.999.1.tmp"), 0, 0);
    // 锁文件保守规则：mtime 很旧（老锁文件会被反复复用），但 1 天内被访问过 → 保留
    let touched_lock = make_file(&dir.join("2026-01-03.json.lock"), 40, 0);

    let _ = CacheStats::new(cfg(&dir));

    assert!(!stale_lock.exists(), "陈旧 lock 应被清理");
    assert!(!stale_tmp.exists(), "陈旧 tmp 应被清理");
    assert!(fresh_lock.exists(), "新鲜 lock 必须保留");
    assert!(fresh_tmp.exists(), "新鲜 tmp 必须保留");
    assert!(
        touched_lock.exists(),
        "mtime 旧但最近被访问过的 lock 不能删（可能正被持锁）"
    );
}

/// 数据文件按原保留期规则清理；`.json.lock` 不进入 `get_all_summary` 的日期列表。
#[test]
fn retention_rules_and_summary_dates_unchanged() {
    let dir = tmp_dir("retention");
    let sub = dir.join("summary").join("svc-id");
    fs::create_dir_all(&sub).unwrap();

    let old_jsonl = make_file(&dir.join("2026-06-01.jsonl"), 40, 40);
    let old_summary = make_file(&sub.join("2026-06-01.json"), 40, 40);
    let fresh_jsonl = make_file(&dir.join("keep.jsonl"), 0, 0);

    let today = chrono::Local::now().format("%Y-%m-%d").to_string();
    fs::write(
        sub.join(format!("{today}.json")),
        serde_json::json!({"hours": {"09": {"requests": 1}}}).to_string(),
    )
    .unwrap();

    let stats = CacheStats::new(cfg(&dir));
    assert!(!old_jsonl.exists(), "超保留期 jsonl 仍应清理");
    assert!(!old_summary.exists(), "超保留期 summary 仍应清理");
    assert!(fresh_jsonl.exists(), "未超保留期的 jsonl 保留");

    // 锁文件按扩展名过滤不会进日期并集：即使日期形状像日期（1900-01-01）也不该出现
    let lock = make_file(&dir.join("1900-01-01.json.lock"), 0, 0);
    let all = stats.get_summary("all");
    let days: Vec<String> = all["days"]
        .as_array()
        .unwrap()
        .iter()
        .map(|d| d["date"].as_str().unwrap_or("").to_string())
        .collect();
    assert!(
        days.contains(&today),
        "今天的 summary 应在日期列表里：{days:?}"
    );
    assert!(
        !days.iter().any(|d| d.starts_with("1900")),
        "lock 文件不得混进日期列表：{days:?}"
    );
    assert!(lock.exists(), "新鲜 lock 与日期列表互不影响");
}
