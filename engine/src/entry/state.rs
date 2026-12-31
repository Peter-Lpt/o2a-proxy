//! 名字表：账号单元、对外名集合与入口聚合状态（[`EntryState`]）的构造与查询。

use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;

use o2a_config::{Account, EntrySettings, Service};

use crate::state::ServiceState;

use super::direct::ACCOUNT_DIRECT_ID_PREFIX;
use super::route::{resolve, Route, Whitelist};

/// 账号单元：参与聚合的一个账号（按 account.id 优先、否则 account.name 归并服务）。
pub(super) struct AccountUnit {
    /// 归并键：account.id 非空用 id，否则 account.name
    pub(super) key: String,
    /// 展示与调用前缀：account.name 非空用 name，否则 id
    pub(super) display: String,
}

/// 账号内一个对外名的归属：账号下标 + 兜底下标（配置顺序第一个提供该名字的服务；
/// `published=false` 表示名字只来自上游模型列表，`svc` 是该账号的兜底转发服务）。
#[derive(Clone, Copy)]
pub(super) struct AcctName {
    pub(super) acct: usize,
    pub(super) svc: usize,
    pub(super) published: bool,
}

/// 入口聚合状态：服务状态表 + 名字表（可整体热替换，见 [`super::app::EntryApp`]）。
///
/// 聚合单位 = 账号：裸名（模型名）按账号归并（`acct_bare` = 服务发布名 ∪ 上游 `/models`），
/// 同账号多服务同名不算重名；跨账号同名才是重名，消歧用 `账号名/模型名`。
/// 服务名/钉选/服务前缀保持原语义；没有服务的账号靠账号直达服务转发。
pub struct EntryState {
    pub states: Vec<Arc<ServiceState>>,
    /// 接入凭证集合（非空的服务 auth_token 去重；空 = 全部未配置，放行）
    pub token_set: Vec<String>,
    /// 服务名/id → 服务下标（一个服务可同时以 id 与 name 命中）
    pub service_names: BTreeMap<String, Vec<usize>>,
    /// 账号单元（下标即账号下标）
    pub(super) accounts: Vec<AccountUnit>,
    /// 账号级裸名表：对外名 → 各账号归属（每账号至多一个；多账号 = 歧义重名）。
    /// **保持完整**：providers 收窄只写进 [`EntryState::narrowed`]，这样其余账号仍可经
    /// `账号名/对外名` 调到自己真正的发布服务（而不是退化到它的兜底服务）。
    pub(super) acct_bare: HashMap<String, Vec<AcctName>>,
    /// providers 收窄后的裸名归属：只影响裸名解析（第 ⓪ 步）与账号级歧义判定。
    narrowed: HashMap<String, AcctName>,
    /// 服务下标 → 账号下标（路由目标归一化用：白名单条目与请求都按账号比对）
    pub(super) svc_acct: Vec<usize>,
    /// 每个账号的对外名集合（账号前缀解析校验用）
    pub(super) acct_name_sets: Vec<std::collections::HashSet<String>>,
    /// 可用名字全集（候选提示与 /v1/models 用，确定性顺序；白名单非空时即过滤后的白名单）
    pub candidates: Vec<String>,
    /// 与 `candidates` 一一对应的渲染元数据（装配期定型）。
    pub models: Vec<crate::models::ModelMeta>,
    /// 聚合模型白名单（解析后的目标集合）；None = 不限制（entry.models 为空）
    pub(super) whitelist: Option<Whitelist>,
    /// 每个账号的兜底转发服务下标（配置顺序第一个非钉选服务；没有服务的账号 = 账号直达
    /// 服务）。entry.models 声明的、以及只出现在上游模型列表的名字都按账号归属落到它。
    pub(super) passthrough: Vec<Option<usize>>,
    /// 聚合主模型（对外名，可空）
    pub model: String,
    /// 主模型的内部解析写法：`override_model=true` 或客户端没传模型名时用它路由。
    /// 裸名解析不了（未发布 + 多账号可兜底）时退到 `entry.models` 里指向同一模型的
    /// `账号名/模型名` 条目 —— 客户端发不出前缀，只能由配置指定提供方。
    pub(super) primary_spelling: String,
    /// 覆盖客户端模型：true = 忽略客户端模型名，一律按主模型路由
    pub override_model: bool,
    /// 上游模型列表拉取：实际发起拉取的账号数（没有端点或密钥的账号不计入）
    pub upstream_total: usize,
    /// 上游模型列表拉取失败的账号显示名（配置顺序；日志与 `/status` 可见）
    pub upstream_failed: Vec<String>,
    /// 拉取失败的账号归并键（与 `upstream_failed` 同序）：退化留痕判断用，
    /// 与「唯一裸名的既有提供方」比对，避免对不构成退化的名字误报。
    pub(super) upstream_failed_keys: Vec<String>,
    /// 成功拉到的上游模型名去重总数（跨账号同名只算一个）
    pub upstream_names: usize,
    /// 本次没取到列表、由落盘缓存补上名字的账号显示名（与 `upstream_failed` 互斥）。
    pub upstream_cached: Vec<String>,
    /// 名字表定型时刻（RFC3339，UTC）；空 = 未标注。
    pub models_fetched_at: String,
}

