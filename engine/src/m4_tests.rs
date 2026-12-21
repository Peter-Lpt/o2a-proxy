//! M4 契约测试：codex（responses→chat / chat 透传 / passthrough 错误）与
//! direct（流式透传 + usage 抓取）+ stats 接线。

use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::http::StatusCode;
use axum::response::Response;
use serde_json::{json, Value};

use crate::handlers::build_router;
use crate::proxy::StatsMeta;
use crate::state::ServiceState;
use crate::testutil::{
    data_line, parse_sse, service_fixture, spawn_mock, spawn_service, spawn_service_with_sink,
    CapturingSink,
};
use o2a_config::{ClientKind, ModelsMap, OpenaiApi, PricingMode, UpstreamApi};

// ---------------------------------------------------------------------------
// 夹具：mock 上游（chat / responses / anthropic 三路由）+ 测试服务
// ---------------------------------------------------------------------------

fn service(
    id: &str,
    client: ClientKind,
    api: Option<OpenaiApi>,
    openai_url: String,
    anthropic_url: String,
) -> o2a_config::Service {
    service_fixture(id, client, api, openai_url, anthropic_url)
}

// ---------------------------------------------------------------------------
// codex：responses → chat 转换流式
// ---------------------------------------------------------------------------

#[tokio::test]
async fn codex_responses_to_chat_stream_event_sequence() {
    let lines = vec![
        data_line(&json!({"id": "chat-1", "model": "m-main",
                          "choices": [{"delta": {"content": "Hi"}, "finish_reason": null}]})),
        data_line(&json!({"choices": [{"delta": {}, "finish_reason": "stop"}]})),
        // usage 尾块（choices 空）：completed 的 usage 必须取到它
        data_line(&json!({"choices": [], "usage": {"prompt_tokens": 10, "completion_tokens": 5}})),
        "data: [DONE]\n\n".to_string(),
    ];
    let mock = spawn_mock(200, lines, None, Duration::from_millis(5)).await;
    let mut svc = service(
        "svc-cx",
        ClientKind::Openai,
        Some(OpenaiApi::OpenaiResponses),
        format!("{}/v1/chat/completions", mock.addr),
        String::new(),
    );
    svc.upstream_api = UpstreamApi::OpenaiCompletions;
    let (port, _st) = spawn_service(svc).await;

    let resp = reqwest::Client::new()
        .post(format!("http://127.0.0.1:{port}/v1/responses"))
        .json(&json!({"model": "x", "input": "hi", "stream": true}))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status().as_u16(), 200);
    let events = parse_sse(&resp.text().await.unwrap());
    let types: Vec<&str> = events.iter().map(|(t, _)| t.as_str()).collect();
    assert_eq!(
        types,
        vec![
            "response.created",
            "response.output_item.added", // message item
            "response.content_part.added",
            "response.output_text.delta", // "Hi"
            // finish_reason：done 事件（不发射 completed）
            "response.output_text.done",
            "response.content_part.done",
            "response.output_item.done",
            // [DONE]：response.completed（usage 尾块已到达）
            "response.completed",
        ]
    );
    let completed = events
        .iter()
        .find(|(t, _)| t == "response.completed")
        .unwrap();
    assert_eq!(completed.1["response"]["status"], "completed");
    assert_eq!(completed.1["response"]["usage"]["input_tokens"], 10);
    assert_eq!(completed.1["response"]["usage"]["output_tokens"], 5);
    // 上游请求体：model 覆盖 + input 转 messages
    let captured = mock.captured.lock().unwrap();
    let (_, body) = &captured[0];
    assert_eq!(body["model"], "m-main");
    assert_eq!(body["messages"][0]["role"], "user");
    assert_eq!(body["messages"][0]["content"], "hi");
    assert!(body["stream_options"]["include_usage"].as_bool().unwrap());
}

