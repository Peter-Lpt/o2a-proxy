//! 名字解析：解析顺序（即契约）、白名单门禁与统一入口错误体。

use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};

use serde_json::json;

use o2a_config::{ModelPolicy, Service};

use super::state::{external_names, EntryState};

/// `entry.models` 解析后的白名单：条目与请求都归一成同一形状再比较。
///
/// - 裸名条目进 `bare`：各账号的同名目标都放行（历史语义），命中钉选服务名/id 时
///   同时登记 `pinned`
/// - `账号名/对外名` 与 `服务名/对外名` 归一成 `(账号下标, 对外名)` 进 `targets`：
///   前缀是账号名（id 或显示名）按账号认，认不出账号再按服务名折算其所属账号
#[derive(Default)]
pub(super) struct Whitelist {
    pub(super) bare: std::collections::HashSet<String>,
    pub(super) targets: std::collections::HashSet<(usize, String)>,
    pub(super) pinned: std::collections::HashSet<usize>,
}

impl Whitelist {
    /// 该路由的目标是否被条目覆盖。
    fn allows(&self, es: &EntryState, route: &Route) -> bool {
        match route {
            // 钉选服务：白名单条目写服务名或服务 id 都算命中（历史写法）
            Route::Pinned(i) => {
                self.pinned.contains(i) || {
                    let svc = es.service(*i);
                    self.bare.contains(&svc.name) || self.bare.contains(&svc.id)
                }
            }
            Route::Named(i, ext) | Route::Passthrough(i, ext) => {
                self.bare.contains(ext)
                    || es
                        .svc_acct
                        .get(*i)
                        .is_some_and(|a| self.targets.contains(&(*a, ext.clone())))
            }
        }
    }
}

/// 解析结果。
pub(crate) enum Route {
    /// 钉选形式：模型字段原样交给服务自身策略（clamp / 别名 / 白名单）
    Pinned(usize),
    /// 命名空间或唯一裸名：ext 为该服务的对外名，转发前写回 payload["model"]
    Named(usize, String),
    /// 兜底转发：名字没有被该账号的服务发布（白名单声明放行、或只存在于上游模型列表）
    /// 时按账号归属落到兜底服务（无服务的账号 = 账号直达服务）；转发副本跳过服务层
    /// 模型策略（见 [`passthrough_copy`]），否则会被 `apply_model_policy` 二次拦下
    /// 并改写客户端请求的名字。
    Passthrough(usize, String),
}

/// 解析失败（handler 转 HTTP 响应；测试断言用）。
#[derive(Debug)]
pub(crate) struct ResolveError {
    pub status: StatusCode,
    pub message: String,
}

pub(super) fn err(status: StatusCode, message: String) -> ResolveError {
    ResolveError { status, message }
}

/// 最接近候选：先按「同首段前缀」再按长度差，各档内保持全集顺序（确定性）。
fn closest(m: &str, candidates: &[String], n: usize) -> Vec<String> {
    let head = m.split('/').next().unwrap_or(m);
    let mut scored: Vec<(u8, usize, usize)> = candidates
        .iter()
        .enumerate()
        .map(|(i, c)| {
            let c_head = c.split('/').next().unwrap_or(c);
            let near = (c.starts_with(head) || head.starts_with(c_head)) as u8;
            (1 - near, c.len().abs_diff(m.len()), i)
        })
        .collect();
    scored.sort();
    scored
        .into_iter()
        .take(n)
        .map(|(_, _, i)| candidates[i].clone())
        .collect()
}

fn candidates_message(es: &EntryState, m: &str, extra: Option<String>) -> ResolveError {
    let sample = closest(m, &es.candidates, 3).join(", ");
    let msg = match extra {
        Some(e) => format!("{e} closest candidates: {sample}"),
        None => format!("unknown model '{m}'. closest candidates: {sample}"),
    };
    err(StatusCode::BAD_REQUEST, msg)
}