/// 对外名集合（非钉选服务）：白名单 ∪ 别名键 ∪ 主模型，去重保序。
pub(super) fn external_names(svc: &Service) -> Vec<String> {
    let mut out = svc.models.clone();
    for k in svc.models_map.keys() {
        if !out.contains(k) {
            out.push(k.clone());
        }
    }
    if !svc.model.is_empty() && !out.contains(&svc.model) {
        out.insert(0, svc.model.clone());
    }
    out
}

/// 账号归并键：id 非空用 id，否则 name（与服务侧账号归并同一口径）。
pub(super) fn account_key(id: &str, name: &str) -> String {
    let id = id.trim();
    if id.is_empty() {
        name.trim().to_string()
    } else {
        id.to_string()
    }
}

/// 账号展示与调用前缀：name 非空用 name，否则 id。
pub(super) fn account_display(id: &str, name: &str) -> String {
    let name = name.trim();
    if name.is_empty() {
        id.trim().to_string()
    } else {
        name.to_string()
    }
}

impl EntryState {
    /// 兼容入口：只按服务表建名字表（账号清单与上游模型表为空，测试用）。
    #[cfg(test)]
    pub fn build(states: Vec<Arc<ServiceState>>, cfg: &EntrySettings) -> Self {
        Self::build_with(states, Vec::new(), HashMap::new(), cfg)
    }

