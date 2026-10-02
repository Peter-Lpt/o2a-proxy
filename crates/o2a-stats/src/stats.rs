//! CacheStats：记录（JSONL）、小时聚合、费用、清理。
//! 行为基准：Python o2a/stats.py（逐字段/逐分支对齐，差异见各处注释与
//! docs/rust-rewrite.md §8）。

use std::collections::HashMap;
use std::fs::{self, File, TryLockError};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use chrono::{DateTime, Local, Timelike};
use serde_json::{json, Map, Value};

use o2a_pricing::resolve_cost;

use crate::pyround::{py_round, thousands};

/// 单次请求 usage 输入（Anthropic 语义字段，缺省 0）。
#[derive(Debug, Clone, Copy, Default)]
pub struct Usage {
    pub input_tokens: i64,
    pub cache_read_input_tokens: i64,
    pub cache_creation_input_tokens: i64,
    pub output_tokens: i64,
}

impl Usage {
    /// 从 serde_json usage 对象构造（引擎侧 _convert_usage 产物；缺省 0）。
    pub fn from_value(v: &Value) -> Self {
        let get = |k: &str| v.get(k).and_then(|x| x.as_i64()).unwrap_or(0);
        Usage {
            input_tokens: get("input_tokens"),
            cache_read_input_tokens: get("cache_read_input_tokens"),
            cache_creation_input_tokens: get("cache_creation_input_tokens"),
            output_tokens: get("output_tokens"),
        }
    }
    fn is_empty(&self) -> bool {
        self.input_tokens == 0
            && self.cache_read_input_tokens == 0
            && self.cache_creation_input_tokens == 0
            && self.output_tokens == 0
    }
}

/// 构造参数（对齐 Python CacheStats.__init__；account_name 与 pricing_path 为
/// Rust 侧显式传入，Python 分别经 load_config 反查与 PROJECT_ROOT 定位）。
#[derive(Debug, Clone)]
pub struct CacheStatsConfig {
    pub stats_dir: PathBuf,
    pub retention_days: i64,
    pub service: String,
    pub service_id: String,
    /// 账号 id（计费 account_keys 首位）
    pub account: String,
    /// 账号显示名（计费 account_keys 次位回退）
    pub account_name: String,
    /// pricing_mode != "token" 时 true（订阅制/免费不记价格）
    pub no_cost: bool,
    /// pricing.json 路径；None → O2A_PRICING env → cwd/pricing.json
    pub pricing_path: Option<PathBuf>,
}

pub struct CacheStats {
    cfg: CacheStatsConfig,
    /// 对应 Python self._lock（record / get_summary 串行化）
    lock: Mutex<()>,
    pricing_cache: Mutex<Option<(PricingSig, Value)>>,
    /// 月累计文件前缀和缓存：**按月保留最近若干个月**。
    ///
    /// 长区间（"全部"/跨月自定义）会按月交替取用，单槽缓存会把另一个月反复丢掉重算；
    /// 每个条目只是当月文件路径与前缀和，很小，留几个月没有负担。
    month_cum_cache: Mutex<Vec<MonthCumCache>>,
    last_hour: Mutex<Option<String>>,
}

#[derive(Clone, Copy, PartialEq)]
struct PricingSig(u128, u64);

struct MonthCumCache {
    /// (月, 各文件 (路径, mtime 纳秒, size) 签名)
    key: (String, Vec<(PathBuf, i128, u64)>),
    /// 当月 JSONL 文件（文件名已按字典序排序）
    files: Vec<PathBuf>,
    /// 文件级前缀和：prefix[i] = 前 i 个文件里**本账号**的 tokens 之和（prefix[0] = 0）。
    /// 写侧取 last() 得"截至现在"的月累计；读侧取目标日期文件之前那一段做重放种子。
    prefix: Vec<i64>,
}

/// 记录的账号（缺失按空串，与写入侧的过滤口径一致）。
fn record_account(rec: &Value) -> &str {
    rec.get("account").and_then(|v| v.as_str()).unwrap_or("")
}

/// 一条记录的 4 类 token 之和（额度冲抵 / 累计口径：input + cache_read + cache_write + output）。
fn record_tokens(rec: &Value) -> i64 {
    let get = |k: &str| rec.get(k).and_then(|v| v.as_i64()).unwrap_or(0);
    get("input_tokens")
        + get("cache_read_tokens")
        + get("cache_write_tokens")
        + get("output_tokens")
}

/// 时间戳 → 自然月（`YYYY-MM`）。时间戳只用来定月份，不参与先后判定；
/// 格式不足 7 位时回退当前月（老调用方可能传空串）。
fn month_of_ts(ts: &str) -> String {
    if ts.len() >= 7 {
        ts[..7].to_string()
    } else {
        fmt_ts(now_local())[..7].to_string()
    }
}

fn pricing_path_resolve(explicit: Option<&Path>) -> PathBuf {
    if let Some(p) = explicit {
        return p.to_path_buf();
    }
    if let Ok(env) = std::env::var("O2A_PRICING") {
        let p = PathBuf::from(env.trim());
        if !p.as_os_str().is_empty() {
            return p;
        }
    }
    PathBuf::from("pricing.json")
}

fn now_local() -> DateTime<Local> {
    Local::now()
}

fn fmt_ts(dt: DateTime<Local>) -> String {
    dt.format("%Y-%m-%dT%H:%M:%S").to_string()
}

/// summary 读-改-写取锁的最长等待（毫秒）。超过就 warn 并退化为"尽力写入"：
/// record() 跑在 spawn_blocking 里，等待必须有界，不能把写入路径无限拖住。
/// 临界区里有 sync_all（实测单次约 4ms，磁盘繁忙时可以到几百 ms），所以这个
/// 上限要留足余量；它是兜底阀门，不是常态等待时间。
const SUMMARY_LOCK_WAIT_MS: u64 = 2000;

/// 取锁失败后的固定轮询间隔。刻意不做指数退避：两个写方都以同样的频率重试时，
/// 谁先撞上空档是公平的，被抢的一方几毫秒内就能拿到锁；而"赢家退避重置到最小、
/// 输家退避涨到上限"会让赢家持续抢占、输家空转到超时，反而丢计。
const SUMMARY_LOCK_POLL_INTERVAL: Duration = Duration::from_micros(500);

/// 同进程内生成互不相同的临时文件名序号（配合 pid 避免跨进程撞名）。
static TMP_SEQ: AtomicU64 = AtomicU64::new(0);

/// 持有跨进程文件锁的守卫。Drop 时显式 unlock；即便进程崩掉，内核在关闭 fd 时
/// 也会自动释放 flock，因此不会留下需要人工清理的陈旧锁。
struct SummaryLock(File);

impl Drop for SummaryLock {
    fn drop(&mut self) {
        let _ = self.0.unlock();
    }
}

/// 一致性自检结果：当天 JSONL 有效行数 vs summary 中各小时 requests 之和。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConsistencyReport {
    pub date: String,
    /// 服务标识（service_id 优先、服务名兜底，与 summary 目录规则一致）。
    pub service: String,
    /// 属于本实例的 JSONL 有效记录数（一行一条、可解析、matches_record 命中）。
    pub jsonl_records: i64,
    /// summary 中 hours.*.requests 之和。
    pub summary_requests: i64,
    /// jsonl_records - summary_requests（>0 表示 summary 少计）。
    pub diff: i64,
}

