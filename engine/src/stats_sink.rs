//! StatsSink 的 o2a-stats 实现。
//! - 统计禁用（CACHE_STATS_ENABLED）短路
//! - usage 与 error 皆空短路（两者都为空则不记录）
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

        // 元数据只留耗时/吞吐这类运行事实：服务与账号已经是记录的一等字段，
        // 不再旁挂 via / entry / entry_id / member_kind / requested_model。
        let mut meta_obj = serde_json::Map::new();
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
        // 异步上下文 → blocking 线程池；同步测试上下文内联执行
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

    fn svc() -> Service {
        svc_of("svc-1", "svc1", "acc-1", "账号A")
    }

    /// 造一条转发副本：`id`/`name` 是"客户端连的服务身份"，`account` 是"真正转发用的账号"。
    /// 入口转发的副本就是这个形状（服务取入口、账号取成员），所以这里也能造出入口形状。
    fn svc_of(id: &str, name: &str, account_id: &str, account_name: &str) -> Service {
        Service {
            id: id.into(),
            name: name.into(),
            kind: o2a_config::ServiceKind::Upstream,
            members: Vec::new(),
            providers: Vec::new(),
            account: Account {
                id: account_id.into(),
                name: account_name.into(),
                api_key: "sk-test".into(),
                openai_url: String::new(),
                anthropic_url: String::new(),
                image_url: String::new(),
                video_url: String::new(),
                speech_url: String::new(),
                transcription_url: String::new(),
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
            max_tokens: Some(4096),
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
        }
    }

    /// 统计目录下当天 JSONL 的全部文本（断言字段有无用，不解析行）。
    fn records_text(dir: &std::path::Path) -> String {
        let mut text = String::new();
        for f in fs::read_dir(dir).unwrap().flatten() {
            text.push_str(&fs::read_to_string(f.path()).unwrap_or_default());
        }
        text
    }

    /// 记录只表达"客户端连的服务 + 真正转发的账号"：入口形状的副本落盘后，
    /// 服务身份是入口（service / service_id），账号是成员账号；
    /// via / entry / entry_id / member_kind / requested_model 这些旁挂维度不再出现。
    #[test]
    fn record_carries_service_and_account_without_legacy_dimension_keys() {
        // CACHE_STATS_ENABLED 为进程级 env，m5 的 env 测试可能并发改写，串行化
        let _env = crate::m5_quota::tests::env_lock();
        let dir = tempfile::tempdir().unwrap();
        let sink = O2aStatsSink {
            registry: Arc::new(StatsRegistry::new(dir.path().to_path_buf(), 30, None)),
        };
        let usage = json!({"input_tokens": 1, "output_tokens": 1});
        sink.record(
            &svc_of("svc-entry", "聚合", "acc-1", "账号A"),
            "m-up",
            &usage,
            None,
            StatsMeta::default(),
        );

        let text = records_text(dir.path());
        assert!(text.contains("\"service\":\"聚合\""), "{text}");
        assert!(text.contains("\"service_id\":\"svc-entry\""), "{text}");
        assert!(text.contains("\"account\":\"acc-1\""), "{text}");
        assert!(text.contains("\"account_name\":\"账号A\""), "{text}");
        for key in ["via", "entry", "entry_id", "member_kind", "requested_model"] {
            assert!(
                !text.contains(&format!("\"{key}\":")),
                "记录不应再写 {key}：{text}"
            );
        }
    }

    /// 直连（非入口）服务的记录形状不变：service / service_id 就是成员服务自己，
    /// 账号仍是它绑定的账号。
    #[test]
    fn direct_service_record_keeps_own_identity() {
        let _env = crate::m5_quota::tests::env_lock();
        let dir = tempfile::tempdir().unwrap();
        let sink = O2aStatsSink {
            registry: Arc::new(StatsRegistry::new(dir.path().to_path_buf(), 30, None)),
        };
        let usage = json!({"input_tokens": 1, "output_tokens": 1});
        sink.record(&svc(), "m-up", &usage, None, StatsMeta::default());

        let text = records_text(dir.path());
        assert!(text.contains("\"service\":\"svc1\""), "{text}");
        assert!(text.contains("\"service_id\":\"svc-1\""), "{text}");
        assert!(text.contains("\"account\":\"acc-1\""), "{text}");
    }

    /// 同一个入口服务下的两个账号必须分别落账：按账号统计与额度归属都以记录里的
    /// `account` 为准，两条记录各自带着自己的账号与账号名快照。
    #[test]
    fn two_accounts_under_one_entry_land_separately() {
        let _env = crate::m5_quota::tests::env_lock();
        let dir = tempfile::tempdir().unwrap();
        let sink = O2aStatsSink {
            registry: Arc::new(StatsRegistry::new(dir.path().to_path_buf(), 30, None)),
        };
        let usage = json!({"input_tokens": 1, "output_tokens": 1});
        // 同一入口 id/name，两个成员账号
        for (acc, name) in [("acc-1", "账号A"), ("acc-2", "账号B")] {
            sink.record(
                &svc_of("svc-entry", "聚合", acc, name),
                "m-up",
                &usage,
                None,
                StatsMeta::default(),
            );
        }

        let text = records_text(dir.path());
        assert_eq!(text.matches("\"account\":\"acc-1\"").count(), 1, "{text}");
        assert_eq!(text.matches("\"account\":\"acc-2\"").count(), 1, "{text}");
        assert_eq!(
            text.matches("\"service_id\":\"svc-entry\"").count(),
            2,
            "两条记录都应属于入口服务：{text}"
        );
    }
}