    /// `cfg_accounts`：参与聚合的账号（配置顺序，调用方按 entry.accounts 过滤）。服务未
    /// 引用的账号也在这里 —— 账号没有服务照样参与，靠 [`super::direct::account_direct_service`] 直达。
    /// `upstream`：账号归并键 → 上游 `/models` 模型名（拉取失败的账号缺席）。
    /// `cfg`：顶层 entry 块（providers 重名指定 / auth_token 凭证覆盖 / models 白名单 /
    /// model+override_model 主模型策略）。
    pub fn build_with(
        states: Vec<Arc<ServiceState>>,
        cfg_accounts: Vec<Account>,
        upstream: HashMap<String, Vec<String>>,
        cfg: &EntrySettings,
    ) -> Self {
        let token_override = &cfg.auth_token;
        if cfg.override_model && cfg.model.is_empty() {
            tracing::warn!(
                "[entry] entry.override_model=true 但 entry.model 为空：无主模型可钉，仍按客户端模型名路由"
            );
        }
        let mut service_names: BTreeMap<String, Vec<usize>> = BTreeMap::new();
        let mut token_set: Vec<String> = Vec::new();
        let mut accounts: Vec<AccountUnit> = Vec::new();
        for a in &cfg_accounts {
            let key = account_key(&a.id, &a.name);
            if key.is_empty() || accounts.iter().any(|u| u.key == key) {
                continue;
            }
            accounts.push(AccountUnit {
                key,
                display: account_display(&a.id, &a.name),
            });
        }
        let mut acct_bare: HashMap<String, Vec<AcctName>> = HashMap::new();
        let mut svc_owner: Vec<(usize, bool)> = Vec::with_capacity(states.len()); // (账号下标, 钉选)
        for (i, st) in states.iter().enumerate() {
            let svc = st.service.read().unwrap_or_else(|e| e.into_inner()).clone();
            // 账号直达服务不进服务名表：它不是可配置服务，钉选/服务前缀语义对它不适用
            if !svc.id.starts_with(ACCOUNT_DIRECT_ID_PREFIX) {
                for n in [&svc.id, &svc.name] {
                    if !n.is_empty()
                        && !service_names
                            .get(n)
                            .map(|v| v.contains(&i))
                            .unwrap_or(false)
                    {
                        service_names.entry(n.clone()).or_default().push(i);
                    }
                }
            }
            // 账号归并键与展示名（两者都空时回退服务名，避免所有空账号堆进一个桶）
            let mut key = account_key(&svc.account.id, &svc.account.name);
            let mut display = account_display(&svc.account.id, &svc.account.name);
            if key.is_empty() {
                key = svc.name.clone();
                display = svc.name.clone();
            }
            let acct_idx = match accounts.iter().position(|a| a.key == key) {
                Some(a) => a,
                None => {
                    accounts.push(AccountUnit {
                        key: key.clone(),
                        display: display.clone(),
                    });
                    accounts.len() - 1
                }
            };
            if !svc.override_model {
                for e in external_names(&svc) {
                    let slots = acct_bare.entry(e).or_default();
                    // 每账号只记一次；归属服务 = 配置顺序第一个提供该名字的服务
                    if !slots.iter().any(|s| s.acct == acct_idx) {
                        slots.push(AcctName {
                            acct: acct_idx,
                            svc: i,
                            published: true,
                        });
                    }
                }
            }
            svc_owner.push((acct_idx, svc.override_model));
            if !svc.auth_token.is_empty() && !token_set.contains(&svc.auth_token) {
                token_set.push(svc.auth_token.clone());
            }
        }
        // 兜底服务 = 配置顺序第一个非钉选服务（钉选服务会忽略客户端模型名，不能拿来透传）
        let mut passthrough: Vec<Option<usize>> = vec![None; accounts.len()];
        for (i, (a, pinned)) in svc_owner.iter().enumerate() {
            if !pinned && passthrough[*a].is_none() {
                passthrough[*a] = Some(i);
            }
        }
        // 账号上游模型列表（账号聚合的名字来源）：该账号的服务没发布的名字，挂到它的
        // 兜底转发目标（第一个非钉选服务；没有服务的账号 = 账号直达服务）。发布名优先。
        for (a, unit) in accounts.iter().enumerate() {
            let Some(names) = upstream.get(&unit.key) else {
                continue;
            };
            let Some(target) = passthrough.get(a).copied().flatten() else {
                tracing::warn!(
                    "[entry] 账号 '{}' 没有可转发的服务，忽略其 {} 个上游模型",
                    unit.display,
                    names.len()
                );
                continue;
            };
            for n in names {
                let n = n.trim();
                if n.is_empty() {
                    continue;
                }
                let slots = acct_bare.entry(n.to_string()).or_default();
                if !slots.iter().any(|s| s.acct == a) {
                    slots.push(AcctName {
                        acct: a,
                        svc: target,
                        published: false,
                    });
                }
            }
        }
        // 上游名字的可见计数：跨账号同名只算一个（`/status` 的 upstream_names 口径）。
        let upstream_names: usize = {
            let mut uniq: std::collections::HashSet<&str> = std::collections::HashSet::new();
            for names in upstream.values() {
                for n in names {
                    let n = n.trim();
                    if !n.is_empty() {
                        uniq.insert(n);
                    }
                }
            }
            uniq.len()
        };
        let acct_name_sets: Vec<std::collections::HashSet<String>> = {
            let mut sets: Vec<std::collections::HashSet<String>> =
                (0..accounts.len()).map(|_| Default::default()).collect();
            for (e, slots) in &acct_bare {
                for s in slots {
                    sets[s.acct].insert(e.clone());
                }
            }
            sets
        };
        let svc_acct: Vec<usize> = svc_owner.iter().map(|(a, _)| *a).collect();
        // 提供方指定：重名裸名收窄到指定账号。收窄**只**写进 `narrowed`（只作用于裸名解析
        // 与账号级歧义判定），`acct_bare` 保持完整 —— 其余账号仍可经 账号名/模型名 调到自己
        // 真正的发布服务（别名链 models_map 随之生效），而不是退化到它的第一个非钉选服务。
        // 值匹配优先级：账号 id → 账号显示名 → 服务 id/显示名（折算所属账号）。
        let mut narrowed: HashMap<String, AcctName> = HashMap::new();
        // 单账号没有跨账号重名。保留配置中的指定，恢复多账号时再应用。
        let providers = if accounts.len() > 1 {
            cfg.providers.as_slice()
        } else {
            &[]
        };
        for (model, prov) in providers {
            let Some(slots) = acct_bare.get(model) else {
                tracing::warn!(
                    "[entry] entry.providers 条目 '{model}' → '{prov}' 未生效：对外名 '{model}' 不在名字表里"
                );
                continue;
            };
            let owner = Self::account_index(&accounts, prov)
                .or_else(|| {
                    // 兼容旧的服务值：服务 id/显示名 → 折算所属账号，再在该账号的槽里定位
                    service_names
                        .get(prov)
                        .and_then(|idxs| idxs.first())
                        .map(|&i| svc_acct[i])
                })
                .and_then(|a| slots.iter().copied().find(|s| s.acct == a));
            match owner {
                Some(o) if slots.len() > 1 => {
                    narrowed.insert(model.clone(), o);
                }
                Some(_) => tracing::warn!(
                    "[entry] entry.providers 条目 '{model}' → '{prov}' 未生效：该名字只有唯一提供方，无需收窄"
                ),
                None => tracing::warn!(
                    "[entry] entry.providers 条目 '{model}' → '{prov}' 未生效：提供方既不是参与账号也不是服务名（或该账号不提供这个名字）"
                ),
            }
        }
        if !token_override.is_empty() {
            token_set = vec![token_override.to_string()];
        }
        let primary = cfg.model.trim().to_string();
        let mut es = Self {
            states,
            token_set,
            service_names,
            accounts,
            acct_bare,
            narrowed,
            svc_acct,
            acct_name_sets,
            candidates: Vec::new(),
            models: Vec::new(),
            whitelist: None,
            passthrough,
            model: primary.clone(),
            primary_spelling: primary,
            override_model: cfg.override_model,
            // 上游拉取计数在装配路径（assemble_entry_state）里按本次拉取结果回填；
            // build_with 只负责成功名单（`upstream_names`），失败清单默认空。
            upstream_total: 0,
            upstream_failed: Vec::new(),
            upstream_failed_keys: Vec::new(),
            upstream_names,
            upstream_cached: Vec::new(),
            models_fetched_at: String::new(),
        };
        // 白名单（entry.models）非空 = 入口的对外名集合由它说了算：条目先解析成目标集合，
        // 再据此判定哪些条目真的能调通（/v1/models 里不挂调不通的名字）。
        if !cfg.models.is_empty() {
            es.whitelist = Some(es.build_whitelist(&cfg.models));
        }
        // 主模型恒放行；override_model=true 时客户端模型名被忽略，主模型必须能由配置唯一
        // 确定 —— 裸名解析不了就退到 entry.models 里指向同一模型的 `账号名/模型名` 写法。
        let spelling = es.pick_primary_spelling(&cfg.models);
        es.primary_spelling = spelling;
        let candidates = es.build_candidates(&cfg.models);
        es.candidates = candidates;
        es.models = es.build_model_meta();
        // 不变式：列在 /v1/models 的名字必须都能解析。
        if let Some(bad) = es
            .candidates
            .iter()
            .find(|c| resolve(&es, c.as_str()).is_err())
        {
            tracing::error!(
                "[entry] 内部不变式被破坏：对外名 '{bad}' 无法解析，却出现在 /v1/models 里"
            );
        }
        // 配置级可见性：override 模式下主模型解析不了 = 每个请求都会 400，构建时就报错，
        // 不让它看起来像一份正常配置。
        if cfg.override_model && !es.model.is_empty() {
            if let Err(e) = resolve(&es, es.primary_spelling.as_str()) {
                tracing::error!(
                    "[entry] entry.override_model=true 但主模型 '{}' 无法唯一确定（每个请求都会 400）：{}；请在 entry.models 写 `账号名/{}` 指定提供方",
                    es.model,
                    e.message,
                    es.model
                );
            }
        }
        es
    }