/// 名字解析 + 聚合白名单门禁：解析出的**目标**（钉选服务，或 `(账号, 对外名)`）
/// 必须被 entry.models 的条目覆盖。
///
/// 条目与请求都归一成同一形状再比较，所以 `deepseek`、`aliyun/deepseek`、
/// `oc-go/deepseek` 三种写法算同一条目 —— 勾一次，三种调用方式同时放行 / 同时拒绝。
pub(crate) fn resolve(es: &EntryState, model: &str) -> Result<Route, ResolveError> {
    let route = resolve_raw(es, model)?;
    let Some(wl) = &es.whitelist else {
        return Ok(route);
    };
    // 按**目标**判定：条目与请求都归一成「钉选服务」或「(账号, 对外名)」再比较，
    // 不再有「原始请求串相等」这条子句（它会把别账号的同名目标也放行）。
    if wl.allows(es, &route) {
        return Ok(route);
    }
    Err(candidates_message(
        es,
        model,
        Some(format!(
            "model '{}' is not in the entry whitelist (entry.models).",
            es.target_label(&route)
        )),
    ))
}

/// 整串精确命中账号裸名表（`acct_bare`）时的模型名路由：`None` = 未命中，继续后续步骤。
///
/// 与第 ④ 步（裸名账号级唯一匹配）同一口径，抽成小函数复用，避免两处判断走样：
/// 该账号发布了这个名字 → 归属服务直连（`Named`）；只在上游模型列表里 → 兜底转发
/// （`Passthrough`）；跨账号重名 → 400 + `账号名/模型名` 候选（不猜账号）。
/// providers 收窄只影响这里的归属（`effective_slots`），账号前缀解析仍用完整表。
fn bare_route(es: &EntryState, m: &str) -> Option<Result<Route, ResolveError>> {
    match es.effective_slots(m) {
        Some(slots) if slots.len() == 1 => Some(Ok(if slots[0].published {
            Route::Named(slots[0].svc, m.to_string())
        } else {
            Route::Passthrough(slots[0].svc, m.to_string())
        })),
        Some(slots) => {
            let alts: Vec<String> = slots
                .iter()
                .map(|s| format!("{}/{}", es.acct_display(s.acct), m))
                .collect();
            Some(Err(err(
                StatusCode::BAD_REQUEST,
                format!(
                    "model '{m}' is ambiguous ({} accounts); use one of: {}",
                    slots.len(),
                    alts.join(", ")
                ),
            )))
        }
        None => None,
    }
}

/// 「多账号可兜底、无法唯一确定提供方」的错误：给**配置侧**可操作的指引。
///
/// `override_model=true` 时客户端模型名被忽略，请求里发不出 `账号名/模型名` —— 只能让配置
/// （entry.models 的带前缀条目，或 entry.providers）把提供方定下来，所以这里不引导客户端改请求。
fn provider_guide(es: &EntryState, m: &str, owners: &[usize]) -> ResolveError {
    let alts: Vec<String> = owners
        .iter()
        .map(|a| format!("{}/{}", es.acct_display(*a), m))
        .collect();
    let hint = format!(
        "declare the provider in entry.models (e.g. \"{}\") or entry.providers",
        alts.first().cloned().unwrap_or_default()
    );
    let msg = if m == es.model && es.override_model {
        format!(
            "entry.override_model=true pins every request to the primary model '{m}', but it is not published by any service and {} accounts can serve it; the request model is ignored, so {hint}",
            owners.len()
        )
    } else if m == es.model {
        format!(
            "primary model '{m}' is not published by any service and {} accounts can serve it; {hint}",
            owners.len()
        )
    } else {
        format!(
            "model '{m}' is not published by any service and {} accounts can serve it; {hint} (an entry.models bare name matches every account, rewrite it as \"{}\" to fix the provider)",
            owners.len(),
            alts.first().cloned().unwrap_or_default()
        )
    };
    err(StatusCode::BAD_REQUEST, msg)
}