#[tokio::test]
async fn codex_chat_input_stream_passthrough_raw() {
    let lines = vec![
        "event: ping\n\n".to_string(), // 非 data 行原样透传
        data_line(
            &json!({"id": "c1", "choices": [{"delta": {"content": "hey"}, "finish_reason": null}]}),
        ),
        "data: [DONE]\n\n".to_string(),
    ];
    let mock = spawn_mock(200, lines, None, Duration::from_millis(5)).await;
    // legacy 路径：api 未声明 + client=openai → codex → Chat 入走 _responses_to_chat 直通分支
    let svc = service(
        "svc-legacy",
        ClientKind::Openai,
        None,
        format!("{}/v1/chat/completions", mock.addr),
        String::new(),
    );
    let (port, _st) = spawn_service(svc).await;

    let resp = reqwest::Client::new()
        .post(format!("http://127.0.0.1:{port}/chat/completions"))
        .json(
            &json!({"model": "x", "messages": [{"role": "user", "content": "yo"}], "stream": true}),
        )
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status().as_u16(), 200);
    let text = resp.text().await.unwrap();
    // 原样透传（含非 data 行 event: ping）
    assert!(text.contains("event: ping"));
    assert!(text.contains("\"content\":\"hey\""));
    assert!(text.ends_with('\n'));
    // legacy Chat 入：服务声明了 max_tokens（fixture 为 4096）时缺省补齐 + model 覆盖
    let captured = mock.captured.lock().unwrap();
    let (_, body) = &captured[0];
    assert_eq!(body["model"], "m-main");
    assert_eq!(body["max_tokens"], 4096);
    assert_eq!(body["messages"][0]["content"], "yo");
}

#[tokio::test]
async fn passthrough_upstream_500_body_wrapped() {
    let mock = spawn_mock(
        500,
        vec![],
        Some(b"{\"e\":1}".to_vec()),
        Duration::from_millis(1),
    )
    .await;
    let svc = service(
        "svc-pt",
        ClientKind::Openai,
        Some(OpenaiApi::OpenaiCompletions),
        format!("{}/v1/chat/completions", mock.addr),
        String::new(),
    );
    let (port, _st) = spawn_service(svc).await;

    let resp = reqwest::Client::new()
        .post(format!("http://127.0.0.1:{port}/chat/completions"))
        .json(&json!({"model": "x", "messages": []}))
        .send()
        .await
        .unwrap();
    // 错误体包进 openai_error_response 外壳（status 保留）
    assert_eq!(resp.status().as_u16(), 500);
    let body: Value = resp.json().await.unwrap();
    assert_eq!(body["error"]["type"], "api_error");
    assert_eq!(body["error"]["message"], "upstream error: {\"e\":1}");
}

#[tokio::test]
async fn codex_chat_passthrough_normalizes_developer_role() {
    let mock = spawn_mock(
        200,
        vec!["data: [DONE]\n\n".to_string()],
        Some(b"{}".to_vec()),
        Duration::from_millis(1),
    )
    .await;
    let svc = service(
        "svc-nr",
        ClientKind::Openai,
        Some(OpenaiApi::OpenaiCompletions),
        format!("{}/v1/chat/completions", mock.addr),
        String::new(),
    );
    let (port, _st) = spawn_service(svc).await;

    let resp = reqwest::Client::new()
        .post(format!("http://127.0.0.1:{port}/chat/completions"))
        .json(&json!({"model": "x", "messages": [
            {"role": "developer", "content": "sys"},
            {"role": "user", "content": "u"},
        ]}))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status().as_u16(), 200);
    let captured = mock.captured.lock().unwrap();
    let (_, body) = &captured[0];
    // normalize_roles：developer → system（修改才重序列化）
    assert_eq!(body["messages"][0]["role"], "system");
    assert_eq!(body["messages"][1]["role"], "user");
    // 整包透传：不补 max_tokens（透传不重建请求体、不补字段）
    assert!(body.get("max_tokens").is_none());
}

