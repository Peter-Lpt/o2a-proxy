//! o2a-stats：缓存统计（JSONL 记录 + 小时聚合 + 计费重放 + 账号归并）。
//! 口径基准：本 crate 写入侧产出的记录格式与聚合结构（`build_record` /
//! `update_hourly_summary`）就是唯一事实来源，读侧（本 crate 的读路径与桌面端）都遵循它。

pub mod aggregate;
pub mod pyround;
pub mod query;
pub mod registry;
pub mod replay;
pub mod speed;
pub mod stats;

pub use aggregate::{get_daily, get_live, get_stats, MonthCum, StatsQuery};
pub use pyround::{py_round, thousands};
pub use query::{get_account_summary, ServiceSummaryRef, StatsEnv};
pub use registry::{is_cache_stats_enabled, StatsRegistry};
pub use replay::{
    month_seed_before, month_tokens_by_account, record_account, record_tokens, replay_cost,
    replay_cost_opt, ReplayCtx,
};
pub use speed::{output_tokens_per_sec, speed_seconds, MIN_GEN_WINDOW_MS};
pub use stats::{CacheStats, CacheStatsConfig, ConsistencyReport, Usage};
