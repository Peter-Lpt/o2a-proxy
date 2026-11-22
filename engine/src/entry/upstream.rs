//! 上游 `/models` 拉取：超时解析、并发取名字与失败可见性计数。

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde_json::{json, Value};

use o2a_config::{Account, ProxySettings};

use super::state::{account_display, account_key};

/// 拉取超时的缺省值与夹取区间（毫秒），配置项 `entry.upstream_timeout_ms`。
const UPSTREAM_TIMEOUT_DEFAULT_MS: u64 = 5_000;
const UPSTREAM_TIMEOUT_MIN_MS: u64 = 500;
const UPSTREAM_TIMEOUT_MAX_MS: u64 = 60_000;

/// 解析拉取超时：缺失用缺省值，越界夹取，类型非法告警并回退缺省。
pub(super) fn upstream_timeout(cfg_raw: &Value) -> Duration {
    let Some(raw) = cfg_raw.pointer("/entry/upstream_timeout_ms") else {
        return Duration::from_millis(UPSTREAM_TIMEOUT_DEFAULT_MS);
    };
    let Some(ms) = raw.as_u64() else {
        tracing::warn!(
            "[entry] entry.upstream_timeout_ms={raw} 非法（需为非负整数毫秒），回退默认 {UPSTREAM_TIMEOUT_DEFAULT_MS}ms"
        );
        return Duration::from_millis(UPSTREAM_TIMEOUT_DEFAULT_MS);
    };
    let clamped = ms.clamp(UPSTREAM_TIMEOUT_MIN_MS, UPSTREAM_TIMEOUT_MAX_MS);
    if clamped != ms {
        tracing::warn!(
            "[entry] entry.upstream_timeout_ms={ms} 超出 [{UPSTREAM_TIMEOUT_MIN_MS}, {UPSTREAM_TIMEOUT_MAX_MS}]，夹取为 {clamped}ms"
        );
    }
    Duration::from_millis(clamped)
}

/// 上游 `/models` 拉取结果：名字表 + 失败可见性计数。
pub struct UpstreamFetch {
    /// 账号归并键 → 上游模型名；拉取失败的账号缺席
    pub names: HashMap<String, Vec<String>>,
    /// 实际发起拉取的账号数（无端点或密钥的不计入）
    pub total: usize,
    /// 拉取失败的账号显示名
    pub failed: Vec<String>,
    /// 拉取失败的账号归并键（与 `failed` 同序），供退化路由留痕排除
    pub failed_keys: Vec<String>,
    /// 拉取失败但由落盘缓存补上名字的账号显示名（名单可能已过期）
    pub cached: Vec<String>,
}

/// 并发拉取各账号上游 `/models`：单账号失败只告警并缺席，不阻塞入口启动。
pub async fn fetch_upstream_names(
    accounts: &[Account],
    timeout: Duration,
    proxy: &ProxySettings,
) -> UpstreamFetch {
    let mut jobs = Vec::new();
    let mut skipped: Vec<String> = Vec::new();
    for a in accounts {
        let key = account_key(&a.id, &a.name);
        let label = account_display(&a.id, &a.name);
        // 端点优先 OpenAI，只有 Anthropic 的账号用 `{anthropic_url}/models`。
        let (url, anthropic) = match models_url(&a.openai_url) {
            Some(u) => (u, false),
            None => match models_url(&a.anthropic_url) {
                Some(u) => (u, true),
                None => {
                    skipped.push(label);
                    continue;
                }
            },
        };
        if a.api_key.trim().is_empty() {
            skipped.push(label);
            continue;
        }
        let api_key = a.api_key.clone();
        let proxy = proxy.clone();
        let job = tokio::spawn(async move {
            fetch_models_once(&url, &api_key, timeout, anthropic, &proxy).await
        });
        jobs.push((key, label, job));
    }
    let total = jobs.len();
    let mut names = HashMap::new();
    let mut failed: Vec<String> = Vec::new();
    let mut failed_keys: Vec<String> = Vec::new();
    for (key, label, job) in jobs {
        match job.await {
            Ok(Some(list)) => {
                tracing::info!("[entry] 账号 '{label}' 上游模型 {} 个", list.len());
                names.insert(key, list);
            }
            Ok(None) => {
                tracing::warn!("[entry] 账号 '{label}' 上游模型列表拉取失败，该账号回退服务发布名");
                failed_keys.push(key);
                failed.push(label);
            }
            Err(e) => {
                tracing::warn!("[entry] 账号 '{label}' 上游模型任务失败: {e}");
                failed_keys.push(key);
                failed.push(label);
            }
        }
    }
    // 按账号汇总一条结论，失败时列出显示名。
    let ok = names.len();
    if failed.is_empty() {
        tracing::info!(
            "[entry] 上游模型列表：成功 {ok} / 尝试 {total} 个账号，跳过 {} 个（无端点或密钥）",
            skipped.len()
        );
    } else {
        tracing::warn!(
            "[entry] 上游模型列表：成功 {ok} / 失败 {} 个账号（尝试 {total}，跳过 {}），失败账号：{}",
            failed.len(),
            skipped.len(),
            failed.join(", ")
        );
    }
    UpstreamFetch {
        names,
        total,
        failed,
        failed_keys,
        cached: Vec::new(),
    }
}

