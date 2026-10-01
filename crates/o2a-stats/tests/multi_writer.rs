//! 聚合模式下 summary 的多写方（多进程）行为：
//! - 两个独立 CacheStats 实例并发写同一天，summary 合计不能丢；
//! - summary 写回是原子替换，失败不破坏旧文件、不残留 *.tmp；
//! - 一致性自检能报出 JSONL 与 summary 的偏差；
//! - 取不到跨进程锁时有界退化，不阻塞写入路径。

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Barrier};
use std::thread;
use std::time::{Duration, Instant};

use chrono::Local;
use serde_json::{json, Value};

use o2a_stats::stats::{CacheStats, CacheStatsConfig, Usage};

fn tmp_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "o2a-stats-mw-{tag}-{}-{:?}",
        std::process::id(),
        std::thread::current().id()
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

/// 两个"进程"共用同一份配置：同一统计目录、同一服务、同一天。
/// 注意 StatsRegistry::get 按"服务 + 账号 + 计价口径"键去重，同一服务同一账号
/// 只会给出同一个实例，因此这里用两次 CacheStats::new 造出两个互不共享内存 Mutex
/// 的实例，模拟 `--entry` 与 `--service <id>` 两个进程。
fn cfg(dir: &Path) -> CacheStatsConfig {
    CacheStatsConfig {
        stats_dir: dir.to_path_buf(),
        retention_days: 30,
        service: "svc".into(),
        service_id: "svc-id".into(),
        account: "acc-1".into(),
        account_name: String::new(),
        no_cost: true, // 不触发定价重放，聚焦聚合写入
        pricing_path: None,
    }
}

fn usage(input: i64, read: i64, write: i64, output: i64) -> Usage {
    Usage {
        input_tokens: input,
        cache_read_input_tokens: read,
        cache_creation_input_tokens: write,
        output_tokens: output,
    }
}

fn today() -> String {
    Local::now().format("%Y-%m-%d").to_string()
}

/// 解析 summary 文件（不存在/坏 JSON 都视为失败）。
fn read_summary(stats: &CacheStats, date: &str) -> Value {
    let p = stats.summary_root().join(format!("{date}.json"));
    let raw = fs::read_to_string(&p).unwrap_or_else(|e| panic!("summary 不可读 {p:?}: {e}"));
    serde_json::from_str(&raw).unwrap_or_else(|e| panic!("summary 不是合法 JSON: {e}"))
}

fn summary_requests(stats: &CacheStats, date: &str) -> i64 {
    read_summary(stats, date)
        .get("hours")
        .and_then(|h| h.as_object())
        .map(|hours| {
            hours
                .values()
                .map(|h| h["requests"].as_i64().unwrap_or(0))
                .sum()
        })
        .unwrap_or(0)
}

fn jsonl_records(dir: &Path, date: &str) -> i64 {
    let raw = fs::read_to_string(dir.join(format!("{date}.jsonl"))).unwrap();
    raw.lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .filter(|l| serde_json::from_str::<Value>(l).is_ok())
        .count() as i64
}

/// 目录里残留的临时文件（原子写失败时应被清理干净）。
fn tmp_files(dir: &Path) -> Vec<PathBuf> {
    let Ok(entries) = fs::read_dir(dir) else {
        return Vec::new();
    };
    entries
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().and_then(|x| x.to_str()) == Some("tmp"))
        .collect()
}

/// 核心用例：两个独立实例并发写同一天，summary 合计必须等于写入条数。
/// 修复前 update_hourly_summary 是"读整个文件 → 改 → 截断重写"且无互斥，
/// 两个写方并发时后写者覆盖先写者，这里的合计会明显小于 total。
#[test]
fn two_instances_concurrent_writes_do_not_lose_summary_counts() {
    let dir = tmp_dir("concurrent");
    let writers = 2usize;
    let per_writer = 200usize;
    let total = (writers * per_writer) as i64;
    let barrier = Arc::new(Barrier::new(writers));

    let mut handles = Vec::new();
    for _ in 0..writers {
        let stats = CacheStats::new(cfg(&dir));
        let barrier = barrier.clone();
        handles.push(thread::spawn(move || {
            barrier.wait(); // 尽量让两边同时进入读-改-写
            for i in 0..per_writer {
                stats.record(
                    "qwen-plus",
                    &usage(1000 + i as i64, 5000, 200, 500),
                    None,
                    None,
                    None,
                    false,
                );
            }
        }));
    }
    for h in handles {
        h.join().unwrap();
    }

    let date = today();
    let stats = CacheStats::new(cfg(&dir));
    // 核心断言：summary 合计 == 总条数（修复前这里必然小于 total）
    assert_eq!(
        summary_requests(&stats, &date),
        total,
        "summary 少计：并发写覆盖导致丢失"
    );
    // JSONL 侧：一条记录一次 write 落盘，两个写方并发也不能穿插或丢行
    assert_eq!(jsonl_records(&dir, &date), total, "JSONL 追加写丢行/串行");
    // 正常写入路径不残留临时文件
    assert!(
        tmp_files(&stats.summary_root()).is_empty(),
        "summary 目录残留 *.tmp"
    );
    // 自检：JSONL 记录数与 summary 合计都等于总条数、无偏差
    let report = stats.check_day_consistency(&date).unwrap();
    assert_eq!(report.jsonl_records, total, "自检查到的 JSONL 记录数不对");
    assert_eq!(report.summary_requests, total);
    assert!(report.is_consistent(), "自检报出偏差: {report:?}");
}

