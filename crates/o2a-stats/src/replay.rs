//! 记录级费用重放：按当前价目表把一条 JSONL 记录重算成金额。
//!
//! 读侧（引擎 `/stats` 与桌面统计页）必须用同一套口径：账号键序、`upstream_model` 优先、
//! `no_cost` 快照优先，以及 `context_tokens` / `cumulative` / `batch` 三个 ctx 字段。
//! 这套 ctx 组装曾经在两侧各写一遍，并因此真的分叉过一次 —— 桌面端漏了记录里的账号显示名
//! 快照，账号改名后两端对同一批记录算出不同金额。所以收在这里，两侧只负责填下面这些差异项。

use o2a_pricing::resolve_cost;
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
    if ctx.no_cost {
        return 0.0;
    }
    if ctx
        .pricing
        .as_object()
        .map(|o| o.is_empty())
        .unwrap_or(true)
    {
        return 0.0;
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
    resolve_cost(
        ctx.pricing,
        model,
        input,
        read,
        write,
        output,
        &keys,
        service_id,
        Some(&Value::Object(c)),
    )
}
