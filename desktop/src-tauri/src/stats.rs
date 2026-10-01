use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use chrono::{Datelike, NaiveDate};
use serde_json::{json, Map, Value};

#[derive(Default, Clone)]
struct Agg {
    requests: i64,
    errors: i64,
    input: i64,
    read: i64,
    write: i64,
    output: i64,
    cost: f64,
    // 延迟聚合（毫秒）
    total_duration_ms: f64,
    first_token_samples: i64,
    total_first_token_ms: f64,
    // 输出速度聚合：记录条数/旧算术和保留用于兼容；平均速度改为
    // 加权口径：总输出 token / 总生成秒数，避免瞬时极值把平均数拉爆。
    token_speed_samples: i64,
    total_speed: f64,
    token_speed_output: f64,
    token_speed_seconds: f64,
}

impl Agg {
    fn add_record(&mut self, rec: &Value) {
        self.requests += 1;
        let status = rec["status"].as_str().unwrap_or("ok");
        if status == "error" || rec.get("error").is_some() {
            self.errors += 1;
        }
        self.input += rec["input_tokens"].as_i64().unwrap_or(0);
        self.read += rec["cache_read_tokens"].as_i64().unwrap_or(0);
        self.write += rec["cache_write_tokens"].as_i64().unwrap_or(0);
        self.output += rec["output_tokens"].as_i64().unwrap_or(0);
        self.cost += rec["cost"].as_f64().unwrap_or(0.0);
        if let Some(d) = rec["duration_ms"].as_f64() {
            self.total_duration_ms += d;
        }
        if let Some(f) = rec["first_token_ms"].as_f64() {
            self.first_token_samples += 1;
            self.total_first_token_ms += f;
        }
        if let Some(s) = rec["output_tokens_per_sec"].as_f64() {
            self.token_speed_samples += 1;
            self.total_speed += s;
            let output = rec["output_tokens"].as_f64().unwrap_or(0.0);
            let duration_ms = rec["duration_ms"].as_f64().unwrap_or(0.0);
            let first_ms = rec["first_token_ms"].as_f64().unwrap_or(0.0);
            // 与 Python record_stats 的口径保持一致：
            // 流式请求 = (duration_ms - first_token_ms) / 1000，
            // 非流式/无首字 = duration_ms / 1000。
            let seconds = if duration_ms > first_ms && first_ms > 0.0 {
                (duration_ms - first_ms) / 1000.0
            } else if duration_ms > 0.0 {
                duration_ms / 1000.0
            } else if s > 0.0 {
                output / s
            } else {
                0.0
            };
            self.token_speed_output += output;
            self.token_speed_seconds += seconds;
        }
    }

    fn add_agg(&mut self, other: &Agg) {
        self.requests += other.requests;
        self.errors += other.errors;
        self.input += other.input;
        self.read += other.read;
        self.write += other.write;
        self.output += other.output;
        self.cost += other.cost;
        self.total_duration_ms += other.total_duration_ms;
        self.first_token_samples += other.first_token_samples;
        self.total_first_token_ms += other.total_first_token_ms;
        self.token_speed_samples += other.token_speed_samples;
        self.total_speed += other.total_speed;
        self.token_speed_output += other.token_speed_output;
        self.token_speed_seconds += other.token_speed_seconds;
    }

    fn to_json(&self) -> Value {
        let denom_hit = self.read + self.input;
        let denom_cov = denom_hit + self.write;
        json!({
            "requests": self.requests,
            "errors": self.errors,
            "input": self.input,
            "read": self.read,
            "write": self.write,
            "output": self.output,
            "cost": (self.cost * 10000.0).round() / 10000.0,
            "hitRate": if denom_hit > 0 { self.read as f64 / denom_hit as f64 } else { 0.0 },
            "coverage": if denom_cov > 0 { self.read as f64 / denom_cov as f64 } else { 0.0 },
            "avgDurationMs": if self.requests > 0 { (self.total_duration_ms / self.requests as f64 * 10.0).round() / 10.0 } else { 0.0 },
            "avgFirstTokenMs": if self.first_token_samples > 0 { (self.total_first_token_ms / self.first_token_samples as f64).round() } else { 0.0 },
            "firstTokenSamples": self.first_token_samples,
            "totalFirstTokenMs": self.total_first_token_ms,
            "avgTokensPerSec": if self.token_speed_seconds > 0.0 { (self.token_speed_output / self.token_speed_seconds * 10.0).round() / 10.0 } else { 0.0 },
            // 内部聚合用字段：跨天/跨月汇总时保留加权口径的分子分母
            "tokenSpeedSamples": self.token_speed_samples,
            "tokenSpeedTotal": self.total_speed,
            "tokenSpeedOutput": self.token_speed_output,
            "tokenSpeedSeconds": self.token_speed_seconds,
        })
    }
}

fn read_json(path: &Path) -> Option<Value> {
    std::fs::read_to_string(path)
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
}

/// 扫描统计目录，返回有数据文件的日期（升序）。用于让前端感知“旧数据”存在，
/// 即使当前区间/今日为空也能提示用户查看历史。
fn list_data_dates(dir: &Path) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    if let Ok(rd) = std::fs::read_dir(dir) {
        for entry in rd.flatten() {
            let name = entry.file_name();
            let name = name.to_string_lossy().to_string();
            if name.ends_with(".jsonl") && name.len() >= 11 {
                let date = &name[..10];
                // 形如 YYYY-MM-DD
                let mut ok = date.len() == 10
                    && date.as_bytes().get(4) == Some(&b'-')
                    && date.as_bytes().get(7) == Some(&b'-');
                if ok {
                    for b in date.as_bytes() {
                        if *b == b'-' {
                            continue;
                        }
                        if !b.is_ascii_digit() {
                            ok = false;
                            break;
                        }
                    }
                }
                if ok && !out.iter().any(|x| x == date) {
                    out.push(date.to_string());
                }
            }
        }
    }
    out.sort();
    out
}

/// 从 dir 起向上查找第一个存在的文件（最多向上 5 层），用于定位项目根的
/// pricing.json / config.json。默认统计目录为 <项目根>/data/cache_stats（自 v0.2 起），
/// 旧布局 <项目根>/cache_stats 与自定义绝对目录同样兼容。
fn find_up(dir: &Path, filename: &str) -> PathBuf {
    let mut cur = Some(dir);
    for _ in 0..5 {
        let d = cur.unwrap_or(Path::new(""));
        let candidate = d.join(filename);
        if candidate.is_file() {
            return candidate;
        }
        cur = d.parent();
        if cur.is_none() {
            break;
        }
    }
    // 兜底：相对进程 CWD（原行为）
    Path::new(filename).to_path_buf()
}

fn load_pricing(stats_dir: &Path) -> Value {
    read_json(&find_up(stats_dir, "pricing.json")).unwrap_or(Value::Null)
}

/// 读取 config.json 的 accounts，构建账号 id -> name 别名映射（用于定价按 name 匹配）。
fn load_account_aliases(stats_dir: &Path) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    let p = find_up(stats_dir, "config.json");
    if let Some(cfg) = read_json(&p) {
        if let Some(accounts) = cfg.get("accounts").and_then(|a| a.as_array()) {
            for a in accounts {
                if let (Some(id), Some(name)) = (
                    a.get("id").and_then(|v| v.as_str()),
                    a.get("name").and_then(|v| v.as_str()),
                ) {
                    out.insert(id.to_string(), name.to_string());
                }
            }
        }
    }
    out
}

/// 参考 o2a/pricing（Python 同构模块）：按当前 pricing.json 重算单次请求费用。
/// 历史记录写入时可能缺少 cost 或定价表后补，读取时统一重算，保证口径一致。
/// ：解析与求值委托 pricing 模块（v1 兼容映射在模块内，行为不变，
/// 与 Python 双端跑同一份 golden fixtures）。
/// no_cost（订阅制，如 opencode token/code plan）时直接返回 0，不按 token 计价。
fn recalc_cost(
    model: &str,
    input: i64,
    read: i64,
    write: i64,
    output: i64,
    pricing: &Value,
    account: &str,
    aliases: &BTreeMap<String, String>,
    no_cost: bool,
    ts: &str,
    cum: f64,
    service_id: &str,
    batch: bool,
) -> f64 {
    if no_cost {
        return 0.0;
    }
    // 账号键序：id 优先，name 兜底（v1 accounts 段语义）
    let mut keys: Vec<String> = Vec::new();
    if !account.is_empty() {
        keys.push(account.to_string());
        if let Some(name) = aliases.get(account) {
            if !name.is_empty() {
                keys.push(name.clone());
            }
        }
    }
    // 历史正确性：schedule 判定用记录自身的 timestamp，改价不改写历史口径；
    // context_tokens = 输入侧 prompt 总量（input+read+write，双端口径一致）；
    // cumulative = 本账号当月早于本记录的 tokens（free_quota 冲抵）；
    // batch = 记录写入时的批量价上下文（JSONL 快照字段 batch=true）
    let mut meta_map = serde_json::Map::new();
    meta_map.insert("context_tokens".to_string(), json!(input + read + write));
    if batch {
        meta_map.insert("batch".to_string(), json!(true));
    }
    let ctx = if ts.is_empty() {
        None
    } else {
        Some(serde_json::json!({
            "timestamp": ts,
            "meta": meta_map,
            "cumulative": {"tokens": cum}
        }))
    };
    crate::pricing::resolve_cost(
        pricing,
        model,
        input,
        read,
        write,
        output,
        &keys,
        service_id,
        ctx.as_ref(),
    )
}

/// 读取 config.json 的服务列表，返回（服务总数, 订阅制 pricing=none 服务名集合）。
/// 用于：1) 统计读取时对订阅制服务重算 cost 为 0；2) 前端决定是否展示费用。
fn load_services_pricing(stats_dir: &Path) -> (usize, BTreeSet<String>) {
    let mut no_cost = BTreeSet::new();
    let mut total = 0usize;
    let p = find_up(stats_dir, "config.json");
    if let Some(cfg) = read_json(&p) {
        if let Some(services) = cfg.get("services").and_then(|s| s.as_array()) {
            for svc in services {
                total += 1;
                // ：pricing 支持字符串 "none" 与对象 {"mode": "subscription"|"free"}
                let no_cost_svc = match svc.get("pricing") {
                    Some(Value::String(s)) => s == "none",
                    Some(Value::Object(o)) => o
                        .get("mode")
                        .and_then(|v| v.as_str())
                        .map(|m| m == "subscription" || m == "free")
                        .unwrap_or(false),
                    _ => false,
                };
                if no_cost_svc {
                    if let Some(name) = svc.get("comment").and_then(|v| v.as_str()) {
                        no_cost.insert(name.to_string());
                    }
                }
            }
        }
    }
    (total, no_cost)
}

/// 服务 id → 当前显示名映射（ 服务身份 id 化）。
/// 带 service_id 的历史记录在读取层归一化为当前名，改名后统计不丢。
fn load_service_id_names(stats_dir: &Path) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    let p = find_up(stats_dir, "config.json");
    if let Some(cfg) = read_json(&p) {
        if let Some(services) = cfg.get("services").and_then(|s| s.as_array()) {
            for svc in services {
                let sid = svc.get("id").and_then(|v| v.as_str()).unwrap_or("");
                let name = svc.get("comment").and_then(|v| v.as_str()).unwrap_or("");
                if !sid.is_empty() && !name.is_empty() {
                    out.insert(sid.to_string(), name.to_string());
                }
            }
        }
    }
    out
}

/// 当前所选服务集合是否展示费用：
/// - 具体服务：非订阅制才展示；
/// - 全部视图：无服务定义时默认展示，否则只要存在任一按量服务就展示。
fn show_cost(total: usize, no_cost: &BTreeSet<String>, service: &str) -> bool {
    if service.is_empty() {
        total == 0 || total > no_cost.len()
    } else {
        !no_cost.contains(service)
    }
}

///  free_quota 月累计（按账号口径）：
/// account → (ts 升序, prefix[i] = 前 i 条 tokens 之和)。
/// 查询 before(account, ts) = ts 严格早于该记录的当月 tokens 总量，
/// 与 Python 写入端 _month_cumulative_tokens 同口径（同秒不计、字典序比较）。
pub struct MonthCum {
    month: String,
    entries: std::collections::HashMap<String, (Vec<String>, Vec<f64>)>,
}

impl MonthCum {
    pub fn entries_before(&self, account: &str, ts: &str) -> f64 {
        match self.entries.get(account) {
            Some((tss, pref)) => {
                let idx = tss.partition_point(|t| t.as_str() < ts);
                pref.get(idx).copied().unwrap_or(0.0)
            }
            None => 0.0,
        }
    }
}