    /// 账号前缀 → 账号下标（账号 id 或显示名均可；空串不匹配）。
    fn account_index(accounts: &[AccountUnit], label: &str) -> Option<usize> {
        if label.is_empty() {
            return None;
        }
        accounts
            .iter()
            .position(|a| a.key == label)
            .or_else(|| accounts.iter().position(|a| a.display == label))
    }

    /// 服务是否钉选式（忽略客户端模型名）。
    fn is_pinned(&self, i: usize) -> bool {
        self.states[i]
            .service
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .override_model
    }

    /// 该名字是否是聚合主模型（主模型恒放行）。
    fn is_primary(&self, name: &str) -> bool {
        !self.model.is_empty() && name == self.model
    }

    /// 裸名的**有效**归属：providers 收窄优先；未收窄时用完整的账号裸名表。
    pub(super) fn effective_slots(&self, m: &str) -> Option<Vec<AcctName>> {
        if let Some(s) = self.narrowed.get(m) {
            return Some(vec![*s]);
        }
        self.acct_bare.get(m).cloned()
    }

    /// 解析 entry.models 条目 → 白名单目标集合。条目与请求归一成同一形状：
    /// - `账号名/对外名` 或 `服务名/对外名` → (账号下标, 对外名)
    /// - 裸名 → 任意账号的同名目标；命中钉选服务名/id 时同时登记该钉选服务
    fn build_whitelist(&self, entries: &[String]) -> Whitelist {
        let mut wl = Whitelist::default();
        for raw in entries {
            let name = raw.trim();
            if name.is_empty() {
                continue;
            }
            if let Some((prefix, rest)) = name.split_once('/') {
                if rest.is_empty() {
                    tracing::warn!("[entry] entry.models 条目 '{name}' 不可解析：模型名为空");
                    continue;
                }
                // 前缀优先按**账号**认：`账号名/模型名` 是 entry.models 的主用法，而同一个
                // 字符串也可能正好是别账号的服务名 —— 按账号归一才不会把目标算到别账号头上。
                if let Some(a) = Self::account_index(&self.accounts, prefix) {
                    wl.targets.insert((a, rest.to_string()));
                    continue;
                }
                match self.service_names.get(prefix) {
                    Some(idxs) if idxs.len() == 1 => {
                        wl.targets
                            .insert((self.svc_acct[idxs[0]], rest.to_string()));
                    }
                    Some(idxs) => {
                        let accounts: std::collections::BTreeSet<usize> =
                            idxs.iter().map(|&i| self.svc_acct[i]).collect();
                        match accounts.iter().next() {
                            // 重名服务但同属一个账号：目标相同，仍能唯一定位
                            Some(&a) if accounts.len() == 1 => {
                                wl.targets.insert((a, rest.to_string()));
                            }
                            _ => tracing::warn!(
                                "[entry] entry.models 条目 '{name}' 不可解析：服务名 '{prefix}' 由 {} 个服务共用且分属不同账号",
                                idxs.len()
                            ),
                        }
                    }
                    None => {
                        // 前缀认不出：整串可能是模型名本身含 `/` 的对外名（如 'ZHIPU/GLM-5.3-Flash'，
                        // 上游按全名发布）。请求侧 resolve_raw 第 0 步按整串裸名解析，白名单这里
                        // 同样按裸名放行 —— 单账号聚合只配 aliyun 时，写全名即直接调到该账号的模型。
                        if self.acct_bare.contains_key(name) {
                            wl.bare.insert(name.to_string());
                        } else {
                            tracing::warn!(
                                "[entry] entry.models 条目 '{name}' 不可解析：'{prefix}' 既不是参与账号也不是服务名"
                            );
                        }
                    }
                }
                continue;
            }
            // 裸名条目：各账号的同名目标都放行（历史语义）
            wl.bare.insert(name.to_string());
            if let Some(idxs) = self.service_names.get(name) {
                if idxs.len() == 1 && self.is_pinned(idxs[0]) {
                    wl.pinned.insert(idxs[0]);
                }
            }
        }
        // 主模型恒放行（对齐服务层 apply_model_policy）：不必重复写进 entry.models
        if !self.model.is_empty() {
            wl.bare.insert(self.model.clone());
        }
        wl
    }

