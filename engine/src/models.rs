//! `/v1/models` 的双形状渲染：入口聚合端口与单服务端口共用。
//!
//! 条目元数据在装配期定型（[`ModelMeta`]），请求期只序列化；`created_at` 进程级恒定。

use std::sync::OnceLock;

use axum::http::HeaderMap;
use serde_json::{json, Value};

use crate::handlers::query_params;

/// 客户端要的响应形状。
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Shape {
    /// `{"object":"list","data":[{id,object,created,owned_by,...}]}`
    OpenAi,
    /// `{"data":[{type,id,display_name,created_at}],"has_more":false,...}`（Claude 的发现接口）
    Anthropic,
}

/// 一条模型条目的元数据：装配期定型，请求期零计算。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ModelMeta {
    pub id: String,
    /// 展示名（Anthropic 形状的 `display_name`）；默认与 `id` 相同
    pub display_name: String,
    /// 归属（账号显示名；多个用 `,` 连接）
    pub owned_by: String,
    /// 上下文窗口；`None` 时输出 `null`
    pub context: Option<i64>,
    /// 必须使用该名字（钉选式服务或主模型覆盖）
    pub required: bool,
    /// `Some` = 输出 `default` 键；`None` = 不输出
    pub default: Option<bool>,
}

impl ModelMeta {
    pub fn new(id: impl Into<String>, owned_by: impl Into<String>) -> Self {
        let id = id.into();
        Self {
            display_name: id.clone(),
            id,
            owned_by: owned_by.into(),
            context: None,
            required: false,
            default: None,
        }
    }

    pub fn context(mut self, context: Option<i64>) -> Self {
        self.context = context;
        self
    }

    pub fn required(mut self, required: bool) -> Self {
        self.required = required;
        self
    }

    pub fn default_model(mut self, yes: bool) -> Self {
        self.default = Some(yes);
        self
    }
}

/// `created_at` / `created` 的定型值：进程生命周期内恒定。
pub fn created_at() -> &'static str {
    static CREATED_AT: OnceLock<String> = OnceLock::new();
    CREATED_AT.get_or_init(|| chrono::Utc::now().format("%Y-%m-%dT%H:%M:%SZ").to_string())
}

/// 判定响应形状：显式 `?shape=` 优先，其次头部启发式。
///
/// 未知取值退回启发式，避免拼错参数导致拿不到模型列表。
pub fn shape_of(headers: &HeaderMap, query: Option<&str>) -> Shape {
    if let Some(raw) = query_params(query).get("shape") {
        match raw.trim().to_ascii_lowercase().as_str() {
            "anthropic" | "claude" => return Shape::Anthropic,
            "openai" | "oai" => return Shape::OpenAi,
            "" => {}
            other => {
                tracing::debug!("[models] 忽略未知 shape 参数 '{other}'（仅支持 openai/anthropic）")
            }
        }
    }
    if headers.contains_key("anthropic-version") {
        return Shape::Anthropic;
    }
    // Claude Code 只发 `x-api-key`；OpenAI SDK 一律 `Authorization: Bearer`。
    if headers.contains_key("x-api-key") && !headers.contains_key("authorization") {
        return Shape::Anthropic;
    }
    Shape::OpenAi
}

/// OpenAI 形状的单条模型。
pub fn openai_entry(m: &ModelMeta) -> Value {
    json!({
        "id": m.id,
        "object": "model",
        "created": 0,
        "owned_by": m.owned_by,
        "context": m.context,
        "required": m.required,
    })
}

/// OpenAI 形状的列表响应；`default` 只在列表里出现，单条没有该键。
pub fn openai_list(entries: &[ModelMeta]) -> Value {
    let data: Vec<Value> = entries
        .iter()
        .map(|m| {
            let mut v = openai_entry(m);
            if let Some(d) = m.default {
                v["default"] = json!(d);
            }
            v
        })
        .collect();
    json!({"object": "list", "data": data})
}

/// Anthropic 形状的列表响应：Claude Code 的 `/v1/models` 发现接口。
pub fn anthropic_list(entries: &[ModelMeta]) -> Value {
    let created_at = created_at();
    let data: Vec<Value> = entries
        .iter()
        .map(|m| {
            json!({
                "type": "model",
                "id": m.id,
                "display_name": m.display_name,
                "created_at": created_at,
            })
        })
        .collect();
    json!({
        "data": data,
        "has_more": false,
        "first_id": entries.first().map(|m| m.id.clone()),
        "last_id": entries.last().map(|m| m.id.clone()),
    })
}

/// 按形状渲染列表响应体。
pub fn render(shape: Shape, entries: &[ModelMeta]) -> Value {
    match shape {
        Shape::OpenAi => openai_list(entries),
        Shape::Anthropic => anthropic_list(entries),
    }
}

/// 名字表的来源标注：清单从哪来、新不新、有没有账号没取到。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Catalog {
    /// 名字表定型时刻（RFC3339，UTC）；空 = 未知
    pub fetched_at: String,
    /// 拉取失败的账号显示名
    pub failed: Vec<String>,
    /// 由落盘缓存补上名字的账号显示名（名单可能已过期）
    pub cached: Vec<String>,
    /// 上游名字去重总数（跨账号同名只算一个）
    pub upstream_names: usize,
}

impl Catalog {
    /// 是否有降级迹象（失败账号或缓存顶替）。
    pub fn stale(&self) -> bool {
        !self.failed.is_empty() || !self.cached.is_empty()
    }

