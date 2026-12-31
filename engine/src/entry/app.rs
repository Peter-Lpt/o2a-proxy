//! 运行态装配与名字表热替换：装配入口状态、构建 [`EntryApp`]、按磁盘配置重载。

use std::sync::{Arc, RwLock};

use serde_json::Value;

use o2a_config::{ConfigSnapshot, EntrySettings, Service, DEFAULT_ENTRY_PORT};

use crate::state::{EngineState, ServiceState};

use super::direct::account_direct_services;
use super::state::EntryState;
use super::upstream::{
    fetch_upstream_names_with_cache, models_cache_path, upstream_timeout, UpstreamFetch,
};

fn entry_members(
    services: Vec<Service>,
    accounts: Vec<o2a_config::Account>,
    selected: &[String],
) -> (Vec<Service>, Vec<o2a_config::Account>) {
    let services = crate::select_services(services, None)
        .into_iter()
        .filter(|s| !s.is_entry())
        .collect();
    crate::pick_by_accounts(services, accounts, selected)
}

/// 装配入口运行态：参与账号 → 转发单元 → 上游模型名 → 名字表。
///
/// - 参与账号：`cfg.accounts` 为空 = 全部已配置账号（动态全集，不做启动快照）
/// - 转发单元：参与账号下 enabled 的普通服务；没有非钉选服务的账号合成"账号直达"
/// - 名字来源：各参与账号上游 `/models`（单账号失败回退该账号的服务发布名）
pub(super) async fn assemble_entry_state(
    engine: &Arc<EngineState>,
    cfg: &EntrySettings,
    snapshot: ConfigSnapshot,
) -> anyhow::Result<Arc<EntryState>> {
    let cfg_raw = snapshot.raw;
    let top_token = cfg_raw
        .get("auth_token")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_string();
    // 上游拉取超时从磁盘配置现读（缺失 = 5000ms，越界夹取，非法值告警回退默认）：
    // 热重载与启动共用本函数，所以配置改动随热重载自动生效。
    let timeout = upstream_timeout(&cfg_raw);

    let configured_total = snapshot.accounts.len();
    let (members, accounts) = entry_members(snapshot.services, snapshot.accounts, &cfg.accounts);
    // 拉名字表：成功即落盘，失败的账号用缓存顶上。
    let cache_path = models_cache_path(Some(engine.config_path.as_path()));
    let upstream = fetch_upstream_names_with_cache(
        &accounts,
        timeout,
        &engine.proxy,
        Some(cache_path.as_path()),
    )
    .await;
    let fetched_at = chrono::Utc::now().format("%Y-%m-%dT%H:%M:%SZ").to_string();
    let directs = account_direct_services(&accounts, &members, &top_token);

    let mut states: Vec<Arc<ServiceState>> = Vec::new();
    for svc in &members {
        tracing::info!(
            "入口装载: {} mode={} model={}",
            svc.name,
            svc.mode().as_str(),
            svc.model
        );
        states.push(engine.build_service_state(svc.clone()));
    }
    for d in directs {
        tracing::info!("[entry] 入口装载(账号直达): {}", d.name);
        states.push(engine.build_service_state(d));
    }
    // 名字表为空要给出明确结论（入口照样绑端口，但 /v1/models 空、所有请求 400）：
    // 按「没有参与账号 / 账号被 entry.accounts 过滤 / 账号都没有可用服务且上游也没取到」
    // 分别说清原因，并给出可操作建议。这里只记 error，不改既有启动语义。
    if accounts.is_empty() || states.is_empty() {
        let reason = if accounts.is_empty() {
            if configured_total == 0 {
                "config.json 里没有配置任何账号"
            } else {
                "配置里有账号，但都不在参与清单 entry.accounts（或启动参数 --entry-accounts）里"
            }
        } else {
            "参与账号都没有可用服务（缺端点或密钥），上游模型列表也没取到"
        };
        tracing::error!(
            "[entry] 入口名字表为空（{reason}）：入口仍会绑定端口，但 /v1/models 返回空、所有请求都会 400。\
             请检查 entry.accounts 参与账号勾选、账号端点（openai_url/anthropic_url）与 Key（auth.json 或 accounts[].api_key）"
        );
    }
    let UpstreamFetch {
        names,
        total,
        failed,
        failed_keys,
        cached,
    } = upstream;
    let mut es = EntryState::build_with(states, accounts, names, cfg);
    es.upstream_total = total;
    es.upstream_failed = failed;
    es.upstream_failed_keys = failed_keys;
    es.upstream_cached = cached;
    es.models_fetched_at = fetched_at;
    // 退化路由留痕：本次有账号拉取失败时，唯一裸名可能还有没取到列表的提供方（只写日志）。
    es.warn_degraded_bare_routes();
    let es = Arc::new(es);
    // 有转发单元但一个可调用名字都没有（上游列表没取到、服务也没发布名字）：
    // 与"没有账号/没有服务"同样致命，单独说清，避免只看到空 /v1/models 不知所以。
    if !es.states.is_empty() && es.candidates.is_empty() {
        tracing::error!(
            "[entry] 入口没有任何可调用的对外名（转发单元 {} 个）：/v1/models 会返回空、所有请求都会 400。\
             请检查参与账号的上游 /models 是否可达（entry.upstream_timeout_ms 当前配置）、\
             以及服务是否发布了对外名或配置 entry.models 白名单",
            es.states.len()
        );
    }
    // 重名检测提示（启用门禁在桌面端；引擎侧把歧义裸名打出来）
    for (name, accounts) in es.ambiguous_names() {
        tracing::warn!(
            "[重名检测] 裸名 '{name}' 由 {} 个账号提供（{}）；入口调用需用 账号名/{name}",
            accounts.len(),
            accounts.join(", ")
        );
    }
    tracing::info!(
        "[entry] 装配完成：{} 个转发单元 / {} 个对外名；上游模型成功拉取 {} 个名字，拉取失败 {} 个账号",
        es.states.len(),
        es.candidates.len(),
        es.upstream_names,
        es.upstream_failed.len()
    );
    if !es.upstream_cached.is_empty() {
        tracing::warn!(
            "[entry] 名字表有 {} 个账号的名字来自落盘缓存（可能已过期）：{}",
            es.upstream_cached.len(),
            es.upstream_cached.join(", ")
        );
    }
    Ok(es)
}

