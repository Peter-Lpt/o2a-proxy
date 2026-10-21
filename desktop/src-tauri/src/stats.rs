//! 统计查询：实现已下沉到 [`o2a_stats::aggregate`]（与 CLI 共用一份聚合/计费口径）。
//!
//! 这里只做再导出，保持既有调用点（`stats::get_stats` / `stats::get_daily` /
//! `stats::get_live` / `stats::StatsQuery`）不变。

pub use o2a_stats::aggregate::{get_daily, get_live, get_stats, StatsQuery};
