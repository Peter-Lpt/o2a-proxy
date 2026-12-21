//! HTTP 端点与路由：GET 发现/统计/状态端点与统一 POST 入口。

use std::sync::Arc;

use axum::extract::{DefaultBodyLimit, Request, State};
use axum::http::{Method, StatusCode};
use axum::response::Response;
use axum::routing::any;
use axum::Router;

use serde_json::{json, Value};

use o2a_config::OpenaiApi;

use crate::auth;
use crate::handlers::json_response;
use crate::proxy::dispatch_request_as;
use crate::state::MAX_BODY_SIZE;

use super::app::EntryApp;
use super::proto::{adapt, entry_known_path, proto_of, token_matches, unsupported_endpoint, Proto};
use super::route::{entry_error, err, passthrough_copy, resolve, Route};
use super::state::EntryState;

/// `/v1/models`：形状判定与条目渲染都在 [`crate::models`]，这里只负责序列化。
///
/// Claude Code 的发现过滤器只保留 id 含 `claude` / `anthropic` 的条目，需给服务的
/// `models_map` 加含 `claude` 的别名键才能在下拉里看到。
fn models_response(es: &EntryState, shape: crate::models::Shape) -> Response {
    json_response(
        &crate::models::render_with_catalog(shape, &es.models, Some(&es.catalog())),
        StatusCode::OK,
    )
}

/// 入口对外提供的人读端点清单（根路径的发现响应与未知路径 404 共用同一份）。
pub const ENTRY_ENDPOINTS: [&str; 15] = [
    "/v1/messages",
    "/v1/messages/count_tokens",
    "/v1/chat/completions",
    "/v1/responses",
    "/v1/images/generations",
    "/v1/videos",
    "/v1/audio/speech",
    "/v1/audio/transcriptions",
    "/v1/audio/translations",
    "/v1/models",
    "/_refresh_models",
    "/quota",
    "/stats",
    "/health",
    "/status",
];

/// 入口运行事实：发现响应、`/status`、`/health` 共用的那 6 个字段。
///
/// 收在一处是因为它们必须逐字一致——新增一个运行事实如果只改了其中一两处，就会出现
/// "`/health` 与 `/status` 对不上"。各响应在此基础上 `insert` 自己的增量字段
/// （如 `/status` 的 `upstream_*`）。
fn entry_facts(app: &EntryApp, es: &EntryState) -> serde_json::Map<String, Value> {
    let (id, name) = app.identity();
    let mut out = serde_json::Map::new();
    out.insert("mode".into(), json!("entry"));
    // 运行事实：真实监听端口（桌面端据此显示与对账，不再用配置里的端口猜）
    out.insert("port".into(), json!(app.port()));
    out.insert("entry_id".into(), json!(id));
    out.insert("entry_name".into(), json!(name));
    out.insert("services".into(), json!(es.states.len()));
    out.insert("names".into(), json!(es.candidates.len()));
    out
}

/// 根路径的发现响应：列出可用端点与当前装载计数。
fn discovery_response(es: &EntryState, app: &EntryApp) -> Response {
    let mut out = entry_facts(app, es);
    out.insert("status".into(), json!("ok"));
    out.insert("endpoints".into(), json!(ENTRY_ENDPOINTS));
    json_response(&Value::Object(out), StatusCode::OK)
}