/// 由入口服务装配可运行的入口实例（`state::start_service` 调用）。
///
/// 入口服务是唯一事实来源：参与账号、白名单、主模型、重名收窄都从它的字段来，
/// 顶层 `entry` 块只在配置加载期被编译成这条服务。
pub async fn build_entry_app(
    engine: &Arc<EngineState>,
    entry_svc: &Service,
) -> anyhow::Result<Arc<EntryApp>> {
    let snapshot = load_snapshot(engine)?;
    let cfg = entry_settings_for(&snapshot.raw, Some(entry_svc), &engine.entry_cli_members);
    let port = cfg.port;
    let es = assemble_entry_state(engine, &cfg, snapshot).await?;
    // 热重载兜底只保留启动参数：配置里的参与账号留空 = 全部账号的动态全集，
    // 不能把构建时那份配置快照固化下来（否则新增/改名账号永远进不来）。
    Ok(EntryApp::new(
        es,
        engine.clone(),
        engine.entry_cli_members.clone(),
        port,
        (entry_svc.id.clone(), entry_svc.name.clone()),
    ))
}

fn load_snapshot(engine: &EngineState) -> anyhow::Result<ConfigSnapshot> {
    o2a_config::load_snapshot_at(&engine.config_path).map_err(anyhow::Error::msg)
}

/// 解析本次生效的入口设置（启动与热重载共用，避免两条路径各写一遍而走样）。
///
/// 顺序即契约：入口服务的字段优先；拿不到入口服务（配置里既没有 `kind = entry`
/// 的服务、顶层 `entry` 块也没编译出服务）时回退解析顶层 `entry` 块；
/// `accounts_fallback` 只在配置未指定参与账号时兜底（启动传 `--entry-accounts`，
/// 热重载传构建时那份，二者同源）。
fn entry_settings_for(
    raw: &Value,
    entry_svc: Option<&Service>,
    accounts_fallback: &[String],
) -> EntrySettings {
    let mut cfg = match entry_svc {
        Some(svc) => EntrySettings::from_service(svc),
        None => o2a_config::resolve_entry_settings(raw),
    };
    if cfg.accounts.is_empty() && !accounts_fallback.is_empty() {
        cfg.accounts = accounts_fallback.to_vec();
    }
    cfg
}