#[tokio::test]
async fn direct_preserves_path_suffix_for_count_tokens() {
    let mock = spawn_mock(
        200,
        Vec::new(),
        Some(br#"{"input_tokens":13}"#.to_vec()),
        Duration::from_millis(1),
    )
    .await;
    let sink = Arc::new(CapturingSink(Mutex::new(Vec::new())));
    let svc = service(
        "svc-dir-ct",
        ClientKind::Anthropic,
        Some(OpenaiApi::AnthropicMessages),
        String::new(),
        format!("{}/v1/messages", mock.addr),
    );
    let (port, _st) = spawn_service_with_sink(svc, sink).await;

    let resp = reqwest::Client::new()
        .post(format!("http://127.0.0.1:{port}/v1/messages/count_tokens"))
        .json(&json!({"model": "claude-x", "messages": [{"role": "user", "content": "hi"}]}))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status().as_u16(), 200);
    assert_eq!(resp.text().await.unwrap(), r#"{"input_tokens":13}"#);
    // 同级端点必须带着后缀打到上游，而不是被截成 /v1/messages
    let captured = mock.captured.lock().unwrap();
    assert_eq!(captured.len(), 1);
    assert_eq!(captured[0].0, "/v1/messages/count_tokens");
}

// ---------------------------------------------------------------------------
// direct 路径后缀拼接（纯函数契约）
// ---------------------------------------------------------------------------

#[test]
fn path_suffix_join_rules() {
    use crate::proxy::path_suffix_join;
    // 完整端点 + 同级后缀
    assert_eq!(
        path_suffix_join("http://h/v1/messages", "/v1/messages/count_tokens").as_deref(),
        Some("http://h/v1/messages/count_tokens")
    );
    // 同路径 → 原样
    assert_eq!(
        path_suffix_join("http://h/v1/messages", "/v1/messages").as_deref(),
        Some("http://h/v1/messages")
    );
    // 基址只到 /v1 也成立
    assert_eq!(
        path_suffix_join("http://h/v1", "/v1/messages").as_deref(),
        Some("http://h/v1/messages")
    );
    // 半截匹配（/v1/mess + ages）拒绝
    assert_eq!(path_suffix_join("http://h/v1/mess", "/v1/messages"), None);
    // 不同源路径 → 不拼
    assert_eq!(
        path_suffix_join("http://h/api/v1/messages", "/v1/messages"),
        None
    );
    // 空路径 / 基址带 query → 不拼
    assert_eq!(path_suffix_join("http://h/v1/messages", ""), None);
    assert_eq!(
        path_suffix_join("http://h/v1/messages?a=1", "/v1/messages/x"),
        None
    );
}

// ---------------------------------------------------------------------------
// direct：透传 + usage 抓取
// ---------------------------------------------------------------------------

#[tokio::test]
async fn direct_stream_passthrough_and_usage_capture() {
    let lines = vec![
        data_line(&json!({"type": "message_start", "message": {"id": "msg_1",
                          "usage": {"input_tokens": 100, "output_tokens": 0}}})),
        data_line(&json!({"type": "content_block_delta", "index": 0,
                          "delta": {"type": "text_delta", "text": "hello"}})),
        data_line(&json!({"type": "message_delta",
                          "delta": {"stop_reason": "end_turn"},
                          "usage": {"output_tokens": 5}})),
        data_line(&json!({"type": "message_stop"})),
    ];
    let mock = spawn_mock(200, lines, None, Duration::from_millis(5)).await;
    let sink = Arc::new(CapturingSink(Mutex::new(Vec::new())));
    let sink_c = sink.clone();
    // anthropic 端点账号 + api=anthropic-messages → direct
    let mut svc = service(
        "svc-dir",
        ClientKind::Anthropic,
        Some(OpenaiApi::AnthropicMessages),
        String::new(),
        format!("{}/v1/messages", mock.addr),
    );
    svc.override_model = false; // 验证请求体不被强改（max_tokens 缺省补 4096）
    let (port, st) = spawn_service_with_sink(svc, sink_c).await;

    let resp = reqwest::Client::new()
        .post(format!("http://127.0.0.1:{port}/v1/messages"))
        .header("anthropic-beta", "prompt-caching-2024-07-31")
        .json(
            &json!({"model": "claude-x", "max_tokens": 64, "stream": true,
                      "messages": [{"role": "user", "content": "hi"}]}),
        )
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status().as_u16(), 200);
    let text = resp.text().await.unwrap();
    // 事件原样透传（类型齐全、顺序一致）
    assert!(text.contains("\"type\":\"message_start\""));
    assert!(!text.contains("prompt-caching-2024-07-31")); // beta 头只进上游头，不进 body
    assert!(
        text.contains("\"stop_reason\":\"end_turn\"")
            || text.contains("\"stop_reason\": \"end_turn\"")
    );
    assert!(text.contains("\"type\":\"message_stop\""));
    // 请求体：override=false 不改 model；max_tokens 已有则保留
    {
        let captured = mock.captured.lock().unwrap();
        let (_, body) = &captured[0];
        assert_eq!(body["model"], "claude-x");
        assert_eq!(body["max_tokens"], 64);
    }
    // usage 抓取：message_start(input=100) + message_delta(output=5) 合并
    tokio::time::sleep(Duration::from_millis(80)).await;
    let recs = sink.0.lock().unwrap();
    assert_eq!(recs.len(), 1, "direct 流式应记一次统计");
    let (model, usage, err) = &recs[0];
    assert_eq!(model, "m-main"); // direct 用 service.model 记账
    assert!(err.is_none());
    assert_eq!(usage["input_tokens"], 100);
    assert_eq!(usage["output_tokens"], 5);
    // 任务状态：end_turn → final
    let snap = st.task_snapshot();
    assert_eq!(snap.last_finish, "final");
    assert!(!snap.active);
}

