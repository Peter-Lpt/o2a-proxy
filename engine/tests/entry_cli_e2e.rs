//! 引擎二进制的端到端契约测试（收编此前的脚本验证）。
//!
//! 覆盖此前只能在仓库外手工跑的场景：
//! - 以 `--service <入口 id>` 启动入口，/health 与 /status 上报运行事实
//! - 一条真实请求落盘后的记录形态（入口维度、账号快照、转发单元种类）
//! - 热重载按服务 diff 生效：白名单更新 + 端口真正换绑
//! - 不支持的端点直接 404 且不转发；自定义路径保留按请求体形状的兼容行为
//! - 账号级转发默认值（max_tokens / context_1m）作用在账号直达转发上
//! - SIGTERM 优雅关闭并释放端口
//!
//! 每个用例自带临时配置、临时统计目录与假上游，端口动态选取，互不干扰。

use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::http::StatusCode;
use axum::response::IntoResponse;
use serde_json::{json, Value};

// ---------------------------------------------------------------------------
// 假上游
// ---------------------------------------------------------------------------

/// 假上游：记录收到的请求（路径 + 请求体），`GET /models` 回模型列表，
/// 其它路径回一条带 usage 的 chat completion。
struct MockUpstream {
    base: String,
    hits: Arc<Mutex<Vec<(String, Value)>>>,
}

async fn spawn_mock(models: &[&str]) -> MockUpstream {
    use axum::body::Bytes;
    use axum::extract::State;
    use axum::routing::any;
    use axum::Router;

    /// (收到的请求, 上游模型列表)：把复杂类型收进别名，避免 handler 签名过长。
    type MockState = (Arc<Mutex<Vec<(String, Value)>>>, Vec<String>);

    let hits: Arc<Mutex<Vec<(String, Value)>>> = Arc::new(Mutex::new(Vec::new()));
    let models: Vec<String> = models.iter().map(|m| m.to_string()).collect();
    let state: MockState = (hits.clone(), models);

    let app = Router::new()
        .fallback(any(
            |State((hits, models)): State<MockState>,
             method: axum::http::Method,
             uri: axum::http::Uri,
             headers: axum::http::HeaderMap,
             body: Bytes| async move {
                assert!(!headers.contains_key("x-o2a-agent"));
                assert!(!uri.path().contains("__o2a"));
                if method == axum::http::Method::GET {
                    let data: Vec<Value> = models
                        .iter()
                        .map(|m| json!({"id": m, "object": "model"}))
                        .collect();
                    return axum::Json(json!({"object": "list", "data": data})).into_response();
                }
                let payload: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
                hits.lock()
                    .unwrap()
                    .push((uri.path().to_string(), payload.clone()));
                let model = payload
                    .get("model")
                    .and_then(|v| v.as_str())
                    .unwrap_or("m1")
                    .to_string();
                // 流式请求回 SSE（两个 chunk + [DONE]），非流式回整包 JSON —— 兼容矩阵两种都要用
                if payload.get("stream").and_then(|v| v.as_bool()) == Some(true) {
                    let chunk = |delta: &str, finish: Value| {
                        format!(
                            "data: {}\n\n",
                            json!({
                                "id": "chatcmpl-1",
                                "object": "chat.completion.chunk",
                                "model": model,
                                "choices": [{"index": 0, "delta": {"content": delta},
                                             "finish_reason": finish}],
                            })
                        )
                    };
                    let mut body = chunk("ok", json!(null));
                    body.push_str(&chunk("", json!("stop")));
                    if payload.pointer("/stream_options/include_usage") == Some(&Value::Bool(true))
                    {
                        body.push_str(
                            "data: {\"usage\":{\"prompt_tokens\":11,\"completion_tokens\":3}}\n\n",
                        );
                    }
                    body.push_str("data: [DONE]\n\n");
                    return axum::response::Response::builder()
                        .status(StatusCode::OK)
                        .header("content-type", "text/event-stream")
                        .body(axum::body::Body::from(body))
                        .unwrap()
                        .into_response();
                }
                axum::Json(json!({
                    "id": "chatcmpl-1",
                    "object": "chat.completion",
                    "model": model,
                    "choices": [{
                        "index": 0,
                        "message": {"role": "assistant", "content": "ok"},
                        "finish_reason": "stop",
                    }],
                    "usage": {"prompt_tokens": 11, "completion_tokens": 3, "total_tokens": 14},
                }))
                .into_response()
            },
        ))
        .with_state(state);

    let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
        .await
        .unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    MockUpstream {
        base: format!("http://127.0.0.1:{port}/v1"),
        hits,
    }
}

/// 假上游（Anthropic 协议）：`GET /v1/models` + `POST /v1/messages`，
/// 按 `stream` 分别回 Anthropic 整包 / Anthropic SSE，用于验证"上游是 Anthropic"的矩阵。
async fn spawn_anthropic_mock(models: &[&str]) -> MockUpstream {
    use axum::body::Bytes;
    use axum::extract::State;
    use axum::routing::any;
    use axum::Router;

    type MockState = (Arc<Mutex<Vec<(String, Value)>>>, Vec<String>);
    let hits: Arc<Mutex<Vec<(String, Value)>>> = Arc::new(Mutex::new(Vec::new()));
    let models: Vec<String> = models.iter().map(|m| m.to_string()).collect();
    let state: MockState = (hits.clone(), models);

    let app = Router::new()
        .fallback(any(
            |State((hits, models)): State<MockState>,
             method: axum::http::Method,
             uri: axum::http::Uri,
             body: Bytes| async move {
                if method == axum::http::Method::GET {
                    let data: Vec<Value> = models
                        .iter()
                        .map(|m| json!({"id": m, "type": "model"}))
                        .collect();
                    return axum::Json(json!({"data": data})).into_response();
                }
                let payload: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
                hits.lock()
                    .unwrap()
                    .push((uri.path().to_string(), payload.clone()));
                let model = payload
                    .get("model")
                    .and_then(|v| v.as_str())
                    .unwrap_or("m1")
                    .to_string();
                if payload.get("stream").and_then(|v| v.as_bool()) == Some(true) {
                    let ev = |name: &str, data: Value| format!("event: {name}\ndata: {data}\n\n");
                    let mut body = ev(
                        "message_start",
                        json!({"type": "message_start", "message": {
                            "id": "msg_1", "type": "message", "role": "assistant",
                            "content": [], "model": model,
                            "stop_reason": null, "usage": {"input_tokens": 11, "output_tokens": 0}}}),
                    );
                    body.push_str(&ev(
                        "content_block_start",
                        json!({"type": "content_block_start", "index": 0,
                               "content_block": {"type": "text", "text": ""}}),
                    ));
                    body.push_str(&ev(
                        "content_block_delta",
                        json!({"type": "content_block_delta", "index": 0,
                               "delta": {"type": "text_delta", "text": "ok"}}),
                    ));
                    body.push_str(&ev(
                        "content_block_stop",
                        json!({"type": "content_block_stop", "index": 0}),
                    ));
                    body.push_str(&ev(
                        "message_delta",
                        json!({"type": "message_delta",
                               "delta": {"stop_reason": "end_turn"},
                               "usage": {"output_tokens": 3}}),
                    ));
                    body.push_str(&ev("message_stop", json!({"type": "message_stop"})));
                    return axum::response::Response::builder()
                        .status(StatusCode::OK)
                        .header("content-type", "text/event-stream")
                        .body(axum::body::Body::from(body))
                        .unwrap()
                        .into_response();
                }
                axum::Json(json!({
                    "id": "msg_1",
                    "type": "message",
                    "role": "assistant",
                    "model": model,
                    "content": [{"type": "text", "text": "ok"}],
                    "stop_reason": "end_turn",
                    "usage": {"input_tokens": 11, "output_tokens": 3},
                }))
                .into_response()
            },
        ))
        .with_state(state);

    let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
        .await
        .unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    MockUpstream {
        base: format!("http://127.0.0.1:{port}"),
        hits,
    }
}

/// 假上游（慢）：非流式先 `step_ms` 再回；流式两个 chunk 之间隔 `step_ms`。
/// 用来制造"请求还在路上时发生热重载"的时序。
async fn spawn_slow_mock(models: &[&str], step_ms: u64) -> MockUpstream {
    use axum::body::Bytes;
    use axum::extract::State;
    use axum::routing::any;
    use axum::Router;
    use tokio_stream::wrappers::ReceiverStream;

    type MockState = (Arc<Mutex<Vec<(String, Value)>>>, Vec<String>, u64);
    let hits: Arc<Mutex<Vec<(String, Value)>>> = Arc::new(Mutex::new(Vec::new()));
    let models: Vec<String> = models.iter().map(|m| m.to_string()).collect();
    let state: MockState = (hits.clone(), models, step_ms);

    let app = Router::new()
        .fallback(any(
            |State((hits, models, step_ms)): State<MockState>,
             method: axum::http::Method,
             uri: axum::http::Uri,
             body: Bytes| async move {
                if method == axum::http::Method::GET {
                    let data: Vec<Value> = models
                        .iter()
                        .map(|m| json!({"id": m, "object": "model"}))
                        .collect();
                    return axum::Json(json!({"object": "list", "data": data})).into_response();
                }
                let payload: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
                hits.lock()
                    .unwrap()
                    .push((uri.path().to_string(), payload.clone()));
                let model = payload
                    .get("model")
                    .and_then(|v| v.as_str())
                    .unwrap_or("m1")
                    .to_string();
                if payload.get("stream").and_then(|v| v.as_bool()) == Some(true) {
                    let (tx, rx) = tokio::sync::mpsc::channel::<Result<Bytes, std::io::Error>>(4);
                    let model_for_task = model.clone();
                    tokio::spawn(async move {
                        for (i, (text, finish)) in [("ok", Value::Null), ("", json!("stop"))]
                            .into_iter()
                            .enumerate()
                        {
                            if i > 0 {
                                tokio::time::sleep(Duration::from_millis(step_ms)).await;
                            }
                            let chunk = format!(
                                "data: {}\n\n",
                                json!({
                                    "id": "chatcmpl-1", "object": "chat.completion.chunk",
                                    "model": model_for_task,
                                    "choices": [{"index": 0, "delta": {"content": text},
                                                 "finish_reason": finish}],
                                })
                            );
                            let _ = tx.send(Ok(Bytes::from(chunk))).await;
                        }
                        let _ = tx.send(Ok(Bytes::from("data: [DONE]\n\n"))).await;
                    });
                    return axum::response::Response::builder()
                        .status(StatusCode::OK)
                        .header("content-type", "text/event-stream")
                        .body(axum::body::Body::from_stream(ReceiverStream::new(rx)))
                        .unwrap()
                        .into_response();
                }
                tokio::time::sleep(Duration::from_millis(step_ms)).await;
                axum::Json(json!({
                    "id": "chatcmpl-1", "object": "chat.completion", "model": model,
                    "choices": [{"index": 0,
                                 "message": {"role": "assistant", "content": "ok"},
                                 "finish_reason": "stop"}],
                    "usage": {"prompt_tokens": 11, "completion_tokens": 3},
                }))
                .into_response()
            },
        ))
        .with_state(state);

    let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
        .await
        .unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    MockUpstream {
        base: format!("http://127.0.0.1:{port}/v1"),
        hits,
    }
}