    pub fn to_value(&self) -> Value {
        let mut v = json!({
            "source": if self.stale() { "degraded" } else { "upstream" },
            "stale": self.stale(),
            "names": 0, // 由调用方补齐
            "upstream_names": self.upstream_names,
        });
        if !self.fetched_at.is_empty() {
            v["fetched_at"] = json!(self.fetched_at);
        }
        if !self.cached.is_empty() {
            v["cached_accounts"] = json!(self.cached);
        }
        if !self.failed.is_empty() {
            v["failed_accounts"] = json!(self.failed);
        }
        v
    }
}

/// 渲染列表响应体并挂上来源标注（`catalog` 为 None 时不挂任何额外键）。
pub fn render_with_catalog(
    shape: Shape,
    entries: &[ModelMeta],
    catalog: Option<&Catalog>,
) -> Value {
    let mut body = render(shape, entries);
    if let Some(c) = catalog {
        let mut v = c.to_value();
        v["names"] = json!(entries.len());
        body["catalog"] = v;
    }
    body
}

#[cfg(test)]
mod tests {
    use super::*;

    fn headers(pairs: &[(&str, &str)]) -> HeaderMap {
        let mut h = HeaderMap::new();
        for (k, v) in pairs {
            h.insert(
                axum::http::HeaderName::from_bytes(k.as_bytes()).unwrap(),
                axum::http::HeaderValue::from_str(v).unwrap(),
            );
        }
        h
    }

    #[test]
    fn shape_param_overrides_heuristic() {
        // x-api-key（Claude 习惯）默认判 Anthropic，但显式 ?shape=openai 必须能翻过来
        let h = headers(&[("x-api-key", "k")]);
        assert_eq!(shape_of(&h, None), Shape::Anthropic);
        assert_eq!(shape_of(&h, Some("shape=openai")), Shape::OpenAi);
        // 反过来：Bearer 客户端要 Anthropic 形状
        let h = headers(&[("authorization", "Bearer k")]);
        assert_eq!(shape_of(&h, None), Shape::OpenAi);
        assert_eq!(shape_of(&h, Some("shape=anthropic")), Shape::Anthropic);
        // 大小写/空白/未知值
        assert_eq!(
            shape_of(&HeaderMap::new(), Some("shape=%20ANTHROPIC%20")),
            Shape::Anthropic
        );
        assert_eq!(
            shape_of(&HeaderMap::new(), Some("shape=bogus")),
            Shape::OpenAi
        );
    }

    #[test]
    fn entries_render_both_shapes() {
        let e = vec![
            ModelMeta::new("m-a", "acc")
                .context(Some(128_000))
                .default_model(true),
            ModelMeta::new("m-b", "acc"),
        ];
        let o = openai_list(&e);
        assert_eq!(o["object"], "list");
        assert_eq!(o["data"][0]["id"], "m-a");
        assert_eq!(o["data"][0]["context"], 128_000);
        assert_eq!(o["data"][0]["default"], true);
        assert!(o["data"][1]["context"].is_null());
        assert!(o["data"][1].get("default").is_none());
        let a = anthropic_list(&e);
        assert_eq!(a["has_more"], false);
        assert_eq!(a["first_id"], "m-a");
        assert_eq!(a["last_id"], "m-b");
        assert_eq!(a["data"][0]["type"], "model");
        assert_eq!(a["data"][0]["display_name"], "m-a");
    }

    #[test]
    fn created_at_is_stable_across_calls() {
        assert_eq!(created_at(), created_at());
    }

    #[test]
    fn catalog_marks_degraded_listing() {
        let e = vec![ModelMeta::new("m-a", "acc")];
        // 无降级：source=upstream、stale=false，且不出现降级字段
        let ok = Catalog {
            fetched_at: "2026-01-01T00:00:00Z".into(),
            failed: vec![],
            cached: vec![],
            upstream_names: 1,
        };
        let v = render_with_catalog(Shape::OpenAi, &e, Some(&ok));
        assert_eq!(v["object"], "list"); // 原有字段不受影响
        assert_eq!(v["catalog"]["source"], "upstream");
        assert_eq!(v["catalog"]["stale"], false);
        assert_eq!(v["catalog"]["names"], 1);
        assert_eq!(v["catalog"]["fetched_at"], "2026-01-01T00:00:00Z");
        assert!(v["catalog"].get("failed_accounts").is_none());
        assert!(v["catalog"].get("cached_accounts").is_none());

        // 有降级：stale=true、两个账号清单都出现；Anthropic 形状同样带标注
        let bad = Catalog {
            fetched_at: String::new(),
            failed: vec!["qoder".into()],
            cached: vec!["wb".into()],
            upstream_names: 0,
        };
        let v = render_with_catalog(Shape::Anthropic, &e, Some(&bad));
        assert_eq!(v["has_more"], false); // 原有字段不受影响
        assert_eq!(v["catalog"]["source"], "degraded");
        assert_eq!(v["catalog"]["stale"], true);
        assert_eq!(v["catalog"]["failed_accounts"][0], "qoder");
        assert_eq!(v["catalog"]["cached_accounts"][0], "wb");
        assert!(v["catalog"].get("fetched_at").is_none());

        // 不传 catalog = 与旧响应完全一致（无 catalog 键）
        let plain = render_with_catalog(Shape::OpenAi, &e, None);
        assert!(plain.get("catalog").is_none());
        assert_eq!(plain, openai_list(&e));
    }
}