// ---------------------------------------------------------------------------
// stats 接线：别名反查 + upstream_model
// ---------------------------------------------------------------------------

#[tokio::test]
async fn stats_sink_alias_and_upstream_model() {
    let lines = vec![
        data_line(&json!({"id": "chat-a", "model": "m-main",
                          "choices": [{"delta": {"content": "ok"}, "finish_reason": null}]})),
        data_line(&json!({"choices": [], "usage": {"prompt_tokens": 7, "completion_tokens": 3}})),
        "data: [DONE]\n\n".to_string(),
    ];
    let mock = spawn_mock(200, lines, None, Duration::from_millis(5)).await;
    // 别名：对外名 my-alias → 上游 m-main；统计应记 my-alias
    let mut svc = service(
        "svc-alias",
        ClientKind::Anthropic,
        None,
        format!("{}/v1/chat/completions", mock.addr),
        String::new(),
    );
    svc.models_map = ModelsMap(vec![("my-alias".to_string(), "m-main".to_string())]);
    let sink = Arc::new(CapturingSink(Mutex::new(Vec::new())));
    let sink_c = sink.clone();
    let (port, _st) = spawn_service_with_sink(svc, sink_c).await;

    let resp = reqwest::Client::new()
        .post(format!("http://127.0.0.1:{port}/v1/messages"))
        .json(
            &json!({"model": "my-alias", "max_tokens": 10, "stream": true,
                      "messages": [{"role": "user", "content": "hi"}]}),
        )
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status().as_u16(), 200);
    tokio::time::sleep(Duration::from_millis(80)).await;

    let recs = sink.0.lock().unwrap();
    assert_eq!(recs.len(), 1);
    let (model, usage, _) = &recs[0];
    // sink 收到的是原始模型名（别名反查在 O2aStatsSink 内部做；NoopSink 透传）
    assert_eq!(model, "m-main");
    assert_eq!(usage["input_tokens"], 7);
    assert_eq!(usage["output_tokens"], 3);
}

// ---------------------------------------------------------------------------
// O2aStatsSink：别名反查 + upstream_model + batch（真实注册表 + 临时目录）
// ---------------------------------------------------------------------------

