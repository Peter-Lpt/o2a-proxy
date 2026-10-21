//! o2a-stats 集成测试（记录/聚合语义 + 格式快照）。

use std::fs;
use std::path::{Path, PathBuf};

use chrono::Local;
use filetime::{set_file_mtime, FileTime};
use serde_json::{json, Value};

use o2a_stats::query::{get_account_summary, ServiceSummaryRef, StatsEnv};
use o2a_stats::registry::{is_cache_stats_enabled_with, StatsRegistry};
use o2a_stats::stats::{CacheStats, CacheStatsConfig, Usage};

mod common;

fn tmp_dir(tag: &str) -> PathBuf {
    common::tmp_dir("o2a-stats-test", tag)
}

fn cfg(dir: &Path, service: &str, service_id: &str, account: &str) -> CacheStatsConfig {
    common::cfg(dir, service, service_id, account)
}

fn usage(in_: i64, read: i64, write: i64, out: i64) -> Usage {
    common::usage(in_, read, write, out)
}

fn read_jsonl(dir: &Path) -> Vec<Value> {
    common::read_jsonl(&dir.join(format!("{}.jsonl", Local::now().format("%Y-%m-%d"))))
}

/// 基本记录 + JSONL 字段。
#[test]
fn basic_record_fields() {
    let dir = tmp_dir("basic");
    let stats = CacheStats::new(cfg(&dir, "", "", "acc-1"));
    stats.record(
        "qwen-plus",
        &usage(1000, 5000, 200, 500),
        None,
        None,
        None,
        false,
    );

    let recs = read_jsonl(&dir);
    assert_eq!(recs.len(), 1);
    let rec = &recs[0];
    assert_eq!(rec["model"], "qwen-plus");
    assert_eq!(rec["status"], "ok");
    assert_eq!(rec["input_tokens"], 1000);
    assert_eq!(rec["cache_read_tokens"], 5000);
    assert_eq!(rec["cache_write_tokens"], 200);
    assert_eq!(rec["output_tokens"], 500);
    assert!((rec["cache_hit_rate"].as_f64().unwrap() - 5000.0 / 6000.0).abs() < 0.0001);
    assert!((rec["cache_coverage"].as_f64().unwrap() - 5000.0 / 6200.0).abs() < 0.0001);
    // 必有字段
    for k in [
        "timestamp",
        "service",
        "account",
        "cost",
        "cache_hit_rate",
        "cache_coverage",
    ] {
        assert!(rec.get(k).is_some(), "missing {k}");
    }
    // 无 service_id（空）→ 不写
    assert!(rec.get("service_id").is_none());
    // 空计价目录 → cost 0
    assert_eq!(rec["cost"], 0.0);
}

/// 条件字段：service_id / batch / upstream_model / error / meta。
#[test]
fn conditional_fields() {
    let dir = tmp_dir("cond");
    let mut c = cfg(&dir, "svc-a", "svc-aaa", "acc-1");
    c.no_cost = true;
    let stats = CacheStats::new(c);

    // 错误记录：usage 空 + error
    stats.record(
        "m",
        &Usage::default(),
        Some("upstream HTTP 500"),
        None,
        None,
        false,
    );
    // batch + upstream_model + meta
    let meta = serde_json::json!({"duration_ms": 2500.0, "first_token_ms": 1000.0, "output_tokens_per_sec": 666.6666666666666});
    stats.record(
        "alias",
        &usage(10, 20, 0, 1000),
        None,
        Some(&meta),
        Some("m1"),
        true,
    );

    let recs = read_jsonl(&dir);
    assert_eq!(recs[0]["status"], "error");
    assert_eq!(recs[0]["error"], "upstream HTTP 500");
    assert_eq!(recs[0]["input_tokens"], 0);

    let r = &recs[1];
    assert_eq!(r["status"], "ok");
    assert_eq!(r["service_id"], "svc-aaa");
    assert_eq!(r["batch"], true);
    assert_eq!(r["upstream_model"], "m1");
    assert_eq!(r["model"], "alias");
    // duration_ms = 2500, first_token_ms = 1000（round2）
    assert_eq!(r["duration_ms"], 2500.0);
    assert_eq!(r["first_token_ms"], 1000.0);
    // 速度 = 1000 / (2.5-1.0) = 666.666.. → 666.67
    assert_eq!(r["output_tokens_per_sec"], 666.67);
    // no_cost → cost 0
    assert_eq!(r["cost"], 0.0);
}

/// half-even tie：13/20000 = 0.00065 → 0.0006（期望值由 Python 实现算好）。
#[test]
fn banker_rounding_tie_in_record() {
    let dir = tmp_dir("tie");
    let stats = CacheStats::new(cfg(&dir, "", "", "acc-1"));
    stats.record("m", &usage(19987, 13, 0, 0), None, None, None, false);
    let rec = &read_jsonl(&dir)[0];
    assert_eq!(rec["cache_hit_rate"], 0.0006);
}

/// 多条记录的 day/hour 查询。
#[test]
fn summary_query_day_hour() {
    let dir = tmp_dir("summary");
    let stats = CacheStats::new(cfg(&dir, "", "", "acc-1"));
    for i in 0..3 {
        stats.record(
            "qwen-plus",
            &usage(1000 + i * 100, 5000 + i * 500, 200, 500),
            None,
            None,
            None,
            false,
        );
    }
    let s = stats.get_summary("day");
    assert_eq!(s["period"], "day");
    let dt = &s["daily_total"];
    assert_eq!(dt["requests"], 3);
    assert_eq!(dt["total_input_tokens"], 1000 + 1100 + 1200);
    assert_eq!(dt["total_cache_read_tokens"], 5000 + 5500 + 6000);
    // hours：单小时一条，hour 标签 = dateT{HH}:00:00
    let hours = s["hours"].as_array().unwrap();
    assert!(!hours.is_empty());
    let today = Local::now().format("%Y-%m-%d").to_string();
    assert!(hours
        .iter()
        .all(|h| h["hour"].as_str().unwrap().starts_with(&today)));
    // 空 summary JSONL 回退场景不适用（有 JSONL），daily avg 字段存在
    assert!(dt.get("avg_cache_hit_rate").is_some());

    let hs = stats.get_summary("hour");
    assert_eq!(hs["period"], "hour");
    assert_eq!(hs["requests"], 3);

    // all：日期来自 summary 目录文件
    let all = stats.get_summary("all");
    assert_eq!(all["period"], "all");
    assert_eq!(all["days"].as_array().unwrap().len(), 1);
    assert_eq!(all["total"]["requests"], 3);
}

