//! auth.json / config.json 加载、旧结构迁移、service_ids 惰性写回。
//!
//! 模块划分：
//! - [`parse`]：账号/服务字段的解析与默认值（id 生成、账号默认值、thinking mode）
//! - [`auth`]：auth.json 读取与密钥解析
//! - [`settings`]：stats / retry / entry 三组设置与缺省值
//! - [`registry`]：service_ids.json 登记表与原子写回（稳定 id 的找回）
//! - [`config`]：config.json 主体加载、旧结构迁移与入口块折算

mod auth;
mod config;
mod parse;
mod registry;
mod settings;
#[cfg(test)]
mod tests;

pub use auth::{load_auth_from, resolve_api_key};
pub use config::{
    entry_service, entry_service_from_block, load_accounts_at, load_config, load_config_at,
    load_config_readonly_at, load_snapshot_at, normalize_entry_service, ConfigSnapshot,
};
pub use parse::{
    new_service_id, parse_account_defaults, parse_accounts, parse_openai_api, parse_service_enabled,
};
pub use registry::ensure_service_ids;
pub use settings::{
    is_reserved_service_id, resolve_entry_settings, resolve_proxy_settings, resolve_retry_settings,
    resolve_stats_settings, EntrySettings, ProxySettings, RetrySettings, StatsSettings,
    DEFAULT_ENTRY_PORT, ENTRY_SERVICE_ID, RESERVED_SERVICE_IDS,
};