/// 原子写：正常写入后 summary 可解析、无临时文件残留；
/// 写入失败（rename 目标被占用成目录）时旧目标不被破坏，且不留 *.tmp。
#[test]
fn summary_write_is_atomic_and_keeps_old_file_on_failure() {
    let dir = tmp_dir("atomic");
    let stats = CacheStats::new(cfg(&dir));
    let date = today();

    stats.record("m", &usage(10, 0, 0, 1), None, None, None, false);
    assert_eq!(summary_requests(&stats, &date), 1);
    let parsed = read_summary(&stats, &date);
    assert_eq!(parsed["date"], json!(date));
    assert!(tmp_files(&stats.summary_root()).is_empty());

    // 注入失败：把 summary 目标变成目录，rename 覆盖必然失败
    let path = stats.summary_root().join(format!("{date}.json"));
    let before = fs::read(&path).unwrap();
    fs::remove_file(&path).unwrap();
    fs::create_dir(&path).unwrap();

    stats.record("m", &usage(10, 0, 0, 1), None, None, None, false);
    assert!(path.is_dir(), "写入失败不能破坏既有目标");
    assert!(
        tmp_files(&stats.summary_root()).is_empty(),
        "写入失败后仍残留 *.tmp"
    );

    // 故障排除后写入恢复正常
    fs::remove_dir(&path).unwrap();
    fs::write(&path, &before).unwrap();
    stats.record("m", &usage(10, 0, 0, 1), None, None, None, false);
    assert_eq!(summary_requests(&stats, &date), 2);
    assert!(tmp_files(&stats.summary_root()).is_empty());
}

/// 一致性自检：手工把 summary 改坏（少记 2 条）后必须报出正确偏差。
#[test]
fn consistency_check_reports_missing_records() {
    let dir = tmp_dir("consistency");
    let stats = CacheStats::new(cfg(&dir));
    for _ in 0..5 {
        stats.record("m", &usage(1, 0, 0, 1), None, None, None, false);
    }
    let date = today();

    let ok = stats.verify_today().expect("有数据时应返回报告");
    assert_eq!(ok.date, date);
    assert_eq!(ok.service, "svc-id");
    assert_eq!(ok.jsonl_records, 5);
    assert_eq!(ok.summary_requests, 5);
    assert_eq!(ok.diff, 0);
    assert!(ok.is_consistent());

    // 手工少记 2 条（模拟旧实现的覆盖丢失）
    let path = stats.summary_root().join(format!("{date}.json"));
    let mut v: Value = serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
    let hour = Local::now().format("%H").to_string();
    let n = v["hours"][&hour]["requests"].as_i64().unwrap();
    v["hours"][&hour]["requests"] = json!(n - 2);
    fs::write(&path, serde_json::to_string(&v).unwrap()).unwrap();

    let report = stats.check_day_consistency(&date).expect("应返回报告");
    assert_eq!(report.jsonl_records, 5);
    assert_eq!(report.summary_requests, 3);
    assert_eq!(report.diff, 2);
    assert!(!report.is_consistent());

    // 无数据的目录不产生报告
    let empty = tmp_dir("consistency-empty");
    let stats = CacheStats::new(cfg(&empty));
    assert!(stats.check_day_consistency(&date).is_none());
}

/// 锁被别的写方长时间占用时：有界退化，JSONL 照常落盘，不阻塞请求路径。
#[test]
fn held_lock_degrades_bounded_and_still_writes_jsonl() {
    let dir = tmp_dir("lock-held");
    let stats = CacheStats::new(cfg(&dir));
    let date = today();

    // 用另一个文件描述符抢先持有同一把锁（flock 以打开文件描述为粒度，
    // 同一进程内独立 fd 同样互斥，等价于另一个进程持锁）
    let lock_path = stats.summary_root().join(format!("{date}.json.lock"));
    fs::create_dir_all(stats.summary_root()).unwrap();
    let held = fs::OpenOptions::new()
        .create(true)
        .read(true)
        .write(true)
        .truncate(false)
        .open(&lock_path)
        .unwrap();
    held.lock().unwrap();

    let start = Instant::now();
    stats.record("m", &usage(1, 0, 0, 1), None, None, None, false);
    let elapsed = start.elapsed();
    assert!(
        elapsed < Duration::from_secs(5),
        "取锁失败必须退化为尽力写入，不能长时间阻塞: {elapsed:?}"
    );
    let jsonl = fs::read_to_string(dir.join(format!("{date}.jsonl"))).unwrap();
    assert_eq!(jsonl.lines().count(), 1, "JSONL 追加写不依赖锁");

    held.unlock().unwrap();
    // 锁释放后写入恢复常态：第一条（降级写入）也落了 summary，第二条累加到 2
    stats.record("m", &usage(1, 0, 0, 1), None, None, None, false);
    assert_eq!(summary_requests(&stats, &date), 2);
}
