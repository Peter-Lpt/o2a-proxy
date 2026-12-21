//! 记录级费用重放：按当前价目表把一条 JSONL 记录重算成金额。
//!
//! 读侧（引擎 `/stats` 与桌面统计页）必须用同一套口径：账号键序、`upstream_model` 优先、
//! `no_cost` 快照优先，以及 `context_tokens` / `cumulative` / `batch` 三个 ctx 字段。
//! 这套 ctx 组装曾经在两侧各写一遍，并因此真的分叉过一次 —— 桌面端漏了记录里的账号显示名
//! 快照，账号改名后两端对同一批记录算出不同金额。所以收在这里，两侧只负责填下面这些差异项。

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

use o2a_pricing::{resolve_cost_opt, TokenUsage};
use serde_json::{json, Map, Value};

/// 重算一条记录费用所需的差异项（两侧只有这几项不同）。
pub struct ReplayCtx<'a> {
    /// 当前价目表内容（调用方按需缓存/热加载）
    pub pricing: &'a Value,
    /// 记录所属账号；空串 = 用记录自带的 `account`
    pub account: &'a str,
    /// 账号显示名兜底：记录自带的 `account_name` 快照优先，快照缺失才用它
    pub account_name: &'a str,
    /// 服务 id；空串 = 用记录自带的 `service_id`
    pub service_id: &'a str,
    /// 本条是否不计价（由调用方按「记录快照优先 + 各自回退规则」判定后传入）
    pub no_cost: bool,
    /// 本条应看到的当月累计 tokens（`free_quota` 冲抵用；"本条之前"的口径）
    pub cumulative_tokens: i64,
}

/// 按价目表重算一条记录的费用。
///
/// 三种 0 元情形都在这里收口：`no_cost`、价目表为空、价目表未命中该模型。
pub fn replay_cost(rec: &Value, ctx: &ReplayCtx<'_>) -> f64 {
    replay_cost_opt(rec, ctx).unwrap_or(0.0)
}

/// 已知不计费和免费额度均为 Some(0)，缺少价格才返回 None。
pub fn replay_cost_opt(rec: &Value, ctx: &ReplayCtx<'_>) -> Option<f64> {
    if ctx.no_cost {
        return Some(0.0);
    }
    if ctx
        .pricing
        .as_object()
        .map(|o| o.is_empty())
        .unwrap_or(true)
    {
        return None;
    }
    // 计价用**上游名**：记录层为此单独存了 `upstream_model`（对外别名与上游名可能不同）
    let model = rec
        .get("upstream_model")
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
        .or_else(|| rec.get("model").and_then(|v| v.as_str()))
        .unwrap_or("");
    let account = if ctx.account.is_empty() {
        rec.get("account").and_then(|v| v.as_str()).unwrap_or("")
    } else {
        ctx.account
    };
    let get = |k: &str| rec.get(k).and_then(|v| v.as_i64()).unwrap_or(0);
    let input = get("input_tokens");
    let read = get("cache_read_tokens");
    let write = get("cache_write_tokens");
    let output = get("output_tokens");
    let ts = rec.get("timestamp").and_then(|v| v.as_str()).unwrap_or("");
    let batch = rec.get("batch").and_then(|v| v.as_bool()).unwrap_or(false);
    let service_id = if ctx.service_id.is_empty() {
        rec.get("service_id").and_then(|v| v.as_str()).unwrap_or("")
    } else {
        ctx.service_id
    };

    // 价目表的 `accounts` 段可以用账号 id 或**显示名**做键，两个都带上。
    // 显示名以记录里的快照优先：账号改名或删除后，历史记录仍要命中"写入当时那个名字"配的价。
    let mut keys: Vec<String> = Vec::new();
    if !account.is_empty() {
        keys.push(account.to_string());
        let snapshot = rec
            .get("account_name")
            .and_then(|v| v.as_str())
            .unwrap_or("");
        let name = if snapshot.is_empty() {
            ctx.account_name
        } else {
            snapshot
        };
        if !name.is_empty() {
            keys.push(name.to_string());
        }
    }

    // ctx 三个字段：schedule 用记录自身的 timestamp（改价不改写历史口径）、
    // context_tokens = 输入侧 prompt 总量（input+read+write，双端口径一致）、
    // cumulative = 本账号当月早于本条的 tokens。
    let mut meta = Map::new();
    meta.insert("context_tokens".into(), json!(input + read + write));
    if batch {
        meta.insert("batch".into(), json!(true));
    }
    let mut c = Map::new();
    if !ts.is_empty() {
        c.insert("timestamp".into(), json!(ts));
    }
    c.insert("meta".into(), Value::Object(meta));
    c.insert(
        "cumulative".into(),
        json!({ "tokens": ctx.cumulative_tokens }),
    );
    resolve_cost_opt(
        ctx.pricing,
        model,
        TokenUsage {
            input,
            cache_read: read,
            cache_write: write,
            output,
        },
        &keys,
        service_id,
        Some(&Value::Object(c)),
    )
}