/// 入口的 `/stats`：该入口名下**全部账号**的汇总（聚合视图同口径）。
///
/// 记录里的 `service` 就是入口服务本身，所以取一个"只按服务过滤"的读取实例
/// （account 留空 → 读取端不按账号过滤）即可一次拿到全账号口径；
/// 定价目录、保留期、统计目录都取任一成员单元（同一进程、同一统计目录、同一份配置）。
fn stats_response(es: &EntryState, app: &EntryApp, query: Option<&str>) -> Response {
    // 与普通服务端口的 `/stats`、`/quota` 共用同一套查询串解析（含 %XX 与 '+' 反转义）
    let q = crate::handlers::query_params(query);
    let period = match q.get("period").map(String::as_str) {
        Some("hour") => "hour",
        Some("day") => "day",
        Some("all") => "all",
        _ => "day",
    }
    .to_string();
    let account = q
        .get("account")
        .map(|a| a.trim().to_string())
        .filter(|a| !a.is_empty());
    let Some(st) = es.states.first() else {
        return json_response(&json!({"error": "no service in entry"}), StatusCode::OK);
    };
    let Some(registry) = st.stats_registry.clone() else {
        return json_response(
            &json!({"error": "stats registry unavailable"}),
            StatusCode::OK,
        );
    };
    let (id, name) = app.identity();
    // `?account=<id>` 与普通服务端口同一语义：只看该账号在该入口名下的记录。
    // 不认这个参数的话，指向聚合端口按账号取数会静默拿到全账号口径。
    let mut out = match &account {
        Some(acc) => {
            let refs = vec![o2a_stats::ServiceSummaryRef {
                name: name.clone(),
                service_id: id.clone(),
            }];
            o2a_stats::get_account_summary(registry.env(), acc, &refs, &period)
        }
        None => registry.get(&name, &id, "", "", false).get_summary(&period),
    };
    if let Some(obj) = out.as_object_mut() {
        obj.insert("service".into(), json!(name));
        obj.insert("service_id".into(), json!(id));
        obj.insert("entry_id".into(), json!(id));
        obj.insert("scope".into(), json!("entry"));
    }
    json_response(&out, StatusCode::OK)
}

/// 聚合级任务快照：任一参与服务有在途流即 active（悬浮窗/状态条驱动）。
fn status_response(app: &EntryApp, es: &EntryState) -> Response {
    let mut active = false;
    let mut streams = 0i64;
    for st in &es.states {
        let t = st.task_snapshot();
        active |= t.active;
        streams += t.active_streams;
    }
    let mut out = entry_facts(app, es);
    out.insert("active".into(), json!(active));
    out.insert("active_streams".into(), json!(streams));
    out.insert("selectable".into(), json!(true));
    // 上游模型列表拉取的可见性（桌面端与用户据此判断名字表是否完整）：
    // 失败账号缺席会让裸名静默退化，所以失败清单必须看得见。
    out.insert("upstream_total".into(), json!(es.upstream_total));
    out.insert("upstream_failed".into(), json!(es.upstream_failed));
    out.insert("upstream_names".into(), json!(es.upstream_names));
    // 靠落盘缓存顶着名字的账号（与 upstream_failed 互斥），名单可能已过期。
    out.insert("upstream_cached".into(), json!(es.upstream_cached));
    if !es.models_fetched_at.is_empty() {
        out.insert("models_fetched_at".into(), json!(es.models_fetched_at));
    }
    json_response(&Value::Object(out), StatusCode::OK)
}

pub fn build_router(app: Arc<EntryApp>) -> Router {
    Router::new()
        .route("/", any(handle_entry))
        .route("/{*tail}", any(handle_entry))
        .layer(DefaultBodyLimit::max(MAX_BODY_SIZE))
        .with_state(app)
}