/// 带落盘兜底的拉取：成功即落盘；拉取失败的账号用上次成功落盘的名字顶着。
///
/// 读失败/写失败都只留痕，不让装配失败。
pub async fn fetch_upstream_names_with_cache(
    accounts: &[Account],
    timeout: Duration,
    proxy: &ProxySettings,
    cache_path: Option<&Path>,
) -> UpstreamFetch {
    let mut fetch = fetch_upstream_names(accounts, timeout, proxy).await;
    let Some(path) = cache_path else {
        return fetch;
    };
    // 旧条目 + 本次成功的新条目（新覆盖旧）。
    let mut to_save = load_models_cache(path);
    for (key, list) in &fetch.names {
        to_save.insert(key.clone(), list.clone());
    }
    // 全失败不写盘，避免清空旧名单。
    let fresh = !fetch.names.is_empty();
    if fresh {
        save_models_cache(path, &to_save);
    }
    // 缺席的账号从缓存补名字。
    let mut recovered: Vec<String> = Vec::new();
    for a in accounts {
        let key = account_key(&a.id, &a.name);
        if fetch.names.contains_key(&key) {
            continue;
        }
        if let Some(list) = to_save.get(&key) {
            if list.is_empty() {
                continue;
            }
            tracing::warn!(
                "[entry] 账号 '{}' 本次没取到上游模型列表，沿用落盘缓存的 {} 个名字（可能已过期）",
                account_display(&a.id, &a.name),
                list.len()
            );
            recovered.push(account_display(&a.id, &a.name));
            fetch.names.insert(key, list.clone());
        }
    }
    if !recovered.is_empty() {
        // 补上缓存的账号已能贡献名字，从失败清单摘出、单记 `cached`。
        let mut i = 0;
        while i < fetch.failed_keys.len() {
            if recovered.iter().any(|l| l == &fetch.failed[i]) {
                fetch.failed_keys.remove(i);
                fetch.failed.remove(i);
            } else {
                i += 1;
            }
        }
        fetch.cached = recovered;
    }
    fetch
}

/// 落盘缓存路径：`O2A_MODELS_CACHE`（文件或目录）优先，否则跟随 config.json 同目录。
const MODELS_CACHE_ENV: &str = "O2A_MODELS_CACHE";
const MODELS_CACHE_FILE: &str = "models-cache.json";
/// 缓存格式版本：结构变更时递增，旧文件按「没有缓存」处理。
const MODELS_CACHE_VERSION: u64 = 1;

/// 上游名字表的落盘缓存路径。
pub(super) fn models_cache_path(config_path: Option<&Path>) -> PathBuf {
    o2a_config::resolve_data_file_path(MODELS_CACHE_ENV, MODELS_CACHE_FILE, config_path)
}