/// 月份视图：只扫本月的 `YYYY-MM-DD.jsonl`，按（账号, 日期）汇总四类 tokens，
/// **不按实例账号过滤**（读取端要拿全部账号的种子）；`month_seed_before` 只算更早日期。
#[test]
fn month_view_by_account_and_seed() {
    let dir = tmp_dir("month-view");
    let month = Local::now().format("%Y-%m").to_string();
    let d10 = format!("{month}-10");
    let d11 = format!("{month}-11");
    // 10 号：acc-1 两条（1+2=3、3+4=7 → 当日 10）、acc-2 一条（100）
    fs::write(
        dir.join(format!("{d10}.jsonl")),
        format!(
            "{}\n{}\n{}\n",
            json!({"timestamp": format!("{d10}T01:00:00"), "account": "acc-1", "service": "s",
                   "input_tokens": 1, "output_tokens": 2}),
            json!({"timestamp": format!("{d10}T02:00:00"), "account": "acc-1", "service": "s",
                   "input_tokens": 3, "output_tokens": 4}),
            json!({"timestamp": format!("{d10}T03:00:00"), "account": "acc-2", "service": "s",
                   "input_tokens": 100}),
        ),
    )
    .unwrap();
    // 11 号：acc-1 一条（50）
    fs::write(
        dir.join(format!("{d11}.jsonl")),
        format!(
            "{}\n",
            json!({"timestamp": format!("{d11}T01:00:00"), "account": "acc-1", "service": "s",
                   "input_tokens": 50})
        ),
    )
    .unwrap();
    // 别的月份、以及非 .jsonl 的文件都不该被算进来
    fs::write(
        dir.join("2000-01-01.jsonl"),
        format!("{}\n", json!({"account": "acc-1", "input_tokens": 9999})),
    )
    .unwrap();
    fs::write(dir.join(format!("{d10}.json")), "{}").unwrap();

    let view = o2a_stats::month_tokens_by_account(&dir, &month);
    assert_eq!(view["acc-1"][&d10], 10, "同日多条按账号累加：{view:?}");
    assert_eq!(view["acc-2"][&d10], 100);
    assert_eq!(view["acc-1"][&d11], 50);
    assert!(!view["acc-1"].contains_key("2000-01-01"), "别的月份不计入");

    // 种子只算"更早日期"，与具体日期无关地复用同一份视图
    assert_eq!(o2a_stats::month_seed_before(&view, "acc-1", &d11), 10);
    assert_eq!(o2a_stats::month_seed_before(&view, "acc-1", &d10), 0);
    assert_eq!(o2a_stats::month_seed_before(&view, "acc-2", &d11), 100);
    assert_eq!(o2a_stats::month_seed_before(&view, "acc-9", &d11), 0);
}

/// 无数据时的 day/hour 形状。
#[test]
fn empty_summary_shapes() {
    let dir = tmp_dir("empty");
    let stats = CacheStats::new(cfg(&dir, "", "", "acc-1"));
    let today = Local::now().format("%Y-%m-%d").to_string();
    let hour = Local::now().format("%H").to_string();
    assert_eq!(
        stats.get_summary("day"),
        json!({"period":"day","date":today,"requests":0})
    );
    assert_eq!(
        stats.get_summary("hour"),
        json!({"period":"hour","hour":format!("{today}T{hour}"),"requests":0})
    );
    assert_eq!(
        stats.get_summary("week"),
        json!({"error":"unknown period: week"})
    );
}

/// summary JSON 回退：无 JSONL、有 summary 文件（清内部字段、cost 用文件值）。
#[test]
fn summary_file_fallback() {
    let dir = tmp_dir("fallback");
    let mut c = cfg(&dir, "svc-a", "svc-aaa", "acc-1");
    c.no_cost = true;
    let stats = CacheStats::new(c);
    let today = Local::now().format("%Y-%m-%d").to_string();
    let path = dir
        .join("summary")
        .join("svc-aaa")
        .join(format!("{today}.json"));
    fs::write(
        &path,
        json!({
            "date": today,
            "hours": {
                "09": {"requests": 2, "total_input_tokens": 100, "total_cache_read_tokens": 200,
                        "total_cache_write_tokens": 0, "total_output_tokens": 50,
                        "total_cost": 1.5, "_hit_rate_sum": 1.3333, "_coverage_sum": 1.3333}
            }
        })
        .to_string(),
    )
    .unwrap();
    // JSONL 不存在 → 走 summary 回退
    let s = stats.get_summary("day");
    let hours = s["hours"].as_array().unwrap();
    assert_eq!(hours.len(), 1);
    assert_eq!(hours[0]["hour"], format!("{today}T09:00:00"));
    assert_eq!(hours[0]["requests"], 2);
    assert_eq!(hours[0]["total_cost"], 1.5);
    // 平均命中率 = 1.3333/2 = 0.66665，按 half-even 保留 4 位为 0.6666（断言留 1e-4 容差）
    assert!((hours[0]["avg_cache_hit_rate"].as_f64().unwrap() - 1.3333 / 2.0).abs() < 1e-4);
    assert_eq!(s["daily_total"]["total_cost"], 1.5);
    assert_eq!(s["daily_total"]["requests"], 2);
}

/// retention 外文件清理（jsonl + summary 子目录）。
#[test]
fn retention_cleanup() {
    let dir = tmp_dir("cleanup");
    fs::create_dir_all(dir.join("summary").join("svc-old")).unwrap();
    let old_file = dir.join("2026-06-01.jsonl");
    fs::write(&old_file, "{}\n").unwrap();
    let old_summary = dir.join("summary").join("svc-old").join("2026-06-01.json");
    fs::write(&old_summary, "{}").unwrap();
    let new_file = dir.join("keep.jsonl");
    fs::write(&new_file, "{}\n").unwrap();
    let old = FileTime::from_unix_time(Local::now().timestamp() - 40 * 86400, 0);
    set_file_mtime(&old_file, old).unwrap();
    set_file_mtime(&old_summary, old).unwrap();

    let _ = CacheStats::new(cfg(&dir, "", "", "acc-1"));
    assert!(!old_file.exists(), "old jsonl should be cleaned");
    assert!(!old_summary.exists(), "old summary should be cleaned");
    assert!(new_file.exists(), "fresh file kept");
}

/// 新累计口径：同账号、同自然月的**全部已落盘记录**都计入，不再按 timestamp 开窗。
/// 时间戳只用来定位月份 —— 同一秒的两条、以及时间戳更晚的记录都必须计入。
#[test]
fn month_cumulative_tokens_ignores_timestamp_order() {
    let dir = tmp_dir("cumul");
    fs::create_dir_all(&dir).unwrap();
    let month = Local::now().format("%Y-%m").to_string();
    let same_ts = format!("{month}-10T10:00:00");
    // 4 条：同一秒的同账号两条 / 时间戳更晚的同账号一条 / 他账号一条
    let lines = format!(
        "{}\n{}\n{}\n{}\n",
        json!({"timestamp": same_ts, "account": "acc-1",
               "input_tokens": 10, "cache_read_tokens": 0, "cache_write_tokens": 0, "output_tokens": 5}),
        json!({"timestamp": same_ts, "account": "acc-1",
               "input_tokens": 100, "cache_read_tokens": 0, "cache_write_tokens": 0, "output_tokens": 50}),
        json!({"timestamp": format!("{month}-28T23:59:59"), "account": "acc-1",
               "input_tokens": 20, "cache_read_tokens": 0, "cache_write_tokens": 0, "output_tokens": 15}),
        json!({"timestamp": same_ts, "account": "acc-2",
               "input_tokens": 999, "cache_read_tokens": 0, "cache_write_tokens": 0, "output_tokens": 999})
    );
    fs::write(dir.join(format!("{month}-15.jsonl")), lines).unwrap();
    let stats = CacheStats::new(cfg(&dir, "", "", "acc-1"));
    // 同账号合计 15 + 150 + 35 = 200（含同一秒的两条与时间戳更晚的一条）
    assert_eq!(stats.month_cumulative_tokens_so_far(&same_ts), 200);
    // 传任意时间戳都只用来定月份，结果相同（旧口径此处是"开窗"）
    assert_eq!(
        stats.month_cumulative_tokens_so_far(&format!("{month}-25T00:00:00")),
        200
    );
    // 文件未变时命中缓存，值不变
    assert_eq!(
        stats.month_cumulative_tokens_so_far(&format!("{month}-25T00:00:00")),
        200
    );
    let fresh = CacheStats::new(cfg(&dir, "", "", "acc-1"));
    assert_eq!(
        fresh.month_cumulative_tokens_so_far(&format!("{month}-25T00:00:00")),
        200
    );
}

