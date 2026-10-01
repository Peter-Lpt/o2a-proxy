//! StatsSink 的 o2a-stats 实现。
//! - 统计禁用（CACHE_STATS_ENABLED）短路
//! - usage 与 error 皆空短路（对齐 `if not usage and not error: return`）
//! - 别名反查：model 记对外名（display_model），upstream_model 传上游名（计价用）
//! - batch：services[].pricing_extra.batch 真值
//! - no_cost：pricing_mode != token
//! - 写盘 offload 到 blocking 线程池

use std::sync::Arc;

use serde_json::{json, Value};

use o2a_config::{PricingMode, Service};
use o2a_stats::stats::Usage;
use o2a_stats::StatsRegistry;

use crate::proxy::{display_model, StatsMeta, StatsSink};

pub struct O2aStatsSink {
    pub registry: Arc<StatsRegistry>,
}

impl O2aStatsSink {
    fn stats_for(&self, svc: &Service) -> Arc<o2a_stats::CacheStats> {
        let no_cost = svc.pricing_mode != PricingMode::Token;
        self.registry.get(
            &svc.name,
            &svc.id,
            &svc.account.id,
            &svc.account.name,
            no_cost,
        )
    }
}

impl StatsSink for O2aStatsSink {
    fn record(
        &self,
        svc: &Service,
        model: &str,
        usage: &Value,
        error: Option<&str>,
        meta: StatsMeta,
    ) {
        if !o2a_stats::is_cache_stats_enabled() {
            return;
        }
        let has_usage = usage.as_object().is_some_and(|m| !m.is_empty());
        if !has_usage && error.is_none() {
            return;
        }
        let display = display_model(svc, model);
        let upstream_model = (display != model).then(|| model.to_string());
        let batch = svc
            .pricing_extra
            .as_ref()
            .and_then(|m| m.get("batch"))
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        let stats = self.stats_for(svc);

        let mut meta_obj = serde_json::Map::new();
        if svc.via_entry {
            meta_obj.insert("via".into(), json!("entry"));
        }
        // 入口维度：老记录只有 via，新记录再带上入口身份与客户端原始请求名。
        if let Some(e) = &svc.entry {
            if !e.name.is_empty() {
                meta_obj.insert("entry".into(), json!(e.name));
            }
            if !e.id.is_empty() {
                meta_obj.insert("entry_id".into(), json!(e.id));
            }
            if !e.requested_model.is_empty() {
                meta_obj.insert("requested_model".into(), json!(e.requested_model));
            }
        }
        // 转发单元种类：入口为"没有非钉选服务"的账号合成的直达服务用固定 id 前缀标识。
        meta_obj.insert(
            "member_kind".into(),
            json!(
                if svc.id.starts_with(crate::entry::ACCOUNT_DIRECT_ID_PREFIX) {
                    "account"
                } else {
                    "service"
                }
            ),
        );
        if let Some(d) = meta.duration_ms {
            meta_obj.insert("duration_ms".into(), json!(d));
        }
        if let Some(d) = meta.first_token_ms {
            meta_obj.insert("first_token_ms".into(), json!(d));
        }
        if let Some(d) = meta.output_tokens_per_sec {
            meta_obj.insert("output_tokens_per_sec".into(), json!(d));
        }
        let meta_val = (!meta_obj.is_empty()).then_some(Value::Object(meta_obj));

        let usage = usage.clone();
        let error = error.map(str::to_string);
        let display_c = display;
        let job = move || {
            stats.record(
                &display_c,
                &Usage::from_value(&usage),
                error.as_deref(),
                meta_val.as_ref(),
                upstream_model.as_deref(),
                batch,
            );
        };
        // 异步上下文 → blocking 线程池（对齐 asyncio.to_thread）；同步测试上下文内联执行
        match tokio::runtime::Handle::try_current() {
            Ok(h) => {
                h.spawn_blocking(job);
            }
            Err(_) => job(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use o2a_config::{Account, ClientKind, ModelsMap, PricingMode, ThinkingMode, UpstreamApi};
    use std::fs;

    fn svc(via_entry: bool) -> Service {
        Service {
            id: "svc-1".into(),
            name: "svc1".into(),
            kind: o2a_config::ServiceKind::Upstream,
            members: Vec::new(),
            providers: Vec::new(),
            account: Account {
                id: "acc-1".into(),
                name: "账号A".into(),
                api_key: "sk-test".into(),
                openai_url: String::new(),
                anthropic_url: String::new(),
                api: String::new(),
                quota_source: "auto".into(),
                quota: None,
                defaults: Default::default(),
            },
            client: ClientKind::Anthropic,
            host: "127.0.0.1".into(),
            port: 0,
            model: "m-main".into(),
            override_model: true,
            max_tokens: 4096,
            api: None,
            upstream_api: UpstreamApi::OpenaiCompletions,
            thinking_mode: ThinkingMode::Auto,
            pricing_mode: PricingMode::Token,
            pricing_extra: None,
            pricing_raw: serde_json::Value::String(String::new()),
            auth_token: String::new(),
            enabled: true,
            autostart: false,
            models: Vec::new(),
            models_map: ModelsMap::default(),
            model_policy: o2a_config::ModelPolicy::Clamp,
            mode_override: None,
            extra_upstream_headers: Vec::new(),
            via_entry,
            entry: None,
        }
    }

    #[test]
    fn entry_marked_requests_persist_via_field() {
        // CACHE_STATS_ENABLED 为进程级 env，m5 的 env 测试可能并发改写，串行化
        let _env = crate::m5_quota::tests::env_lock();
        let dir = tempfile::tempdir().unwrap();
        let sink = O2aStatsSink {
            registry: Arc::new(StatsRegistry::new(dir.path().to_path_buf(), 30, None)),
        };
        let usage = json!({"input_tokens": 1, "output_tokens": 1});

        for via in [false, true] {
            sink.record(&svc(via), "m-up", &usage, None, StatsMeta::default());
        }
        let mut text = String::new();
        for f in fs::read_dir(dir.path()).unwrap().flatten() {
            text.push_str(&fs::read_to_string(f.path()).unwrap_or_default());
        }
        assert_eq!(
            text.matches("\"via\":\"entry\"").count(),
            1,
            "只有入口转发的记录带 via: {text}"
        );
    }

    /// 入口维度落盘：入口身份、客户端原始请求名、转发单元种类与账号名快照。
    #[test]
    fn entry_identity_and_member_kind_persist() {
        let _env = crate::m5_quota::tests::env_lock();
        let dir = tempfile::tempdir().unwrap();
        let sink = O2aStatsSink {
            registry: Arc::new(StatsRegistry::new(dir.path().to_path_buf(), 30, None)),
        };
        let usage = json!({"input_tokens": 1, "output_tokens": 1});

        let mut adapted = svc(false);
        adapted.via_entry = true;
        adapted.entry = Some(o2a_config::EntryRef {
            id: "svc-entry".to_string(),
            name: "聚合".to_string(),
            requested_model: "acc-1/m-up".to_string(),
        });
        sink.record(&adapted, "m-up", &usage, None, StatsMeta::default());

        // 账号直达：id 带入口合成前缀 → member_kind=account
        let mut direct = svc(false);
        direct.id = format!("{}acc-1", crate::entry::ACCOUNT_DIRECT_ID_PREFIX);
        direct.entry = Some(o2a_config::EntryRef {
            id: "svc-entry".to_string(),
            name: "聚合".to_string(),
            requested_model: "m-up".to_string(),
        });
        sink.record(&direct, "m-up", &usage, None, StatsMeta::default());

        let mut text = String::new();
        for f in fs::read_dir(dir.path()).unwrap().flatten() {
            text.push_str(&fs::read_to_string(f.path()).unwrap_or_default());
        }
        assert!(text.contains("\"entry\":\"聚合\""), "{text}");
        assert!(text.contains("\"entry_id\":\"svc-entry\""), "{text}");
        assert!(
            text.contains("\"requested_model\":\"acc-1/m-up\""),
            "{text}"
        );
        assert_eq!(
            text.matches("\"member_kind\":\"service\"").count(),
            1,
            "{text}"
        );
        assert_eq!(
            text.matches("\"member_kind\":\"account\"").count(),
            1,
            "{text}"
        );
        // 账号名快照随记录落盘（账号改名/删除后仍可读）
        assert!(text.contains("\"account_name\":\"账号A\""), "{text}");
    }
}