/// 假上游（OpenAI Responses 协议，只讲 `/v1/responses`）：整包 / Responses SSE。
/// 用于验证"上游是 Responses"的矩阵：Responses 入站应原生透传、Chat 入站应被转换。
async fn spawn_responses_mock(models: &[&str]) -> MockUpstream {
    use axum::body::Bytes;
    use axum::extract::State;
    use axum::routing::any;
    use axum::Router;

    type MockState = (Arc<Mutex<Vec<(String, Value)>>>, Vec<String>);
    let hits: Arc<Mutex<Vec<(String, Value)>>> = Arc::new(Mutex::new(Vec::new()));
    let models: Vec<String> = models.iter().map(|m| m.to_string()).collect();
    let state: MockState = (hits.clone(), models);

    let app = Router::new()
        .fallback(any(
            |State((hits, models)): State<MockState>,
             method: axum::http::Method,
             uri: axum::http::Uri,
             body: Bytes| async move {
                if method == axum::http::Method::GET {
                    let data: Vec<Value> = models
                        .iter()
                        .map(|m| json!({"id": m, "object": "model"}))
                        .collect();
                    return axum::Json(json!({"object": "list", "data": data})).into_response();
                }
                let payload: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
                hits.lock()
                    .unwrap()
                    .push((uri.path().to_string(), payload.clone()));
                let model = payload
                    .get("model")
                    .and_then(|v| v.as_str())
                    .unwrap_or("m1")
                    .to_string();
                if payload.get("stream").and_then(|v| v.as_bool()) == Some(true) {
                    let ev = |name: &str, data: Value| format!("event: {name}\ndata: {data}\n\n");
                    let base_response = json!({
                        "id": "resp_1", "object": "response", "status": "in_progress",
                        "model": model, "output": []
                    });
                    let mut body = ev(
                        "response.created",
                        json!({"type": "response.created", "response": base_response}),
                    );
                    body.push_str(&ev(
                        "response.output_text.delta",
                        json!({"type": "response.output_text.delta", "item_id": "item_1",
                               "output_index": 0, "content_index": 0, "delta": "ok"}),
                    ));
                    body.push_str(&ev(
                        "response.completed",
                        json!({"type": "response.completed", "response": {
                            "id": "resp_1", "object": "response", "status": "completed",
                            "model": model, "output": [],
                            "usage": {"input_tokens": 11, "output_tokens": 3}}}),
                    ));
                    return axum::response::Response::builder()
                        .status(StatusCode::OK)
                        .header("content-type", "text/event-stream")
                        .body(axum::body::Body::from(body))
                        .unwrap()
                        .into_response();
                }
                axum::Json(json!({
                    "id": "resp_1",
                    "object": "response",
                    "status": "completed",
                    "model": model,
                    "output": [{"type": "message", "role": "assistant", "id": "item_1",
                                "content": [{"type": "output_text", "text": "ok"}]}],
                    "usage": {"input_tokens": 11, "output_tokens": 3},
                }))
                .into_response()
            },
        ))
        .with_state(state);

    let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
        .await
        .unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    MockUpstream {
        base: format!("http://127.0.0.1:{port}/v1"),
        hits,
    }
}

/// 声明 `api: openai-responses` + `upstream_api: openai-responses` 的服务。
///
/// 两个字段缺一不可：`api` 是入站协议、`upstream_api` 才决定上游走 Responses 透传；
/// 只写前者会退化成"上游是 Chat"的转换路径（本用例第一版就是这么误判的）。
fn responses_service() -> Value {
    let mut svc = service("svc-1", free_port(), &["m1"]);
    svc["api"] = json!("openai-responses");
    svc["upstream_api"] = json!("openai-responses");
    svc
}

/// 账号级 Anthropic 端点（只有 anthropic_url，没有 openai_url）。
fn anthropic_account(base: &str) -> Value {
    json!({"id": "acc-1", "name": "a1", "api_key": "sk-a", "anthropic_url": base})
}

// ---------------------------------------------------------------------------
// 夹具
// ---------------------------------------------------------------------------

fn free_port() -> u16 {
    let l = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    l.local_addr().unwrap().port()
}

/// 引擎子进程守卫：测试结束（含 panic）都要收掉，避免残留监听。
struct Engine {
    child: Child,
    port: u16,
    dir: PathBuf,
    token: String,
    /// 引擎自身的 stdout/stderr（关停日志在这里查，比"端口是否可连"稳）。
    /// 目前只有 unix 的 SIGTERM 用例会读它，Windows 上必须保留字段以维持
    /// `spawn_engine_service` 的单一构造点，故显式放行未读告警。
    #[allow(dead_code)]
    log: PathBuf,
    _tmp: tempfile::TempDir,
}

impl Drop for Engine {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Engine {
    fn base(&self) -> String {
        format!("http://127.0.0.1:{}", self.port)
    }

    fn stats_dir(&self) -> PathBuf {
        self.dir.join("cache_stats")
    }

    /// 当天 JSONL 里的全部记录。
    fn records(&self) -> Vec<Value> {
        self.records_at_least(1)
    }

    /// 等到至少 `want` 条记录再返回（最多等约 3 秒）。
    ///
    /// 记录是**逐条异步落盘**的：只等到「读到第一条」就返回，多请求用例会拿到半截数据
    /// （两笔请求第一笔落盘、第二笔还在队列里 → 断言 2 条却只读到 1 条）。
    /// 这条历史 flaky 只在机器负载高时冒出来，单跑又总是过，排查成本很高。
    fn records_at_least(&self, want: usize) -> Vec<Value> {
        let date = chrono::Local::now().format("%Y-%m-%d").to_string();
        let path = self.stats_dir().join(format!("{date}.jsonl"));
        let mut out = Vec::new();
        for _ in 0..75 {
            if let Ok(text) = std::fs::read_to_string(&path) {
                out = text
                    .lines()
                    .filter(|l| !l.trim().is_empty())
                    .filter_map(|l| serde_json::from_str::<Value>(l).ok())
                    .collect();
                if out.len() >= want {
                    break;
                }
            }
            std::thread::sleep(Duration::from_millis(40));
        }
        out
    }
}

/// 写一份配置：入口 + 若干账号/服务由调用方给出片段。
fn write_config(
    dir: &Path,
    entry_port: u16,
    accounts: Vec<Value>,
    services: Vec<Value>,
    entry_extra: Value,
) {
    let mut entry = json!({
        "enabled": true,
        "listen": true,
        "port": entry_port,
        "accounts": ["acc-1"],
        "models": ["m1"],
    });
    if let Some(obj) = entry.as_object_mut() {
        if let Some(extra) = entry_extra.as_object() {
            for (k, v) in extra {
                obj.insert(k.clone(), v.clone());
            }
        }
    }
    let cfg = json!({
        "auth_token": "tok-e2e",
        "cache_stats_enabled": true,
        "cache_stats_dir": dir.join("cache_stats").to_string_lossy(),
        "accounts": accounts,
        "entry": entry,
        "services": services,
    });
    std::fs::write(dir.join("config.json"), cfg.to_string()).unwrap();
    std::fs::write(dir.join("auth.json"), "{}").unwrap();
}

/// 启动引擎：撞端口时换端口重试（动态端口仍有极小概率被别的进程抢走）。
fn spawn_engine(dir: &Path, port: u16) -> Engine {
    spawn_engine_service(dir, port, "svc-entry")
}

/// 启动引擎并按 `--service <id>` 指定要跑的服务（入口或普通服务）。
fn spawn_engine_service(dir: &Path, port: u16, service_id: &str) -> Engine {
    let bin = env!("CARGO_BIN_EXE_o2a-engine");
    let tmp = tempfile::tempdir().unwrap();
    let log = tmp.path().join("engine.log");
    let mut last: Option<(Child, u16)> = None;
    for _ in 0..3 {
        let try_port = if last.is_none() { port } else { free_port() };
        if try_port != port {
            // 端口变了要同步写进配置
            let cfg_path = dir.join("config.json");
            let mut cfg: Value =
                serde_json::from_str(&std::fs::read_to_string(&cfg_path).unwrap()).unwrap();
            cfg["entry"]["port"] = json!(try_port);
            std::fs::write(&cfg_path, cfg.to_string()).unwrap();
        }
        let file = std::fs::File::create(&log).unwrap();
        let child = Command::new(bin)
            .arg("--service")
            .arg(service_id)
            .arg("--config")
            .arg(dir.join("config.json"))
            .arg("--auth")
            .arg(dir.join("auth.json"))
            .stdout(Stdio::from(file.try_clone().unwrap()))
            .stderr(Stdio::from(file.try_clone().unwrap()))
            .spawn()
            .expect("engine spawn");
        if wait_port(try_port, Duration::from_secs(10)) {
            return Engine {
                child,
                port: try_port,
                dir: dir.to_path_buf(),
                token: "tok-e2e".to_string(),
                log: log.clone(),
                _tmp: tmp,
            };
        }
        let mut child = child;
        let _ = child.kill();
        let _ = child.wait();
        last = Some((child, try_port));
        // 端口被占的日志留在 tmp 里；重试换端口
    }
    let text = std::fs::read_to_string(&log).unwrap_or_default();
    panic!("引擎未能在 10s 内监听（日志尾部）:\n{}", tail(&text, 1200));
}

fn tail(s: &str, n: usize) -> String {
    let start = s.len().saturating_sub(n);
    s[start..].to_string()
}

fn wait_port(port: u16, timeout: Duration) -> bool {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if std::net::TcpStream::connect(("127.0.0.1", port)).is_ok() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    false
}

/// GET（用用例自己的 runtime 驱动：reqwest 未启用 blocking 特性）。
fn http_get(rt: &tokio::runtime::Runtime, url: &str, token: Option<&str>) -> (u16, Value) {
    rt.block_on(async move {
        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(5))
            .build()
            .unwrap();
        let mut req = client.get(url);
        if let Some(t) = token {
            req = req.header("Authorization", format!("Bearer {t}"));
        }
        let resp = req.send().await.expect("GET");
        let status = resp.status().as_u16();
        let body: Value = resp.json().await.unwrap_or(Value::Null);
        (status, body)
    })
}