/// 月累计只按**账号**归并：失败记录（`status=error`）与其它服务的记录同样占位，
/// 而账号维度之外的记录不计入。这是明确的口径选择，写入侧与读取侧重放都必须一致 ——
/// 额度是按账号买的，账号下的失败调用同样消耗了上游额度，按服务或按成功与否切分都会
/// 让后续记录拿到的累计偏小、额度少冲抵（费用偏高）。
#[test]
fn month_cumulative_counts_error_and_other_service_records() {
    let dir = tmp_dir("cumul-error");
    let month = Local::now().format("%Y-%m").to_string();
    let d15 = format!("{month}-15");
    let d16 = format!("{month}-16");
    let ts = format!("{d15}T10:00:00");
    // 65（失败）+ 25（另一个服务）+ 1998（他账号，不计入）→ 本账号累计 90
    let lines = format!(
        "{}\n{}\n{}\n",
        json!({"timestamp": ts, "service": "svc-1", "service_id": "svc-1", "account": "acc-1",
               "status": "error", "error": "upstream HTTP 500",
               "input_tokens": 60, "cache_read_tokens": 0, "cache_write_tokens": 0, "output_tokens": 5}),
        json!({"timestamp": ts, "service": "svc-2", "service_id": "svc-2", "account": "acc-1",
               "status": "ok",
               "input_tokens": 20, "cache_read_tokens": 0, "cache_write_tokens": 0, "output_tokens": 5}),
        json!({"timestamp": ts, "service": "svc-1", "service_id": "svc-1", "account": "acc-2",
               "status": "error",
               "input_tokens": 999, "cache_read_tokens": 0, "cache_write_tokens": 0, "output_tokens": 999})
    );
    fs::write(dir.join(format!("{d15}.jsonl")), lines).unwrap();
    // 写入侧口径：此刻当月只有 15 号这个文件，累计应是 90（失败 65 + 跨服务 25）
    let writer = CacheStats::new(cfg(&dir, "svc-1", "svc-1", "acc-1"));
    assert_eq!(writer.month_cumulative_tokens_so_far(&ts), 90);

    // 次日再落一条：它看到的当月底数就是上面那 90（写入侧口径）
    fs::write(
        dir.join(format!("{d16}.jsonl")),
        format!(
            "{}\n",
            json!({"timestamp": format!("{d16}T10:00:00"), "service": "svc-1", "service_id": "svc-1",
                   "account": "acc-1", "model": "m-quota", "status": "ok",
                   "input_tokens": 40, "cache_read_tokens": 0, "cache_write_tokens": 0, "output_tokens": 0})
        ),
    )
    .unwrap();
    // 额度 100：底数 90 → 本次 40 只剩 10 → ratio 0.25 → 40 × 1.0 / 百万 × 0.25
    fs::write(
        dir.join("pricing.json"),
        json!({"prov": {"models": {"m-quota": {
            "tiers": [{"input": 1.0, "output": 0.0}], "free_quota": 100
        }}}})
        .to_string(),
    )
    .unwrap();
    let stats = CacheStats::new(cfg(&dir, "svc-1", "svc-1", "acc-1"));

    // 15 号那天本实例只有一条记录，而且它是失败记录：现在失败记录同样出一天汇总
    // （请求数与费用都计入，与写入侧 summary 及桌面统计页一致）。
    let d15_sum = stats
        .load_day_summary(&d15)
        .expect("失败记录也要出一天汇总");
    assert_eq!(d15_sum["daily_total"]["requests"], 1);
    // 16 号那条重算出来的费用必须承认 15 号占的位：ratio 0.25 → 0.00001。
    // 若失败记录或跨服务记录被漏掉（底数只剩 25），ratio 会封顶为 1 → 0.00004。
    let day = stats.load_day_summary(&d16).expect("16 号应有一天汇总");
    assert_eq!(day["daily_total"]["requests"], 1);
    let cost = day["daily_total"]["total_cost"].as_f64().unwrap();
    assert!(
        (cost - 0.00001).abs() < 1e-9,
        "失败记录与跨服务记录必须占位：got={cost} want=0.00001 {day}"
    );
}

/// 失败记录参与日/小时汇总：请求数与 tokens 都计入，且重放路径与写入侧一致。
///
/// 写入侧 `update_hourly_summary` 逐条累加（不区分 status），桌面统计页也把 error
/// 算进 requests 并另用 errors 单列错误数；失败的请求同样占用过上游 tokens。
/// 读取侧曾经跳过 error，会让「JSONL 重放」与「summary 回退」对同一天给出不同数字。
#[test]
fn day_summary_counts_error_records_like_write_side() {
    let dir = tmp_dir("day-error");
    fs::write(
        dir.join("pricing.json"),
        json!({"prov": {"models": {"m-err": {"tiers": [{"input": 1.0, "output": 2.0}]}}}})
            .to_string(),
    )
    .unwrap();
    let stats = CacheStats::new(cfg(&dir, "svc-e", "svc-e", "acc-1"));
    // 成功一条 + 失败一条（失败记录带部分 usage：上游已计费但流中断是真实场景）
    stats.record("m-err", &usage(1000, 0, 0, 500), None, None, None, false);
    stats.record(
        "m-err",
        &usage(300, 0, 0, 100),
        Some("upstream HTTP 500"),
        None,
        None,
        false,
    );

    let day = stats.get_summary("day");
    let dt = &day["daily_total"];
    assert_eq!(dt["requests"], 2, "失败记录也要计入请求数：{day}");
    assert_eq!(dt["total_input_tokens"], 1300);
    assert_eq!(dt["total_output_tokens"], 600);
    // 费用按当前价目表重算，失败那条同样计费：(1000+300)/1e6 × 1.0 + (500+100)/1e6 × 2.0
    let cost = dt["total_cost"].as_f64().unwrap();
    assert!(
        (cost - (1300e-6 + 1200e-6)).abs() < 1e-9,
        "失败记录的费用也要计入：got={cost} {day}"
    );
    assert_eq!(stats.get_summary("hour")["requests"], 2);

    // 同一天的写入侧 summary 也是 2 条 —— 两条路径必须一致，否则一致性自检会误报
    let today = Local::now().format("%Y-%m-%d").to_string();
    let report = stats
        .check_day_consistency(&today)
        .expect("当天有记录，应给出一致性报告");
    assert_eq!(report.jsonl_records, 2);
    assert_eq!(report.summary_requests, 2);
    assert!(report.is_consistent(), "{report:?}");
}

/// 构造"夹具记录与紧随其后的 record 落在同一秒"的场景，返回新写入的那条记录。
///
/// 同一秒正是本次修复要覆盖的场景：旧口径按"时间戳严格早于本条"判定先后，同秒记录
/// 互不可见。这里写出夹具后立刻 record 并比对两者时间戳，跨秒就清文件重来，
/// 保证夹具与新记录的时间戳真的相同。
fn record_with_same_second_fixture(
    dir: &Path,
    stats: &CacheStats,
    fixture: &Value,
    model: &str,
    u: &Usage,
) -> Value {
    let date = Local::now().format("%Y-%m-%d").to_string();
    let path = dir.join(format!("{date}.jsonl"));
    for _ in 0..200 {
        let ts = Local::now().format("%Y-%m-%dT%H:%M:%S").to_string();
        let mut f = fixture.clone();
        f["timestamp"] = json!(ts);
        fs::write(&path, format!("{f}\n")).unwrap();
        // 夹具文件被反复重写且长度不变，清缓存避免 mtime 同纳秒时命中旧值
        stats.clear_pricing_cache();
        stats.record(model, u, None, None, None, false);
        let recs = read_jsonl(dir);
        if recs.len() == 2 && recs[1]["timestamp"] == json!(ts) {
            return recs[1].clone();
        }
    }
    panic!("无法构造同一秒的夹具（200 次都跨秒）");
}

