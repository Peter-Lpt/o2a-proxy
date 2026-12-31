//! o2a-config：配置模型与加载。
//! 模块划分：
//! - [`paths`]：O2A_CONFIG / O2A_AUTH / O2A_PRICING / O2A_PLANS 路径解析、URL 归一化
//! - [`model`]：Account / Service 数据模型与 mode 推导
//! - [`load`]：auth.json / config.json 加载、旧结构迁移、service_ids 惰性写回
//!
//! 有意为之的行为选择：
//! - 路径缺省不向上查找标记文件（桌面端总是显式传路径），回退当前工作目录
//! - listen_address / max_tokens 非法数值：回退默认值并警告，不让整个引擎起不来
//! - 统计设置由环境变量或顶层字段显式给出，并作为 [`load::StatsSettings`] 返回，
//!   不靠"加载配置"的副作用传递（env 优先级不变）

pub mod load;
pub mod model;
pub mod paths;
pub mod storage;

pub use load::{
    ensure_service_ids, entry_service, entry_service_from_block, is_reserved_service_id,
    load_accounts_at, load_auth_from, load_config, load_config_at, load_config_readonly_at,
    load_snapshot_at, new_service_id, normalize_entry_service, parse_accounts, parse_openai_api,
    parse_service_enabled, resolve_api_key, resolve_entry_settings, resolve_proxy_settings,
    resolve_retry_settings, resolve_stats_settings, ConfigSnapshot, EntrySettings, ProxySettings,
    RetrySettings, StatsSettings, DEFAULT_ENTRY_PORT, ENTRY_SERVICE_ID, RESERVED_SERVICE_IDS,
};
pub use model::{
    coerce_int, entry_placeholder_account, normalize_pricing_value, truthy, Account,
    AccountDefaults, AccountKind, ClientKind, DispatchMode, ModelPolicy, ModelsMap, OpenaiApi,
    PricingMode, Service, ServiceKind, ThinkingMode, UpstreamApi,
};
pub use paths::{
    normalize_image_url, normalize_openai_url, normalize_speech_url, normalize_transcription_url,
    normalize_video_url, resolve_auth_path, resolve_config_path, resolve_data_file_path,
    resolve_plans_path, resolve_pricing_path, responses_url,
};
