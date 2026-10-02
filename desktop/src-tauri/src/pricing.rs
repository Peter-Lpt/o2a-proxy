//! pricing 计价：薄转发层。
//!
//! 实现已收敛到 workspace 的 o2a-pricing crate（crates/o2a-pricing/），
//! 此处仅 re-export 保持 `crate::pricing::*` 调用点不变，消除双实现漂移。
//! 跨实现零漂移由共享 golden fixtures 保证：`pricing/golden/cases.json` 只有
//! crate 侧在跑（crates/o2a-pricing/tests/golden.rs），桌面端不再复制一份 ——
//! 复制出来的副本必须手工同步，正是它要防的漂移本身。

// 模块本身为私有（lib.rs `mod pricing;`），非 resolve_cost 的 re-export 在
// 非 test 构建下无 crate 内使用方；tests 通过 `use super::*` 取用。
#[allow(
    unused_imports,
    reason = "re-export 供 tests 通过 `use super::*` 取用，非 test 构建下没有 crate 内使用方"
)]
pub use o2a_pricing::{evaluate, resolve_cost, resolve_entry};

#[cfg(test)]
mod tests {
    use super::*;

    /// re-export 绑定回归：确认桌面端拿到的确实是 crate 的实现（而非历史副本），
    /// 且 v2 组件 + 折扣口径按预期计价。共享 golden 用例已由 crate 侧覆盖，
    /// 这里只留一条最小绑定用例，避免两份副本互相漂移。
    #[test]
    fn v2_components_and_discount() {
        let pricing = serde_json::json!({"p": {"models": {"m": {
            "components": {"input": 2.0, "output": 8.0, "cache_read": 0.4, "cache_write": 2.0},
            "modifiers": [{"type": "discount", "factor": 0.5}]
        }}}});
        let entry = resolve_entry(&pricing, "m", &[], "").unwrap();
        let total = evaluate(entry, 1_000_000, 0, 0, 1_000_000, 0, None);
        assert!((total - 5.0).abs() < 1e-12);
    }
}