/// 入口运行态：名字表可整体热替换（`/_reload`），监听端口本身不变。
pub struct EntryApp {
    inner: RwLock<Arc<EntryState>>,
    reload: Option<ReloadCtx>,
    port: u16,
    /// 入口身份（服务 id + 显示名）：统计落 entry 维度、日志与响应标注用。
    /// 重载时按磁盘上的入口服务刷新（id 稳定，名称可改）。
    identity: RwLock<(String, String)>,
}

struct ReloadCtx {
    engine: Arc<EngineState>,
    /// 参与聚合的账号（桌面端启动时按已配置账号传入；空 = 全部）
    accounts: Vec<String>,
}

impl EntryApp {
    /// 静态入口（仅测试用：无热重载上下文）。
    #[cfg(test)]
    pub fn stateless(es: Arc<EntryState>) -> Arc<Self> {
        Arc::new(Self {
            inner: RwLock::new(es),
            reload: None,
            port: 0,
            identity: RwLock::new((String::new(), String::new())),
        })
    }

    /// 可热重载的入口（由入口服务装配时使用）。
    ///
    /// `identity` = 入口服务的 (id, 显示名)，随请求写入统计的入口维度。
    pub fn new(
        es: Arc<EntryState>,
        engine: Arc<EngineState>,
        accounts: Vec<String>,
        port: u16,
        identity: (String, String),
    ) -> Arc<Self> {
        let port = if port > 0 { port } else { DEFAULT_ENTRY_PORT };
        Arc::new(Self {
            inner: RwLock::new(es),
            reload: Some(ReloadCtx { engine, accounts }),
            port,
            identity: RwLock::new(identity),
        })
    }