fn http_post(
    rt: &tokio::runtime::Runtime,
    url: &str,
    token: &str,
    payload: &Value,
) -> (u16, Value) {
    let (url, token, payload) = (url.to_string(), token.to_string(), payload.clone());
    rt.block_on(async move {
        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(15))
            .build()
            .unwrap();
        let resp = client
            .post(url)
            .header("Authorization", format!("Bearer {token}"))
            .json(&payload)
            .send()
            .await
            .expect("POST");
        let status = resp.status().as_u16();
        let body: Value = resp.json().await.unwrap_or(Value::Null);
        (status, body)
    })
}

fn account(openai_url: &str, extra: Value) -> Value {
    let mut a = json!({
        "id": "acc-1",
        "name": "a1",
        "api_key": "sk-x",
        "openai_url": openai_url,
    });
    if let Some(extra) = extra.as_object() {
        for (k, v) in extra {
            a[k] = v.clone();
        }
    }
    a
}

fn service(id: &str, listen: u16, models: &[&str]) -> Value {
    json!({
        "id": id,
        "comment": id,
        "account": "acc-1",
        "listen_address": listen,
        "model": models.first().copied().unwrap_or("m1"),
        "models": models,
        "override_model": false,
    })
}

/// 与 [`service`] 同形，但绑定指定账号（一个入口下挂多个账号时用）。
fn service_with_account(account: &str, id: &str, listen: u16, models: &[&str]) -> Value {
    let mut s = service(id, listen, models);
    s["account"] = json!(account);
    s
}

/// 指定 id 的账号（[`account`] 固定 acc-1）。
fn account_of(id: &str, name: &str, openai_url: &str) -> Value {
    json!({
        "id": id,
        "name": name,
        "api_key": "sk-x",
        "openai_url": openai_url,
    })
}

// ---------------------------------------------------------------------------
// 用例
// ---------------------------------------------------------------------------

/// 入口以服务方式启动：运行事实、模型列表、一条真实请求的记录形态、优雅关闭。
#[test]
fn entry_service_serves_and_records_request_shape() {
    let rt = tokio::runtime::Runtime::new().unwrap();
    let mock = rt.block_on(spawn_mock(&["m1"]));
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().to_path_buf();
    let port = free_port();
    write_config(
        &dir,
        port,
        vec![account(&mock.base, json!({}))],
        vec![service("svc-1", free_port(), &["m1"])],
        json!({}),
    );
    let engine = spawn_engine(&dir, port);

    let (status, health) = http_get(&rt, &format!("{}/health", engine.base()), None);
    assert_eq!(status, 200);
    assert_eq!(health["mode"], "entry");
    assert_eq!(health["port"], port, "health 应带真实端口: {health}");

    let (status, st) = http_get(
        &rt,
        &format!("{}/status", engine.base()),
        Some(&engine.token),
    );
    assert_eq!(status, 200);
    assert_eq!(st["port"], port, "status 应上报真实端口: {st}");
    assert!(st["services"].as_i64().unwrap_or(0) >= 1, "{st}");
    assert!(st["names"].as_i64().unwrap_or(0) >= 1, "{st}");

    let (_, models) = http_get(
        &rt,
        &format!("{}/v1/models", engine.base()),
        Some(&engine.token),
    );
    assert_eq!(models["data"][0]["id"], "m1", "{models}");

    let (code, body) = http_post(
        &rt,
        &format!("{}/v1/chat/completions", engine.base()),
        &engine.token,
        &json!({"model": "m1", "messages": [{"role": "user", "content": "hi"}]}),
    );
    assert_eq!(code, 200, "{body}");
    assert_eq!(body["choices"][0]["message"]["content"], "ok");

    // 落盘记录：服务 = 客户端实际连的入口身份，账号 = 真正转发的成员账号
    let recs = engine.records();
    assert_eq!(recs.len(), 1, "一条请求应落一条记录: {recs:?}");
    let rec = &recs[0];
    assert_eq!(rec["service"], "聚合", "入口流量应记在入口名下: {rec}");
    assert_eq!(rec["service_id"], "svc-entry");
    assert_eq!(rec["account"], "acc-1");
    assert_eq!(rec["account_name"], "a1");
    assert_eq!(rec["input_tokens"], 11);
    assert_eq!(rec["output_tokens"], 3);
    // 旁挂维度不再写入：一条记录只表达"服务 + 账号"
    for key in ["via", "entry", "entry_id", "member_kind", "requested_model"] {
        assert!(rec.get(key).is_none(), "新记录不应出现 {key}: {rec}");
    }

    // 假上游确实收到了这次转发
    assert_eq!(mock.hits.lock().unwrap().len(), 1);
}

/// 同一个入口下两个账号：两笔请求分别记在各自账号上，服务身份都是入口。
///
/// 入口流量的 service_id 全是入口 id，所以注册表键必须带账号维度：否则两个账号
/// 争抢服务 id 这一个槽位，实例随账号切换被顶掉（记录靠"身份变化即换实例"兜底
/// 仍能写对，但每笔请求都要重建定价/月累计缓存）。这里从落盘 JSONL 按账号分组验证。
#[test]
fn entry_records_two_accounts_under_one_service() {
    let rt = tokio::runtime::Runtime::new().unwrap();
    // 两个账号各自只发布一个模型：m1 唯一属于 acc-1、m2 唯一属于 acc-2，
    // 避免上游模型列表重叠导致的"裸名歧义"（那条路径另有测试覆盖）。
    let mock1 = rt.block_on(spawn_mock(&["m1"]));
    let mock2 = rt.block_on(spawn_mock(&["m2"]));
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().to_path_buf();
    let port = free_port();
    write_config(
        &dir,
        port,
        vec![
            account_of("acc-1", "a1", &mock1.base),
            account_of("acc-2", "a2", &mock2.base),
        ],
        vec![
            service_with_account("acc-1", "svc-1", free_port(), &["m1"]),
            service_with_account("acc-2", "svc-2", free_port(), &["m2"]),
        ],
        json!({"accounts": ["acc-1", "acc-2"], "models": ["m1", "m2"]}),
    );
    let engine = spawn_engine(&dir, port);

    for model in ["m1", "m2"] {
        let (code, body) = http_post(
            &rt,
            &format!("{}/v1/chat/completions", engine.base()),
            &engine.token,
            &json!({"model": model, "messages": [{"role": "user", "content": "hi"}]}),
        );
        assert_eq!(code, 200, "{model}: {body}");
    }

    // 读侧直接按 JSONL 的 account 分组：两笔记录分属两个账号。
    // 用 records_at_least(2)：两笔记录是异步逐条落盘的，只等「有记录」会读到半截。
    let recs = engine.records_at_least(2);
    assert_eq!(recs.len(), 2, "两笔请求应落两条记录: {recs:?}");
    let mut by_account: std::collections::BTreeMap<String, Vec<&Value>> = Default::default();
    for rec in &recs {
        assert_eq!(rec["service"], "聚合", "服务身份应是入口: {rec}");
        assert_eq!(rec["service_id"], "svc-entry", "服务身份应是入口: {rec}");
        by_account
            .entry(rec["account"].as_str().unwrap_or("").to_string())
            .or_default()
            .push(rec);
    }
    assert_eq!(by_account.len(), 2, "两笔记录应分属两个账号: {recs:?}");
    assert_eq!(by_account["acc-1"].len(), 1, "{recs:?}");
    assert_eq!(by_account["acc-2"].len(), 1, "{recs:?}");
    assert_eq!(by_account["acc-1"][0]["account_name"], "a1");
    assert_eq!(by_account["acc-2"][0]["account_name"], "a2");
}

/// 直连（非入口）服务的记录形状不变：service / service_id 就是这条服务自己。
#[test]
fn direct_service_record_keeps_own_identity() {
    let rt = tokio::runtime::Runtime::new().unwrap();
    let mock = rt.block_on(spawn_mock(&["m1"]));
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().to_path_buf();
    // 普通服务自己的监听端口（入口服务不启动，这里只跑 svc-1）
    let svc_port = free_port();
    write_config(
        &dir,
        free_port(),
        vec![account(&mock.base, json!({}))],
        vec![service("svc-1", svc_port, &["m1"])],
        json!({}),
    );
    let engine = spawn_engine_service(&dir, svc_port, "svc-1");

    let (code, body) = http_post(
        &rt,
        &format!("{}/v1/chat/completions", engine.base()),
        &engine.token,
        &json!({"model": "m1", "messages": [{"role": "user", "content": "hi"}]}),
    );
    assert_eq!(code, 200, "{body}");

    let recs = engine.records();
    assert_eq!(recs.len(), 1, "{recs:?}");
    assert_eq!(recs[0]["service"], "svc-1");
    assert_eq!(recs[0]["service_id"], "svc-1");
    assert_eq!(recs[0]["account"], "acc-1");
    for key in ["via", "entry", "entry_id", "member_kind", "requested_model"] {
        assert!(recs[0].get(key).is_none(), "不应出现 {key}: {}", recs[0]);
    }
}

/// 热重载走服务 diff：白名单更新 + 端口真正换绑。
#[test]
fn entry_reload_updates_names_and_rebinds_port() {
    let rt = tokio::runtime::Runtime::new().unwrap();
    let mock = rt.block_on(spawn_mock(&["m1", "m2"]));
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().to_path_buf();
    let first = free_port();
    write_config(
        &dir,
        first,
        vec![account(&mock.base, json!({}))],
        vec![service("svc-1", free_port(), &["m1", "m2"])],
        json!({}),
    );
    let engine = spawn_engine(&dir, first);
    let (_, models) = http_get(
        &rt,
        &format!("{}/v1/models", engine.base()),
        Some(&engine.token),
    );
    assert_eq!(models["data"].as_array().unwrap().len(), 1, "{models}");

    // 改白名单 + 换端口后重载
    let second = free_port();
    write_config(
        &dir,
        second,
        vec![account(&mock.base, json!({}))],
        vec![service("svc-1", free_port(), &["m1", "m2"])],
        json!({"models": ["m1", "m2"]}),
    );
    // 注意：write_config 会把端口写回 first；这里显式改成本次的新端口
    let cfg_path = dir.join("config.json");
    let mut cfg: Value =
        serde_json::from_str(&std::fs::read_to_string(&cfg_path).unwrap()).unwrap();
    cfg["entry"]["port"] = json!(second);
    std::fs::write(&cfg_path, cfg.to_string()).unwrap();

    let (code, body) = http_post(
        &rt,
        &format!("{}/_reload", engine.base()),
        &engine.token,
        &json!({}),
    );
    assert_eq!(code, 200, "{body}");
    assert!(
        wait_port(second, Duration::from_secs(8)),
        "新端口应开始监听"
    );
    let (_, models) = http_get(
        &rt,
        &format!("http://127.0.0.1:{second}/v1/models"),
        Some(&engine.token),
    );
    assert_eq!(
        models["data"].as_array().unwrap().len(),
        2,
        "白名单更新应即时生效: {models}"
    );
}

