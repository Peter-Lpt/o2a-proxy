//! o2a-quota：订阅额度适配器（适配器抛错/超时一律降级为 None，由上层决定回退）。
//!
//! 隔离原则：
//! 1. 目录隔离：base + registry + 每适配器一文件；新增供应商 = 新文件 + 注册一行
//! 2. 依赖隔离：适配器只通过 [`base::QuotaContext`] 取数，禁止读 config/全局状态
//! 3. 失败隔离：适配器抛错/超时 → 返回 None（上层降级 local 并标 stale），绝不外泄
//! 4. 端隔离：HTTP 端点属于 engine（M5 接线），本 crate 只提供快照 API
//!
//! 与基准实现的已知差异（有意为之）：
//! - 只提供 async 入口 [`registry::get_snapshot_async`]（engine 是 tokio 单线程异步；
//!   基准实现的同步 get_snapshot/run_until_complete 包装不再需要）
//! - `iter_records` 的文件扫描范围按 since 日期..=今天 全覆盖，修正按天数推算在
//!   跨日滚动窗边缘（since 在昨日深夜、真实 now 在今日凌晨）漏扫昨日文件导致
//!   用量少计的问题
//! - token_file 相对路径按当前工作目录解析（基准实现按项目根定位）

pub mod adapters;
pub mod base;
pub mod registry;
pub mod stats_util;

pub use base::{
    empty_window, make_snapshot, py_round1, window_start, NowFn, QuotaContext, QuotaError,
    TTLCache, UPSTREAM_TIMEOUT_S,
};
pub use registry::{
    get_snapshot_async, registered_adapters, resolve_adapter_name, QuotaAdapter, Registry,
};