    /// 主模型的内部解析写法：裸名解析不了时，退到 entry.models 里指向同一模型的
    /// `账号名/模型名` 条目（override_model 模式下客户端发不出前缀，只能由配置指定提供方）。
    fn pick_primary_spelling(&self, entries: &[String]) -> String {
        if self.model.is_empty() {
            return String::new();
        }
        if resolve(self, self.model.as_str()).is_ok() {
            return self.model.clone();
        }
        for raw in entries {
            let name = raw.trim();
            let Some((_, rest)) = name.split_once('/') else {
                continue;
            };
            if rest == self.model && resolve(self, name).is_ok() {
                return name.to_string();
            }
        }
        self.model.clone()
    }

    /// 候选列表（/v1/models 的对外名集合）。
    ///
    /// 白名单模式：条目顺序即返回顺序，但剔除**名字解析阶段必然失败**的条目（列出去等于挂一个
    /// 调不通的名字），每条剔除都给 warn。非白名单：钉选服务名 + 唯一裸名（歧义裸名展开成
    /// `账号名/模型名`；重复服务名无法唯一定位，不列入）。两种模式都保证主模型出现。
    fn build_candidates(&self, entries: &[String]) -> Vec<String> {
        let mut out: Vec<String> = Vec::new();
        if self.whitelist.is_some() {
            for raw in entries {
                let name = raw.trim();
                if name.is_empty() || out.iter().any(|c| c == name) {
                    continue;
                }
                match resolve(self, name) {
                    Ok(_) => out.push(name.to_string()),
                    Err(e) => tracing::warn!(
                        "[entry] entry.models 条目 '{name}' 不可解析，已从 /v1/models 剔除：{}",
                        e.message
                    ),
                }
            }
            self.push_primary_candidate(&mut out);
            return out;
        }
        // 钉选服务的服务名（只有钉选式能用服务名调用）；内部 id（svc-*）可路由但不作候选。
        // 非钉选服务的服务名不列入（入口判它是服务名而不是模型名）；重复服务名无法唯一定位。
        for (name, idxs) in &self.service_names {
            if name.starts_with("svc-") || out.iter().any(|c| c == name) {
                continue;
            }
            if idxs.len() == 1 && self.is_pinned(idxs[0]) {
                out.push(name.clone());
            } else if idxs.len() > 1 {
                tracing::warn!(
                    "[entry] 服务名 '{name}' 由 {} 个服务共用，无法唯一定位，不列入 /v1/models",
                    idxs.len()
                );
            }
        }
        let mut bare_sorted: Vec<(&String, &Vec<AcctName>)> = self.acct_bare.iter().collect();
        bare_sorted.sort_by(|a, b| a.0.cmp(b.0));
        for (e, slots) in bare_sorted {
            if self.narrowed.contains_key(e) || slots.len() == 1 {
                if !out.contains(e) {
                    out.push(e.clone());
                }
            } else {
                for s in slots {
                    let c = format!("{}/{}", self.accounts[s.acct].display, e);
                    if !out.contains(&c) {
                        out.push(c);
                    }
                }
            }
        }
        self.push_primary_candidate(&mut out);
        out
    }

