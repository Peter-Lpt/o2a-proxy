//! 定价修饰符的行为测试（补充 golden 夹具没覆盖到的那部分）。
//!
//! golden 夹具覆盖了 schedule / context_tier / free_quota / cumulative_tier / batch，
//! 但 **discount 只测了换算出来的 note 文案**，没测它到底有没有作用到价格上 ——
//! 这一份补上"因子确实按比例作用于全部分量"这条不变式。
//!
//! 另记一条口径（本轮核对出来的，未改行为）：tier 里的 `request` 分量（按次计费）
//! 在公式里存在（`requests × request_p`），但**唯一入口 `resolve_cost` 恒传 0**，
//! 且无任何调用侧传入请求数—— 也就是这个分量目前不参与计价。
//! 它与 `free_quota` 一样属于"口径要改就得先拍板"的项，见 README 的月度额度一节。

use serde_json::{json, Value};

use o2a_pricing::{resolve_cost, TokenUsage};

/// 一笔请求：输入 1M、输出 0.5M、缓存读 0.2M、缓存写 0.1M。
fn cost(pricing: &Value, model: &str) -> f64 {
    resolve_cost(
        pricing,
        model,
        TokenUsage {
            input: 1_000_000,
            cache_read: 200_000,
            cache_write: 100_000,
            output: 500_000,
        },
        &[],
        "",
        None,
    )
}

/// 折扣因子按比例作用于**全部**分量：打折后的价格 = 原价 × 因子。
#[test]
fn discount_scales_the_whole_price() {
    let tiers = json!([{"input": 1.0, "output": 4.0, "cache_hit": 0.1, "cache_miss": 2.0,
                        "request": 0.5}]);
    let base = json!({"prov": {"models": {"m": {"tiers": tiers.clone()}}}});
    let discounted = json!({"prov": {"models": {"m": {
        "tiers": tiers.clone(),
        "discount": 0.35,
        "discount_note": "限时促销"
    }}}});

    let full = cost(&base, "m");
    let cut = cost(&discounted, "m");
    assert!(full > 0.0, "基准价不应为 0：{full}");
    assert!(
        (cut - full * 0.35).abs() < 1e-9,
        "折扣应作用于整笔价格（期望 {}，实际 {cut}）",
        full * 0.35
    );

    // 因子 1.0 = 不打折（与没有该字段一致）
    let noop = json!({"prov": {"models": {"m": {"tiers": tiers.clone(), "discount": 1.0}}}});
    assert!(
        (cost(&noop, "m") - full).abs() < 1e-9,
        "factor=1 应与原价一致"
    );

    // 显式 modifiers 写法（v2 形状）与简写等价
    let explicit = json!({"prov": {"models": {"m": {
        "tiers": tiers.clone(),
        "modifiers": [{"type": "discount", "factor": 0.35, "note": "限时促销"}]
    }}}});
    assert!(
        (cost(&explicit, "m") - cut).abs() < 1e-9,
        "简写 discount 与 modifiers[].discount 应等价"
    );
}