    /// 当前名字表（每请求取一次；重载期间的请求仍走旧表，天然无锁竞争）。
    pub fn state(&self) -> Arc<EntryState> {
        self.inner.read().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// 入口监听端口：构造时由入口服务声明（0 = 未指定，按缺省端口取 DEFAULT_ENTRY_PORT），
    /// 与 `state::start_service` 实际绑定的端口同源（绑定后不再回写）。
    pub fn port(&self) -> u16 {
        self.port
    }

    /// 重载上下文里的引擎（无热重载的静态实例返回 None）。
    pub fn engine(&self) -> Option<Arc<EngineState>> {
        self.reload.as_ref().map(|c| c.engine.clone())
    }

    /// 用另一份已装配好的运行态就地替换名字表与身份。
    ///
    /// 热重载的提交阶段调用：正在服务的 router 持有本实例的 Arc，替换实例本身
    /// 不会影响它，必须把新表装进同一个实例（在途请求仍按各自持有的旧 Arc 收尾）。
    pub fn install_state(&self, other: &EntryApp) {
        *self.inner.write().unwrap_or_else(|e| e.into_inner()) = other.state();
        *self.identity.write().unwrap_or_else(|e| e.into_inner()) = other.identity();
    }

    /// 入口身份 (id, 显示名)；未命名时 id 兜底。
    pub fn identity(&self) -> (String, String) {
        self.identity
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// 按磁盘上的最新 config.json 重建服务状态与名字表并原子切换。
    ///
    /// 端口绑定不在重载范围（监听 socket 已建立）：端口变更只告警，
    /// 由服务的换端口重启路径落地（`kind = entry` 与普通服务同一套 diff）。
    pub async fn reload(&self) -> anyhow::Result<usize> {
        let Some(ctx) = &self.reload else {
            anyhow::bail!("该入口实例不支持热重载");
        };
        // 重载基准 = 磁盘上那条入口服务（顶层 `entry` 块已在加载期编译成服务）。
        let snapshot = load_snapshot(&ctx.engine)?;
        let entry_svc = snapshot.services.iter().find(|s| s.is_entry());
        let entry_cfg = entry_settings_for(&snapshot.raw, entry_svc, &ctx.accounts);
        if entry_cfg.port != self.port {
            tracing::warn!(
                "[entry] 端口 {} → {}：端口变更需换端口重启（本次仍监听 {}）",
                self.port,
                entry_cfg.port,
                self.port
            );
        }
        let identity = entry_svc.map(|s| (s.id.clone(), s.name.clone()));
        let es = assemble_entry_state(&ctx.engine, &entry_cfg, snapshot).await?;
        let n = es.states.len();
        let names = es.candidates.len();
        // 提交：装配成功之后才写名字表与身份。此前先写 identity 再装配，装配失败会留下
        // 「名字表是旧的、身份已是新的」半提交态（/status、/health 与记账身份都会短暂混合）。
        if let Some(identity) = identity {
            *self.identity.write().unwrap_or_else(|e| e.into_inner()) = identity;
        }
        *self.inner.write().unwrap_or_else(|e| e.into_inner()) = es;
        tracing::info!("[entry] 热重载完成：{n} 个转发单元 / {names} 个对外名");
        Ok(n)
    }

    /// 重拉各账号上游 `/models` 并替换名字表（`POST /_refresh_models`）。
    ///
    /// 核对磁盘上的参与账号后复用现有转发单元，不动端口与连接池。
    /// 刷新后名字表为空则不提交，保留旧表。
    pub async fn refresh_models(&self) -> anyhow::Result<usize> {
        let Some(ctx) = &self.reload else {
            anyhow::bail!("该入口实例不支持刷新模型列表");
        };
        // 沿用已装载的转发单元，只换名字表。
        let current = self.state();
        let snapshot = load_snapshot(&ctx.engine)?;
        let entry_svc = snapshot.services.iter().find(|s| s.is_entry());
        let entry_cfg = entry_settings_for(&snapshot.raw, entry_svc, &ctx.accounts);
        let (members, accounts) =
            entry_members(snapshot.services, snapshot.accounts, &entry_cfg.accounts);
        // 刷新会复用 current.states。成员已变时不能拿新账号探测，再让旧账号通过旧服务回到名字表。
        let expected: std::collections::HashSet<_> = accounts
            .iter()
            .chain(members.iter().map(|s| &s.account))
            .map(|a| super::state::account_key(&a.id, &a.name))
            .collect();
        if expected.len() != current.accounts.len()
            || current.accounts.iter().any(|a| !expected.contains(&a.key))
        {
            anyhow::bail!("聚合参与账号已变更，请先重新加载配置");
        }
        let cfg_raw = snapshot.raw;
        let timeout = upstream_timeout(&cfg_raw);
        let cache_path = models_cache_path(Some(ctx.engine.config_path.as_path()));
        let upstream = fetch_upstream_names_with_cache(
            &accounts,
            timeout,
            &ctx.engine.proxy,
            Some(cache_path.as_path()),
        )
        .await;
        let fetched_at = chrono::Utc::now().format("%Y-%m-%dT%H:%M:%SZ").to_string();
        let UpstreamFetch {
            names,
            total,
            failed,
            failed_keys,
            cached,
        } = upstream;
        let mut next = EntryState::build_with(current.states.clone(), accounts, names, &entry_cfg);
        if next.candidates.is_empty() {
            anyhow::bail!(
                "刷新后没有任何可调用的对外名（上游 {} 个账号全部失败或未配置），保留原名字表",
                total
            );
        }
        next.upstream_total = total;
        next.upstream_failed = failed;
        next.upstream_failed_keys = failed_keys;
        next.upstream_cached = cached;
        next.models_fetched_at = fetched_at;
        let n = next.candidates.len();
        // 上游较慢时可能已有新配置生效。只允许用本次刷新开始时的那份状态提交结果。
        let mut live = self.inner.write().unwrap_or_else(|e| e.into_inner());
        if !Arc::ptr_eq(&live, &current) {
            anyhow::bail!("刷新期间聚合配置或路由已更新，已丢弃本次结果");
        }
        *live = Arc::new(next);
        tracing::info!("[entry] 模型列表刷新完成：{n} 个对外名");
        Ok(n)
    }
}