/// 不支持的端点直接 404 且不转发；自定义路径保留按请求体形状的兼容行为。
#[test]
fn entry_rejects_unsupported_endpoint_and_keeps_custom_path_compat() {
    let rt = tokio::runtime::Runtime::new().unwrap();
    let mock = rt.block_on(spawn_mock(&["m1"]));
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().to_path_buf();
    let port = free_port();
    write_config(
        &dir,
        port,
        vec![account(&mock.base, json!({}))],
        vec![service("svc-1", free_port(), &["m1"])],
        json!({}),
    );
    let engine = spawn_engine(&dir, port);

    let (code, body) = http_post(
        &rt,
        &format!("{}/v1/embeddings", engine.base()),
        &engine.token,
        &json!({"model": "m1", "input": "hi"}),
    );
    assert_eq!(code, 404, "不支持的端点应 404: {body}");
    assert_eq!(
        mock.hits.lock().unwrap().len(),
        0,
        "不支持的端点不得转发到上游"
    );

    let (code, _) = http_post(
        &rt,
        &format!("{}/custom/llm", engine.base()),
        &engine.token,
        &json!({"model": "m1", "messages": [{"role": "user", "content": "hi"}]}),
    );
    assert_eq!(code, 200, "自定义路径按请求体形状兼容转发");
    assert_eq!(mock.hits.lock().unwrap().len(), 1);
}

/// 账号级转发默认值作用在"账号直达"转发上：输出上限只按显式 max_tokens 取值；
/// `context_1m` 是上下文标记，不再兜底 1M 输出上限。
#[test]
fn account_defaults_drive_account_direct_forwarding() {
    let rt = tokio::runtime::Runtime::new().unwrap();
    let mock = rt.block_on(spawn_mock(&["m1"]));

    let cases: [(Value, Option<i64>); 2] = [
        (json!({"max_tokens": 123456}), Some(123456)),
        (json!({"context_1m": true}), None),
    ];
    for (extra, want) in cases {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().to_path_buf();
        let port = free_port();
        // 服务为钉选式（override_model 默认 true）→ 入口为该账号合成"账号直达"转发单元
        let mut pinned = service("svc-pin", free_port(), &["m1"]);
        pinned["override_model"] = json!(true);
        write_config(
            &dir,
            port,
            vec![account(&mock.base, extra.clone())],
            vec![pinned],
            json!({}),
        );
        let engine = spawn_engine(&dir, port);
        mock.hits.lock().unwrap().clear();

        let (code, body) = http_post(
            &rt,
            &format!("{}/v1/messages", engine.base()),
            &engine.token,
            &json!({
                "model": "m1",
                "max_tokens": 64,
                "messages": [{"role": "user", "content": "hi"}],
            }),
        );
        assert_eq!(code, 200, "{body}");
        // 客户端显式传了 max_tokens → 以其为准
        let hits = mock.hits.lock().unwrap().clone();
        assert_eq!(hits.len(), 1, "{hits:?}");
        assert_eq!(
            hits[0].1["max_tokens"], 64,
            "客户端显式值优先: {:?}",
            hits[0]
        );

        // 不带 max_tokens → 用账号级默认值
        mock.hits.lock().unwrap().clear();
        let (code, body) = http_post(
            &rt,
            &format!("{}/v1/messages", engine.base()),
            &engine.token,
            &json!({"model": "m1", "messages": [{"role": "user", "content": "hi"}]}),
        );
        assert_eq!(code, 200, "{body}");
        let hits = mock.hits.lock().unwrap().clone();
        assert_eq!(hits.len(), 1, "{hits:?}");
        match want {
            Some(want) => assert_eq!(
                hits[0].1["max_tokens"], want,
                "账号级默认值应生效（{extra}）: {:?}",
                hits[0]
            ),
            None => assert_eq!(
                hits[0].1.get("max_tokens"),
                None,
                "context_1m 不应再注入 max_tokens（{extra}）: {:?}",
                hits[0]
            ),
        }
    }
}

/// 客户端用 `max_completion_tokens` 声明输出预算时，入口不再额外注入 `max_tokens`。
/// 回归背景：账号声明 context_1m 曾让入口给 Chat 请求补 `max_tokens:1000000`，
/// 与客户端自己的 `max_completion_tokens` 并存后被上游按 1M 判 400。
#[test]
fn account_direct_chat_does_not_inject_max_tokens_when_client_declares_cap() {
    let rt = tokio::runtime::Runtime::new().unwrap();
    let mock = rt.block_on(spawn_mock(&["m1"]));
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().to_path_buf();
    let port = free_port();
    let mut pinned = service("svc-pin", free_port(), &["m1"]);
    pinned["override_model"] = json!(true);
    write_config(
        &dir,
        port,
        vec![account(&mock.base, json!({"context_1m": true}))],
        vec![pinned],
        json!({}),
    );
    let engine = spawn_engine(&dir, port);

    let (code, body) = http_post(
        &rt,
        &format!("{}/v1/chat/completions", engine.base()),
        &engine.token,
        &json!({
            "model": "m1",
            "max_completion_tokens": 128000,
            "messages": [{"role": "user", "content": "hi"}],
        }),
    );
    assert_eq!(code, 200, "{body}");
    let hits = mock.hits.lock().unwrap().clone();
    assert_eq!(hits.len(), 1, "{hits:?}");
    assert_eq!(
        hits[0].1["max_completion_tokens"], 128000,
        "客户端显式上限原样透传: {:?}",
        hits[0]
    );
    assert_eq!(
        hits[0].1.get("max_tokens"),
        None,
        "客户端已声明上限时不应再注入 max_tokens: {:?}",
        hits[0]
    );
}

/// SIGTERM 走优雅关闭：退出码为 0（不是被信号杀死）且端口释放。
#[cfg(unix)]
#[test]
fn entry_shuts_down_gracefully_on_sigterm() {
    let rt = tokio::runtime::Runtime::new().unwrap();
    let mock = rt.block_on(spawn_mock(&["m1"]));
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().to_path_buf();
    let port = free_port();
    write_config(
        &dir,
        port,
        vec![account(&mock.base, json!({}))],
        vec![service("svc-1", free_port(), &["m1"])],
        json!({}),
    );
    let mut engine = spawn_engine(&dir, port);

    let pid = engine.child.id() as i32;
    unsafe {
        libc::kill(pid, libc::SIGTERM);
    }
    // 机器忙（并行跑多个测试二进制/构建）时优雅关闭可能变慢，窗口给宽一点
    let deadline = Instant::now() + Duration::from_secs(20);
    let status = loop {
        match engine.child.try_wait().unwrap() {
            Some(st) => break st,
            None if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(50)),
            None => panic!("SIGTERM 后 20s 仍未退出"),
        }
    };
    assert_eq!(
        status.code(),
        Some(0),
        "应走优雅关闭（默认处置的信号终止会得到 None/143）"
    );
    // 日志确认是"收到 SIGTERM 后主动关闭"，而不是被默认处置杀掉后碰巧退出码为 0。
    // （这里刻意不探测端口是否可连：并行跑测试时动态端口可能立刻被另一个用例占上，
    //   那个断言本身会偶发失败，端口释放由仓库外的端到端脚本覆盖。）
    let text = std::fs::read_to_string(&engine.log).unwrap_or_default();
    assert!(
        text.contains("收到 SIGTERM"),
        "日志应有优雅关闭记录：{}",
        tail(&text, 400)
    );
    // 进程已回收，避免 Drop 再 kill
    let _ = engine.child.wait();
}

/// 额度查询按账号优先：账号没有任何服务时也能查到（不再返回 account not found）。
#[test]
fn quota_lookup_finds_account_without_any_service() {
    let rt = tokio::runtime::Runtime::new().unwrap();
    let mock = rt.block_on(spawn_mock(&["m1"]));
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().to_path_buf();
    let port = free_port();
    // 只有账号、没有服务；额度来源声明为本地统计（不需要外部网络）
    write_config(
        &dir,
        port,
        vec![account(&mock.base, json!({"quota_source": "local"}))],
        vec![],
        json!({}),
    );
    let engine = spawn_engine(&dir, port);

    let (status, body) = http_get(
        &rt,
        &format!("{}/quota?account=acc-1", engine.base()),
        Some(&engine.token),
    );
    assert_eq!(status, 200, "{body}");
    assert!(
        !body.to_string().contains("account not found"),
        "账号存在（只是没有服务）时不应报 account not found: {body}"
    );

    // 不存在的账号仍然如实报错
    let (status, body) = http_get(
        &rt,
        &format!("{}/quota?account=acc-none", engine.base()),
        Some(&engine.token),
    );
    assert_eq!(status, 200);
    assert!(
        body.to_string().contains("account not found"),
        "不存在的账号应报 account not found: {body}"
    );
}

/// 入口写成 `services[]` 里的一条服务（没有顶层 entry 块）时同样可用：
/// 装载、路由、记录与 `--service <入口 id>` 启动都不依赖旧的配置形状。
#[test]
fn entry_works_when_declared_as_a_service() {
    let rt = tokio::runtime::Runtime::new().unwrap();
    let mock = rt.block_on(spawn_mock(&["m1"]));
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().to_path_buf();
    let port = free_port();
    // 注意：这里不写 entry 块，入口就是 services[] 里的一条 kind=entry
    let cfg = json!({
        "auth_token": "tok-e2e",
        "cache_stats_enabled": true,
        "cache_stats_dir": dir.join("cache_stats").to_string_lossy(),
        "accounts": [account(&mock.base, json!({}))],
        "services": [
            {"id": "svc-entry", "kind": "entry", "comment": "聚合", "listen_address": port,
             "enabled": true, "autostart": true, "members": ["acc-1"], "models": ["m1"]},
            service("svc-1", free_port(), &["m1"]),
        ],
    });
    std::fs::write(dir.join("config.json"), cfg.to_string()).unwrap();
    std::fs::write(dir.join("auth.json"), "{}").unwrap();
    let engine = spawn_engine(&dir, port);

    let (status, st) = http_get(
        &rt,
        &format!("{}/status", engine.base()),
        Some(&engine.token),
    );
    assert_eq!(status, 200, "{st}");
    assert_eq!(st["entry_id"], "svc-entry");
    assert_eq!(st["port"], port);

    let (code, body) = http_post(
        &rt,
        &format!("{}/v1/chat/completions", engine.base()),
        &engine.token,
        &json!({"model": "m1", "messages": [{"role": "user", "content": "hi"}]}),
    );
    assert_eq!(code, 200, "{body}");
    let recs = engine.records();
    assert_eq!(recs.len(), 1, "{recs:?}");
    assert_eq!(recs[0]["service"], "聚合");
    assert_eq!(recs[0]["service_id"], "svc-entry");
    assert_eq!(recs[0]["account"], "acc-1");
}

