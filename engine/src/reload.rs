//! 热重载。
//! - 并发去重：RELOADING 标记已置位时直接返回
//! - 失败回滚：先起新（任一失败 → 清掉本次启动的、抛错回滚，旧 runner 未动）
//! - 提交：停旧（删除/换端口）→ 换新映射 → 原地替换 Service 对象
//! - 503 语义：RELOADING 期间（见 state::reloading）非 /health 请求一律 503 + Retry-After: 2

use std::collections::HashMap;
use std::sync::Arc;

use o2a_config::load_snapshot_at;

use crate::state::{
    diff_services, matches_filter, service_selectable, EngineState, ReloadGuard, RunnerHandle,
};

/// 重载入口：并发去重 + 失败回滚（绝不留半加载状态）。
/// 同一个标志位同时承担 503 语义与重载并发去重（双职）。
/// 守卫 Drop（含 panic 展开）时自动复位。
pub async fn do_reload(state: Arc<EngineState>) {
    match do_reload_result(state).await {
        Ok(_) => {}
        Err(e) => tracing::error!("[reload] 失败，保持旧配置继续运行: {e:#}"),
    }
}

/// 同步返回结果的重载（入口端口用它把成败如实回报给调用方）。
/// 并发去重语义与 [`do_reload`] 一致：正在重载时直接失败，不排队。
pub async fn do_reload_result(state: Arc<EngineState>) -> anyhow::Result<usize> {
    // 未在重载时置位成功；已在重载中（None）→ 并发去重直接返回
    let _guard: ReloadGuard<'_> = match state.reloading.try_begin() {
        Some(g) => g,
        None => anyhow::bail!("重载进行中，请稍后重试"),
    };
    reload_services(&state).await?;
    let n = state
        .runners
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .len();
    // _guard 在此 Drop：标记复位
    Ok(n)
}

async fn reload_services(state: &Arc<EngineState>) -> anyhow::Result<()> {
    let snapshot = load_snapshot_at(&state.config_path).map_err(anyhow::Error::msg)?;
    if snapshot.raw.is_null() && snapshot.services.is_empty() {
        anyhow::bail!("配置文件不存在，保留当前服务");
    }
    let services = snapshot.services;
    let services: Vec<_> = services
        .into_iter()
        .filter(service_selectable)
        .filter(|s| match &state.filter {
            Some(f) => matches_filter(s, f),
            None => true,
        })
        .collect();
    let new: HashMap<String, o2a_config::Service> =
        services.into_iter().map(|s| (s.id.clone(), s)).collect();

    let old: HashMap<String, o2a_config::Service> = state
        .runners
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .iter()
        .map(|(k, r)| {
            (
                k.clone(),
                r.state
                    .service
                    .read()
                    .unwrap_or_else(|e| e.into_inner())
                    .clone(),
            )
        })
        .collect();

    let (start_ids, stop_ids, swap_ids) = diff_services(&old, &new);
    tracing::info!(
        "[reload] diff: start={:?} stop={:?} swap={:?}",
        start_ids,
        stop_ids,
        swap_ids
    );

    // 先起新（新端口绑定），任一失败 → 清掉本次启动的、抛错回滚（旧 runner 未动）
    let mut started: Vec<(String, RunnerHandle)> = Vec::new();
    for sid in &start_ids {
        let svc = new.get(sid).expect("diff 保证存在");
        match state.start_service(svc.clone()).await {
            Ok(h) => started.push((sid.clone(), h)),
            Err(e) => {
                for (_, h) in started {
                    h.shutdown().await;
                }
                anyhow::bail!("启动新配置失败: {e:#}");
            }
        }
    }

    // 入口（聚合）的原地重载：名字表在锁外重建，失败则整体回滚（旧名字表继续服务）。
    // 与普通服务的 swap 不同点仅在于"换的是路由表而不是上游指向"。
    let mut rebuilt_entries: HashMap<String, Arc<crate::entry::EntryApp>> = HashMap::new();
    for sid in &swap_ids {
        let svc = new.get(sid).expect("diff 保证存在");
        if !svc.is_entry() {
            continue;
        }
        match crate::entry::build_entry_app(state, svc).await {
            Ok(app) => {
                rebuilt_entries.insert(sid.clone(), app);
            }
            Err(e) => anyhow::bail!("入口 '{}' 重载失败: {e:#}", svc.name),
        }
    }

    // 提交：停旧（删除/换端口）→ 换新映射 → 原地替换 service 对象 / 入口名字表
    {
        let mut runners = state.runners.write().unwrap_or_else(|e| e.into_inner());
        for sid in &stop_ids {
            if let Some(h) = runners.remove(sid) {
                // 异步清理：不持锁跨 await（与同步清理相比仅时序差异）
                tokio::spawn(async move { h.shutdown().await });
            }
        }
        for (sid, h) in started {
            runners.insert(sid, h);
        }
        for sid in &swap_ids {
            if let Some(h) = runners.get(sid) {
                *h.state.service.write().unwrap_or_else(|e| e.into_inner()) = new[sid].clone();
                if let Some(app) = rebuilt_entries.get(sid) {
                    // 就地换表：正在服务的 router 持有的是原实例的 Arc，
                    // 替换实例本身不会生效（在途请求仍按各自持有的旧表收尾）。
                    let current = h
                        .state
                        .entry_app
                        .read()
                        .unwrap_or_else(|e| e.into_inner())
                        .clone();
                    match current {
                        Some(cur) => cur.install_state(app),
                        None => {
                            *h.state.entry_app.write().unwrap_or_else(|e| e.into_inner()) =
                                Some(app.clone())
                        }
                    }
                }
            }
        }
    }
    tracing::info!(
        "[reload] 完成：运行 {} 个服务",
        state
            .runners
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .len()
    );
    Ok(())
}