/// 从当月 jsonl 构建 MonthCum（文件名升序 + 行序读取，稳定排序后前缀和）。
fn build_month_cum(dir: &Path, month_prefix: &str) -> MonthCum {
    let mut per_acc: std::collections::HashMap<String, Vec<(String, f64)>> = Default::default();
    for entry in std::fs::read_dir(dir).into_iter().flatten() {
        let Ok(entry) = entry else { continue };
        let name = entry.file_name().to_string_lossy().to_string();
        if !(name.starts_with(&format!("{month_prefix}-")) && name.ends_with(".jsonl")) {
            continue;
        }
        let Ok(s) = std::fs::read_to_string(entry.path()) else {
            continue;
        };
        for line in s.lines() {
            let Ok(rec) = serde_json::from_str::<Value>(line.trim()) else {
                continue;
            };
            let ts = rec
                .get("timestamp")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            if ts.is_empty() {
                continue;
            }
            let acc = rec
                .get("account")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            let tokens = (rec
                .get("input_tokens")
                .and_then(|v| v.as_i64())
                .unwrap_or(0)
                + rec
                    .get("cache_read_tokens")
                    .and_then(|v| v.as_i64())
                    .unwrap_or(0)
                + rec
                    .get("cache_write_tokens")
                    .and_then(|v| v.as_i64())
                    .unwrap_or(0)
                + rec
                    .get("output_tokens")
                    .and_then(|v| v.as_i64())
                    .unwrap_or(0)) as f64;
            per_acc.entry(acc).or_default().push((ts, tokens));
        }
    }
    let mut entries = std::collections::HashMap::new();
    for (acc, mut list) in per_acc {
        list.sort_by(|a, b| a.0.cmp(&b.0)); // 稳定排序：同秒保持文件行序
        let mut tss = Vec::with_capacity(list.len());
        let mut pref = Vec::with_capacity(list.len() + 1);
        pref.push(0.0);
        for (ts, tokens) in &list {
            tss.push(ts.clone());
            pref.push(pref.last().unwrap_or(&0.0) + tokens);
        }
        entries.insert(acc, (tss, pref));
    }
    MonthCum {
        month: month_prefix.to_string(),
        entries,
    }
}

/// 读取某天原始记录，并统一按当前定价重算 cost 字段。
/// 记录层归一化：带 service_id 的记录把 service 改写为当前显示名（id → comment），
/// 使 matches_service / no_cost / by_service 全部按当前名匹配，改名后历史统计不丢。
/// month_cum：当月累计（free_quota 冲抵），仅当该日期属于所给月份时使用。
fn read_records(
    stats_dir: &Path,
    date_str: &str,
    pricing: &Value,
    aliases: &BTreeMap<String, String>,
    no_cost_services: &BTreeSet<String>,
    month_cum: Option<&MonthCum>,
) -> Vec<Value> {
    let p = stats_dir.join(format!("{date_str}.jsonl"));
    let Ok(s) = std::fs::read_to_string(&p) else {
        return Vec::new();
    };
    let id_names = load_service_id_names(stats_dir);
    s.lines()
        .filter_map(|l| serde_json::from_str(l.trim()).ok())
        .map(|mut rec: Value| {
            if let Some(sid) = rec.get("service_id").and_then(|v| v.as_str()) {
                if let Some(name) = id_names.get(sid) {
                    rec["service"] = json!(name);
                }
            }
            //  别名：计价用上游名（记录层携带 upstream_model），展示用对外名
            let model = rec["model"].as_str().unwrap_or("").to_string();
            let price_model = rec
                .get("upstream_model")
                .and_then(|v| v.as_str())
                .filter(|s| !s.is_empty())
                .unwrap_or(&model)
                .to_string();
            let input = rec["input_tokens"].as_i64().unwrap_or(0);
            let read = rec["cache_read_tokens"].as_i64().unwrap_or(0);
            let write = rec["cache_write_tokens"].as_i64().unwrap_or(0);
            let output = rec["output_tokens"].as_i64().unwrap_or(0);
            let account = rec["account"].as_str().unwrap_or("").to_string();
            let ts = rec["timestamp"].as_str().unwrap_or("").to_string();
            // 计价口径：记录里的快照优先（账号直达等合成单元不在 services[] 里，
            // 只按服务名判定会把订阅制账号的费用按量重算），缺失时回退旧口径。
            let no_cost = rec
                .get("no_cost")
                .and_then(|v| v.as_bool())
                .unwrap_or_else(|| {
                    rec["service"]
                        .as_str()
                        .map(|s| no_cost_services.contains(s))
                        .unwrap_or(false)
                });
            let cum = month_cum
                .filter(|m| date_str.len() >= 7 && &date_str[..7] == &m.month)
                .map(|m| m.entries_before(&account, &ts))
                .unwrap_or(0.0);
            let sid = rec.get("service_id").and_then(|v| v.as_str()).unwrap_or("");
            let batch = rec.get("batch").and_then(|v| v.as_bool()).unwrap_or(false);
            rec["cost"] = json!(recalc_cost(
                &price_model,
                input,
                read,
                write,
                output,
                pricing,
                &account,
                aliases,
                no_cost,
                &ts,
                cum,
                sid,
                batch,
            ));
            rec
        })
        .collect()
}

/// 从原始记录按小时聚合某天数据（不再依赖容易过期的 summary 文件，
/// 保证请求数、费用与记录口径一致）。纯聚合、不读文件，
/// 由 get_stats 一次性读入当月数据后对每天复用。
fn aggregate_day(
    records: &[Value],
    service: &str,
    service_id: &str,
    primary: &str,
    date_str: &str,
) -> Option<Value> {
    let mut hours: BTreeMap<String, Agg> = BTreeMap::new();
    let mut day = Agg::default();
    for rec in records {
        if !matches_service(rec, service, service_id, primary) {
            continue;
        }
        let ts = rec["timestamp"].as_str().unwrap_or("");
        if ts.len() < 13 {
            continue;
        }
        let hh = &ts[11..13];
        hours.entry(hh.to_string()).or_default().add_record(rec);
        day.add_record(rec);
    }
    if day.requests == 0 {
        return None;
    }
    let mut hours_map = Map::new();
    for (hh, g) in &hours {
        hours_map.insert(hh.clone(), g.to_json());
    }
    Some(json!({"date": date_str, "day": day.to_json(), "hours": hours_map}))
}

/// 服务匹配：id（记录的 service_id 字段）或显示名（service 字段）任一命中即属于该服务。
/// - service：解析后的当前显示名（空 = 不过滤，“全部”视图）
/// - service_id：前端原始入参（svc-xxx）。按 id 命中使服务改名后统计不丢；
///   配置 id 被重新生成导致 id 失联的历史记录，由显示名兜底命中。
fn matches_service(rec: &Value, service: &str, service_id: &str, primary: &str) -> bool {
    if service.is_empty() {
        return true;
    }
    if let Some(sid) = rec.get("service_id").and_then(|v| v.as_str()) {
        if !sid.is_empty() && sid == service_id {
            return true;
        }
    }
    match rec.get("service").and_then(|v| v.as_str()) {
        Some(s) => s == service,
        None => service == primary,
    }
}

/// 入口（聚合）身份（id, 显示名）：`services[]` 里 `kind=entry` 的优先（用户可自定义 id），
/// 否则用顶层 `entry` 块在加载期编译出的固定 id；没有入口配置时为 None。
fn load_entry_identity(dir: &Path) -> Option<(String, String)> {
    let p = find_up(dir, "config.json");
    let cfg = read_json(&p)?;
    let explicit = cfg
        .get("services")
        .and_then(|v| v.as_array())
        .and_then(|list| {
            list.iter()
                .find(|s| s.get("kind").and_then(|k| k.as_str()) == Some("entry"))
        });
    if let Some(svc) = explicit {
        let id = svc
            .get("id")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(o2a_config::ENTRY_SERVICE_ID)
            .to_string();
        let name = svc
            .get("comment")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("聚合")
            .to_string();
        return Some((id, name));
    }
    let entry = cfg.get("entry")?;
    let name = entry
        .get("comment")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("聚合")
        .to_string();
    Some((o2a_config::ENTRY_SERVICE_ID.to_string(), name))
}

/// 记录是否属于该入口：新记录带入口维度（entry_id / entry），老记录只有 via。
fn record_matches_entry(rec: &Value, entry: &(String, String)) -> bool {
    if let Some(rid) = rec
        .get("entry_id")
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
    {
        return rid == entry.0;
    }
    if let Some(rname) = rec
        .get("entry")
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
    {
        return rname == entry.1;
    }
    rec.get("via").and_then(|v| v.as_str()) == Some("entry")
}

/// 记录是否经入口转发（新记录带入口维度，老记录只有 via）。
fn is_entry_record(rec: &Value) -> bool {
    rec.get("via").and_then(|v| v.as_str()) == Some("entry")
        || rec
            .get("entry_id")
            .and_then(|v| v.as_str())
            .map(|s| !s.is_empty())
            .unwrap_or(false)
}

/// 查询目标是不是入口本身（显示名或稳定 id）。
fn entry_selector_hit(dir: &Path, service: &str, service_id: &str) -> bool {
    let Some((eid, ename)) = load_entry_identity(dir) else {
        return false;
    };
    (!service_id.is_empty() && service_id == eid)
        || (!service.is_empty() && (service == ename || service == eid))
}

/// 把"查询目标就是入口"归一成入口维度过滤：清空服务选择、把 via 标记为 entry。
/// 这样聚合可以像普通服务一样被选中查询，而不必再靠"全量 + 二次过滤 + 合成行"。
fn normalize_entry_selector(
    dir: &Path,
    service: &str,
    service_id: &str,
    via: &str,
) -> (String, String, String) {
    if via == "entry" {
        return (service.to_string(), service_id.to_string(), via.to_string());
    }
    let Some((eid, ename)) = load_entry_identity(dir) else {
        return (service.to_string(), service_id.to_string(), via.to_string());
    };
    let hit = (!service_id.is_empty() && service_id == eid)
        || (!service.is_empty() && (service == ename || service == eid));
    if hit {
        (String::new(), String::new(), "entry".to_string())
    } else {
        (service.to_string(), service_id.to_string(), via.to_string())
    }
}

/// 记录层范围判定：服务选择 + 入站维度（via / 入口维度）。
fn record_in_scope(
    rec: &Value,
    service: &str,
    service_id: &str,
    primary: &str,
    via: &str,
    entry: &Option<(String, String)>,
) -> bool {
    if !matches_service(rec, service, service_id, primary) {
        return false;
    }
    if via.is_empty() {
        return true;
    }
    if rec.get("via").and_then(|v| v.as_str()) == Some(via) {
        return true;
    }
    // 新记录可能只带入口维度（老记录只有 via）：命中同一入口即算入口流量
    if via == "entry" {
        return match entry {
            Some(e) => record_matches_entry(rec, e),
            None => rec
                .get("entry_id")
                .and_then(|v| v.as_str())
                .map(|s| !s.is_empty())
                .unwrap_or(false),
        };
    }
    false
}

/// 模型过滤（空串 = 不过滤）。与 matches_service 一样作用于记录层，
/// 使所有聚合输出共享同一过滤口径。
fn matches_model(rec: &Value, model: &str) -> bool {
    if model.is_empty() {
        return true;
    }
    rec.get("model").and_then(|v| v.as_str()) == Some(model)
}