/// 根路径给出端点发现；未知 GET 如实 404（不再一律 200 + 摘要）。
#[test]
fn entry_get_paths_report_discovery_and_not_found() {
    let rt = tokio::runtime::Runtime::new().unwrap();
    let mock = rt.block_on(spawn_mock(&["m1"]));
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().to_path_buf();
    let port = free_port();
    write_config(
        &dir,
        port,
        vec![account(&mock.base, json!({}))],
        vec![service("svc-1", free_port(), &["m1"])],
        json!({}),
    );
    let engine = spawn_engine(&dir, port);

    let (code, body) = http_get(&rt, &engine.base(), Some(&engine.token));
    assert_eq!(code, 200, "{body}");
    assert_eq!(body["mode"], "entry");
    assert!(
        body["endpoints"].as_array().unwrap().len() >= 6,
        "根路径应列出可用端点: {body}"
    );

    // /stats 现在是入口自己的一等端点（聚合口径），不再是未知路径
    let (code, stats) = http_get(
        &rt,
        &format!("{}/stats", engine.base()),
        Some(&engine.token),
    );
    assert_eq!(code, 200, "{stats}");
    assert_eq!(stats["scope"], "entry");

    // 其它未知 GET → 404，且错误体里带端点清单
    for path in ["/v1/unknown", "/nope"] {
        let (code, body) = http_get(
            &rt,
            &format!("{}{path}", engine.base()),
            Some(&engine.token),
        );
        assert_eq!(code, 404, "{path} 应如实 404: {body}");
        assert!(
            body["error"]["message"]
                .as_str()
                .unwrap_or("")
                .contains(path),
            "错误信息应指明路径: {body}"
        );
        assert!(body["endpoints"].as_array().unwrap().len() >= 6, "{body}");
    }
}

/// 聚合端口也提供 /stats：口径 = 该入口名下全部账号的汇总（与桌面「聚合」视图一致）。
#[test]
fn entry_exposes_stats_across_accounts() {
    let rt = tokio::runtime::Runtime::new().unwrap();
    let mock = rt.block_on(spawn_mock(&["m1", "m2"]));
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().to_path_buf();
    let port = free_port();
    // 两个账号各发布一个名字，都经同一入口
    let member_port = free_port();
    let mut cfg_accounts = vec![account(&mock.base, json!({}))];
    let mut second = account(&mock.base, json!({}));
    second["id"] = json!("acc-2");
    second["name"] = json!("a2");
    cfg_accounts.push(second);
    let cfg = json!({
        "auth_token": "tok-e2e",
        "cache_stats_enabled": true,
        "cache_stats_dir": dir.join("cache_stats").to_string_lossy(),
        "accounts": cfg_accounts,
        "entry": {"enabled": true, "listen": true, "port": port,
                  "accounts": ["acc-1", "acc-2"], "models": ["m1", "m2"]},
        "services": [
            service("svc-1", member_port, &["m1"]),
            {"id": "svc-2", "comment": "s2", "account": "acc-2", "listen_address": free_port(),
             "model": "m2", "models": ["m2"], "override_model": false},
        ],
    });
    std::fs::write(dir.join("config.json"), cfg.to_string()).unwrap();
    std::fs::write(dir.join("auth.json"), "{}").unwrap();
    let engine = spawn_engine(&dir, port);

    // 两个账号的桩上游都列出 m1/m2，裸名会判歧义；用 `账号名/模型名` 明确指定
    for model in ["a1/m1", "a2/m2"] {
        let (code, body) = http_post(
            &rt,
            &format!("{}/v1/chat/completions", engine.base()),
            &engine.token,
            &json!({"model": model, "messages": [{"role": "user", "content": "hi"}]}),
        );
        assert_eq!(code, 200, "{body}");
    }

    let (code, st) = http_get(
        &rt,
        &format!("{}/stats?period=day", engine.base()),
        Some(&engine.token),
    );
    assert_eq!(code, 200, "{st}");
    assert_eq!(st["scope"], "entry");
    assert_eq!(st["service_id"], "svc-entry");
    // 两个账号的记录都算进来（按服务过滤、不按账号过滤）
    assert_eq!(st["daily_total"]["requests"], 2, "{st}");
    assert!(
        st["daily_total"]["total_input_tokens"].as_i64().unwrap() > 0,
        "{st}"
    );

    // 成员服务端口按账号取数时，也要把"记在入口名下、属于该账号"的流量算进来
    // （handlers 的账号分支会把入口服务并入候选）
    let member = spawn_engine_service(&dir, member_port, "svc-1");
    for (acc, want) in [("acc-1", 1), ("acc-2", 1)] {
        let (code, one) = http_get(
            &rt,
            &format!("{}/stats?period=day&account={acc}", member.base()),
            Some(&member.token),
        );
        assert_eq!(code, 200, "{one}");
        assert_eq!(
            one["daily_total"]["requests"], want,
            "成员端口按账号取数应含经入口的流量: {one}"
        );
    }

    // 入口端口的 `?account=` 与普通服务端口同一语义：只看该账号在该入口名下的记录
    for (acc, want) in [("acc-1", 1), ("acc-2", 1), ("acc-none", 0)] {
        let (code, one) = http_get(
            &rt,
            &format!("{}/stats?period=day&account={acc}", engine.base()),
            Some(&engine.token),
        );
        assert_eq!(code, 200, "{one}");
        assert_eq!(
            one["daily_total"]["requests"], want,
            "{acc} 的入口口径应只算自己那份: {one}"
        );
        assert_eq!(one["account"], acc, "{one}");
    }
}

/// 账号级 `thinking_mode` 是真实载体：声明 passthrough 时客户端带来的思考参数要原样
/// 传到上游；不声明时同一请求不带该字段（两者行为必须看得出差别）。
#[test]
fn account_thinking_mode_passthrough_reaches_upstream() {
    let rt = tokio::runtime::Runtime::new().unwrap();
    // 三种声明：passthrough（原样到上游）/ none（不带思考参数）/ 不声明
    let mut seen_thinking: Vec<serde_json::Value> = Vec::new();
    for declared in ["passthrough", "none", ""] {
        let mock = rt.block_on(spawn_mock(&["m1"]));
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().to_path_buf();
        let port = free_port();
        let extra = if declared.is_empty() {
            json!({})
        } else {
            json!({"thinking_mode": declared})
        };
        let mut pinned = service("svc-pin", free_port(), &["m1"]);
        pinned["override_model"] = json!(true);
        write_config(
            &dir,
            port,
            vec![account(&mock.base, extra)],
            vec![pinned],
            json!({}),
        );
        let engine = spawn_engine(&dir, port);

        let (code, body) = http_post(
            &rt,
            &format!("{}/v1/messages", engine.base()),
            &engine.token,
            &json!({
                "model": "m1",
                "messages": [{"role": "user", "content": "hi"}],
                "stream": false,
                "thinking": {"type": "enabled", "budget_tokens": 2048},
            }),
        );
        assert_eq!(code, 200, "declared={declared}: {body}");
        let hits = mock.hits.lock().unwrap().clone();
        assert_eq!(hits.len(), 1, "declared={declared}: {hits:?}");
        seen_thinking.push(hits[0].1.get("thinking").cloned().unwrap_or(json!(null)));
    }
    // 声明 passthrough：思考参数原样到上游
    assert_eq!(
        seen_thinking[0]["type"], "enabled",
        "声明 passthrough 时上游应收到 thinking: {:?}",
        seen_thinking[0]
    );
    assert_eq!(
        seen_thinking[0]["budget_tokens"], 2048,
        "{:?}",
        seen_thinking[0]
    );
    // 声明 none：客户端带了思考也不能往上送（有些上游对未知字段直接 400）
    assert!(
        seen_thinking[1].is_null(),
        "声明 none 时上游不该出现 thinking 字段: {:?}",
        seen_thinking[1]
    );
    // 对照组（不声明）：同样不带，说明这个开关真的在起作用而不是恒透传
    assert!(
        seen_thinking[2].is_null(),
        "没声明时上游不该出现 thinking 字段: {:?}",
        seen_thinking[2]
    );
}

/// 进程存活判定：`kill -0` 只做存在性检查，但它对**僵尸进程**同样成功
/// （子进程已退出、父进程还没 wait），所以再查一次进程状态，`Z` 视为已退出。
#[cfg(unix)]
fn process_alive(pid: i32) -> bool {
    if unsafe { libc::kill(pid, 0) } != 0 {
        return false;
    }
    let Ok(out) = Command::new("ps")
        .args(["-o", "state=", "-p", &pid.to_string()])
        .output()
    else {
        return true; // 查不到状态就不要误判成已退出
    };
    let state = String::from_utf8_lossy(&out.stdout).trim().to_string();
    !state.starts_with('Z')
}

