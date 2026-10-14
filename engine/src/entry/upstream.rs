//! 上游 `/models` 拉取：超时解析、并发取名字与失败可见性计数。

use std::collections::HashMap;
use std::time::Duration;

use serde_json::Value;

use o2a_config::{Account, ProxySettings};

use super::state::{account_display, account_key};

/// 上游 `/models` 拉取超时的缺省值与夹取区间（毫秒）：太小会把慢网关误判成失败，
/// 太大则入口启动/热重载被一个坏账号拖住。配置项 `entry.upstream_timeout_ms`。
const UPSTREAM_TIMEOUT_DEFAULT_MS: u64 = 5_000;
const UPSTREAM_TIMEOUT_MIN_MS: u64 = 500;
const UPSTREAM_TIMEOUT_MAX_MS: u64 = 60_000;

/// 从磁盘配置的 `entry.upstream_timeout_ms` 解析拉取超时。
///
/// 缺失 = [`UPSTREAM_TIMEOUT_DEFAULT_MS`]；数值越界夹取到
/// [`UPSTREAM_TIMEOUT_MIN_MS`]..[`UPSTREAM_TIMEOUT_MAX_MS`]；类型非法（字符串 / 负数 /
/// 小数等）告警并按默认值回退 —— 一个笔误的超时值不该让整个入口装配失败。
/// 只在装配时（[`super::app::assemble_entry_state`]）解析，热重载走同一条路径，因此也自动生效。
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

/// 上游 `/models` 拉取结果：名字表 + 可见性计数（装配日志与 `/status` 用）。
///
/// 拉取失败的账号**缺席** `names`（该账号退回「只认服务发布名」）；失败清单单独带出来，
/// 让日志与 `/status` 能说清「哪个账号没取到」，而不是只剩名字表的静默变化。
pub struct UpstreamFetch {
    /// 账号归并键 → 上游模型名；失败的账号缺席
    pub names: HashMap<String, Vec<String>>,
    /// 实际发起拉取的账号数（没有端点或密钥、压根没发请求的账号不计入）
    pub total: usize,
    /// 拉取失败的账号显示名（配置顺序；供日志与 `/status` 列出）
    pub failed: Vec<String>,
    /// 拉取失败的账号归并键（与 `failed` 同序）：退化留痕时用来排除
    /// 「唯一裸名的既有提供方自己就是失败账号」这种不构成退化的情形。
    pub failed_keys: Vec<String>,
}

/// 账号归并键 → 上游 `/models` 模型名：并发拉取，单账号失败只告警并缺席
/// （该账号退回「只认服务发布名」），不阻塞入口启动。
///
/// `timeout` 由 [`upstream_timeout`] 从 `entry.upstream_timeout_ms` 解析；拉取结束后按账号
/// 汇总一条结论（成功 N / 失败 M，失败时列出显示名），失败可见性不靠调用方拼装。
/// `proxy` 是引擎启动时解析的出网代理（顶层 `proxy` 块）：拉起时若所需上游在墙外，
/// 这一处漏了代理会在入口装配阶段静默少一批模型名。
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
        // 端点优先 OpenAI（同一账号通常两者都配），只有 Anthropic 的账号用
        // `{anthropic_url}/models`：Anthropic 协议同样提供模型列表，此前只认 openai_url，
        // 导致纯 Claude 账号在入口里贡献不了名字（裸名缺提供方 → 静默少一个可选账号）。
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
    // 装配/重载时按账号汇总：成功 N / 失败 M，失败时把账号显示名列全（避免只打一行
    // 「某账号失败」，用户看不出名字表里少了谁）。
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
    }
}

/// 与桌面端 `models_url` 同口径：去掉 `/chat/completions` 后请求 `/models`。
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

/// Anthropic 协议取模型列表要带的头（`GET {anthropic_url}/models`；值固定用稳定版标识）。
const ANTHROPIC_VERSION: &str = "2023-06-01";

/// 拉一个账号的上游模型列表（不设 UA：部分网关按 UA 拦截；失败返回 None）。
/// `timeout` 由调用方传入（`entry.upstream_timeout_ms` 解析结果），不再写死。
/// `anthropic` = 用 Anthropic 形状请求（`x-api-key` + `anthropic-version`），否则 Bearer。
async fn fetch_models_once(
    url: &str,
    api_key: &str,
    timeout: Duration,
    anthropic: bool,
    proxy: &ProxySettings,
) -> Option<Vec<String>> {
    // 一次性 client 也要挂代理：墙外网关的模型列表拉不到，入口会静默少一批可选模型名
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