/// 读落盘缓存：缺失、损坏、版本不符都当「没有缓存」，不阻断装配。
pub(super) fn load_models_cache(path: &Path) -> HashMap<String, Vec<String>> {
    let raw = match std::fs::read_to_string(path) {
        Ok(raw) => raw,
        Err(e) => {
            tracing::debug!("[entry] 模型名缓存未读取（{}）：{e}", path.display());
            return HashMap::new();
        }
    };
    let v: Value = match serde_json::from_str(&raw) {
        Ok(v) => v,
        Err(e) => {
            tracing::warn!("[entry] 模型名缓存损坏，已忽略（{}）：{e}", path.display());
            return HashMap::new();
        }
    };
    if v.get("version").and_then(Value::as_u64) != Some(MODELS_CACHE_VERSION) {
        tracing::debug!(
            "[entry] 模型名缓存版本不符（期望 {MODELS_CACHE_VERSION}），已忽略：{}",
            path.display()
        );
        return HashMap::new();
    }
    let mut out: HashMap<String, Vec<String>> = HashMap::new();
    if let Some(map) = v.get("accounts").and_then(Value::as_object) {
        for (key, list) in map {
            let names: Vec<String> = list
                .as_array()
                .map(|a| {
                    a.iter()
                        .filter_map(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(str::to_string)
                        .collect()
                })
                .unwrap_or_default();
            if !names.is_empty() {
                out.insert(key.clone(), names);
            }
        }
    }
    out
}

/// 写落盘缓存：先写临时文件再 rename，避免读到截断的 JSON；失败只 warn。
pub(super) fn save_models_cache(path: &Path, names: &HashMap<String, Vec<String>>) {
    let mut accounts = serde_json::Map::new();
    for (key, list) in names {
        if list.is_empty() {
            continue;
        }
        accounts.insert(key.clone(), json!(list));
    }
    let body = json!({
        "version": MODELS_CACHE_VERSION,
        "saved_at": chrono::Utc::now().format("%Y-%m-%dT%H:%M:%SZ").to_string(),
        "accounts": accounts,
    });
    let text = match serde_json::to_string_pretty(&body) {
        Ok(t) => t,
        Err(e) => {
            tracing::warn!("[entry] 模型名缓存序列化失败：{e}");
            return;
        }
    };
    let tmp = path.with_extension("json.tmp");
    if let Err(e) = std::fs::write(&tmp, text) {
        tracing::warn!("[entry] 模型名缓存写入失败（{}）：{e}", tmp.display());
        return;
    }
    if let Err(e) = std::fs::rename(&tmp, path) {
        tracing::warn!("[entry] 模型名缓存落盘失败（{}）：{e}", path.display());
        let _ = std::fs::remove_file(&tmp);
    }
}

/// 拼出上游 `/models` 地址：去掉 `/chat/completions` 后缀。
fn models_url(base: &str) -> Option<String> {
    let mut u = base.trim().trim_end_matches('/').to_string();
    if u.is_empty() {
        return None;
    }
    if let Some(stripped) = u.strip_suffix("/chat/completions") {
        u = stripped.to_string();
    }
    Some(format!("{u}/models"))
}

/// Anthropic 协议取模型列表要带的版本头。
const ANTHROPIC_VERSION: &str = "2023-06-01";

/// 拉一个账号的上游模型列表；失败返回 None。`anthropic` = 用 Anthropic 头的请求。
async fn fetch_models_once(
    url: &str,
    api_key: &str,
    timeout: Duration,
    anthropic: bool,
    proxy: &ProxySettings,
) -> Option<Vec<String>> {
    let client = crate::net::one_shot_client(proxy, timeout)?;
    let mut req = client.get(url);
    req = if anthropic {
        req.header("x-api-key", api_key.trim())
            .header("anthropic-version", ANTHROPIC_VERSION)
    } else {
        req.bearer_auth(api_key.trim())
    };
    let resp = req.send().await.ok()?;
    if !resp.status().is_success() {
        tracing::warn!("[entry] GET {url} → {}", resp.status());
        return None;
    }
    let body: Value = resp.json().await.ok()?;
    let arr = if body.is_array() {
        body.as_array()?.clone()
    } else {
        body.get("data")
            .or_else(|| body.get("models"))?
            .as_array()?
            .clone()
    };
    let mut out: Vec<String> = Vec::new();
    for m in arr {
        let id = if m.is_string() {
            m.as_str().map(str::to_string)
        } else {
            m.get("id")
                .and_then(Value::as_str)
                .or_else(|| m.get("name").and_then(Value::as_str))
                .map(str::to_string)
        };
        if let Some(id) = id {
            let id = id.trim().to_string();
            if !id.is_empty() && !out.contains(&id) {
                out.push(id);
            }
        }
    }
    out.sort();
    (!out.is_empty()).then_some(out)
}
