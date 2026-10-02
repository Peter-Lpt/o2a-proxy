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
            // token 速率口径：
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
/// 解析交给 o2a-config（与引擎同一份规则，id/name 缺省回退也一致），这里只收敛成
/// 「id → 显示名」；name 为空的账号不参与匹配。
fn load_account_aliases(stats_dir: &Path) -> BTreeMap<String, String> {
    o2a_config::load_accounts_at(&find_up(stats_dir, "config.json"))
        .into_iter()
        .filter(|a| !a.name.is_empty())
        .map(|a| (a.id, a.name))
        .collect()
}

/// 参考 pricing 模块：按当前 pricing.json 重算单次请求费用。
/// 历史记录写入时可能缺少 cost 或定价表后补，读取时统一重算，保证口径一致。
/// ：解析与求值委托 pricing 模块（v1 兼容映射在模块内，行为不变，
/// 期望值由 Python 实现算好，Rust 侧跑同一份 golden fixtures）。
/// no_cost（订阅制，如 opencode token/code plan）时直接返回 0，不按 token 计价。
/// account_name 是记录自带的显示名快照（account 是 id）；两者都参与账号键序。
fn recalc_cost(
    model: &str,
    input: i64,
    read: i64,
    write: i64,
    output: i64,
    pricing: &Value,
    account: &str,
    account_name: &str,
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
    // 账号键序：id 优先，显示名兜底（v1 accounts 段两种键都合法）。
    // 显示名必须先取记录里的快照：配置里的名字是"当前名"，账号改名或删号后
    // 就对不上按显示名配的覆盖价，桌面统计会与引擎 /stats 算出不同金额。
    let mut keys: Vec<String> = Vec::new();
    if !account.is_empty() {
        keys.push(account.to_string());
        let name = if !account_name.is_empty() {
            account_name
        } else {
            aliases.get(account).map(String::as_str).unwrap_or("")
        };
        if !name.is_empty() {
            keys.push(name.to_string());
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

/// 服务侧计价口径：读取端重算 cost 与前端决定是否展示费用都用它。
///
/// 与 `id_names` 从**同一次** config.json 只读解析派生：逐日读取不再各读一遍配置
/// （查一个月旧实现约 56 次），服务计价口径与 id 映射也不会读到互相撕裂的两份快照。
/// （账号别名是另一份视图，见 `load_account_aliases`。）
struct ServicePricing {
    /// 配置里的服务条数（不含聚合入口 —— 它不是用户意义上的"服务"）
    total: usize,
    /// 其中不计价（订阅制 / free / none）的条数
    no_cost_count: usize,
    /// 不计价服务的显示名（与记录里的 `service` 同一口径 = Service::name）
    no_cost_names: BTreeSet<String>,
    /// 服务 id → 当前显示名（含聚合入口）：带 service_id 的历史记录在读取层按它归一化，
    /// 服务改名后统计不丢。放在这里只为与计价口径共用一次解析。
    id_names: BTreeMap<String, String>,
}

impl ServicePricing {
    /// 用只读加载器读配置：统计查询顺带改写用户的 config.json（service_ids 惰性写回）
    /// 是不可接受的副作用，因此不能用 `load_config_at`。
    fn load(stats_dir: &Path) -> Self {
        let services = o2a_config::load_config_readonly_at(&find_up(stats_dir, "config.json"));
        let mut total = 0usize;
        let mut no_cost_count = 0usize;
        let mut no_cost_names = BTreeSet::new();
        let mut id_names = BTreeMap::new();
        for s in &services {
            if !s.id.is_empty() && !s.name.is_empty() {
                id_names.insert(s.id.clone(), s.name.clone());
            }
            // 聚合入口不是用户意义上的"服务"：把它算进 total，纯订阅制配置就会被
            // 误判成"存在按量服务"，前端冒出一排恒 ¥0.00（legacy 顶层 entry 块正是
            // 这种配置）。入口也不参与 no-cost 计数，两侧必须同一批服务。
            if s.is_entry() {
                continue;
            }
            total += 1;
            // 不计价 = 按量（token）以外的订阅制 / free；字符串 "none" 在加载期已归一到
            // 订阅制，所以这里只看归一化后的 mode，不再自己解析 pricing 原值。
            if s.pricing_mode != o2a_config::PricingMode::Token {
                no_cost_count += 1;
                no_cost_names.insert(s.name.clone());
            }
        }
        Self {
            total,
            no_cost_count,
            no_cost_names,
            id_names,
        }
    }

    /// 服务 id → 当前显示名（含聚合入口），供 `read_records` 归一化历史记录。
    fn id_names(&self) -> &BTreeMap<String, String> {
        &self.id_names
    }

    /// 记录层判定：这个名字的服务是否不计价
    fn is_no_cost(&self, name: &str) -> bool {
        self.no_cost_names.contains(name)
    }

    /// 前端「是否展示费用」：具体服务看它自身；全部视图看是否存在任一按量服务
    fn show_cost(&self, service: &str) -> bool {
        if service.is_empty() {
            self.total == 0 || self.no_cost_count < self.total
        } else {
            !self.is_no_cost(service)
        }
    }
}

/// `free_quota` / `cumulative_tier` 的月累计（按账号口径）。
///
/// 口径 = **按追加顺序排在本条之前的当月用量**：文件名（日期）字典序升序、文件内行序；
/// 不再用时间戳做先后判定 —— 时间戳只有秒精度，同一秒内的多条会互不可见，
/// 突发并发时累计偏小、额度少冲抵（费用偏高）。
///
/// 本结构只负责"月内更早日期文件的 token 种子"；同一天内的先后由读取方按行序累加，
/// 因此缓存键只需月份，与具体日期无关。
pub struct MonthCum {
    month: String,
    /// account → [(日期, 该日 tokens)]（日期升序）
    per_day: std::collections::HashMap<String, Vec<(String, f64)>>,
}

impl MonthCum {
    /// 该账号在 `date` 之前（不含当日）的当月 tokens 合计。
    pub fn seed_before(&self, account: &str, date: &str) -> f64 {
        match self.per_day.get(account) {
            Some(days) => days
                .iter()
                .take_while(|(d, _)| d.as_str() < date)
                .map(|(_, t)| *t)
                .sum(),
            None => 0.0,
        }
    }
}

/// 从当月 jsonl 构建 MonthCum：按 (账号, 文件日期) 汇总当日 tokens，
/// 供读取方取"更早日期"的种子（当日内部按行序累加）。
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
        // 日期取自文件名（YYYY-MM-DD.jsonl）：追加顺序就是文件名字典序
        let date = name.trim_end_matches(".jsonl").to_string();
        for line in s.lines() {
            let Ok(rec) = serde_json::from_str::<Value>(line.trim()) else {
                continue;
            };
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
            per_acc.entry(acc).or_default().push((date.clone(), tokens));
        }
    }
    // 按 (账号, 日期) 聚合：读取方用 seed_before(账号, 当日) 拿"更早日期"的种子，
    // 当日内部再按行序累加。
    let mut per_day: std::collections::HashMap<String, std::collections::BTreeMap<String, f64>> =
        Default::default();
    for (acc, list) in per_acc {
        for (date, tokens) in list {
            *per_day
                .entry(acc.clone())
                .or_default()
                .entry(date)
                .or_insert(0.0) += tokens;
        }
    }
    let per_day = per_day
        .into_iter()
        .map(|(acc, days)| (acc, days.into_iter().collect::<Vec<_>>()))
        .collect();
    MonthCum {
        month: month_prefix.to_string(),
        per_day,
    }
}

/// 读取某天原始记录，并统一按当前定价重算 cost 字段。
/// 记录层归一化：带 service_id 的记录把 service 改写为当前显示名（id → comment），
/// 使 matches_service / no_cost / by_service 全部按当前名匹配，改名后历史统计不丢。
/// id_names / service_pricing 都由调用方在循环外从同一份配置算好传入：本函数按天调用，
/// 若在这里读配置，一次跨月查询会读几十遍（且每遍都是"上溯 + 整份解析"）。
/// month_cum：当月累计（free_quota / 档位冲抵），当日的先后由本函数按行序累加。
fn read_records(
    stats_dir: &Path,
    date_str: &str,
    pricing: &Value,
    aliases: &BTreeMap<String, String>,
    id_names: &BTreeMap<String, String>,
    service_pricing: &ServicePricing,
    month_cum: Option<&MonthCum>,
) -> Vec<Value> {
    let p = stats_dir.join(format!("{date_str}.jsonl"));
    let Ok(s) = std::fs::read_to_string(&p) else {
        return Vec::new();
    };
    // 每账号的"截至当前行之前"的当月累计：初值 = 更早日期文件的种子，随后按行序累加
    let mut running: std::collections::HashMap<String, f64> = Default::default();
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
            // 记录自带的账号显示名快照：配置里的名字可能已经被改名/删除，
            // 快照不会变，价目表按显示名配的覆盖价据此命中（与引擎写侧同口径）。
            let account_name = rec
                .get("account_name")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            let ts = rec["timestamp"].as_str().unwrap_or("").to_string();
            // 计价口径：记录里的快照优先（账号直达等合成单元不在 services[] 里，
            // 只按服务名判定会把订阅制账号的费用按量重算），缺失时回退旧口径。
            let no_cost = rec
                .get("no_cost")
                .and_then(|v| v.as_bool())
                .unwrap_or_else(|| {
                    rec["service"]
                        .as_str()
                        .map(|s| service_pricing.is_no_cost(s))
                        .unwrap_or(false)
                });
            // 累计取"本条之前"的值：种子（更早日期）+ 当日已累加的部分；
            // 用完再把本条 tokens 计入，供同一文件后续记录使用。
            let in_month = month_cum
                .map(|m| date_str.len() >= 7 && &date_str[..7] == &m.month)
                .unwrap_or(false);
            let cum = if in_month {
                *running.entry(account.clone()).or_insert_with(|| {
                    month_cum
                        .map(|m| m.seed_before(&account, date_str))
                        .unwrap_or(0.0)
                })
            } else {
                0.0
            };
            let rec_tokens = (input + read + write + output) as f64;
            if in_month {
                *running.entry(account.clone()).or_default() += rec_tokens;
            }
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
                &account_name,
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
/// service 是解析后的当前显示名，service_id 是前端原始入参（svc-xxx）：按 id 命中使服务
/// 改名后统计不丢，配置 id 被重新生成导致 id 失联的历史记录则由显示名兜底命中。
/// 两者都空 = 不过滤（“全部”视图）；只给 id（如查询入口 svc-entry）时按 id 过滤，
/// 不能当成“不过滤”，否则入口作用域会退化成全量。
fn matches_service(rec: &Value, service: &str, service_id: &str, primary: &str) -> bool {
    if service.is_empty() && service_id.is_empty() {
        return true;
    }
    if !service_id.is_empty() {
        if let Some(sid) = rec.get("service_id").and_then(|v| v.as_str()) {
            if !sid.is_empty() && sid == service_id {
                return true;
            }
        }
    }
    if service.is_empty() {
        return false;
    }
    match rec.get("service").and_then(|v| v.as_str()) {
        Some(s) => s == service,
        None => service == primary,
    }
}

/// 入口（聚合）身份（id, 显示名）。
///
/// 形状识别与字段兜底都委托 `proxy::entry_service`：入口在桌面端其余地方（启动、热重载、
/// 账号直达）读的是同一份实现，两处各写一遍必然漂移 —— 比如 `services[]` 里 `kind=entry`
/// 优先、回退顶层 `entry` 块、id/comment 缺省值，这里不再重复判断。
/// 没有入口配置时为 None。
fn load_entry_identity(dir: &Path) -> Option<(String, String)> {
    let cfg = read_json(&find_up(dir, "config.json"))?;
    let svc = crate::proxy::entry_service(&cfg)?;
    // entry_service 已把 id / comment 兜底成非空，这里的 unwrap_or 只是类型上的保险
    let id = svc
        .get("id")
        .and_then(Value::as_str)
        .unwrap_or(o2a_config::ENTRY_SERVICE_ID)
        .to_string();
    let name = svc
        .get("comment")
        .and_then(Value::as_str)
        .unwrap_or("聚合")
        .to_string();
    Some((id, name))
}

/// 查询目标是不是入口服务本身（显示名或稳定 id）。
/// 记录层不再有 `via` / 入口维度：经入口的流量直接记成 `service=聚合`（入口服务的
/// 显示名）与 `service_id=svc-entry`（入口服务的 id），所以入口就是普通服务的一行，
/// 这里只判断"当前查询目标指向入口"，用于决定聚合作用域下的费用卡显隐。
fn entry_selector_hit(dir: &Path, service: &str, service_id: &str) -> bool {
    let Some((eid, ename)) = load_entry_identity(dir) else {
        return false;
    };
    (!service_id.is_empty() && service_id == eid)
        || (!service.is_empty() && (service == ename || service == eid))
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
/// 入口流量本身就是 `service=聚合` 这条记录，与直连服务行平级：不再有
/// “成员行 + 其中经聚合 N”的子集关系，各行相加就是总量。
fn sum_by_service(records: &[Value], service: &str, service_id: &str, primary: &str) -> Vec<Value> {
    let mut map: BTreeMap<String, Agg> = BTreeMap::new();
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
        map.entry(svc).or_default().add_record(rec);
    }
    let mut out: Vec<Value> = map
        .into_iter()
        .map(|(name, agg)| {
            let mut v = agg.to_json();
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
/// 展示名优先取 config.json 的 accounts 映射，映射里没有（账号已删除）则回退
/// 记录自带的 account_name 快照，最后才是裸 id；缺失 account 的历史/直连记录
/// 回退到服务名，避免整行被丢掉但看不出归属。
fn sum_by_account(
    records: &[Value],
    aliases: &BTreeMap<String, String>,
    primary: &str,
) -> Vec<Value> {
    let mut map: BTreeMap<String, Agg> = BTreeMap::new();
    // 账号 → 记录里的显示名快照（每个账号取第一条非空值；同一账号的记录快照一致）
    let mut snapshots: BTreeMap<String, String> = BTreeMap::new();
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
        let name = rec
            .get("account_name")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim();
        if !name.is_empty() {
            snapshots
                .entry(key.clone())
                .or_insert_with(|| name.to_string());
        }
        map.entry(key).or_default().add_record(rec);
    }
    let mut out: Vec<Value> = map
        .into_iter()
        .map(|(id, agg)| {
            let mut v = agg.to_json();
            v["account"] = json!(id);
            v["accountName"] = json!(aliases
                .get(&id)
                .map(String::as_str)
                .filter(|n| !n.trim().is_empty())
                .map(str::to_string)
                .or_else(|| snapshots.get(&id).cloned())
                .unwrap_or_else(|| id.clone()));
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
) -> Result<Value, String> {
    // 缓存键：查询目标（名 + id）与过滤条件各占一槽，互不串味。
    // 入口已按普通服务查询（service/service_id 命中入口记录），不再有 via 维度。
    let key = format!(
        "{}|{}|{}|{}|{}|{}|{}|{}",
        dir.to_string_lossy(),
        service,
        service_id,
        primary,
        range,
        start.unwrap_or(""),
        end.unwrap_or(""),
        model
    );
    if let Some(cache) = &*STATS_CACHE.lock().unwrap() {
        if let Some(mut v) = cache.get(&key) {
            // 命中缓存时刷新时间戳，面板上“更新于”仍保持接近实时
            v["updatedAt"] = json!(chrono::Local::now().to_rfc3339());
            return Ok(v);
        }
    }
    let out = get_stats_impl(dir, service, service_id, primary, range, start, end, model)?;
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
) -> Result<Value, String> {
    let pricing = load_pricing(dir);
    let aliases = load_account_aliases(dir);
    // 服务计价口径 + 服务 id→名映射：一次读盘，循环外算好，逐日读取只做传递
    let service_pricing = ServicePricing::load(dir);
    // 当前查询目标是不是入口服务：决定费用卡按"入口聚合口径"还是"普通服务口径"判定
    let entry_scope = entry_selector_hit(dir, service, service_id);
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
            service_pricing.id_names(),
            &service_pricing,
            Some(month_cum),
        )
        .into_iter()
        // 服务选择统一判定；空 = 不过滤（"全部"视图）
        .filter(|r| matches_service(r, service, service_id, primary))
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
            service_pricing.show_cost(service)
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
) -> Result<Value, String> {
    // 缓存 key 带上日期：跨天时避免命中昨天日期的旧缓存（防御旧记录混入新列表）；
    // 同时带上 model：不同过滤条件的作用域必须各占一个槽，
    // 否则聚合视图与全部视图交替轮询会互相命中、列表口径来回跳。
    let today_str = chrono::Local::now().format("%Y-%m-%d").to_string();
    let key = format!(
        "{}|{}|{}|{}|{}|{}",
        dir.to_string_lossy(),
        service,
        service_id,
        primary,
        today_str,
        model
    );
    if let Some(cache) = &*LIVE_CACHE.lock().unwrap() {
        if let Some(v) = cache.get(&key) {
            return Ok(v);
        }
    }
    let out = get_live_impl(dir, service, service_id, primary, model)?;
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
) -> Result<Value, String> {
    let pricing = load_pricing(dir);
    let aliases = load_account_aliases(dir);
    let service_pricing = ServicePricing::load(dir);
    let today_str = chrono::Local::now().format("%Y-%m-%d").to_string();
    let month_cum = build_month_cum(dir, &today_str[..7]);
    // 按完整时间戳降序取最近 80 条：时间戳是 0 填充 ISO 字符串，字典序即时间序，
    // 不依赖 jsonl 行顺序（写进程时钟抖动/交错时依然严格按时间排序）；
    // 再按 timestamp 的日期段过滤：当天文件里可能残留跨天写入的旧时间戳记录
    // （写进程跨午夜/系统时钟回拨），实时列表只应展示当天。
    // 作用域过滤（服务选择 + 模型）必须发生在 truncate 之前：
    // 否则聚合入口这类稀疏流量会被更新的直连记录挤出最近 80 条，列表显示空、
    // 与同一作用域的 KPI 对不上。
    let mut records: Vec<Value> = read_records(
        &dir,
        &today_str,
        &pricing,
        &aliases,
        service_pricing.id_names(),
        &service_pricing,
        Some(&month_cum),
    )
    .into_iter()
    .filter(|r| {
        r["timestamp"]
            .as_str()
            .unwrap_or("")
            .starts_with(&today_str)
            && matches_service(r, service, service_id, primary)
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
/// model 与 get_stats 同一口径：日历格子的数字跟随当前模型过滤与服务作用域
/// （聚合作用域 = 入口服务那一行对应的记录），不再恒定取全量。
pub fn get_daily(
    dir: &Path,
    service: &str,
    service_id: &str,
    primary: &str,
    start: &str,
    end: &str,
    model: &str,
) -> Result<Value, String> {
    // 缓存键带上 model：不同过滤条件各自占槽，避免互相命中旧口径的结果
    let key = format!(
        "{}|{}|{}|{}|{}|{}|{}",
        dir.to_string_lossy(),
        service,
        service_id,
        primary,
        start,
        end,
        model
    );
    if let Some(cache) = &*DAILY_CACHE.lock().unwrap() {
        if let Some(v) = cache.get(&key) {
            return Ok(v);
        }
    }
    let pricing = load_pricing(dir);
    let aliases = load_account_aliases(dir);
    let service_pricing = ServicePricing::load(dir);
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
            service_pricing.id_names(),
            &service_pricing,
            Some(month_cum),
        );
        let mut req = 0usize;
        let mut cost = 0.0f64;
        // token 口径与顶部 KPI 一致：input + cache_read + output（不含 cache_write）
        let mut tokens = 0i64;
        for r in recs
            .iter()
            .filter(|r| matches_service(r, service, service_id, primary) && matches_model(r, model))
        {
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
        )
        .unwrap();
        let arr = dl["daily"].as_array().unwrap();
        assert_eq!(arr.len(), 2);
        assert_eq!(arr[1]["requests"], 3);
        // token 口径 = input + cache_read + output：每条 1000+400+200 = 1600，3 条共 4800
        assert_eq!(arr[1]["tokens"], 4800);

        let live = get_live(&dir.join("cache_stats"), "svc1", "", "svc1", "").unwrap();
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

        let live = get_live(&dir.join("cache_stats"), "svc1", "", "svc1", "").unwrap();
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
        )
        .unwrap();
        assert_eq!(all_sub["showCost"], false);
        assert_eq!(all_sub["today"]["cost"], 0.0);

        let _ = fs::remove_dir_all(&dir);
    }

    /// 全部视图的 showCost 用"服务条数"比，而不是"去重后的 no-cost 名字集合大小"，
    /// 且聚合入口不算服务。
    ///
    /// 旧口径拿 `services[]` 元素个数与去重名字集合比大小：两条同名 comment 的订阅制
    /// 服务、一条没写 comment 的订阅制服务、`services[]` 里的聚合入口，任一条都会把纯
    /// 订阅制配置误判成"存在按量服务"，前端冒出一排恒 ¥0.00。这里三种形状一次覆盖。
    #[test]
    fn show_cost_counts_services_not_deduped_names() {
        let dir = std::env::temp_dir().join(format!("o2a_showcost_test_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("cache_stats")).unwrap();

        // 纯订阅制：同名 comment 两条 + 不写 comment 一条 + services[] 里的聚合入口一条
        fs::write(
            dir.join("config.json"),
            json!({
                "cache_stats_dir": "cache_stats",
                "services": [
                    {"id": o2a_config::ENTRY_SERVICE_ID, "kind": "entry", "comment": "聚合",
                     "listen_address": 11010},
                    {"comment": "sub", "model": "m1", "pricing": "none"},
                    {"comment": "sub", "model": "m1", "pricing": "none"},
                    {"model": "m1", "pricing": "none"}
                ]
            })
            .to_string(),
        )
        .unwrap();
        let all_sub = get_stats(
            &dir.join("cache_stats"),
            "",
            "",
            "",
            "today",
            None,
            None,
            "",
        )
        .unwrap();
        assert_eq!(
            all_sub["showCost"], false,
            "全部订阅制（含同名/无名服务与聚合入口）时不应展示费用"
        );

        // 加一条按量服务：全部视图应显示费用
        fs::write(
            dir.join("config.json"),
            json!({
                "cache_stats_dir": "cache_stats",
                "services": [
                    {"id": o2a_config::ENTRY_SERVICE_ID, "kind": "entry", "comment": "聚合",
                     "listen_address": 11010},
                    {"comment": "sub", "model": "m1", "pricing": "none"},
                    {"comment": "paid", "model": "m1"}
                ]
            })
            .to_string(),
        )
        .unwrap();
        // 换 range 避开 get_stats 的短时缓存（缓存键含 range）
        let mixed = get_stats(
            &dir.join("cache_stats"),
            "",
            "",
            "",
            "month",
            None,
            None,
            "",
        )
        .unwrap();
        assert_eq!(mixed["showCost"], true, "存在按量服务时应展示费用");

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
        )
        .unwrap();
        assert_eq!(other["today"]["requests"], 0);

        let _ = fs::remove_dir_all(&dir);
    }

    /// 按账号视图：同一入口下的两个账号各自成行，请求数与金额按账号拆分正确。
    /// 新契约下经入口的流量记成 `service=聚合` + 真实转发账号，所以入口作用域的
    /// byAccount 就是这一行按账号拆开（聚合视图的口径不变）。
    #[test]
    fn by_account_splits_entry_traffic_per_account() {
        let dir = std::env::temp_dir().join(format!("o2a_stats_by_account_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("cache_stats")).unwrap();
        // 输入 1 元/百万 tokens：金额按账号可核对
        fs::write(
            dir.join("pricing.json"),
            json!({"deepseek": {"models": {"deepseek-v4-flash": {"tiers": [{"input": 1, "output": 2}]}}}})
                .to_string(),
        )
        .unwrap();

        let now = chrono::Local::now();
        let date = now.format("%Y-%m-%d").to_string();
        let hour = now.format("%H").to_string();
        let rec = |acc: &str, minute: &str, input: i64| {
            json!({
                "timestamp": format!("{date}T{hour}:{minute}:00"),
                "service": "聚合",
                "service_id": o2a_config::ENTRY_SERVICE_ID,
                "account": acc,
                "model": "deepseek-v4-flash",
                "input_tokens": input,
                "cache_read_tokens": 0,
                "cache_write_tokens": 0,
                "output_tokens": 0,
                "cost": 0.0
            })
        };
        fs::write(
            dir.join("cache_stats").join(format!("{date}.jsonl")),
            format!(
                "{}\n{}\n{}\n",
                serde_json::to_string(&rec("acc-1", "10", 0)).unwrap(),
                serde_json::to_string(&rec("acc-1", "11", 1_000_000)).unwrap(),
                serde_json::to_string(&rec("acc-2", "12", 500_000)).unwrap()
            ),
        )
        .unwrap();
        fs::write(
            dir.join("config.json"),
            json!({
                "cache_stats_dir": "cache_stats",
                "accounts": [
                    {"id": "acc-1", "name": "账号A"},
                    {"id": "acc-2", "name": "账号B"}
                ],
                "services": [{"id": o2a_config::ENTRY_SERVICE_ID, "comment": "聚合", "kind": "entry",
                              "listen_address": 11010}]
            })
            .to_string(),
        )
        .unwrap();

        // 入口作用域（按 id 查询，与前端聚合视图同路径）
        let stats = dir.join("cache_stats");
        let out = get_stats(
            &stats,
            "",
            o2a_config::ENTRY_SERVICE_ID,
            "",
            "today",
            None,
            None,
            "",
        )
        .unwrap();
        let rows = out["byAccount"].as_array().unwrap();
        assert_eq!(rows.len(), 2, "两个账号各一行: {rows:?}");
        assert_eq!(rows[0]["accountName"], "账号A", "请求量多的账号在前");
        assert_eq!(rows[0]["requests"], 2, "同账号的记录合并为一行");
        assert!(
            (rows[0]["cost"].as_f64().unwrap() - 1.0).abs() < 1e-9,
            "账号A 金额 = 1 元: {}",
            rows[0]["cost"]
        );
        assert_eq!(rows[1]["accountName"], "账号B");
        assert_eq!(rows[1]["requests"], 1);
        assert!(
            (rows[1]["cost"].as_f64().unwrap() - 0.5).abs() < 1e-9,
            "账号B 金额 = 0.5 元: {}",
            rows[1]["cost"]
        );
        // 账号拆分之和 = 入口那一行（按服务只有一行），互不重复
        assert_eq!(out["byService"].as_array().unwrap().len(), 1);
        assert_eq!(out["byService"][0]["service"], "聚合");
        assert_eq!(out["byService"][0]["requests"], 3);
        let sum_accounts: i64 = rows
            .iter()
            .map(|r| r["requests"].as_i64().unwrap_or(0))
            .sum();
        assert_eq!(sum_accounts, out["rangeAgg"]["requests"].as_i64().unwrap());

        let _ = fs::remove_dir_all(&dir);
    }

    /// 账号改名/删号后，按显示名配置的账号级覆盖价仍要命中：账号键序必须优先用
    /// 记录自带的 account_name 快照，而不是 config.json 里的当前名 —— 否则桌面统计
    /// 与引擎 /stats 会对同一批记录算出不同金额。附带覆盖账号已删除时
    /// byAccount 的 accountName 回退记录快照，而不是退化成裸 id。
    #[test]
    fn account_override_price_matches_record_name_snapshot_after_rename() {
        let dir = std::env::temp_dir().join(format!("o2a_stats_acc_rename_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("cache_stats")).unwrap();
        // 全局价 1 元/百万 tokens；账号级覆盖价 10 元/百万 tokens，键用的是**旧显示名**
        fs::write(
            dir.join("pricing.json"),
            json!({
                "deepseek": {"models": {"m-ren": {"tiers": [{"input": 1, "output": 0}]}}},
                "accounts": {"老名字": {"models": {"m-ren": {"tiers": [{"input": 10, "output": 0}]}}}}
            })
            .to_string(),
        )
        .unwrap();
        let now = chrono::Local::now();
        let date = now.format("%Y-%m-%d").to_string();
        let hour = now.format("%H").to_string();
        let rec = |acc: &str, name: &str, minute: &str| {
            json!({
                "timestamp": format!("{date}T{hour}:{minute}:00"),
                "service": "svc1",
                "account": acc,
                "account_name": name,
                "model": "m-ren",
                "upstream_model": "m-ren",
                "input_tokens": 1_000_000,
                "cache_read_tokens": 0,
                "cache_write_tokens": 0,
                "output_tokens": 0,
                "cost": 0.0
            })
        };
        fs::write(
            dir.join("cache_stats").join(format!("{date}.jsonl")),
            format!(
                "{}\n{}\n",
                serde_json::to_string(&rec("acc-1", "老名字", "10")).unwrap(),
                serde_json::to_string(&rec("acc-2", "已删除账号", "11")).unwrap()
            ),
        )
        .unwrap();
        // 配置里 acc-1 已改名为"新名字"，acc-2 已被删除
        fs::write(
            dir.join("config.json"),
            json!({
                "cache_stats_dir": "cache_stats",
                "accounts": [{"id": "acc-1", "name": "新名字"}],
                "services": [{"id": "svc-1", "comment": "svc1", "model": "m-ren"}]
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
        )
        .unwrap();
        let rows = out["byAccount"].as_array().unwrap();
        let row1 = rows.iter().find(|r| r["account"] == "acc-1").unwrap();
        assert!(
            (row1["cost"].as_f64().unwrap() - 10.0).abs() < 1e-9,
            "改名后仍应按记录快照命中覆盖价 10 元，实际 {}",
            row1["cost"]
        );
        assert_eq!(row1["accountName"], "新名字", "配置里有映射时展示当前名");
        let row2 = rows.iter().find(|r| r["account"] == "acc-2").unwrap();
        assert_eq!(
            row2["accountName"], "已删除账号",
            "账号已删除时展示名回退记录快照，而不是裸 id"
        );

        let _ = fs::remove_dir_all(&dir);
    }

    /// 入口行保留其余维度：按模型、按账号照常归并，记录自带的 account_name 快照不被改写；
    /// 同时 no_cost 快照优先于配置判定（订阅制记录费用恒 0，不按 token 重算）。
    #[test]
    fn entry_row_keeps_account_and_model_breakdown() {
        let dir = std::env::temp_dir().join(format!("o2a_entry_dims_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("cache_stats")).unwrap();
        fs::write(
            dir.join("pricing.json"),
            json!({"deepseek": {"models": {"deepseek-v4-flash": {"tiers": [{"input": 1, "output": 2}]}}}})
                .to_string(),
        )
        .unwrap();
        let now = chrono::Local::now();
        let date = now.format("%Y-%m-%d").to_string();
        let hour = now.format("%H").to_string();
        let rec = |acc: &str, acc_name: &str, model: &str, minute: &str, no_cost: bool| {
            let mut v = json!({
                "timestamp": format!("{date}T{hour}:{minute}:00"),
                "service": "聚合",
                "service_id": o2a_config::ENTRY_SERVICE_ID,
                "account": acc,
                "account_name": acc_name,
                "model": model,
                "upstream_model": model,
                "status": "ok",
                "input_tokens": 1_000_000,
                "output_tokens": 0,
                "cost": 0.0,
            });
            if no_cost {
                v["no_cost"] = json!(true);
            }
            format!("{}\n", serde_json::to_string(&v).unwrap())
        };
        // 订阅制账号两条（不同模型）+ 按量账号一条
        let mut jsonl = rec("acc-1", "oc-go", "deepseek-v4-flash", "10", true);
        jsonl.push_str(&rec("acc-1", "oc-go", "deepseek-v4-pro", "11", true));
        jsonl.push_str(&rec("acc-2", "acc-2", "deepseek-v4-flash", "12", false));
        fs::write(dir.join("cache_stats").join(format!("{date}.jsonl")), jsonl).unwrap();
        fs::write(
            dir.join("config.json"),
            json!({
                "cache_stats_dir": "cache_stats",
                "accounts": [
                    {"id": "acc-1", "name": "账号A"},
                    {"id": "acc-2", "name": "账号B"}
                ],
                "services": [{"id": o2a_config::ENTRY_SERVICE_ID, "comment": "聚合", "kind": "entry",
                              "listen_address": 11010}]
            })
            .to_string(),
        )
        .unwrap();

        let out = get_stats(
            &dir.join("cache_stats"),
            "聚合",
            "",
            "聚合",
            "today",
            None,
            None,
            "",
        )
        .unwrap();
        // 按模型：两个模型各一行，互不影响
        let models = out["byModel"].as_array().unwrap();
        assert_eq!(models.len(), 2, "入口行内按模型照常归并: {models:?}");
        // 按账号：acc-1 两条合并、acc-2 一条；金额按账号拆分
        let rows = out["byAccount"].as_array().unwrap();
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0]["account"], "acc-1");
        assert_eq!(rows[0]["accountName"], "账号A");
        assert_eq!(rows[0]["requests"], 2);
        assert_eq!(rows[1]["accountName"], "账号B");
        assert!(
            (rows[1]["cost"].as_f64().unwrap() - 1.0).abs() < 1e-9,
            "按量账号重算为 1 元: {}",
            rows[1]["cost"]
        );
        // no_cost 快照优先：订阅制两条保持 0 元，区间合计 = 按量那 1 元
        assert!(
            (out["rangeAgg"]["cost"].as_f64().unwrap() - 1.0).abs() < 1e-9,
            "订阅制记录应保持 0 元，实际 {}",
            out["rangeAgg"]["cost"]
        );
        // 记录自带的 account_name 快照保留（前端实时列表按它显示账号）
        let live = get_live(
            &dir.join("cache_stats"),
            "",
            o2a_config::ENTRY_SERVICE_ID,
            "聚合",
            "",
        )
        .unwrap();
        assert_eq!(live["records"][0]["account_name"], "acc-2");

        let _ = fs::remove_dir_all(&dir);
    }

    /// 没有入口配置（既不在 services[] 里也没顶层 entry 块）时，入口记录仍按
    /// service_id=svc-entry / service=聚合 被查询命中：入口是普通服务，不依赖配置声明。
    #[test]
    fn entry_scope_matches_without_entry_config() {
        let dir = std::env::temp_dir().join(format!("o2a_entry_noconf_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("cache_stats")).unwrap();
        let now = chrono::Local::now();
        let date = now.format("%Y-%m-%d").to_string();
        let hour = now.format("%H").to_string();
        let mut jsonl = String::new();
        for minute in ["10", "11"] {
            jsonl.push_str(&format!(
                "{}\n",
                serde_json::to_string(&json!({
                    "timestamp": format!("{date}T{hour}:{minute}:00"),
                    "service": "聚合",
                    "service_id": o2a_config::ENTRY_SERVICE_ID,
                    "account": "acc-1",
                    "model": "m1",
                    "input_tokens": 10,
                    "output_tokens": 1,
                    "cost": 0.0,
                }))
                .unwrap()
            ));
        }
        fs::write(dir.join("cache_stats").join(format!("{date}.jsonl")), jsonl).unwrap();
        fs::write(
            dir.join("config.json"),
            json!({"cache_stats_dir": "cache_stats", "services": []}).to_string(),
        )
        .unwrap();
        let stats = dir.join("cache_stats");

        let by_id = get_stats(
            &stats,
            "",
            o2a_config::ENTRY_SERVICE_ID,
            "",
            "today",
            None,
            None,
            "",
        )
        .unwrap();
        assert_eq!(by_id["rangeAgg"]["requests"], 2, "按 id 命中入口记录");
        let by_name = get_stats(&stats, "聚合", "", "聚合", "today", None, None, "").unwrap();
        assert_eq!(by_name["rangeAgg"]["requests"], 2, "按显示名命中入口记录");
        assert_eq!(by_id["rangeAgg"], by_name["rangeAgg"]);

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

    /// 按服务视图：入口流量就是「聚合」这一行，和直连服务行平级。
    /// 一批「入口 2 个账号 + 一个直连服务」的记录：聚合行 requests = 两个账号之和，
    /// 直连服务另起一行；各行相加 = 区间汇总（同一请求不会被入口行和成员行重复计入）。
    #[test]
    fn by_service_counts_entry_as_one_flat_row() {
        let dir = std::env::temp_dir().join(format!("o2a_entry_flat_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("cache_stats")).unwrap();
        let now = chrono::Local::now();
        let date = now.format("%Y-%m-%d").to_string();
        let hour = now.format("%H").to_string();
        // 入口记录：service / service_id 指向入口服务，account 是真实转发账号
        let entry_rec = |acc: &str, minute: &str| {
            json!({
                "timestamp": format!("{date}T{hour}:{minute}:00"),
                "service": "聚合",
                "service_id": o2a_config::ENTRY_SERVICE_ID,
                "account": acc,
                "model": "m1",
                "input_tokens": 100,
                "output_tokens": 10,
                "cost": 0.01,
            })
        };
        // 直连记录：service / service_id 指向成员服务自己
        let direct_rec = json!({
            "timestamp": format!("{date}T{hour}:20:00"),
            "service": "oc",
            "service_id": "svc-x",
            "account": "acc-9",
            "model": "m1",
            "input_tokens": 100,
            "output_tokens": 10,
            "cost": 0.01,
        });
        let jsonl = format!(
            "{}\n{}\n{}\n{}\n",
            serde_json::to_string(&entry_rec("acc-1", "10")).unwrap(),
            serde_json::to_string(&entry_rec("acc-1", "11")).unwrap(),
            serde_json::to_string(&entry_rec("acc-2", "12")).unwrap(),
            serde_json::to_string(&direct_rec).unwrap(),
        );
        fs::write(dir.join("cache_stats").join(format!("{date}.jsonl")), jsonl).unwrap();
        fs::write(
            dir.join("config.json"),
            json!({
                "cache_stats_dir": "cache_stats",
                "services": [
                    {"id": "svc-x", "comment": "oc", "account": "acc-9",
                     "listen_address": 11011, "model": "m1"},
                    {"id": o2a_config::ENTRY_SERVICE_ID, "comment": "聚合", "kind": "entry",
                     "listen_address": 11010}
                ],
            })
            .to_string(),
        )
        .unwrap();
        let stats = dir.join("cache_stats");

        // 「全部」视图：两个服务行，入口只占一行
        let all = get_stats(&stats, "", "", "", "today", None, None, "").unwrap();
        let rows = all["byService"].as_array().unwrap();
        assert_eq!(
            rows.len(),
            2,
            "入口与直连各占一行，不再合成额外行: {rows:?}"
        );
        let row_of = |name: &str| {
            rows.iter()
                .find(|r| r["service"] == name)
                .unwrap_or_else(|| panic!("缺少 {name} 行: {rows:?}"))
        };
        assert_eq!(row_of("聚合")["requests"], 3, "聚合行 = 入口两个账号之和");
        assert_eq!(row_of("聚合")["input"], 300);
        assert_eq!(row_of("oc")["requests"], 1, "直连服务另起一行");
        // entryRequests 是旧的双重口径字段：契约里已不存在
        assert!(
            rows.iter().all(|r| r.get("entryRequests").is_none()),
            "不应再有 entryRequests 叠加字段: {rows:?}"
        );
        // 卡头合计 = 各行之和，且等于区间汇总（不重复计数）
        let sum_rows: i64 = rows
            .iter()
            .map(|r| r["requests"].as_i64().unwrap_or(0))
            .sum();
        assert_eq!(sum_rows, 4, "各行之和 = 入口 3 + 直连 1");
        assert_eq!(
            all["rangeAgg"]["requests"], sum_rows,
            "区间汇总必须等于各行之和（旧口径下入口是成员行子集，会重复展示）"
        );

        // 聚合作用域：只有入口那一行（3 条），直连不含在内
        let entry = get_stats(
            &stats,
            "",
            o2a_config::ENTRY_SERVICE_ID,
            "",
            "today",
            None,
            None,
            "",
        )
        .unwrap();
        assert_eq!(entry["rangeAgg"]["requests"], 3);
        assert_eq!(entry["byService"].as_array().unwrap().len(), 1);
        assert_eq!(entry["byService"][0]["service"], "聚合");

        let _ = fs::remove_dir_all(&dir);
    }

    /// 入口按普通服务查询：查询目标写成入口 id（svc-entry）或显示名（聚合）结果一致；
    /// 入口流量不再落进成员服务那一行（直连服务只统计自己的记录）。
    #[test]
    fn entry_selector_accepts_id_and_display_name() {
        let dir = std::env::temp_dir().join(format!("o2a_entry_scope_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("cache_stats")).unwrap();
        let now = chrono::Local::now();
        let date = now.format("%Y-%m-%d").to_string();
        let hour = now.format("%H").to_string();
        let rec = |service: &str, service_id: &str, minute: &str, extra: Value| {
            let mut v = json!({
                "timestamp": format!("{date}T{hour}:{minute}:00"),
                "service": service,
                "service_id": service_id,
                "account": "acc-1",
                "account_name": "oc-go",
                "model": "m1",
                "upstream_model": "m1",
                "status": "ok",
                "input_tokens": 10,
                "output_tokens": 1,
                "cost": 0.0,
            });
            for (k, val) in extra.as_object().unwrap() {
                v[k] = val.clone();
            }
            format!("{}\n", serde_json::to_string(&v).unwrap())
        };
        let mut jsonl = String::new();
        // 入口两条：一条订阅制（no_cost 快照）一条按量，均由入口服务记账
        jsonl.push_str(&rec(
            "聚合",
            o2a_config::ENTRY_SERVICE_ID,
            "10",
            json!({"no_cost": true}),
        ));
        jsonl.push_str(&rec("聚合", o2a_config::ENTRY_SERVICE_ID, "11", json!({})));
        // 直连一条：成员服务自己
        jsonl.push_str(&rec("oc", "svc-x", "12", json!({})));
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
        let by_name = get_stats(&stats, "聚合", "", "聚合", "today", None, None, "").unwrap();
        assert_eq!(
            by_name["rangeAgg"]["requests"], 2,
            "入口显示名应只选中入口流量"
        );
        // 入口稳定 id
        let by_id = get_stats(
            &stats,
            "",
            o2a_config::ENTRY_SERVICE_ID,
            "",
            "today",
            None,
            None,
            "",
        )
        .unwrap();
        // 两种写法结果一致：汇总 / 按服务 / 按账号三处都对得上
        assert_eq!(
            by_id["rangeAgg"], by_name["rangeAgg"],
            "入口 id 与显示名等价"
        );
        assert_eq!(by_id["byService"], by_name["byService"]);
        assert_eq!(by_id["byAccount"], by_name["byAccount"]);
        assert_eq!(by_name["byService"].as_array().unwrap().len(), 1);
        assert_eq!(by_name["byService"][0]["service"], "聚合");
        // 入口记录不再落进成员服务行：直连服务只有它自己的那 1 条
        let by_svc = get_stats(&stats, "oc", "svc-x", "oc", "today", None, None, "").unwrap();
        assert_eq!(
            by_svc["rangeAgg"]["requests"], 1,
            "入口流量不再计入成员服务行"
        );
        // 费用卡：入口区间内存在非订阅制记录 → 显示（订阅制记录本身 cost 恒 0）
        assert_eq!(by_name["showCost"], true, "入口含按量记录时显示费用");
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

    /// 日历（get_daily）跟随当前作用域：服务选择与模型过滤在记录层生效，
    /// 数字与同一作用域的 KPI/图表一致；缓存键区分过滤条件，互不串槽。
    /// 聚合作用域取到的就是入口那一行（service=聚合）对应的记录，与直连无关。
    #[test]
    fn get_daily_follows_entry_scope_and_model() {
        let dir = std::env::temp_dir().join(format!("o2a_daily_scope_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("cache_stats")).unwrap();
        let now = chrono::Local::now();
        let date = now.format("%Y-%m-%d").to_string();
        let hour = now.format("%H").to_string();
        let rec = |service: &str, service_id: &str, model: &str, minute: &str| {
            json!({
                "timestamp": format!("{date}T{hour}:{minute}:00"),
                "service": service,
                "service_id": service_id,
                "model": model,
                "input_tokens": 100,
                "cache_read_tokens": 0,
                "cache_write_tokens": 0,
                "output_tokens": 10,
                "cost": 0.01,
            })
        };
        let mut jsonl = String::new();
        jsonl.push_str(&format!(
            "{}\n",
            serde_json::to_string(&rec("聚合", "svc-entry", "m1", "10")).unwrap()
        ));
        jsonl.push_str(&format!(
            "{}\n",
            serde_json::to_string(&rec("聚合", "svc-entry", "m1", "11")).unwrap()
        ));
        jsonl.push_str(&format!(
            "{}\n",
            serde_json::to_string(&rec("聚合", "svc-entry", "m2", "12")).unwrap()
        ));
        jsonl.push_str(&format!(
            "{}\n",
            serde_json::to_string(&rec("svc1", "svc-x", "m1", "13")).unwrap()
        ));
        jsonl.push_str(&format!(
            "{}\n",
            serde_json::to_string(&rec("svc1", "svc-x", "m2", "14")).unwrap()
        ));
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
        // (service, service_id, model) → (当日请求数, 当日 token)
        let daily = |svc: &str, sid: &str, model: &str| {
            let v = get_daily(&stats, svc, sid, "svc1", &date, &date, model).unwrap();
            let row = &v["daily"][0];
            (
                row["requests"].as_i64().unwrap(),
                row["tokens"].as_i64().unwrap(),
            )
        };

        // 全部作用域（前端「全部」= 空 service + 空 service_id）= 5 条
        assert_eq!(daily("", "", "").0, 5, "空过滤应统计全部记录");
        // 聚合作用域：入口 id 只算入口那 3 条，token 也只含入口记录
        assert_eq!(daily("", "svc-entry", "").0, 3, "日历应只统计入口那一行");
        assert_eq!(
            daily("", "svc-entry", "").1,
            3 * 110,
            "入口口径的 token 也不含直连"
        );
        // 显示名与 id 等价
        assert_eq!(daily("聚合", "", "").0, 3, "入口显示名与 id 等价");
        // 直连服务作用域：只有自己的 2 条
        assert_eq!(daily("svc1", "svc-x", "").0, 2);
        // 模型过滤在日历上生效（全量与入口作用域都收窄）
        assert_eq!(daily("", "", "m1").0, 3, "模型过滤应作用于全量日历");
        assert_eq!(daily("", "", "m2").0, 2);
        // 两个维度叠加：入口 + m1
        assert_eq!(
            daily("", "svc-entry", "m1").0,
            2,
            "服务与模型过滤应同时生效"
        );
        // 不存在的模型：区间内每天归零，但不报错
        assert_eq!(daily("", "", "nope").0, 0);
        // 过滤条件不同 → 缓存键不同：上面连续多次调用若串槽会互相污染，
        // 这里的断言结果即证明缓存按 (service, service_id, model) 分区
        assert_eq!(daily("", "", "").0, 5, "回到全量口径不应命中入口槽位");

        let _ = fs::remove_dir_all(&dir);
    }

    /// 实时列表（get_live）先按作用域过滤、再截断最近 80 条：
    /// 入口流量稀疏（100 条直连 + 3 条入口，且直连时间更新）时仍必须返回那 3 条。
    /// 修复前列表先截断后过滤（或由前端在截断后的结果上二次过滤），
    /// 这 3 条会被更新更近的直连记录挤出 80 条窗口，列表恒为空。
    #[test]
    fn get_live_filters_before_truncating() {
        let dir = std::env::temp_dir().join(format!("o2a_live_scope_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("cache_stats")).unwrap();
        let now = chrono::Local::now();
        let date = now.format("%Y-%m-%d").to_string();
        let hour = now.format("%H").to_string();
        // entry = 经入口的记录（service/service_id 指向入口服务）；否则为直连成员服务
        let rec = |model: &str, ts: &str, entry: bool| {
            let (service, service_id) = if entry {
                ("聚合", o2a_config::ENTRY_SERVICE_ID)
            } else {
                ("svc1", "svc-x")
            };
            serde_json::to_string(&json!({
                "timestamp": ts,
                "service": service,
                "service_id": service_id,
                "model": model,
                "input_tokens": 100,
                "cache_read_tokens": 0,
                "cache_write_tokens": 0,
                "output_tokens": 10,
                "cost": 0.01,
            }))
            .unwrap()
                + "\n"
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
        // (service, service_id, model) → 记录列表
        let live = |svc: &str, sid: &str, model: &str| {
            get_live(&stats, svc, sid, "svc1", model).unwrap()["records"]
                .as_array()
                .unwrap()
                .clone()
        };

        // 全部作用域：只有最近 80 条直连（截断仍在过滤之后生效）
        assert_eq!(live("", "", "").len(), 80, "全量作用域仍截断到最近 80 条");
        // 入口作用域：3 条稀疏入口记录必须全部返回（修复前这里会是 0）
        let entry = live("", o2a_config::ENTRY_SERVICE_ID, "");
        assert_eq!(
            entry.len(),
            3,
            "入口流量稀疏时不能被截断窗口挤掉: {}",
            entry.len()
        );
        assert!(
            entry.iter().all(|r| r["service"] == "聚合"),
            "返回项应全部是入口那一行的记录"
        );
        // 时间倒序（最新在前）
        assert_eq!(entry[0]["timestamp"], format!("{date}T{hour}:00:03"));
        // 模型过滤叠加：入口 + m1 = 2 条
        let entry_m1 = live("", o2a_config::ENTRY_SERVICE_ID, "m1");
        assert_eq!(entry_m1.len(), 2, "模型过滤应在入口作用域内生效");
        // 模型过滤单独生效：全量里 m2 只有 1 条（那 1 条入口记录）
        assert_eq!(live("", "", "m2").len(), 1);
        // 查询目标写成入口显示名时结果一致（不再依赖 via 维度）
        let by_entry_name = live("聚合", "", "").len();
        assert_eq!(by_entry_name, 3, "入口显示名与 id 等价");
        // 日历与实时列表在聚合作用域取到的是同一批记录：时间戳集合完全一致
        let day = get_daily(
            &stats,
            "",
            o2a_config::ENTRY_SERVICE_ID,
            "svc1",
            &date,
            &date,
            "",
        )
        .unwrap();
        assert_eq!(
            day["daily"][0]["requests"].as_i64().unwrap(),
            entry.len() as i64,
            "日历与实时列表在聚合作用域下口径一致"
        );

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

    /// 按日期从逐日序列里取费用：跨月区间的天数随"今天是几号"变化（今天不是 1 号时
    /// 上月末到今天会跨 3 天），所以断言不能写死序列长度或下标。
    fn series_cost(v: &Value, date: &str) -> f64 {
        let arr = v["series"].as_array().cloned().unwrap_or_default();
        arr.iter()
            .find(|e| e["date"].as_str() == Some(date))
            .map(|e| e["cost"].as_f64().unwrap_or(0.0))
            .unwrap_or_else(|| panic!("逐日序列里没有 {date}: {v}"))
    }

    fn assert_cost(v: &Value, want: f64, msg: &str) {
        let got = v["cost"].as_f64().unwrap_or(f64::NAN);
        assert!(
            (got - want).abs() < 1e-9,
            "{msg}（期望 {want}，实际 {got}）"
        );
    }

    fn query(stats: &Path, range: &str, start: Option<&str>, end: Option<&str>) -> Value {
        get_stats(stats, "svc1", "", "svc1", range, start, end, "").unwrap()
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
        assert_eq!(
            series_cost(&cross, &prev_s),
            0.5,
            "上月日期在逐日序列中的费用"
        );
        assert!(cross["series"].as_array().unwrap().len() >= 2);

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
        assert_eq!(
            series_cost(&cross, &prev_s),
            0.5,
            "跨月区间中上月当天的费用"
        );
        assert_eq!(
            series_cost(&cross, &today_s),
            0.5,
            "跨月区间中本月当天的费用"
        );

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

    /// 累计按"追加顺序"而不是时间戳：同一秒内的多条记录必须互相累计。
    ///
    /// 修复前用"时间戳严格早于本条"判定，同一秒的记录彼此看不见 → 累计恒为 0 →
    /// 剩余额度显得更多 → 额度少冲抵（费用偏高）。突发并发时最明显。
    #[test]
    fn month_quota_counts_same_second_records_in_file_order() {
        let today = chrono::Local::now().date_naive().to_string();
        // 4 条同一秒、各 400 tokens；额度 1000 → ratio 依次 1 / 1 / 0.5 / 0
        let records: Vec<(&str, &str, i64)> = vec![
            (today.as_str(), "10:00", 400),
            (today.as_str(), "10:00", 400),
            (today.as_str(), "10:00", 400),
            (today.as_str(), "10:00", 400),
        ];
        let pricing = json!({
            "deepseek": {"models": {"m-quota": {
                "free_quota": 1000,
                "tiers": [{"input": 1, "output": 2}]
            }}}
        });
        let dir = write_stats_fixture("same_second", &pricing, "m-quota", &records);
        let out = query(&dir.join("cache_stats"), "today", None, None);
        let raw = 400.0 * 1.0 / 1_000_000.0;
        let series: Vec<f64> = out["byModel"][0]["series"]
            .as_array()
            .map(|a| a.iter().map(|v| v.as_f64().unwrap_or(0.0)).collect())
            .unwrap_or_default();
        // 逐日序列只有今天一条：合计应当是 原价 + 原价 + 半价 + 0
        let want_total = raw + raw + raw * 0.5;
        assert!(
            (out["rangeAgg"]["cost"].as_f64().unwrap_or(0.0) - want_total).abs() < 1e-9,
            "同秒记录必须互相累计（修复前会得到 {}）: {}",
            raw * 4.0,
            out["rangeAgg"]["cost"]
        );
        let _ = series;
        let _ = fs::remove_dir_all(&dir);
    }

    /// 跨日种子：本月更早日期文件的用量要计进下一天的累计（同秒也要算）。
    #[test]
    fn month_quota_seeds_from_earlier_day_files() {
        let today = chrono::Local::now().date_naive();
        let yesterday = today - chrono::Duration::days(1);
        // 鲜见情况：今天是 1 号，昨天属于上个月 → 跳过（跨月本来就该从 0 开始）
        if yesterday.month() != today.month() {
            return;
        }
        let pricing = json!({
            "deepseek": {"models": {"m-quota": {
                "free_quota": 1000,
                "tiers": [{"input": 1, "output": 2}]
            }}}
        });
        let (y, t) = (yesterday.to_string(), today.to_string());
        let records: Vec<(&str, &str, i64)> = vec![
            (y.as_str(), "23:59", 800), // 昨天 800 → 今天再 400 时剩余 200 → 半价
            (t.as_str(), "00:00", 400),
        ];
        let dir = write_stats_fixture("day_seed", &pricing, "m-quota", &records);
        let out = query(&dir.join("cache_stats"), "today", None, None);
        let raw = 400.0 * 1.0 / 1_000_000.0;
        assert_cost(
            &out["rangeAgg"],
            raw * 0.5,
            "今天那条应带上昨天 800 的累计（剩余 200 → 半价）",
        );
        let _ = fs::remove_dir_all(&dir);
    }
}
