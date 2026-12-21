//! o2a-pricing：定价解析与求值（Rust 引擎侧）。
//! 组成两部分：
//! - `entry` / `resolve` / `evaluate`：求值路径
//!   （已由 `pricing/golden/cases.json` 29 用例 golden 固化）
//! - `schema` / `fingerprint` / `plans`：归一化、指纹与套餐目录
//!   （golden 只覆盖 resolve/evaluate，这三块由本 crate 自带 fixture 单测钉死语义）
//!
//! 模块划分：
//! - `schema`      v1/v2/v3 归一化（fingerprint 依赖）
//! - `entry`       单条目归一化（元组形态，evaluate 用；desktop 版逐字保留）
//! - `resolve`     覆盖链：服务级 > 账号级 > 模型级 + v3 事件时间规则
//! - `evaluate`    求值：components × 用量 → total（f64）
//! - `fingerprint` 价格目录指纹（缓存失效用）
//! - `plans`       套餐目录（load_plans/get_plan/plan_windows_to_snapshot/指纹）

pub mod entry;
pub mod evaluate;
pub mod fingerprint;
pub mod plans;
pub mod resolve;
pub mod schema;

pub use entry::{entry_to_v2, parse_range};
pub use evaluate::{evaluate, resolve_cost, resolve_cost_opt, TokenUsage};
pub use fingerprint::pricing_fingerprint;
pub use plans::{get_plan, load_plans, plan_windows_to_snapshot, plans_fingerprint};
pub use resolve::{resolve_entry, resolve_entry_at};
pub use schema::{normalize_pricing, validate_pricing_rules};

/// v1 缺省回退比例（tier 未声明 cache_hit/cache_miss 时，缓存分量取 input 的该倍数）
pub const CACHE_READ_RATIO: f64 = 0.2;
pub const CACHE_WRITE_RATIO: f64 = 1.0;

/// 缺省币种（pricing 未声明 currency 时使用）
pub const DEFAULT_CURRENCY: &str = "CNY";