async fn handle_entry(State(app): State<Arc<EntryApp>>, mut req: Request) -> Response {
    if crate::attribution::strip_agent_prefix(&mut req).is_err() {
        return json_response(
            &json!({"error":"invalid local agent path"}),
            StatusCode::BAD_REQUEST,
        );
    }
    let es = app.state();
    let method = req.method().clone();
    let path = req.uri().path().to_string();
    let query = req.uri().query().map(|q| q.to_string());
    let headers = req.headers().clone();

    if path == "/health" {
        let mut out = entry_facts(&app, &es);
        out.insert("status".into(), json!("ok"));
        return json_response(&Value::Object(out), StatusCode::OK);
    }
    // 一份凭证：匹配任一服务 auth_token 即放行（管理端点同样在鉴权之后）。
    // 逐 token 常量时间比较，不用 Vec::contains（短路比较会泄露 token 前缀）。
    if !es.token_set.is_empty() {
        let supplied = auth::extract_client_token(&headers);
        if !token_matches(&es.token_set, &supplied) {
            return auth::error_response();
        }
    }
    // 热重载：作为服务的入口走引擎级 diff（名字表重建 + 端口变更换绑），
    // 与普通服务同一套语义；静态实例/独立入口进程退化为名字表重载。
    if method == Method::POST && path == "/_reload" {
        let result = match app.engine() {
            Some(engine) => crate::reload::do_reload_result(engine).await,
            None => app.reload().await,
        };
        return match result {
            Ok(n) => json_response(
                &json!({"status": "reloaded", "services": n}),
                StatusCode::OK,
            ),
            Err(e) => json_response(
                &json!({"status": "error", "error": e.to_string()}),
                StatusCode::INTERNAL_SERVER_ERROR,
            ),
        };
    }
    // 只重拉名字表，不重读配置、不重建转发单元（比 /_reload 轻）。
    if method == Method::POST && path == "/_refresh_models" {
        return match app.refresh_models().await {
            Ok(n) => json_response(&json!({"status": "refreshed", "names": n}), StatusCode::OK),
            Err(e) => json_response(
                &json!({"status": "error", "error": e.to_string()}),
                StatusCode::INTERNAL_SERVER_ERROR,
            ),
        };
    }
    // 定价缓存清理（对齐独立端口 /pricing-reload）
    if method == Method::POST && path == "/pricing-reload" {
        if let Some(st) = es.states.first() {
            if let Some(reg) = &st.stats_registry {
                reg.clear_pricing_cache();
            }
        }
        return json_response(&json!({"status": "pricing reloaded"}), StatusCode::OK);
    }
    if method == Method::GET {
        if crate::video::is_video_path(&path) {
            return entry_video_get(&es, &path, &headers).await;
        }
        return match path.as_str() {
            "/models" | "/v1/models" => {
                models_response(&es, crate::models::shape_of(&headers, query.as_deref()))
            }
            "/status" => status_response(&app, &es),
            // 聚合就是一条服务，它的端口同样提供 /stats：口径 = 该入口名下全部账号的记录
            // （桌面端「聚合」视图与之一致）。period 仍走 ?period=hour|day|all。
            "/stats" => stats_response(&es, &app, query.as_deref()),
            // 额度/定价是账号维度、与当前服务无关：入口端口也提供，
            // 这样「仅入口」模式下桌面端仍能取到额度与费用依据。
            "/quota" => match es.states.first() {
                Some(st) => crate::m5_quota::handle_quota(st, query.as_deref()).await,
                None => json_response(&json!({"error": "no service in entry"}), StatusCode::OK),
            },
            "/pricing-meta" => match es.states.first() {
                Some(st) => crate::m5_quota::handle_pricing_meta(st),
                None => json_response(&json!({"error": "no service in entry"}), StatusCode::OK),
            },
            // 只把根路径当"发现"响应；其它未知 GET 如实 404（此前一律 200 + 摘要，
            // 会让按 /stats 之类探活/取数的外部工具拿到"看起来正常"的空结果）。
            "/" => discovery_response(&es, &app),
            _ => json_response(
                &json!({
                    "error": {
                        "type": "not_found_error",
                        "message": format!("unknown path '{path}'"),
                    },
                    "mode": "entry",
                    "endpoints": ENTRY_ENDPOINTS,
                }),
                StatusCode::NOT_FOUND,
            ),
        };
    }
    if method != Method::POST {
        return json_response(
            &json!({"type": "error", "error": {"type": "api_error", "message": "method not allowed"}}),
            StatusCode::METHOD_NOT_ALLOWED,
        );
    }
    // Images 只接入 `/images/generations`（JSON）；edits / variations 是 multipart 端点，
    // 不支持也不按请求体形状猜。需要编辑时用 generations 的 `image` 字段。
    if crate::image::is_image_family_path(&path) && !crate::image::is_images_path(&path) {
        tracing::warn!("[entry] 不支持的图片端点 POST '{path}'：仅支持 /v1/images/generations");
        return entry_error(err(
            StatusCode::NOT_FOUND,
            format!(
                "endpoint '{path}' is not supported by the unified entry; \
                 only /v1/images/generations is supported (pass 'image' in the generation request for editing)"
            ),
        ));
    }
    if crate::video::is_video_path(&path) && !crate::video::is_video_create_path(&path) {
        tracing::warn!(
            "[entry] 不支持的视频端点 POST '{path}'：仅支持 POST /v1/videos 与 GET 查询"
        );
        return entry_error(err(
            StatusCode::NOT_FOUND,
            format!(
                "endpoint '{path}' is not supported by the unified entry; \
                 use POST /v1/videos, GET /v1/videos/{{id}} or GET /v1/videos/{{id}}/content"
            ),
        ));
    }
    if crate::audio::is_audio_path(&path)
        && !crate::audio::is_audio_speech_path(&path)
        && !crate::audio::is_audio_multipart_path(&path)
    {
        tracing::warn!("[entry] 不支持的音频端点 POST '{path}'");
        return entry_error(err(
            StatusCode::NOT_FOUND,
            format!(
                "endpoint '{path}' is not supported by the unified entry; \
                 use /v1/audio/speech, /v1/audio/transcriptions or /v1/audio/translations"
            ),
        ));
    }
    // 明确不支持的上游端点族（embeddings / audio / files / batches / moderations …）：
    // 入口没有这些协议，若继续走「未知路径 → 按请求体形状」会把非对话请求静默当成
    // chat/responses 打到上游（客户端只会拿到上游的怪异报错，统计里还多一条无意义记录）。
    if let Some(marker) = unsupported_endpoint(&path) {
        tracing::warn!(
            "[entry] 不支持的上游端点 POST '{path}'（命中 '{marker}'）：直接 404，不转发"
        );
        return entry_error(err(
            StatusCode::NOT_FOUND,
            format!(
                "endpoint '{path}' is not supported by the unified entry; supported endpoints: \
                 /v1/messages, /v1/chat/completions, /v1/responses, /v1/images/generations, \
                 /v1/videos, /v1/audio/speech, /v1/audio/transcriptions, /v1/audio/translations"
            ),
        ));
    }

    let body: Vec<u8> = match axum::body::to_bytes(req.into_body(), MAX_BODY_SIZE).await {
        Ok(b) => b.into(),
        Err(_) => {
            return json_response(
                &json!({"type": "error", "error": {"type": "api_error", "message": "read error"}}),
                StatusCode::BAD_REQUEST,
            )
        }
    };
    let multipart = crate::audio::is_audio_multipart_path(&path);
    let content_type = headers
        .get(axum::http::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_string();
    let mut payload: Value = if multipart {
        // multipart 没有 JSON 请求体：只抽 model 供路由/协议判定，原 body 留给音频 handler。
        match crate::audio::multipart_model(&content_type, &body) {
            Some(m) => json!({"model": m}),
            None => json!({}),
        }
    } else {
        match serde_json::from_slice(&body) {
            Ok(p) => p,
            Err(_) => {
                return json_response(
                    &json!({"type": "error", "error": {"type": "api_error", "message": "invalid json"}}),
                    StatusCode::BAD_REQUEST,
                )
            }
        }
    };
    let proto = proto_of(&path, &payload);
    // 遗留的文本补全端点（`/v1/completions` 带 `prompt`）：入口不做 prompt→messages 转换，
    // 此前会被当成 Chat 请求、原样把 `prompt` 打到上游的 /chat/completions（真上游多半 400，
    // 有些还会回一个 Chat 形状的 200，客户端按 text_completion 解析就错了）。这里如实拒绝，
    // 并告诉客户端该用哪个端点 —— 宁可报清楚，也不要静默转发错形状。
    if !matches!(proto, Proto::Images | Proto::Videos | Proto::Audio)
        && payload.get("prompt").is_some()
        && payload.get("messages").is_none()
    {
        tracing::warn!(
            "[entry] 遗留文本补全请求 POST '{path}'（body 带 prompt、无 messages）：不支持，返回 404"
        );
        return entry_error(err(
            StatusCode::NOT_FOUND,
            format!(
                "legacy text completion on '{path}' is not supported by the unified entry; \
use /v1/chat/completions (or /v1/messages)"
            ),
        ));
    }
    let model = payload
        .get("model")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    // 主模型策略（对齐单层服务）：override_model 开 = 忽略客户端模型名、一律钉主模型；
    // 关 = 按名路由，主模型只在客户端没传模型名时兜底。用 `primary_spelling`：主模型裸名
    // 解析不了时它已经退到 entry.models 里指向同一模型的 `账号名/模型名` 写法。
    let want = if (es.override_model || model.trim().is_empty()) && !es.model.is_empty() {
        es.primary_spelling.clone()
    } else {
        model.clone()
    };
    // 其它未知路径保持「按请求体形状判定」的兼容行为，但不再静默：记路径与判定结果。
    if !entry_known_path(&path) {
        tracing::warn!(
            "[entry] 未知 POST 路径 '{path}'：按请求体形状判定为入站协议 {}，按兼容行为转发",
            proto.as_str()
        );
    }
    let (idx, ext, passthrough) = match resolve(&es, &want) {
        Ok(Route::Pinned(i)) => (i, None, false),
        Ok(Route::Named(i, ext)) => (i, Some(ext), false),
        Ok(Route::Passthrough(i, ext)) => (i, Some(ext), true),
        Err(e) => return entry_error(e),
    };
    let base = es.service(idx);
    let mut adapted = match adapt(&base, &path, &payload, proto) {
        Ok(s) => s,
        Err(e) => return entry_error(e),
    };
    // 转发副本改用**入口自己的身份**：客户端连的是入口，记录里的服务就该是入口。
    // 账号 / 端点 / 参数 / 计价仍取成员，真正转发与额度归属不变；上游调用、日志与
    // 统计都跟着这份副本走，于是"入口服务 + 真实成员账号"自然落成一条记录。
    // 成员名另存一份，只用于路由日志 —— 排查时需要知道这次落在哪个转发单元上。
    let member = adapted.name.clone();
    let member_key = if adapted.id.is_empty() {
        member.clone()
    } else {
        adapted.id.clone()
    };
    let (entry_id, entry_name) = app.identity();
    adapted.id = entry_id;
    adapted.name = entry_name.clone();
    if passthrough {
        // 该名字靠 entry.models 声明放行、不在服务自己的对外名里：跳过服务层模型策略
        // （清服务级 models + 置 Passthrough，理由见 [`passthrough_copy`]），
        // 免得被服务层白名单二次拦下后 clamp 成主模型（别名映射与协议适配照旧生效）。
        passthrough_copy(&mut adapted);
    }
    let body = if multipart {
        match &ext {
            Some(ext) => {
                if crate::audio::multipart_model(&content_type, &body).as_deref()
                    != Some(ext.as_str())
                {
                    crate::audio::rewrite_multipart_model(&content_type, &body, ext).unwrap_or(body)
                } else {
                    body
                }
            }
            None => body,
        }
    } else {
        match &ext {
            Some(ext) => {
                if payload.get("model").and_then(Value::as_str) != Some(ext.as_str()) {
                    if let Some(obj) = payload.as_object_mut() {
                        obj.insert("model".into(), Value::String(ext.clone()));
                    }
                }
                serde_json::to_vec(&payload).unwrap_or(body)
            }
            None => body,
        }
    };
    let proto_s = proto.as_str();
    match &ext {
        Some(ext) => tracing::info!(
            "[entry] {proto_s} model='{model}' → 入口 '{entry_name}' 转发单元 '{member}' 对外名 '{ext}' mode={} api={}",
            adapted.mode().as_str(),
            adapted
                .api
                .map(|a| match a {
                    OpenaiApi::AnthropicMessages => "anthropic-messages",
                    OpenaiApi::OpenaiCompletions => "openai-completions",
                    OpenaiApi::OpenaiResponses => "openai-responses",
                    OpenaiApi::OpenaiImages => "openai-images",
                    OpenaiApi::OpenaiVideos => "openai-videos",
                    OpenaiApi::OpenaiAudio => "openai-audio",
                })
                .unwrap_or("auto"),
        ),
        None => tracing::info!(
            "[entry] {proto_s} model='{model}' → 入口 '{entry_name}' 转发单元 '{member}'（钉选）mode={}",
            adapted.mode().as_str()
        ),
    }
    let response = dispatch_request_as(
        es.states[idx].clone(),
        headers,
        &path,
        query.as_deref(),
        body,
        Some((
            adapted,
            model,
            if base.id.starts_with(super::direct::ACCOUNT_DIRECT_ID_PREFIX) && base.port == 0 {
                crate::attribution::Route::Direct
            } else {
                crate::attribution::Route::Reuse(base.id)
            },
        )),
    )
    .await;
    if proto == Proto::Videos && crate::video::is_video_create_path(&path) {
        return crate::video::prefix_video_response(response, &member_key).await;
    }
    response
}

/// 入口的视频查询：video id 带 `<成员服务 id>__o2a__` 前缀，凭前缀找回成员转发单元。
async fn entry_video_get(es: &EntryState, path: &str, headers: &axum::http::HeaderMap) -> Response {
    let req_start = std::time::Instant::now();
    let parts = match crate::video::video_get_parts(path) {
        Some(p) => p,
        None => {
            return entry_error(err(
                StatusCode::NOT_FOUND,
                format!(
                    "endpoint '{path}' is not supported by the unified entry; \
                     use GET /v1/videos/{{id}} or GET /v1/videos/{{id}}/content"
                ),
            ))
        }
    };
    let (service_key, upstream_id) = match crate::video::split_entry_video_id(&parts.id) {
        Some(x) => x,
        None => {
            return entry_error(err(
                StatusCode::BAD_REQUEST,
                format!(
                    "video id '{}' is not an entry video id; use the id returned by this \
                     entry's POST /v1/videos",
                    parts.id
                ),
            ))
        }
    };
    let idx = es.states.iter().position(|st| {
        let svc = st.service.read().unwrap_or_else(|e| e.into_inner());
        svc.id == service_key || svc.name == service_key
    });
    let Some(idx) = idx else {
        return entry_error(err(
            StatusCode::NOT_FOUND,
            format!(
                "video '{0}' not found: no service matches '{service_key}'",
                parts.id
            ),
        ));
    };
    let svc = es.states[idx]
        .service
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .clone();
    if svc.api != Some(OpenaiApi::OpenaiVideos) {
        return entry_error(err(
            StatusCode::BAD_REQUEST,
            format!(
                "服务 '{}' 没有声明视频入口协议（api=openai-videos），不能接 GET /v1/videos/...",
                svc.name
            ),
        ));
    }
    crate::video::handle_get(
        crate::attribution::RequestState::new(
            es.states[idx].clone(),
            headers,
            "",
            crate::attribution::Route::Reuse(svc.id.clone()),
        ),
        &svc,
        upstream_id,
        parts.content,
        Some(service_key),
        req_start,
    )
    .await
}