impl ConsistencyReport {
    pub fn is_consistent(&self) -> bool {
        self.diff == 0
    }
}

/// 跨进程互斥：对指定路径做有界自旋的独占文件锁（标准库 File::lock/try_lock，
/// Unix 下是 flock：以"打开文件描述"为粒度，同一进程内两个独立 File 也会互斥，
/// 因此既能挡住多进程，也能挡住同进程内的多个 CacheStats 实例）。
///
/// 返回 None 表示没拿到锁（超时或系统调用失败），调用方退化为"尽力写入"：
/// 宁可少计也绝不阻塞请求路径，日志已 warn，偏差交给一致性自检暴露。
fn acquire_file_lock(path: &Path) -> Option<SummaryLock> {
    if let Some(dir) = path.parent() {
        if let Err(e) = fs::create_dir_all(dir) {
            tracing::warn!(
                "[CACHE] Failed to create summary dir: {} {e}",
                dir.display()
            );
        }
    }
    // 锁文件只用来承载 flock，内容无意义：显式 truncate(false)，避免误清空
    let file = match fs::OpenOptions::new()
        .create(true)
        .read(true)
        .write(true)
        .truncate(false)
        .open(path)
    {
        Ok(f) => f,
        Err(e) => {
            tracing::warn!(
                "[CACHE] Failed to open summary lock: {} {e}，退化为尽力写入",
                path.display()
            );
            return None;
        }
    };
    let deadline = Instant::now() + Duration::from_millis(SUMMARY_LOCK_WAIT_MS);
    loop {
        match file.try_lock() {
            Ok(()) => return Some(SummaryLock(file)),
            Err(TryLockError::WouldBlock) => {
                if Instant::now() >= deadline {
                    tracing::warn!(
                        "[CACHE] Summary lock timeout after {}ms: {}，退化为尽力写入",
                        SUMMARY_LOCK_WAIT_MS,
                        path.display()
                    );
                    return None;
                }
                std::thread::sleep(SUMMARY_LOCK_POLL_INTERVAL);
            }
            Err(TryLockError::Error(e)) => {
                tracing::warn!(
                    "[CACHE] Failed to lock summary: {} {e}，退化为尽力写入",
                    path.display()
                );
                return None;
            }
        }
    }
}

/// 文件是否"在 `cutoff` 之前就没被访问过"。
/// atime 取不到时回退 mtime：宁可多留一会儿陈旧文件，也不能把可能正在被读写的
/// 文件当成陈旧删掉。
fn accessed_before(
    meta: &fs::Metadata,
    mtime: std::time::SystemTime,
    cutoff: std::time::SystemTime,
) -> bool {
    meta.accessed().unwrap_or(mtime) < cutoff
}

/// summary 原子写：同目录临时文件 → write_all → sync_all → rename 覆盖。
/// rename 在同一目录内是原子替换，读者要么看到旧内容要么看到新内容，不会读到半截
/// JSON；任何一步失败都不动已有 summary（临时文件尽力清理），由调用方 warn。
fn atomic_write_json(path: &Path, value: &Value) -> std::io::Result<()> {
    let dir = path.parent().unwrap_or_else(|| Path::new("."));
    let name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("summary.json");
    let tmp = dir.join(format!(
        ".{name}.{}.{}.tmp",
        std::process::id(),
        TMP_SEQ.fetch_add(1, Ordering::Relaxed)
    ));
    let result = (|| -> std::io::Result<()> {
        let mut f = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&tmp)?;
        f.write_all(value.to_string().as_bytes())?;
        f.write_all(b"\n")?;
        f.sync_all()?;
        drop(f);
        fs::rename(&tmp, path)
    })();
    if result.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    result
}

impl CacheStats {
    pub fn new(cfg: CacheStatsConfig) -> Self {
        let s = Self {
            cfg,
            lock: Mutex::new(()),
            pricing_cache: Mutex::new(None),
            month_cum_cache: Mutex::new(Vec::new()),
            last_hour: Mutex::new(None),
        };
        let _ = fs::create_dir_all(s.summary_root());
        s.cleanup_old_files();
        s
    }

    /// summary 写入目录：优先按服务 id，无 id 时按服务名（历史行为）。
    pub fn summary_root(&self) -> PathBuf {
        let root = self.cfg.stats_dir.join("summary");
        if !self.cfg.service_id.is_empty() {
            return root.join(&self.cfg.service_id);
        }
        if !self.cfg.service.is_empty() {
            return root.join(&self.cfg.service);
        }
        root
    }

    /// summary 读取目录列表：id 目录优先，名字目录兜底（历史数据双查），去重保序。
    pub fn summary_read_dirs(&self) -> Vec<PathBuf> {
        let root = self.cfg.stats_dir.join("summary");
        let mut dirs = Vec::new();
        if !self.cfg.service_id.is_empty() {
            dirs.push(root.join(&self.cfg.service_id));
        }
        if !self.cfg.service.is_empty() {
            dirs.push(root.join(&self.cfg.service));
        }
        if dirs.is_empty() {
            dirs.push(root);
        }
        let mut seen = Vec::new();
        dirs.into_iter()
            .filter(|d| {
                if seen.contains(d) {
                    false
                } else {
                    seen.push(d.clone());
                    true
                }
            })
            .collect()
    }

    /// 启动时清理超过保留天数的文件（含 summary 子目录）。
    /// `retention_days <= 0` 表示不清理（保留全部历史）：此前的 `max(0)` 让 0 退化成
    /// "cutoff = 现在"，启动一次就把所有历史删干净。
    ///
    /// 除数据文件（`.jsonl` / `.json`）外，这里也收拾两类边角文件：
    /// `.{name}.{pid}.{seq}.tmp`（原子写 summary 残留的临时文件，进程崩溃时留下）
    /// 与 `<date>.json.lock`（summary 的跨进程锁文件）。
    /// 它们都不承载数据，但不该在可能被使用时删掉，所以年龄门槛取"保留期与 1 天
    /// 中的更严者"；锁文件还要额外满足"至少 1 天没被访问"。
    fn cleanup_old_files(&self) {
        if self.cfg.retention_days <= 0 {
            tracing::info!("[CACHE] retention_days<=0 已禁用清理，保留全部历史");
            return;
        }
        let now = std::time::SystemTime::now();
        let retention_age = Duration::from_secs((self.cfg.retention_days as u64) * 86400);
        let cutoff = now - retention_age;
        // 锁 / 临时文件的兜底下限：至少闲置 1 天才算陈旧。临时文件的写入窗口只有一次
        // rename 的时间，锁文件则可能长期存在，宁晚删不误删。
        let ancillary_cutoff = now - retention_age.max(Duration::from_secs(86400));
        // 锁文件的访问门槛（1 天）。flock 不会更新 mtime：一个锁文件可能被反复加锁/解锁
        // 多年而 mtime 一直很旧，所以只看 mtime 会误删"很老但正被持有"的锁。删除正在
        // 被持有的锁会让后来者在新的 inode 上加锁，互斥就此失效；锁文件被删本身不影响
        // 正确性（下次会重建），损失的是这段并发窗口的保护，所以这里多要一道 atime。
        let lock_idle_cutoff = now - Duration::from_secs(86400);
        let mut dirs = vec![
            self.cfg.stats_dir.clone(),
            self.cfg.stats_dir.join("summary"),
        ];
        if let Ok(entries) = fs::read_dir(self.cfg.stats_dir.join("summary")) {
            for e in entries.flatten() {
                if e.path().is_dir() {
                    dirs.push(e.path());
                }
            }
        }
        for dir in dirs {
            let Ok(entries) = fs::read_dir(&dir) else {
                continue;
            };
            for e in entries.flatten() {
                let p = e.path();
                let Some(ext) = p.extension().and_then(|x| x.to_str()) else {
                    continue;
                };
                let Ok(meta) = e.metadata() else { continue };
                let Ok(mtime) = meta.modified() else { continue };
                let stale = match ext {
                    // 数据文件：原保留期规则不变（`get_all_summary` 只按 `json` 扩展名
                    // 取日期列表，`.json.lock` 的扩展名是 `lock`，不会混进日期并集）。
                    "jsonl" | "json" => mtime < cutoff,
                    "tmp" => mtime < ancillary_cutoff,
                    "lock" => {
                        mtime < ancillary_cutoff && accessed_before(&meta, mtime, lock_idle_cutoff)
                    }
                    _ => false,
                };
                if stale {
                    let _ = fs::remove_file(&p);
                    tracing::info!("[CACHE] Cleaned up old file: {}", p.display());
                }
            }
        }
    }