/// 同秒不再丢累计（写入侧）：先落一条同账号、同一秒的 400 tokens 记录，再 record 一条。
/// 后者的 cost 必须按"累计已含 400"冲抵，而不是按累计 0 的原价。
#[test]
fn same_second_record_counts_toward_quota() {
    let dir = tmp_dir("same-second");
    fs::write(
        dir.join("pricing.json"),
        json!({"prov": {"models": {"m-quota": {
            "tiers": [{"input": 1.0, "output": 2.0}], "free_quota": 500
        }}}})
        .to_string(),
    )
    .unwrap();
    let stats = CacheStats::new(cfg(&dir, "svc-1", "svc-1", "acc-1"));
    let fixture = json!({
        "timestamp": "", "service": "svc-1", "service_id": "svc-1", "account": "acc-1",
        "model": "m-quota", "status": "ok",
        "input_tokens": 400, "cache_read_tokens": 0, "cache_write_tokens": 0,
        "output_tokens": 0, "cost": 0.0
    });
    let rec =
        record_with_same_second_fixture(&dir, &stats, &fixture, "m-quota", &usage(400, 0, 0, 0));
    // 原价 = 400 × 1.0 / 百万 = 0.0004；累计 400、额度 500 → 剩余 100 → ratio 0.25
    // 旧口径（同秒不计）会得到累计 0 → ratio 1 → 0.0004。
    let cost = rec["cost"].as_f64().unwrap();
    assert!(
        (cost - 0.0001).abs() < 1e-12,
        "同秒的 400 tokens 必须计入累计: got={cost} want=0.0001 {rec}"
    );
    let _ = fs::remove_dir_all(&dir);
}

/// 额度冲抵的边界（读取侧重放）：free_quota=1000、每条 400 tokens、连续 4 条，
/// cost 依次 原价 / 原价 / 原价×0.5 / 0。
///
/// 4 条时间戳完全相同（同一秒），顺带验证读取侧重放也按追加顺序累计、不按时间戳开窗。
#[test]
fn quota_offset_boundary_by_append_order() {
    let dir = tmp_dir("quota-boundary");
    fs::write(
        dir.join("pricing.json"),
        json!({"prov": {"models": {"m-quota": {
            "tiers": [{"input": 1.0, "output": 2.0}], "free_quota": 1000
        }}}})
        .to_string(),
    )
    .unwrap();
    let date = Local::now().format("%Y-%m-%d").to_string();
    let ts = format!("{date}T10:00:00"); // 4 条同一秒
    let line = json!({
        "timestamp": ts, "service": "svc-1", "service_id": "svc-1", "account": "acc-1",
        "model": "m-quota", "status": "ok",
        "input_tokens": 400, "cache_read_tokens": 0, "cache_write_tokens": 0,
        "output_tokens": 0, "cost": 0.0
    });
    let path = dir.join(format!("{date}.jsonl"));
    let raw = 0.0004_f64;
    let want = [raw, raw, raw * 0.5, 0.0];
    let mut acc = 0.0;
    for k in 1..=4usize {
        fs::write(&path, format!("{line}\n").repeat(k)).unwrap();
        let stats = CacheStats::new(cfg(&dir, "svc-1", "svc-1", "acc-1"));
        let day = stats.load_day_summary(&date).unwrap();
        assert_eq!(day["daily_total"]["requests"], k as i64);
        let total = day["daily_total"]["total_cost"].as_f64().unwrap();
        acc += want[k - 1];
        assert!(
            (total - acc).abs() < 1e-9,
            "前 {k} 条的重放总价应为 {acc}，实际 {total}（单条期望：{want:?}）"
        );
    }
    let _ = fs::remove_dir_all(&dir);
}

/// cumulative_tier 同理：档位按"追加顺序累计"选择（写入侧，同秒夹具）。
/// 累计 0 落第一档 factor 2.0，累计 400 落第二档 factor 1.0 —— 旧口径同秒不计会误落第一档。
#[test]
fn cumulative_tier_follows_append_order() {
    let dir = tmp_dir("cum-tier");
    fs::write(
        dir.join("pricing.json"),
        json!({"prov": {"models": {"m-tier": {
            "components": {"input": 1.0, "output": 2.0, "cache_read": 0.2, "cache_write": 1.0},
            "modifiers": [{
                "type": "cumulative_tier", "period": "month", "by": "tokens",
                "tiers": [
                    {"upto": 0, "factor": 2.0},
                    {"upto": 800, "factor": 1.0},
                    {"factor": 0.5}
                ]
            }]
        }}}})
        .to_string(),
    )
    .unwrap();
    let stats = CacheStats::new(cfg(&dir, "svc-1", "svc-1", "acc-1"));
    let fixture = json!({
        "timestamp": "", "service": "svc-1", "service_id": "svc-1", "account": "acc-1",
        "model": "m-tier", "status": "ok",
        "input_tokens": 400, "cache_read_tokens": 0, "cache_write_tokens": 0,
        "output_tokens": 0, "cost": 0.0
    });
    let rec =
        record_with_same_second_fixture(&dir, &stats, &fixture, "m-tier", &usage(400, 0, 0, 0));
    // 累计 400 → 第二档 factor 1.0 → 400 × 1.0 / 百万 = 0.0004；
    // 旧口径累计 0 → 第一档 factor 2.0 → 0.0008。
    let cost = rec["cost"].as_f64().unwrap();
    assert!(
        (cost - 0.0004).abs() < 1e-12,
        "档位应按累计 400 选择: got={cost} want=0.0004 {rec}"
    );
    let _ = fs::remove_dir_all(&dir);
}

