//! 全局统计实例注册表。

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use crate::query::StatsEnv;
use crate::stats::{CacheStats, CacheStatsConfig};

pub struct StatsRegistry {
    env: StatsEnv,
    instances: Mutex<HashMap<String, Arc<CacheStats>>>,
}

impl StatsRegistry {
    pub fn new(stats_dir: PathBuf, retention_days: i64, pricing_path: Option<PathBuf>) -> Self {
        Self {
            env: StatsEnv {
                stats_dir,
                retention_days,
                pricing_path,
            },
            instances: Mutex::new(HashMap::new()),
        }
    }

    pub fn env(&self) -> &StatsEnv {
        &self.env
    }

    /// 按服务 id / 账号 / 计价口径取实例（线程安全懒初始化；键由这三部分构成：
    /// 服务标识取 service_id，缺失回退 service，再缺失取 "default"）。
    ///
    /// 键必须带**账号**与**计价口径**两个维度：统一入口把自己的 id 写进每条入口流量，
    /// 只按服务 id 建实例时入口下多个成员账号会争抢同一个槽位 —— 实例随账号切换被反复
    /// 顶掉，各自按账号常驻的定价/月累计缓存每次重建；记录准确性便全押在下面的身份判等
    /// 兜底上。订阅制与按量计价共用实例同样会串味。
    ///
    /// 记账身份（服务名 / 账号显示名等）与实例不一致时仍然**换一个实例**：
    /// 配置热重载改了服务绑定的账号显示名后，新流量必须按新身份记账，
    /// 否则记录会一直挂着旧账号名，直到进程重启。
    pub fn get(
        &self,
        service: &str,
        service_id: &str,
        account: &str,
        account_name: &str,
        no_cost: bool,
    ) -> Arc<CacheStats> {
        let base = if !service_id.is_empty() {
            service_id
        } else if !service.is_empty() {
            service
        } else {
            "default"
        };
        // 计价口径进键而非身份判等：按量与订阅的记录字段（no_cost / cost）不同，
        // 必须各自成实例，否则改口径后旧实例会把两种记录混在一起。
        let key = if no_cost {
            format!("{base}#{account}#sub")
        } else {
            format!("{base}#{account}")
        };
        let build = || {
            Arc::new(CacheStats::new(CacheStatsConfig {
                stats_dir: self.env.stats_dir.clone(),
                retention_days: self.env.retention_days,
                service: service.to_string(),
                service_id: service_id.to_string(),
                account: account.to_string(),
                account_name: account_name.to_string(),
                no_cost,
                pricing_path: self.env.pricing_path.clone(),
            }))
        };
        let mut map = self.instances.lock().unwrap();
        match map.get(&key) {
            Some(inst)
                if inst.identity() == (service, service_id, account, account_name, no_cost) =>
            {
                inst.clone()
            }
            Some(_) => {
                // 身份变了：换新实例（定价/月累计缓存随之重建，代价可忽略）
                let fresh = build();
                map.insert(key, fresh.clone());
                fresh
            }
            None => {
                let fresh = build();
                map.insert(key, fresh.clone());
                fresh
            }
        }
    }

    /// POST /pricing-reload：清空所有实例的定价/月累计缓存。
    pub fn clear_pricing_cache(&self) {
        for s in self.instances.lock().unwrap().values() {
            s.clear_pricing_cache();
        }
    }
}

/// 统计是否启用（CACHE_STATS_ENABLED env，默认开启；true/1/yes 任意大小写）。
pub fn is_cache_stats_enabled() -> bool {
    is_cache_stats_enabled_with(std::env::var("CACHE_STATS_ENABLED").ok().as_deref())
}

/// 供测试注入的纯函数版本（与 is_cache_stats_enabled 同规则）。
pub fn is_cache_stats_enabled_with(v: Option<&str>) -> bool {
    match v {
        Some(v) => matches!(v.to_ascii_lowercase().as_str(), "true" | "1" | "yes"),
        None => true,
    }
}