    /// 加载定价数据（mtime+size 签名缓存，热加载；对齐 Python _load_pricing）。
    pub fn load_pricing(&self) -> Value {
        let path = pricing_path_resolve(self.cfg.pricing_path.as_deref());
        let sig = fs::metadata(&path).ok().and_then(|m| {
            m.modified()
                .ok()
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .map(|d| PricingSig(d.as_nanos(), m.len()))
        });
        let mut cache = self.pricing_cache.lock().unwrap();
        if let (Some(s), Some((cached_sig, value))) = (sig, cache.as_ref()) {
            if *cached_sig == s {
                return value.clone();
            }
        }
        // 读取成功 → 新值；失败 → 从未加载过则落空表，否则沿用旧缓存（对齐 Python）
        let value = fs::read_to_string(&path)
            .ok()
            .and_then(|s| serde_json::from_str::<Value>(&s).ok());
        match value {
            Some(v) => {
                if let Some(s) = sig {
                    *cache = Some((s, v.clone()));
                }
                v
            }
            None => match cache.as_ref() {
                Some((_, v)) => v.clone(),
                None => Value::Object(Map::new()),
            },
        }
    }

    /// 列出 `month`（`YYYY-MM`）当月的 JSONL 文件（`{month}-*.jsonl`），未排序。
    fn month_files(&self, month: &str) -> Vec<PathBuf> {
        let mut files: Vec<PathBuf> = Vec::new();
        if let Ok(entries) = fs::read_dir(&self.cfg.stats_dir) {
            let prefix = format!("{month}-");
            for e in entries.flatten() {
                let p = e.path();
                let name = p.file_name().and_then(|n| n.to_str()).unwrap_or("");
                if name.starts_with(&prefix) && name.ends_with(".jsonl") {
                    files.push(p);
                }
            }
        }
        files
    }

    /// 当月文件的 (路径, mtime 纳秒, size) 签名，用于判断缓存是否仍然有效。
    fn month_files_sig(files: &[PathBuf]) -> Vec<(PathBuf, i128, u64)> {
        let mut sig: Vec<(PathBuf, i128, u64)> = Vec::new();
        for f in files {
            if let Ok(meta) = fs::metadata(f) {
                let ns = meta
                    .modified()
                    .ok()
                    .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                    .map(|d| d.as_nanos() as i128)
                    .unwrap_or(0);
                sig.push((f.clone(), ns, meta.len()));
            }
        }
        sig
    }

    /// 扫描当月全部 JSONL，按「追加顺序」（文件名字典序升序，文件内行序）算出本账号的
    /// tokens 文件级前缀和：`prefix[i]` = 前 i 个文件的 tokens 之和（`prefix[0] = 0`）。
    ///
    /// 结果按 (月, 文件签名) 缓存：一次 `load_day_summary` 里整月只扫一遍，
    /// 不会每条记录重扫一遍月份目录。文件被追加后 size 变化 → 签名变化 → 下次自动重算。
    fn month_file_prefix(&self, month: &str) -> (Vec<PathBuf>, Vec<i64>) {
        /// 最多同时缓存几个月（跨月区间一般也就前后两三个月）。
        const CACHE_MONTHS: usize = 4;
        let mut files = self.month_files(month);
        files.sort();
        let sig = Self::month_files_sig(&files);
        {
            let mut cache = self.month_cum_cache.lock().unwrap();
            if let Some(i) = cache
                .iter()
                .position(|c| c.key.0 == month && c.key.1 == sig)
            {
                // 命中即移到末尾（最近使用），供淘汰时优先丢弃最久未用的
                let hit = cache.remove(i);
                let out = (hit.files.clone(), hit.prefix.clone());
                cache.push(hit);
                return out;
            }
        }
        let mut prefix: Vec<i64> = Vec::with_capacity(files.len() + 1);
        prefix.push(0);
        for f in &files {
            let mut sum = 0i64;
            if let Ok(content) = fs::read_to_string(f) {
                for line in content.lines() {
                    let line = line.trim();
                    if line.is_empty() {
                        continue;
                    }
                    let Ok(rec) = serde_json::from_str::<Value>(line) else {
                        continue;
                    };
                    // 与写入侧一致：只按账号过滤（额度是账号级口径，跨服务合并），
                    // 且不排除 error 记录 —— 写入时它们同样占用了累计位次。
                    if record_account(&rec) != self.cfg.account {
                        continue;
                    }
                    sum += record_tokens(&rec);
                }
            }
            let prev = prefix.last().copied().unwrap_or(0);
            prefix.push(prev + sum);
        }
        {
            let mut cache = self.month_cum_cache.lock().unwrap();
            cache.push(MonthCumCache {
                key: (month.to_string(), sig),
                files: files.clone(),
                prefix: prefix.clone(),
            });
            while cache.len() > CACHE_MONTHS {
                cache.remove(0); // 最久未使用的在头部
            }
        }
        (files, prefix)
    }

    /// 当前缓存的月份数（跨月区间应当同时留着多个月，而不是互相挤掉）。
    pub fn cached_month_count(&self) -> usize {
        self.month_cum_cache.lock().unwrap().len()
    }

    /// 该账号本月**已落盘的全部记录**的 tokens 总和 —— "截至现在"的累计口径。
    ///
    /// 累计(记录 R) = 同账号、同自然月内，按「追加顺序」排在 R 之前的全部记录的 tokens 之和；
    /// 「追加顺序」= JSONL 文件名字典序升序、文件内行序。自然月归属仍按记录所在的
    /// **文件**日期（`YYYY-MM-DD.jsonl` → `YYYY-MM`），`ts` 这里只用来定位月份。
    ///
    /// 为什么不按 timestamp 判定先后：写入时本条尚未落盘，同秒内并发的记录时间戳完全
    /// 相同，若用"时间戳严格早于本条"，同秒的多条记录互相不可见 —— 突发并发时月累计偏小、
    /// 剩余额度显得更多，额度少冲抵、费用偏高（实测同一秒 4 条各 400 tokens，累计全是 0，
    /// 正确值应为 0/400/800/1200）。只看"现在文件里已有什么"就没有这个盲区。
    pub fn month_cumulative_tokens_so_far(&self, ts: &str) -> i64 {
        let month = month_of_ts(ts);
        let (_, prefix) = self.month_file_prefix(&month);
        prefix.last().copied().unwrap_or(0)
    }