/// 读取侧重放种子：当天文件**之前**的同月文件用量先累加进种子，当天记录再按行序推进。
/// 同一天同一账号，写入快照之和必须等于 load_day_summary 的重放总价。
#[test]
fn replay_seeds_from_earlier_files_in_month() {
    let dir = tmp_dir("seed-earlier");
    fs::write(
        dir.join("pricing.json"),
        json!({"prov": {"models": {"m-quota": {
            "tiers": [{"input": 1.0, "output": 2.0}], "free_quota": 1000
        }}}})
        .to_string(),
    )
    .unwrap();
    let today = Local::now().format("%Y-%m-%d").to_string();
    let day: u32 = today[8..10].parse().unwrap();
    if day < 2 {
        // 本月没有更早的日期可用（只有每月 1 号会遇到），这条用例无处安放种子
        let _ = fs::remove_dir_all(&dir);
        return;
    }
    let earlier = format!("{}-{:02}", &today[..7], day - 1);
    let seed_line = json!({
        "timestamp": format!("{earlier}T10:00:00"), "service": "svc-1", "service_id": "svc-1",
        "account": "acc-1", "model": "m-quota", "status": "ok",
        "input_tokens": 400, "cache_read_tokens": 0, "cache_write_tokens": 0,
        "output_tokens": 0, "cost": 0.0
    });
    // 更早文件里两条 400 → 种子 800：今天第一条累计 800，第二条累计 1200
    fs::write(
        dir.join(format!("{earlier}.jsonl")),
        format!("{seed_line}\n").repeat(2),
    )
    .unwrap();

    let stats = CacheStats::new(cfg(&dir, "svc-1", "svc-1", "acc-1"));
    assert_eq!(
        stats.month_cumulative_tokens_so_far(&format!("{today}T10:00:00")),
        800,
        "当天记录之前的同月文件用量要进写侧累计"
    );
    stats.record("m-quota", &usage(400, 0, 0, 0), None, None, None, false);
    stats.record("m-quota", &usage(400, 0, 0, 0), None, None, None, false);

    let raw = 0.0004_f64;
    let recs = read_jsonl(&dir);
    let stored: Vec<f64> = recs.iter().map(|r| r["cost"].as_f64().unwrap()).collect();
    // 累计 800 → 剩余 200 → ratio 0.5；累计 1200 → 剩余 0 → 0
    for (i, (got, w)) in stored.iter().zip([raw * 0.5, 0.0].iter()).enumerate() {
        assert!(
            (got - w).abs() < 1e-9,
            "第 {i} 条写入快照: got={got} want={w}（全部：{stored:?}）"
        );
    }
    // 读取侧重放必须与写入快照一致（种子 + 行序推进）
    let day_data = stats.load_day_summary(&today).unwrap();
    let replay = day_data["daily_total"]["total_cost"].as_f64().unwrap();
    let stored_total: f64 = stored.iter().sum();
    assert!(
        (replay - stored_total).abs() < 1e-9,
        "读取侧重放应与写入快照一致: replay={replay} stored={stored_total}"
    );
    let _ = fs::remove_dir_all(&dir);
}

/// 跨月隔离：上个月文件里的用量不计入本月累计（自然月从 0 开始）。
#[test]
fn previous_month_usage_is_not_cumulative() {
    let dir = tmp_dir("cross-month");
    fs::write(
        dir.join("pricing.json"),
        json!({"prov": {"models": {"m-quota": {
            "tiers": [{"input": 1.0, "output": 2.0}], "free_quota": 500
        }}}})
        .to_string(),
    )
    .unwrap();
    // 减 31 天必落在更早的自然月（任何月长都不超过 31 天）
    let prev = Local::now() - chrono::Duration::days(31);
    let prev_month = prev.format("%Y-%m").to_string();
    let prev_line = json!({
        "timestamp": format!("{prev_month}-28T10:00:00"), "service": "svc-1", "service_id": "svc-1",
        "account": "acc-1", "model": "m-quota", "status": "ok",
        "input_tokens": 400, "cache_read_tokens": 0, "cache_write_tokens": 0,
        "output_tokens": 0, "cost": 9.9
    });
    fs::write(
        dir.join(format!("{prev_month}-28.jsonl")),
        format!("{prev_line}\n"),
    )
    .unwrap();

    let stats = CacheStats::new(cfg(&dir, "svc-1", "svc-1", "acc-1"));
    let today = Local::now().format("%Y-%m-%d").to_string();
    assert_eq!(
        stats.month_cumulative_tokens_so_far(&format!("{today}T10:00:00")),
        0,
        "上月用量不得进本月累计"
    );
    // 累计 0 → ratio min(1, 500/400) = 1 → 原价；若误算上月会把这条打到 0.25 倍
    stats.record("m-quota", &usage(400, 0, 0, 0), None, None, None, false);
    let rec = &read_jsonl(&dir)[0];
    assert_eq!(rec["cost"].as_f64().unwrap(), 0.0004, "跨月隔离: {rec}");
    let _ = fs::remove_dir_all(&dir);
}

/// 计费写入快照 + 读取重放（upstream_model 优先计价）。
#[test]
fn cost_write_and_replay() {
    let dir = tmp_dir("cost");
    fs::write(
        dir.join("pricing.json"),
        json!({
            "myprov": {
                "models": {
                    "m1": {"tiers": [{"range": "unlimited", "input": 2.0, "output": 6.0,
                                       "cache_hit": 0.4, "cache_miss": 1.0}]}
                }
            }
        })
        .to_string(),
    )
    .unwrap();
    let stats = CacheStats::new(cfg(&dir, "svc-a", "svc-aaa", "acc-1"));
    // input 1M * 2/CNY + output 1M * 6 = 8.0
    stats.record(
        "m1",
        &usage(1_000_000, 0, 0, 1_000_000),
        None,
        None,
        None,
        false,
    );
    let rec = &read_jsonl(&dir)[0];
    assert_eq!(rec["cost"], 8.0);

    // 别名：model=alias 计价按 upstream_model=m1
    stats.record(
        "alias",
        &usage(1_000_000, 0, 0, 1_000_000),
        None,
        None,
        Some("m1"),
        false,
    );
    let rec = &read_jsonl(&dir)[1];
    assert_eq!(rec["cost"], 8.0);
    assert_eq!(rec["upstream_model"], "m1");

    // 读取端重放（JSONL → 当前 pricing 重算）
    let s = stats.get_summary("day");
    assert_eq!(s["daily_total"]["total_cost"], 16.0);
}

/// matches_record 规则：id 命中 / 名命中 / 双空默认兜底。
#[test]
fn matches_record_rules() {
    let dir = tmp_dir("match");
    let stats = CacheStats::new(cfg(&dir, "svc-a", "svc-aaa", "acc-1"));
    let mk = |sid: Value, svc: Value| json!({"service_id": sid, "service": svc});
    assert!(stats.matches_record(&mk(json!("svc-aaa"), json!("other"))));
    assert!(stats.matches_record(&mk(json!("other"), json!("svc-a"))));
    assert!(!stats.matches_record(&mk(json!("svc-bbb"), json!("svc-b"))));
    // 双空实例只吃双空记录
    let plain = CacheStats::new(cfg(&dir, "", "", "acc-1"));
    assert!(plain.matches_record(&mk(json!(""), json!(""))));
    assert!(!plain.matches_record(&mk(json!("svc-aaa"), json!("svc-a"))));
}

/// 账号归并：day hours 合并 + daily 累加 + all 分支 + 空服务。
#[test]
fn account_summary_merge() {
    let dir = tmp_dir("acct");
    let env = StatsEnv {
        stats_dir: dir.to_path_buf(),
        retention_days: 30,
        pricing_path: Some(dir.join("pricing.json")),
    };
    let mk = |name: &str, id: &str| {
        CacheStats::new(CacheStatsConfig {
            stats_dir: dir.to_path_buf(),
            retention_days: 30,
            service: name.into(),
            service_id: id.into(),
            account: "acc-1".into(),
            account_name: String::new(),
            no_cost: true,
            pricing_path: Some(dir.join("pricing.json")),
        })
    };
    let a = mk("服务A", "svc-aaa");
    let b = mk("服务B", "svc-bbb");
    a.record("m", &usage(100, 0, 0, 10), None, None, None, false);
    a.record("m", &usage(100, 0, 0, 10), None, None, None, false);
    b.record("m", &usage(50, 0, 0, 5), None, None, None, false);

    let services = vec![
        ServiceSummaryRef {
            name: "服务A".into(),
            service_id: "svc-aaa".into(),
        },
        ServiceSummaryRef {
            name: "服务B".into(),
            service_id: "svc-bbb".into(),
        },
    ];
    let day = get_account_summary(&env, "acc-1", &services, "day");
    assert_eq!(day["daily_total"]["requests"], 3);
    assert_eq!(day["daily_total"]["total_input_tokens"], 250);
    assert_eq!(day["daily_total"]["total_output_tokens"], 25);
    let today = Local::now().format("%Y-%m-%d").to_string();
    let hours = day["hours"].as_array().unwrap();
    assert_eq!(hours.len(), 1);
    assert_eq!(
        hours[0]["hour"],
        format!("{today}T{:02}:00:00", Local::now().format("%H"))
    );
    assert_eq!(hours[0]["requests"], 3);
    assert_eq!(day["account"], "acc-1");

    let all = get_account_summary(&env, "acc-1", &services, "all");
    assert_eq!(all["total"]["requests"], 3);
    assert_eq!(all["days"].as_array().unwrap().len(), 2); // 两个服务各自的 day

    // services 由调用方按账号过滤后传入；无匹配服务 = 空列表（account 原样回显）
    let none = get_account_summary(&env, "acc-9", &[], "day");
    assert_eq!(none["requests"], 0);
    assert_eq!(none["account"], "acc-9");

    // hour 分支：daily 取 hour 摘要本身
    let hour = get_account_summary(&env, "acc-1", &services, "hour");
    assert_eq!(hour["daily_total"]["requests"], 3);
}