/// 名字解析（顺序即契约，见模块文档）。
pub(crate) fn resolve_raw(es: &EntryState, model: &str) -> Result<Route, ResolveError> {
    let m = model.trim();
    if m.is_empty() {
        return Err(err(StatusCode::BAD_REQUEST, "missing model".into()));
    }
    // 0) 整串精确命中账号裸名表 → 一律按模型名解析。
    //    该字符串是某个账号已发布的真实模型名时，不得被服务名匹配抢走：钉选服务名会变成
    //    Pinned（客户端要的模型被忽略），非钉选服务名会被判成「是服务名而不是模型名」。
    if let Some(r) = bare_route(es, m) {
        return r;
    }
    // 1) 整串精确命中服务名/id
    if let Some(idxs) = es.service_names.get(m) {
        if idxs.len() == 1 {
            let svc = es.service(*idxs.first().unwrap());
            // 钉选式：模型名本来就被忽略，按服务名调用是它的正常用法
            if svc.override_model {
                return Ok(Route::Pinned(idxs[0]));
            }
            // 非钉选式：服务名不是模型名。入口路径不做静默改写——
            // 若该字符串本身也是这个服务的对外名（服务名与模型名重名），按模型名走。
            let names = external_names(&svc);
            if names.iter().any(|n| n == m) {
                return Ok(Route::Named(idxs[0], m.to_string()));
            }
            return Err(err(
                StatusCode::BAD_REQUEST,
                format!(
                    "'{m}' 是服务名而不是模型名（服务 '{}' 不是钉选式）。可用模型: {}",
                    svc.name,
                    names.join(", ")
                ),
            ));
        }
        let names: Vec<String> = idxs.iter().map(|&i| es.svc_display(i)).collect();
        return Err(err(
            StatusCode::BAD_REQUEST,
            format!("service name '{m}' is ambiguous: {}", names.join(", ")),
        ));
    }
    // 2) 服务名 + "/" 最长前缀 → 命名空间形式；多个命中必须报错（不猜）。
    // rest 校验失败不立即报错（见下方 pending）：账号名可能与服务名同名，账号前缀仍可解析。
    let mut pending: Option<ResolveError> = None;
    let mut hits: Vec<(usize, usize, String)> = Vec::new(); // (前缀长度, 服务下标, 余下对外名)
    for (name, idxs) in &es.service_names {
        let with_sep = format!("{name}/");
        if let Some(rest) = m.strip_prefix(with_sep.as_str()) {
            for &i in idxs {
                hits.push((name.len(), i, rest.to_string()));
            }
        }
    }
    if !hits.is_empty() {
        hits.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)).then(a.2.cmp(&b.2)));
        let best_len = hits[0].0;
        let unique: Vec<&(usize, usize, String)> =
            hits.iter().filter(|(l, _, _)| *l == best_len).collect();
        if unique.len() > 1 {
            let names: Vec<String> = unique.iter().map(|(_, i, _)| es.svc_display(*i)).collect();
            return Err(err(
                StatusCode::BAD_REQUEST,
                format!("ambiguous service prefix in '{m}': {}", names.join(", ")),
            ));
        }
        let (_, idx, rest) = unique[0];
        // 余下部分必须在该服务的对外名集合内
        let svc = es.service(*idx);
        let allowed = if svc.override_model {
            vec![svc.model.clone()]
        } else {
            external_names(&svc)
        };
        if !allowed.iter().any(|a| a == rest) {
            // 服务前缀命中但 rest 不在该服务对外名集合内：不立即报错（账号名可能与服务名同名，
            // 账号前缀形式仍可解析），先继续尝试账号前缀与裸名；都不命中才返回该错误。
            pending = Some(candidates_message(
                es,
                rest,
                Some(format!(
                    "model '{rest}' is not offered by service '{}'.",
                    svc.name
                )),
            ));
        } else {
            return Ok(Route::Named(*idx, rest.clone()));
        }
    }
    // 3) 账号名 + "/" 最长前缀 → 账号命名空间（聚合单位 = 账号）；同长多命中报错（不猜）。
    //    余下部分必须在该账号对外名集合内（不在 → 400 + 候选，不落回裸名匹配）。
    let mut acct_hits: Vec<(usize, usize, String)> = Vec::new(); // (前缀长度, 账号下标, 余下对外名)
    for (a, acct) in es.accounts.iter().enumerate() {
        for label in [&acct.display, &acct.key] {
            let with_sep = format!("{label}/");
            if let Some(rest) = m.strip_prefix(with_sep.as_str()) {
                acct_hits.push((label.len(), a, rest.to_string()));
            }
        }
    }
    if !acct_hits.is_empty() {
        acct_hits.sort_by(|x, y| y.0.cmp(&x.0).then(x.1.cmp(&y.1)).then(x.2.cmp(&y.2)));
        let best_len = acct_hits[0].0;
        let mut seen = std::collections::HashSet::new();
        let unique: Vec<&(usize, usize, String)> = acct_hits
            .iter()
            .filter(|(l, _, _)| *l == best_len)
            .filter(|(_, a, _)| seen.insert(*a))
            .collect();
        if unique.len() > 1 {
            let names: Vec<String> = unique
                .iter()
                .map(|(_, a, _)| es.acct_display(*a).to_string())
                .collect();
            return Err(err(
                StatusCode::BAD_REQUEST,
                format!("ambiguous account prefix in '{m}': {}", names.join(", ")),
            ));
        }
        let (_, a, rest) = unique[0];
        if !es.acct_name_sets[*a].contains(rest) {
            // entry.models 声明了该名字但该账号没有任何服务发布它 → 按账号归属落到兜底服务
            if let Some(svc) = es.entry_passthrough(*a, rest) {
                return Ok(Route::Passthrough(svc, rest.clone()));
            }
            // 账号前缀也失败：若此前服务前缀已命中但校验失败（账号名==服务名场景），
            // 服务前缀优先，返回那个错误；否则按账号口径报错（不落回裸名，审计 S2）。
            return Err(pending.take().unwrap_or_else(|| {
                candidates_message(
                    es,
                    rest,
                    Some(format!(
                        "model '{rest}' is not offered by account '{}'.",
                        es.acct_display(*a)
                    )),
                )
            }));
        }
        // 账号前缀用**完整**的账号裸名表：providers 收窄不裁剪它，所以这里总能找到该账号
        // 真正发布这个对外名的服务（别名链 models_map 照常生效），不会退化到兜底服务。
        let slot = es
            .acct_bare
            .get(rest)
            .and_then(|slots| slots.iter().find(|s| s.acct == *a))
            .copied();
        return Ok(match slot {
            // 该账号的服务发布了这个名字 → 归属服务直连；只在上游模型列表里 → 兜底转发
            Some(s) if s.published => Route::Named(s.svc, rest.clone()),
            Some(s) => Route::Passthrough(s.svc, rest.clone()),
            // 该账号的表里没有这个名字（理论上被上面的集合校验挡住）：兜底转发，不猜错账号
            None => match es.passthrough.get(*a).copied().flatten() {
                Some(t) => Route::Passthrough(t, rest.clone()),
                None => {
                    return Err(pending.take().unwrap_or_else(|| {
                        candidates_message(
                            es,
                            rest,
                            Some(format!(
                                "model '{rest}' is not offered by account '{}'.",
                                es.acct_display(*a)
                            )),
                        )
                    }))
                }
            },
        });
    }
    // 4) 裸名账号级唯一匹配：整串命中裸名表的情况已由第 ⓪ 步（[`bare_route`]）处理并返回，
    //    走到这里 = 裸名表里没有这个名字。看 entry.models / 主模型是否声明了它（按账号归属
    //    兜底）；多账号都能兜底时给配置侧的提供方指引（不猜账号），不引导客户端改请求。
    let owners = es.declared_owners(m);
    match owners.len() {
        1 => {
            return Ok(Route::Passthrough(
                es.passthrough[owners[0]].unwrap(),
                m.to_string(),
            ))
        }
        n if n > 1 => return Err(provider_guide(es, m, &owners)),
        _ => {}
    }
    match pending {
        Some(e) => Err(e),
        None => Err(candidates_message(es, m, None)),
    }
}