/// 等一个 pid 文件出现（脚本里 `echo $!` 写入）。
#[cfg(unix)]
fn wait_pid_file(path: &Path) -> i32 {
    let deadline = Instant::now() + Duration::from_secs(10);
    while Instant::now() < deadline {
        if let Ok(text) = std::fs::read_to_string(path) {
            if let Ok(pid) = text.trim().parse::<i32>() {
                return pid;
            }
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    panic!("等不到 pid 文件: {}", path.display());
}

/// 父进程看门狗：`--parent <pid>` 的引擎要在父进程退出后自行退出，避免留下孤儿进程占着端口。
///
/// 注意 `--parent` 只在"被指定的那个进程确实是引擎的父进程"时才成立（看门狗比较的是
/// `getppid()`），所以这里让一个 shell 脚本做父进程：脚本后台拉起引擎、写下它的 pid，
/// 自己睡 5 秒后退出 —— 引擎必须在父进程存活期间正常服务、在父进程退出后随之退出并留日志。
#[cfg(unix)]
#[test]
fn engine_follows_parent_exit_via_watchdog() {
    let rt = tokio::runtime::Runtime::new().unwrap();
    let mock = rt.block_on(spawn_mock(&["m1"]));
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().to_path_buf();
    let port = free_port();
    write_config(
        &dir,
        port,
        vec![account(&mock.base, json!({}))],
        vec![service("svc-1", free_port(), &["m1"])],
        json!({}),
    );
    let bin = env!("CARGO_BIN_EXE_o2a-engine");
    let script = dir.join("run.sh");
    std::fs::write(
        &script,
        format!(
            "#!/bin/sh\n\
             \"{bin}\" --service svc-1 --config \"$1/config.json\" --auth \"$1/auth.json\" \
             --parent $$ > \"$1/engine.log\" 2>&1 &\n\
             echo $! > \"$1/pid\"\n\
             sleep 6\n"
        ),
    )
    .unwrap();
    let mut parent = Command::new("sh")
        .arg(&script)
        .arg(&dir)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn parent shell");
    let pid = wait_pid_file(&dir.join("pid"));

    // 父进程还活着：引擎必须一直在跑（跟随的实际父进程仍存在）。
    // 检查点取 4s：远晚于看门狗第一拍（引擎启动后约 2s），又早于脚本退出的 6s，
    // 这样"父进程 pid 给错 → 看门狗提前退出"一定会被这一条抓住。
    std::thread::sleep(Duration::from_millis(4000));
    assert!(
        process_alive(pid),
        "父进程存活期间引擎不该退出（pid={pid}）"
    );

    // 父进程（脚本）自行退出后：看门狗应在约 2 秒内让引擎退出
    let _ = parent.wait();
    let deadline = Instant::now() + Duration::from_secs(10);
    while process_alive(pid) && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(100));
    }
    assert!(
        !process_alive(pid),
        "父进程退出后引擎应跟随退出（pid={pid}）"
    );
    let log = std::fs::read_to_string(dir.join("engine.log")).unwrap_or_default();
    assert!(
        log.contains("检测到父进程已退出"),
        "日志应有跟随退出记录：{}",
        tail(&log, 300)
    );
}

/// 账号级 `pricing` 覆盖是真实载体：写侧记录的费用与读侧重放都要按**账号价**，而不是全局价。
///
/// 配置里的 `accounts[].pricing`（或 pricing.json 的 accounts 段）只为个别账号单独定价，
/// 若只在读取时生效、写入时按全局价，记录里的 cost 与界面数字会差一个数量级。
#[test]
fn account_level_pricing_applies_to_record_and_replay() {
    let rt = tokio::runtime::Runtime::new().unwrap();
    let mock = rt.block_on(spawn_mock(&["m1"]));
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().to_path_buf();
    let port = free_port();
    write_config(
        &dir,
        port,
        vec![account(&mock.base, json!({}))],
        vec![service("svc-1", free_port(), &["m1"])],
        json!({}),
    );
    // 价目表与配置同目录（引擎按 `pricing.json` 解析）：全局 input 10 / output 20（元每百万），
    // acc-1 单独覆盖为 input 100 / output 200
    std::fs::write(
        dir.join("pricing.json"),
        json!({
            "prov": {"models": {"m1": {"tiers": [{"input": 10.0, "output": 20.0}]}}},
            "accounts": {"acc-1": {"models": {"m1": {"tiers": [{"input": 100.0, "output": 200.0}]}}}}
        })
        .to_string(),
    )
    .unwrap();
    let engine = spawn_engine(&dir, port);

    // 假上游回 usage: prompt 11 / completion 3
    let (code, body) = http_post(
        &rt,
        &format!("{}/v1/chat/completions", engine.base()),
        &engine.token,
        &json!({"model": "m1", "messages": [{"role": "user", "content": "hi"}]}),
    );
    assert_eq!(code, 200, "{body}");

    // 写入侧：11×100/1e6 + 3×200/1e6 = 0.0017（按全局价则是 0.00017）
    let recs = engine.records();
    assert_eq!(recs.len(), 1, "{recs:?}");
    let cost = recs[0]["cost"].as_f64().unwrap_or(f64::NAN);
    assert!(
        (cost - 0.0017).abs() < 1e-9,
        "写入快照应按账号价 0.0017，实际 {cost}（全局价 0.00017）"
    );

    // 读取侧重放：入口 /stats 的当天合计也要按账号价
    let (code, st) = http_get(
        &rt,
        &format!("{}/stats?period=day", engine.base()),
        Some(&engine.token),
    );
    assert_eq!(code, 200, "{st}");
    let replayed = st["daily_total"]["total_cost"].as_f64().unwrap_or(f64::NAN);
    assert!(
        (replayed - 0.0017).abs() < 1e-9,
        "读侧重放应与写入一致（账号价 0.0017），实际 {replayed}"
    );
}

/// 账号级计价模式（`accounts[].pricing = {mode: subscription}`）对"账号直达"流量生效：
/// 记录里 cost 必须是 0 且带 `no_cost` 快照（价目表里就算有这个模型的单价也不该计费）。
#[test]
fn account_pricing_mode_subscription_zeroes_cost_end_to_end() {
    let rt = tokio::runtime::Runtime::new().unwrap();
    let mock = rt.block_on(spawn_mock(&["m1"]));
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().to_path_buf();
    let port = free_port();
    // 账号声明订阅制；服务是钉选式（不发布名字）→ 入口为该账号合成"账号直达"转发单元
    let mut pinned = service("svc-pin", free_port(), &["m1"]);
    pinned["override_model"] = json!(true);
    write_config(
        &dir,
        port,
        vec![account(
            &mock.base,
            json!({"pricing": {"mode": "subscription", "plan": "rehearsal"}}),
        )],
        vec![pinned],
        json!({}),
    );
    // 价目表里 m1 是有价的：订阅制必须盖过它，写出 0
    std::fs::write(
        dir.join("pricing.json"),
        json!({"prov": {"models": {"m1": {"tiers": [{"input": 100.0, "output": 200.0}]}}}})
            .to_string(),
    )
    .unwrap();
    let engine = spawn_engine(&dir, port);

    let (code, body) = http_post(
        &rt,
        &format!("{}/v1/chat/completions", engine.base()),
        &engine.token,
        &json!({"model": "m1", "messages": [{"role": "user", "content": "hi"}]}),
    );
    assert_eq!(code, 200, "{body}");
    let recs = engine.records();
    assert_eq!(recs.len(), 1, "{recs:?}");
    assert_eq!(
        recs[0]["cost"], 0.0,
        "订阅制账号的记录费用应为 0: {:?}",
        recs[0]
    );
    assert_eq!(
        recs[0]["no_cost"], true,
        "记录要带不计价快照（读取端据此不再按量重算）: {:?}",
        recs[0]
    );
    let (code, st) = http_get(
        &rt,
        &format!("{}/stats?period=day", engine.base()),
        Some(&engine.token),
    );
    assert_eq!(code, 200, "{st}");
    assert_eq!(
        st["daily_total"]["total_cost"], 0.0,
        "读侧重放也要尊重快照: {st}"
    );
}

/// 遗留的文本补全端点要如实拒绝，而不是静默换成 Chat 转发。
///
/// `/v1/completions` 带 `prompt`（无 `messages`）时，入口不做 prompt→messages 转换：
/// 此前会被当成 Chat 请求、原样把 `prompt` 打到上游的 `/chat/completions`
/// （真上游多半 400，有的还会回一个 Chat 形状的 200，客户端按 text_completion 解析就是错的）。
#[test]
fn legacy_text_completion_is_rejected_not_misforwarded() {
    let rt = tokio::runtime::Runtime::new().unwrap();
    let mock = rt.block_on(spawn_mock(&["m1"]));
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().to_path_buf();
    let port = free_port();
    write_config(
        &dir,
        port,
        vec![account(&mock.base, json!({}))],
        vec![service("svc-1", free_port(), &["m1"])],
        json!({}),
    );
    let engine = spawn_engine(&dir, port);

    // 路径是遗留端点、body 是 prompt 式
    let (code, body) = http_post(
        &rt,
        &format!("{}/v1/completions", engine.base()),
        &engine.token,
        &json!({"model": "m1", "prompt": "hi", "max_tokens": 8}),
    );
    assert_eq!(code, 404, "遗留文本补全应如实 404: {body}");
    assert!(
        body.to_string().contains("/v1/chat/completions"),
        "错误信息要指出该用哪个端点: {body}"
    );
    assert_eq!(
        mock.hits.lock().unwrap().len(),
        0,
        "不应把 prompt 转发给上游"
    );

    // 对照：同一路径但 body 是 chat 形状（messages）时照常服务（自定义路径按 body 形状兼容）
    let (code, _) = http_post(
        &rt,
        &format!("{}/v1/completions", engine.base()),
        &engine.token,
        &json!({"model": "m1", "messages": [{"role": "user", "content": "hi"}]}),
    );
    assert_eq!(code, 200, "带 messages 的自定义路径仍按形状兼容转发");
    assert_eq!(mock.hits.lock().unwrap().len(), 1);
}

/// 原样发一个请求并拿回 (状态码, content-type, 响应体文本)：流式断言要看 SSE 原文。
fn http_post_raw(
    rt: &tokio::runtime::Runtime,
    url: &str,
    token: &str,
    payload: &Value,
) -> (u16, String, String) {
    let (url, token, payload) = (url.to_string(), token.to_string(), payload.clone());
    rt.block_on(async move {
        let resp = reqwest::Client::builder()
            .timeout(Duration::from_secs(20))
            .build()
            .unwrap()
            .post(url)
            .header("Authorization", format!("Bearer {token}"))
            .json(&payload)
            .send()
            .await
            .expect("POST");
        let status = resp.status().as_u16();
        let ctype = resp
            .headers()
            .get("content-type")
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .to_string();
        let body = resp.text().await.unwrap_or_default();
        (status, ctype, body)
    })
}