fn sum_by_model(records: &[Value], service: &str, service_id: &str, primary: &str) -> Vec<Value> {
    let mut map: BTreeMap<String, Agg> = BTreeMap::new();
    for rec in records {
        if !matches_service(rec, service, service_id, primary) {
            continue;
        }
        let model = rec["model"].as_str().unwrap_or("unknown").to_string();
        map.entry(model).or_default().add_record(rec);
    }
    let mut out: Vec<Value> = map
        .into_iter()
        .map(|(model, agg)| {
            let mut v = agg.to_json();
            v["model"] = json!(model);
            v
        })
        .collect();
    out.sort_by(|a, b| {
        b["cost"]
            .as_f64()
            .unwrap_or(0.0)
            .partial_cmp(&a["cost"].as_f64().unwrap_or(0.0))
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    out
}

/// 按服务聚合（“全部”视图下展示各服务用量/错误，多服务 UI 支持）。
/// 具体服务视图仍返回该服务的单条聚合。
fn sum_by_service(records: &[Value], service: &str, service_id: &str, primary: &str) -> Vec<Value> {
    let mut map: BTreeMap<String, Agg> = BTreeMap::new();
    // 每行里有多少条是经入口转发的：卡头按服务合计时这些已经算在行内，
    // 页面顶部的"聚合"行只是它们的子集视图，据此把父子关系写清楚。
    let mut entry_map: BTreeMap<String, i64> = BTreeMap::new();
    for rec in records {
        let svc = match rec.get("service").and_then(|v| v.as_str()) {
            Some(s) if !s.is_empty() => s.to_string(),
            _ => primary.to_string(),
        };
        let sid = rec.get("service_id").and_then(|v| v.as_str()).unwrap_or("");
        let id_hit = !service_id.is_empty() && sid == service_id;
        if !service.is_empty() && svc != service && !id_hit {
            continue;
        }
        if is_entry_record(rec) {
            *entry_map.entry(svc.clone()).or_insert(0) += 1;
        }
        map.entry(svc).or_default().add_record(rec);
    }
    let mut out: Vec<Value> = map
        .into_iter()
        .map(|(name, agg)| {
            let mut v = agg.to_json();
            v["entryRequests"] = json!(entry_map.get(&name).copied().unwrap_or(0));
            v["service"] = json!(name);
            v
        })
        .collect();
    out.sort_by_key(|a| {
        // 按服务名稳定升序
        a["service"].as_str().unwrap_or("").to_string()
    });
    out
}

/// 按账号聚合（「聚合」视图下展示各账号用量/错误；聚合单位 = 账号，
/// 同一账号下的多个成员服务合并为一行）。记录自带 account id，
/// 展示名经 config.json 的 accounts 映射解析；缺失 account 的历史/直连记录
/// 回退到服务名，避免整行被丢掉但看不出归属。
fn sum_by_account(
    records: &[Value],
    aliases: &BTreeMap<String, String>,
    primary: &str,
) -> Vec<Value> {
    let mut map: BTreeMap<String, Agg> = BTreeMap::new();
    for rec in records {
        let acc = rec.get("account").and_then(|v| v.as_str()).unwrap_or("");
        let svc = rec.get("service").and_then(|v| v.as_str()).unwrap_or("");
        let key = if !acc.is_empty() {
            acc.to_string()
        } else if !svc.is_empty() {
            svc.to_string()
        } else {
            primary.to_string()
        };
        map.entry(key).or_default().add_record(rec);
    }
    let mut out: Vec<Value> = map
        .into_iter()
        .map(|(id, agg)| {
            let mut v = agg.to_json();
            v["account"] = json!(id);
            v["accountName"] = json!(aliases.get(&id).cloned().unwrap_or_else(|| id.clone()));
            v
        })
        .collect();
    // 请求量降序（用得多的一眼可见），同量按名称升序保证稳定
    out.sort_by(|a, b| {
        let ra = a["requests"].as_i64().unwrap_or(0);
        let rb = b["requests"].as_i64().unwrap_or(0);
        rb.cmp(&ra).then_with(|| {
            a["accountName"]
                .as_str()
                .unwrap_or("")
                .cmp(b["accountName"].as_str().unwrap_or(""))
        })
    });
    out
}

fn aggregate_minutes(
    records: &[Value],
    service: &str,
    service_id: &str,
    primary: &str,
) -> Vec<Value> {
    let by_model = aggregate_minutes_by_model(records, service, service_id, primary);
    let mut map: BTreeMap<String, Agg> = BTreeMap::new();
    for arr in by_model.values() {
        for rec in arr {
            let minute = rec["minute"].as_str().unwrap_or("").to_string();
            map.entry(minute).or_default().add_agg(&agg_from_json(rec));
        }
    }
    map.into_iter()
        .map(|(minute, agg)| {
            let mut v = agg.to_json();
            v["minute"] = json!(minute);
            v
        })
        .collect()
}

fn agg_from_json(v: &Value) -> Agg {
    Agg {
        requests: v["requests"].as_i64().unwrap_or(0),
        errors: v["errors"].as_i64().unwrap_or(0),
        input: v["input"].as_i64().unwrap_or(0),
        read: v["read"].as_i64().unwrap_or(0),
        write: v["write"].as_i64().unwrap_or(0),
        output: v["output"].as_i64().unwrap_or(0),
        cost: v["cost"].as_f64().unwrap_or(0.0),
        total_duration_ms: v["avgDurationMs"].as_f64().unwrap_or(0.0)
            * v["requests"].as_f64().unwrap_or(0.0),
        first_token_samples: v["firstTokenSamples"].as_i64().unwrap_or(0),
        total_first_token_ms: v["totalFirstTokenMs"].as_f64().unwrap_or(0.0),
        token_speed_samples: v["tokenSpeedSamples"].as_i64().unwrap_or(0),
        total_speed: v["tokenSpeedTotal"].as_f64().unwrap_or(0.0),
        token_speed_output: v["tokenSpeedOutput"].as_f64().unwrap_or(0.0),
        token_speed_seconds: v["tokenSpeedSeconds"].as_f64().unwrap_or(0.0),
    }
}

fn aggregate_minutes_by_model(
    records: &[Value],
    service: &str,
    service_id: &str,
    primary: &str,
) -> BTreeMap<String, Vec<Value>> {
    let mut by_model: BTreeMap<String, BTreeMap<String, Agg>> = BTreeMap::new();
    for rec in records {
        if !matches_service(rec, service, service_id, primary) {
            continue;
        }
        let ts = rec["timestamp"].as_str().unwrap_or("");
        if ts.len() < 16 {
            continue;
        }
        let minute = &ts[..16];
        let model = rec["model"].as_str().unwrap_or("unknown").to_string();
        by_model
            .entry(model)
            .or_default()
            .entry(minute.to_string())
            .or_default()
            .add_record(rec);
    }
    by_model
        .into_iter()
        .map(|(model, m)| {
            let arr = m
                .into_iter()
                .map(|(minute, agg)| {
                    let mut v = agg.to_json();
                    v["minute"] = json!(minute);
                    v
                })
                .collect();
            (model, arr)
        })
        .collect()
}

fn zero_day(date: &str) -> Value {
    json!({
        "date": date,
        "requests": 0, "errors": 0, "input": 0, "read": 0, "write": 0, "output": 0,
        "cost": 0.0, "hitRate": 0.0, "coverage": 0.0,
        "avgDurationMs": 0.0, "avgFirstTokenMs": 0.0, "avgTokensPerSec": 0.0,
    })
}

fn day_to_series(dd: &Value) -> Value {
    let mut v = dd["day"].clone();
    v["date"] = dd["date"].clone();
    v
}

///  多槽短时缓存：替代原单槽实现（"全部"视图与各服务/各悬浮窗交替轮询
/// 时互相顶掉、命中率低）。HashMap<key, (Instant, Value)> + 条目数上限，
/// 单条 TTL 不变；键含统计目录，避免不同目录/测试间串缓存。
struct SlotCache {
    ttl: Duration,
    max: usize,
    map: std::collections::HashMap<String, (Instant, Value)>,
}

impl SlotCache {
    fn new(ttl_ms: u64, max: usize) -> Self {
        Self {
            ttl: Duration::from_millis(ttl_ms),
            max,
            map: Default::default(),
        }
    }

    fn get(&self, key: &str) -> Option<Value> {
        let (t, v) = self.map.get(key)?;
        if t.elapsed() < self.ttl {
            Some(v.clone())
        } else {
            None
        }
    }

    fn set(&mut self, key: String, v: Value) {
        if self.map.len() >= self.max && !self.map.contains_key(&key) {
            // 淘汰最旧条目
            if let Some(oldest) = self
                .map
                .iter()
                .min_by_key(|(_, (t, _))| *t)
                .map(|(k, _)| k.clone())
            {
                self.map.remove(&oldest);
            }
        }
        self.map.insert(key, (Instant::now(), v));
    }
}

static STATS_CACHE: Mutex<Option<SlotCache>> = Mutex::new(None);

pub fn get_stats(
    dir: &Path,
    service: &str,
    service_id: &str,
    primary: &str,
    range: &str,
    start: Option<&str>,
    end: Option<&str>,
    model: &str,
    via: &str,
) -> Result<Value, String> {
    // 查询目标就是入口时归一成入口维度（清服务选择 + via=entry），
    // 聚合于是可以像普通服务一样被查询，不再需要"全量 + 二次过滤"。
    let entry_scope = entry_selector_hit(dir, service, service_id) || via == "entry";
    let (service_v, service_id_v, via_v) = normalize_entry_selector(dir, service, service_id, via);
    let (service, service_id, via) = (service_v.as_str(), service_id_v.as_str(), via_v.as_str());
    let key = format!(
        "{}|{}|{}|{}|{}|{}|{}|{}|{}",
        dir.to_string_lossy(),
        service,
        service_id,
        primary,
        range,
        start.unwrap_or(""),
        end.unwrap_or(""),
        model,
        via
    );
    if let Some(cache) = &*STATS_CACHE.lock().unwrap() {
        if let Some(mut v) = cache.get(&key) {
            // 命中缓存时刷新时间戳，面板上“更新于”仍保持接近实时
            v["updatedAt"] = json!(chrono::Local::now().to_rfc3339());
            return Ok(v);
        }
    }
    let out = get_stats_impl(
        dir,
        service,
        service_id,
        primary,
        range,
        start,
        end,
        model,
        via,
        entry_scope,
    )?;
    STATS_CACHE
        .lock()
        .unwrap()
        .get_or_insert_with(|| SlotCache::new(2500, 32))
        .set(key, out.clone());
    Ok(out)
}

#[allow(clippy::too_many_arguments)]
fn get_stats_impl(
    dir: &Path,
    service: &str,
    service_id: &str,
    primary: &str,
    range: &str,
    start: Option<&str>,
    end: Option<&str>,
    model: &str,
    via: &str,
    entry_scope: bool,
) -> Result<Value, String> {
    let pricing = load_pricing(dir);
    let aliases = load_account_aliases(dir);
    let (svc_total, no_cost_services) = load_services_pricing(dir);
    // 入口身份：记录层判定"这条请求是否来自入口"用（老记录只有 via）。
    let entry_identity = load_entry_identity(dir);
    let now = chrono::Local::now();
    let today = now.date_naive();
    let today_str = today.format("%Y-%m-%d").to_string();
    let month_prefix = now.format("%Y-%m").to_string();
    let cur_hour = now.format("%H").to_string();

    // 自定义区间：range="custom" 且 start/end 均可解析、start<=end 时生效
    let rng = if RANGE_KEYS.contains(&range) {
        range
    } else {
        "today"
    };
    let mut is_custom = false;
    let (cur, prev) = if rng == "custom" {
        let parse = |s: Option<&str>| s.and_then(|v| NaiveDate::parse_from_str(v, "%Y-%m-%d").ok());
        match (parse(start), parse(end)) {
            (Some(s), Some(e)) if s <= e => {
                is_custom = true;
                let one = chrono::Duration::days(1);
                let len = (e - s).num_days() + 1;
                ((s, e), (s - chrono::Duration::days(len), s - one))
            }
            _ => span_for("today", today),
        }
    } else {
        span_for(rng, today)
    };

    // 需要读取的日期：当前区间 + 上一区间 + 当月锚点(顶部 KPI：今日/本月)
    let mut need: BTreeSet<NaiveDate> = BTreeSet::new();
    for d in date_range(cur.0, cur.1) {
        need.insert(d);
    }
    for d in date_range(prev.0, prev.1) {
        need.insert(d);
    }
    let first_month = today.with_day(1).unwrap_or(today);
    for d in date_range(first_month, today) {
        need.insert(d);
    }

    // 逐日读取一次（按需），并按 service 过滤后缓存，供各聚合复用。
    // 模型过滤在记录层统一施加：KPI / 性能 / 图表序列 / 按模型 / 按服务 /
    // 同比等全部聚合都基于过滤后的记录，保证整页统计口径一致。
    //
    // 月累计（free_quota 冲抵 / cumulative_tier 分段）口径与 get_daily 及引擎写侧一致：
    // 按"该日期所属月份"懒建 MonthCum 并复用，使区间内每个日期都用自己所在月份的
    // 累计量重放计价（键 = YYYY-MM，各月互不影响）。
    // 若历史月取不到累计（按"是否当前月"传 None → 累计为 0），历史记录会被当成
    // 当月第一条：free_quota 的剩余额度按满额算（ratio 偏大 → 历史月费用偏高，
    // 与引擎写侧不一致）；cumulative_tier 落到最低累计档（该档若为低价/免费档，
    // 历史月会被冲抵成 0）。跨月区间（近 7 天 / 近 30 天 / 上月 / 跨月自定义）
    // 及其同比区间都受此影响。
    // 性能特征不变：同一月份最多构建一次，当前月仍是原先那一次构建。
    let mut cum_by_month: std::collections::HashMap<String, MonthCum> = Default::default();
    let mut by_date: BTreeMap<String, Vec<Value>> = BTreeMap::new();
    // 当前区间内出现过的模型全集（不受模型过滤影响），供前端下拉框使用
    let mut models_in_range: BTreeSet<String> = BTreeSet::new();
    for d in &need {
        let ds = d.format("%Y-%m-%d").to_string();
        let in_cur_range = d >= &cur.0 && d <= &cur.1;
        // 日期串恒为 YYYY-MM-DD，前 7 位即月份键
        let month_cum = cum_by_month
            .entry(ds[..7].to_string())
            .or_insert_with(|| build_month_cum(dir, &ds[..7]));
        let mut recs = Vec::new();
        for r in read_records(
            dir,
            &ds,
            &pricing,
            &aliases,
            &no_cost_services,
            Some(month_cum),
        )
        .into_iter()
        // 服务选择 + 入站维度（via / 入口维度）统一判定；空 = 不过滤
        .filter(|r| record_in_scope(r, service, service_id, primary, via, &entry_identity))
        {
            if in_cur_range {
                if let Some(m) = r.get("model").and_then(|v| v.as_str()) {
                    if !m.is_empty() {
                        models_in_range.insert(m.to_string());
                    }
                }
            }
            if matches_model(&r, model) {
                recs.push(r);
            }
        }
        by_date.insert(ds, recs);
    }
    let today_records: Vec<Value> = by_date.get(&today_str).cloned().unwrap_or_default();

    // ---- 锚点 KPI：当前小时 / 今日 / 本月（顶部统计表，固定三列） ----
    let today_day = aggregate_day(&today_records, service, service_id, primary, &today_str);
    let current = today_day
        .as_ref()
        .and_then(|t| t.get("hours").and_then(|h| h.get(&cur_hour)))
        .cloned()
        .unwrap_or_else(|| {
            json!({"hour": cur_hour, "requests":0,"errors":0,"input":0,"read":0,"write":0,"output":0,"cost":0,"hitRate":0,"coverage":0,"avgDurationMs":0,"avgFirstTokenMs":0,"avgTokensPerSec":0})
        });
    let today_obj = today_day.as_ref().map(day_to_series).unwrap_or_else(|| {
        let mut v = zero_day(&today_str);
        v["date"] = json!(today_str);
        v
    });
    let mut month_total = Agg::default();
    let mut month_days = 0usize;
    for (ds, recs) in &by_date {
        if !ds.starts_with(&month_prefix) {
            continue;
        }
        if recs.is_empty() {
            continue;
        }
        month_days += 1;
        if let Some(dd) = aggregate_day(recs, service, service_id, primary, ds) {
            if let Some(day) = dd.get("day") {
                month_total.add_agg(&agg_from_json(day));
            }
        }
    }
    let month_hit_rate = {
        let denom = month_total.read + month_total.input;
        if denom > 0 {
            month_total.read as f64 / denom as f64
        } else {
            0.0
        }
    };
    let month_coverage = {
        let denom = month_total.read + month_total.input + month_total.write;
        if denom > 0 {
            month_total.read as f64 / denom as f64
        } else {
            0.0
        }
    };

    // ---- 所选范围的图表序列 ----
    let range_records = collect_records(&by_date, &cur);
    let custom_len = if is_custom {
        (cur.1 - cur.0).num_days() + 1
    } else {
        0
    };
    let (series_kind, series): (&str, Vec<Value>) = match rng {
        // 单日区间（今日/昨日档、自定义单选某一天）一律按分钟展示，与“今日”粒度一致
        "today" | "yesterday" => (
            "minute",
            minute_series(&range_records, service, service_id, primary),
        ),
        "custom" if custom_len <= 1 => (
            "minute",
            minute_series(&range_records, service, service_id, primary),
        ),
        // 多日区间（本周/近7天/自定义跨天）按日
        _ => ("day", daily_series(&by_date, &cur)),
    };

    let by_model = sum_by_model(&range_records, service, service_id, primary);
    let by_service = sum_by_service(&range_records, service, service_id, primary);
    // 账号级汇总：聚合视图的“按账号”卡；全部视图不用（那边按服务拆）
    let by_account = sum_by_account(&range_records, &aliases, primary);
    let range_agg = agg_of_records(&range_records);
    let prev_records = collect_records(&by_date, &prev);
    let prev_agg = agg_of_records(&prev_records);

    // 自定义区间的显示文案：区间文本由前端用 rangeStart/End 拼，同比文案“前 N 天”
    let range_label = if is_custom {
        "自定义"
    } else {
        range_label(rng)
    };
    let prev_label = if is_custom {
        format!("前{}天", (cur.1 - cur.0).num_days() + 1)
    } else {
        prev_label(rng).to_string()
    };

    // 历史数据可用性：供前端在“今日/当前区间为空”时提示用户查看旧数据
    let available_dates = list_data_dates(dir);
    let has_older_data = available_dates
        .iter()
        .any(|d| d.as_str() < today_str.as_str());
    let last_data_date = available_dates.last().cloned().unwrap_or_default();

    Ok(json!({
        "updatedAt": now.to_rfc3339(),
        "showCost": if entry_scope {
            // 入口聚合了多个账号：区间内只要存在按量记录就显示费用，
            // 全部是订阅制（no_cost 快照）时隐藏，避免一排恒 ¥0.00。
            range_records
                .iter()
                .any(|r| r.get("no_cost").and_then(|v| v.as_bool()) != Some(true))
        } else {
            show_cost(svc_total, &no_cost_services, service)
        },
        "current": current,
        "today": today_obj,
        "availableDays": available_dates,
        "hasOlderData": has_older_data,
        "lastDataDate": last_data_date,
        "month": {
            "requests": month_total.requests,
            "input": month_total.input,
            "read": month_total.read,
            "write": month_total.write,
            "output": month_total.output,
            "cost": (month_total.cost * 10000.0).round() / 10000.0,
            "hitRate": month_hit_rate,
            "coverage": month_coverage,
            "days": month_days,
        },
        "range": rng,
        "model": model,
        // 区间内模型全集（未按模型过滤）：前端下拉框选项来源
        "models": models_in_range.into_iter().collect::<Vec<_>>(),
        "rangeLabel": range_label,
        "prevLabel": prev_label,
        "rangeStart": cur.0.format("%Y-%m-%d").to_string(),
        "rangeEnd": cur.1.format("%Y-%m-%d").to_string(),
        "seriesKind": series_kind,
        "series": series,
        "byModel": by_model,
        "byService": by_service,
        "byAccount": by_account,
        "rangeAgg": range_agg,
        "prevAgg": prev_agg,
    }))
}

/// 支持的区间 key（custom 由 start/end 参数驱动）
const RANGE_KEYS: [&str; 7] = [
    "today",
    "yesterday",
    "week",
    "lastweek",
    "month",
    "lastmonth",
    "custom",
];

fn range_label(r: &str) -> &str {
    match r {
        "yesterday" => "昨日",
        "week" => "本周",
        "lastweek" => "上周",
        "month" => "本月",
        "lastmonth" => "上月",
        _ => "今日",
    }
}

fn prev_label(r: &str) -> &str {
    match r {
        "today" => "昨日",
        "yesterday" => "前天",
        "week" => "上周",
        "lastweek" => "上上周",
        "month" => "上月",
        "lastmonth" => "上上月",
        _ => "昨日",
    }
}

/// 返回当前区间与上一等长区间（均为含首尾闭区间）
fn span_for(range: &str, today: NaiveDate) -> ((NaiveDate, NaiveDate), (NaiveDate, NaiveDate)) {
    let one = chrono::Duration::days(1);
    match range {
        "yesterday" => (
            (today - one, today - one),
            (today - one * 2, today - one * 2),
        ),
        "week" => {
            let mon = monday_of(today);
            ((mon, today), (mon - one * 7, mon - one))
        }
        "lastweek" => {
            let mon = monday_of(today);
            ((mon - one * 7, mon - one), (mon - one * 14, mon - one * 8))
        }
        "month" => {
            let first = today.with_day(1).unwrap_or(today);
            let prev_last = first - one;
            let prev_first = prev_last.with_day(1).unwrap_or(prev_last);
            ((first, today), (prev_first, prev_last))
        }
        "lastmonth" => {
            let first = today.with_day(1).unwrap_or(today);
            let cur_last = first - one;
            let cur_first = cur_last.with_day(1).unwrap_or(cur_last);
            let prev_first = prev_month_start(cur_first);
            ((cur_first, cur_last), (prev_first, cur_first - one))
        }
        _ => ((today, today), (today - one, today - one)),
    }
}

fn monday_of(d: NaiveDate) -> NaiveDate {
    d - chrono::Duration::days(d.weekday().num_days_from_monday() as i64)
}

fn prev_month_start(d: NaiveDate) -> NaiveDate {
    let (y, m) = if d.month() == 1 {
        (d.year() - 1, 12)
    } else {
        (d.year(), d.month() - 1)
    };
    NaiveDate::from_ymd_opt(y, m, 1).unwrap_or(d)
}

fn date_range(start: NaiveDate, end: NaiveDate) -> Vec<NaiveDate> {
    let mut out = Vec::new();
    let mut d = start;
    while d <= end {
        out.push(d);
        d += chrono::Duration::days(1);
    }
    out
}

/// 收集闭区间内的所有记录（记录已按 service 过滤）
fn collect_records(
    by_date: &BTreeMap<String, Vec<Value>>,
    span: &(NaiveDate, NaiveDate),
) -> Vec<Value> {
    let mut out = Vec::new();
    for d in date_range(span.0, span.1) {
        let ds = d.format("%Y-%m-%d").to_string();
        if let Some(recs) = by_date.get(&ds) {
            out.extend(recs.iter().cloned());
        }
    }
    out
}

fn agg_of_records(records: &[Value]) -> Value {
    let mut agg = Agg::default();
    for r in records {
        agg.add_record(r);
    }
    agg.to_json()
}

/// 今日逐分钟序列，label 用 "HH:MM"（完整时间戳过长导致横轴标签重叠）
fn minute_series(records: &[Value], service: &str, service_id: &str, primary: &str) -> Vec<Value> {
    aggregate_minutes(records, service, service_id, primary)
        .into_iter()
        .map(|mut v| {
            let m = v["minute"].as_str().unwrap_or("");
            v["label"] = json!(if m.len() >= 16 { &m[11..16] } else { m });
            v
        })
        .collect()
}

// 多日逐日序列（区间内每天零值补齐），label 为 "MM-DD"
fn daily_series(
    by_date: &BTreeMap<String, Vec<Value>>,
    span: &(NaiveDate, NaiveDate),
) -> Vec<Value> {
    let mut out = Vec::new();
    for d in date_range(span.0, span.1) {
        let ds = d.format("%Y-%m-%d").to_string();
        let mut v = match by_date.get(&ds) {
            Some(recs) if !recs.is_empty() => aggregate_day(recs, "", "", "", &ds)
                .map(|dd| day_to_series(&dd))
                .unwrap_or_else(|| zero_day(&ds)),
            _ => zero_day(&ds),
        };
        v["label"] = json!(ds[5..].to_string());
        out.push(v);
    }
    out
}

/// get_live 短时缓存（TTL 1.5s，多槽 ）：面板与各悬浮窗每 3s 各读一次今日 jsonl，
/// 高频轮询下避免重复全量读取。
static LIVE_CACHE: Mutex<Option<SlotCache>> = Mutex::new(None);

pub fn get_live(
    dir: &Path,
    service: &str,
    service_id: &str,
    primary: &str,
    model: &str,
    via: &str,
) -> Result<Value, String> {
    // 缓存 key 带上日期：跨天时避免命中昨天日期的旧缓存（防御旧记录混入新列表）；
    // 同时带上 model / via：不同过滤条件的作用域必须各占一个槽，
    // 否则聚合视图与全部视图交替轮询会互相命中、列表口径来回跳。
    let today_str = chrono::Local::now().format("%Y-%m-%d").to_string();
    let key = format!(
        "{}|{}|{}|{}|{}|{}|{}",
        dir.to_string_lossy(),
        service,
        service_id,
        primary,
        today_str,
        model,
        via
    );
    if let Some(cache) = &*LIVE_CACHE.lock().unwrap() {
        if let Some(v) = cache.get(&key) {
            return Ok(v);
        }
    }
    let out = get_live_impl(dir, service, service_id, primary, model, via)?;
    LIVE_CACHE
        .lock()
        .unwrap()
        .get_or_insert_with(|| SlotCache::new(1500, 32))
        .set(key, out.clone());
    Ok(out)
}

fn get_live_impl(
    dir: &Path,
    service: &str,
    service_id: &str,
    primary: &str,
    model: &str,
    via: &str,
) -> Result<Value, String> {
    let pricing = load_pricing(dir);
    let aliases = load_account_aliases(dir);
    let (_svc_total, no_cost_services) = load_services_pricing(dir);
    let today_str = chrono::Local::now().format("%Y-%m-%d").to_string();
    let month_cum = build_month_cum(dir, &today_str[..7]);
    // 选中入口时按入口维度过滤（查询目标就是入口时把服务选择归一为 via=entry）
    let (service_v, service_id_v, via_v) = normalize_entry_selector(dir, service, service_id, via);
    let (service, service_id) = (service_v.as_str(), service_id_v.as_str());
    let entry_identity = load_entry_identity(dir);
    // 按完整时间戳降序取最近 80 条：时间戳是 0 填充 ISO 字符串，字典序即时间序，
    // 不依赖 jsonl 行顺序（写进程时钟抖动/交错时依然严格按时间排序）；
    // 再按 timestamp 的日期段过滤：当天文件里可能残留跨天写入的旧时间戳记录
    // （写进程跨午夜/系统时钟回拨），实时列表只应展示当天。
    // 作用域过滤（服务选择 + via/入口维度 + 模型）必须发生在 truncate 之前：
    // 否则聚合入口这类稀疏流量会被更新的直连记录挤出最近 80 条，列表显示空、
    // 与同一作用域的 KPI 对不上。
    let mut records: Vec<Value> = read_records(
        &dir,
        &today_str,
        &pricing,
        &aliases,
        &no_cost_services,
        Some(&month_cum),
    )
    .into_iter()
    .filter(|r| {
        r["timestamp"]
            .as_str()
            .unwrap_or("")
            .starts_with(&today_str)
            && record_in_scope(r, service, service_id, primary, &via_v, &entry_identity)
            && matches_model(r, model)
    })
    .collect();
    records.sort_by(|a, b| {
        let ta = a["timestamp"].as_str().unwrap_or("");
        let tb = b["timestamp"].as_str().unwrap_or("");
        tb.cmp(ta)
    });
    records.truncate(80);
    Ok(json!({
        "records": records,
        "updatedAt": chrono::Local::now().to_rfc3339(),
    }))
}

/// get_daily 短时缓存（TTL 2.5s，多槽 ）：日历热力图轮询时避免重复全量读取
static DAILY_CACHE: Mutex<Option<SlotCache>> = Mutex::new(None);

/// 返回 [start, end] 区间内每日请求数（热力图用），含 0 值补全。
/// model / via 与 get_stats 同一口径：日历格子的数字跟随当前模型过滤与聚合作用域，
/// 不再恒定取全量。
pub fn get_daily(
    dir: &Path,
    service: &str,
    service_id: &str,
    primary: &str,
    start: &str,
    end: &str,
    model: &str,
    via: &str,
) -> Result<Value, String> {
    // 缓存键带上 model / via：不同过滤条件各自占槽，避免互相命中旧口径的结果
    let key = format!(
        "{}|{}|{}|{}|{}|{}|{}|{}",
        dir.to_string_lossy(),
        service,
        service_id,
        primary,
        start,
        end,
        model,
        via
    );
    if let Some(cache) = &*DAILY_CACHE.lock().unwrap() {
        if let Some(v) = cache.get(&key) {
            return Ok(v);
        }
    }
    let pricing = load_pricing(dir);
    let aliases = load_account_aliases(dir);
    let (_svc_total, no_cost_services) = load_services_pricing(dir);
    // 选中入口时只统计该入口转发的请求（日历与其余卡片同口径）；
    // via 由前端按当前作用域传入（聚合 = "entry"），查询目标本身是入口时同样归一为入口维度
    let (service_v, service_id_v, via_v) = normalize_entry_selector(dir, service, service_id, via);
    let (service, service_id) = (service_v.as_str(), service_id_v.as_str());
    let entry_identity = load_entry_identity(dir);
    let s = NaiveDate::parse_from_str(start, "%Y-%m-%d")
        .unwrap_or_else(|_| chrono::Local::now().date_naive());
    let e = NaiveDate::parse_from_str(end, "%Y-%m-%d").unwrap_or(s);
    let (s, e) = if s <= e { (s, e) } else { (e, s) };
    // 按月懒构建累计（自定义区间可能跨月）
    let mut cum_by_month: std::collections::HashMap<String, MonthCum> = Default::default();
    let mut out: Vec<Value> = Vec::new();
    for d in date_range(s, e) {
        let ds = d.format("%Y-%m-%d").to_string();
        let month_cum = cum_by_month
            .entry(ds[..7].to_string())
            .or_insert_with(|| build_month_cum(dir, &ds[..7]));
        let recs = read_records(
            dir,
            &ds,
            &pricing,
            &aliases,
            &no_cost_services,
            Some(month_cum),
        );
        let mut req = 0usize;
        let mut cost = 0.0f64;
        // token 口径与顶部 KPI 一致：input + cache_read + output（不含 cache_write）
        let mut tokens = 0i64;
        for r in recs.iter().filter(|r| {
            record_in_scope(r, service, service_id, primary, &via_v, &entry_identity)
                && matches_model(r, model)
        }) {
            req += 1;
            cost += r["cost"].as_f64().unwrap_or(0.0);
            tokens += r["input_tokens"].as_i64().unwrap_or(0)
                + r["cache_read_tokens"].as_i64().unwrap_or(0)
                + r["output_tokens"].as_i64().unwrap_or(0);
        }
        // cost 四舍五入到 4 位小数，与其余统计口径一致
        out.push(json!({"date": ds, "requests": req, "tokens": tokens, "cost": (cost * 10000.0).round() / 10000.0}));
    }
    let v = json!({"daily": out});
    DAILY_CACHE
        .lock()
        .unwrap()
        .get_or_insert_with(|| SlotCache::new(2500, 32))
        .set(key, v.clone());
    Ok(v)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn test_get_stats_aggregation() {
        let dir = std::env::temp_dir().join(format!("o2a_stats_test_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("cache_stats").join("summary").join("svc1")).unwrap();

        let now = chrono::Local::now();
        let date = now.format("%Y-%m-%d").to_string();
        let hour = now.format("%H").to_string();

        let summary = json!({
            "date": date,
            "hours": {
                hour.clone(): {
                    "requests": 3,
                    "total_input_tokens": 1000,
                    "total_cache_read_tokens": 400,
                    "total_cache_write_tokens": 100,
                    "total_output_tokens": 200,
                    "total_cost": 0.05,
                    "_hit_rate_sum": 0.28,
                    "_coverage_sum": 0.0
                }
            }
        });
        fs::write(
            dir.join("cache_stats")
                .join("summary")
                .join("svc1")
                .join(format!("{date}.json")),
            serde_json::to_string(&summary).unwrap(),
        )
        .unwrap();

        // 3 条同时段记录（聚合进当前小时），成本由读取时按定价重算，不受缺 cost 字段影响
        let mut jsonl = String::new();
        for (i, minute) in ["12", "13", "14"].iter().enumerate() {
            jsonl.push_str(&format!(
                "{}\n",
                serde_json::to_string(&json!({
                    "timestamp": format!("{date}T{hour}:{minute}:00"),
                    "service": "svc1",
                    "model": "m1",
                    "input_tokens": 1000,
                    "cache_read_tokens": 400,
                    "cache_write_tokens": 100,
                    "output_tokens": 200,
                    "cache_hit_rate": 0.2857,
                    "cache_coverage": 0.2666,
                    "cost": 0.05 * (i as f64 + 1.0)
                }))
                .unwrap()
            ));
        }
        fs::write(dir.join("cache_stats").join(format!("{date}.jsonl")), jsonl).unwrap();
        fs::write(
            dir.join("config.json"),
            json!({
                "cache_stats_dir": "cache_stats",
                "services": [{"comment": "svc1", "mode": "claude", "model": "m1"}]
            })
            .to_string(),
        )
        .unwrap();

        let out = get_stats(
            &dir.join("cache_stats"),
            "svc1",
            "",
            "svc1",
            "today",
            None,
            None,
            "",
            "",
        )
        .unwrap();
        assert_eq!(out["current"]["requests"], 3);
        assert_eq!(out["current"]["hitRate"], 0.2857142857142857);
        assert_eq!(out["today"]["requests"], 3);
        assert_eq!(out["month"]["requests"], 3);
        assert_eq!(out["monthByModel"], Value::Null);
        assert_eq!(out["range"], "today");
        assert_eq!(out["seriesKind"], "minute");
        assert_eq!(out["series"].as_array().unwrap().len(), 3);
        assert_eq!(out["byModel"][0]["model"], "m1");
        assert_eq!(out["byModel"][0]["requests"], 3);
        assert_eq!(out["rangeAgg"]["requests"], 3);
        assert_eq!(out["prevAgg"]["requests"], 0);

        // 昨日：单日与“今日”一致按分钟展示（测试数据只有今天，昨日序列为空）
        let y = get_stats(
            &dir.join("cache_stats"),
            "svc1",
            "",
            "svc1",
            "yesterday",
            None,
            None,
            "",
            "",
        )
        .unwrap();
        assert_eq!(y["range"], "yesterday");
        assert_eq!(y["seriesKind"], "minute");
        assert_eq!(y["series"].as_array().unwrap().len(), 0);
        assert_eq!(y["rangeAgg"]["requests"], 0);

        // 本月：逐日序列
        let m = get_stats(
            &dir.join("cache_stats"),
            "svc1",
            "",
            "svc1",
            "month",
            None,
            None,
            "",
            "",
        )
        .unwrap();
        assert_eq!(m["seriesKind"], "day");
        assert!(m["series"].as_array().unwrap().len() >= 1);

        // 上周 / 上月：同样为逐日序列，无数据时请求数为 0
        let lw = get_stats(
            &dir.join("cache_stats"),
            "svc1",
            "",
            "svc1",
            "lastweek",
            None,
            None,
            "",
            "",
        )
        .unwrap();
        assert_eq!(lw["seriesKind"], "day");
        assert_eq!(lw["rangeAgg"]["requests"], 0);
        let lm = get_stats(
            &dir.join("cache_stats"),
            "svc1",
            "",
            "svc1",
            "lastmonth",
            None,
            None,
            "",
            "",
        )
        .unwrap();
        assert_eq!(lm["seriesKind"], "day");
        assert_eq!(lm["rangeAgg"]["requests"], 0);

        // 自定义区间：跨多天 → 逐日；单日 → 逐分钟
        let d = now.date_naive();
        let ds = d.format("%Y-%m-%d").to_string();
        let prev_ds = (d - chrono::Duration::days(1))
            .format("%Y-%m-%d")
            .to_string();
        let c = get_stats(
            &dir.join("cache_stats"),
            "svc1",
            "",
            "svc1",
            "custom",
            Some(&prev_ds),
            Some(&ds),
            "",
            "",
        )
        .unwrap();
        assert_eq!(c["range"], "custom");
        assert_eq!(c["seriesKind"], "day");
        assert_eq!(c["rangeAgg"]["requests"], 3);
        assert_eq!(c["prevLabel"], "前2天");
        assert_eq!(c["series"].as_array().unwrap().len(), 2);
        let c1 = get_stats(
            &dir.join("cache_stats"),
            "svc1",
            "",
            "svc1",
            "custom",
            Some(&ds),
            Some(&ds),
            "",
            "",
        )
        .unwrap();
        // 自定义选中今天：与“今日”一致按分钟展示
        assert_eq!(c1["seriesKind"], "minute");
        assert_eq!(c1["series"].as_array().unwrap().len(), 3);
        assert_eq!(c1["series"][0]["label"], format!("{hour}:12"));
        // 自定义选中过去任意单日（此处为昨天）：同样按分钟
        let c2 = get_stats(
            &dir.join("cache_stats"),
            "svc1",
            "",
            "svc1",
            "custom",
            Some(&prev_ds),
            Some(&prev_ds),
            "",
            "",
        )
        .unwrap();
        assert_eq!(c2["seriesKind"], "minute");
        assert_eq!(c2["series"].as_array().unwrap().len(), 0);

        // 热力图：每日请求数
        let dl = get_daily(
            &dir.join("cache_stats"),
            "svc1",
            "",
            "svc1",
            &prev_ds,
            &ds,
            "",
            "",
        )
        .unwrap();
        let arr = dl["daily"].as_array().unwrap();
        assert_eq!(arr.len(), 2);
        assert_eq!(arr[1]["requests"], 3);
        // token 口径 = input + cache_read + output：每条 1000+400+200 = 1600，3 条共 4800
        assert_eq!(arr[1]["tokens"], 4800);

        let live = get_live(&dir.join("cache_stats"), "svc1", "", "svc1", "", "").unwrap();
        assert_eq!(live["records"].as_array().unwrap().len(), 3);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn get_stats_model_filter_scopes_all_outputs() {
        // 模型过滤在记录层生效：KPI / 当前小时 / 本月 / 图表序列 / 按模型 /
        // 按服务 / 区间汇总等所有输出只统计所选模型；
        // models 字段不受过滤影响，始终返回区间内模型全集（供下拉框使用）。
        let dir = std::env::temp_dir().join(format!("o2a_stats_model_test_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("cache_stats")).unwrap();

        let now = chrono::Local::now();
        let date = now.format("%Y-%m-%d").to_string();
        let hour = now.format("%H").to_string();
        let rec = |model: &str, minute: &str| {
            json!({
                "timestamp": format!("{date}T{hour}:{minute}:00"),
                "service": "svc1",
                "model": model,
                "input_tokens": 100,
                "cache_read_tokens": 0,
                "cache_write_tokens": 0,
                "output_tokens": 50,
                "cost": 0.01
            })
        };
        fs::write(
            dir.join("cache_stats").join(format!("{date}.jsonl")),
            format!(
                "{}\n{}\n{}\n",
                serde_json::to_string(&rec("m1", "10")).unwrap(),
                serde_json::to_string(&rec("m1", "11")).unwrap(),
                serde_json::to_string(&rec("m2", "12")).unwrap()
            ),
        )
        .unwrap();

        // 不带模型过滤：全量口径
        let all = get_stats(
            &dir.join("cache_stats"),
            "svc1",
            "",
            "svc1",
            "today",
            None,
            None,
            "",
            "",
        )
        .unwrap();
        assert_eq!(all["today"]["requests"], 3);
        assert_eq!(all["rangeAgg"]["requests"], 3);
        assert_eq!(all["series"].as_array().unwrap().len(), 3);
        assert_eq!(all["byModel"].as_array().unwrap().len(), 2);
        assert_eq!(all["byService"][0]["requests"], 3);
        assert_eq!(all["models"].as_array().unwrap().len(), 2);

        // 过滤 m1：所有输出只剩 m1 的 2 条；models 全集仍含两个模型
        let f = get_stats(
            &dir.join("cache_stats"),
            "svc1",
            "",
            "svc1",
            "today",
            None,
            None,
            "m1",
            "",
        )
        .unwrap();
        assert_eq!(f["model"], "m1");
        assert_eq!(f["current"]["requests"], 2);
        assert_eq!(f["today"]["requests"], 2);
        assert_eq!(f["month"]["requests"], 2);
        assert_eq!(f["rangeAgg"]["requests"], 2);
        assert_eq!(f["rangeAgg"]["input"], 200);
        assert_eq!(f["rangeAgg"]["output"], 100);
        assert_eq!(f["series"].as_array().unwrap().len(), 2);
        assert_eq!(f["byModel"].as_array().unwrap().len(), 1);
        assert_eq!(f["byModel"][0]["model"], "m1");
        assert_eq!(f["byService"][0]["requests"], 2);
        assert_eq!(f["models"].as_array().unwrap().len(), 2);

        // 过滤 m2：只剩 1 条
        let g = get_stats(
            &dir.join("cache_stats"),
            "svc1",
            "",
            "svc1",
            "today",
            None,
            None,
            "m2",
            "",
        )
        .unwrap();
        assert_eq!(g["today"]["requests"], 1);
        assert_eq!(g["rangeAgg"]["requests"], 1);
        assert_eq!(g["models"].as_array().unwrap().len(), 2);

        // 不存在的模型：全部归零但不报错
        let n = get_stats(
            &dir.join("cache_stats"),
            "svc1",
            "",
            "svc1",
            "today",
            None,
            None,
            "nope",
            "",
        )
        .unwrap();
        assert_eq!(n["today"]["requests"], 0);
        assert_eq!(n["rangeAgg"]["requests"], 0);
        assert_eq!(n["models"].as_array().unwrap().len(), 2);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn get_live_keeps_only_today_records_sorted_desc() {
        // 实时列表口径：当天 jsonl 里残留的旧时间戳记录不返回（跨午夜写入/
        // 时钟回拨），返回项严格按时间戳倒序（最新在前），不依赖文件行序。
        let dir = std::env::temp_dir().join(format!("o2a_live_today_test_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("cache_stats")).unwrap();

        let now = chrono::Local::now();
        let today = now.format("%Y-%m-%d").to_string();
        let yesterday = (now - chrono::Duration::days(1))
            .format("%Y-%m-%d")
            .to_string();
        let rec = |ts: &str| {
            json!({
                "timestamp": ts,
                "service": "svc1",
                "model": "m1",
                "input_tokens": 100,
                "cache_read_tokens": 0,
                "cache_write_tokens": 0,
                "output_tokens": 50,
                "cost": 0.01
            })
        };
        // 行序故意打乱：旧→新，且首条是昨天的时间戳
        fs::write(
            dir.join("cache_stats").join(format!("{today}.jsonl")),
            format!(
                "{}\n{}\n{}\n",
                serde_json::to_string(&rec(&format!("{yesterday}T23:59:59"))).unwrap(),
                serde_json::to_string(&rec(&format!("{today}T09:00:00"))).unwrap(),
                serde_json::to_string(&rec(&format!("{today}T10:30:00"))).unwrap(),
            ),
        )
        .unwrap();

        let live = get_live(&dir.join("cache_stats"), "svc1", "", "svc1", "", "").unwrap();
        let arr = live["records"].as_array().unwrap();
        assert_eq!(arr.len(), 2, "昨天的记录不应出现在实时列表");
        assert_eq!(arr[0]["timestamp"], format!("{today}T10:30:00"));
        assert_eq!(arr[1]["timestamp"], format!("{today}T09:00:00"));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn subscription_pricing_hides_cost() {
        // 订阅制服务（pricing:none）：统计重算 cost 为 0，showCost=false；
        // 按量服务正常计价，showCost=true；全部视图混合时仍显示费用。
        let dir = std::env::temp_dir().join(format!("o2a_pricing_test_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("cache_stats")).unwrap();
        // 定价表（重算口径：input=1/百万，output=2/百万）
        fs::write(
            dir.join("pricing.json"),
            json!({
                "deepseek": {"models": {"deepseek-v4-flash": {"tiers": [{"input": 1, "output": 2}]}}}
            })
            .to_string(),
        )
        .unwrap();
        fs::write(
            dir.join("config.json"),
            json!({
                "services": [
                    {"comment": "paid", "model": "deepseek-v4-flash"},
                    {"comment": "sub", "model": "deepseek-v4-flash", "pricing": "none"}
                ]
            })
            .to_string(),
        )
        .unwrap();
        let now = chrono::Local::now();
        let date = now.format("%Y-%m-%d").to_string();
        let hour = now.format("%H").to_string();
        let rec = |svc: &str, input: i64| {
            json!({
                "timestamp": format!("{date}T{hour}:00:00"),
                "service": svc,
                "model": "deepseek-v4-flash",
                "input_tokens": input,
                "cache_read_tokens": 0,
                "cache_write_tokens": 0,
                "output_tokens": 0,
                "cost": 999.0
            })
        };
        fs::write(
            dir.join("cache_stats").join(format!("{date}.jsonl")),
            format!(
                "{}\n{}\n",
                serde_json::to_string(&rec("paid", 1_000_000)).unwrap(),
                serde_json::to_string(&rec("sub", 1_000_000)).unwrap()
            ),
        )
        .unwrap();

        // 按量服务：有费用、显示费用
        let paid = get_stats(
            &dir.join("cache_stats"),
            "paid",
            "",
            "paid",
            "today",
            None,
            None,
            "",
            "",
        )
        .unwrap();
        assert_eq!(paid["showCost"], true);
        assert_eq!(paid["today"]["cost"], 1.0); // 1M input × 1/百万

        // 订阅制服务：费用恒 0、隐藏费用
        let sub = get_stats(
            &dir.join("cache_stats"),
            "sub",
            "",
            "sub",
            "today",
            None,
            None,
            "",
            "",
        )
        .unwrap();
        assert_eq!(sub["showCost"], false);
        assert_eq!(sub["today"]["cost"], 0.0);
        assert_eq!(sub["today"]["cost"], 0.0);

        // 全部视图：存在按量服务 → 仍显示费用（订阅制贡献 0）
        let all = get_stats(
            &dir.join("cache_stats"),
            "",
            "",
            "",
            "today",
            None,
            None,
            "",
            "",
        )
        .unwrap();
        assert_eq!(all["showCost"], true);
        assert_eq!(all["today"]["cost"], 1.0);

        // 全部订阅制：隐藏费用（同时只保留 sub 记录，模拟订阅制账号的历史）
        fs::write(
            dir.join("config.json"),
            json!({
                "services": [
                    {"comment": "sub", "model": "deepseek-v4-flash", "pricing": "none"}
                ]
            })
            .to_string(),
        )
        .unwrap();
        fs::write(
            dir.join("cache_stats").join(format!("{date}.jsonl")),
            format!(
                "{}\n",
                serde_json::to_string(&rec("sub", 1_000_000)).unwrap()
            ),
        )
        .unwrap();
        let all_sub = get_stats(
            &dir.join("cache_stats"),
            "",
            "",
            "",
            "month",
            None,
            None,
            "",
            "",
        )
        .unwrap();
        assert_eq!(all_sub["showCost"], false);
        assert_eq!(all_sub["today"]["cost"], 0.0);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn service_id_record_matches_after_rename() {
        //  id 化：带 service_id 的记录在读取层归一化为当前名 ——
        // 服务改名后（旧记录 service=old-name，config 里 comment=new-name），
        // 按当前名过滤仍能命中历史记录，byService 显示当前名。
        let dir = std::env::temp_dir().join(format!("o2a_svc_id_test_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("cache_stats")).unwrap();

        let now = chrono::Local::now();
        let date = now.format("%Y-%m-%d").to_string();
        let hour = now.format("%H").to_string();
        fs::write(
            dir.join("cache_stats").join(format!("{date}.jsonl")),
            serde_json::to_string(&json!({
                "timestamp": format!("{date}T{hour}:10:00"),
                "service": "old-name",
                "service_id": "svc-abcdef01",
                "model": "m1",
                "input_tokens": 1000,
                "cache_read_tokens": 0,
                "cache_write_tokens": 0,
                "output_tokens": 0,
                "cost": 0.001
            }))
            .unwrap(),
        )
        .unwrap();
        fs::write(
            dir.join("config.json"),
            json!({
                "services": [{"id": "svc-abcdef01", "comment": "new-name", "mode": "claude", "model": "m1"}]
            })
            .to_string(),
        )
        .unwrap();

        let out = get_stats(
            &dir.join("cache_stats"),
            "new-name",
            "",
            "new-name",
            "today",
            None,
            None,
            "",
            "",
        )
        .unwrap();
        assert_eq!(
            out["today"]["requests"], 1,
            "改名后历史记录应按 service_id 命中"
        );
        assert_eq!(
            out["byService"][0]["service"], "new-name",
            "byService 应显示当前名"
        );

        // 不相关服务过滤不到
        let other = get_stats(
            &dir.join("cache_stats"),
            "zzz",
            "",
            "zzz",
            "today",
            None,
            None,
            "",
            "",
        )
        .unwrap();
        assert_eq!(other["today"]["requests"], 0);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn by_account_merges_member_services_and_resolves_names() {
        // 聚合单位 = 账号：同一账号下的多个成员服务合并为一行，
        // 展示名取 config.json 的 accounts.name；按请求量降序。
        let dir = std::env::temp_dir().join(format!("o2a_stats_by_account_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("cache_stats")).unwrap();

        let now = chrono::Local::now();
        let date = now.format("%Y-%m-%d").to_string();
        let hour = now.format("%H").to_string();
        let rec = |svc: &str, acc: &str, minute: &str, out_tokens: i64| {
            json!({
                "timestamp": format!("{date}T{hour}:{minute}:00"),
                "service": svc,
                "account": acc,
                "via": "entry",
                "model": "m1",
                "input_tokens": 100,
                "cache_read_tokens": 0,
                "cache_write_tokens": 0,
                "output_tokens": out_tokens,
                "cost": 0.01
            })
        };
        fs::write(
            dir.join("cache_stats").join(format!("{date}.jsonl")),
            format!(
                "{}\n{}\n{}\n",
                serde_json::to_string(&rec("svc-a", "acc-1", "10", 50)).unwrap(),
                serde_json::to_string(&rec("svc-b", "acc-1", "11", 20)).unwrap(),
                serde_json::to_string(&rec("svc-c", "acc-2", "12", 30)).unwrap()
            ),
        )
        .unwrap();
        fs::write(
            dir.join("config.json"),
            json!({"accounts": [
                {"id": "acc-1", "name": "账号A"},
                {"id": "acc-2", "name": "账号B"}
            ]})
            .to_string(),
        )
        .unwrap();

        let out = get_stats(
            &dir.join("cache_stats"),
            "",
            "",
            "",
            "today",
            None,
            None,
            "",
            "entry",
        )
        .unwrap();
        let rows = out["byAccount"].as_array().unwrap();
        assert_eq!(rows.len(), 2, "两个账号各一行: {rows:?}");
        assert_eq!(rows[0]["accountName"], "账号A", "请求量多的账号在前");
        assert_eq!(rows[0]["requests"], 2, "同账号的两个服务合并");
        assert_eq!(rows[0]["output"], 70);
        assert_eq!(rows[1]["accountName"], "账号B");
        assert_eq!(rows[1]["requests"], 1);
        // 按服务拆的信息仍在，互不影响
        assert_eq!(out["byService"].as_array().unwrap().len(), 3);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn find_up_locates_project_root_files_both_layouts() {
        // 新布局 <root>/data/cache_stats（v0.2 起默认）与旧布局 <root>/cache_stats
        // 都能从统计目录向上找到项目根的 pricing.json / config.json。
        let root = std::env::temp_dir().join(format!("o2a_findup_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        for layout in ["cache_stats", "data/cache_stats"] {
            let stats_dir = root.join(layout);
            std::fs::create_dir_all(&stats_dir).unwrap();
            std::fs::write(root.join("pricing.json"), "{\"x\":1}").unwrap();
            std::fs::write(root.join("config.json"), "{\"accounts\":[]}").unwrap();

            assert_eq!(
                find_up(&stats_dir, "pricing.json"),
                root.join("pricing.json")
            );
            assert_eq!(find_up(&stats_dir, "config.json"), root.join("config.json"));

            // 定价/别名正常加载
            assert!(load_pricing(&stats_dir).get("x").is_some());
            assert!(load_account_aliases(&stats_dir).is_empty());

            std::fs::remove_file(root.join("pricing.json")).unwrap();
            std::fs::remove_file(root.join("config.json")).unwrap();
            std::fs::remove_dir_all(&stats_dir).unwrap();
        }
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn via_filter_scopes_records_to_entry_traffic() {
        // via=entry 过滤：聚合概览只统计经入口转发的请求（直连独立端口的记录无 via）
        let dir = std::env::temp_dir().join(format!("o2a_via_test_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("cache_stats")).unwrap();
        let date = chrono::Local::now().format("%Y-%m-%d").to_string();
        let hour = chrono::Local::now().format("%H").to_string();
        let rec = |via: Option<&str>| {
            let mut v = json!({
                "timestamp": format!("{date}T{hour}:12:00"),
                "service": "svc1",
                "model": "m1",
                "input_tokens": 100,
                "output_tokens": 10,
            });
            if let Some(tag) = via {
                v["via"] = json!(tag);
            }
            v
        };
        let jsonl = format!(
            "{}\n{}\n{}\n",
            serde_json::to_string(&rec(Some("entry"))).unwrap(),
            serde_json::to_string(&rec(None)).unwrap(),
            serde_json::to_string(&rec(None)).unwrap(),
        );
        fs::write(dir.join("cache_stats").join(format!("{date}.jsonl")), jsonl).unwrap();
        fs::write(
            dir.join("config.json"),
            json!({
                "cache_stats_dir": "cache_stats",
                "services": [{"comment": "svc1", "mode": "claude", "model": "m1"}]
            })
            .to_string(),
        )
        .unwrap();

        // 不过滤 = 全部 3 条（服务页口径不变）
        let all = get_stats(
            &dir.join("cache_stats"),
            "svc1",
            "",
            "svc1",
            "today",
            None,
            None,
            "",
            "",
        )
        .unwrap();
        assert_eq!(all["current"]["requests"], 3);
        // via=entry = 只有 1 条
        let entry = get_stats(
            &dir.join("cache_stats"),
            "svc1",
            "",
            "svc1",
            "today",
            None,
            None,
            "",
            "entry",
        )
        .unwrap();
        assert_eq!(entry["current"]["requests"], 1);

        let _ = fs::remove_dir_all(&dir);
    }

    /// 聚合像普通服务一样被查询：选中入口（显示名或稳定 id）时只统计入口转发的请求，
    /// 老记录（只有 via）与新记录（带 entry_id）都算入口流量。
    #[test]
    fn entry_selector_scopes_to_entry_records() {
        let dir = std::env::temp_dir().join(format!("o2a_entry_scope_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("cache_stats")).unwrap();
        let now = chrono::Local::now();
        let date = now.format("%Y-%m-%d").to_string();
        let hour = now.format("%H").to_string();
        let base = |minute: &str| {
            json!({
                "timestamp": format!("{date}T{hour}:{minute}:00"),
                "service": "oc",
                "service_id": "svc-x",
                "account": "acc-1",
                "model": "m1",
                "input_tokens": 10,
                "output_tokens": 1,
                "cost": 0.0,
            })
        };
        let with = |extra: Value| {
            let mut v = base("10");
            for (k, val) in extra.as_object().unwrap() {
                v[k] = val.clone();
            }
            format!("{}\n", serde_json::to_string(&v).unwrap())
        };
        let mut jsonl = String::new();
        jsonl.push_str(&with(json!({
            "entry": "聚合", "entry_id": "svc-entry", "via": "entry", "requested_model": "acc-1/m1",
            "no_cost": true,
        })));
        jsonl.push_str(&with(json!({"via": "entry", "no_cost": true}))); // 老记录：只有 via
        jsonl.push_str(&with(json!({}))); // 直连
        fs::write(dir.join("cache_stats").join(format!("{date}.jsonl")), jsonl).unwrap();
        fs::write(
            dir.join("config.json"),
            json!({
                "cache_stats_dir": "cache_stats",
                "entry": {"enabled": true, "port": 11010},
                "services": [{"id": "svc-x", "comment": "oc", "account": "acc-1",
                              "listen_address": 11011, "model": "m1"}],
            })
            .to_string(),
        )
        .unwrap();
        let stats = dir.join("cache_stats");

        // 入口显示名
        let by_name = get_stats(&stats, "聚合", "", "聚合", "today", None, None, "", "").unwrap();
        assert_eq!(
            by_name["rangeAgg"]["requests"], 2,
            "入口显示名应只选中入口流量"
        );
        // 入口稳定 id
        let by_id = get_stats(&stats, "", "svc-entry", "", "today", None, None, "", "").unwrap();
        assert_eq!(by_id["rangeAgg"]["requests"], 2, "入口 id 与显示名等价");
        // 服务自身（不带入站过滤）仍包含全部三条
        let by_svc = get_stats(&stats, "oc", "svc-x", "oc", "today", None, None, "", "").unwrap();
        assert_eq!(by_svc["rangeAgg"]["requests"], 3);
        // 老口径：空服务 + via=entry
        let legacy = get_stats(&stats, "", "", "", "today", None, None, "", "entry").unwrap();
        assert_eq!(legacy["rangeAgg"]["requests"], 2);
        // 费用卡：入口区间内全是订阅制记录 → 隐藏（不显示一排恒 0 的费用）
        assert_eq!(
            by_name["showCost"], false,
            "入口全是订阅制时隐藏费用: {by_name}"
        );
        // 普通服务作用域仍按服务口径判定
        assert_eq!(by_svc["showCost"], true);
        let _ = fs::remove_dir_all(&dir);
    }

    /// 计价口径以记录里的快照为准：订阅制账号（合成转发单元不在 services[] 里）
    /// 不会被按 token 重算费用。
    #[test]
    fn cost_prefers_record_no_cost_snapshot() {
        let dir = std::env::temp_dir().join(format!("o2a_entry_nocost_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("cache_stats")).unwrap();
        fs::write(
            dir.join("pricing.json"),
            json!({"deepseek": {"models": {"deepseek-v4-flash": {"tiers": [{"input": 1, "output": 2}]}}}})
                .to_string(),
        )
        .unwrap();
        // 服务列表里没有这个转发单元的名字：只能靠记录快照识别订阅制
        fs::write(
            dir.join("config.json"),
            json!({
                "cache_stats_dir": "cache_stats",
                "services": [{"id": "svc-1", "comment": "paid", "account": "acc-1",
                              "listen_address": 11011, "model": "deepseek-v4-flash"}],
            })
            .to_string(),
        )
        .unwrap();
        let now = chrono::Local::now();
        let date = now.format("%Y-%m-%d").to_string();
        let hour = now.format("%H").to_string();
        let rec = |name: &str, no_cost: bool| {
            let mut v = json!({
                "timestamp": format!("{date}T{hour}:00:00"),
                "service": name,
                "account": "acc-2",
                "account_name": "oc-go",
                "model": "deepseek-v4-flash",
                "input_tokens": 1_000_000,
                "output_tokens": 0,
                "cost": 0.0,
            });
            if no_cost {
                v["no_cost"] = json!(true);
            }
            format!("{}\n", serde_json::to_string(&v).unwrap())
        };
        let mut jsonl = rec("oc-go", true); // 订阅制：快照说 0 元
        jsonl.push_str(&rec("oc-go-paid", false)); // 按量：正常重算
        fs::write(dir.join("cache_stats").join(format!("{date}.jsonl")), jsonl).unwrap();

        let out = get_stats(
            &dir.join("cache_stats"),
            "",
            "",
            "",
            "today",
            None,
            None,
            "",
            "",
        )
        .unwrap();
        // 两条记录合计：订阅制 0 元 + 按量 1 元/百万 input
        assert_eq!(out["rangeAgg"]["requests"], 2);
        assert!(
            (out["rangeAgg"]["cost"].as_f64().unwrap() - 1.0).abs() < 1e-9,
            "订阅制记录应保持 0 元，实际 {}",
            out["rangeAgg"]["cost"]
        );
        let _ = fs::remove_dir_all(&dir);
    }

    /// 按服务行里附带"其中经聚合 N"：入口行是成员行的子集，页面据此把父子关系写清楚。
    #[test]
    fn by_service_rows_expose_entry_share() {
        let dir = std::env::temp_dir().join(format!("o2a_entry_share_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("cache_stats")).unwrap();
        let now = chrono::Local::now();
        let date = now.format("%Y-%m-%d").to_string();
        let hour = now.format("%H").to_string();
        let rec = |minute: &str, entry: bool| {
            let mut v = json!({
                "timestamp": format!("{date}T{hour}:{minute}:00"),
                "service": "oc",
                "service_id": "svc-x",
                "account": "acc-1",
                "model": "m1",
                "input_tokens": 10,
                "output_tokens": 1,
                "cost": 0.0,
            });
            if entry {
                v["via"] = json!("entry");
                v["entry_id"] = json!("svc-entry");
            }
            format!("{}\n", serde_json::to_string(&v).unwrap())
        };
        let mut jsonl = rec("10", true);
        jsonl.push_str(&rec("11", true));
        jsonl.push_str(&rec("12", false));
        fs::write(dir.join("cache_stats").join(format!("{date}.jsonl")), jsonl).unwrap();
        fs::write(
            dir.join("config.json"),
            json!({
                "cache_stats_dir": "cache_stats",
                "entry": {"enabled": true, "port": 11010},
                "services": [{"id": "svc-x", "comment": "oc", "account": "acc-1",
                              "listen_address": 11011, "model": "m1"}],
            })
            .to_string(),
        )
        .unwrap();
        let stats = dir.join("cache_stats");

        // 服务视图：3 次里有 2 次经入口
        let out = get_stats(&stats, "oc", "svc-x", "oc", "today", None, None, "", "").unwrap();
        assert_eq!(out["byService"][0]["requests"], 3);
        assert_eq!(out["byService"][0]["entryRequests"], 2);
        assert_eq!(out["rangeAgg"]["requests"], 3);

        // 入口视图：只含入口那 2 次，且每行 entryRequests == requests（该视图本身就是入口流量）
        let entry = get_stats(&stats, "聚合", "", "聚合", "today", None, None, "", "").unwrap();
        assert_eq!(entry["rangeAgg"]["requests"], 2);
        assert_eq!(entry["byService"][0]["requests"], 2);
        assert_eq!(entry["byService"][0]["entryRequests"], 2);

        // 直连流量不会被算进入口份额
        let direct_only = get_stats(&stats, "", "", "", "yesterday", None, None, "", "").unwrap();
        assert_eq!(direct_only["rangeAgg"]["requests"], 0);
        let _ = fs::remove_dir_all(&dir);
    }

    /// 日历（get_daily）跟随当前作用域：via 与模型过滤在记录层生效，
    /// 数字与同一作用域的 KPI/图表一致；缓存键区分过滤条件，互不串槽。
    #[test]
    fn get_daily_follows_via_and_model_scope() {
        let dir = std::env::temp_dir().join(format!("o2a_daily_scope_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("cache_stats")).unwrap();
        let now = chrono::Local::now();
        let date = now.format("%Y-%m-%d").to_string();
        let hour = now.format("%H").to_string();
        let rec = |model: &str, minute: &str, entry: bool| {
            let mut v = json!({
                "timestamp": format!("{date}T{hour}:{minute}:00"),
                "service": "svc1",
                "model": model,
                "input_tokens": 100,
                "cache_read_tokens": 0,
                "cache_write_tokens": 0,
                "output_tokens": 10,
                "cost": 0.01,
            });
            if entry {
                v["via"] = json!("entry");
                v["entry_id"] = json!("svc-entry");
            }
            format!("{}\n", serde_json::to_string(&v).unwrap())
        };
        let mut jsonl = String::new();
        jsonl.push_str(&rec("m1", "10", true)); // 入口 + m1
        jsonl.push_str(&rec("m1", "11", true)); // 入口 + m1
        jsonl.push_str(&rec("m2", "12", true)); // 入口 + m2
        jsonl.push_str(&rec("m1", "13", false)); // 直连 + m1
        jsonl.push_str(&rec("m2", "14", false)); // 直连 + m2
        fs::write(dir.join("cache_stats").join(format!("{date}.jsonl")), jsonl).unwrap();
        fs::write(
            dir.join("config.json"),
            json!({
                "cache_stats_dir": "cache_stats",
                "entry": {"enabled": true, "port": 11010},
                "services": [{"id": "svc-x", "comment": "svc1", "listen_address": 11011, "model": "m1"}],
            })
            .to_string(),
        )
        .unwrap();
        let stats = dir.join("cache_stats");
        let daily = |model: &str, via: &str| {
            let v = get_daily(&stats, "svc1", "", "svc1", &date, &date, model, via).unwrap();
            let row = &v["daily"][0];
            (
                row["requests"].as_i64().unwrap(),
                row["tokens"].as_i64().unwrap(),
            )
        };

        // 空 via + 空模型 = 全量 5 条（与「全部」视图口径一致）
        assert_eq!(daily("", "").0, 5, "空过滤应统计全部记录");
        // via=entry 只算入口的 3 条，token 也只含入口记录
        assert_eq!(daily("", "entry").0, 3, "日历应只统计入口转发流量");
        assert_eq!(daily("", "entry").1, 3 * 110, "入口口径的 token 也不含直连");
        // 模型过滤在日历上生效（全量与入口作用域都减半/收窄）
        assert_eq!(daily("m1", "").0, 3, "模型过滤应作用于全量日历");
        assert_eq!(daily("m2", "").0, 2);
        // 两个维度叠加：入口 + m1
        assert_eq!(daily("m1", "entry").0, 2, "via 与模型过滤应同时生效");
        // 不存在的模型：区间内每天归零，但不报错
        assert_eq!(daily("nope", "").0, 0);
        // 过滤条件不同 → 缓存键不同：上面连续多次调用若串槽会互相污染，
        // 这里的断言结果即证明缓存按 (model, via) 分区
        assert_eq!(daily("", "").0, 5, "回到全量口径不应命中入口槽位");

        let _ = fs::remove_dir_all(&dir);
    }

    /// 实时列表（get_live）先按作用域过滤、再截断最近 80 条：
    /// 入口流量稀疏（100 条直连 + 3 条入口，且直连时间更新）时仍必须返回那 3 条。
    /// 修复前列表先截断后过滤（或由前端在截断后的结果上再按 via 过滤），
    /// 这 3 条会被更新更近的直连记录挤出 80 条窗口，列表恒为空。
    #[test]
    fn get_live_filters_before_truncating() {
        let dir = std::env::temp_dir().join(format!("o2a_live_scope_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("cache_stats")).unwrap();
        let now = chrono::Local::now();
        let date = now.format("%Y-%m-%d").to_string();
        let hour = now.format("%H").to_string();
        let rec = |model: &str, ts: &str, entry: bool| {
            let mut v = json!({
                "timestamp": ts.to_string(),
                "service": "svc1",
                "model": model,
                "input_tokens": 100,
                "cache_read_tokens": 0,
                "cache_write_tokens": 0,
                "output_tokens": 10,
                "cost": 0.01,
            });
            if entry {
                v["via"] = json!("entry");
                v["entry_id"] = json!("svc-entry");
            }
            format!("{}\n", serde_json::to_string(&v).unwrap())
        };
        let mut jsonl = String::new();
        // 稀疏入口流量：时间更早，且只有 3 条
        jsonl.push_str(&rec("m1", &format!("{date}T{hour}:00:01"), true));
        jsonl.push_str(&rec("m1", &format!("{date}T{hour}:00:02"), true));
        jsonl.push_str(&rec("m2", &format!("{date}T{hour}:00:03"), true));
        // 100 条直连：时间全部晚于入口记录，按时间倒序正好占满最近 80 条
        for i in 0..100 {
            let minute = i / 60 + 1; // 01 / 02 分钟
            let sec = i % 60;
            jsonl.push_str(&rec(
                "m1",
                &format!("{date}T{hour}:{minute:02}:{sec:02}"),
                false,
            ));
        }
        fs::write(dir.join("cache_stats").join(format!("{date}.jsonl")), jsonl).unwrap();
        fs::write(
            dir.join("config.json"),
            json!({
                "cache_stats_dir": "cache_stats",
                "entry": {"enabled": true, "port": 11010},
                "services": [{"id": "svc-x", "comment": "svc1", "listen_address": 11011, "model": "m1"}],
            })
            .to_string(),
        )
        .unwrap();
        let stats = dir.join("cache_stats");
        let live = |model: &str, via: &str| {
            get_live(&stats, "svc1", "", "svc1", model, via).unwrap()["records"]
                .as_array()
                .unwrap()
                .clone()
        };

        // 全部作用域：只有最近 80 条直连（截断仍在过滤之后生效）
        assert_eq!(live("", "").len(), 80, "全量作用域仍截断到最近 80 条");
        // 入口作用域：3 条稀疏入口记录必须全部返回（修复前这里会是 0）
        let entry = live("", "entry");
        assert_eq!(
            entry.len(),
            3,
            "入口流量稀疏时不能被截断窗口挤掉: {}",
            entry.len()
        );
        assert!(
            entry.iter().all(|r| r["entry_id"] == "svc-entry"),
            "返回项应全部是入口记录"
        );
        // 时间是倒序（最新在前）
        assert_eq!(entry[0]["timestamp"], format!("{date}T{hour}:00:03"));
        // 模型过滤叠加：入口 + m1 = 2 条
        let entry_m1 = live("m1", "entry");
        assert_eq!(entry_m1.len(), 2, "模型过滤应在入口作用域内生效");
        // 模型过滤单独生效：全量里 m2 只有 1 条（那 1 条入口记录）
        assert_eq!(live("m2", "").len(), 1);
        // 查询目标本身就是入口（显示名）时同样归一为入口维度，无需前端再过滤
        let by_entry_name = get_live(&stats, "聚合", "", "聚合", "", "").unwrap()["records"]
            .as_array()
            .unwrap()
            .len();
        assert_eq!(by_entry_name, 3, "入口显示名应等价于 via=entry");

        let _ = fs::remove_dir_all(&dir);
    }

    /// free_quota 跨月计价夹具：月度额度 50 万 tokens、input 1 元/百万 tokens。
    /// 冲抵语义以引擎/o2a-pricing 为准（见 pricing/golden/cases.json 的 fq-* 用例）：
    /// ratio = min(1, 剩余额度 / 本条 tokens)，cost = 原始计价 × ratio，
    /// 即"累计用量越大 → 剩余额度越少 → ratio 越小 → 费用越低（额度用尽则为 0）"。
    /// 因此累计值取错会直接改变费用：这正是历史月必须按自身月份累计重放的原因。
    fn free_quota_pricing() -> Value {
        json!({
            "deepseek": {"models": {"deepseek-v4-flash": {
                "free_quota": 500_000,
                "tiers": [{"input": 1, "output": 2}]
            }}}
        })
    }

    /// cumulative_tier 夹具：累计 ≤ 50 万 tokens 的第一档 input 价为 0
    /// （等价于"当月前 50 万 tokens 免费"），超过后按 1 元/百万 tokens 计价。
    /// 累计为 0 时全部记录都会落到"免费"档 → 历史月被冲抵成 0。
    fn cumulative_tier_pricing() -> Value {
        json!({
            "deepseek": {"models": {"tier-flash": {
                "tiers": [{"input": 1, "output": 2}],
                "modifiers": [{
                    "type": "cumulative_tier",
                    "period": "month",
                    "tiers": [
                        {"upto": 500_000, "override": {"input": 0}},
                        {"upto": null, "override": {"input": 1}}
                    ]
                }]
            }}}
        })
    }

    /// 写统计目录（cache_stats 子目录 + pricing.json/config.json），
    /// records = [(日期, HH:MM, input_tokens)]，同一天的记录按给定顺序写入同一 jsonl。
    fn write_stats_fixture(
        tag: &str,
        pricing: &Value,
        model: &str,
        records: &[(&str, &str, i64)],
    ) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("o2a_stats_cum_{tag}_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("cache_stats")).unwrap();
        fs::write(dir.join("pricing.json"), pricing.to_string()).unwrap();
        fs::write(
            dir.join("config.json"),
            json!({
                "cache_stats_dir": "cache_stats",
                "services": [{"comment": "svc1", "model": model}]
            })
            .to_string(),
        )
        .unwrap();
        // 按日期归并：一个日期一个 jsonl 文件
        let mut by_day: BTreeMap<String, String> = BTreeMap::new();
        for (date, hhmm, input) in records {
            let rec = json!({
                "timestamp": format!("{date}T{hhmm}:00"),
                "service": "svc1",
                "model": model,
                "input_tokens": input,
                "cache_read_tokens": 0,
                "cache_write_tokens": 0,
                "output_tokens": 0,
            });
            by_day
                .entry((*date).to_string())
                .or_default()
                .push_str(&format!("{}\n", serde_json::to_string(&rec).unwrap()));
        }
        for (date, body) in by_day {
            fs::write(dir.join("cache_stats").join(format!("{date}.jsonl")), body).unwrap();
        }
        dir
    }

    /// (今天, 上一个月的某一天)：取上月最后一天，跨月区间只需这一天即可覆盖上月。
    /// 若今天是 1 号，上月最后一天就是昨天，仍然是不同的月份。
    fn today_and_prev_month_day() -> (NaiveDate, NaiveDate) {
        let today = chrono::Local::now().date_naive();
        let first = today.with_day(1).unwrap_or(today);
        (today, first - chrono::Duration::days(1))
    }

    fn assert_cost(v: &Value, want: f64, msg: &str) {
        let got = v["cost"].as_f64().unwrap_or(f64::NAN);
        assert!(
            (got - want).abs() < 1e-9,
            "{msg}（期望 {want}，实际 {got}）"
        );
    }

    fn query(stats: &Path, range: &str, start: Option<&str>, end: Option<&str>) -> Value {
        get_stats(stats, "svc1", "", "svc1", range, start, end, "", "").unwrap()
    }

    #[test]
    fn free_quota_replay_uses_each_record_own_month() {
        // 历史月必须用"该记录所属月份"的累计重放计价，而不是当前月的累计（历史月取不到
        // 累计时按 0 处理，会把每条历史记录都当成当月第一条）。
        // 上月两条记录（额度 50 万 tokens、input 1 元/百万）：
        //   第 1 条 30 万：累计 0 → ratio = min(1, 50/30) = 1 → 0.3
        //   第 2 条 40 万：累计 30 万 → ratio = 20/40 = 0.5 → 0.4 × 0.5 = 0.2
        // 修复后合计 0.3 + 0.2 = 0.5；
        // 修复前（历史月一律 None → 累计 0）：第 2 条 ratio = min(1, 50/40) = 1 → 0.4，
        // 合计 0.7，历史月费用被算高（且与引擎写侧不一致）。
        let (today, prev) = today_and_prev_month_day();
        let prev_s = prev.format("%Y-%m-%d").to_string();
        let today_s = today.format("%Y-%m-%d").to_string();
        let dir = write_stats_fixture(
            "history",
            &free_quota_pricing(),
            "deepseek-v4-flash",
            &[
                (prev_s.as_str(), "10:00", 300_000),
                (prev_s.as_str(), "11:00", 400_000),
            ],
        );
        let stats = dir.join("cache_stats");

        // 上月区间：必须按上月自身的累计重放
        let lm = query(&stats, "lastmonth", None, None);
        assert_eq!(lm["rangeAgg"]["requests"], 2);
        let lm_cost = lm["rangeAgg"]["cost"].as_f64().unwrap();
        assert!(lm_cost > 0.0, "上月费用应大于 0，实际 {lm_cost}");
        assert_cost(
            &lm["rangeAgg"],
            0.5,
            "上月总费用应为两条各自正确计价之和 0.3 + 0.2（修复前 0.7）",
        );

        // 跨月自定义区间（上月最后一天 + 今天）：今天没有记录，总费用仍等于上月求和
        let cross = query(&stats, "custom", Some(&prev_s), Some(&today_s));
        assert_eq!(cross["rangeAgg"]["requests"], 2);
        assert_cost(
            &cross["rangeAgg"],
            0.5,
            "跨月区间应复用上月累计计价（修复前 0.7）",
        );
        // 逐日序列里上月那天必须带出同一费用（前端图表与区间汇总同口径）
        let series = cross["series"].as_array().unwrap();
        assert_eq!(series.len(), 2);
        assert_cost(&series[0], 0.5, "上月日期在逐日序列中的费用");
        assert_cost(&series[1], 0.0, "今天无记录的日期费用为 0");

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn free_quota_replay_keeps_months_independent() {
        // 各月累计不得互相污染：
        //   上月两条 30 万 + 40 万 → 0.3 + 0.2 = 0.5（修复前：0.3 + 0.4 = 0.7）
        //   本月一条 60 万 → 本月累计 0 → ratio = 50/60 → 0.6 × 5/6 = 0.5
        // 跨月区间合计应为 0.5 + 0.5 = 1.0（修复前 0.7 + 0.5 = 1.2）。
        // 若把各月合并成一份累计（错误做法）：本月记录会吃到上月的 70 万累计
        //   → 剩余额度 0 → ratio 0 → 本月 0.0，合计只剩 0.5，与本用例的 1.0 明显不同。
        let (today, prev) = today_and_prev_month_day();
        let prev_s = prev.format("%Y-%m-%d").to_string();
        let today_s = today.format("%Y-%m-%d").to_string();
        let dir = write_stats_fixture(
            "cross_month",
            &free_quota_pricing(),
            "deepseek-v4-flash",
            &[
                (prev_s.as_str(), "10:00", 300_000),
                (prev_s.as_str(), "11:00", 400_000),
                (today_s.as_str(), "12:00", 600_000),
            ],
        );
        let stats = dir.join("cache_stats");

        // 上单单月查询：0.5（修复前 0.7）
        let lm = query(&stats, "lastmonth", None, None);
        assert_cost(&lm["rangeAgg"], 0.5, "上月独立计价");
        // 本月单月查询：0.5（不受上月 70 万累计影响；被污染则为 0.0）
        let m = query(&stats, "month", None, None);
        assert_cost(&m["rangeAgg"], 0.5, "本月独立计价");
        assert_cost(&m["month"], 0.5, "顶部本月 KPI 的本月费用");

        // 跨月自定义区间：两个月各自的费用相加
        let cross = query(&stats, "custom", Some(&prev_s), Some(&today_s));
        assert_eq!(cross["rangeAgg"]["requests"], 3);
        assert_cost(
            &cross["rangeAgg"],
            1.0,
            "跨月总费用应为上月 0.5 + 本月 0.5（修复前 1.2；各月合并成一份累计则 0.5）",
        );
        let series = cross["series"].as_array().unwrap();
        assert_eq!(series.len(), 2);
        assert_cost(&series[0], 0.5, "跨月区间中上月当天的费用");
        assert_cost(&series[1], 0.5, "跨月区间中本月当天的费用");

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn cumulative_tier_replay_uses_each_record_own_month() {
        // 同一条累计口径也决定 cumulative_tier 的档位：历史月累计取 0 时，
        // 所有历史记录都落在"前 50 万 tokens 免费"的第一档 → 历史月被冲抵成 0。
        // 上月两条记录：60 万（累计 0 → 免费档 → 0.0）与 10 万（累计 60 万 → 1 元/百万 → 0.1）。
        // 修复后合计 0.1 > 0；修复前两条都按累计 0 落免费档 → 0.0。
        let (today, prev) = today_and_prev_month_day();
        let prev_s = prev.format("%Y-%m-%d").to_string();
        let today_s = today.format("%Y-%m-%d").to_string();
        let dir = write_stats_fixture(
            "tier",
            &cumulative_tier_pricing(),
            "tier-flash",
            &[
                (prev_s.as_str(), "10:00", 600_000),
                (prev_s.as_str(), "11:00", 100_000),
            ],
        );
        let stats = dir.join("cache_stats");

        let lm = query(&stats, "lastmonth", None, None);
        assert_eq!(lm["rangeAgg"]["requests"], 2);
        let lm_cost = lm["rangeAgg"]["cost"].as_f64().unwrap();
        assert!(
            lm_cost > 0.0,
            "历史月不应被累计档位全额冲抵成 0（修复前为 0.0），实际 {lm_cost}"
        );
        assert_cost(
            &lm["rangeAgg"],
            0.1,
            "上月总费用应为 0.0 + 0.1（修复前 0.0）",
        );

        let cross = query(&stats, "custom", Some(&prev_s), Some(&today_s));
        assert_cost(&cross["rangeAgg"], 0.1, "跨月区间沿用上月自身的累计档位");

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn current_month_replay_unchanged() {
        // 回归对照：只有当前月数据时，修复前后完全一致（当前月原本就走月份累计，
        // 修复只是把该月份改由按月的懒建表提供）。
        // 本月两条 30 万 + 40 万：ratio 1 与 0.5 → 0.3 + 0.2 = 0.5。
        let (today, _prev) = today_and_prev_month_day();
        let today_s = today.format("%Y-%m-%d").to_string();
        let dir = write_stats_fixture(
            "current_only",
            &free_quota_pricing(),
            "deepseek-v4-flash",
            &[
                (today_s.as_str(), "10:00", 300_000),
                (today_s.as_str(), "11:00", 400_000),
            ],
        );
        let stats = dir.join("cache_stats");

        let t = query(&stats, "today", None, None);
        assert_eq!(t["rangeAgg"]["requests"], 2);
        assert_cost(&t["rangeAgg"], 0.5, "今日区间费用（修复前后一致）");
        assert_cost(&t["today"], 0.5, "今日 KPI 费用（修复前后一致）");

        let m = query(&stats, "month", None, None);
        assert_cost(&m["rangeAgg"], 0.5, "本月区间费用（修复前后一致）");
        assert_cost(&m["month"], 0.5, "顶部本月 KPI 费用（修复前后一致）");

        // 上月无数据：区间为空、费用 0
        let lm = query(&stats, "lastmonth", None, None);
        assert_eq!(lm["rangeAgg"]["requests"], 0);
        assert_cost(&lm["rangeAgg"], 0.0, "上月无数据时的费用");

        let _ = fs::remove_dir_all(&dir);
    }
}