    /// 主模型恒出现在候选里（entry.models 为空时也一样），且只列能解析的写法：
    /// 裸名解析不了（未发布 + 多账号可兜底）时改列各账号的 `账号名/主模型`。
    fn push_primary_candidate(&self, out: &mut Vec<String>) {
        if self.model.is_empty() {
            return;
        }
        let spelling = &self.primary_spelling;
        if resolve(self, spelling.as_str()).is_ok() {
            if !out.iter().any(|c| c == spelling) {
                out.push(spelling.clone());
            }
            return;
        }
        let mut any = false;
        for a in 0..self.accounts.len() {
            let c = format!("{}/{}", self.accounts[a].display, self.model);
            if resolve(self, &c).is_ok() {
                any = true;
                if !out.contains(&c) {
                    out.push(c);
                }
            }
        }
        if !any {
            tracing::warn!(
                "[entry] 主模型 '{}' 当前无法解析，未列入 /v1/models；请把它写进 entry.models（未发布时写 账号名/模型名 指定提供方）",
                self.model
            );
        }
    }

    /// 按名字表逐个 `resolve`，算出归属账号、上下文窗口与 `required`/`default`。
    fn build_model_meta(&self) -> Vec<crate::models::ModelMeta> {
        let mut out = Vec::with_capacity(self.candidates.len());
        for name in &self.candidates {
            let primary = self.is_primary(name);
            let route = resolve(self, name.as_str()).ok();
            let svc_idx = route.as_ref().map(|r| match r {
                Route::Pinned(i) | Route::Named(i, _) | Route::Passthrough(i, _) => *i,
            });
            let pinned = route
                .as_ref()
                .is_some_and(|r| matches!(r, Route::Pinned(_)));
            let (owned_by, context) = match svc_idx {
                Some(i) => {
                    let svc = self.states[i]
                        .service
                        .read()
                        .unwrap_or_else(|e| e.into_inner());
                    let owner = self
                        .svc_acct
                        .get(i)
                        .map(|a| self.accounts[*a].display.clone())
                        .unwrap_or_default();
                    (owner, svc.max_tokens)
                }
                None => (String::new(), None),
            };
            let mut meta = crate::models::ModelMeta::new(name.clone(), owned_by)
                .context(context)
                .required(pinned || (self.override_model && primary));
            // 只有主模型打 `default`；其余候选不写该键。
            if primary {
                meta = meta.default_model(true);
            }
            out.push(meta);
        }
        out
    }