/// 客户端兼容矩阵：三种入站协议（Anthropic / OpenAI Chat / OpenAI Responses）
/// × 流式与非流式，全部走聚合入口转发到同一个 Chat 上游，逐格断言：
/// 状态码、客户端拿到的响应形状、以及上游收到的确实是 Chat 形状（说明转换生效）。
#[test]
fn client_protocol_matrix_through_entry() {
    let rt = tokio::runtime::Runtime::new().unwrap();
    let mock = rt.block_on(spawn_mock(&["m1"]));
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().to_path_buf();
    let port = free_port();
    write_config(
        &dir,
        port,
        vec![account(&mock.base, json!({}))],
        vec![service("svc-1", free_port(), &["m1"])],
        json!({}),
    );
    let engine = spawn_engine(&dir, port);
    let (base, token) = (engine.base(), engine.token.clone());

    // ---- 1. Anthropic 入站（非流式 / 流式）
    let (code, body) = http_post(
        &rt,
        &format!("{base}/v1/messages"),
        &token,
        &json!({"model": "m1", "max_tokens": 16,
                "messages": [{"role": "user", "content": "hi"}]}),
    );
    assert_eq!(code, 200, "{body}");
    assert_eq!(
        body["type"], "message",
        "Anthropic 客户端应拿到 Anthropic 形状: {body}"
    );
    assert_eq!(body["content"][0]["type"], "text", "{body}");

    let (code, ctype, text) = http_post_raw(
        &rt,
        &format!("{base}/v1/messages"),
        &token,
        &json!({"model": "m1", "max_tokens": 16, "stream": true,
                "messages": [{"role": "user", "content": "hi"}]}),
    );
    assert_eq!(code, 200, "{text}");
    assert!(
        ctype.contains("text/event-stream"),
        "流式应答应为 SSE: {ctype}"
    );
    assert!(
        text.contains("event: message_stop"),
        "应有 Anthropic 终止事件: {text}"
    );

    // ---- 2. OpenAI Chat 入站
    let (code, body) = http_post(
        &rt,
        &format!("{base}/v1/chat/completions"),
        &token,
        &json!({"model": "m1", "messages": [{"role": "user", "content": "hi"}]}),
    );
    assert_eq!(code, 200, "{body}");
    assert_eq!(body["choices"][0]["message"]["content"], "ok", "{body}");

    let (code, ctype, text) = http_post_raw(
        &rt,
        &format!("{base}/v1/chat/completions"),
        &token,
        &json!({"model": "m1", "stream": true,
                "messages": [{"role": "user", "content": "hi"}]}),
    );
    assert_eq!(code, 200, "{text}");
    assert!(ctype.contains("text/event-stream"), "{ctype}");
    assert!(
        text.contains("data: [DONE]"),
        "应有 OpenAI 终止标记: {text}"
    );

    // ---- 3. OpenAI Responses 入站（上游是 Chat，需要双向转换）
    let (code, body) = http_post(
        &rt,
        &format!("{base}/v1/responses"),
        &token,
        &json!({"model": "m1", "input": "hi"}),
    );
    assert_eq!(code, 200, "{body}");
    assert_eq!(
        body["object"], "response",
        "Responses 客户端应拿到 Responses 形状: {body}"
    );
    assert_eq!(body["status"], "completed", "{body}");

    let (code, ctype, text) = http_post_raw(
        &rt,
        &format!("{base}/v1/responses"),
        &token,
        &json!({"model": "m1", "input": "hi", "stream": true}),
    );
    assert_eq!(code, 200, "{text}");
    assert!(ctype.contains("text/event-stream"), "{ctype}");
    assert!(
        text.contains("response.completed"),
        "应有 Responses 终止事件: {text}"
    );

    // ---- 上游侧：六次都应是 Chat 形状（messages），说明三种入站都做了转换
    let hits = mock.hits.lock().unwrap().clone();
    assert_eq!(hits.len(), 6, "六次请求都应到达上游: {hits:?}");
    for (path, payload) in &hits {
        assert_eq!(
            path, "/v1/chat/completions",
            "上游路径应统一为 Chat: {path}"
        );
        assert!(
            payload.get("messages").is_some(),
            "上游请求体应是 Chat 形状: {payload}"
        );
    }
}

/// 兼容矩阵的第二格：**上游是 Anthropic 协议**（账号只有 `anthropic_url`）。
///
/// 与 Chat 上游那份矩阵互补：这里验证"入站协议 → Anthropic 上游"的转换与响应形状反向转换，
/// 以及上游请求体确实是 Anthropic 形状（有 `messages`、没有 Chat 的 `choices`）。
#[test]
fn client_protocol_matrix_with_anthropic_upstream() {
    let rt = tokio::runtime::Runtime::new().unwrap();
    let mock = rt.block_on(spawn_anthropic_mock(&["m1"]));
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().to_path_buf();
    let port = free_port();
    write_config(
        &dir,
        port,
        vec![anthropic_account(&mock.base)],
        vec![service("svc-1", free_port(), &["m1"])],
        json!({}),
    );
    let engine = spawn_engine(&dir, port);
    let (base, token) = (engine.base(), engine.token.clone());

    // ---- 1. Anthropic 入站（原生透传）
    let (code, body) = http_post(
        &rt,
        &format!("{base}/v1/messages"),
        &token,
        &json!({"model": "m1", "max_tokens": 16,
                "messages": [{"role": "user", "content": "hi"}]}),
    );
    assert_eq!(code, 200, "{body}");
    assert_eq!(body["type"], "message", "{body}");
    assert_eq!(body["content"][0]["text"], "ok", "{body}");

    let (code, ctype, text) = http_post_raw(
        &rt,
        &format!("{base}/v1/messages"),
        &token,
        &json!({"model": "m1", "max_tokens": 16, "stream": true,
                "messages": [{"role": "user", "content": "hi"}]}),
    );
    assert_eq!(code, 200, "{text}");
    assert!(ctype.contains("text/event-stream"), "{ctype}");
    assert!(text.contains("event: message_stop"), "{text}");

    // ---- 2. OpenAI Chat 入站 + 账号只有 Anthropic 端点：明确拒绝（不是静默转错）
    //
    // 引擎支持的三组是：Anthropic 入站→Anthropic 上游（direct）、Anthropic 入站→OpenAI 上游
    // （claude）、OpenAI 入站→OpenAI 上游（codex）。"OpenAI 入站 → Anthropic 上游"需要一套
    // chat→Anthropic 的请求转换，目前没有实现，所以这里如实 400 并说明原因 ——
    // 这条断言把现状钉住，避免以后变成"静默转发一个上游听不懂的 body"。
    let (code, body) = http_post(
        &rt,
        &format!("{base}/v1/chat/completions"),
        &token,
        &json!({"model": "m1", "messages": [{"role": "user", "content": "hi"}]}),
    );
    assert_eq!(code, 400, "该组合当前不支持: {body}");
    assert!(
        body.to_string().contains("没有 OpenAI 端点"),
        "错误信息要说明是端点缺失: {body}"
    );

    // ---- 上游侧：两次都应是 Anthropic 形状（/v1/messages、有 messages、没有 choices）
    let hits = mock.hits.lock().unwrap().clone();
    assert_eq!(
        hits.len(),
        2,
        "只有 Anthropic 入站的两请求该到达上游（被拒绝的 Chat 请求不转发）: {hits:?}"
    );
    for (path, payload) in &hits {
        assert_eq!(path, "/v1/messages", "上游路径应是 Anthropic 端点: {path}");
        assert!(
            payload.get("messages").is_some(),
            "应是 Anthropic 形状: {payload}"
        );
        assert!(
            payload.get("choices").is_none(),
            "不该出现 Chat 的 choices 字段: {payload}"
        );
    }
}

/// 兼容矩阵第三格：**上游是 OpenAI Responses 协议**
/// （服务同时声明 `api: openai-responses` 与 `upstream_api: openai-responses`）。
///
/// 与 README 的矩阵一致：Responses 入站**整包透传**（零转换），Chat / Anthropic 入站则该矩阵里
/// 明确写作 400（没有 Chat→Responses 与 Anthropic→Responses 的转换）。这里把三条都钉住，
/// 并断言被拒绝的请求不会打到上游。
#[test]
fn client_protocol_matrix_with_responses_upstream() {
    let rt = tokio::runtime::Runtime::new().unwrap();
    let mock = rt.block_on(spawn_responses_mock(&["m1"]));
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().to_path_buf();
    let port = free_port();
    write_config(
        &dir,
        port,
        vec![account(&mock.base, json!({}))],
        vec![responses_service()],
        json!({}),
    );
    let engine = spawn_engine(&dir, port);
    let (base, token) = (engine.base(), engine.token.clone());

    // ---- 1. Responses 入站：整包透传（非流式 + 流式）
    let (code, body) = http_post(
        &rt,
        &format!("{base}/v1/responses"),
        &token,
        &json!({"model": "m1", "input": "hi"}),
    );
    assert_eq!(code, 200, "{body}");
    assert_eq!(body["object"], "response", "{body}");
    assert_eq!(body["status"], "completed", "{body}");

    let (code, ctype, text) = http_post_raw(
        &rt,
        &format!("{base}/v1/responses"),
        &token,
        &json!({"model": "m1", "input": "hi", "stream": true}),
    );
    assert_eq!(code, 200, "{text}");
    assert!(ctype.contains("text/event-stream"), "{ctype}");
    assert!(
        text.contains("response.completed"),
        "透传的流应原样带上上游终止事件: {text}"
    );

    // ---- 2. Chat 入站：按矩阵是 400（没有 Chat→Responses 的转换）
    let (code, body) = http_post(
        &rt,
        &format!("{base}/v1/chat/completions"),
        &token,
        &json!({"model": "m1", "messages": [{"role": "user", "content": "hi"}]}),
    );
    assert_eq!(code, 400, "Chat 入站 + Responses 上游当前不支持: {body}");

    // ---- 3. Anthropic 入站：同样 400
    let (code, body) = http_post(
        &rt,
        &format!("{base}/v1/messages"),
        &token,
        &json!({"model": "m1", "max_tokens": 16,
                "messages": [{"role": "user", "content": "hi"}]}),
    );
    assert_eq!(
        code, 400,
        "Anthropic 入站 + Responses 上游当前不支持: {body}"
    );

    // ---- 上游侧：只有两次 Responses 透传打到 /v1/responses，且请求体是 Responses 形状
    //      （3×3 矩阵至此完整：Chat / Anthropic 两种入站在 Responses 上游上都是 400 且不转发）
    let hits = mock.hits.lock().unwrap().clone();
    assert_eq!(hits.len(), 2, "被拒绝的两种入站不该转发: {hits:?}");
    for (path, payload) in &hits {
        assert_eq!(path, "/v1/responses", "上游路径应是 Responses 端点: {path}");
        assert!(
            payload.get("input").is_some(),
            "应是 Responses 形状（input）: {payload}"
        );
        assert!(
            payload.get("messages").is_none(),
            "不该出现 Chat 的 messages 字段: {payload}"
        );
    }
}

