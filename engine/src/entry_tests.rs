//! 统一入口契约测试：名字解析顺序（见 `entry.rs` 模块文档「名字四类」与解析规则）、
//! 未知模型名策略、以及 mock 上游端到端。
//! 入口路径的 HTTP 形状见 `entry.rs` 的模块文档与 `build_router`。

use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::http::StatusCode;
use serde_json::{json, Value};
use std::collections::HashMap;

use crate::entry::{EntryState, Route};
use crate::state::ServiceState;
use o2a_config::{ClientKind, EntrySettings, ModelPolicy, ModelsMap, ServiceKind};

// ---------------------------------------------------------------------------
// 夹具
// ---------------------------------------------------------------------------

fn svc(
    id: &str,
    name: &str,
    model: &str,
    override_model: bool,
    models: Vec<&str>,
    models_map: Vec<(&str, &str)>,
) -> o2a_config::Service {
    o2a_config::Service {
        id: id.to_string(),
        name: name.to_string(),
        account: o2a_config::Account {
            id: format!("acc-{id}"),
            name: name.to_string(),
            api_key: "sk-test".to_string(),
            openai_url: "http://127.0.0.1:1/v1/chat/completions".to_string(),
            anthropic_url: String::new(),
            image_url: String::new(),
            video_url: String::new(),
            speech_url: String::new(),
            transcription_url: String::new(),
            api: String::new(),
            quota_source: "auto".to_string(),
            quota: None,
            defaults: Default::default(),
        },
        client: ClientKind::Anthropic, // anthropic 客户端 + openai 端点 → claude 模式
        host: "127.0.0.1".to_string(),
        port: 0,
        model: model.to_string(),
        override_model,
        max_tokens: Some(4096),
        api: None,
        upstream_api: o2a_config::UpstreamApi::OpenaiCompletions,
        thinking_mode: o2a_config::ThinkingMode::Auto,
        pricing_mode: o2a_config::PricingMode::Token,
        pricing_extra: None,
        pricing_raw: serde_json::Value::String(String::new()),
        auth_token: String::new(),
        enabled: true,
        autostart: false,
        models: models.into_iter().map(String::from).collect(),
        models_map: ModelsMap(
            models_map
                .into_iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect(),
        ),
        model_policy: ModelPolicy::Clamp,
        mode_override: None,
        extra_upstream_headers: Vec::new(),
        kind: ServiceKind::Upstream,
        members: Vec::new(),
        providers: Vec::new(),
    }
}

fn entry_state(services: Vec<o2a_config::Service>) -> EntryState {
    entry_state_with(services, &[], "")
}

/// 覆写服务所属账号（默认夹具每服务一个独立账号；同账号场景用它归并）。
fn acct(mut s: o2a_config::Service, id: &str, name: &str) -> o2a_config::Service {
    s.account.id = id.to_string();
    s.account.name = name.to_string();
    s
}
fn entry_state_with(
    services: Vec<o2a_config::Service>,
    providers: &[(String, String)],
    token: &str,
) -> EntryState {
    entry_state_cfg(
        services,
        EntrySettings {
            providers: providers.to_vec(),
            auth_token: token.to_string(),
            ..Default::default()
        },
    )
}

/// 直接拿顶层 entry 块建名字表（白名单 / 主模型 / 凭证覆盖等场景）。
fn entry_state_cfg(services: Vec<o2a_config::Service>, cfg: EntrySettings) -> EntryState {
    let states = services
        .into_iter()
        .map(|s| Arc::new(ServiceState::new(s, None)))
        .collect();
    EntryState::build(states, &cfg)
}

fn resolve_ok(es: &EntryState, m: &str) -> (usize, Option<String>) {
    match crate::entry::resolve(es, m) {
        Ok(Route::Pinned(i)) => (i, None),
        Ok(Route::Named(i, ext)) => (i, Some(ext)),
        Ok(Route::Passthrough(i, ext)) => (i, Some(ext)),
        Err(e) => panic!("expect route for '{m}', got {}: {}", e.status, e.message),
    }
}

/// 该名字是否走「白名单兜底归属」（没有任何服务发布它，靠 entry.models 声明放行）。
fn is_passthrough(es: &EntryState, m: &str) -> bool {
    matches!(crate::entry::resolve(es, m), Ok(Route::Passthrough(_, _)))
}

fn resolve_err(es: &EntryState, m: &str) -> (StatusCode, String) {
    match crate::entry::resolve(es, m) {
        Ok(_) => panic!("expect error for '{m}'"),
        Err(e) => (e.status, e.message),
    }
}

/// `resolve_raw` 的路由形状（不施加 entry.models 门禁；Named 与 Passthrough 分开断言）。
fn resolve_raw_ok(es: &EntryState, m: &str) -> (&'static str, usize, Option<String>) {
    match crate::entry::resolve_raw(es, m) {
        Ok(Route::Pinned(i)) => ("pinned", i, None),
        Ok(Route::Named(i, ext)) => ("named", i, Some(ext)),
        Ok(Route::Passthrough(i, ext)) => ("passthrough", i, Some(ext)),
        Err(e) => panic!("expect route for '{m}', got {}: {}", e.status, e.message),
    }
}

fn resolve_raw_err(es: &EntryState, m: &str) -> (StatusCode, String) {
    match crate::entry::resolve_raw(es, m) {
        Ok(_) => panic!("expect error for '{m}'"),
        Err(e) => (e.status, e.message),
    }
}

/// 三个服务的标准场景（对齐 handover 示例）：
/// oc-go（deepseek/qwen 重名）、wb（deepseek 重名 + 别名）、step（钉选）
fn sample() -> EntryState {
    entry_state(vec![
        svc(
            "svc-a",
            "oc-go",
            "oc-main",
            false,
            vec!["deepseek-v4.1-flash", "qwen3.8-flash"],
            vec![],
        ),
        svc(
            "svc-b",
            "wb",
            "wb-main",
            false,
            vec!["deepseek-v4.1-flash"],
            vec![("claude-sonnet-4", "wb-real")],
        ),
        svc("svc-c", "step", "step-main", true, vec![], vec![]),
    ])
}

// ---------------------------------------------------------------------------
// 解析：钉选形式（服务名/id）
// ---------------------------------------------------------------------------

#[test]
fn pinned_form_by_service_name_and_id() {
    let es = sample();
    let (i, ext) = resolve_ok(&es, "step");
    assert_eq!(i, 2);
    assert!(ext.is_none(), "钉选形式模型字段原样透传");
    let (i, ext) = resolve_ok(&es, "svc-c"); // 钉选服务的 id 整串
    assert_eq!(i, 2);
    assert!(ext.is_none());
}

/// 入口路径不做静默改写：非钉选服务的服务名不是模型名 → 400 + 该服务可用模型
#[test]
fn service_name_of_non_pinned_service_rejected_with_model_list() {
    let es = sample();
    let (status, msg) = resolve_err(&es, "wb");
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(msg.contains("是服务名而不是模型名"), "{msg}");
    assert!(msg.contains("deepseek-v4.1-flash"), "{msg}");
    assert!(msg.contains("claude-sonnet-4"), "{msg}");
    // 同名模型（服务名 == 对外名）仍按模型名走路由
    let es2 = entry_state(vec![svc(
        "svc-x",
        "same",
        "same",
        false,
        vec!["same"],
        vec![],
    )]);
    let (i, ext) = resolve_ok(&es2, "same");
    assert_eq!(i, 0);
    assert_eq!(ext.as_deref(), Some("same"));
}

// ---------------------------------------------------------------------------
// 解析：模型名优先于服务名（服务名不得抢占模型名命名空间）
// ---------------------------------------------------------------------------

/// 账号 A 发布了裸名 `m`，账号 B 的**钉选**服务也叫 `m`：整串是账号已发布的真实模型名，
/// 必须解析成 A 的模型，不能被 B 的钉选式抢成 `Pinned`（忽略客户端模型名）。
#[test]
fn bare_model_name_beats_pinned_service_name() {
    let es = entry_state(vec![
        acct(
            svc("svc-a", "publisher", "a-main", false, vec!["m"], vec![]),
            "acc-a",
            "acctA",
        ),
        acct(
            svc("svc-b", "m", "b-main", true, vec![], vec![]),
            "acc-b",
            "acctB",
        ),
    ]);
    let (kind, i, ext) = resolve_raw_ok(&es, "m");
    assert_eq!(kind, "named", "整串命中账号裸名表 → 按模型名解析");
    assert_eq!(i, 0, "落到发布它的账号 A 的服务");
    assert_eq!(ext.as_deref(), Some("m"));
}

/// 同上，但 B 的服务**非钉选**：不得返回「是服务名而不是模型名」的 400，应解析到 A 的模型。
#[test]
fn bare_model_name_beats_non_pinned_service_name() {
    let es = entry_state(vec![
        acct(
            svc("svc-a", "publisher", "a-main", false, vec!["m"], vec![]),
            "acc-a",
            "acctA",
        ),
        acct(
            svc("svc-b", "m", "b-main", false, vec!["other"], vec![]),
            "acc-b",
            "acctB",
        ),
    ]);
    let (kind, i, ext) = resolve_raw_ok(&es, "m");
    assert_eq!(kind, "named", "服务名不该把真实模型名判成 400");
    assert_eq!(i, 0);
    assert_eq!(ext.as_deref(), Some("m"));
}

/// 两个账号都发布 `m`，其中一个账号还有个服务也叫 `m`：必须是歧义 400 + 账号候选，
/// 不能因为服务名匹配而静默选中某个账号。
#[test]
fn ambiguous_bare_name_is_not_hidden_by_service_name() {
    // 非钉选服务名 == 模型名：旧行为会因「服务名与自己的对外名同名」静默选中账号 B
    let es = entry_state(vec![
        acct(
            svc("svc-a", "one", "a-main", false, vec!["m"], vec![]),
            "acc-a",
            "acctA",
        ),
        acct(
            svc("svc-b", "m", "b-main", false, vec!["m"], vec![]),
            "acc-b",
            "acctB",
        ),
    ]);
    let (status, msg) = resolve_raw_err(&es, "m");
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(msg.contains("ambiguous"), "{msg}");
    assert!(msg.contains("acctA/m"), "{msg}");
    assert!(msg.contains("acctB/m"), "{msg}");

    // 钉选服务名 == 模型名：也不该抢成 Pinned，同样是跨账号歧义
    let es = entry_state(vec![
        acct(
            svc("svc-a", "one", "a-main", false, vec!["m"], vec![]),
            "acc-a",
            "acctA",
        ),
        acct(
            svc("svc-b1", "direct", "b-main", false, vec!["m"], vec![]),
            "acc-b",
            "acctB",
        ),
        acct(
            svc("svc-b2", "m", "b-pin", true, vec![], vec![]),
            "acc-b",
            "acctB",
        ),
    ]);
    let (status, msg) = resolve_raw_err(&es, "m");
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(msg.contains("2 accounts"), "{msg}");
    assert!(msg.contains("acctA/m"), "{msg}");
    assert!(msg.contains("acctB/m"), "{msg}");
}

/// 含 `/` 的模型名：账号 `openai` 发布模型 `openai/gpt-4o`，整串必须解析到该模型本身，
/// 不能被第 ③ 步的账号前缀切成 `gpt-4o`。
#[test]
fn slash_model_name_is_not_hijacked_by_account_prefix() {
    let es = entry_state(vec![acct(
        svc(
            "svc-a",
            "openai-direct",
            "main",
            false,
            vec!["openai/gpt-4o", "gpt-4o"],
            vec![],
        ),
        "acc-openai",
        "openai",
    )]);
    let (kind, i, ext) = resolve_raw_ok(&es, "openai/gpt-4o");
    assert_eq!(kind, "named");
    assert_eq!(i, 0);
    assert_eq!(
        ext.as_deref(),
        Some("openai/gpt-4o"),
        "整串才是模型名，账号前缀不得把它切成 gpt-4o"
    );
}

/// 反向保证：服务名不在账号裸名表里时语义不变 —— 钉选服务仍可按服务名调用；非钉选服务名
/// 仍返回「是服务名而不是模型名」的 400。
#[test]
fn service_names_still_work_when_not_a_model_name() {
    let es = entry_state(vec![
        acct(
            svc("svc-pin", "pin", "pin-main", true, vec![], vec![]),
            "acc-p",
            "acctP",
        ),
        acct(
            svc(
                "svc-np",
                "plain",
                "plain-main",
                false,
                vec!["only-model"],
                vec![],
            ),
            "acc-n",
            "acctN",
        ),
    ]);
    let (kind, i, ext) = resolve_raw_ok(&es, "pin");
    assert_eq!(
        (kind, i, ext),
        ("pinned", 0, None),
        "钉选服务名照旧钉主模型"
    );
    let (status, msg) = resolve_raw_err(&es, "plain");
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(msg.contains("是服务名而不是模型名"), "{msg}");
}

// ---------------------------------------------------------------------------
// 解析：命名空间形式（`服务名/对外名` 前缀）
// ---------------------------------------------------------------------------

#[test]
fn namespaced_form_strips_prefix_and_validates_rest() {
    let es = sample();
    let (i, ext) = resolve_ok(&es, "oc-go/deepseek-v4.1-flash");
    assert_eq!(i, 0);
    assert_eq!(ext.as_deref(), Some("deepseek-v4.1-flash"));

    // 余下部分不在该服务对外名集合内 → 400（未知模型名策略）
    let (status, msg) = resolve_err(&es, "oc-go/claude-sonnet-4");
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(msg.contains("not offered by service 'oc-go'"), "{msg}");
    assert!(msg.contains("closest candidates"), "{msg}");
}

#[test]
fn namespaced_alias_reaches_service_alias_chain() {
    let es = sample();
    let (i, ext) = resolve_ok(&es, "wb/claude-sonnet-4");
    assert_eq!(i, 1);
    // 对外名原样写回；别名 → 上游名的改写由服务自身 apply_model_policy 完成
    assert_eq!(ext.as_deref(), Some("claude-sonnet-4"));
}

// ---------------------------------------------------------------------------
// 解析：裸名唯一性（按账号归并）
// ---------------------------------------------------------------------------

#[test]
fn bare_unique_and_ambiguous() {
    let es = sample();
    let (i, ext) = resolve_ok(&es, "qwen3.8-flash");
    assert_eq!(i, 0);
    assert_eq!(ext.as_deref(), Some("qwen3.8-flash"));

    // 歧义裸名 → 400 + 各服务命名空间候选
    let (status, msg) = resolve_err(&es, "deepseek-v4.1-flash");
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(msg.contains("oc-go/deepseek-v4.1-flash"), "{msg}");
    assert!(msg.contains("wb/deepseek-v4.1-flash"), "{msg}");
}

#[test]
fn bare_alias_key_resolves_to_owner() {
    let es = sample();
    let (i, ext) = resolve_ok(&es, "claude-sonnet-4");
    assert_eq!(i, 1);
    assert_eq!(ext.as_deref(), Some("claude-sonnet-4"));
}

// ---------------------------------------------------------------------------
// 解析：未知模型（拒绝 + 最接近候选）
// ---------------------------------------------------------------------------

#[test]
fn unknown_model_rejects_with_closest_candidates() {
    let es = sample();
    let (status, msg) = resolve_err(&es, "deepseek-v4.1-flas");
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(msg.contains("unknown model"), "{msg}");
    // 最接近候选应包含真实存在的 deepseek 名字
    assert!(msg.contains("deepseek"), "{msg}");
    let n = msg.split("closest candidates: ").count();
    assert_eq!(n, 2, "候选以 closest candidates: 分隔");
}

#[test]
fn missing_and_empty_model_rejected() {
    let es = sample();
    let (status, _) = resolve_err(&es, "");
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let (status, _) = resolve_err(&es, "   ");
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

// ---------------------------------------------------------------------------
// 解析：服务名重名必须报错（不猜）
// ---------------------------------------------------------------------------

#[test]
fn duplicate_service_names_are_ambiguous() {
    let es = entry_state(vec![
        svc("svc-a", "dup", "m1", true, vec![], vec![]),
        svc("svc-b", "dup", "m2", true, vec![], vec![]),
    ]);
    let (status, msg) = resolve_err(&es, "dup");
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(msg.contains("ambiguous"), "{msg}");
}

// ---------------------------------------------------------------------------
// 端到端：mock 上游断言入口转发的 model 字段
// ---------------------------------------------------------------------------

struct MockUpstream {
    base: String,
    captured: Arc<Mutex<Vec<Value>>>,
}

/// 起 mock 上游：POST /v1/chat/completions，捕获请求体并回最小合法 chat completion。
async fn spawn_mock() -> MockUpstream {
    let captured: Arc<Mutex<Vec<Value>>> = Arc::new(Mutex::new(Vec::new()));
    let captured_h = captured.clone();
    let captured_img = captured.clone();
    let app = axum::Router::new()
        .route(
            "/v1/chat/completions",
            axum::routing::post(move |req: axum::extract::Request| async move {
                let body = axum::body::to_bytes(req.into_body(), 1 << 20)
                    .await
                    .unwrap_or_default();
                let payload: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
                captured_h.lock().unwrap().push(payload.clone());
                let model = payload.get("model").cloned().unwrap_or(json!(""));
                let resp = json!({
                    "id": "chat-1",
                    "model": model,
                    "choices": [{
                        "index": 0,
                        "message": {"role": "assistant", "content": "ok"},
                        "finish_reason": "stop",
                    }],
                    "usage": {"prompt_tokens": 1, "completion_tokens": 1, "total_tokens": 2},
                });
                axum::response::Response::builder()
                    .status(StatusCode::OK)
                    .header("content-type", "application/json")
                    .body(axum::body::Body::from(resp.to_string()))
                    .unwrap()
            }),
        )
        .route(
            "/v1/images/generations",
            axum::routing::post(move |req: axum::extract::Request| async move {
                let body = axum::body::to_bytes(req.into_body(), 1 << 20)
                    .await
                    .unwrap_or_default();
                let payload: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
                captured_img.lock().unwrap().push(payload);
                let resp = json!({
                    "created": 1,
                    "data": [{"url": "http://img.local/x.png"}],
                });
                axum::response::Response::builder()
                    .status(StatusCode::OK)
                    .header("content-type", "application/json")
                    .body(axum::body::Body::from(resp.to_string()))
                    .unwrap()
            }),
        );
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
        .await
        .unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    MockUpstream {
        base: format!("http://{addr}/v1/chat/completions"),
        captured,
    }
}

/// 任意路径都回固定 JSON 的捕获型 mock 上游（图片转换等自定义路由测试用）。
async fn spawn_capture_upstream(response: Value) -> (String, Arc<Mutex<Vec<Value>>>) {
    let captured: Arc<Mutex<Vec<Value>>> = Arc::new(Mutex::new(Vec::new()));
    let cap = captured.clone();
    let router = axum::Router::new().route(
        "/{*tail}",
        axum::routing::post(move |req: axum::extract::Request| {
            let cap = cap.clone();
            let response = response.clone();
            async move {
                let body = axum::body::to_bytes(req.into_body(), 1 << 20)
                    .await
                    .unwrap_or_default();
                let payload: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
                cap.lock().unwrap().push(payload);
                axum::response::Response::builder()
                    .status(StatusCode::OK)
                    .header("content-type", "application/json")
                    .body(axum::body::Body::from(response.to_string()))
                    .unwrap()
            }
        }),
    );
    let base = crate::testutil::serve_router(router).await;
    (base, captured)
}

/// 起统一入口（随机端口），返回地址。
async fn spawn_entry(services: Vec<o2a_config::Service>) -> (u16, Vec<Arc<Mutex<Vec<Value>>>>) {
    spawn_entry_cfg(services, EntrySettings::default()).await
}

/// 起统一入口（可指定顶层 entry 块：白名单 / 主模型 / 凭证覆盖）。
async fn spawn_entry_cfg(
    services: Vec<o2a_config::Service>,
    cfg: EntrySettings,
) -> (u16, Vec<Arc<Mutex<Vec<Value>>>>) {
    let mut states = Vec::new();
    let mut captures = Vec::new();
    for mut s in services {
        let mock = spawn_mock().await;
        s.account.openai_url = mock.base.clone();
        captures.push(mock.captured.clone());
        states.push(Arc::new(ServiceState::new(s, None)));
    }
    let es = Arc::new(EntryState::build(states, &cfg));
    let router = crate::entry::build_router(crate::entry::EntryApp::stateless(es));
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
        .await
        .unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        axum::serve(listener, router).await.unwrap();
    });
    (port, captures)
}

