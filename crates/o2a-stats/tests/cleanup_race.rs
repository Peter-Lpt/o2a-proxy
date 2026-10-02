//! 清理与写入同时进行：保留期清理（构造新实例时触发）不能影响正在写入的当天数据，
//! 也不能删掉可能正在被写的临时文件。
//!
//! 这一条钉的是"清理误删"这一类事故：按日期/时间判断稍偏一点，就会把当天文件当成过期文件删掉，
//! 表现为"改配置或重启后当天统计突然清空"。

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use chrono::Local;
use serde_json::{json, Value};

use o2a_stats::stats::{CacheStats, CacheStatsConfig, Usage};

fn tmp_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("o2a-stats-race-{tag}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn cfg(dir: &Path, retention_days: i64) -> CacheStatsConfig {
    CacheStatsConfig {
        stats_dir: dir.to_path_buf(),
        retention_days,
        service: "svc".into(),
        service_id: "svc-id".into(),
        account: "acc-1".into(),
        account_name: "a1".into(),
        no_cost: false,
        pricing_path: None,
    }
}

fn usage(in_: i64, out: i64) -> Usage {
    Usage {
        input_tokens: in_,
        cache_read_input_tokens: 0,
        cache_creation_input_tokens: 0,
        output_tokens: out,
    }
}

fn read_jsonl(path: &Path) -> Vec<Value> {
    fs::read_to_string(path)
        .unwrap_or_default()
        .lines()
        .filter(|l| !l.trim().is_empty())
        .filter_map(|l| serde_json::from_str::<Value>(l).ok())
        .collect()
}

/// 写入与清理并发：当天记录一条不少，陈旧文件被清掉，新鲜的临时文件保留。
#[test]
fn cleanup_during_writes_keeps_today_and_fresh_tmp() {
    let dir = tmp_dir("race");
    let today = Local::now().format("%Y-%m-%d").to_string();
    let today_file = dir.join(format!("{today}.jsonl"));

    // 一个"很久以前"的数据文件：清理按**文件 mtime** 判断（最近被动过就算在用），
    // 所以这里要把 mtime 也拨回 40 天前，才是"过期文件"（保留期 1 天 → 应被清掉）
    let old_file = dir.join("2020-01-01.jsonl");
    fs::write(&old_file, "{\"timestamp\":\"2020-01-01T00:00:00\"}\n").unwrap();
    {
        use std::fs::{FileTimes, OpenOptions};
        use std::time::SystemTime;
        let f = OpenOptions::new().write(true).open(&old_file).unwrap();
        f.set_times(
            FileTimes::new().set_modified(SystemTime::now() - Duration::from_secs(40 * 86400)),
        )
        .unwrap();
    }

    // 一个正在写的临时文件（新鲜，绝不能删）与一个崩溃残留（陈旧，应清掉）
    let summary_dir = dir.join("summary").join("svc-id");
    fs::create_dir_all(&summary_dir).unwrap();
    let fresh_tmp = summary_dir.join(".2026-01-01.json.99999.1.tmp");
    fs::write(&fresh_tmp, "{}").unwrap();
    let stale_tmp = summary_dir.join(".2026-01-01.json.99999.2.tmp");
    fs::write(&stale_tmp, "{}").unwrap();
    {
        use std::fs::{FileTimes, OpenOptions};
        use std::time::SystemTime;
        let f = OpenOptions::new().write(true).open(&stale_tmp).unwrap();
        f.set_times(
            FileTimes::new().set_modified(SystemTime::now() - Duration::from_secs(40 * 86400)),
        )
        .unwrap();
    }

    // 写线程：连续写 60 条，每条之间留一点时间，让清理有机会"插进来"
    let writer = CacheStats::new(cfg(&dir, 1));
    let stop = Arc::new(AtomicBool::new(false));
    let written = Arc::new(Mutex::new(0usize));
    let (dir_w, stop_w, written_w) = (dir.clone(), stop.clone(), written.clone());
    let handle = std::thread::spawn(move || {
        // 另一个实例负责写（模拟另一个进程），同时它在自己构造时也会触发一次清理
        let other = CacheStats::new(cfg(&dir_w, 1));
        while !stop_w.load(Ordering::Relaxed) {
            other.record("m1", &usage(100, 5), None, None, None, false);
            *written_w.lock().unwrap() += 1;
            std::thread::sleep(Duration::from_millis(2));
        }
    });

    // 主线程在写入进行中反复构造实例（每次构造都会跑一遍 cleanup_old_files）：
    // 多来几轮，保证清理确实落在写入过程中（而不是写完之后）
    for _ in 0..10 {
        std::thread::sleep(Duration::from_millis(20));
        let _probe = CacheStats::new(cfg(&dir, 1));
        // 构造完顺手读一次当天汇总：清理不该让当天文件变得不可读
        let _ = writer.get_summary("day");
    }
    stop.store(true, Ordering::Relaxed);
    handle.join().unwrap();
    let total = *written.lock().unwrap();
    assert!(total >= 20, "写入线程应真的写了一定量记录，实际 {total}");

    // 当天记录：一条不少（清理不能碰当天文件）
    let recs = read_jsonl(&today_file);
    assert_eq!(
        recs.len(),
        total,
        "并发清理后当天记录应一条不少（写入 {total}，实际 {}）",
        recs.len()
    );

    // 陈旧的数据文件被清掉
    assert!(!old_file.exists(), "超过保留期的数据文件应被清理");
    // 新鲜的临时文件保留（可能正在被写），陈旧的被清掉
    assert!(fresh_tmp.exists(), "新鲜的临时文件不能删（可能正在写）");
    assert!(!stale_tmp.exists(), "陈旧的临时文件应被清理");

    let _ = fs::remove_dir_all(&dir);
}

/// 保留期为 0（= 保留全部）时，无论多旧的数据文件都不该被清理。
#[test]
fn zero_retention_keeps_everything_during_writes() {
    let dir = tmp_dir("zero");
    let old_file = dir.join("2020-01-01.jsonl");
    fs::write(
        &old_file,
        json!({"timestamp": "2020-01-01T00:00:00"}).to_string() + "\n",
    )
    .unwrap();
    let stats = CacheStats::new(cfg(&dir, 0));
    stats.record("m1", &usage(10, 1), None, None, None, false);
    // 再构造一个实例（又跑一次清理）
    let _again = CacheStats::new(cfg(&dir, 0));
    assert!(
        old_file.exists(),
        "retention<=0 表示保留全部，旧文件不能被清"
    );
    let today = Local::now().format("%Y-%m-%d").to_string();
    assert_eq!(
        read_jsonl(&dir.join(format!("{today}.jsonl"))).len(),
        1,
        "当天记录不受影响"
    );
    let _ = fs::remove_dir_all(&dir);
}