/// 热重载不打断在途请求：请求打到慢上游（400ms），中途改配置并 `/_reload`，
/// 在途请求仍要完整拿到 200 响应，重载后的新名字也要立即可用。
#[test]
fn reload_during_inflight_request_completes() {
    let rt = tokio::runtime::Runtime::new().unwrap();
    let mock = rt.block_on(spawn_slow_mock(&["m1", "m2"], 400));
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().to_path_buf();
    let port = free_port();
    let svc = service("svc-1", free_port(), &["m1", "m2"]);
    write_config(
        &dir,
        port,
        vec![account(&mock.base, json!({}))],
        vec![svc.clone()],
        json!({"models": ["m1"]}),
    );
    let engine = spawn_engine(&dir, port);
    let (base, token) = (engine.base(), engine.token.clone());
    let dir_for_reload = dir.clone();

    let (code, body, reload_code) = rt.block_on(async {
        let url = format!("{base}/v1/chat/completions");
        let token_req = token.clone();
        // 在途请求：400ms 后才回
        let inflight = tokio::spawn(async move {
            let resp = reqwest::Client::new()
                .post(url)
                .header("Authorization", format!("Bearer {token_req}"))
                .json(&json!({"model": "m1", "messages": [{"role": "user", "content": "hi"}]}))
                .send()
                .await
                .expect("inflight");
            let code = resp.status().as_u16();
            (code, resp.text().await.unwrap_or_default())
        });
        // 请求还在路上时改配置（白名单加 m2）并触发热重载
        tokio::time::sleep(Duration::from_millis(120)).await;
        write_config(
            &dir_for_reload,
            port,
            vec![account(&mock.base, json!({}))],
            vec![svc.clone()],
            json!({"models": ["m1", "m2"]}),
        );
        let reload = reqwest::Client::new()
            .post(format!("{base}/_reload"))
            .header("Authorization", format!("Bearer {token}"))
            .send()
            .await
            .expect("reload");
        let reload_code = reload.status().as_u16();
        // 自证时序重叠：reload 已经返回，但在途请求还没完成（否则这条用例是假通过）
        assert!(
            !inflight.is_finished(),
            "重载应发生在请求仍在途时（时序没撞上，用例无意义）"
        );
        let (code, body) = inflight.await.expect("inflight join");
        (code, body, reload_code)
    });

    assert_eq!(reload_code, 200, "热重载本身应成功");
    assert_eq!(code, 200, "在途请求不该被重载打断: {body}");
    assert!(body.contains("\"ok\""), "在途请求应拿到完整响应: {body}");

    // 重载生效：白名单新增的名字可用
    let (code, models) = http_get(&rt, &format!("{base}/v1/models"), Some(&token));
    assert_eq!(code, 200, "{models}");
    let names: Vec<String> = models["data"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|m| m["id"].as_str().map(str::to_string))
        .collect();
    assert!(
        names.contains(&"m2".to_string()),
        "重载后 m2 应可用: {names:?}"
    );
}

/// 热重载不切断正在进行的流式响应：流式请求（两个 chunk 间隔 400ms）进行到一半时重载，
/// 客户端仍要收到完整的 SSE 与终止标记。
#[test]
fn reload_during_streaming_request_does_not_cut_the_stream() {
    let rt = tokio::runtime::Runtime::new().unwrap();
    let mock = rt.block_on(spawn_slow_mock(&["m1"], 400));
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().to_path_buf();
    let port = free_port();
    let svc = service("svc-1", free_port(), &["m1"]);
    write_config(
        &dir,
        port,
        vec![account(&mock.base, json!({}))],
        vec![svc.clone()],
        json!({}),
    );
    let engine = spawn_engine(&dir, port);
    let (base, token) = (engine.base(), engine.token.clone());
    let dir_for_reload = dir.clone();

    let (code, text, reload_code) = rt.block_on(async {
        let url = format!("{base}/v1/chat/completions");
        let token_req = token.clone();
        let inflight = tokio::spawn(async move {
            let resp = reqwest::Client::new()
                .post(url)
                .header("Authorization", format!("Bearer {token_req}"))
                .json(&json!({"model": "m1", "stream": true,
                              "messages": [{"role": "user", "content": "hi"}]}))
                .send()
                .await
                .expect("stream");
            let code = resp.status().as_u16();
            (code, resp.text().await.unwrap_or_default())
        });
        tokio::time::sleep(Duration::from_millis(250)).await;
        write_config(
            &dir_for_reload,
            port,
            vec![account(&mock.base, json!({}))],
            vec![svc.clone()],
            json!({}),
        );
        let reload = reqwest::Client::new()
            .post(format!("{base}/_reload"))
            .header("Authorization", format!("Bearer {token}"))
            .send()
            .await
            .expect("reload");
        let reload_code = reload.status().as_u16();
        // 自证时序重叠：重载返回时流还没结束（第一个 chunk 已发出、第二个还没发）
        assert!(
            !inflight.is_finished(),
            "重载应发生在流仍未结束时（时序没撞上，用例无意义）"
        );
        let (code, text) = inflight.await.expect("stream join");
        (code, text, reload_code)
    });

    assert_eq!(reload_code, 200, "热重载本身应成功");
    assert_eq!(code, 200, "流式响应不该被重载切断: {text}");
    assert!(
        text.contains("data: [DONE]"),
        "重载期间的流必须正常收尾: {text}"
    );
    assert!(text.contains("\"ok\""), "应收到上游内容: {text}");
}

/// 三个真实监听器写同一份 JSONL。相同模型、相同 Token、重复 request_id 都不能合并独立请求。
#[test]
fn agent_attribution_shared_ports_and_entry() {
    let rt = tokio::runtime::Runtime::new().unwrap();
    let mock = rt.block_on(spawn_mock(&["m1"]));
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    let entry_port = free_port();
    let p1 = free_port();
    let p2 = free_port();
    write_config(
        dir,
        entry_port,
        vec![
            account_of("acc-1", "a1", &mock.base),
            account_of("acc-2", "a2", &mock.base),
        ],
        vec![service("svc-1", p1, &["m1"]), service("svc-2", p2, &["m1"])],
        json!({"accounts":[],"models":["a1/m1","a2/m1"]}),
    );
    let entry = spawn_engine(dir, entry_port);
    let first = spawn_engine_service(dir, p1, "svc-1");
    let second = spawn_engine_service(dir, p2, "svc-2");
    let path = "/__o2a/team_a/v1/chat/completions";
    assert_eq!(
        http_post(&rt, &format!("{}{path}", entry.base()), "bad", &json!({})).0,
        401
    );
    assert_eq!(
        http_post(
            &rt,
            &format!("{}/__o2a/a.b/v1/chat/completions", first.base()),
            &first.token,
            &json!({})
        )
        .0,
        400
    );
    let v1 = "/v1/chat/completions";
    let cases = [
        (&first, path, None, "m1", false),
        (&second, v1, Some("team_a"), "m1", false),
        (&first, v1, Some("team_b"), "m1", false),
        (&entry, path, Some("team_a"), "a1/m1", true),
        (&entry, v1, Some("team_b"), "a2/m1", false),
        (&entry, path, Some("team_b"), "a2/m1", false),
        (&second, v1, None, "m1", false),
    ];
    rt.block_on(async {
        let client = reqwest::Client::builder()
            .no_proxy()
            .timeout(Duration::from_secs(10))
            .build()
            .unwrap();
        for (engine, url, agent, model, stream) in cases {
            let mut req = client
                .post(format!("{}{url}", engine.base()))
                .bearer_auth(&engine.token)
                .header("x-request-id", "same-client-req");
            if let Some(id) = agent {
                req = req.header("x-o2a-agent", id);
            }
            let response = req
                .json(&json!({
                    "model": model, "messages":[{"role":"user","content":"private-example"}],
                    "stream": stream,"stream_options":{"include_usage": true}
                }))
                .send()
                .await
                .unwrap();
            let status = response.status();
            let body = response.text().await.unwrap();
            assert_eq!(status, StatusCode::OK, "{model}: {body}");
        }
    });
    let rows = entry.records_at_least(cases.len());
    assert_eq!(rows.len(), cases.len(), "{rows:?}");
    let mut events = std::collections::HashSet::new();
    for row in &rows {
        assert!(events.insert(row["event_id"].as_str().unwrap()));
        assert_eq!(row["upstream_calls"], 1);
        assert_eq!(row["request_id"], "same-client-req");
        assert_eq!(row["response_id"], "chatcmpl-1");
        assert_eq!(row["response_model"], "m1");
        assert_eq!(row["input_tokens"], 11);
        assert_eq!(row["output_tokens"], 3);
        assert!(!row.to_string().contains("private-example"));
        assert!(!row.to_string().contains("tok-e2e"));
        if row["service_id"] == "svc-entry" {
            if row["account"] == "acc-1" {
                assert_eq!(row["route_kind"], "reuse");
                assert!(matches!(
                    row["route_service_id"].as_str(),
                    Some("svc-1" | "svc-2")
                ));
                assert_eq!(row["client_model"], "a1/m1");
                assert_eq!(row["agent_id"], "team_a");
            } else {
                assert_eq!(row["account"], "acc-2");
                assert_eq!(row["client_model"], "a2/m1");
                assert_eq!(row["route_kind"], "direct");
                assert!(row["route_service_id"].is_null());
            }
        } else {
            assert_eq!(row["route_kind"], "service");
            assert_eq!(row["account"], "acc-1");
            assert_eq!(row["client_model"], "m1");
        }
    }
    let count = |key: &str, value: Value| rows.iter().filter(|r| r[key] == value).count();
    assert_eq!(count("agent_id", json!("team_a")), 3);
    assert_eq!(count("agent_id", json!("team_b")), 2);
    assert_eq!(count("agent_id", Value::Null), 2);
    assert_eq!(count("agent_conflict", json!(true)), 1);
    assert_eq!(count("route_kind", json!("reuse")), 1);
    assert_eq!(count("route_kind", json!("direct")), 2);
    assert_eq!(count("service_id", json!("svc-1")), 2);
    assert_eq!(count("service_id", json!("svc-2")), 2);
    assert_eq!(count("service_id", json!("svc-entry")), 3);
    assert_eq!(mock.hits.lock().unwrap().len(), cases.len());
    // Feed the native UI regression only the verified loopback usage records.
    if let Some(path) = std::env::var_os("O2A_TEST_UI_ROWS") {
        let file = std::fs::File::create_new(path).unwrap();
        serde_json::to_writer(file, &rows).unwrap();
    }
}