    /// 读侧重放种子：`date_str` 当天文件**之前**、同一自然月内已追加的该账号 tokens 总量。
    /// 只累加同月文件名字典序更小的文件，之后日期的文件不计入（未来用量不能提前冲抵）。
    fn month_cumulative_tokens_before_file(&self, date_str: &str) -> i64 {
        if date_str.len() < 7 {
            return 0;
        }
        let month = &date_str[..7];
        let (files, prefix) = self.month_file_prefix(month);
        let target = format!("{date_str}.jsonl");
        let before = files
            .iter()
            .take_while(|f| f.file_name().and_then(|n| n.to_str()).unwrap_or("") < target.as_str())
            .count();
        prefix.get(before).copied().unwrap_or(0)
    }

    /// 计算缓存命中率和覆盖率。
    pub fn compute_rates(input_tokens: i64, cache_read: i64, cache_write: i64) -> (f64, f64) {
        let denom_hit = cache_read + input_tokens;
        let cache_hit_rate = if denom_hit > 0 {
            cache_read as f64 / denom_hit as f64
        } else {
            0.0
        };
        let denom_cov = cache_read + input_tokens + cache_write;
        let cache_coverage = if denom_cov > 0 {
            cache_read as f64 / denom_cov as f64
        } else {
            0.0
        };
        (cache_hit_rate, cache_coverage)
    }

    fn calc_cost(&self, model: &str, usage: &Usage, timestamp: &str, batch: bool) -> f64 {
        let pricing = self.load_pricing();
        if pricing.as_object().map(|o| o.is_empty()).unwrap_or(true) {
            return 0.0;
        }
        // account_keys：id 优先，name 兜底（v1 accounts 段语义）
        let mut keys: Vec<String> = Vec::new();
        if !self.cfg.account.is_empty() {
            keys.push(self.cfg.account.clone());
            if !self.cfg.account_name.is_empty() {
                keys.push(self.cfg.account_name.clone());
            }
        }
        // 写入时本条尚未落盘，所以"追加顺序在本条之前" = 该账号当月**已存在**的全部记录：
        // 直接取"截至现在"的月累计，不看本条 timestamp（同秒并发记录必须互相可见）。
        let cumulative = self.month_cumulative_tokens_so_far(timestamp);
        let mut meta = Map::new();
        meta.insert(
            "context_tokens".into(),
            json!(
                usage.input_tokens
                    + usage.cache_read_input_tokens
                    + usage.cache_creation_input_tokens
            ),
        );
        if batch {
            meta.insert("batch".into(), json!(true));
        }
        let mut ctx = Map::new();
        if !timestamp.is_empty() {
            ctx.insert("timestamp".into(), json!(timestamp));
        }
        ctx.insert("meta".into(), Value::Object(meta));
        ctx.insert("cumulative".into(), json!({ "tokens": cumulative }));
        resolve_cost(
            &pricing,
            model,
            usage.input_tokens,
            usage.cache_read_input_tokens,
            usage.cache_creation_input_tokens,
            usage.output_tokens,
            &keys,
            &self.cfg.service_id,
            Some(&Value::Object(ctx)),
        )
    }

    /// 构建一条统计记录（字段全集与可选字段条件对齐 Python _build_record）。
    pub fn build_record(
        &self,
        model: &str,
        usage: &Usage,
        error: Option<&str>,
        meta: Option<&Value>,
        upstream_model: Option<&str>,
        batch: bool,
    ) -> Value {
        let (hit_rate, coverage) = Self::compute_rates(
            usage.input_tokens,
            usage.cache_read_input_tokens,
            usage.cache_creation_input_tokens,
        );
        let ts = fmt_ts(now_local());
        // 计价模型：upstream_model 优先
        let cost_model = upstream_model.filter(|m| !m.is_empty()).unwrap_or(model);
        let cost = if self.cfg.no_cost {
            0.0
        } else {
            self.calc_cost(cost_model, usage, &ts, batch)
        };
        let mut rec = Map::new();
        rec.insert("timestamp".into(), json!(ts));
        rec.insert("service".into(), json!(self.cfg.service));
        rec.insert("account".into(), json!(self.cfg.account));
        // 账号显示名快照：账号改名/删除后历史记录仍可读（读端优先采信快照）。
        if !self.cfg.account_name.is_empty() {
            rec.insert("account_name".into(), json!(self.cfg.account_name));
        }
        rec.insert("model".into(), json!(model));
        rec.insert(
            "status".into(),
            json!(if error.is_some() { "error" } else { "ok" }),
        );
        rec.insert("input_tokens".into(), json!(usage.input_tokens));
        rec.insert(
            "cache_read_tokens".into(),
            json!(usage.cache_read_input_tokens),
        );
        rec.insert(
            "cache_write_tokens".into(),
            json!(usage.cache_creation_input_tokens),
        );
        rec.insert("output_tokens".into(), json!(usage.output_tokens));
        rec.insert("cache_hit_rate".into(), json!(py_round(hit_rate, 4)));
        rec.insert("cache_coverage".into(), json!(py_round(coverage, 4)));
        rec.insert("cost".into(), json!(py_round(cost, 6)));
        if !self.cfg.service_id.is_empty() {
            rec.insert("service_id".into(), json!(self.cfg.service_id));
        }
        // 计价口径快照：订阅制/免费不记价，读端据此重算（老记录无此字段 = 按量）。
        if self.cfg.no_cost {
            rec.insert("no_cost".into(), json!(true));
        }
        if batch {
            rec.insert("batch".into(), json!(true));
        }
        if let Some(up) = upstream_model {
            if !up.is_empty() && up != model {
                rec.insert("upstream_model".into(), json!(up));
            }
        }
        if let Some(err) = error {
            rec.insert("error".into(), json!(err));
        }
        if let Some(meta) = meta {
            // 只透传运行事实数值；服务与账号已是记录的一等字段，不再有入口维度
            // （via / entry / entry_id / requested_model）与转发单元种类（member_kind）
            // 这类字符串型旁挂元数据。
            for key in ["duration_ms", "first_token_ms", "output_tokens_per_sec"] {
                if let Some(v) = meta.get(key).and_then(|x| x.as_f64()) {
                    rec.insert(key.into(), json!(py_round(v, 2)));
                }
            }
        }
        Value::Object(rec)
    }

    fn format_log(rec: &Value) -> String {
        let hit = rec["cache_hit_rate"].as_f64().unwrap_or(0.0) * 100.0;
        let get = |k: &str| rec[k].as_i64().unwrap_or(0);
        format!(
            "[CACHE] {} hit={:.1}% read={} write={} input={} out={}",
            rec["model"].as_str().unwrap_or(""),
            hit,
            thousands(get("cache_read_tokens")),
            thousands(get("cache_write_tokens")),
            thousands(get("input_tokens")),
            thousands(get("output_tokens")),
        )
    }

    /// 记账身份：服务名 / 服务 id / 账号 id / 账号显示名 / 是否不计价。
    /// 注册表据此判断配置热重载后是否需要换实例（见 `StatsRegistry::get`）。
    pub fn identity(&self) -> (&str, &str, &str, &str, bool) {
        (
            &self.cfg.service,
            &self.cfg.service_id,
            &self.cfg.account,
            &self.cfg.account_name,
            self.cfg.no_cost,
        )
    }