/// 注册表：同 id 复用实例、clear_pricing_cache 可调用。
#[test]
fn stats_registry() {
    let dir = tmp_dir("registry");
    let reg = StatsRegistry::new(dir.clone(), 30, None);
    let a = reg.get("svc-a", "svc-aaa", "acc-1", "acc-1-name", false);
    let b = reg.get("svc-a", "svc-aaa", "acc-1", "acc-1-name", false);
    assert!(std::sync::Arc::ptr_eq(&a, &b));
    a.record("m", &usage(1, 0, 0, 1), None, None, None, false);
    reg.clear_pricing_cache();
    let today = chrono::Local::now().format("%Y-%m-%d").to_string();
    assert!(dir.join(format!("{}.jsonl", today)).exists());
}

#[test]
fn cache_stats_enabled_rules() {
    assert!(is_cache_stats_enabled_with(None));
    for v in ["true", "True", "1", "yes", "YES"] {
        assert!(is_cache_stats_enabled_with(Some(v)), "{v}");
    }
    for v in ["false", "0", "no", "junk"] {
        assert!(!is_cache_stats_enabled_with(Some(v)), "{v}");
    }
}

/// meta 二位小数舍入写入 record（build_meta 产物经 round2 落盘）。
#[test]
fn meta_rounded_to_two_decimals() {
    let dir = tmp_dir("metaround");
    let stats = CacheStats::new(cfg(&dir, "", "", "acc-1"));
    let meta = serde_json::json!({"duration_ms": 1234.567});
    stats.record("m", &usage(1, 0, 0, 0), None, Some(&meta), None, false);
    let rec = &read_jsonl(&dir)[0];
    assert_eq!(rec["duration_ms"], 1234.57);
}

/// 记账身份变化（换账号 / 改计价口径）后必须换实例：新流量按新身份落记账，
/// 不再一直挂着旧账号直到进程重启。
#[test]
fn registry_swaps_instance_when_identity_changes() {
    let dir = tmp_dir("registry-identity");
    let registry = StatsRegistry::new(dir.clone(), 30, None);

    let a = registry.get("oc", "svc-1", "acc-1", "a1", false);
    let again = registry.get("oc", "svc-1", "acc-1", "a1", false);
    assert!(std::sync::Arc::ptr_eq(&a, &again), "同一身份复用实例");

    // 服务改绑账号：必须换实例
    let rebound = registry.get("oc", "svc-1", "acc-2", "a2", false);
    assert!(
        !std::sync::Arc::ptr_eq(&a, &rebound),
        "账号变化应换新实例（否则新流量仍记旧账号）"
    );

    // 计价口径由按量改为订阅：同样换实例
    let sub = registry.get("oc", "svc-1", "acc-2", "a2", true);
    assert!(
        !std::sync::Arc::ptr_eq(&rebound, &sub),
        "计价口径变化应换新实例"
    );

    // 写一条记录：账号、账号名与计价快照都取新身份
    sub.record(
        "m1",
        &Usage::from_value(&json!({"input_tokens": 10, "output_tokens": 1})),
        None,
        None,
        None,
        false,
    );
    let date = Local::now().format("%Y-%m-%d").to_string();
    let text = fs::read_to_string(dir.join(format!("{date}.jsonl"))).unwrap();
    let rec: Value = serde_json::from_str(text.lines().next().unwrap()).unwrap();
    assert_eq!(rec["account"], "acc-2");
    assert_eq!(rec["account_name"], "a2");
    assert_eq!(rec["no_cost"], true, "订阅制记录应带计价快照: {rec}");
    assert_eq!(rec["cost"], 0.0);
    let _ = fs::remove_dir_all(&dir);
}

/// 同一服务 id 下不同账号必须各自常驻实例：入口把每条流量都记在入口 id 上，
/// 若键里没有账号维度，两个账号会争抢同一个槽位 —— 每次切换都要重建实例
/// （定价 / 月累计缓存被丢弃），且实例身份只能靠"身份变化即换实例"兜底来纠正。
#[test]
fn registry_keeps_accounts_apart_under_one_service_id() {
    let dir = tmp_dir("registry-accounts");
    let registry = StatsRegistry::new(dir.clone(), 30, None);

    let a1 = registry.get("聚合", "svc-entry", "acc-1", "a1", false);
    let a1_again = registry.get("聚合", "svc-entry", "acc-1", "a1", false);
    assert!(
        std::sync::Arc::ptr_eq(&a1, &a1_again),
        "同账号同口径复用实例"
    );

    let a2 = registry.get("聚合", "svc-entry", "acc-2", "a2", false);
    assert!(
        !std::sync::Arc::ptr_eq(&a1, &a2),
        "同服务不同账号不能共用一个实例"
    );

    // 混入 acc-2 之后再回到 acc-1：必须还是原来那个实例。
    // 键只按 service_id 时 acc-1 已被 acc-2 顶掉，这里会拿到新实例（本条断言失败）。
    let a1_back = registry.get("聚合", "svc-entry", "acc-1", "a1", false);
    assert!(
        std::sync::Arc::ptr_eq(&a1, &a1_back),
        "两个账号交替时各自的实例都要常驻（否则每笔请求都重建定价/月累计缓存）"
    );

    // 计价口径同样要分开：按量与订阅的记录字段不同
    let sub = registry.get("聚合", "svc-entry", "acc-1", "a1", true);
    assert!(
        !std::sync::Arc::ptr_eq(&a1, &sub),
        "同一账号的按量与订阅计价不能共用一个实例"
    );
    let _ = fs::remove_dir_all(&dir);
}

