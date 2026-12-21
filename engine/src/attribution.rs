//! 每个请求单独持有路由快照、发送计数及上游响应元数据。
//! 流式泵与普通响应共享同一收尾路径，不借用全局/线程状态，也不向上游添加识别信息。

use std::{
    ops::Deref,
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc, OnceLock,
    },
};

use axum::{extract::Request, http::HeaderMap};
use o2a_config::Service;
use serde_json::{json, Map, Value};

use crate::{proxy::StatsMeta, state::ServiceState};

const AGENT: &str = "x-o2a-agent";

fn valid_id(s: &str, max: usize) -> bool {
    !s.is_empty()
        && s.len() <= max
        && !s.starts_with("sk-")
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
}

/// 只为模型 API 消费本地前缀，保留原始查询串。先规范路径，再走原有鉴权。
/// 同时有头和前缀时 append，交由下游检查冲突，不覆盖客户端声明。
pub fn strip_agent_prefix(req: &mut Request) -> Result<(), ()> {
    let Some(tail) = req.uri().path().strip_prefix("/__o2a/") else {
        return Ok(());
    };
    let (id, rest) = tail.split_once('/').ok_or(())?;
    if !valid_id(id, 64) || !(rest.starts_with("v1/") || rest == "models") {
        return Err(());
    }
    let marker = id.parse().map_err(|_| ())?;
    let path = match req.uri().query() {
        Some(q) => format!("/{rest}?{q}"),
        None => format!("/{rest}"),
    };
    *req.uri_mut() = path.parse().map_err(|_| ())?;
    req.headers_mut().append(AGENT, marker);
    Ok(())
}

pub enum Route {
    Service,
    Reuse(String),
    Direct,
}

pub struct RequestState {
    shared: Arc<ServiceState>,
    route: Map<String, Value>,
    attempts: AtomicU64,
    translated_id: OnceLock<String>,
    response_id: OnceLock<String>,
    response_model: OnceLock<String>,
}

impl Deref for RequestState {
    type Target = ServiceState;
    fn deref(&self) -> &ServiceState {
        &self.shared
    }
}

impl RequestState {
    pub fn new(
        shared: Arc<ServiceState>,
        headers: &HeaderMap,
        client_model: &str,
        route: Route,
    ) -> Arc<Self> {
        let mut meta = Map::new();
        let kind = match route {
            Route::Service => "service",
            Route::Direct => "direct",
            Route::Reuse(id) => {
                meta.insert("route_service_id".into(), json!(id));
                "reuse"
            }
        };
        meta.insert("route_kind".into(), json!(kind));
        if !client_model.is_empty()
            && client_model.len() <= 512
            && !client_model.chars().any(char::is_control)
        {
            meta.insert("client_model".into(), json!(client_model));
        }
        if let Some(v) = headers.get(AGENT) {
            match v.to_str() {
                Ok(id) if valid_id(id, 64) && headers.get_all(AGENT).iter().all(|x| x == v) => {
                    meta.insert("agent_id".into(), json!(id));
                }
                _ => {
                    meta.insert("agent_conflict".into(), json!(true));
                }
            }
        }
        let mut ids = headers.get_all("x-request-id").iter();
        if let Some(id) = ids
            .next()
            .and_then(|x| x.to_str().ok())
            .filter(|x| valid_id(x, 128) && ids.next().is_none())
        {
            meta.insert("request_id".into(), json!(id));
        }
        // 即使时间戳精度较低，并发请求也有独立序号。请求 ID 允许重放，不能当作账本主键。
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let event = format!(
            "{:x}-{:x}-{:x}",
            chrono::Utc::now().timestamp_nanos_opt().unwrap_or_default(),
            std::process::id(),
            SEQ.fetch_add(1, Ordering::Relaxed)
        );
        meta.insert("event_id".into(), json!(event));
        Arc::new(Self {
            shared,
            route: meta,
            attempts: AtomicU64::new(0),
            translated_id: OnceLock::new(),
            response_id: OnceLock::new(),
            response_model: OnceLock::new(),
        })
    }

    pub fn attempt(&self) {
        self.attempts.fetch_add(1, Ordering::Relaxed);
    }

    /// 只采信顶层响应对象中的 ID 与模型，不取 tool_call 或 output item 的字段。
    pub fn observe_response(&self, data: &Value) {
        if self.response_id.get().is_none() {
            if let Some(id) = data
                .get("id")
                .and_then(Value::as_str)
                .filter(|v| valid_id(v, 128))
            {
                let _ = self.response_id.set(id.to_owned());
            }
        }
        if self.response_model.get().is_none() {
            if let Some(model) = data
                .get("model")
                .and_then(Value::as_str)
                .filter(|v| !v.is_empty() && v.len() <= 512 && !v.chars().any(char::is_control))
            {
                let _ = self.response_model.set(model.to_owned());
            }
        }
    }

    /// Responses 协议转换会生成客户端可见的新 ID，本地日志也会记这个 ID。
    pub fn observe_translated(&self, data: &Value) {
        if let Some(id) = data
            .get("id")
            .and_then(Value::as_str)
            .filter(|v| valid_id(v, 128))
        {
            let _ = self.translated_id.set(id.to_owned());
        }
    }

    pub fn record(
        &self,
        svc: &Service,
        model: &str,
        usage: &Value,
        error: Option<&str>,
        mut meta: StatsMeta,
    ) {
        meta.route = self.route.clone();
        meta.route.insert(
            "upstream_calls".into(),
            json!(self.attempts.load(Ordering::Relaxed)),
        );
        if let Some(id) = self.translated_id.get().or_else(|| self.response_id.get()) {
            meta.route.insert("response_id".into(), json!(id));
        }
        if let Some(model) = self.response_model.get() {
            meta.route.insert("response_model".into(), json!(model));
        }
        self.shared.stats.record(svc, model, usage, error, meta);
    }
}
