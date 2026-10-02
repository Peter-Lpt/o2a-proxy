//! o2a-stats 集成测试的公共夹具：临时目录、`CacheStatsConfig` 的几种常用形状、
//! `Usage` 构造与 JSONL 读取。
//!
//! 临时目录前缀仍由调用方给出：排查 `/tmp` 残留时一眼能看出是哪个用例留下的，
//! 这里只统一「先删后建」的做法。

use std::fs;
use std::path::{Path, PathBuf};

use serde_json::Value;

use o2a_stats::stats::{CacheStatsConfig, Usage};

/// 建一个名为 `{prefix}-{tag}-{pid}` 的临时目录；已存在则先整个删掉再建。
#[allow(dead_code, reason = "测试夹具按需取用")]
pub fn tmp_dir(prefix: &str, tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("{prefix}-{tag}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

/// `integration.rs` 那套语义的配置：保留 30 天、`account_name` 由账号拼出、
/// 走真实计价（`pricing_path` 指向目录下的 `pricing.json`）。
#[allow(dead_code, reason = "测试夹具按需取用")]
pub fn cfg(dir: &Path, service: &str, service_id: &str, account: &str) -> CacheStatsConfig {
    CacheStatsConfig {
        stats_dir: dir.to_path_buf(),
        retention_days: 30,
        service: service.into(),
        service_id: service_id.into(),
        account: account.into(),
        account_name: format!("{account}-name"),
        no_cost: false,
        pricing_path: Some(dir.join("pricing.json")),
    }
}

/// `cfg` 的变体：不计价（`no_cost`）、账户名为空、不指定计价目录。
/// `cleanup_ancillary.rs` 与 `multi_writer.rs` 用它聚焦文件清理 / 聚合写入。
#[allow(dead_code, reason = "测试夹具按需取用")]
pub fn cfg_no_cost(dir: &Path) -> CacheStatsConfig {
    CacheStatsConfig {
        account_name: String::new(),
        no_cost: true,
        pricing_path: None,
        ..cfg(dir, "svc", "svc-id", "acc-1")
    }
}

/// `cfg` 的变体：保留期由调用方给、`account_name` 固定为 `a1`、不指定计价目录。
/// `cleanup_race.rs` 用它把保留期压到 1 天 / 0 天。
#[allow(dead_code, reason = "测试夹具按需取用")]
pub fn cfg_retention(dir: &Path, retention_days: i64) -> CacheStatsConfig {
    CacheStatsConfig {
        retention_days,
        account_name: "a1".into(),
        pricing_path: None,
        ..cfg(dir, "svc", "svc-id", "acc-1")
    }
}

/// 四项 token 计数一次给全的 `Usage`。
#[allow(dead_code, reason = "测试夹具按需取用")]
pub fn usage(input: i64, cache_read: i64, cache_write: i64, output: i64) -> Usage {
    Usage {
        input_tokens: input,
        cache_read_input_tokens: cache_read,
        cache_creation_input_tokens: cache_write,
        output_tokens: output,
    }
}

/// 按路径读 JSONL：空行跳过，坏行丢弃（不 panic）。
#[allow(dead_code, reason = "测试夹具按需取用")]
pub fn read_jsonl(path: &Path) -> Vec<Value> {
    fs::read_to_string(path)
        .unwrap_or_default()
        .lines()
        .filter(|l| !l.trim().is_empty())
        .filter_map(|l| serde_json::from_str::<Value>(l).ok())
        .collect()
}