/// 入口（聚合）流量记在入口服务名下、账号是真实转发账号：按账号查询只算自己那份。
/// 若读取端只按服务过滤，这里两个账号会互相混算（这正是 service+account 过滤要挡住的）。
#[test]
fn account_summary_splits_entry_traffic_per_account() {
    let dir = tmp_dir("entry-account-split");
    let mk = |account: &str| {
        CacheStats::new(CacheStatsConfig {
            stats_dir: dir.to_path_buf(),
            retention_days: 30,
            service: "聚合".into(),
            service_id: "svc-entry".into(),
            account: account.into(),
            account_name: format!("{account}-name"),
            no_cost: true,
            pricing_path: None,
        })
    };
    let acc1 = mk("acc-1");
    acc1.record("m", &usage(100, 0, 0, 10), None, None, None, false);
    acc1.record("m", &usage(200, 0, 0, 20), None, None, None, false);
    let acc2 = mk("acc-2");
    acc2.record("m", &usage(50, 0, 0, 5), None, None, None, false);

    // 同一天同一 service_id 下两条账号的记录
    let today = Local::now().format("%Y-%m-%d").to_string();
    let text = fs::read_to_string(dir.join(format!("{today}.jsonl"))).unwrap();
    assert_eq!(text.lines().filter(|l| !l.trim().is_empty()).count(), 3);
    assert!(
        text.lines().all(|l| l.contains("\"svc-entry\"")),
        "三条都记在入口服务名下: {text}"
    );

    let entry_ref = || {
        vec![ServiceSummaryRef {
            name: "聚合".into(),
            service_id: "svc-entry".into(),
        }]
    };
    let env = StatsEnv {
        stats_dir: dir.clone(),
        retention_days: 30,
        pricing_path: None,
    };
    let a1 = get_account_summary(&env, "acc-1", &entry_ref(), "day");
    assert_eq!(a1["daily_total"]["requests"], 2, "{a1}");
    assert_eq!(a1["daily_total"]["total_input_tokens"], 300);
    let a2 = get_account_summary(&env, "acc-2", &entry_ref(), "day");
    assert_eq!(a2["daily_total"]["requests"], 1, "{a2}");
    assert_eq!(a2["daily_total"]["total_input_tokens"], 50);
    // 不存在的账号拿到 0，而不是别人的数字
    let a9 = get_account_summary(&env, "acc-9", &entry_ref(), "day");
    assert_eq!(a9["daily_total"]["requests"], 0, "{a9}");

    // 一致性自检按"服务级"计数（汇总文件是服务级合并视图），不会因为多账号误报
    let report = acc1.check_day_consistency(&today).unwrap();
    assert_eq!(report.jsonl_records, 3, "服务级计数应含两个账号");
    assert!(report.is_consistent(), "{report:?}");
    let _ = fs::remove_dir_all(&dir);
}

/// 写入侧快照与读取侧重放的一致性：同一份价目表下，落盘 cost 必须等于按当月累计重放的结果。
///
/// 这条不变式是费用正确性的地基：写入时用"当时的累计"算快照，读取时按记录重放；
/// 两边若走散，界面数字与 JSONL / 汇总里的数字就会不一致（且没有任何提示）。
#[test]
fn stored_cost_matches_replayed_cost_with_month_quota() {
    let dir = tmp_dir("cost-parity");
    fs::write(
        dir.join("pricing.json"),
        json!({
            "prov": {"models": {"m-quota": {
                "tiers": [{"input": 1.0, "output": 2.0}],
                "free_quota": 1000
            }}}
        })
        .to_string(),
    )
    .unwrap();
    let stats = CacheStats::new(cfg(&dir, "svc-1", "svc-1", "acc-1"));
    // 每条 400 tokens：累计 0 / 400 / 800 / 1200，额度 1000
    // 剩余 1000 / 600 / 200 / 0 → ratio 1 / 1 / 0.5 / 0（剩余够本次时封顶为 1）
    for _ in 0..4 {
        stats.record("m-quota", &usage(400, 0, 0, 0), None, None, None, false);
    }
    let recs = read_jsonl(&dir);
    let stored: Vec<f64> = recs.iter().map(|r| r["cost"].as_f64().unwrap()).collect();
    // 原始价（不冲抵）= 400 tokens × 1.0 元/百万 = 0.0004
    // ratio = min(1, 剩余/本次)：剩余够本次请求时封顶为 1（只打折、不加价），
    // 所以前两条是原价、第三条剩 200 打五折、第四条额度用尽为 0。
    let raw = 0.0004_f64;
    let want = [raw, raw, raw * 0.5, 0.0];
    for (i, (got, w)) in stored.iter().zip(want.iter()).enumerate() {
        assert!(
            (got - w).abs() < 1e-9,
            "第 {i} 条写入快照应带当月额度冲抵: got={got} want={w}（全部：{stored:?}）"
        );
    }

    // 读取侧重放（同一个月累计口径）必须给出同一组数字
    let env = StatsEnv {
        stats_dir: dir.clone(),
        retention_days: 30,
        pricing_path: Some(dir.join("pricing.json")),
    };
    let refs = vec![ServiceSummaryRef {
        name: "svc-1".into(),
        service_id: "svc-1".into(),
    }];
    let day = get_account_summary(&env, "acc-1", &refs, "day");
    let replay_total = day["daily_total"]["total_cost"].as_f64().unwrap();
    let stored_total: f64 = stored.iter().sum();
    assert!(
        (replay_total - stored_total).abs() < 1e-9,
        "读取侧重放应与写入快照一致: replay={replay_total} stored={stored_total}"
    );
    assert!(
        stored_total > 0.0 && stored_total < raw * 4.0,
        "额度确实生效了: {stored_total}"
    );
    let _ = fs::remove_dir_all(&dir);
}

/// 读取重放按记录里的 `no_cost` 快照判价：订阅记录被按量实例读到也必须算 0。
///
/// 只按实例配置判断时，"按服务过滤、不带账号"的读取实例（入口 /stats 就是这种）
/// 会把订阅制流量按量重算，与写入快照和桌面读侧都不一致。
#[test]
fn replay_respects_no_cost_snapshot_from_record() {
    let dir = tmp_dir("no-cost-snapshot");
    fs::write(
        dir.join("pricing.json"),
        json!({"prov": {"models": {"m1": {"tiers": [{"input": 10, "output": 10}]}}}}).to_string(),
    )
    .unwrap();
    // 订阅制实例写入 2 条（cost 0、no_cost=true）
    let sub = CacheStats::new(CacheStatsConfig {
        stats_dir: dir.clone(),
        retention_days: 30,
        service: "聚合".into(),
        service_id: "svc-entry".into(),
        account: "acc-1".into(),
        account_name: "a1".into(),
        no_cost: true,
        pricing_path: Some(dir.join("pricing.json")),
    });
    sub.record("m1", &usage(100_000, 0, 0, 10_000), None, None, None, false);
    sub.record("m1", &usage(100_000, 0, 0, 10_000), None, None, None, false);
    // 同一服务下的按量实例写入 1 条（cost > 0、no_cost=false）
    let metered = CacheStats::new(CacheStatsConfig {
        stats_dir: dir.clone(),
        retention_days: 30,
        service: "聚合".into(),
        service_id: "svc-entry".into(),
        account: "acc-2".into(),
        account_name: "a2".into(),
        no_cost: false,
        pricing_path: Some(dir.join("pricing.json")),
    });
    metered.record("m1", &usage(100_000, 0, 0, 10_000), None, None, None, false);

    // 不带账号的读取实例（入口 /stats 的口径）：订阅那两条必须是 0，按量那条照样计价
    let all = CacheStats::new(CacheStatsConfig {
        stats_dir: dir.clone(),
        retention_days: 30,
        service: "聚合".into(),
        service_id: "svc-entry".into(),
        account: String::new(),
        account_name: String::new(),
        no_cost: false,
        pricing_path: Some(dir.join("pricing.json")),
    });
    let day = all.get_summary("day");
    assert_eq!(day["daily_total"]["requests"], 3, "{day}");
    let cost = day["daily_total"]["total_cost"].as_f64().unwrap();
    // 只有按量那条计价：100k × 10 元/百万 + 10k × 10 元/百万 = 1.1
    assert!(
        (cost - 1.1).abs() < 1e-6,
        "订阅记录应算 0、只有按量记录计价: {cost}（{day}）"
    );
    let _ = fs::remove_dir_all(&dir);
}