/// 兜底转发副本：跳过服务层模型策略，客户端请求的名字原样转发。
///
/// 兜底名字必然不在该服务的对外名集合内（`models ∪ models_map 键 ∪ 主模型`，见
/// [`external_names`]）：服务配了任意别名，服务层 `apply_model_policy` 判定的白名单就
/// 「非空」，兜底名落在白名单外被 `ModelPolicy::Clamp` 改写成服务主模型 —— 客户端以为调的是
/// 自己请求的模型，实际换了模型。别名映射也因同一理由不可能命中，故 `models_map` 无需改动；
/// 只清服务级 `models`（本就没有服务级门禁语义）并置 `Passthrough` 让服务层改写短路。
pub(crate) fn passthrough_copy(svc: &mut Service) {
    svc.models.clear();
    svc.model_policy = ModelPolicy::Passthrough;
}

/// 统一入口错误体：同时兼容 Anthropic / OpenAI 客户端解析（对齐 auth::error_response 形态）。
pub(super) fn entry_error(e: ResolveError) -> Response {
    (
        e.status,
        [(axum::http::header::CONTENT_TYPE, "application/json")],
        serde_json::to_vec(&json!({
            "type": "error",
            "error": {"type": "invalid_request_error", "message": e.message},
        }))
        .unwrap_or_default(),
    )
        .into_response()
}