    /// 记录一次请求的缓存统计（成功或失败）。
    pub fn record(
        &self,
        model: &str,
        usage: &Usage,
        error: Option<&str>,
        meta: Option<&Value>,
        upstream_model: Option<&str>,
        batch: bool,
    ) {
        let _guard = self.lock.lock().unwrap();
        if usage.is_empty() && error.is_none() {
            return;
        }
        let rec = self.build_record(model, usage, error, meta, upstream_model, batch);
        let ts = rec["timestamp"].as_str().unwrap_or("").to_string();

        // 写入 JSONL（追加写单行，不做跨进程文件锁）。聚合模式下 `--entry` 与
        // `--service <id>` 是两个进程、可能同时写同一账号/服务的统计，靠 O_APPEND
        // 保证单次 write 不覆盖他人内容：因此先把记录序列化成完整一行，再一次
        // write_all 落盘。不能用 `writeln!(f, "{rec}")`——serde_json 的 Display 会把
        // 一条记录拆成很多次 write_str，写入进程分片穿插后两行都会变成不可解析的
        // 内容，读端按行解析时两条记录同时丢失。
        let filepath = self.cfg.stats_dir.join(format!("{}.jsonl", &ts[..10]));
        match fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&filepath)
        {
            Ok(mut f) => {
                let mut line = rec.to_string();
                line.push('\n');
                if let Err(e) = f.write_all(line.as_bytes()) {
                    tracing::warn!("[CACHE] Failed to write record: {e}");
                }
            }
            Err(e) => tracing::warn!("[CACHE] Failed to write record: {e}"),
        }

        // 懒检查：跨小时则打印上一小时汇总
        let current_hour = ts[..13].to_string();
        let prev = {
            let mut last = self.last_hour.lock().unwrap();
            let prev = last.clone().filter(|p| p != &current_hour);
            *last = Some(current_hour);
            prev
        };
        if let Some(prev) = prev {
            self.print_hourly_summary(&prev);
            // 跨小时切换时才做一致性自检（每条 record 都跑要读一遍当天 JSONL，成本高）
            if prev.len() >= 10 {
                self.verify_day(&prev[..10]);
            }
        }

        // 更新小时聚合
        self.update_hourly_summary(&rec);