/// 价目表 `accounts` 段可用账号 id 或显示名做键：读取重放必须两个都认。
///
/// `query::instance` 建的实例不带账号显示名，只带 id；历史记录里存了 `account_name` 快照，
/// 重放时要用上，否则用显示名做键的账号价会被按全局价算（与写入侧、桌面读侧都不一致）。
#[test]
fn replay_applies_account_name_priced_override() {
    let dir = tmp_dir("account-name-price");
    fs::write(
        dir.join("pricing.json"),
        json!({
            "prov": {"models": {"m1": {"tiers": [{"input": 10.0, "output": 10.0}]}}},
            "accounts": {
                "acc-1": {"models": {"m1": {"tiers": [{"input": 20.0}]}}},   // 按 id：20
                "by-name": {"models": {"m2": {"tiers": [{"input": 5.0}]}}}}  // 按显示名：5
        })
        .to_string(),
    )
    .unwrap();
    // 记录手写（模拟历史数据：带 account / account_name 快照）
    let date = Local::now().format("%Y-%m-%d").to_string();
    let rows = [
        json!({"timestamp": format!("{date}T10:00:00"), "service": "svc-1", "service_id": "svc-1",
               "account": "acc-1", "account_name": "by-name", "model": "m2",
               "input_tokens": 1_000_000, "output_tokens": 0, "cache_read_tokens": 0,
               "cache_write_tokens": 0, "cost": 0.0, "status": "ok"}),
        json!({"timestamp": format!("{date}T10:01:00"), "service": "svc-1", "service_id": "svc-1",
               "account": "acc-1", "account_name": "other", "model": "m1",
               "input_tokens": 1_000_000, "output_tokens": 0, "cache_read_tokens": 0,
               "cache_write_tokens": 0, "cost": 0.0, "status": "ok"}),
    ];
    let body: String = rows
        .iter()
        .map(|r| format!("{}\n", serde_json::to_string(r).unwrap()))
        .collect();
    fs::write(dir.join(format!("{date}.jsonl")), body).unwrap();

    let env = StatsEnv {
        stats_dir: dir.clone(),
        retention_days: 30,
        pricing_path: Some(dir.join("pricing.json")),
    };
    // 服务视图（实例以 id 计价）：m2 那条命中"按显示名"的 5 元档，m1 命中 id 档 20 元档
    let refs = vec![ServiceSummaryRef {
        name: "svc-1".into(),
        service_id: "svc-1".into(),
    }];
    let day = get_account_summary(&env, "acc-1", &refs, "day");
    let cost = day["daily_total"]["total_cost"].as_f64().unwrap();
    // 1M × 5/百万 + 1M × 20/百万 = 25（若忽略 account_name 会变成 5 + 10 = 15）
    assert!(
        (cost - 25.0).abs() < 1e-6,
        "按显示名与按 id 的账号价都要生效: {cost}（{day}）"
    );
    let _ = fs::remove_dir_all(&dir);
}

/// 月累计缓存按月保留：跨月区间来回取用时，两个月的缓存不会互相挤掉。
///
/// 单槽缓存下 `month_prefix(A) → month_prefix(B) → month_prefix(A)` 每次都要重扫整月，
/// 长区间（"全部"/跨月自定义）会反复重算。用固定日期构造两个不同月份，避免依赖"今天几号"。
#[test]
fn month_cache_keeps_multiple_months() {
    let dir = tmp_dir("month-cache");
    let (d1, d2) = ("2026-01-31", "2026-02-01");
    for (date, tokens) in [(d1, 400i64), (d2, 500i64)] {
        let rec = json!({
            "timestamp": format!("{date}T10:00:00"),
            "service": "svc-1", "service_id": "svc-1", "account": "acc-1",
            "model": "m1", "input_tokens": tokens, "output_tokens": 0,
            "cache_read_tokens": 0, "cache_write_tokens": 0, "cost": 0.0, "status": "ok"
        });
        fs::write(dir.join(format!("{date}.jsonl")), format!("{rec}\n")).unwrap();
    }
    let stats = CacheStats::new(cfg(&dir, "svc-1", "svc-1", "acc-1"));
    let (ts1, ts2) = (format!("{d1}T10:00:00"), format!("{d2}T10:00:00"));
    assert_eq!(
        stats.month_cumulative_tokens_so_far(&ts1),
        400,
        "一月只看一月"
    );
    assert_eq!(stats.cached_month_count(), 1);
    assert_eq!(
        stats.month_cumulative_tokens_so_far(&ts2),
        500,
        "二月只看二月"
    );
    assert_eq!(stats.cached_month_count(), 2, "两个月的缓存应同时留着");
    // 回到一月：命中缓存且仍然算对（单槽缓存这里会重新扫描）
    assert_eq!(stats.month_cumulative_tokens_so_far(&ts1), 400);
    assert_eq!(stats.cached_month_count(), 2);
    let _ = fs::remove_dir_all(&dir);
}

// ---------- 入口（聚合）记录的历史 id 兼容 ----------

/// 线上真实配置里入口服务的 id 被旧版本写成了前端选择键（`__entry__`），那批记录的
/// service_id 也是 `__entry__`。前端传回退 id `svc-entry`、后端翻译成当前显示名后，
/// 聚合统计必须仍能命中这些记录（否则聚合页恒为"暂无数据"，历史 36 天也一起丢）。
#[test]
fn entry_stats_match_legacy_reserved_service_id() {
    let dir = tmp_dir("entry-legacy-id");
    fs::write(
        dir.join("config.json"),
        serde_json::to_string(&json!({
            "services": [{"id": "__entry__", "kind": "entry", "comment": "聚合",
                          "listen_address": 11010}]
        }))
        .unwrap(),
    )
    .unwrap();
    let stats = CacheStats::new(cfg(&dir, "聚合", "__entry__", "acc-1"));
    stats.record("m", &usage(100, 0, 0, 10), None, None, None, false);

    let out = o2a_stats::get_stats(&o2a_stats::StatsQuery {
        dir: &dir,
        service: "聚合",
        service_id: "svc-entry",
        primary: "聚合",
        range: "today",
        start: None,
        end: None,
        model: "",
    })
    .unwrap();
    assert_eq!(out["today"]["requests"], 1, "{out}");
    let _ = fs::remove_dir_all(&dir);
}

/// 入口改名后，历史里以 `__entry__` 为 service_id 的记录仍要归到新名下：
/// 读取层把保留串别名到入口当前显示名，改名不会让历史统计失联。
#[test]
fn entry_stats_follow_renamed_entry_for_legacy_id_records() {
    let dir = tmp_dir("entry-legacy-rename");
    fs::write(
        dir.join("config.json"),
        serde_json::to_string(&json!({
            "services": [{"id": "__entry__", "kind": "entry", "comment": "我的聚合",
                          "listen_address": 11010}]
        }))
        .unwrap(),
    )
    .unwrap();
    let stats = CacheStats::new(cfg(&dir, "聚合", "__entry__", "acc-1"));
    stats.record("m", &usage(100, 0, 0, 10), None, None, None, false);

    let out = o2a_stats::get_stats(&o2a_stats::StatsQuery {
        dir: &dir,
        service: "我的聚合",
        service_id: "svc-entry",
        primary: "我的聚合",
        range: "today",
        start: None,
        end: None,
        model: "",
    })
    .unwrap();
    assert_eq!(out["today"]["requests"], 1, "{out}");
    let _ = fs::remove_dir_all(&dir);
}