fn anthropic_post(model: &str) -> Value {
    json!({
        "model": model,
        "max_tokens": 100,
        "stream": false,
        "messages": [{"role": "user", "content": "hi"}],
    })
}

async fn post_entry(
    port: u16,
    path: &str,
    payload: &Value,
    token: Option<&str>,
) -> reqwest::Response {
    let mut req = reqwest::Client::new()
        .post(format!("http://127.0.0.1:{port}{path}"))
        .json(payload);
    if let Some(t) = token {
        req = req.bearer_auth(t);
    }
    req.send().await.unwrap()
}

fn last_model(captured: &Arc<Mutex<Vec<Value>>>) -> String {
    let cap = captured.lock().unwrap();
    assert!(!cap.is_empty(), "upstream received no request");
    cap.last()
        .unwrap()
        .get("model")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string()
}

#[tokio::test]
async fn e2e_prefixed_name_routes_to_right_upstream_with_external_name() {
    let (port, caps) = spawn_entry(sample_services()).await;
    let resp = post_entry(
        port,
        "/v1/messages",
        &anthropic_post("oc-go/deepseek-v4.1-flash"),
        None,
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(last_model(&caps[0]), "deepseek-v4.1-flash");
    assert!(caps[1].lock().unwrap().is_empty(), "wb 不应收到请求");
    tokio::time::sleep(Duration::from_millis(10)).await;
}

#[tokio::test]
async fn e2e_alias_key_forwards_real_upstream_model() {
    let (port, caps) = spawn_entry(sample_services()).await;
    // 别名键：入口定位到 wb；服务自身把别名改写为真实上游模型名
    let resp = post_entry(
        port,
        "/v1/messages",
        &anthropic_post("wb/claude-sonnet-4"),
        None,
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(last_model(&caps[1]), "wb-real");
}

#[tokio::test]
async fn e2e_pinned_service_name_forces_main_model() {
    let (port, caps) = spawn_entry(sample_services()).await;
    let resp = post_entry(port, "/v1/messages", &anthropic_post("step"), None).await;
    assert_eq!(resp.status(), StatusCode::OK);
    // 钉选服务：模型字段原样进入服务链路，override_model 强转主模型
    assert_eq!(last_model(&caps[2]), "step-main");
}

#[tokio::test]
async fn e2e_ambiguous_bare_name_is_rejected_with_prefixed_candidates() {
    let (port, _caps) = spawn_entry(sample_services()).await;
    let resp = post_entry(
        port,
        "/v1/messages",
        &anthropic_post("deepseek-v4.1-flash"),
        None,
    )
    .await;
    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
    let body: Value = resp.json().await.unwrap();
    let msg = body
        .pointer("/error/message")
        .and_then(Value::as_str)
        .unwrap_or("");
    assert!(msg.contains("oc-go/deepseek-v4.1-flash"), "{msg}");
}

#[tokio::test]
async fn e2e_unknown_model_rejected_400_not_clamped() {
    let (port, caps) = spawn_entry(sample_services()).await;
    let resp = post_entry(port, "/v1/messages", &anthropic_post("no-such-model"), None).await;
    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
    let body: Value = resp.json().await.unwrap();
    let msg = body
        .pointer("/error/message")
        .and_then(Value::as_str)
        .unwrap_or("");
    assert!(msg.contains("unknown model"), "{msg}");
    assert!(msg.contains("closest candidates"), "{msg}");
    for c in &caps {
        assert!(c.lock().unwrap().is_empty(), "未知模型不应到达任何上游");
    }
}

#[tokio::test]
async fn e2e_one_credential_gate() {
    let mut services = sample_services();
    for s in services.iter_mut() {
        s.auth_token = "tk-entry-test".to_string();
    }
    let (port, _caps) = spawn_entry(services).await;
    // 错误凭证 → 401
    let resp = post_entry(port, "/v1/messages", &anthropic_post("step"), Some("wrong")).await;
    assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
    // 正确凭证 → 通过（step 钉选可达）
    let resp = post_entry(
        port,
        "/v1/messages",
        &anthropic_post("step"),
        Some("tk-entry-test"),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    // /health 恒放行
    let resp = reqwest::Client::new()
        .get(format!("http://127.0.0.1:{port}/health"))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
}

#[tokio::test]
async fn e2e_models_endpoint_lists_candidates() {
    let (port, _caps) = spawn_entry(sample_services()).await;
    let resp = reqwest::Client::new()
        .get(format!("http://127.0.0.1:{port}/v1/models"))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let body: Value = resp.json().await.unwrap();
    let ids: Vec<String> = body["data"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|m| m.get("id").and_then(Value::as_str).map(String::from))
        .collect();
    // 钉选服务只发布服务名；歧义裸名以命名空间形式出现
    assert!(ids.contains(&"step".to_string()), "{ids:?}");
    assert!(
        ids.contains(&"oc-go/deepseek-v4.1-flash".to_string()),
        "{ids:?}"
    );
    assert!(
        ids.contains(&"wb/deepseek-v4.1-flash".to_string()),
        "{ids:?}"
    );
    assert!(ids.contains(&"qwen3.8-flash".to_string()), "{ids:?}");
}

fn sample_services() -> Vec<o2a_config::Service> {
    vec![
        svc(
            "svc-a",
            "oc-go",
            "oc-main",
            false,
            vec!["deepseek-v4.1-flash", "qwen3.8-flash"],
            vec![],
        ),
        svc(
            "svc-b",
            "wb",
            "wb-main",
            false,
            vec!["deepseek-v4.1-flash"],
            vec![("claude-sonnet-4", "wb-real")],
        ),
        svc("svc-c", "step", "step-main", true, vec![], vec![]),
    ]
}

// ---------------------------------------------------------------------------
// 差分测试（impl-plan T2）：入口转发 ≡ 独立端口直连（同一 mock 上游，捕获体等价）
// ---------------------------------------------------------------------------

#[tokio::test]
async fn e2e_entry_forward_equivalent_to_direct_port() {
    // 一个 mock 上游（/v1/messages，direct 模式目标），两个同配置服务共用
    let captured: Arc<Mutex<Vec<Value>>> = Arc::new(Mutex::new(Vec::new()));
    let captured_h = captured.clone();
    let app = axum::Router::new().route(
        "/v1/messages",
        axum::routing::post(move |req: axum::extract::Request| async move {
            let body = axum::body::to_bytes(req.into_body(), 1 << 20)
                .await
                .unwrap_or_default();
            captured_h
                .lock()
                .unwrap()
                .push(serde_json::from_slice(&body).unwrap_or(Value::Null));
            axum::response::Response::builder()
                .status(StatusCode::OK)
                .header("content-type", "application/json")
                .body(axum::body::Body::from(json!({"ok": true}).to_string()))
                .unwrap()
        }),
    );
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
        .await
        .unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    let base = format!("http://{addr}/v1/messages");

    let mut s = svc("svc-d", "dsrv", "dsrv-main", false, vec!["d-model"], vec![]);
    s.client = ClientKind::Anthropic;
    s.account.anthropic_url = base; // anthropic_url 有值 → direct 模式
    s.account.openai_url = String::new();
    let svc_for_port = s.clone();

    // 入口：单服务表
    let es = Arc::new(EntryState::build(
        vec![Arc::new(ServiceState::new(s, None))],
        &Default::default(),
    ));
    let entry_router = crate::entry::build_router(crate::entry::EntryApp::stateless(es));
    let l1 = tokio::net::TcpListener::bind(("127.0.0.1", 0))
        .await
        .unwrap();
    let entry_port = l1.local_addr().unwrap().port();
    tokio::spawn(async move { axum::serve(l1, entry_router).await.unwrap() });

    // 直连：独立端口 router
    let st = Arc::new(ServiceState::new(svc_for_port, None));
    let direct_router = crate::handlers::build_router(st);
    let l2 = tokio::net::TcpListener::bind(("127.0.0.1", 0))
        .await
        .unwrap();
    let direct_port = l2.local_addr().unwrap().port();
    tokio::spawn(async move { axum::serve(l2, direct_router).await.unwrap() });

    let payload = json!({
        "model": "dsrv/d-model",
        "max_tokens": 100,
        "stream": false,
        "messages": [{"role": "user", "content": "hi"}],
    });
    let r1 = post_entry(entry_port, "/v1/messages", &payload, None).await;
    assert_eq!(r1.status(), StatusCode::OK);
    let r2 = post_entry(
        direct_port,
        "/v1/messages",
        &anthropic_post("d-model"),
        None,
    )
    .await;
    assert_eq!(r2.status(), StatusCode::OK);

    let cap = captured.lock().unwrap();
    assert_eq!(cap.len(), 2, "两条链路各到达上游一次");
    // 语义等价：入口（剥前缀后）与直连转发的上游载荷一致
    assert_eq!(cap[0], cap[1], "入口转发载荷应与直连一致");
}

// ---------------------------------------------------------------------------
// entry 配置：提供方指定（重名收窄）与凭证覆盖
// ---------------------------------------------------------------------------

#[test]
fn provider_designation_narrows_ambiguous_bare_name() {
    let providers = vec![("deepseek-v4.1-flash".to_string(), "svc-a".to_string())];
    let es = entry_state_with(sample_services(), &providers, "");
    // 指定提供方后，裸名唯一归 oc-go；wb 仍可经前缀调用
    let (i, ext) = resolve_ok(&es, "deepseek-v4.1-flash");
    assert_eq!(i, 0);
    assert_eq!(ext.as_deref(), Some("deepseek-v4.1-flash"));
    let (i, ext) = resolve_ok(&es, "wb/deepseek-v4.1-flash");
    assert_eq!(i, 1);
    assert_eq!(ext.as_deref(), Some("deepseek-v4.1-flash"));
    // 未指定的名字不受影响（qwen 本就唯一归 oc-go）
    let (i, ext) = resolve_ok(&es, "qwen3.8-flash");
    assert_eq!(i, 0);
    assert_eq!(ext.as_deref(), Some("qwen3.8-flash"));
}

#[test]
fn provider_by_display_name_and_unmatched_provider_ignored() {
    // 按显示名指定
    let providers = vec![("deepseek-v4.1-flash".to_string(), "wb".to_string())];
    let es = entry_state_with(sample_services(), &providers, "");
    let (i, _) = resolve_ok(&es, "deepseek-v4.1-flash");
    assert_eq!(i, 1);
    // 提供方不在重名集合里 → 指定无效，保持歧义（不猜）
    let bad = vec![("deepseek-v4.1-flash".to_string(), "step".to_string())];
    let es2 = entry_state_with(sample_services(), &bad, "");
    let (status, _) = resolve_err(&es2, "deepseek-v4.1-flash");
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

#[test]
fn token_override_replaces_service_tokens() {
    let mut services = sample_services();
    for s in services.iter_mut() {
        s.auth_token = "svc-token".to_string();
    }
    let es = entry_state_with(services, &[], "entry-token");
    assert_eq!(es.token_set, vec!["entry-token".to_string()]);
}

// ---------- 聚合单位 = 账号（entry.accounts） ----------

#[test]
fn pick_by_accounts_selects_all_services_of_picked_accounts() {
    // svc() 默认每服务独立账号（id=acc-<服务id>，显示名=服务名）；同账号场景用 acct() 归并
    // acct() 把第二个服务归并到 svc-a 的账号（id=acc-svc-a，显示名 direct）
    let a2 = acct(
        svc("svc-a2", "direct2", "m-a2", false, vec![], vec![]),
        "acc-svc-a",
        "direct",
    );
    let all = vec![
        svc("svc-a", "direct", "m-a", false, vec![], vec![]),
        a2,
        svc("svc-b", "hermes", "m-b", false, vec![], vec![]),
    ];
    // 空选择 = 全部账号参与
    assert_eq!(crate::pick_by_accounts(all.clone(), vec![], &[]).0.len(), 3);
    // 按账号显示名或 id 命中，该账号下所有服务一起进聚合
    let got = crate::pick_by_accounts(all.clone(), vec![], &["direct".to_string()]).0;
    assert_eq!(got.len(), 2);
    let got = crate::pick_by_accounts(all.clone(), vec![], &["acc-svc-b".to_string()]).0;
    assert_eq!(
        got.iter().map(|s| s.name.clone()).collect::<Vec<_>>(),
        vec!["hermes"]
    );
    // 全都不匹配 → 空（不静默回退为全部，避免把无关账号塞进聚合）
    assert!(crate::pick_by_accounts(all, vec![], &["ghost".to_string()])
        .0
        .is_empty());
}

// ---------------------------------------------------------------------------
// 协议适配：路径 → 入站协议 → 上游协议适配
// ---------------------------------------------------------------------------

use crate::entry::{adapt, proto_of, Proto};
use o2a_config::{DispatchMode, OpenaiApi, UpstreamApi};

/// 按声明组装一个服务（api / upstream_api / client 三元组决定它“自己”能服务什么）。
fn declared(api: OpenaiApi, upstream: UpstreamApi, client: ClientKind) -> o2a_config::Service {
    let mut s = svc("svc-d", "dcl", "m1", false, vec!["m1"], vec![]);
    s.api = Some(api);
    s.upstream_api = upstream;
    s.client = client;
    s
}

#[test]
fn proto_of_paths_then_body_shape() {
    let empty = json!({});
    assert_eq!(proto_of("/v1/messages", &empty), Proto::Anthropic);
    assert_eq!(
        proto_of("/v1/messages/count_tokens", &empty),
        Proto::Anthropic
    );
    assert_eq!(proto_of("/anthropic/v1/messages", &empty), Proto::Anthropic);
    assert_eq!(proto_of("/v1/chat/completions", &empty), Proto::Chat);
    assert_eq!(proto_of("/v1/responses", &empty), Proto::Responses);
    // 无路径线索（自定义端点）→ 按请求体形状
    let responses = json!({"model": "m1", "input": "hi"});
    assert_eq!(proto_of("/custom", &responses), Proto::Responses);
    let anthropic = json!({"model": "m1", "max_tokens": 1, "system": "s",
        "messages": [{"role": "user", "content": [{"type": "text", "text": "hi"}]}]});
    assert_eq!(proto_of("/custom", &anthropic), Proto::Anthropic);
    let chat = json!({"model": "m1", "messages": [{"role": "user", "content": "hi"}]});
    assert_eq!(proto_of("/custom", &chat), Proto::Chat);
}

#[test]
fn adapt_declared_openai_chat_service_serves_all_three_protocols() {
    let s = declared(
        OpenaiApi::OpenaiCompletions,
        UpstreamApi::OpenaiCompletions,
        ClientKind::Openai,
    );
    let body = json!({"model": "m1"});
    // Anthropic 入站：Codex → Claude 转换（Anthropic → Chat 上游）
    let a = adapt(&s, "/v1/messages", &body, Proto::Anthropic).unwrap();
    assert_eq!(a.mode(), DispatchMode::Claude);
    assert_eq!(a.api, Some(OpenaiApi::AnthropicMessages));
    // Chat 入站：本来就是 Codex 透传 → 原样不改
    let c = adapt(&s, "/v1/chat/completions", &body, Proto::Chat).unwrap();
    assert_eq!(c.mode(), DispatchMode::Codex);
    assert_eq!(c.api, Some(OpenaiApi::OpenaiCompletions));
    assert!(c.mode_override.is_none(), "已匹配的协议不得被改写");
    // Responses 入站：必须把 api 改成 openai-responses 才会走 Responses→Chat 转换
    let r = adapt(&s, "/v1/responses", &body, Proto::Responses).unwrap();
    assert_eq!(r.mode(), DispatchMode::Codex);
    assert_eq!(r.api, Some(OpenaiApi::OpenaiResponses));
}

#[test]
fn adapt_declared_responses_and_native_anthropic_services() {
    let body = json!({"model": "m1"});
    // 上游 Responses 原生：Responses 入站原样；Anthropic / Chat 入站必须明确报错
    let r = declared(
        OpenaiApi::OpenaiResponses,
        UpstreamApi::OpenaiResponses,
        ClientKind::Auto,
    );
    let ok = adapt(&r, "/v1/responses", &body, Proto::Responses).unwrap();
    assert_eq!(ok.mode(), DispatchMode::Codex);
    assert!(ok.mode_override.is_none());
    let (status, msg) = adapt_err(&r, "/v1/messages", &body, Proto::Anthropic);
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(
        msg.contains("Responses") && msg.contains("/v1/responses"),
        "{msg}"
    );
    let (status, msg) = adapt_err(&r, "/v1/chat/completions", &body, Proto::Chat);
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(msg.contains("Chat→Responses"), "{msg}");

    // Anthropic 原生端点：Anthropic 入站 direct 透传（原样）；无 OpenAI 端点 → Chat/Responses 报错
    let mut n = svc(
        "svc-n",
        "native",
        "claude-x",
        false,
        vec!["claude-x"],
        vec![],
    );
    n.client = ClientKind::Anthropic;
    n.api = None;
    n.account.openai_url = String::new();
    n.account.anthropic_url = "http://127.0.0.1:1/v1/messages".to_string();
    let a = adapt(&n, "/v1/messages", &body, Proto::Anthropic).unwrap();
    assert_eq!(a.mode(), DispatchMode::Direct);
    assert!(a.mode_override.is_none());
    let (status, msg) = adapt_err(&n, "/v1/chat/completions", &body, Proto::Chat);
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(msg.contains("没有 OpenAI 端点"), "{msg}");
    let (status, _) = adapt_err(&n, "/v1/responses", &body, Proto::Responses);
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

#[test]
fn adapt_keeps_auto_services_on_their_existing_paths() {
    // client=auto + 未声明 api：今天就能同时接 Anthropic / OpenAI → 三种入站都不改写
    let mut a = svc("svc-auto", "auto", "m1", false, vec!["m1"], vec![]);
    a.client = ClientKind::Auto;
    let body = json!({"model": "m1"});
    for (path, proto) in [
        ("/v1/messages", Proto::Anthropic),
        ("/v1/chat/completions", Proto::Chat),
        ("/v1/responses", Proto::Responses),
    ] {
        let got = adapt(&a, path, &body, proto).unwrap();
        assert!(got.mode_override.is_none(), "{path} 不应被改写");
        assert_eq!(got.api, None, "{path} 不应被改写 api");
    }

    // client=anthropic + 未声明 api：服务自己只会走 Claude/Direct，
    // Anthropic 入站不改写；OpenAI 两条入站按上游能力补齐。
    let s = svc("svc-a1", "a1", "m1", false, vec!["m1"], vec![]);
    assert_eq!(s.client, ClientKind::Anthropic);
    let a = adapt(&s, "/v1/messages", &body, Proto::Anthropic).unwrap();
    assert!(a.mode_override.is_none(), "Anthropic 入站不应被改写");
    let c = adapt(&s, "/v1/chat/completions", &body, Proto::Chat).unwrap();
    assert_eq!(c.mode(), DispatchMode::Codex);
    assert_eq!(c.api, Some(OpenaiApi::OpenaiCompletions));
    let r = adapt(&s, "/v1/responses", &body, Proto::Responses).unwrap();
    assert_eq!(r.mode(), DispatchMode::Codex);
    assert_eq!(r.api, Some(OpenaiApi::OpenaiResponses));
}

fn adapt_err(
    svc: &o2a_config::Service,
    path: &str,
    body: &Value,
    proto: Proto,
) -> (StatusCode, String) {
    match adapt(svc, path, body, proto) {
        Ok(_) => panic!("expect adapt error for {path}"),
        Err(e) => (e.status, e.message),
    }
}

/// Claude Code 风格（Anthropic 入站）打到声明为 openai-completions 的服务：
/// 入口必须把它转成 Chat 上游调用，而不是把 Anthropic 体贴到 Chat 端点上。
#[tokio::test]
async fn e2e_anthropic_path_on_openai_chat_service_is_converted() {
    let mut s = svc(
        "svc-c1",
        "oc-go",
        "oc-main",
        false,
        vec!["deepseek-v4.1-flash"],
        vec![],
    );
    s.api = Some(OpenaiApi::OpenaiCompletions);
    s.client = ClientKind::Openai;
    let (port, caps) = spawn_entry(vec![s]).await;
    let payload = json!({
        "model": "deepseek-v4.1-flash",
        "max_tokens": 64,
        "stream": false,
        "messages": [{"role": "user", "content": [{"type": "text", "text": "hi"}]}],
    });
    let resp = post_entry(port, "/v1/messages", &payload, None).await;
    assert_eq!(resp.status(), StatusCode::OK);
    let up = {
        let cap = caps[0].lock().unwrap();
        assert_eq!(cap.len(), 1, "上游应收到一次请求");
        cap.last().unwrap().clone()
    };
    assert_eq!(up["model"], "deepseek-v4.1-flash");
    // Anthropic content-block → Chat 字符串（证明走了 convert_request 而不是整包透传）
    assert_eq!(up["messages"][0]["content"], "hi", "{up}");
    // Claude 模式回包是 Anthropic 形状
    let body: Value = resp.json().await.unwrap();
    assert_eq!(body["type"], "message", "{body}");
}

/// Codex 风格（Responses 入站）打到声明为 openai-completions 的服务：
/// 入口走 Responses→Chat 转换，并把回包翻回 Responses 形状。
#[tokio::test]
async fn e2e_responses_path_on_openai_chat_service_is_converted() {
    let mut s = svc(
        "svc-r1",
        "ds",
        "ds-main",
        false,
        vec!["deepseek-v4-flash"],
        vec![],
    );
    s.api = Some(OpenaiApi::OpenaiCompletions);
    s.client = ClientKind::Openai;
    let (port, caps) = spawn_entry(vec![s]).await;
    let payload = json!({"model": "deepseek-v4-flash", "input": "hi", "stream": false});
    let resp = post_entry(port, "/v1/responses", &payload, None).await;
    assert_eq!(resp.status(), StatusCode::OK);
    {
        let cap = caps[0].lock().unwrap();
        assert_eq!(cap.len(), 1);
        assert_eq!(cap.last().unwrap()["messages"][0]["content"], "hi");
    }
    let body: Value = resp.json().await.unwrap();
    assert_eq!(body["object"], "response", "{body}");
}

/// /v1/models 双形状：Anthropic 客户端拿 Anthropic 形状（Claude Code 的发现要求），
/// 其余客户端拿 OpenAI 形状。
#[tokio::test]
async fn e2e_models_dual_shape() {
    let (port, _caps) = spawn_entry(sample_services()).await;
    let base = format!("http://127.0.0.1:{port}/v1/models");
    // Anthropic 头 → Anthropic 形状
    let a: Value = reqwest::Client::new()
        .get(&base)
        .header("anthropic-version", "2023-06-01")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(a["has_more"], false, "{a}");
    assert_eq!(a["data"][0]["type"], "model", "{a}");
    assert!(a["data"][0]["display_name"].is_string(), "{a}");
    let ids: Vec<String> = a["data"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|m| m["id"].as_str().map(String::from))
        .collect();
    assert!(ids.contains(&"step".to_string()), "{ids:?}");
    // 无 Anthropic 头 → OpenAI 形状
    let o: Value = reqwest::Client::new()
        .get(&base)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(o["object"], "list", "{o}");
    assert!(o["data"][0].get("type").is_none(), "{o}");
}

/// POST /_reload：按磁盘上的最新 config.json 重建名字表（端口不变）。
#[tokio::test]
async fn hot_reload_rebuilds_name_table_from_disk() {
    let dir = tempfile::tempdir().unwrap();
    let cfg_path = dir.path().join("config.json");
    let write = |names: &[&str]| {
        let services: Vec<Value> = names
            .iter()
            .map(|n| {
                json!({
                    "id": format!("svc-{n}"),
                    "comment": n,
                    "account": "acc-1",
                    "api": "openai-completions",
                    "model": format!("{n}-main"),
                    "listen_address": 11500,
                })
            })
            .collect();
        let cfg = json!({
            "auth_token": "tk",
            "accounts": [{
                "id": "acc-1", "name": "acc",
                "openai_url": "http://127.0.0.1:1/v1/chat/completions",
                "api_key": "k",
            }],
            "services": services,
        });
        std::fs::write(&cfg_path, cfg.to_string()).unwrap();
    };
    write(&["alpha"]);
    let engine = crate::state::EngineState::new(cfg_path.clone(), None).unwrap();
    let services = crate::select_services(o2a_config::load_config_at(&cfg_path), None);
    assert_eq!(services.len(), 1, "夹具账号必须可服务（api_key 非空）");
    let states = services
        .into_iter()
        .map(|s| Arc::new(ServiceState::new(s, None)))
        .collect();
    let es = Arc::new(EntryState::build(states, &Default::default()));
    let app = crate::entry::EntryApp::new(
        es,
        Arc::new(engine),
        vec![],
        0,
        (o2a_config::ENTRY_SERVICE_ID.to_string(), "聚合".to_string()),
    );
    assert!(app.state().candidates.contains(&"alpha".to_string()));

    write(&["alpha", "beta"]);
    assert_eq!(
        app.reload().await.unwrap(),
        3,
        "热重载装载 alpha/beta + 钉选账号的账号直达服务"
    );
    let st = app.state();
    assert!(
        st.candidates.contains(&"beta".to_string()),
        "{:?}",
        st.candidates
    );
    // 旧表被替换：alpha/beta 两个服务 + 账号直达（两服务都是钉选，账号无非钉选服务）
    assert_eq!(st.states.len(), 3);
}

// ---------------------------------------------------------------------------
// 聚合单位 = 账号（审计 B1/B2/S2 回归）
// ---------------------------------------------------------------------------

/// 同账号两服务暴露同名模型 → 账号内归并，裸名唯一，路由到第一个提供该名字的服务。
#[test]
fn same_account_duplicate_models_merge_to_first_holder() {
    let es = entry_state(vec![
        acct(
            svc("svc-a1", "one", "m-shared", false, vec!["m-shared"], vec![]),
            "acc-1",
            "aliyun",
        ),
        acct(
            svc("svc-a2", "two", "m-shared", false, vec!["m-shared"], vec![]),
            "acc-1",
            "aliyun",
        ),
        acct(
            svc("svc-b", "other", "m-x", false, vec!["m-x"], vec![]),
            "acc-2",
            "wb",
        ),
    ]);
    let (i, ext) = resolve_ok(&es, "m-shared");
    assert_eq!(i, 0, "同账号重名不算歧义，路由到第一个提供该名字的服务");
    assert_eq!(ext.as_deref(), Some("m-shared"));
    // 唯一裸名在候选里只出现一次，不再展开命名空间
    assert_eq!(es.candidates.iter().filter(|c| *c == "m-shared").count(), 1);
}

/// 账号内独占名（只有第二个服务提供）→ 裸名与账号前缀都路由到那个服务（审计 B2）。
#[test]
fn same_account_exclusive_name_routes_to_holder() {
    let es = entry_state(vec![
        acct(
            svc("svc-a1", "one", "m-a", false, vec!["m-a"], vec![]),
            "acc-1",
            "aliyun",
        ),
        acct(
            svc("svc-a2", "two", "m-b", false, vec!["m-b"], vec![]),
            "acc-1",
            "aliyun",
        ),
    ]);
    let (i, ext) = resolve_ok(&es, "m-b");
    assert_eq!(i, 1, "独占名不能被送进没有它的首选服务");
    assert_eq!(ext.as_deref(), Some("m-b"));
    let (i, ext) = resolve_ok(&es, "aliyun/m-b");
    assert_eq!(i, 1);
    assert_eq!(ext.as_deref(), Some("m-b"));
}

/// 跨账号同名 → 400 歧义 + 账号/模型 候选，且每个候选都能解析（审计 B1）。
#[test]
fn cross_account_duplicates_use_account_candidates_that_resolve() {
    let es = entry_state(vec![
        acct(
            svc("svc-a1", "one", "m", false, vec!["m"], vec![]),
            "acc-1",
            "aliyun",
        ),
        acct(
            svc("svc-a2", "two", "m", false, vec!["m"], vec![]),
            "acc-2",
            "wb",
        ),
    ]);
    let (status, msg) = resolve_err(&es, "m");
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(msg.contains("2 accounts"), "{msg}");
    assert!(msg.contains("aliyun/m"), "{msg}");
    assert!(msg.contains("wb/m"), "{msg}");
    // 候选可解析：账号前缀命中各自的持有服务
    let (i, ext) = resolve_ok(&es, "aliyun/m");
    assert_eq!(i, 0);
    assert_eq!(ext.as_deref(), Some("m"));
    let (i, _) = resolve_ok(&es, "wb/m");
    assert_eq!(i, 1);
}

/// 账号名 == 服务名（现网 aliyun 即是）：服务前缀校验失败回退账号前缀，候选不落空（审计 B1）。
#[test]
fn account_name_equal_service_name_falls_back_to_account_prefix() {
    let es = entry_state(vec![
        // 钉选服务 aliyun（只发布服务名）与账号同名
        acct(
            svc("svc-a", "aliyun", "qwen3.8-flash", true, vec![], vec![]),
            "acc-1",
            "aliyun",
        ),
        acct(
            svc(
                "svc-b",
                "direct",
                "m",
                false,
                vec!["m", "deepseek-v4.1-flash"],
                vec![],
            ),
            "acc-1",
            "aliyun",
        ),
        acct(
            svc("svc-c", "wb", "m", false, vec!["m"], vec![]),
            "acc-2",
            "wb",
        ),
    ]);
    // 服务前缀 "aliyun/"（钉选）只接受主模型 → 校验失败回退账号前缀
    let (i, ext) = resolve_ok(&es, "aliyun/deepseek-v4.1-flash");
    assert_eq!(i, 1);
    assert_eq!(ext.as_deref(), Some("deepseek-v4.1-flash"));
}

/// 账号前缀 rest 不在该账号集合 → 400 + 候选（审计 S2，不落回裸名路由到别的账号）。
#[test]
fn account_prefix_rest_not_in_set_rejected() {
    let es = entry_state(vec![
        acct(
            svc("svc-a1", "one", "m-a", false, vec!["m-a"], vec![]),
            "acc-1",
            "aliyun",
        ),
        acct(
            svc("svc-b", "other", "m-b", false, vec!["m-b"], vec![]),
            "acc-2",
            "wb",
        ),
    ]);
    let (status, msg) = resolve_err(&es, "wb/m-a");
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(msg.contains("not offered by account 'wb'"), "{msg}");
    assert!(msg.contains("closest candidates"), "{msg}");
}

/// providers 指定账号（id / 显示名）收窄；旧服务值折算账号（兼容）；未匹配忽略（审计 S3）。
#[test]
fn provider_designation_by_account_and_legacy_service_value() {
    let cross_dup = || {
        vec![
            acct(
                svc("svc-a1", "one", "m", false, vec!["m"], vec![]),
                "acc-1",
                "aliyun",
            ),
            acct(
                svc("svc-a2", "two", "m", false, vec!["m"], vec![]),
                "acc-2",
                "wb",
            ),
        ]
    };
    // 账号显示名
    let es = entry_state_with(cross_dup(), &[("m".to_string(), "wb".to_string())], "");
    let (i, _) = resolve_ok(&es, "m");
    assert_eq!(i, 1);
    // 账号 id
    let es = entry_state_with(cross_dup(), &[("m".to_string(), "acc-1".to_string())], "");
    let (i, _) = resolve_ok(&es, "m");
    assert_eq!(i, 0);
    // 前一个账号的显示名不能抢走后一个账号的稳定 id。
    let mut overlap = cross_dup();
    overlap[0].account.name = "acc-2".into();
    let es = entry_state_with(overlap, &[("m".into(), "acc-2".into())], "");
    assert_eq!(resolve_ok(&es, "m").0, 1);
    // 旧格式：服务 id 折算其所属账号
    let es = entry_state_with(cross_dup(), &[("m".to_string(), "svc-a2".to_string())], "");
    let (i, _) = resolve_ok(&es, "m");
    assert_eq!(i, 1);
    // 未匹配 → 忽略，保持歧义
    let es = entry_state_with(cross_dup(), &[("m".to_string(), "ghost".to_string())], "");
    let (status, _) = resolve_err(&es, "m");
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

// ---------------------------------------------------------------------------
// 聚合模型白名单与主模型（entry.models / entry.model / entry.override_model）
// ---------------------------------------------------------------------------

fn cfg_models(models: &[&str]) -> EntrySettings {
    EntrySettings {
        models: models.iter().map(|m| m.to_string()).collect(),
        ..Default::default()
    }
}

/// 白名单非空 = 对外名集合只剩它，且按配置顺序输出（= /v1/models 展示顺序）。
#[test]
fn whitelist_narrows_candidates_in_config_order() {
    let es = entry_state_cfg(
        sample_services(),
        cfg_models(&["claude-sonnet-4", "qwen3.8-flash"]),
    );
    assert_eq!(
        es.candidates,
        vec!["claude-sonnet-4".to_string(), "qwen3.8-flash".to_string()]
    );
    resolve_ok(&es, "qwen3.8-flash");
    let (status, msg) = resolve_err(&es, "oc-main");
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(msg.contains("entry whitelist"), "{msg}");
}

/// entry.models 是入口层的权威声明：能解析的条目按配置顺序列出（不要求服务已发布），
/// 没发布的名字按账号归属兜底；多账号都能兜底时要求改用 账号名/模型名 声明。
///
/// 修正点：`ghost-model` 这种「裸名 + 多账号可兜底」的条目在名字解析阶段必然 400，
/// 按 `/v1/models` 只列能调通名字的原则剔除（旧断言把「列一个调不通的名字」固化了）。
#[test]
fn whitelist_advertises_entries_verbatim_and_routes_by_account() {
    let es = entry_state_cfg(
        sample_services(),
        cfg_models(&["ghost-model", "wb/other-model", "qwen3.8-flash"]),
    );
    assert_eq!(
        es.candidates,
        vec!["wb/other-model".to_string(), "qwen3.8-flash".to_string()],
        "能解析的条目按配置顺序列出；不可解析的裸名条目被剔除"
    );
    assert!(
        !es.candidates.contains(&"ghost-model".to_string()),
        "调不通的名字不得出现在 /v1/models：{:?}",
        es.candidates
    );
    // 两个账号都有非钉选服务 → 裸名归属有歧义，不猜；错误给配置侧指引
    let (status, msg) = resolve_err(&es, "ghost-model");
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(msg.contains("not published by any service"), "{msg}");
    assert!(msg.contains("oc-go/ghost-model"), "{msg}");
    assert!(msg.contains("entry.models"), "{msg}");
    // 按账号前缀声明就能落到该账号的兜底服务
    let (i, ext) = resolve_ok(&es, "wb/other-model");
    assert_eq!((i, ext), (1, Some("other-model".to_string())));
    assert!(is_passthrough(&es, "wb/other-model"));
}

/// 只有一个账号能兜底时，裸名条目直接按账号归属落到该账号第一个非钉选服务
/// （钉选服务会忽略客户端模型名，不能拿来透传）。
#[test]
fn whitelist_bare_name_falls_back_to_the_single_account() {
    let one = || {
        vec![
            acct(
                svc("svc-a1", "one", "m-one", true, vec![], vec![]),
                "acc-1",
                "solo",
            ),
            acct(
                svc("svc-a2", "two", "m-two", false, vec!["m-two"], vec![]),
                "acc-1",
                "solo",
            ),
        ]
    };
    let es = entry_state_cfg(one(), cfg_models(&["brand-new"]));
    let (i, ext) = resolve_ok(&es, "brand-new");
    assert_eq!((i, ext), (1, Some("brand-new".to_string())));
    assert!(is_passthrough(&es, "brand-new"));
}

/// 白名单未启用（entry.models 留空）= 行为一字不变：没有服务发布的名字仍然 400。
#[test]
fn empty_whitelist_keeps_unpublished_names_rejected() {
    let es = entry_state(sample_services());
    let (status, msg) = resolve_err(&es, "ghost-model");
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(msg.contains("unknown model"), "{msg}");
}

/// 主模型恒放行（对齐服务层 apply_model_policy）：不必重复写进 entry.models。
#[test]
fn primary_model_is_always_allowed() {
    let cfg = EntrySettings {
        models: vec!["qwen3.8-flash".to_string()],
        model: "oc-main".to_string(),
        ..Default::default()
    };
    let es = entry_state_cfg(sample_services(), cfg);
    assert!(
        es.candidates.contains(&"oc-main".to_string()),
        "{:?}",
        es.candidates
    );
    resolve_ok(&es, "oc-main");
}

/// 白名单按**目标**判定：同一目标的裸名与服务/账号前缀写法一起放行。
#[test]
fn whitelist_gates_the_target_not_the_spelling() {
    let es = entry_state_cfg(sample_services(), cfg_models(&["claude-sonnet-4"]));
    let (i, ext) = resolve_ok(&es, "claude-sonnet-4");
    assert_eq!((i, ext), (1, Some("claude-sonnet-4".to_string())));
    resolve_ok(&es, "wb/claude-sonnet-4");
}

/// 跨账号重名：勾了某个账号的前缀形式，另一账号的同名模型仍被拒。
#[test]
fn whitelist_selects_one_owner_of_an_ambiguous_name() {
    let es = entry_state_cfg(sample_services(), cfg_models(&["wb/deepseek-v4.1-flash"]));
    resolve_ok(&es, "wb/deepseek-v4.1-flash");
    let (_, msg) = resolve_err(&es, "oc-go/deepseek-v4.1-flash");
    assert!(msg.contains("entry whitelist"), "{msg}");
}

/// 钉选服务的白名单条目 = 服务显示名（历史写法：服务 id 也认）。
#[test]
fn whitelist_entry_for_a_pinned_service_is_its_display_name() {
    let es = entry_state_cfg(sample_services(), cfg_models(&["step"]));
    let (i, ext) = resolve_ok(&es, "step");
    assert_eq!((i, ext), (2, None::<String>));
    let (_, msg) = resolve_err(&es, "qwen3.8-flash");
    assert!(msg.contains("entry whitelist"), "{msg}");
    // 服务 id 同样放行（白名单条目为服务名或服务 id）
    let es = entry_state_cfg(sample_services(), cfg_models(&["svc-c"]));
    let (i, ext) = resolve_ok(&es, "svc-c");
    assert_eq!((i, ext), (2, None::<String>));
    resolve_ok(&es, "step");
}

/// 条目写 `账号名/模型名`（该名字只有这一个账号提供）：带前缀与**裸名**调用算同一条目。
#[test]
fn whitelist_account_prefixed_entry_allows_bare_call_of_same_target() {
    let es = entry_state_cfg(sample_services(), cfg_models(&["wb/claude-sonnet-4"]));
    let (i, ext) = resolve_ok(&es, "wb/claude-sonnet-4");
    assert_eq!((i, ext), (1, Some("claude-sonnet-4".to_string())));
    // 裸名调用解析目标同为账号 wb → 放行（旧实现只认原始串，这里会 400）
    let (i, ext) = resolve_ok(&es, "claude-sonnet-4");
    assert_eq!((i, ext), (1, Some("claude-sonnet-4".to_string())));
    // 同一目标的条目只列一次，且能解析
    assert_eq!(
        es.candidates,
        vec!["wb/claude-sonnet-4".to_string()],
        "标题写法的白名单条目按原样列出"
    );
    // 条目用的是账号 id 也认
    let es = entry_state_cfg(
        sample_services(),
        cfg_models(&["acc-svc-b/claude-sonnet-4"]),
    );
    resolve_ok(&es, "acc-svc-b/claude-sonnet-4");
    resolve_ok(&es, "claude-sonnet-4");
}

/// 条目写 `账号名/未发布模型名`：带前缀条目已经把提供方定下来了，
/// 所以裸名调用也按该账号兜底（不再因为「裸名 + 多账号可兜底」报歧义）。
#[test]
fn whitelist_prefixed_entry_for_unpublished_name_owns_the_bare_name() {
    let es = entry_state_cfg(sample_services(), cfg_models(&["wb/brand-new"]));
    let (i, ext) = resolve_ok(&es, "wb/brand-new");
    assert_eq!((i, ext), (1, Some("brand-new".to_string())));
    assert!(is_passthrough(&es, "wb/brand-new"));
    let (i, ext) = resolve_ok(&es, "brand-new");
    assert_eq!((i, ext), (1, Some("brand-new".to_string())));
    assert!(is_passthrough(&es, "brand-new"));
}

/// 条目写「本身含 `/` 的完整对外名」（上游按全名发布，如 ZHIPU/GLM-5.3-Flash）：
/// 前缀认不出账号/服务时按裸名放行，直接调到发布它的账号；/v1/models 原样列出。
#[test]
fn whitelist_slashed_external_name_entry_resolves_to_publisher() {
    let services = vec![svc(
        "svc-a",
        "direct",
        "direct-main",
        false,
        vec!["qwen3.8-flash", "ZHIPU/GLM-5.3-Flash"],
        vec![],
    )];
    let es = entry_state_cfg(
        services,
        cfg_models(&["qwen3.8-flash", "ZHIPU/GLM-5.3-Flash"]),
    );
    assert_eq!(
        es.candidates,
        vec![
            "qwen3.8-flash".to_string(),
            "ZHIPU/GLM-5.3-Flash".to_string()
        ],
        "含 / 的全名条目不再被当作不可解析剔除"
    );
    let (i, ext) = resolve_ok(&es, "ZHIPU/GLM-5.3-Flash");
    assert_eq!((i, ext), (0, Some("ZHIPU/GLM-5.3-Flash".to_string())));

    // 前缀与全名都认不出的条目依旧拒绝（不误放行任意串）
    let es = entry_state_cfg(sample_services(), cfg_models(&["NOBODY/GLM-5.3-Flash"]));
    let (status, msg) = resolve_err(&es, "NOBODY/GLM-5.3-Flash");
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(msg.contains("unknown model"), "{msg}");
}

/// 条目写 `服务名/模型名`：放行该服务承载的那个目标（含裸名调用）。
#[test]
fn whitelist_service_prefixed_entry_allows_the_carried_target() {
    let es = entry_state_cfg(sample_services(), cfg_models(&["oc-go/qwen3.8-flash"]));
    let (i, ext) = resolve_ok(&es, "oc-go/qwen3.8-flash");
    assert_eq!((i, ext), (0, Some("qwen3.8-flash".to_string())));
    let (i, ext) = resolve_ok(&es, "qwen3.8-flash");
    assert_eq!((i, ext), (0, Some("qwen3.8-flash".to_string())));
    // 别的账号的模型仍被拒
    let (_, msg) = resolve_err(&es, "wb/claude-sonnet-4");
    assert!(msg.contains("entry whitelist"), "{msg}");
}

/// 条目与请求归一成 `(账号, 对外名)` 比较，不再有「原始串相等」这条子句：
/// `aliyun/m` 的前缀同时是某账号显示名与**另一账号的服务名**时，条目按账号归一
/// （entry.models 的主用法）；请求 `aliyun/m` 被服务前缀优先解析到那个服务 ——
/// 两者目标不同，必须拒绝，不得因为请求串恰好等于条目而放行别账号。
#[test]
fn whitelist_entry_does_not_leak_to_other_account_by_raw_string() {
    let es = entry_state_cfg(
        vec![
            // 账号 aliyun 的模型 m
            acct(
                svc("svc-a1", "one", "a-main", false, vec!["m"], vec![]),
                "acc-a",
                "aliyun",
            ),
            // 账号 wb 有个**服务**也叫 aliyun，同样发布 m
            acct(
                svc("svc-b", "aliyun", "b-main", false, vec!["m"], vec![]),
                "acc-b",
                "wb",
            ),
        ],
        cfg_models(&["aliyun/m"]),
    );
    let (status, msg) = resolve_err(&es, "aliyun/m");
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(msg.contains("entry whitelist"), "{msg}");
    // 该条目调不通（请求永远走服务前缀 → wb）→ 从 /v1/models 剔除并 warn
    assert!(
        !es.candidates.contains(&"aliyun/m".to_string()),
        "{:?}",
        es.candidates
    );
}

/// 核心不变式：`/v1/models` 返回的每个名字，名字解析都不返回 400。
#[test]
fn every_advertised_name_resolves() {
    let cases: Vec<(&str, EntryState)> = vec![
        ("默认全集", entry_state(sample_services())),
        (
            "白名单（含不可解析条目）",
            entry_state_cfg(
                sample_services(),
                cfg_models(&[
                    "claude-sonnet-4",
                    "qwen3.8-flash",
                    "ghost-model",
                    "step",
                    "oc-go",
                ]),
            ),
        ),
        (
            "providers 收窄",
            entry_state_with(
                sample_services(),
                &[("deepseek-v4.1-flash".to_string(), "svc-a".to_string())],
                "",
            ),
        ),
        (
            "重复服务名",
            entry_state(vec![
                svc("svc-a", "dup", "m1", true, vec![], vec![]),
                svc("svc-b", "dup", "m2", true, vec![], vec![]),
            ]),
        ),
    ];
    for (label, es) in cases {
        for c in &es.candidates {
            assert!(
                crate::entry::resolve(&es, c).is_ok(),
                "{label}: 候选 '{c}' 解析失败（/v1/models 不得挂调不通的名字）"
            );
        }
    }
    // 重复服务名不能唯一定位 → 不列入
    let dup = entry_state(vec![
        svc("svc-a", "dup", "m1", true, vec![], vec![]),
        svc("svc-b", "dup", "m2", true, vec![], vec![]),
    ]);
    assert!(
        !dup.candidates.contains(&"dup".to_string()),
        "{:?}",
        dup.candidates
    );
}

/// entry.models 为空时，主模型也要出现在 /v1/models 并能解析
/// （未发布的按账号归属兜底到该账号的转发服务）。
#[test]
fn primary_model_listed_and_resolvable_without_whitelist() {
    let one = vec![acct(
        svc("svc-a", "one", "m-a", false, vec!["m-a"], vec![]),
        "acc-1",
        "solo",
    )];
    let cfg = EntrySettings {
        model: "brand-new-main".to_string(),
        ..Default::default()
    };
    let es = entry_state_cfg(one, cfg);
    assert!(
        es.candidates.contains(&"brand-new-main".to_string()),
        "{:?}",
        es.candidates
    );
    let (i, ext) = resolve_ok(&es, "brand-new-main");
    assert_eq!((i, ext), (0, Some("brand-new-main".to_string())));
    assert!(is_passthrough(&es, "brand-new-main"));
}

/// 多账号可兜底 + override_model=true：主模型裸名解析不了 → 错误只给配置侧指引
/// （客户端模型名被忽略，改请求没用），/v1/models 不挂调不通的裸名，改列账号前缀写法。
#[test]
fn ambiguous_primary_model_guides_config_in_override_mode() {
    let cfg = EntrySettings {
        model: "brand-new".to_string(),
        override_model: true,
        ..Default::default()
    };
    let es = entry_state_cfg(sample_services(), cfg);
    let (status, msg) = resolve_err(&es, "brand-new");
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(msg.contains("entry.override_model=true"), "{msg}");
    assert!(msg.contains("entry.models"), "{msg}");
    assert!(msg.contains("oc-go/brand-new"), "{msg}");
    assert!(
        !es.candidates.contains(&"brand-new".to_string()),
        "{:?}",
        es.candidates
    );
    assert!(
        es.candidates.contains(&"oc-go/brand-new".to_string()),
        "主模型要以可解析的账号前缀形式出现：{:?}",
        es.candidates
    );
    assert!(
        es.candidates.contains(&"wb/brand-new".to_string()),
        "{:?}",
        es.candidates
    );
}

/// override_model=true 且 entry.models 指定了提供方：主模型按该条目路由，
/// 客户端发什么都不影响（不再出现「配置看起来正常但每个请求 400」）。
#[tokio::test]
async fn e2e_override_model_uses_declared_provider_for_unpublished_primary() {
    let cfg = EntrySettings {
        model: "brand-new".to_string(),
        override_model: true,
        models: vec!["wb/brand-new".to_string()],
        ..Default::default()
    };
    let (port, caps) = spawn_entry_cfg(sample_services(), cfg).await;
    let resp = post_entry(port, "/v1/messages", &anthropic_post("whatever"), None).await;
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(last_model(&caps[1]), "brand-new");
    assert!(caps[0].lock().unwrap().is_empty(), "oc-go 不应收到请求");
}

/// 多 token 集合：任一命中即放行，都不命中 401；长度不同的 token 不 panic。
#[test]
fn token_set_allows_any_match_and_is_length_safe() {
    let mut services = sample_services();
    services[0].auth_token = "tk-alpha".to_string();
    services[1].auth_token = "tk-beta".to_string();
    let es = entry_state(services);
    assert_eq!(es.token_set.len(), 2);
    assert!(crate::entry::token_matches(&es.token_set, "tk-alpha"));
    assert!(crate::entry::token_matches(&es.token_set, "tk-beta"));
    assert!(!crate::entry::token_matches(&es.token_set, "tk-gamma"));
    // 长度不同（含空串）不 panic，直接不匹配
    assert!(!crate::entry::token_matches(&es.token_set, ""));
    assert!(!crate::entry::token_matches(&es.token_set, "x"));
    assert!(!crate::entry::token_matches(
        &es.token_set,
        "tk-alpha-longer"
    ));
}

/// 多 token 集合的入口级鉴权：任意服务 token 都能过，陌生 token 401。
#[tokio::test]
async fn e2e_any_service_token_is_accepted() {
    let mut services = sample_services();
    services[0].auth_token = "tk-a".to_string();
    services[1].auth_token = "tk-b".to_string();
    // svc-c 未配置 token；集合非空时仍要求命中集合里的任一 token
    let (port, _caps) = spawn_entry(services).await;
    for tk in ["tk-a", "tk-b"] {
        let resp = post_entry(port, "/v1/messages", &anthropic_post("step"), Some(tk)).await;
        assert_eq!(resp.status(), StatusCode::OK, "token {tk} 应放行");
    }
    let resp = post_entry(port, "/v1/messages", &anthropic_post("step"), Some("tk-c")).await;
    assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
    let resp = post_entry(port, "/v1/messages", &anthropic_post("step"), None).await;
    assert_eq!(resp.status(), StatusCode::UNAUTHORIZED, "缺凭证也要 401");
}

/// 明确不支持的上游端点：404 + JSON 错误体，且**不转发**到任何上游。
#[tokio::test]
async fn e2e_unsupported_endpoint_is_404_without_forwarding() {
    let (port, caps) = spawn_entry_cfg(sample_services(), cfg_models(&["qwen3.8-flash"])).await;
    for path in [
        "/v1/embeddings",
        "/v1/audio/not-a-real-endpoint",
        "/v1/files",
        "/v1/batches",
        "/v1/moderations",
    ] {
        let resp = post_entry(port, path, &anthropic_post("qwen3.8-flash"), None).await;
        assert_eq!(resp.status(), StatusCode::NOT_FOUND, "{path}");
        let body: Value = resp.json().await.unwrap();
        let msg = body
            .pointer("/error/message")
            .and_then(Value::as_str)
            .unwrap_or("");
        assert!(msg.contains("not supported"), "{path}: {body}");
    }
    for c in &caps {
        assert!(c.lock().unwrap().is_empty(), "不支持的端点不得转发到上游");
    }
}

#[tokio::test]
async fn e2e_images_generations_routes_to_image_service() {
    let mut img = svc("svc-img", "img", "img-model", false, vec![], vec![]);
    img.api = Some(OpenaiApi::OpenaiImages);
    let (port, caps) = spawn_entry(vec![img]).await;
    let resp = post_entry(
        port,
        "/v1/images/generations",
        &json!({
            "model": "img-model",
            "prompt": "a cat",
            "n": 1,
            "size": "1024x1024"
        }),
        None,
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    let body: Value = resp.json().await.unwrap();
    assert_eq!(body["data"][0]["url"], "http://img.local/x.png");
    let cap = caps[0].lock().unwrap();
    let req = cap.last().expect("图片服务应收到转发请求");
    assert_eq!(req["model"], "img-model");
    assert_eq!(req["prompt"], "a cat");
    assert_eq!(req["n"], 1);
    assert_eq!(req["size"], "1024x1024");
}

#[tokio::test]
async fn e2e_images_generations_routes_when_selected_in_entry_whitelist() {
    let mut img = svc("svc-img", "img", "qwen-image-3.0", false, vec![], vec![]);
    img.api = Some(OpenaiApi::OpenaiImages);
    let (port, caps) = spawn_entry_cfg(vec![img], cfg_models(&["qwen-image-3.0"])).await;

    let list: Value = reqwest::Client::new()
        .get(format!("http://127.0.0.1:{port}/v1/models"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let ids: Vec<&str> = list["data"]
        .as_array()
        .unwrap()
        .iter()
        .map(|d| d["id"].as_str().unwrap_or(""))
        .collect();
    assert_eq!(
        ids,
        vec!["qwen-image-3.0"],
        "聚合白名单勾选的图片模型应出现在 /v1/models"
    );

    let resp = post_entry(
        port,
        "/v1/images/generations",
        &json!({"model": "qwen-image-3.0", "prompt": "a cat"}),
        None,
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(last_model(&caps[0]), "qwen-image-3.0");
}

#[tokio::test]
async fn e2e_image_service_rejects_chat_path() {
    let mut img = svc("svc-img", "img", "img-model", false, vec![], vec![]);
    img.api = Some(OpenaiApi::OpenaiImages);
    let (port, caps) = spawn_entry(vec![img]).await;
    let resp = post_entry(
        port,
        "/v1/chat/completions",
        &json!({"model": "img-model", "messages": [{"role": "user", "content": "hi"}]}),
        None,
    )
    .await;
    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
    assert!(caps[0].lock().unwrap().is_empty());
}

#[tokio::test]
async fn e2e_images_generations_rejected_for_non_image_service() {
    let (port, caps) = spawn_entry(sample_services()).await;
    let resp = post_entry(
        port,
        "/v1/images/generations",
        &json!({"model": "oc-go/deepseek-v4.1-flash", "prompt": "a cat"}),
        None,
    )
    .await;
    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
    let body: Value = resp.json().await.unwrap();
    let msg = body
        .pointer("/error/message")
        .and_then(Value::as_str)
        .unwrap_or("");
    assert!(msg.contains("openai-images"), "{body}");
    for c in &caps {
        assert!(c.lock().unwrap().is_empty(), "非图片服务不得收到图片请求");
    }
}

#[tokio::test]
async fn e2e_images_edits_is_rejected_without_forwarding() {
    let mut img = svc("svc-img", "img", "img-model", false, vec![], vec![]);
    img.api = Some(OpenaiApi::OpenaiImages);
    let (port, caps) = spawn_entry(vec![img]).await;
    let resp = post_entry(
        port,
        "/v1/images/edits",
        &json!({"model": "img-model", "prompt": "x"}),
        None,
    )
    .await;
    assert_eq!(resp.status(), StatusCode::NOT_FOUND);
    let body: Value = resp.json().await.unwrap();
    let msg = body
        .pointer("/error/message")
        .and_then(Value::as_str)
        .unwrap_or("");
    assert!(msg.contains("/v1/images/generations"), "{body}");
    assert!(caps[0].lock().unwrap().is_empty());
}

#[tokio::test]
async fn e2e_images_generations_dashscope_native_conversion() {
    let (base, captured) = spawn_capture_upstream(json!({
        "output": {
            "choices": [{
                "finish_reason": "stop",
                "message": {
                    "role": "assistant",
                    "content": [{"image": "https://img.local/a.png"}]
                }
            }]
        },
        "usage": {"output_image_count": 1},
        "request_id": "req-1"
    }))
    .await;
    let mut img = svc("svc-img", "img", "qwen-image-3.0", false, vec![], vec![]);
    img.api = Some(OpenaiApi::OpenaiImages);
    img.upstream_api = UpstreamApi::DashscopeImages;
    img.account.image_url = format!("{base}/api/v1/services/aigc/multimodal-generation/generation");
    let (port, _caps) = spawn_entry(vec![img]).await;
    let resp = post_entry(
        port,
        "/v1/images/generations",
        &json!({
            "model": "qwen-image-3.0",
            "prompt": "a cat",
            "image": "https://input.local/cat.png",
            "size": "1024x1024",
            "prompt_extend": true,
            "n": 2
        }),
        None,
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    let body: Value = resp.json().await.unwrap();
    assert_eq!(body["data"][0]["url"], "https://img.local/a.png");
    let cap = captured.lock().unwrap();
    let req = cap.last().expect("DashScope 应收到原生请求");
    assert_eq!(req["model"], "qwen-image-3.0");
    let content = req["input"]["messages"][0]["content"].as_array().unwrap();
    assert_eq!(content.len(), 2);
    assert_eq!(content[0]["image"], "https://input.local/cat.png");
    assert_eq!(content[1]["text"], "a cat");
    assert_eq!(req["parameters"]["size"], "1024*1024");
    assert_eq!(req["parameters"]["prompt_extend"], true);
    assert_eq!(req["parameters"]["n"], 2);
}

/// 其它未知路径保持兼容：仍按请求体形状判定并转发（只是多一条 warn）。
#[tokio::test]
async fn e2e_unknown_custom_path_keeps_body_shape_compat() {
    let (port, caps) = spawn_entry_cfg(sample_services(), cfg_models(&["qwen3.8-flash"])).await;
    let resp = post_entry(port, "/custom", &anthropic_post("qwen3.8-flash"), None).await;
    assert_eq!(resp.status(), StatusCode::OK, "自定义端点不应被 404 拦掉");
    assert_eq!(last_model(&caps[0]), "qwen3.8-flash");
}

#[tokio::test]
async fn e2e_models_listing_follows_the_whitelist() {
    let (port, _) = spawn_entry_cfg(
        sample_services(),
        cfg_models(&["claude-sonnet-4", "qwen3.8-flash", "ghost-model"]),
    )
    .await;
    let resp = reqwest::Client::new()
        .get(format!("http://127.0.0.1:{port}/v1/models"))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let body: Value = resp.json().await.unwrap();
    let ids: Vec<&str> = body["data"]
        .as_array()
        .unwrap()
        .iter()
        .map(|d| d["id"].as_str().unwrap_or(""))
        .collect();
    assert_eq!(
        ids,
        vec!["claude-sonnet-4", "qwen3.8-flash"],
        "能解析的条目按配置顺序列出；裸名 + 多账号可兜底的 ghost-model 被剔除"
    );
}

/// HTTP 层不变式：/v1/models 返回的每个名字都能真正调用（不返回 400）。
#[tokio::test]
async fn e2e_every_advertised_model_can_be_called() {
    let (port, _) = spawn_entry_cfg(
        sample_services(),
        cfg_models(&[
            "claude-sonnet-4",
            "qwen3.8-flash",
            "ghost-model",
            "step",
            "oc-go",
        ]),
    )
    .await;
    let body: Value = reqwest::Client::new()
        .get(format!("http://127.0.0.1:{port}/v1/models"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let ids: Vec<String> = body["data"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|d| d["id"].as_str().map(String::from))
        .collect();
    assert!(!ids.is_empty(), "{body}");
    for id in &ids {
        let resp = post_entry(port, "/v1/messages", &anthropic_post(id), None).await;
        assert_ne!(
            resp.status(),
            StatusCode::BAD_REQUEST,
            "列出的 '{id}' 必须能调用"
        );
    }
}

/// 白名单声明的名字不在任何服务白名单里：按账号归属透传，并跳过服务层白名单
/// （不跳过会被服务自己的 clamp 静默改成主模型）。
#[tokio::test]
async fn e2e_whitelist_only_name_bypasses_service_whitelist() {
    let (port, caps) =
        spawn_entry_cfg(sample_services(), cfg_models(&["oc-go/brand-new-model"])).await;
    let resp = post_entry(
        port,
        "/v1/messages",
        &anthropic_post("oc-go/brand-new-model"),
        None,
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK, "白名单声明的名字应能透传");
    assert_eq!(last_model(&caps[0]), "brand-new-model");
}

/// 兜底转发副本跳过服务层模型策略：置 `Passthrough`（服务层该分支不做任何改写）
/// 并清掉服务级 `models`；别名映射保持不动（兜底名不可能命中别名键）。
#[test]
fn passthrough_copy_skips_service_model_policy() {
    let mut s = svc(
        "svc-a",
        "oc-go",
        "oc-main",
        false,
        vec!["svc-model"],
        vec![("claude-alias", "real-model")],
    );
    crate::entry::passthrough_copy(&mut s);
    assert_eq!(s.model_policy, ModelPolicy::Passthrough);
    assert!(s.models.is_empty(), "服务级白名单不再参与判定");
    assert_eq!(
        s.models_map.0.len(),
        1,
        "别名映射无需改动：兜底名不在服务对外名集合内，不可能命中"
    );
}

/// 服务配了 `models_map` 别名时，服务层白名单照样「非空」（别名键 ∪ 主模型），
/// 兜底转发的名字（必然不在该服务对外名集合内）会被 clamp 成主模型 —— 客户端却以为调的是
/// 自己请求的模型。兜底分支置 `Passthrough` 后，请求名必须原样到达上游。
#[tokio::test]
async fn e2e_passthrough_name_skips_service_model_policy_with_alias_map() {
    let services = vec![svc(
        "svc-a",
        "oc-go",
        "oc-main",
        false,
        vec!["svc-model"],
        vec![("claude-alias", "real-model")],
    )];
    let (port, caps) = spawn_entry_cfg(services, cfg_models(&["brand-new-model"])).await;
    let resp = post_entry(
        port,
        "/v1/messages",
        &anthropic_post("brand-new-model"),
        None,
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK, "兜底名应能透传");
    assert_eq!(
        last_model(&caps[0]),
        "brand-new-model",
        "上游收到的必须是客户端请求的名字，不得被服务层 clamp 成主模型"
    );
}

#[tokio::test]
async fn e2e_entry_whitelist_rejects_names_outside_the_list() {
    let (port, caps) = spawn_entry_cfg(sample_services(), cfg_models(&["qwen3.8-flash"])).await;
    let resp = post_entry(port, "/v1/messages", &anthropic_post("qwen3.8-flash"), None).await;
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(last_model(&caps[0]), "qwen3.8-flash");

    let resp = post_entry(port, "/v1/messages", &anthropic_post("oc-main"), None).await;
    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
    let body: Value = resp.json().await.unwrap();
    assert!(
        body["error"]["message"]
            .as_str()
            .unwrap_or("")
            .contains("entry whitelist"),
        "{body}"
    );
}

/// override_model=true：客户端模型名被忽略，一律钉到主模型。
#[tokio::test]
async fn e2e_override_model_pins_every_request_to_the_primary_model() {
    let cfg = EntrySettings {
        model: "qwen3.8-flash".to_string(),
        override_model: true,
        ..Default::default()
    };
    let (port, caps) = spawn_entry_cfg(sample_services(), cfg).await;
    let resp = post_entry(
        port,
        "/v1/messages",
        &anthropic_post("claude-sonnet-4"),
        None,
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(last_model(&caps[0]), "qwen3.8-flash");
    assert!(caps[1].lock().unwrap().is_empty(), "wb 不应收到请求");
}

/// override_model=false（缺省）：主模型只在客户端没传模型名时兜底。
#[tokio::test]
async fn e2e_primary_model_fills_in_when_client_sends_no_model() {
    let cfg = EntrySettings {
        model: "qwen3.8-flash".to_string(),
        ..Default::default()
    };
    let (port, caps) = spawn_entry_cfg(sample_services(), cfg).await;
    let resp = post_entry(port, "/v1/messages", &anthropic_post(""), None).await;
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(last_model(&caps[0]), "qwen3.8-flash");
    // 客户端传了名字 → 仍按名字路由，主模型不插手
    let resp = post_entry(
        port,
        "/v1/messages",
        &anthropic_post("claude-sonnet-4"),
        None,
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(last_model(&caps[1]), "wb-real");
}

/// 非钉选服务的服务名不是模型名：不列进 /v1/models（列了也调不通），但直接发它仍给专属错误。
#[test]
fn non_pinned_service_name_is_not_advertised() {
    let es = entry_state(sample_services());
    assert!(
        !es.candidates.contains(&"oc-go".to_string()),
        "非钉选服务名不该出现在对外名里：{:?}",
        es.candidates
    );
    assert!(
        es.candidates.contains(&"step".to_string()),
        "钉选服务名仍可发现"
    );
    let (_, msg) = resolve_err(&es, "oc-go");
    assert!(msg.contains("是服务名而不是模型名"), "{msg}");
}

// ---------------------------------------------------------------------------
// 账号直达与上游模型列表（聚合单位 = 账号，服务不再是前提）
// ---------------------------------------------------------------------------

fn acct_entry(id: &str, name: &str) -> o2a_config::Account {
    o2a_config::Account {
        id: id.to_string(),
        name: name.to_string(),
        api_key: "sk-test".to_string(),
        openai_url: "http://127.0.0.1:1/v1/chat/completions".to_string(),
        anthropic_url: String::new(),
        image_url: String::new(),
        video_url: String::new(),
        speech_url: String::new(),
        transcription_url: String::new(),
        api: String::new(),
        quota_source: "auto".to_string(),
        quota: None,
        defaults: Default::default(),
    }
}

/// 账号没服务也参与：上游模型进名字表；跨账号同名 → 歧义 + 账号前缀；
/// 前缀按「服务发布 → Named / 仅上游 → Passthrough（直达）」分流。
#[test]
fn upstream_models_and_account_direct_join_the_name_table() {
    let a1 = acct_entry("acc-1", "aliyun");
    let a2 = acct_entry("acc-2", "wb");
    let svc_b = acct(
        svc("svc-b", "b-svc", "b-main", false, vec!["shared"], vec![]),
        "acc-2",
        "wb",
    );
    let services = vec![svc_b.clone()];
    let directs = crate::entry::account_direct_services(&[a1.clone(), a2.clone()], &services, "");
    assert_eq!(
        directs.len(),
        1,
        "acc-1 无服务 → 补直达；acc-2 有非钉选服务 → 不补"
    );
    let mut states = vec![Arc::new(ServiceState::new(svc_b, None))];
    for d in directs {
        states.push(Arc::new(ServiceState::new(d, None)));
    }
    let upstream = HashMap::from([
        (
            "acc-1".to_string(),
            vec!["shared".to_string(), "only-a".to_string()],
        ),
        ("acc-2".to_string(), vec!["m-b".to_string()]),
    ]);
    let es = EntryState::build_with(states, vec![a1, a2], upstream, &EntrySettings::default());
    // 白名单空 = 上游模型全集进候选
    assert!(
        es.candidates.contains(&"only-a".to_string()),
        "{:?}",
        es.candidates
    );
    // 跨账号同名（一个发布、一个仅上游）→ 歧义 + 账号前缀候选
    let (status, msg) = resolve_err(&es, "shared");
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(msg.contains("aliyun/shared"), "{msg}");
    assert!(msg.contains("wb/shared"), "{msg}");
    // 仅上游的账号 → Passthrough 到直达服务（states[1]）；发布的账号 → Named
    let (i, ext) = resolve_ok(&es, "aliyun/shared");
    assert_eq!((i, ext.as_deref()), (1, Some("shared")));
    assert!(is_passthrough(&es, "aliyun/shared"));
    let (i, ext) = resolve_ok(&es, "wb/shared");
    assert_eq!((i, ext.as_deref()), (0, Some("shared")));
    assert!(!is_passthrough(&es, "wb/shared"), "服务发布的名走归属服务");
    // 唯一裸名（仅上游）→ 直达服务
    let (i, ext) = resolve_ok(&es, "only-a");
    assert_eq!((i, ext.as_deref()), (1, Some("only-a")));
    // 直达服务不进服务名表：账号显示名不是服务名
    assert!(!es.service_names.contains_key("aliyun"));
    assert!(es.service_names.contains_key("b-svc"));
}

/// 白名单按目标判定：上游名的前缀写法与裸名算同一条目；白名单外的上游名拒绝。
#[test]
fn whitelist_gates_upstream_names_by_target() {
    let a1 = acct_entry("acc-1", "aliyun");
    let a2 = acct_entry("acc-2", "wb");
    let svc_b = acct(
        svc("svc-b", "b-svc", "b-main", false, vec!["shared"], vec![]),
        "acc-2",
        "wb",
    );
    let services = vec![svc_b.clone()];
    let directs = crate::entry::account_direct_services(&[a1.clone(), a2.clone()], &services, "");
    let mut states = vec![Arc::new(ServiceState::new(svc_b, None))];
    for d in directs {
        states.push(Arc::new(ServiceState::new(d, None)));
    }
    let upstream = HashMap::from([(
        "acc-1".to_string(),
        vec!["shared".to_string(), "only-a".to_string()],
    )]);
    let cfg = EntrySettings {
        models: vec!["shared".to_string()],
        ..Default::default()
    };
    let es = EntryState::build_with(states, vec![a1, a2], upstream, &cfg);
    // 裸名条目 + 跨账号重名：两种前缀写法算同一条目（各自落到自己的账号）
    resolve_ok(&es, "aliyun/shared");
    resolve_ok(&es, "wb/shared");
    // 白名单外的上游名 → 400
    let (status, msg) = resolve_err(&es, "only-a");
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(msg.contains("entry whitelist"), "{msg}");
}

/// providers 收窄只影响**裸名**归属：未被选中的账号仍可按 账号名/模型名 调到自己的
/// 发布服务（Named，走服务自身别名链），而不是退化到该账号的兜底服务（旧行为）。
#[test]
fn provider_narrowed_account_prefix_still_resolves() {
    let cross = vec![
        acct(
            svc("svc-a1", "one", "m", false, vec!["m"], vec![]),
            "acc-1",
            "aliyun",
        ),
        acct(
            svc("svc-a2", "two", "m", false, vec!["m"], vec![]),
            "acc-2",
            "wb",
        ),
    ];
    let es = entry_state_with(cross, &[("m".to_string(), "aliyun".to_string())], "");
    let (i, _) = resolve_ok(&es, "m");
    assert_eq!(i, 0, "裸名归指定提供方");
    let (i, ext) = resolve_ok(&es, "wb/m");
    assert_eq!((i, ext.as_deref()), (1, Some("m")));
    assert!(
        !is_passthrough(&es, "wb/m"),
        "账号前缀要落到真正发布该名字的服务（收窄不得裁剪别的账号的裸名表）"
    );
}

/// providers 收窄不裁剪其它账号的裸名表：账号前缀仍定位到**真正发布者**，
/// 服务层别名链（models_map）随之生效，不会退化成兜底服务。
#[test]
fn provider_narrowing_keeps_real_publisher_for_prefixed_calls() {
    let es = entry_state_with(
        vec![
            acct(
                svc("svc-a1", "one", "a-main", false, vec!["m"], vec![]),
                "acc-1",
                "aliyun",
            ),
            // 账号 wb 的第一个非钉选服务不发布 m（它是兜底目标）
            acct(
                svc(
                    "svc-w1",
                    "wb-first",
                    "w1-main",
                    false,
                    vec!["other"],
                    vec![],
                ),
                "acc-2",
                "wb",
            ),
            // 真正发布 m 的是第二个服务，并带别名链
            acct(
                svc(
                    "svc-w2",
                    "wb-holder",
                    "w2-main",
                    false,
                    vec!["m"],
                    vec![("m", "real-m")],
                ),
                "acc-2",
                "wb",
            ),
        ],
        &[("m".to_string(), "aliyun".to_string())],
        "",
    );
    let (i, ext) = resolve_ok(&es, "wb/m");
    assert_eq!(i, 2, "账号前缀必须落到真正发布 m 的服务（wb-holder）");
    assert_eq!(ext.as_deref(), Some("m"));
    assert!(
        !is_passthrough(&es, "wb/m"),
        "不是兜底转发，服务层 models_map 别名链照常生效"
    );
}

/// 账号直达服务的计价与协议：额度型 quota_source → 订阅不记价；auto → token 计价。
#[test]
fn account_direct_service_pricing_follows_quota_source() {
    let mut sub = acct_entry("acc-9", "zen");
    sub.quota_source = "opencode-go".to_string();
    let s = crate::entry::account_direct_service(&sub, "tk");
    assert_eq!(s.pricing_mode, o2a_config::PricingMode::Subscription);
    assert_eq!(s.auth_token, "tk");
    assert!(s.id.starts_with(crate::entry::ACCOUNT_DIRECT_ID_PREFIX));
    assert!(
        s.models.is_empty(),
        "服务级白名单留空，门禁交给 entry.models"
    );
    let tok = crate::entry::account_direct_service(&acct_entry("acc-1", "ds"), "");
    assert_eq!(tok.pricing_mode, o2a_config::PricingMode::Token);
}

// ---------------------------------------------------------------------------
// 账号级参数载体：account_direct_service 的四项默认值
// ---------------------------------------------------------------------------

/// 账号什么都没声明 → 未声明输出上限（不注入，交上游缺省）+ Auto + Token。
#[test]
fn account_direct_service_defaults_when_undeclared() {
    let s = crate::entry::account_direct_service(&acct_entry("acc-1", "ds"), "");
    assert_eq!(s.max_tokens, None, "未声明 max_tokens 不再兜 4096");
    assert_eq!(s.thinking_mode, o2a_config::ThinkingMode::Auto);
    assert_eq!(s.pricing_mode, o2a_config::PricingMode::Token);
    assert!(s.pricing_extra.is_none());
    assert_eq!(s.pricing_raw, json!(""));
}

/// max_tokens 只认显式声明：`context_1m` 是上下文标记，不再兜底 1_000_000。
#[test]
fn account_direct_service_max_tokens_precedence() {
    // 只声明 context_1m（未声明 max_tokens）→ 不注入
    let mut ctx1m = acct_entry("acc-1", "ds");
    ctx1m.defaults.context_1m = true;
    let s = crate::entry::account_direct_service(&ctx1m, "");
    assert_eq!(s.max_tokens, None, "context_1m 不再兜底 max_tokens");

    // 显式 max_tokens 与 context_1m 并存 → 用显式值
    let mut both = acct_entry("acc-1", "ds");
    both.defaults.context_1m = true;
    both.defaults.max_tokens = Some(123456);
    let s = crate::entry::account_direct_service(&both, "");
    assert_eq!(s.max_tokens, Some(123456));

    // context_1m=false 且显式 max_tokens → 用显式值
    let mut plain = acct_entry("acc-1", "ds");
    plain.defaults.max_tokens = Some(8192);
    let s = crate::entry::account_direct_service(&plain, "");
    assert_eq!(s.max_tokens, Some(8192));
}

/// 账号级 pricing 对象：mode/extra 走 normalize_pricing_value，raw 原样保留（含 plan）。
#[test]
fn account_direct_service_pricing_from_account_defaults() {
    let raw = json!({"mode": "subscription", "plan": "p"});
    let mut acct = acct_entry("acc-1", "ds");
    acct.defaults.pricing_raw = Some(raw.clone());
    let s = crate::entry::account_direct_service(&acct, "");
    assert_eq!(s.pricing_mode, o2a_config::PricingMode::Subscription);
    assert_eq!(
        s.pricing_extra.as_ref().and_then(|e| e.get("plan")),
        Some(&json!("p")),
        "pricing_extra 应带出除 mode 外的字段"
    );
    assert_eq!(s.pricing_raw, raw, "pricing_raw 原样保留");

    // mode=free → Free（同样走 normalize）
    let mut acct = acct_entry("acc-1", "ds");
    acct.defaults.pricing_raw = Some(json!({"mode": "free"}));
    let s = crate::entry::account_direct_service(&acct, "");
    assert_eq!(s.pricing_mode, o2a_config::PricingMode::Free);
    assert!(s.pricing_extra.is_none());

    // 字符串 "none" → 兼容别名 Subscription
    let mut acct = acct_entry("acc-1", "ds");
    acct.defaults.pricing_raw = Some(json!("none"));
    let s = crate::entry::account_direct_service(&acct, "");
    assert_eq!(s.pricing_mode, o2a_config::PricingMode::Subscription);
    assert_eq!(s.pricing_raw, json!("none"));

    // 账号级 pricing 存在时优先于额度型 quota_source 的老规则
    let mut acct = acct_entry("acc-9", "zen");
    acct.quota_source = "opencode-go".to_string();
    acct.defaults.pricing_raw = Some(json!({"mode": "token"}));
    let s = crate::entry::account_direct_service(&acct, "");
    assert_eq!(
        s.pricing_mode,
        o2a_config::PricingMode::Token,
        "账号级 pricing 覆盖 quota_source 推断"
    );
    assert_eq!(s.pricing_raw, json!({"mode": "token"}));
}

/// 未声明 pricing + 额度型 quota_source → 老规则不回退（Subscription + raw {"mode":"subscription"}）。
#[test]
fn account_direct_service_pricing_legacy_quota_source_unchanged() {
    let mut acct = acct_entry("acc-9", "zen");
    acct.quota_source = "opencode-go".to_string();
    assert!(acct.defaults.pricing_raw.is_none());
    let s = crate::entry::account_direct_service(&acct, "");
    assert_eq!(s.pricing_mode, o2a_config::PricingMode::Subscription);
    assert!(s.pricing_extra.is_none());
    assert_eq!(s.pricing_raw, json!({"mode": "subscription"}));

    // auto / none / 空串不算额度型 → Token + 空 raw
    for q in ["auto", "none", "", "  "] {
        let mut a = acct_entry("acc-1", "ds");
        a.quota_source = q.to_string();
        let s = crate::entry::account_direct_service(&a, "");
        assert_eq!(
            s.pricing_mode,
            o2a_config::PricingMode::Token,
            "quota_source={q:?} 应为 token 计价"
        );
        assert_eq!(s.pricing_raw, json!(""));
    }
}

/// 账号级 thinking_mode 显式声明 → 生效（覆盖 Auto 缺省）。
#[test]
fn account_direct_service_thinking_mode_from_account_defaults() {
    use o2a_config::ThinkingMode;
    let mut acct = acct_entry("acc-1", "ds");
    acct.defaults.thinking_mode = Some(ThinkingMode::Passthrough);
    let s = crate::entry::account_direct_service(&acct, "");
    assert_eq!(s.thinking_mode, ThinkingMode::Passthrough);

    // 其它四态逐一透传（None 也是"显式不处理"）
    for mode in [
        ThinkingMode::Auto,
        ThinkingMode::Effort,
        ThinkingMode::EnableThinking,
        ThinkingMode::None,
    ] {
        let mut a = acct_entry("acc-1", "ds");
        a.defaults.thinking_mode = Some(mode);
        let s = crate::entry::account_direct_service(&a, "");
        assert_eq!(s.thinking_mode, mode);
    }

    // 未声明 → Auto（旧行为）
    assert_eq!(
        crate::entry::account_direct_service(&acct_entry("acc-1", "ds"), "").thinking_mode,
        ThinkingMode::Auto
    );
}

/// 四项字段一次声明：账号级载体整体生效，且不影响 id/auth_token/models 等既有契约。
#[test]
fn account_direct_service_full_account_defaults() {
    let mut acct = acct_entry("acc-7", "all");
    acct.defaults = o2a_config::AccountDefaults {
        max_tokens: Some(65536),
        context_1m: true,
        thinking_mode: Some(o2a_config::ThinkingMode::EnableThinking),
        pricing_raw: Some(json!({"mode": "subscription", "plan": "glm"})),
    };
    let s = crate::entry::account_direct_service(&acct, " tk ");
    assert_eq!(s.max_tokens, Some(65536));
    assert_eq!(s.thinking_mode, o2a_config::ThinkingMode::EnableThinking);
    assert_eq!(s.pricing_mode, o2a_config::PricingMode::Subscription);
    assert_eq!(
        s.pricing_extra.as_ref().and_then(|e| e.get("plan")),
        Some(&json!("glm"))
    );
    assert_eq!(
        s.pricing_raw,
        json!({"mode": "subscription", "plan": "glm"})
    );
    assert_eq!(
        s.id,
        format!("{}acc-7", crate::entry::ACCOUNT_DIRECT_ID_PREFIX)
    );
    assert_eq!(s.name, "all");
    assert_eq!(s.auth_token, "tk");
    assert!(s.models.is_empty());
}

/// 上游 /models 拉取：解析 data[].id 去重排序；失败账号缺席（回退服务发布名）。
#[tokio::test]
async fn fetch_upstream_names_parses_list_and_fails_soft() {
    use std::io::{Read, Write};
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    std::thread::spawn(move || {
        if let Ok((mut stream, _)) = listener.accept() {
            let mut buf = [0u8; 4096];
            let _ = stream.read(&mut buf);
            let body = br#"{"data":[{"id":"b-model"},{"id":"a-model"},{"id":"a-model"}]}"#;
            let resp = format!(
                "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
                body.len()
            );
            let _ = stream.write_all(resp.as_bytes());
            let _ = stream.write_all(body);
        }
    });
    let mut ok = acct_entry("acc-1", "ok");
    ok.openai_url = format!("http://{addr}/v1");
    let mut bad = acct_entry("acc-2", "bad");
    bad.openai_url = "http://127.0.0.1:1/v1".to_string();
    let out = crate::entry::fetch_upstream_names(
        &[ok, bad],
        Duration::from_secs(5),
        &o2a_config::ProxySettings::default(),
    )
    .await;
    assert_eq!(
        out.names.get("acc-1").cloned().unwrap_or_default(),
        vec!["a-model".to_string(), "b-model".to_string()]
    );
    assert!(!out.names.contains_key("acc-2"), "拉取失败的账号缺席");
    // 失败可见性随名字表一起带出：尝试 2 个账号，失败的显示名在清单里
    assert_eq!(out.total, 2);
    assert_eq!(out.failed, vec!["bad".to_string()]);
    assert_eq!(out.failed_keys, vec!["acc-2".to_string()]);
}

/// 账号直达端到端：无服务账号的上游模型经入口转发到账号端点（Anthropic 入站 → OpenAI 上游）。
#[tokio::test]
async fn e2e_account_direct_forwards_to_account_endpoint() {
    let mock = spawn_mock().await;
    let mut a1 = acct_entry("acc-1", "solo");
    a1.openai_url = mock.base.clone();
    let directs = crate::entry::account_direct_services(&[a1.clone()], &[], "");
    assert_eq!(directs.len(), 1);
    let states: Vec<_> = directs
        .into_iter()
        .map(|d| Arc::new(ServiceState::new(d, None)))
        .collect();
    let upstream = HashMap::from([("acc-1".to_string(), vec!["up-model".to_string()])]);
    let es = Arc::new(EntryState::build_with(
        states,
        vec![a1],
        upstream,
        &EntrySettings::default(),
    ));
    let router = crate::entry::build_router(crate::entry::EntryApp::stateless(es));
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
        .await
        .unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        axum::serve(listener, router).await.unwrap();
    });

    let resp = post_entry(port, "/v1/messages", &anthropic_post("up-model"), None).await;
    assert_eq!(resp.status(), StatusCode::OK);
    let cap = mock.captured.lock().unwrap();
    assert_eq!(cap.len(), 1, "账号直达转发到上游一次");
    assert_eq!(cap[0]["model"], "up-model");
}

// ---------------------------------------------------------------------------
// 入口作为一条服务：服务字段驱动名字表，热重载即时生效
// ---------------------------------------------------------------------------

/// 入口服务的 `members` / `models` 就是名字表的唯一输入：
/// 参与账号变化与白名单变化都通过同一条装配路径即时生效（不做启动快照）。
#[tokio::test]
async fn entry_service_drives_name_table_and_members() {
    let dir = tempfile::tempdir().unwrap();
    let cfg_path = dir.path().join("config.json");
    let write = |accounts: &[&str], models: &[&str]| {
        let mut entry = json!({"enabled": true, "port": 19010, "accounts": accounts});
        if !models.is_empty() {
            entry["models"] = json!(models);
        }
        let cfg = json!({
            "auth_token": "tk",
            "accounts": [
                {"id": "acc-1", "name": "a1", "api_key": "k", "openai_url": "http://127.0.0.1:1/v1"},
                {"id": "acc-2", "name": "a2", "api_key": "k", "openai_url": "http://127.0.0.1:1/v1"},
            ],
            "entry": entry,
            "services": [
                {"id": "svc-a", "comment": "alpha", "account": "acc-1", "listen_address": 11510,
                 "model": "alpha-main", "override_model": false},
                {"id": "svc-b", "comment": "beta", "account": "acc-2", "listen_address": 11511,
                 "model": "beta-main", "override_model": false},
            ],
        });
        std::fs::write(&cfg_path, cfg.to_string()).unwrap();
    };

    write(&["acc-1"], &[]);
    let engine = Arc::new(crate::state::EngineState::new(cfg_path.clone(), None).unwrap());
    let entry_svc = o2a_config::load_config_at(&cfg_path)
        .into_iter()
        .find(|s| s.is_entry())
        .expect("entry 块应编译出入口服务");
    assert_eq!(entry_svc.id, o2a_config::ENTRY_SERVICE_ID);

    let app = crate::entry::build_entry_app(&engine, &entry_svc)
        .await
        .unwrap();
    assert_eq!(
        app.state().candidates,
        vec!["alpha-main".to_string()],
        "只装载参与账号名下的对外名"
    );

    // 参与账号增加 → 重载即时生效
    write(&["acc-1", "acc-2"], &[]);
    app.reload().await.unwrap();
    let names = app.state().candidates.clone();
    assert!(
        names.contains(&"alpha-main".to_string()) && names.contains(&"beta-main".to_string()),
        "两个账号的对外名都应出现：{names:?}"
    );

    // 白名单非空 = 权威对外名集合
    write(&["acc-1", "acc-2"], &["beta-main"]);
    app.reload().await.unwrap();
    assert_eq!(app.state().candidates, vec!["beta-main".to_string()]);

    // 参与账号清空 = 全部账号（动态全集，而不是空聚合）
    write(&[], &[]);
    app.reload().await.unwrap();
    let names = app.state().candidates.clone();
    assert!(
        names.contains(&"alpha-main".to_string()) && names.contains(&"beta-main".to_string()),
        "accounts 留空应等价于全部账号：{names:?}"
    );
}

/// 入口 /status 与 /health 上报运行事实：真实端口、装载计数、入口身份与可查询标记。
#[tokio::test]
async fn entry_status_reports_live_port_and_counts() {
    let dir = tempfile::tempdir().unwrap();
    let cfg_path = dir.path().join("config.json");
    // 取一个当前空闲端口作为入口端口
    let probe = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let port = probe.local_addr().unwrap().port();
    drop(probe);

    std::fs::write(
        &cfg_path,
        json!({
            "auth_token": "tk",
            "accounts": [
                {"id": "acc-1", "name": "a1", "api_key": "k", "openai_url": "http://127.0.0.1:1/v1"},
            ],
            "entry": {"enabled": true, "port": port, "accounts": ["acc-1"], "models": ["m1"]},
            "services": [
                {"id": "svc-a", "comment": "alpha", "account": "acc-1", "listen_address": 11520,
                 "model": "m1", "models": ["m1"], "override_model": false},
            ],
        })
        .to_string(),
    )
    .unwrap();
    let engine = Arc::new(crate::state::EngineState::new(cfg_path.clone(), None).unwrap());
    let entry_svc = o2a_config::load_config_at(&cfg_path)
        .into_iter()
        .find(|s| s.is_entry())
        .unwrap();
    let handle = engine.start_service(entry_svc).await.unwrap();

    let client = reqwest::Client::new();
    let st: Value = client
        .get(format!("http://127.0.0.1:{port}/status"))
        .header("Authorization", "Bearer tk")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(st["port"], port, "status 应上报真实监听端口: {st}");
    assert_eq!(st["mode"], "entry");
    assert_eq!(st["entry_id"], o2a_config::ENTRY_SERVICE_ID);
    assert_eq!(st["services"], 1, "一个转发单元: {st}");
    assert_eq!(st["names"], 1, "一个对外名: {st}");
    assert_eq!(st["selectable"], true, "统计可按入口实体查询: {st}");

    let health: Value = reqwest::get(format!("http://127.0.0.1:{port}/health"))
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(health["port"], port, "health 应带真实端口: {health}");
    assert_eq!(health["services"], 1);

    handle.shutdown().await;
}

/// 热重载按 id 复用入口实例：正在服务的 router 持有的 Arc 不变，名字表就地替换。
#[tokio::test]
async fn engine_reload_swaps_entry_table_in_place() {
    let dir = tempfile::tempdir().unwrap();
    let cfg_path = dir.path().join("config.json");
    // 取一个当前空闲端口：并行跑测试二进制时固定端口会互相撞车
    let probe = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let port = probe.local_addr().unwrap().port();
    drop(probe);
    let write = |models: &[&str]| {
        std::fs::write(
            &cfg_path,
            json!({
                "auth_token": "tk",
                "accounts": [
                    {"id": "acc-1", "name": "a1", "api_key": "k", "openai_url": "http://127.0.0.1:1/v1"},
                ],
                "entry": {"enabled": true, "port": port, "accounts": ["acc-1"], "models": models},
                "services": [
                    {"id": "svc-a", "comment": "alpha", "account": "acc-1", "listen_address": 11540,
                     "model": "m1", "models": ["m1", "m2"], "override_model": false},
                ],
            })
            .to_string(),
        )
        .unwrap();
    };
    write(&["m1"]);
    // 与生产一致：入口进程只管理入口这一条服务（--service <入口 id> / --entry）
    let engine = Arc::new(
        crate::state::EngineState::new(
            cfg_path.clone(),
            Some(o2a_config::ENTRY_SERVICE_ID.to_string()),
        )
        .unwrap(),
    );
    let entry_svc = o2a_config::load_config_at(&cfg_path)
        .into_iter()
        .find(|s| s.is_entry())
        .unwrap();
    let handle = engine.start_service(entry_svc.clone()).await.unwrap();
    engine
        .runners
        .write()
        .unwrap()
        .insert(entry_svc.id.clone(), handle);
    // router 持有的实例（等价于 build_router 时的 Arc）
    let serving = engine
        .runners
        .read()
        .unwrap()
        .get(&entry_svc.id)
        .unwrap()
        .state
        .entry_app
        .read()
        .unwrap()
        .clone()
        .expect("入口实例");
    assert_eq!(serving.state().candidates, vec!["m1".to_string()]);

    write(&["m1", "m2"]);
    let n = crate::reload::do_reload_result(engine.clone())
        .await
        .unwrap();
    assert_eq!(n, 1, "入口进程只有一个 runner");

    let after = engine
        .runners
        .read()
        .unwrap()
        .get(&entry_svc.id)
        .unwrap()
        .state
        .entry_app
        .read()
        .unwrap()
        .clone()
        .expect("入口实例");
    assert!(
        Arc::ptr_eq(&serving, &after),
        "重载必须复用同一个入口实例（否则在服务的 router 看不到新表）"
    );
    assert_eq!(
        serving.state().candidates,
        vec!["m1".to_string(), "m2".to_string()],
        "名字表应就地替换"
    );

    engine.shutdown_all().await;
}

// ---------------------------------------------------------------------------
// 上游模型列表拉取：超时可配置、失败可见、退化留痕、空名字表结论
// ---------------------------------------------------------------------------

/// 捕获 tracing 输出（断言日志用）。`set_default` 是线程局部的，而 `#[tokio::test]`
/// 默认单线程运行时，装配路径与它 `tokio::spawn` 的拉取任务都跑在同一线程上。
#[derive(Clone, Default)]
struct LogBuffer(Arc<Mutex<Vec<u8>>>);

impl LogBuffer {
    fn text(&self) -> String {
        String::from_utf8_lossy(&self.0.lock().unwrap()).to_string()
    }
}

impl std::io::Write for LogBuffer {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(buf);
        Ok(buf.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for LogBuffer {
    type Writer = LogBuffer;
    fn make_writer(&'a self) -> Self::Writer {
        self.clone()
    }
}

/// 安装日志捕获；返回 (缓冲区, guard)。guard 存活期间当前线程的 tracing 事件写进缓冲区。
fn capture_logs() -> (LogBuffer, tracing::subscriber::DefaultGuard) {
    let buf = LogBuffer::default();
    let subscriber = tracing_subscriber::fmt()
        .with_writer(buf.clone())
        .with_ansi(false)
        .with_max_level(tracing::Level::TRACE)
        .finish();
    let guard = tracing::subscriber::set_default(subscriber);
    (buf, guard)
}

/// 把一份 config.json 写进临时目录并装配入口实例（不绑端口）。
/// 返回临时目录：调用方必须持有它到测试结束（引擎在装配/重载时会再读盘）。
async fn entry_app_from_config(cfg: Value) -> (tempfile::TempDir, Arc<crate::entry::EntryApp>) {
    let dir = tempfile::tempdir().unwrap();
    let cfg_path = dir.path().join("config.json");
    std::fs::write(&cfg_path, cfg.to_string()).unwrap();
    let engine = Arc::new(crate::state::EngineState::new(cfg_path.clone(), None).unwrap());
    let entry_svc = o2a_config::load_config_at(&cfg_path)
        .into_iter()
        .find(|s| s.is_entry())
        .expect("entry 块应编译出入口服务");
    let app = crate::entry::build_entry_app(&engine, &entry_svc)
        .await
        .unwrap();
    (dir, app)
}

/// 起一个 `GET /v1/models` 桩，返回端口。
async fn spawn_models_stub(body: &'static str) -> u16 {
    let app = axum::Router::new().route(
        "/v1/models",
        axum::routing::get(move || async move {
            axum::response::Response::builder()
                .status(StatusCode::OK)
                .header("content-type", "application/json")
                .body(axum::body::Body::from(body))
                .unwrap()
        }),
    );
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
        .await
        .unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    port
}

/// 拉一次入口 `/status`（HTTP 口径，与桌面端读到的字段一致）。
async fn entry_status(app: Arc<crate::entry::EntryApp>, token: &str) -> Value {
    let router = crate::entry::build_router(app);
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
        .await
        .unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        axum::serve(listener, router).await.unwrap();
    });
    let mut req = reqwest::Client::new().get(format!("http://127.0.0.1:{port}/status"));
    if !token.is_empty() {
        req = req.bearer_auth(token);
    }
    req.send().await.unwrap().json().await.unwrap()
}

/// 1) 拉取超时可配置：`entry.upstream_timeout_ms=200`（夹取到下限 500ms）时装配在几百毫秒内
/// 返回，而不是默认的 5s；「只接受 TCP 连接、不回响应」的账号计入失败清单。
#[tokio::test]
async fn upstream_timeout_is_configurable_and_slow_account_is_reported() {
    // 桩：只 accept、不回任何字节，并持有连接（不 drop），让客户端一直等到自己的超时。
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let mut held = Vec::new();
        while let Ok((stream, _)) = listener.accept().await {
            held.push(stream);
        }
    });
    let cfg = json!({
        "auth_token": "tk",
        "accounts": [
            {"id": "acc-slow", "name": "slow", "api_key": "k",
             "openai_url": format!("http://{addr}/v1")},
        ],
        "entry": {"enabled": true, "port": 19021, "accounts": ["acc-slow"],
                  "upstream_timeout_ms": 200},
        "services": [
            {"id": "svc-slow", "comment": "slow", "account": "acc-slow",
             "listen_address": 11550, "model": "s-main", "override_model": false},
        ],
    });
    let (buf, _guard) = capture_logs();
    let t0 = std::time::Instant::now();
    let (_dir, app) = entry_app_from_config(cfg).await;
    let elapsed = t0.elapsed();
    let es = app.state();
    // 断言窗口刻意宽松（>=200ms 且 <3s）：200ms 会夹取到下限 500ms，仍远早于默认 5s，
    // CI 抖动也不会误判。
    assert!(
        elapsed >= Duration::from_millis(200) && elapsed < Duration::from_secs(3),
        "配置 200ms（夹取 500ms）应远早于默认 5s 返回，实测 {elapsed:?}"
    );
    assert_eq!(es.upstream_total, 1, "一个账号参与拉取");
    assert_eq!(
        es.upstream_failed,
        vec!["slow".to_string()],
        "超时账号必须计入失败清单"
    );
    let logs = buf.text();
    assert!(logs.contains("夹取为 500ms"), "越界值要有夹取告警：{logs}");
    assert!(
        logs.contains("失败账号：slow"),
        "失败清单要出现在按账号汇总的日志里：{logs}"
    );
}

/// 2) 失败可见：一个账号正常、一个不可达；`/status` 带出总账号数、失败账号显示名与名字数，
/// 且正常账号拉到的名字确实进了名字表。
#[tokio::test]
async fn status_reports_upstream_fetch_failures() {
    let port = spawn_models_stub(r#"{"data":[{"id":"m-a"}]}"#).await;
    let cfg = json!({
        "auth_token": "tk",
        "accounts": [
            {"id": "acc-ok", "name": "ok", "api_key": "k",
             "openai_url": format!("http://127.0.0.1:{port}/v1")},
            {"id": "acc-bad", "name": "bad", "api_key": "k",
             "openai_url": "http://127.0.0.1:1/v1"},
        ],
        "entry": {"enabled": true, "port": 19022, "accounts": ["acc-ok", "acc-bad"]},
        "services": [
            {"id": "svc-ok", "comment": "ok", "account": "acc-ok",
             "listen_address": 11551, "model": "ok-main", "override_model": false},
            {"id": "svc-bad", "comment": "bad", "account": "acc-bad",
             "listen_address": 11552, "model": "bad-main", "override_model": false},
        ],
    });
    let (_dir, app) = entry_app_from_config(cfg).await;
    let es = app.state();
    // 正常账号的上游名字进了名字表（唯一裸名，可路由）
    let (_, ext) = resolve_ok(&es, "m-a");
    assert_eq!(ext.as_deref(), Some("m-a"));
    let st = entry_status(app, "tk").await;
    assert_eq!(st["upstream_total"], 2, "两个账号都发起了拉取: {st}");
    assert_eq!(
        st["upstream_failed"],
        json!(["bad"]),
        "失败账号显示名要能在 /status 看到: {st}"
    );
    assert_eq!(st["upstream_names"], 1, "成功拉到的名字总数: {st}");
    // 既有字段必须保留（桌面端在读）
    for key in [
        "active",
        "active_streams",
        "mode",
        "port",
        "entry_id",
        "entry_name",
        "services",
        "names",
        "selectable",
    ] {
        assert!(st.get(key).is_some(), "/status 缺少既有字段 {key}: {st}");
    }
}

/// 3) 退化路由留痕：名字只有 A 账号取到了列表、B 账号拉取失败；裸名仍按既有语义解析成功
/// （不报歧义、不改路由），但日志把「B 也可能提供该名字」说清楚。
#[tokio::test]
async fn degraded_bare_route_is_logged_when_a_fetch_failed() {
    let port = spawn_models_stub(r#"{"data":[{"id":"m-shared"}]}"#).await;
    let cfg = json!({
        "auth_token": "tk",
        "accounts": [
            {"id": "acc-ok", "name": "ok", "api_key": "k",
             "openai_url": format!("http://127.0.0.1:{port}/v1")},
            {"id": "acc-bad", "name": "bad", "api_key": "k",
             "openai_url": "http://127.0.0.1:1/v1"},
        ],
        "entry": {"enabled": true, "port": 19023, "accounts": ["acc-ok", "acc-bad"]},
        "services": [
            {"id": "svc-ok", "comment": "ok", "account": "acc-ok",
             "listen_address": 11553, "model": "a-main", "override_model": false},
            {"id": "svc-bad", "comment": "bad", "account": "acc-bad",
             "listen_address": 11554, "model": "b-main", "override_model": false},
        ],
    });
    let (buf, _guard) = capture_logs();
    let (_dir, app) = entry_app_from_config(cfg).await;
    let es = app.state();
    // 唯一槽仍解析成功：不因存在失败账号而阻塞或改成歧义
    assert!(
        crate::entry::resolve(&es, "m-shared").is_ok(),
        "裸名仍按既有语义路由，不报歧义"
    );
    let (_, ext) = resolve_ok(&es, "m-shared");
    assert_eq!(ext.as_deref(), Some("m-shared"));
    // 状态里可见失败账号
    let st = entry_status(app, "tk").await;
    assert_eq!(st["upstream_failed"], json!(["bad"]), "{st}");
    // 日志留痕：点名这个裸名、列出失败账号、给出消歧写法
    let logs = buf.text();
    assert!(
        logs.contains("裸名 'm-shared' 本次只命中账号 'ok'"),
        "退化路由要有专门日志：{logs}"
    );
    assert!(logs.contains("账号 bad"), "日志要列出失败账号：{logs}");
    assert!(
        logs.contains("如需明确指定请用 账号名/m-shared"),
        "日志要给出消歧写法：{logs}"
    );
}

/// 4) 空名字表：`services: []` + 账号不可用且上游不可达 → `/status` 的 services / names 为 0，
/// 装配不 panic，并打一条 error 说明属于哪类原因。
///
/// 注：带密钥的账号即使上游不可达也会被合成「账号直达」转发单元（services = 1），
/// 所以「services 为 0」要求账号本身不可服务（无密钥 / 无端点）——这类账号的上游同样取不到。
#[tokio::test]
async fn empty_name_table_is_reported_without_panic() {
    let cfg = json!({
        "auth_token": "tk",
        "accounts": [
            {"id": "acc-down", "name": "down", "api_key": "",
             "openai_url": "http://127.0.0.1:1/v1"},
        ],
        "entry": {"enabled": true, "port": 19024, "accounts": ["acc-down"]},
        "services": [],
    });
    let (buf, _guard) = capture_logs();
    let (_dir, app) = entry_app_from_config(cfg).await;
    let st = entry_status(app, "").await;
    assert_eq!(st["services"], 0, "{st}");
    assert_eq!(st["names"], 0, "{st}");
    let logs = buf.text();
    assert!(
        logs.contains("入口名字表为空"),
        "空名字表要有一条明确结论：{logs}"
    );
    assert!(
        logs.contains("参与账号都没有可用服务"),
        "结论要写清属于哪类原因：{logs}"
    );
}

/// 有转发单元但没有任何可调用对外名时，装配日志要给出明确结论（不只是空的 /v1/models）。
#[tokio::test]
async fn empty_candidates_with_forward_units_is_reported() {
    let (logs, _guard) = capture_logs();
    // 非钉选服务但不发布任何对外名（models 空、主模型空）；账号上游不可达 →
    // 转发单元存在，却一个可调用的名字都没有。
    let (_dir, app) = entry_app_from_config(json!({
        "auth_token": "tk",
        "accounts": [
            {"id": "acc-1", "name": "a1", "api_key": "k", "openai_url": "http://127.0.0.1:1/v1"},
        ],
        "entry": {"enabled": true, "port": 19022, "accounts": ["acc-1"], "models": []},
        "services": [
            {"id": "svc-plain", "comment": "plain", "account": "acc-1",
             "listen_address": 11522, "model": "", "models": [], "override_model": false},
        ],
    }))
    .await;
    let st = entry_status(app.clone(), "tk").await;
    assert_eq!(st["services"], 1, "有一个转发单元: {st}");
    assert_eq!(st["names"], 0, "没有任何可调用的对外名: {st}");
    let text = logs.text();
    assert!(
        text.contains("没有任何可调用的对外名"),
        "装配日志应说明原因: {text}"
    );
}

/// 纯 Anthropic 账号也要贡献上游模型名：此前只认 `openai_url`，Claude 专用账号
/// 在入口里静默缺席（裸名少一个提供方），只能靠服务发布名兜着。
#[tokio::test]
async fn anthropic_only_account_contributes_upstream_names() {
    use axum::extract::State;

    // 桩：`/v1/models` 记录请求头并回一个 Anthropic 形状的模型列表
    let seen: std::sync::Arc<std::sync::Mutex<Vec<(String, String)>>> = Default::default();
    let seen_h = seen.clone();
    let app = axum::Router::new()
        .route(
            "/v1/models",
            axum::routing::get(move |State(_): State<()>, headers: axum::http::HeaderMap| {
                let seen = seen_h.clone();
                async move {
                    for k in ["x-api-key", "anthropic-version"] {
                        seen.lock().unwrap().push((
                            k.to_string(),
                            headers
                                .get(k)
                                .and_then(|v| v.to_str().ok())
                                .unwrap_or("")
                                .to_string(),
                        ));
                    }
                    axum::Json(json!({"data": [{"id": "claude-x", "type": "model"}]}))
                }
            }),
        )
        .with_state(());
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
        .await
        .unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });

    let (_dir, entry) = entry_app_from_config(json!({
        "auth_token": "tk",
        "accounts": [{"id": "acc-c", "name": "claude-only", "api_key": "sk-a",
                      "anthropic_url": format!("http://127.0.0.1:{port}/v1")}],
        "entry": {"enabled": true, "port": 19023, "accounts": ["acc-c"], "models": []},
        "services": [],
    }))
    .await;

    let st = entry_status(entry.clone(), "tk").await;
    assert_eq!(st["upstream_total"], 1, "该账号应真的发起过拉取: {st}");
    assert_eq!(st["upstream_names"], 1, "Anthropic 端点也要贡献名字: {st}");
    assert_eq!(
        st["upstream_failed"].as_array().unwrap().len(),
        0,
        "不该判成失败: {st}"
    );
    // 用 Anthropic 协议的头去取，而不是 Bearer
    let got = seen.lock().unwrap().clone();
    assert!(
        got.iter().any(|(k, v)| k == "x-api-key" && v == "sk-a"),
        "应带 x-api-key: {got:?}"
    );
    assert!(
        got.iter()
            .any(|(k, v)| k == "anthropic-version" && !v.is_empty()),
        "应带 anthropic-version: {got:?}"
    );
}

// ---------------------------------------------------------------------------
// /v1/models 的形状覆盖、来源标注、落盘缓存与 POST /_refresh_models
// ---------------------------------------------------------------------------

/// `?shape=` 能覆盖头部启发式，双向都成立。
#[tokio::test]
async fn shape_query_param_overrides_header_heuristic() {
    let (port, _caps) = spawn_entry(sample_services()).await;
    let base = format!("http://127.0.0.1:{port}/v1/models");
    let client = reqwest::Client::new();

    // 只带 x-api-key → 默认 Anthropic 形状（Claude Code）
    let v: Value = client
        .get(&base)
        .header("x-api-key", "sk-x")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(v.get("has_more").is_some(), "默认应是 Anthropic 形状: {v}");

    // 同一个请求 + ?shape=openai → 翻成 OpenAI 形状
    let v: Value = client
        .get(format!("{base}?shape=openai"))
        .header("x-api-key", "sk-x")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(v["object"], "list", "?shape=openai 应覆盖启发式: {v}");
    assert!(
        v["data"][0].get("type").is_none(),
        "OpenAI 条目不该有 type: {v}"
    );

    // 反向：Bearer（OpenAI 形状）+ ?shape=anthropic
    let v: Value = client
        .get(format!("{base}?shape=anthropic"))
        .bearer_auth("sk-x")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(
        v["data"][0]["type"], "model",
        "?shape=anthropic 应覆盖: {v}"
    );
    assert_eq!(v["has_more"], false);
}

/// /v1/models 顶层带 catalog 来源标注。
#[tokio::test]
async fn models_listing_carries_catalog_provenance() {
    let port = spawn_models_stub(r#"{"data":[{"id":"m-a"}]}"#).await;
    let cfg = json!({
        "auth_token": "tk",
        "accounts": [
            {"id": "acc-ok", "name": "ok", "api_key": "k",
             "openai_url": format!("http://127.0.0.1:{port}/v1")},
            {"id": "acc-bad", "name": "bad", "api_key": "k",
             "openai_url": "http://127.0.0.1:1/v1"},
        ],
        "entry": {"enabled": true, "port": 19031, "accounts": ["acc-ok", "acc-bad"]},
        "services": [
            {"id": "svc-ok", "comment": "ok", "account": "acc-ok",
             "listen_address": 11561, "model": "ok-main", "override_model": false},
            {"id": "svc-bad", "comment": "bad", "account": "acc-bad",
             "listen_address": 11562, "model": "bad-main", "override_model": false},
        ],
    });
    let (_dir, app) = entry_app_from_config(cfg).await;
    let router = crate::entry::build_router(app);
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
        .await
        .unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        axum::serve(listener, router).await.unwrap();
    });
    let v: Value = reqwest::Client::new()
        .get(format!("http://127.0.0.1:{port}/v1/models"))
        .bearer_auth("tk")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let cat = &v["catalog"];
    assert_eq!(cat["source"], "degraded", "有账号拉取失败要自报家门: {v}");
    assert_eq!(cat["stale"], true);
    assert_eq!(cat["failed_accounts"], json!(["bad"]), "{v}");
    assert_eq!(cat["names"], v["data"].as_array().unwrap().len(), "{v}");
    // 降级时也带 fetched_at（最近一次拉取尝试的时间）。
    assert!(
        cat["fetched_at"].as_str().is_some_and(|s| !s.is_empty()),
        "要标注拉取时间: {v}"
    );
}

/// 落盘缓存兜底：上游全挂也能沿用上次的名字。
#[tokio::test]
async fn disk_cache_keeps_names_when_upstream_is_down() {
    let cache_dir = tempfile::tempdir().unwrap();
    let cache_file = cache_dir.path().join("models-cache.json");
    std::fs::write(
        &cache_file,
        json!({
            "version": 1,
            "saved_at": "2026-01-01T00:00:00Z",
            "accounts": {"acc-1": ["cached-a", "cached-b"]},
        })
        .to_string(),
    )
    .unwrap();
    // 上游完全不可达
    let mut a = acct_entry("acc-1", "solo");
    a.openai_url = "http://127.0.0.1:1/v1".to_string();
    let out = crate::entry::fetch_upstream_names_with_cache(
        &[a],
        Duration::from_millis(500),
        &o2a_config::ProxySettings::default(),
        Some(cache_file.as_path()),
    )
    .await;
    assert_eq!(
        out.names.get("acc-1").cloned().unwrap_or_default(),
        vec!["cached-a".to_string(), "cached-b".to_string()],
        "缓存里的名字要顶上"
    );
    assert_eq!(out.cached, vec!["solo".to_string()], "要记下谁用了缓存");
    assert!(out.failed.is_empty(), "补上了就不算失败: {:?}", out.failed);
    assert!(out.failed_keys.is_empty());
}

/// 全失败不写盘，避免清空旧名单。
#[tokio::test]
async fn disk_cache_is_not_clobbered_when_every_fetch_fails() {
    let cache_dir = tempfile::tempdir().unwrap();
    let cache_file = cache_dir.path().join("models-cache.json");
    let original = json!({
        "version": 1,
        "accounts": {"acc-1": ["keep-me"]},
    })
    .to_string();
    std::fs::write(&cache_file, &original).unwrap();
    let mut a = acct_entry("acc-1", "solo");
    a.openai_url = "http://127.0.0.1:1/v1".to_string();
    let _ = crate::entry::fetch_upstream_names_with_cache(
        &[a],
        Duration::from_millis(500),
        &o2a_config::ProxySettings::default(),
        Some(cache_file.as_path()),
    )
    .await;
    let after: Value =
        serde_json::from_str(&std::fs::read_to_string(&cache_file).unwrap()).unwrap();
    assert_eq!(
        after["accounts"]["acc-1"],
        json!(["keep-me"]),
        "全失败时不得覆写缓存: {after}"
    );
}

/// 同时观察上游实际收到的请求和入口的名字表，避免只是在 UI 里隐藏未勾选的账号。
#[tokio::test]
async fn entry_probes_only_selected_accounts_even_when_an_old_refresh_finishes_late() {
    let calls = Arc::new(Mutex::new(Vec::<String>::new()));
    let waiting = Arc::new(tokio::sync::Notify::new());
    let release = Arc::new(tokio::sync::Notify::new());
    let stub = axum::Router::new().fallback({
        let (calls, waiting, release) = (calls.clone(), waiting.clone(), release.clone());
        move |uri: axum::http::Uri| {
            let (calls, waiting, release) = (calls.clone(), waiting.clone(), release.clone());
            async move {
                let account = uri.path().split('/').nth(1).unwrap().to_string();
                let number = {
                    let mut log = calls.lock().unwrap();
                    log.push(account.clone());
                    log.len()
                };
                // 第三次是刻意延迟的旧名单刷新，等新账号完成热重载再放行。
                if number == 3 {
                    waiting.notify_one();
                    release.notified().await;
                }
                axum::Json(json!({"data":[{"id":format!("model-{account}")}]}))
            }
        }
    });
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
        .await
        .unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, stub).await.unwrap() });
    let mut cfg = json!({
        "accounts":[
            {"id":"first","name":"chosen","api_key":"k","openai_url":format!("http://{addr}/first/v1")},
            {"id":"chosen","name":"second","api_key":"k","openai_url":format!("http://{addr}/second/v1")}
        ],
        "services":[
            {"kind":"entry","id":"svc-entry","enabled":true,"listen_address":19032,
             "members":["chosen"],"providers":{"unused":"first"}},
            {"id":"svc-other","account":"first","comment":"hidden","listen_address":19132,
             "override_model":false,"model":"other-only"}
        ]
    });
    let (dir, app) = entry_app_from_config(cfg.clone()).await;
    assert_eq!(app.state().candidates, ["model-second"]);
    assert_eq!(app.state().upstream_total, 1);
    app.refresh_models().await.unwrap();
    assert_eq!(*calls.lock().unwrap(), ["second", "second"]);

    let old_refresh = tokio::spawn({
        let app = app.clone();
        async move { app.refresh_models().await }
    });
    tokio::time::timeout(Duration::from_secs(3), waiting.notified())
        .await
        .unwrap();
    cfg["services"][0]["members"] = json!(["first"]);
    std::fs::write(dir.path().join("config.json"), cfg.to_string()).unwrap();
    // 新名单尚未装载，单独刷新应拒绝串用新旧账号，并且不打任何上游。
    assert!(app.refresh_models().await.is_err());
    assert_eq!(calls.lock().unwrap().len(), 3);
    app.reload().await.unwrap();
    release.notify_one();
    assert!(old_refresh.await.unwrap().is_err());
    assert_eq!(
        *calls.lock().unwrap(),
        ["second", "second", "second", "first"]
    );
    let live = app.state();
    assert!(live.candidates.iter().any(|n| n == "model-first"));
    assert!(!live.candidates.iter().any(|n| n == "model-second"));
}

/// `POST /_refresh_models`：不重读服务配置、只重拉上游名字，新名字立刻进 /v1/models。
#[tokio::test]
async fn refresh_models_endpoint_rereads_upstream_names_only() {
    // 桩里的名字可在两次请求之间变化（模拟上游新上模型）
    let list: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(vec!["old-model".to_string()]));
    let list_h = list.clone();
    let stub = axum::Router::new().route(
        "/v1/models",
        axum::routing::get(move || {
            let list = list_h.clone();
            async move {
                let items: Vec<Value> = list
                    .lock()
                    .unwrap()
                    .iter()
                    .map(|m| json!({"id": m}))
                    .collect();
                axum::Json(json!({"data": items}))
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
        .await
        .unwrap();
    let stub_port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        axum::serve(listener, stub).await.unwrap();
    });

    let (_dir, app) = entry_app_from_config(json!({
        "auth_token": "tk",
        "accounts": [{"id": "acc-1", "name": "a1", "api_key": "k",
                      "openai_url": format!("http://127.0.0.1:{stub_port}/v1")}],
        "entry": {"enabled": true, "port": 19032, "accounts": ["acc-1"]},
        "services": [
            {"id": "svc-a", "comment": "a", "account": "acc-1",
             "listen_address": 11563, "model": "", "override_model": false},
        ],
    }))
    .await;
    let before: Vec<String> = app.state().candidates.clone();
    assert!(before.contains(&"old-model".to_string()), "{before:?}");

    // 上游改名
    *list.lock().unwrap() = vec!["new-model".to_string()];

    let router = crate::entry::build_router(app.clone());
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
        .await
        .unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        axum::serve(listener, router).await.unwrap();
    });
    let resp = reqwest::Client::new()
        .post(format!("http://127.0.0.1:{port}/_refresh_models"))
        .bearer_auth("tk")
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let v: Value = resp.json().await.unwrap();
    assert_eq!(v["status"], "refreshed", "{v}");

    let after: Vec<String> = app.state().candidates.clone();
    assert!(
        after.contains(&"new-model".to_string()),
        "新名字要进来: {after:?}"
    );
    assert!(
        !after.contains(&"old-model".to_string()),
        "旧名字要消失: {after:?}"
    );
}

/// `POST /_refresh_models` 需要凭证：不能给未授权者一个「打上游」的免费开关。
#[tokio::test]
async fn refresh_models_requires_token() {
    let (_dir, app) = entry_app_from_config(json!({
        "auth_token": "tk",
        "accounts": [{"id": "acc-1", "name": "a1", "api_key": "k",
                      "openai_url": "http://127.0.0.1:1/v1"}],
        "entry": {"enabled": true, "port": 19033, "accounts": ["acc-1"]},
        "services": [],
    }))
    .await;
    let router = crate::entry::build_router(app);
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
        .await
        .unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        axum::serve(listener, router).await.unwrap();
    });
    let resp = reqwest::Client::new()
        .post(format!("http://127.0.0.1:{port}/_refresh_models"))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
}

// ---------------------------------------------------------------------------
// 视频 / 音频入口 e2e：全部用本地 mock 上游，不调用真实模型
// ---------------------------------------------------------------------------

fn multipart_body(
    boundary: &str,
    fields: &[(&str, &str)],
    file: (&str, &str, &str, &[u8]),
) -> Vec<u8> {
    let mut out = Vec::new();
    for (name, value) in fields {
        out.extend_from_slice(
            format!(
                "--{boundary}\r\nContent-Disposition: form-data; name=\"{name}\"\r\n\r\n{value}\r\n"
            )
            .as_bytes(),
        );
    }
    let (name, filename, content_type, data) = file;
    out.extend_from_slice(
        format!(
            "--{boundary}\r\nContent-Disposition: form-data; name=\"{name}\"; filename=\"{filename}\"\r\nContent-Type: {content_type}\r\n\r\n"
        )
        .as_bytes(),
    );
    out.extend_from_slice(data);
    out.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());
    out
}

type VideoCapture = Arc<Mutex<Vec<(String, Value, Option<String>)>>>;
type MultipartCapture = Arc<Mutex<Vec<(String, Vec<u8>)>>>;

#[tokio::test]
async fn e2e_video_create_get_and_content_round_trip() {
    use axum::routing::{get, post};

    let seen: Arc<Mutex<Vec<(String, String)>>> = Arc::new(Mutex::new(Vec::new()));
    let s_create = seen.clone();
    let s_get = seen.clone();
    let s_content = seen.clone();
    let app = axum::Router::new()
        .route(
            "/v1/videos",
            post(move |req: axum::extract::Request| {
                let s = s_create.clone();
                async move {
                    let method = req.method().as_str().to_string();
                    let path = req.uri().path().to_string();
                    let body = axum::body::to_bytes(req.into_body(), 1 << 20)
                        .await
                        .unwrap_or_default();
                    let payload: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
                    s.lock().unwrap().push((method, path));
                    let resp = json!({
                        "id": "vid-1",
                        "object": "video",
                        "model": payload["model"],
                        "status": "queued",
                        "progress": 0,
                        "created_at": 1700000000,
                        "size": payload["size"],
                        "seconds": payload["seconds"],
                        "quality": "standard",
                    });
                    axum::response::Response::builder()
                        .status(StatusCode::OK)
                        .header("content-type", "application/json")
                        .body(axum::body::Body::from(resp.to_string()))
                        .unwrap()
                }
            }),
        )
        .route(
            "/v1/videos/{id}",
            get(move |req: axum::extract::Request| {
                let s = s_get.clone();
                async move {
                    let method = req.method().as_str().to_string();
                    let path = req.uri().path().to_string();
                    s.lock().unwrap().push((method, path));
                    let resp = json!({
                        "id": "vid-1",
                        "object": "video",
                        "model": "video-model",
                        "status": "completed",
                        "progress": 100,
                        "created_at": 1700000000,
                        "completed_at": 1700000010,
                        "size": "1280x720",
                        "seconds": "8",
                        "quality": "standard",
                    });
                    axum::response::Response::builder()
                        .status(StatusCode::OK)
                        .header("content-type", "application/json")
                        .body(axum::body::Body::from(resp.to_string()))
                        .unwrap()
                }
            }),
        )
        .route(
            "/v1/videos/{id}/content",
            get(move |req: axum::extract::Request| {
                let s = s_content.clone();
                async move {
                    let method = req.method().as_str().to_string();
                    let path = req.uri().path().to_string();
                    s.lock().unwrap().push((method, path));
                    axum::response::Response::builder()
                        .status(StatusCode::OK)
                        .header("content-type", "video/mp4")
                        .body(axum::body::Body::from(b"VIDEOBYTES".to_vec()))
                        .unwrap()
                }
            }),
        );

    let base = crate::testutil::serve_router(app).await;
    let mut vid = svc("svc-vid", "vid", "video-model", false, vec![], vec![]);
    vid.api = Some(OpenaiApi::OpenaiVideos);
    vid.upstream_api = UpstreamApi::OpenaiVideos;
    vid.account.video_url = format!("{base}/v1/videos");
    let (port, _) = spawn_entry(vec![vid]).await;

    let resp = post_entry(
        port,
        "/v1/videos",
        &json!({
            "model": "video-model",
            "prompt": "a sunrise",
            "seconds": "8",
            "size": "1280x720",
        }),
        None,
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    let created: Value = resp.json().await.unwrap();
    let id = created["id"].as_str().unwrap().to_string();
    assert_eq!(id, "svc-vid__o2a__vid-1");
    assert_eq!(created["object"], "video");
    assert_eq!(created["model"], "video-model");
    assert_eq!(created["status"], "queued");

    let got = reqwest::get(format!("http://127.0.0.1:{port}/v1/videos/{id}"))
        .await
        .unwrap();
    assert_eq!(got.status(), StatusCode::OK);
    let got_json: Value = got.json().await.unwrap();
    assert_eq!(got_json["id"], id);
    assert_eq!(got_json["status"], "completed");
    assert_eq!(got_json["progress"], 100);

    let content = reqwest::get(format!("http://127.0.0.1:{port}/v1/videos/{id}/content"))
        .await
        .unwrap();
    assert_eq!(content.status(), StatusCode::OK);
    assert_eq!(
        content
            .headers()
            .get("content-type")
            .and_then(|v| v.to_str().ok()),
        Some("video/mp4")
    );
    assert_eq!(&content.bytes().await.unwrap()[..], b"VIDEOBYTES");

    assert_eq!(
        *seen.lock().unwrap(),
        vec![
            ("POST".to_string(), "/v1/videos".to_string()),
            ("GET".to_string(), "/v1/videos/vid-1".to_string()),
            ("GET".to_string(), "/v1/videos/vid-1/content".to_string()),
        ]
    );
}

#[tokio::test]
async fn e2e_videos_dashscope_native_create_and_poll() {
    use axum::routing::{get, post};

    let captured: VideoCapture = Arc::new(Mutex::new(Vec::new()));
    let c_post = captured.clone();
    let c_get = captured.clone();
    let app = axum::Router::new()
        .route(
            "/api/v1/services/aigc/video-generation/video-synthesis",
            post(move |req: axum::extract::Request| {
                let c = c_post.clone();
                async move {
                    let path = req.uri().path().to_string();
                    let async_header = req
                        .headers()
                        .get("x-dashscope-async")
                        .and_then(|v| v.to_str().ok())
                        .map(str::to_string);
                    let body = axum::body::to_bytes(req.into_body(), 1 << 20)
                        .await
                        .unwrap_or_default();
                    let payload: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
                    c.lock().unwrap().push((path, payload, async_header));
                    let resp = json!({
                        "output": {"task_id": "task-7", "task_status": "PENDING"},
                        "request_id": "req-1",
                    });
                    axum::response::Response::builder()
                        .status(StatusCode::OK)
                        .header("content-type", "application/json")
                        .body(axum::body::Body::from(resp.to_string()))
                        .unwrap()
                }
            }),
        )
        .route(
            "/api/v1/tasks/task-7",
            get(move |req: axum::extract::Request| {
                let c = c_get.clone();
                async move {
                    let path = req.uri().path().to_string();
                    c.lock().unwrap().push((path, Value::Null, None));
                    let resp = json!({
                        "output": {
                            "task_id": "task-7",
                            "task_status": "SUCCEEDED",
                            "video_url": "http://example.invalid/v.mp4",
                            "submit_time": "2026-12-21 10:00:00",
                            "end_time": "2026-12-21 10:01:00",
                            "duration": 8,
                        },
                        "request_id": "req-1",
                    });
                    axum::response::Response::builder()
                        .status(StatusCode::OK)
                        .header("content-type", "application/json")
                        .body(axum::body::Body::from(resp.to_string()))
                        .unwrap()
                }
            }),
        );

    let base = crate::testutil::serve_router(app).await;
    let mut vid = svc("svc-vid", "vid", "video-model", false, vec![], vec![]);
    vid.api = Some(OpenaiApi::OpenaiVideos);
    vid.upstream_api = UpstreamApi::DashscopeVideos;
    vid.account.video_url = format!("{base}/api/v1/services/aigc/video-generation/video-synthesis");
    let (port, _) = spawn_entry(vec![vid]).await;

    let resp = post_entry(
        port,
        "/v1/videos",
        &json!({
            "model": "video-model",
            "prompt": "a sunrise",
            "seconds": "8",
            "size": "1280x720",
        }),
        None,
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    let created: Value = resp.json().await.unwrap();
    let id = created["id"].as_str().unwrap().to_string();
    assert_eq!(id, "svc-vid__o2a__task-7");
    assert_eq!(created["object"], "video");
    assert_eq!(created["status"], "queued");

    {
        let caps = captured.lock().unwrap();
        let (_, payload, async_header) = &caps[0];
        assert_eq!(async_header.as_deref(), Some("enable"));
        assert_eq!(payload["model"], "video-model");
        assert_eq!(payload["input"]["prompt"], "a sunrise");
        assert_eq!(payload["parameters"]["duration"], 8);
        assert_eq!(payload["parameters"]["ratio"], "16:9");
        assert_eq!(payload["parameters"]["resolution"], "720P");
    }

    let got = reqwest::get(format!("http://127.0.0.1:{port}/v1/videos/{id}"))
        .await
        .unwrap();
    assert_eq!(got.status(), StatusCode::OK);
    let got_json: Value = got.json().await.unwrap();
    assert_eq!(got_json["id"], id);
    assert_eq!(got_json["status"], "completed");
    assert_eq!(got_json["progress"], 100);
    assert_eq!(got_json["video_url"], "http://example.invalid/v.mp4");
    assert_eq!(got_json["seconds"], "8");
}

#[tokio::test]
async fn e2e_audio_speech_openai_passthrough() {
    use axum::routing::post;

    let captured: Arc<Mutex<Vec<Value>>> = Arc::new(Mutex::new(Vec::new()));
    let cap = captured.clone();
    let app = axum::Router::new().route(
        "/v1/audio/speech",
        post(move |req: axum::extract::Request| {
            let cap = cap.clone();
            async move {
                let body = axum::body::to_bytes(req.into_body(), 1 << 20)
                    .await
                    .unwrap_or_default();
                let payload: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
                cap.lock().unwrap().push(payload);
                axum::response::Response::builder()
                    .status(StatusCode::OK)
                    .header("content-type", "audio/mpeg")
                    .body(axum::body::Body::from(b"AUDIO".to_vec()))
                    .unwrap()
            }
        }),
    );
    let base = crate::testutil::serve_router(app).await;
    let mut au = svc("svc-aud", "aud", "tts-model", false, vec![], vec![]);
    au.api = Some(OpenaiApi::OpenaiAudio);
    au.upstream_api = UpstreamApi::OpenaiAudio;
    au.account.speech_url = format!("{base}/v1/audio/speech");
    let (port, _) = spawn_entry(vec![au]).await;

    let resp = post_entry(
        port,
        "/v1/audio/speech",
        &json!({"model": "tts-model", "input": "hello", "voice": "alloy"}),
        None,
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(
        resp.headers()
            .get("content-type")
            .and_then(|v| v.to_str().ok()),
        Some("audio/mpeg")
    );
    assert_eq!(&resp.bytes().await.unwrap()[..], b"AUDIO");
    assert_eq!(captured.lock().unwrap()[0]["input"], "hello");
    assert_eq!(captured.lock().unwrap()[0]["voice"], "alloy");
}

#[tokio::test]
async fn e2e_audio_speech_dashscope_tts_downloads_url() {
    use axum::routing::post;

    let captured: Arc<Mutex<Vec<Value>>> = Arc::new(Mutex::new(Vec::new()));
    let cap = captured.clone();
    let app = axum::Router::new()
        .route(
            "/api/v1/services/audio/tts/SpeechSynthesizer",
            post(move |req: axum::extract::Request| {
                let cap = cap.clone();
                async move {
                    let host = req
                        .headers()
                        .get("host")
                        .and_then(|v| v.to_str().ok())
                        .unwrap_or("")
                        .to_string();
                    let body = axum::body::to_bytes(req.into_body(), 1 << 20)
                        .await
                        .unwrap_or_default();
                    let payload: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
                    cap.lock().unwrap().push(payload);
                    let resp = json!({
                        "output": {"audio": {"url": format!("http://{host}/files/speech.wav")}},
                        "request_id": "r-1",
                    });
                    axum::response::Response::builder()
                        .status(StatusCode::OK)
                        .header("content-type", "application/json")
                        .body(axum::body::Body::from(resp.to_string()))
                        .unwrap()
                }
            }),
        )
        .route(
            "/files/speech.wav",
            axum::routing::get(move || async move {
                axum::response::Response::builder()
                    .status(StatusCode::OK)
                    .header("content-type", "audio/wav")
                    .body(axum::body::Body::from(b"TTSBYTES".to_vec()))
                    .unwrap()
            }),
        );
    let base = crate::testutil::serve_router(app).await;
    let mut au = svc("svc-tts", "tts", "tts-model", false, vec![], vec![]);
    au.api = Some(OpenaiApi::OpenaiAudio);
    au.upstream_api = UpstreamApi::DashscopeAudio;
    au.account.speech_url = format!("{base}/api/v1/services/audio/tts/SpeechSynthesizer");
    let (port, _) = spawn_entry(vec![au]).await;

    let resp = post_entry(
        port,
        "/v1/audio/speech",
        &json!({
            "model": "tts-model",
            "input": "你好",
            "voice": "Cherry",
            "response_format": "wav",
            "instructions": "calm",
            "speed": 1.2,
        }),
        None,
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(
        resp.headers()
            .get("content-type")
            .and_then(|v| v.to_str().ok()),
        Some("audio/wav")
    );
    assert_eq!(&resp.bytes().await.unwrap()[..], b"TTSBYTES");
    let caps = captured.lock().unwrap();
    assert_eq!(caps[0]["model"], "tts-model");
    assert_eq!(caps[0]["input"]["text"], "你好");
    assert_eq!(caps[0]["input"]["voice"], "Cherry");
    assert_eq!(caps[0]["input"]["format"], "wav");
    assert_eq!(caps[0]["input"]["instruction"], "calm");
    assert_eq!(caps[0]["input"]["rate"], 1.2);
}

#[tokio::test]
async fn e2e_audio_transcription_dashscope_multipart_conversion() {
    use axum::routing::post;

    let captured: Arc<Mutex<Vec<Value>>> = Arc::new(Mutex::new(Vec::new()));
    let cap = captured.clone();
    let app = axum::Router::new().route(
        "/api/v1/services/aigc/multimodal-generation/generation",
        post(move |req: axum::extract::Request| {
            let cap = cap.clone();
            async move {
                let body = axum::body::to_bytes(req.into_body(), 1 << 20)
                    .await
                    .unwrap_or_default();
                let payload: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
                cap.lock().unwrap().push(payload);
                let resp = json!({
                    "output": {
                        "text": "你好世界",
                        "sentence": {
                            "begin_time": 0,
                            "end_time": 1500,
                            "text": "你好世界",
                            "words": [
                                {"begin_time": 0, "end_time": 700, "text": "你好"},
                                {"begin_time": 700, "end_time": 1500, "text": "世界"}
                            ]
                        }
                    },
                    "usage": {"duration": 1.5, "input_tokens": 10, "output_tokens": 5, "total_tokens": 15},
                    "request_id": "r-1",
                });
                axum::response::Response::builder()
                    .status(StatusCode::OK)
                    .header("content-type", "application/json")
                    .body(axum::body::Body::from(resp.to_string()))
                    .unwrap()
            }
        }),
    );
    let base = crate::testutil::serve_router(app).await;
    let mut au = svc("svc-asr", "asr", "asr-model", false, vec![], vec![]);
    au.api = Some(OpenaiApi::OpenaiAudio);
    au.upstream_api = UpstreamApi::DashscopeAudio;
    au.account.transcription_url =
        format!("{base}/api/v1/services/aigc/multimodal-generation/generation");
    let (port, _) = spawn_entry(vec![au]).await;

    let boundary = "----o2aAudioBoundary";
    let body = multipart_body(
        boundary,
        &[
            ("model", "asr-model"),
            ("response_format", "json"),
            ("prompt", "上下文"),
            ("language", "zh"),
            ("sample_rate", "16000"),
        ],
        ("file", "clip.wav", "audio/wav", b"RIFFDATA"),
    );
    let resp = reqwest::Client::new()
        .post(format!("http://127.0.0.1:{port}/v1/audio/transcriptions"))
        .header(
            "content-type",
            format!("multipart/form-data; boundary={boundary}"),
        )
        .body(body)
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let value: Value = resp.json().await.unwrap();
    assert_eq!(value["text"], "你好世界");

    {
        let caps = captured.lock().unwrap();
        let req = &caps[0];
        assert_eq!(req["model"], "asr-model");
        assert_eq!(
            req["input"]["messages"][0]["content"][0]["type"],
            "input_audio"
        );
        let data = req["input"]["messages"][0]["content"][0]["input_audio"]["data"]
            .as_str()
            .unwrap_or("");
        assert!(data.starts_with("data:audio/wav;base64,"), "{data}");
        assert_eq!(req["parameters"]["format"], "wav");
        assert_eq!(req["parameters"]["sample_rate"], "16000");
        assert_eq!(req["parameters"]["language"], "zh");
        assert_eq!(req["input"]["messages"][0]["content"][1]["text"], "上下文");
    }

    let boundary2 = "----o2aAudioText";
    let body2 = multipart_body(
        boundary2,
        &[("model", "asr-model"), ("response_format", "text")],
        ("file", "clip.wav", "audio/wav", b"RIFFDATA"),
    );
    let resp2 = reqwest::Client::new()
        .post(format!("http://127.0.0.1:{port}/v1/audio/transcriptions"))
        .header(
            "content-type",
            format!("multipart/form-data; boundary={boundary2}"),
        )
        .body(body2)
        .send()
        .await
        .unwrap();
    assert_eq!(resp2.status(), StatusCode::OK);
    assert_eq!(resp2.text().await.unwrap(), "你好世界");
}

#[tokio::test]
async fn e2e_audio_transcription_openai_passthrough_keeps_multipart() {
    use axum::routing::post;

    let captured: MultipartCapture = Arc::new(Mutex::new(Vec::new()));
    let cap = captured.clone();
    let app = axum::Router::new().route(
        "/v1/audio/transcriptions",
        post(move |req: axum::extract::Request| {
            let cap = cap.clone();
            async move {
                let ct = req
                    .headers()
                    .get("content-type")
                    .and_then(|v| v.to_str().ok())
                    .unwrap_or("")
                    .to_string();
                let body = axum::body::to_bytes(req.into_body(), 1 << 20)
                    .await
                    .unwrap_or_default();
                cap.lock().unwrap().push((ct, body.to_vec()));
                axum::response::Response::builder()
                    .status(StatusCode::OK)
                    .header("content-type", "application/json")
                    .body(axum::body::Body::from(r#"{"text":"hi"}"#))
                    .unwrap()
            }
        }),
    );
    let base = crate::testutil::serve_router(app).await;
    let mut au = svc("svc-asr", "asr", "asr-model", false, vec![], vec![]);
    au.api = Some(OpenaiApi::OpenaiAudio);
    au.upstream_api = UpstreamApi::OpenaiAudio;
    au.account.transcription_url = format!("{base}/v1/audio/transcriptions");
    let (port, _) = spawn_entry(vec![au]).await;

    let boundary = "----o2aPassThrough";
    let body = multipart_body(
        boundary,
        &[("model", "asr-model")],
        ("file", "clip.wav", "audio/wav", b"RIFFDATA"),
    );
    let resp = reqwest::Client::new()
        .post(format!("http://127.0.0.1:{port}/v1/audio/transcriptions"))
        .header(
            "content-type",
            format!("multipart/form-data; boundary={boundary}"),
        )
        .body(body.clone())
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let value: Value = resp.json().await.unwrap();
    assert_eq!(value["text"], "hi");
    let caps = captured.lock().unwrap();
    assert_eq!(caps.len(), 1);
    assert!(caps[0].0.contains("multipart/form-data"), "{}", caps[0].0);
    assert!(caps[0].0.contains(boundary));
    assert_eq!(caps[0].1, body, "OpenAI 透传应保持原始 multipart 字节");
}