        tracing::info!("{}", Self::format_log(&rec));
    }

    /// 小时聚合的"读 summary → 累加 → 写回"。聚合模式下有多个写方（`--entry` 与
    /// `--service <id>` 两个进程），因此整段读-改-写必须持有跨进程文件锁
    /// （同目录 `<date>.json.lock`），写回走原子替换；否则并发时后写者覆盖先写者，
    /// summary 会少计，进程写一半被杀还会留下截断的 JSON。
    fn update_hourly_summary(&self, rec: &Value) {
        let ts = rec["timestamp"].as_str().unwrap_or("");
        if ts.len() < 13 {
            return;
        }
        let (date_str, hour_str) = (&ts[..10], &ts[11..13]);
        let summary_path = self.summary_root().join(format!("{date_str}.json"));

        // 锁的生存期覆盖整个读-改-写；取不到锁时（None）继续"尽力写入"，
        // 不在这里阻塞或提前返回。
        let lock_path = self.summary_root().join(format!("{date_str}.json.lock"));
        let _lock = acquire_file_lock(&lock_path);

        let mut summary: Value = fs::read_to_string(&summary_path)
            .ok()
            .and_then(|raw| serde_json::from_str(&raw).ok())
            .unwrap_or_else(|| json!({}));

        if summary.get("hours").is_none() {
            summary["date"] = json!(date_str);
            summary["hours"] = json!({});
        }
        let h = &mut summary["hours"][hour_str];
        if !h.is_object() {
            *h = json!({
                "requests": 0,
                "total_input_tokens": 0,
                "total_cache_read_tokens": 0,
                "total_cache_write_tokens": 0,
                "total_output_tokens": 0,
                "total_cost": 0.0,
                "_hit_rate_sum": 0.0,
                "_coverage_sum": 0.0,
            });
        }
        let get_f = |k: &str| h[k].as_f64().unwrap_or(0.0);
        let get_i = |k: &str| h[k].as_i64().unwrap_or(0);
        *h = json!({
            "requests": get_i("requests") + 1,
            "total_input_tokens": get_i("total_input_tokens") + rec["input_tokens"].as_i64().unwrap_or(0),
            "total_cache_read_tokens": get_i("total_cache_read_tokens") + rec["cache_read_tokens"].as_i64().unwrap_or(0),
            "total_cache_write_tokens": get_i("total_cache_write_tokens") + rec["cache_write_tokens"].as_i64().unwrap_or(0),
            "total_output_tokens": get_i("total_output_tokens") + rec["output_tokens"].as_i64().unwrap_or(0),
            "total_cost": get_f("total_cost") + rec["cost"].as_f64().unwrap_or(0.0),
            "_hit_rate_sum": get_f("_hit_rate_sum") + rec["cache_hit_rate"].as_f64().unwrap_or(0.0),
            "_coverage_sum": get_f("_coverage_sum") + rec["cache_coverage"].as_f64().unwrap_or(0.0),
        });

        // 原子替换：失败时旧 summary 原样保留，只 warn 不 panic
        if let Err(e) = atomic_write_json(&summary_path, &summary) {
            tracing::warn!(
                "[CACHE] Failed to write summary: {} {e}",
                summary_path.display()
            );
        }
    }

    /// 读取某个日期的 summary（id 目录优先、名字目录兜底，与读端规则一致）。
    fn read_summary_file(&self, date_str: &str) -> Option<Value> {
        for d in self.summary_read_dirs() {
            let p = d.join(format!("{date_str}.json"));
            if let Ok(raw) = fs::read_to_string(&p) {
                if let Ok(v) = serde_json::from_str::<Value>(&raw) {
                    return Some(v);
                }
            }
        }
        None
    }

    /// 统计 JSONL 中属于本实例的有效记录数（口径与 update_hourly_summary 一致：
    /// 错误状态也计数）。一行一条；空行与不可解析的行（例如写入被截断）跳过。
    fn count_jsonl_records(&self, content: &str) -> i64 {
        content
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty())
            .filter_map(|l| serde_json::from_str::<Value>(l).ok())
            .filter(|rec| self.matches_record_service(rec))
            .count() as i64
    }

    /// 一致性自检：比较当天 JSONL 有效记录数与 summary 各小时 requests 之和。
    /// 只返回报告、不写日志，便于测试与调用方自行判断；两边都无数据时返回 None。
    pub fn check_day_consistency(&self, date_str: &str) -> Option<ConsistencyReport> {
        let jsonl_path = self.cfg.stats_dir.join(format!("{date_str}.jsonl"));
        let jsonl = fs::read_to_string(&jsonl_path).ok();
        let summary = self.read_summary_file(date_str);
        if jsonl.is_none() && summary.is_none() {
            return None;
        }
        // JSONL 是一天一个文件、多服务共用，因此按本实例口径过滤
        let jsonl_records = jsonl
            .map(|content| self.count_jsonl_records(&content))
            .unwrap_or(0);
        let summary_requests = summary
            .as_ref()
            .and_then(|s| s.get("hours"))
            .and_then(|h| h.as_object())
            .map(|hours| {
                hours
                    .values()
                    .map(|h| h["requests"].as_i64().unwrap_or(0))
                    .sum::<i64>()
            })
            .unwrap_or(0);
        let service = if !self.cfg.service_id.is_empty() {
            self.cfg.service_id.clone()
        } else {
            self.cfg.service.clone()
        };
        Some(ConsistencyReport {
            date: date_str.to_string(),
            service,
            jsonl_records,
            summary_requests,
            diff: jsonl_records - summary_requests,
        })
    }

    /// 自检并打印偏差：不一致时 warn 出「JSONL 记录数 / summary 合计 / 差值 / 日期 / 服务」。
    pub fn verify_day(&self, date_str: &str) -> Option<ConsistencyReport> {
        let report = self.check_day_consistency(date_str)?;
        if !report.is_consistent() {
            tracing::warn!(
                "[CACHE] 统计不一致 date={} service={} jsonl={} summary={} diff={}",
                report.date,
                report.service,
                report.jsonl_records,
                report.summary_requests,
                report.diff
            );
        }
        Some(report)
    }

    /// 自检今天（供引擎/测试显式调用；record 只在跨小时时内部触发）。
    pub fn verify_today(&self) -> Option<ConsistencyReport> {
        let date_str = fmt_ts(now_local())[..10].to_string();
        self.verify_day(&date_str)
    }

    fn print_hourly_summary(&self, hour_str: &str) {
        if hour_str.len() < 13 {
            return;
        }
        let date_str = &hour_str[..10];
        let hour = &hour_str[11..13];
        let mut summary: Option<Value> = None;
        for d in self.summary_read_dirs() {
            let p = d.join(format!("{date_str}.json"));
            if let Ok(raw) = fs::read_to_string(&p) {
                if let Ok(v) = serde_json::from_str::<Value>(&raw) {
                    summary = Some(v);
                    break;
                }
            }
        }
        let Some(summary) = summary else { return };
        let Some(h) = summary.get("hours").and_then(|hs| hs.get(hour)) else {
            return;
        };
        let req = h["requests"].as_i64().unwrap_or(0);
        if req > 0 {
            let avg_hit = h["_hit_rate_sum"].as_f64().unwrap_or(0.0) / req as f64 * 100.0;
            let get = |k: &str| h[k].as_i64().unwrap_or(0);
            tracing::info!(
                "[CACHE HOURLY {date_str}T{hour}] requests={req} avg_hit={avg_hit:.1}% total_read={} total_write={} total_input={}",
                thousands(get("total_cache_read_tokens")),
                thousands(get("total_cache_write_tokens")),
                thousands(get("total_input_tokens")),
            );
        }
    }

    /// 返回聚合统计（hour | day | all）。
    pub fn get_summary(&self, period: &str) -> Value {
        let _guard = self.lock.lock().unwrap();
        match period {
            "hour" => self.get_last_hour_summary(),
            "day" => self.get_day_summary(),
            "all" => self.get_all_summary(),
            other => json!({ "error": format!("unknown period: {other}") }),
        }
    }

    /// 记录是否属于本实例：**服务 + 账号**。
    ///
    /// 入口（聚合）流量记在入口服务名下、账号是真实转发账号，所以同一个 service_id 下会有
    /// 多个账号的记录；只按服务过滤会把它们混在一起（按账号统计、额度归属都会错）。
    /// 没有 `account` 字段的历史记录按"归属未知"处理，仍计入（否则会被整体丢弃）。
    pub fn matches_record(&self, rec: &Value) -> bool {
        if !self.matches_record_service(rec) {
            return false;
        }
        if self.cfg.account.is_empty() {
            return true;
        }
        match rec.get("account").and_then(|v| v.as_str()) {
            Some(acc) if !acc.is_empty() => acc == self.cfg.account,
            _ => true,
        }
    }

    /// 只按服务维度判定（汇总文件是"服务级"合并视图：入口下多账号写在同一份文件里，
    /// 一致性自检要拿它跟服务级计数比，所以这里不能带账号过滤）。
    fn matches_record_service(&self, rec: &Value) -> bool {
        let sid = rec.get("service_id").and_then(|v| v.as_str()).unwrap_or("");
        let rsvc = rec.get("service").and_then(|v| v.as_str()).unwrap_or("");
        if !self.cfg.service_id.is_empty() && sid == self.cfg.service_id {
            return true;
        }
        if !self.cfg.service.is_empty() && rsvc == self.cfg.service {
            return true;
        }
        if self.cfg.service_id.is_empty() && self.cfg.service.is_empty() {
            return sid.is_empty() && rsvc.is_empty();
        }
        false
    }

    /// 按当前 pricing 重放单条记录费用（写入侧 cost 是快照，读取端以重算为准）。
    /// `cumulative` 由调用方按「追加顺序」维护并传入（本条自身尚未计入）：重放时不能
    /// 只看 timestamp，否则同秒记录同样互不可见，重放结果会与写入快照走散。
    fn replay_record_cost(&self, rec: &Value, cumulative: i64) -> f64 {
        // 记录里的计价快照优先（订阅/免费账号写入时为 true）：只按实例配置判断的话，
        // 一个"按服务过滤、不带账号"的读取实例会把订阅制流量按量重算，
        // 与写入快照和桌面读侧都对不上（实测差两个数量级）。
        let no_cost = rec
            .get("no_cost")
            .and_then(|v| v.as_bool())
            .unwrap_or(self.cfg.no_cost);
        if no_cost {
            return 0.0;
        }
        let model = rec
            .get("upstream_model")
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
            .or_else(|| rec.get("model").and_then(|v| v.as_str()))
            .unwrap_or("");
        let account = if self.cfg.account.is_empty() {
            rec.get("account").and_then(|v| v.as_str()).unwrap_or("")
        } else {
            &self.cfg.account
        };
        let get = |k: &str| rec.get(k).and_then(|v| v.as_i64()).unwrap_or(0);
        let usage = Usage {
            input_tokens: get("input_tokens"),
            cache_read_input_tokens: get("cache_read_tokens"),
            cache_creation_input_tokens: get("cache_write_tokens"),
            output_tokens: get("output_tokens"),
        };
        let ts = rec.get("timestamp").and_then(|v| v.as_str()).unwrap_or("");
        let batch = rec.get("batch").and_then(|v| v.as_bool()).unwrap_or(false);
        // 与 self.calc_cost 相同的 ctx，但 account 可能来自历史记录
        let pricing = self.load_pricing();
        if pricing.as_object().map(|o| o.is_empty()).unwrap_or(true) {
            return 0.0;
        }
        let mut keys: Vec<String> = Vec::new();
        if !account.is_empty() {
            keys.push(account.to_string());
            // 价目表的 `accounts` 段可以用账号 id 或**显示名**做键，读取重放必须两个都带：
            // 记录里有显示名快照就直接用（历史记录也准），否则退回实例配置里的名字
            // （`query::instance` 建的实例不带名字，所以不能只靠它）。
            let rec_name = rec
                .get("account_name")
                .and_then(|v| v.as_str())
                .unwrap_or("");
            if !rec_name.is_empty() {
                keys.push(rec_name.to_string());
            } else if account == self.cfg.account && !self.cfg.account_name.is_empty() {
                keys.push(self.cfg.account_name.clone());
            }
        }
        let mut meta = Map::new();
        meta.insert(
            "context_tokens".into(),
            json!(
                usage.input_tokens
                    + usage.cache_read_input_tokens
                    + usage.cache_creation_input_tokens
            ),
        );
        if batch {
            meta.insert("batch".into(), json!(true));
        }
        let mut ctx = Map::new();
        if !ts.is_empty() {
            ctx.insert("timestamp".into(), json!(ts));
        }
        ctx.insert("meta".into(), Value::Object(meta));
        ctx.insert("cumulative".into(), json!({ "tokens": cumulative }));
        resolve_cost(
            &pricing,
            model,
            usage.input_tokens,
            usage.cache_read_input_tokens,
            usage.cache_creation_input_tokens,
            usage.output_tokens,
            &keys,
            &self.cfg.service_id,
            Some(&Value::Object(ctx)),
        )
    }

    /// 某天的聚合统计（从原始 JSONL 重放费用）。
    ///
    /// 重放按「追加顺序」推进月累计：先取当天文件之前同月文件的同账号 tokens 作种子，
    /// 再逐行前进 —— 第 i 条用**累加之前**的值算费用，算完再把自己的 tokens 计入。
    /// 这使得读取侧重放与写入侧快照口径一致，包括同一秒内写入的多条记录。
    pub fn load_day_summary(&self, date_str: &str) -> Option<Value> {
        let path = self.cfg.stats_dir.join(format!("{date_str}.jsonl"));
        let content = match fs::read_to_string(&path) {
            Ok(c) => c,
            Err(_) => return self.load_day_summary_file(date_str),
        };
        // 先按行序读入**全部**记录：error 记录与他账号记录不参与本实例汇总，
        // 但按追加顺序排在前面的同账号记录必须计入月累计（写入侧同样计入），
        // 否则后续记录拿到的累计会偏小。
        let mut all: Vec<Value> = Vec::new();
        for line in content.lines() {
            let line = line.trim();
            if line.is_empty() {
                continue;
            }
            let Ok(rec) = serde_json::from_str::<Value>(line) else {
                continue;
            };
            all.push(rec);
        }

        // 本月更早文件的同账号 tokens 作种子（不含当天、不含之后日期的文件）；
        // 跨月从 0 开始：种子只扫 `{YYYY-MM}-*.jsonl`，上月文件不参与。
        let mut running = self.month_cumulative_tokens_before_file(date_str);

        let mut hours: HashMap<String, [f64; 8]> = HashMap::new(); // req, in, read, write, out, cost, hit_sum, cov_sum
        let mut day = [0f64; 8];
        let mut emitted = 0usize;
        for rec in &all {
            // 本条费用用"累加之前"的累计值；本条自己尚未计入。
            //
            // error 记录同样计入请求数与费用：写入侧的 update_hourly_summary 逐条计数、
            // 桌面统计页也把它们算进 requests（另用 errors 单列错误数），而且失败的请求
            // 同样占用过上游 tokens。曾经在这里跳过 error，会让「JSONL 重放」与
            // 「summary 回退」两条路径对同一天给出不同数字。
            if self.matches_record(rec) {
                let ts = rec.get("timestamp").and_then(|v| v.as_str()).unwrap_or("");
                let hour = if ts.len() >= 13 { &ts[11..13] } else { "" };
                let hour_cost = self.replay_record_cost(rec, running);
                let vals = [
                    1.0,
                    rec["input_tokens"].as_f64().unwrap_or(0.0),
                    rec["cache_read_tokens"].as_f64().unwrap_or(0.0),
                    rec["cache_write_tokens"].as_f64().unwrap_or(0.0),
                    rec["output_tokens"].as_f64().unwrap_or(0.0),
                    hour_cost,
                    rec["cache_hit_rate"].as_f64().unwrap_or(0.0),
                    rec["cache_coverage"].as_f64().unwrap_or(0.0),
                ];
                let h = hours.entry(hour.to_string()).or_insert([0.0; 8]);
                for i in 0..8 {
                    h[i] += vals[i];
                    day[i] += vals[i];
                }
                emitted += 1;
            }
            // 累计计入的是"排在本条之后的记录会看到的用量"，与它是否参与本实例汇总无关。
            if record_account(rec) == self.cfg.account {
                running += record_tokens(rec);
            }
        }
        if emitted == 0 {
            return None;
        }

        let mut hours_list: Vec<Value> = Vec::new();
        let mut keys: Vec<&String> = hours.keys().collect();
        keys.sort();
        for hour in keys {
            let h = &hours[hour.as_str()];
            let req = h[0] as i64;
            hours_list.push(json!({
                "hour": format!("{date_str}T{hour}:00:00"),
                "requests": req,
                "avg_cache_hit_rate": py_round(h[6] / req as f64, 4),
                "avg_cache_coverage": py_round(h[7] / req as f64, 4),
                "total_cache_read_tokens": h[2] as i64,
                "total_cache_write_tokens": h[3] as i64,
                "total_input_tokens": h[1] as i64,
                "total_output_tokens": h[4] as i64,
                "total_cost": py_round(h[5], 6),
            }));
        }
        let denom_hit = day[2] + day[1];
        let denom_cov = denom_hit + day[3];
        Some(json!({
            "date": date_str,
            "hours": hours_list,
            "daily_total": {
                "requests": day[0] as i64,
                "total_input_tokens": day[1] as i64,
                "total_cache_read_tokens": day[2] as i64,
                "total_cache_write_tokens": day[3] as i64,
                "total_output_tokens": day[4] as i64,
                "total_cost": py_round(day[5], 6),
                "avg_cache_hit_rate": if denom_hit > 0.0 { py_round(day[2] / denom_hit, 4) } else { 0.0 },
                "avg_cache_coverage": if denom_cov > 0.0 { py_round(day[2] / denom_cov, 4) } else { 0.0 },
            }
        }))
    }

    /// 回退：读取旧 summary JSON（id 目录优先，名字目录兜底），清内部字段。
    fn load_day_summary_file(&self, date_str: &str) -> Option<Value> {
        let mut summary: Option<Value> = None;
        for d in self.summary_read_dirs() {
            let summary_path = d.join(format!("{date_str}.json"));
            if let Ok(raw) = fs::read_to_string(&summary_path) {
                if let Ok(v) = serde_json::from_str::<Value>(&raw) {
                    summary = Some(v);
                    break;
                }
            }
        }
        let summary = summary?;

        let mut hours_list: Vec<Value> = Vec::new();
        let mut daily = [0f64; 6]; // req, in, read, write, out, cost
        let hours = summary
            .get("hours")
            .and_then(|v| v.as_object())
            .cloned()
            .unwrap_or_default();
        let mut keys: Vec<&String> = hours.keys().collect();
        keys.sort();
        for hour in keys {
            let h = &hours[hour.as_str()];
            let req = h["requests"].as_f64().unwrap_or(0.0);
            let hour_cost = h["total_cost"].as_f64().unwrap_or(0.0);
            let get_i = |k: &str| h[k].as_f64().unwrap_or(0.0);
            hours_list.push(json!({
                "hour": format!("{date_str}T{hour}:00:00"),
                "requests": req as i64,
                "avg_cache_hit_rate": py_round(h["_hit_rate_sum"].as_f64().unwrap_or(0.0) / req, 4),
                "avg_cache_coverage": py_round(h["_coverage_sum"].as_f64().unwrap_or(0.0) / req, 4),
                "total_cache_read_tokens": get_i("total_cache_read_tokens") as i64,
                "total_cache_write_tokens": get_i("total_cache_write_tokens") as i64,
                "total_input_tokens": get_i("total_input_tokens") as i64,
                "total_output_tokens": get_i("total_output_tokens") as i64,
                "total_cost": py_round(hour_cost, 6),
            }));
            daily[0] += req;
            daily[1] += get_i("total_input_tokens");
            daily[2] += get_i("total_cache_read_tokens");
            daily[3] += get_i("total_cache_write_tokens");
            daily[4] += get_i("total_output_tokens");
            daily[5] += hour_cost;
        }
        let denom_hit = daily[2] + daily[1];
        let denom_cov = denom_hit + daily[3];
        Some(json!({
            "date": date_str,
            "hours": hours_list,
            "daily_total": {
                "requests": daily[0] as i64,
                "total_input_tokens": daily[1] as i64,
                "total_cache_read_tokens": daily[2] as i64,
                "total_cache_write_tokens": daily[3] as i64,
                "total_output_tokens": daily[4] as i64,
                "total_cost": py_round(daily[5], 6),
                "avg_cache_hit_rate": if denom_hit > 0.0 { py_round(daily[2] / denom_hit, 4) } else { 0.0 },
                "avg_cache_coverage": if denom_cov > 0.0 { py_round(daily[2] / denom_cov, 4) } else { 0.0 },
            }
        }))
    }

    fn get_last_hour_summary(&self) -> Value {
        let now = now_local();
        let date_str = fmt_ts(now)[..10].to_string();
        let hour_str = format!("{:02}", now.hour());
        let Some(day_data) = self.load_day_summary(&date_str) else {
            return json!({ "period": "hour", "hour": format!("{date_str}T{hour_str}"), "requests": 0 });
        };
        for h in day_data["hours"]
            .as_array()
            .map(|a| a.as_slice())
            .unwrap_or(&[])
        {
            let hour_label = h["hour"].as_str().unwrap_or("");
            if hour_label.len() >= 13 && hour_label[11..13] == *hour_str {
                let mut out = Map::new();
                out.insert("period".into(), json!("hour"));
                if let Some(obj) = h.as_object() {
                    for (k, v) in obj {
                        out.insert(k.clone(), v.clone());
                    }
                }
                return Value::Object(out);
            }
        }
        json!({ "period": "hour", "hour": format!("{date_str}T{hour_str}"), "requests": 0 })
    }

    fn get_day_summary(&self) -> Value {
        let now = now_local();
        let date_str = fmt_ts(now)[..10].to_string();
        match self.load_day_summary(&date_str) {
            None => json!({ "period": "day", "date": date_str, "requests": 0 }),
            Some(day_data) => {
                let mut out = Map::new();
                out.insert("period".into(), json!("day"));
                if let Some(obj) = day_data.as_object() {
                    for (k, v) in obj {
                        out.insert(k.clone(), v.clone());
                    }
                }
                Value::Object(out)
            }
        }
    }

    fn get_all_summary(&self) -> Value {
        // 日期并集：id 目录与名字目录的 *.json 文件名（去重保序后排序）
        let mut dates: Vec<String> = Vec::new();
        for d in self.summary_read_dirs() {
            let Ok(entries) = fs::read_dir(&d) else {
                continue;
            };
            let mut names: Vec<String> = entries
                .flatten()
                .filter(|e| e.path().extension().and_then(|x| x.to_str()) == Some("json"))
                .filter_map(|e| {
                    e.file_name()
                        .into_string()
                        .ok()
                        .map(|n| n.trim_end_matches(".json").to_string())
                })
                .collect();
            names.sort();
            for n in names {
                if !dates.contains(&n) {
                    dates.push(n);
                }
            }
        }
        dates.sort();
        let mut days: Vec<Value> = Vec::new();
        let mut total = [0f64; 6];
        for date_str in &dates {
            if let Some(day_data) = self.load_day_summary(date_str) {
                if let Some(dt) = day_data.get("daily_total") {
                    total[0] += dt["requests"].as_f64().unwrap_or(0.0);
                    total[1] += dt["total_input_tokens"].as_f64().unwrap_or(0.0);
                    total[2] += dt["total_cache_read_tokens"].as_f64().unwrap_or(0.0);
                    total[3] += dt["total_cache_write_tokens"].as_f64().unwrap_or(0.0);
                    total[4] += dt["total_output_tokens"].as_f64().unwrap_or(0.0);
                    total[5] += dt["total_cost"].as_f64().unwrap_or(0.0);
                }
                days.push(day_data);
            }
        }
        let denom_hit = total[2] + total[1];
        let denom_cov = denom_hit + total[3];
        json!({
            "period": "all",
            "days": days,
            "total": {
                "requests": total[0] as i64,
                "total_input_tokens": total[1] as i64,
                "total_cache_read_tokens": total[2] as i64,
                "total_cache_write_tokens": total[3] as i64,
                "total_output_tokens": total[4] as i64,
                "total_cost": py_round(total[5], 6),
                "avg_cache_hit_rate": if denom_hit > 0.0 { py_round(total[2] / denom_hit, 4) } else { 0.0 },
                "avg_cache_coverage": if denom_cov > 0.0 { py_round(total[2] / denom_cov, 4) } else { 0.0 },
            }
        })
    }

    /// 供 /pricing-reload：清空定价与月累计缓存（下次读取自动重算）。
    pub fn clear_pricing_cache(&self) {
        *self.pricing_cache.lock().unwrap() = None;
        self.month_cum_cache.lock().unwrap().clear();
    }
}