#[test]
fn o2a_stats_sink_writes_alias_and_upstream_model() {
    // CACHE_STATS_ENABLED 为进程级 env，m5 的 env 测试可能并发改写，串行化
    let _env = crate::m5_quota::tests::env_lock();
    let tmp = tempfile::tempdir().unwrap();
    let registry = Arc::new(o2a_stats::StatsRegistry::new(
        tmp.path().to_path_buf(),
        30,
        None,
    ));
    let sink = crate::stats_sink::O2aStatsSink { registry };
    use crate::proxy::StatsSink;

    let mut svc = service(
        "svc-o2a",
        ClientKind::Anthropic,
        None,
        String::new(),
        String::new(),
    );
    svc.account.id = "acc-o2a".into();
    svc.pricing_mode = PricingMode::Subscription; // no_cost 路径
    svc.pricing_extra = Some(serde_json::from_str(r#"{"batch": true}"#).unwrap());
    svc.models_map = ModelsMap(vec![("my-alias".to_string(), "m-main".to_string())]);

    sink.record(
        &svc,
        "m-main",
        &json!({"input_tokens": 7, "output_tokens": 3,
                "cache_read_input_tokens": 0, "cache_creation_input_tokens": 0}),
        None,
        StatsMeta {
            duration_ms: Some(12.0),
            first_token_ms: Some(5.0),
            output_tokens_per_sec: None,
            ..Default::default()
        },
    );
    // usage/error 皆空 → 短路（不写文件）
    sink.record(&svc, "m-main", &json!({}), None, StatsMeta::default());

    // 找到 JSONL 文件并校验记录
    let mut found = false;
    for entry in std::fs::read_dir(tmp.path()).unwrap().flatten() {
        let p = entry.path();
        if p.extension().and_then(|e| e.to_str()) == Some("jsonl") {
            let content = std::fs::read_to_string(&p).unwrap();
            let rec: Value = serde_json::from_str(content.lines().next().unwrap()).unwrap();
            assert_eq!(rec["model"], "my-alias", "model 记对外名（别名反查）");
            assert_eq!(rec["upstream_model"], "m-main", "upstream_model 记上游名");
            assert_eq!(rec["service_id"], "svc-o2a");
            assert_eq!(rec["duration_ms"], 12.0);
            assert_eq!(rec["first_token_ms"], 5.0);
            assert_eq!(rec["batch"], true);
            assert_eq!(rec["input_tokens"], 7);
            found = true;
        }
    }
    assert!(found, "应写入一条 JSONL 记录");
}

// ---------------------------------------------------------------------------
// Phase 2：引擎侧自动重试（retry 块 → retry_upstream 重放；千问判据表生效）
// ---------------------------------------------------------------------------

/// mock 上游：/v1/chat/completions 前 `fail_count` 次返 `error_body` 的 429，之后返 200。
async fn spawn_retry_mock(
    fail_count: usize,
    error_body: &'static str,
) -> (String, Arc<Mutex<Vec<Value>>>) {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let captured: Arc<Mutex<Vec<Value>>> = Arc::new(Mutex::new(Vec::new()));
    let count = Arc::new(AtomicUsize::new(0));
    let (captured_h, count_h) = (captured.clone(), count.clone());
    let app = axum::Router::new()
        .route(
            "/v1/chat/completions",
            axum::routing::post(move |req: axum::extract::Request| {
                let captured_h = captured_h.clone();
                let count_h = count_h.clone();
                async move {
                    let body = axum::body::to_bytes(req.into_body(), 1 << 20)
                        .await
                        .unwrap_or_default();
                    let payload: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
                    captured_h.lock().unwrap().push(payload);
                    if count_h.fetch_add(1, Ordering::SeqCst) < fail_count {
                        return Response::builder()
                            .status(StatusCode::TOO_MANY_REQUESTS)
                            .header("content-type", "application/json")
                            .body(axum::body::Body::from(error_body))
                            .unwrap();
                    }
                    Response::builder()
                        .status(StatusCode::OK)
                        .header("content-type", "application/json")
                        .body(axum::body::Body::from(
                            r#"{"id":"ok","model":"m-main","choices":[{"finish_reason":"stop","message":{"role":"assistant","content":"hi"}}]}"#,
                        ))
                        .unwrap()
                }
            }),
        )
        .with_state(());
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
        .await
        .unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    (format!("http://{addr}"), captured)
}

/// 带重试设置起被测服务。
async fn spawn_service_with_retry(
    mut svc: o2a_config::Service,
    retry: o2a_config::RetrySettings,
) -> u16 {
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
        .await
        .unwrap();
    let port = listener.local_addr().unwrap().port();
    svc.host = "127.0.0.1".into();
    svc.port = port as i64;
    let st = Arc::new(ServiceState::with_retry(svc, None, retry));
    let router = build_router(st.clone());
    tokio::spawn(async move {
        axum::serve(listener, router).await.unwrap();
    });
    port
}

const THROTTLING_BODY: &str =
    r#"{"code":"Throttling.RateQuota","message":"You have exceeded your request limit."}"#;
const BILLING_BODY: &str =
    r#"{"code":"CommodityNotPurchased","message":"Commodity has not purchased yet."}"#;
const FREE_QUOTA_BODY: &str = r#"{"code":"Throttling","message":"Free allocated quota exceeded."}"#;

fn chat_completions_payload() -> Value {
    json!({"model": "x", "messages": [{"role": "user", "content": "hi"}], "stream": false})
}

/// 重试启用：2×429（自愈型 Throttling.RateQuota）→ 200；下游拿到 200，上游收到 3 次请求。
#[tokio::test]
async fn retry_enabled_429_ratequota_then_success() {
    let (addr, captured) = spawn_retry_mock(2, THROTTLING_BODY).await;
    let svc = service(
        "svc-rt",
        ClientKind::Openai,
        Some(OpenaiApi::OpenaiCompletions),
        format!("{addr}/v1/chat/completions"),
        String::new(),
    );
    let port = spawn_service_with_retry(
        svc,
        o2a_config::RetrySettings {
            enabled: true,
            max_attempts: 3,
            base_ms: 10,
            max_ms: 50,
        },
    )
    .await;

    let resp = reqwest::Client::new()
        .post(format!("http://127.0.0.1:{port}/v1/chat/completions"))
        .json(&chat_completions_payload())
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status().as_u16(), 200, "重试后应返回成功");
    let body: Value = resp.json().await.unwrap();
    assert_eq!(body["choices"][0]["message"]["content"], "hi");
    // 2 次限流重放 + 1 次成功
    assert_eq!(captured.lock().unwrap().len(), 3, "上游应收到 2+1 次请求");
}

/// 重试预算耗尽（一直 429）：最终透传 429，上游收到 max_attempts+1 次（不无限重试）。
#[tokio::test]
async fn retry_budget_exhausted_passthrough() {
    let (addr, captured) = spawn_retry_mock(usize::MAX, THROTTLING_BODY).await;
    let svc = service(
        "svc-rt-ex",
        ClientKind::Openai,
        Some(OpenaiApi::OpenaiCompletions),
        format!("{addr}/v1/chat/completions"),
        String::new(),
    );
    let port = spawn_service_with_retry(
        svc,
        o2a_config::RetrySettings {
            enabled: true,
            max_attempts: 3,
            base_ms: 10,
            max_ms: 50,
        },
    )
    .await;

    let resp = reqwest::Client::new()
        .post(format!("http://127.0.0.1:{port}/v1/chat/completions"))
        .json(&chat_completions_payload())
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status().as_u16(), 429, "预算耗尽应透传最终 429");
    assert_eq!(
        captured.lock().unwrap().len(),
        4,
        "应重放 3 次后透传（1+3）"
    );
}