/// 一条记录的 tokens 总量（输入 + 缓存读 + 缓存写 + 输出）。
///
/// 月累计、日汇总、桌面端逐日累加都用这一个口径；读端自己拼加和迟早会漏掉某一项。
pub fn record_tokens(rec: &Value) -> i64 {
    let get = |k: &str| rec.get(k).and_then(|v| v.as_i64()).unwrap_or(0);
    get("input_tokens")
        + get("cache_read_tokens")
        + get("cache_write_tokens")
        + get("output_tokens")
}

/// 记录所属账号（缺失 = 空串）。
pub fn record_account(rec: &Value) -> &str {
    rec.get("account").and_then(|v| v.as_str()).unwrap_or("")
}

/// 某月「账号 → 日期 → tokens」合计（日期取自文件名 `YYYY-MM-DD.jsonl`，
/// **文件名字典序即追加顺序**，也是月累计的口径）。
///
/// 不建目录、不清文件、不按账号过滤，因此读取端可以直接用；它只回答"这个月每个账号
/// 每天用了多少 tokens"。算 `free_quota` / `cumulative_tier` 的"本条之前"累计时，
/// 先用 [`month_seed_before`] 取更早日期的种子，当日再按行序累加。
pub fn month_tokens_by_account(
    stats_dir: &Path,
    month: &str,
) -> BTreeMap<String, BTreeMap<String, i64>> {
    let mut out: BTreeMap<String, BTreeMap<String, i64>> = BTreeMap::new();
    let prefix = format!("{month}-");
    let Ok(entries) = fs::read_dir(stats_dir) else {
        return out;
    };
    let mut files: Vec<(String, std::path::PathBuf)> = entries
        .flatten()
        .filter_map(|e| {
            let name = e.file_name().to_string_lossy().to_string();
            if !(name.starts_with(&prefix) && name.ends_with(".jsonl")) {
                return None;
            }
            Some((name.trim_end_matches(".jsonl").to_string(), e.path()))
        })
        .collect();
    files.sort();
    for (date, path) in files {
        let Ok(content) = fs::read_to_string(&path) else {
            continue;
        };
        for line in content.lines() {
            let line = line.trim();
            if line.is_empty() {
                continue;
            }
            let Ok(rec) = serde_json::from_str::<Value>(line) else {
                continue;
            };
            *out.entry(record_account(&rec).to_string())
                .or_default()
                .entry(date.clone())
                .or_insert(0) += record_tokens(&rec);
        }
    }
    out
}

/// 某账号在 `date` **之前**（不含当日）的当月 tokens 合计，即月累计的种子。
pub fn month_seed_before(
    view: &BTreeMap<String, BTreeMap<String, i64>>,
    account: &str,
    date: &str,
) -> i64 {
    view.get(account)
        .map(|days| {
            days.iter()
                .take_while(|(d, _)| d.as_str() < date)
                .map(|(_, t)| *t)
                .sum()
        })
        .unwrap_or(0)
}