#[cfg(test)]
mod meta_tests {
    use super::*;

    fn cfg(dir: &std::path::Path) -> CacheStatsConfig {
        CacheStatsConfig {
            stats_dir: dir.to_path_buf(),
            retention_days: 30,
            service: "svc".into(),
            service_id: "svc-id".into(),
            account: "acc".into(),
            account_name: String::new(),
            no_cost: true,
            pricing_path: None,
        }
    }

    /// 记录只表达"服务 + 账号"：入口维度（via / entry / entry_id / requested_model）
    /// 与转发单元种类（member_kind）这类字符串型 meta 不再透传；
    /// 耗时这类运行事实仍按数值落盘。
    #[test]
    fn legacy_string_meta_is_not_persisted_into_record() {
        let dir = tempfile::tempdir().unwrap();
        let s = CacheStats::new(cfg(dir.path()));
        let meta = serde_json::json!({
            "via": "entry",
            "entry": "聚合",
            "entry_id": "svc-entry",
            "requested_model": "acc-1/m",
            "member_kind": "account",
            "duration_ms": 12.345,
        });
        let rec = s.build_record("m", &Usage::default(), None, Some(&meta), None, false);
        for key in ["via", "entry", "entry_id", "requested_model", "member_kind"] {
            assert!(rec.get(key).is_none(), "不应透传 {key}: {rec}");
        }
        assert_eq!(rec["duration_ms"], 12.35, "运行事实数值仍要落盘: {rec}");
        // 无 meta 时同样不写这些字段
        let rec = s.build_record("m", &Usage::default(), None, None, None, false);
        assert!(rec.get("via").is_none());
    }
}