/// 计费类 429（CommodityNotPurchased）：判据表判定不可重试，一次请求即透传。
#[tokio::test]
async fn retry_enabled_billing_error_no_retry() {
    let (addr, captured) = spawn_retry_mock(usize::MAX, BILLING_BODY).await;
    let svc = service(
        "svc-rt-bill",
        ClientKind::Openai,
        Some(OpenaiApi::OpenaiCompletions),
        format!("{addr}/v1/chat/completions"),
        String::new(),
    );
    let port = spawn_service_with_retry(
        svc,
        o2a_config::RetrySettings {
            enabled: true,
            max_attempts: 3,
            base_ms: 10,
            max_ms: 50,
        },
    )
    .await;

    let resp = reqwest::Client::new()
        .post(format!("http://127.0.0.1:{port}/v1/chat/completions"))
        .json(&chat_completions_payload())
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status().as_u16(), 429);
    assert_eq!(captured.lock().unwrap().len(), 1, "计费类错误不应重试");
}

/// 免费额度耗尽（消息命中判据表「Permanent」）：不重试，即使 code 是通用 Throttling。
#[tokio::test]
async fn retry_enabled_free_quota_no_retry() {
    let (addr, captured) = spawn_retry_mock(usize::MAX, FREE_QUOTA_BODY).await;
    let svc = service(
        "svc-rt-fq",
        ClientKind::Openai,
        Some(OpenaiApi::OpenaiCompletions),
        format!("{addr}/v1/chat/completions"),
        String::new(),
    );
    let port = spawn_service_with_retry(
        svc,
        o2a_config::RetrySettings {
            enabled: true,
            max_attempts: 3,
            base_ms: 10,
            max_ms: 50,
        },
    )
    .await;

    let resp = reqwest::Client::new()
        .post(format!("http://127.0.0.1:{port}/v1/chat/completions"))
        .json(&chat_completions_payload())
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status().as_u16(), 429);
    assert_eq!(captured.lock().unwrap().len(), 1);
}