    /// 名字表来源/新鲜度标注，供 `/v1/models` 的 `catalog` 键。
    pub fn catalog(&self) -> crate::models::Catalog {
        crate::models::Catalog {
            fetched_at: self.models_fetched_at.clone(),
            failed: self.upstream_failed.clone(),
            cached: self.upstream_cached.clone(),
            upstream_names: self.upstream_names,
        }
    }

    pub(super) fn svc_display(&self, i: usize) -> String {
        self.states[i]
            .service
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .name
            .clone()
    }

    pub(super) fn acct_display(&self, a: usize) -> &str {
        &self.accounts[a].display
    }

    /// 歧义裸名清单（跨账号重名且未经 providers 收窄）：(模型名, 提供账号显示名列表)。
    pub fn ambiguous_names(&self) -> Vec<(String, Vec<String>)> {
        if self.accounts.len() < 2 {
            return Vec::new();
        }
        let mut out: Vec<(String, Vec<String>)> = self
            .acct_bare
            .keys()
            .filter_map(|k| {
                let slots = self.effective_slots(k)?;
                (slots.len() > 1).then(|| {
                    (
                        k.clone(),
                        slots
                            .iter()
                            .map(|s| self.accounts[s.acct].display.clone())
                            .collect(),
                    )
                })
            })
            .collect();
        out.sort_by(|a, b| a.0.cmp(&b.0));
        out
    }