/// 未启用重试：一次请求即透传（行为与 Phase 1 一致，不触发任何重放）。
#[tokio::test]
async fn retry_disabled_passthrough_single_request() {
    let (addr, captured) = spawn_retry_mock(usize::MAX, THROTTLING_BODY).await;
    let svc = service(
        "svc-rt-off",
        ClientKind::Openai,
        Some(OpenaiApi::OpenaiCompletions),
        format!("{addr}/v1/chat/completions"),
        String::new(),
    );
    let port = spawn_service_with_retry(svc, o2a_config::RetrySettings::default()).await;

    let resp = reqwest::Client::new()
        .post(format!("http://127.0.0.1:{port}/v1/chat/completions"))
        .json(&chat_completions_payload())
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status().as_u16(), 429);
    assert_eq!(captured.lock().unwrap().len(), 1, "未启用重试不应重放");
}

#[tokio::test]
async fn retries_share_one_attributed_error_record() {
    #[derive(Default)]
    struct AttemptSink(Mutex<Vec<StatsMeta>>);
    impl crate::proxy::StatsSink for AttemptSink {
        fn record(
            &self,
            _: &o2a_config::Service,
            _: &str,
            _: &Value,
            error: Option<&str>,
            meta: StatsMeta,
        ) {
            assert!(error.unwrap().starts_with("upstream HTTP 429"));
            self.0.lock().unwrap().push(meta);
        }
    }
    let (addr, captured) = spawn_retry_mock(usize::MAX, THROTTLING_BODY).await;
    let svc = service(
        "svc-rt",
        ClientKind::Openai,
        Some(OpenaiApi::OpenaiCompletions),
        format!("{addr}/v1/chat/completions"),
        String::new(),
    );
    let sink = Arc::new(AttemptSink::default());
    let mut st = ServiceState::with_sink(svc, None, sink.clone());
    st.retry = o2a_config::RetrySettings {
        enabled: true,
        max_attempts: 2,
        base_ms: 1,
        max_ms: 2,
    };
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
        .await
        .unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, build_router(Arc::new(st)))
            .await
            .unwrap()
    });
    let result = reqwest::Client::builder()
        .no_proxy()
        .build()
        .unwrap()
        .post(format!("http://{addr}/v1/chat/completions"))
        .header("x-o2a-agent", "agent-a")
        .json(&chat_completions_payload())
        .send()
        .await
        .unwrap();
    assert_eq!(result.status().as_u16(), 429);
    assert_eq!(captured.lock().unwrap().len(), 3);
    let rows = sink.0.lock().unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].route["upstream_calls"], 3);
    assert_eq!(rows[0].route["agent_id"], "agent-a");
}