    /// 退化路由留痕：本次装配有账号拉取失败时，逐个提示**唯一裸名**。
    ///
    /// 为什么需要：某名字本来两个账号都提供（应报歧义 400），其中一个账号的 `/models`
    /// 拉取失败后就只剩一个槽，裸名会静默路由到剩下那个账号 —— 用户从界面上看不出发生过
    /// 这件事。这里把「该名字可能也由失败账号提供，它们本次列表未取到」写进日志，
    /// 并给出消歧写法。**只写日志，不改路由结果**：失败账号仍按既有语义回退服务发布名。
    ///
    /// 失败账号自己就是这个唯一裸名的提供方时不提示：它的发布名本来就在表里，
    /// 不存在「名单少了一个提供方」的静默变化。
    pub fn warn_degraded_bare_routes(&self) {
        if self.accounts.len() < 2 || self.upstream_failed.is_empty() {
            return;
        }
        let mut names: Vec<&String> = self
            .acct_bare
            .iter()
            .filter(|(name, slots)| {
                slots.len() == 1
                    && !self.narrowed.contains_key(*name)
                    && !self
                        .upstream_failed_keys
                        .contains(&self.accounts[slots[0].acct].key)
            })
            .map(|(name, _)| name)
            .collect();
        // HashMap 顺序不定：排序保证日志可读、可断言。
        names.sort();
        let failed = self.upstream_failed.join(", ");
        // 大名单 + 少量失败账号时逐条打会刷屏：只列前若干条，其余给总数
        const DETAIL_LIMIT: usize = 10;
        let total = names.len();
        for name in names.iter().take(DETAIL_LIMIT) {
            let owner = self.accounts[self.acct_bare[*name][0].acct].display.clone();
            tracing::warn!(
                "[entry] 裸名 '{name}' 本次只命中账号 '{owner}'；账号 {failed} 的上游模型列表拉取失败，\
                 '{name}' 可能也由它们提供，如需明确指定请用 账号名/{name}"
            );
        }
        if total > DETAIL_LIMIT {
            tracing::warn!(
                "[entry] 另有 {} 个唯一裸名同样可能由失败账号 {failed} 提供（未逐条列出）；如需明确指定请用 账号名/模型名",
                total - DETAIL_LIMIT
            );
        }
    }

    /// 服务当前配置的拷贝（适配时按请求改写副本，不落库）。
    pub fn service(&self, i: usize) -> Service {
        self.states[i]
            .service
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// 路由目标的规范对外名（错误信息用）：钉选服务 = 服务显示名；命名/兜底 = 唯一裸名，
    /// 跨账号重名 = `账号显示名/裸名`（与 candidates 的构造口径一致）。
    pub(super) fn target_label(&self, route: &Route) -> String {
        match route {
            Route::Pinned(i) => {
                let svc = self.service(*i);
                if svc.name.is_empty() {
                    svc.id
                } else {
                    svc.name
                }
            }
            Route::Named(i, ext) | Route::Passthrough(i, ext) => match self.effective_slots(ext) {
                Some(slots) if slots.len() > 1 => self
                    .svc_acct
                    .get(*i)
                    .map(|a| format!("{}/{}", self.accounts[*a].display, ext))
                    .unwrap_or_else(|| ext.clone()),
                _ => ext.clone(),
            },
        }
    }

    /// 该裸名可以按账号归属兜底的账号列表（确定性顺序）：用于第 ④ 步的「唯一/歧义」判定。
    pub(super) fn declared_owners(&self, name: &str) -> Vec<usize> {
        let mut owners: Vec<usize> = Vec::new();
        // 带前缀条目（账号名/服务名 + `/`）直接指定了提供方 → 只有它算候选
        if let Some(wl) = &self.whitelist {
            for (a, n) in &wl.targets {
                if n == name && self.passthrough.get(*a).is_some_and(|t| t.is_some()) {
                    owners.push(*a);
                }
            }
        }
        if owners.is_empty()
            && (self.is_primary(name)
                || self
                    .whitelist
                    .as_ref()
                    .is_some_and(|wl| wl.bare.contains(name)))
        {
            // 裸名条目 / 主模型：所有能兜底的账号都算候选
            // （唯一 → 直接兜底；多个 → 要求把提供方写进配置）
            for (a, t) in self.passthrough.iter().enumerate() {
                if t.is_some() {
                    owners.push(a);
                }
            }
        }
        owners.sort_unstable();
        owners.dedup();
        owners
    }

    /// 该账号能否兜底转发这个名字（白名单模式下，名字没有任何服务发布时按账号归属落到
    /// 它的兜底服务）：要求条目的目标就是 `(账号, 名字)`（或该名字是主模型）。
    pub(super) fn entry_passthrough(&self, acct: usize, name: &str) -> Option<usize> {
        let allowed = match &self.whitelist {
            Some(wl) => {
                wl.bare.contains(name)
                    || wl.targets.contains(&(acct, name.to_string()))
                    || self.is_primary(name)
            }
            // 白名单未启用：只有主模型能按账号归属兜底，其余名字维持「未知模型」
            None => self.is_primary(name),
        };
        if !allowed {
            return None;
        }
        self.passthrough.get(acct).copied().flatten()
    }
}
