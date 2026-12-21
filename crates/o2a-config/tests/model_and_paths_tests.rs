//! 鉴权配置、mode 推导、URL/路径解析测试。

use std::fs;
use std::path::Path;
use std::sync::Mutex;

use serde_json::json;

use o2a_config::{
    load_accounts_at, load_auth_from, load_config_at, new_service_id, normalize_image_url,
    normalize_openai_url, normalize_pricing_value, normalize_speech_url,
    normalize_transcription_url, normalize_video_url, parse_openai_api, resolve_api_key,
    resolve_auth_path, resolve_plans_path, resolve_pricing_path, responses_url, Account,
    ClientKind, DispatchMode, ModelPolicy, OpenaiApi, PricingMode, Service, ServiceKind,
    ThinkingMode, UpstreamApi, ENTRY_SERVICE_ID,
};

fn make_account(openai_url: &str, anthropic_url: &str) -> Account {
    Account {
        id: "a1".to_string(),
        name: "a1".to_string(),
        api_key: "k".to_string(),
        openai_url: normalize_openai_url(openai_url),
        anthropic_url: anthropic_url.to_string(),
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

fn make_service(account: Account, client: ClientKind) -> Service {
    Service {
        id: new_service_id(),
        name: "s1".to_string(),
        account,
        client,
        host: "127.0.0.1".to_string(),
        port: 18000,
        model: "m1".to_string(),
        override_model: true,
        max_tokens: Some(4096),
        api: None,
        upstream_api: UpstreamApi::OpenaiCompletions,
        thinking_mode: ThinkingMode::Auto,
        pricing_mode: PricingMode::Token,
        pricing_extra: None,
        pricing_raw: json!(""),
        auth_token: String::new(),
        enabled: true,
        autostart: false,
        models: Vec::new(),
        models_map: Default::default(),
        model_policy: ModelPolicy::Clamp,
        mode_override: None,
        extra_upstream_headers: Vec::new(),
        kind: ServiceKind::Upstream,
        members: Vec::new(),
        providers: Vec::new(),
    }
}

// ---------- Account.kind / valid 推导 ----------

#[test]
fn test_account_kind_matrix() {
    let both = make_account("https://o.example.com", "https://a.example.com");
    assert_eq!(both.kind(), o2a_config::AccountKind::Both);
    assert!(both.valid());

    let openai_only = make_account("https://o.example.com", "");
    assert_eq!(openai_only.kind(), o2a_config::AccountKind::Openai);

    let anthropic_only = make_account("", "https://a.example.com");
    assert_eq!(anthropic_only.kind(), o2a_config::AccountKind::Anthropic);

    let invalid = make_account("", "");
    assert_eq!(invalid.kind(), o2a_config::AccountKind::Invalid);
    assert!(!invalid.valid());

    let no_key = make_account("https://o.example.com", "");
    let mut no_key = no_key;
    no_key.api_key = String::new();
    assert!(!no_key.valid());
}

// ---------- Service.mode 推导矩阵（api × kind × client 回退链） ----------

#[test]
fn test_mode_api_anthropic_messages_by_kind() {
    // api=anthropic-messages：kind=anthropic/both → direct；kind=openai → claude
    let mut svc = make_service(make_account("", "https://a.example.com"), ClientKind::Auto);
    svc.api = Some(OpenaiApi::AnthropicMessages);
    assert_eq!(svc.mode(), DispatchMode::Direct);

    let mut both = make_service(
        make_account("https://o.example.com", "https://a.example.com"),
        ClientKind::Auto,
    );
    both.api = Some(OpenaiApi::AnthropicMessages);
    assert_eq!(both.mode(), DispatchMode::Direct);

    let mut openai_kind = make_service(make_account("https://o.example.com", ""), ClientKind::Auto);
    openai_kind.api = Some(OpenaiApi::AnthropicMessages);
    assert_eq!(openai_kind.mode(), DispatchMode::Claude);
}

#[test]
fn test_mode_api_openai_is_codex() {
    for api in [OpenaiApi::OpenaiCompletions, OpenaiApi::OpenaiResponses] {
        let mut svc = make_service(make_account("https://o.example.com", ""), ClientKind::Auto);
        svc.api = Some(api);
        assert_eq!(svc.mode(), DispatchMode::Codex);
    }
}

#[test]
fn test_mode_client_fallback_chain() {
    // client=openai → codex（不做 kind 检查）
    let svc = make_service(
        make_account("https://o.example.com", ""),
        ClientKind::Openai,
    );
    assert_eq!(svc.mode(), DispatchMode::Codex);

    // client=anthropic：账号有 anthropic 端点 → 透传；只有 openai 端点 → 转换
    let direct = make_service(
        make_account("", "https://a.example.com"),
        ClientKind::Anthropic,
    );
    assert_eq!(direct.mode(), DispatchMode::Direct);
    let claude = make_service(
        make_account("https://o.example.com", ""),
        ClientKind::Anthropic,
    );
    assert_eq!(claude.mode(), DispatchMode::Claude);

    // client=auto 且未声明 api → Auto（请求时识别）
    let auto = make_service(make_account("https://o.example.com", ""), ClientKind::Auto);
    assert_eq!(auto.mode(), DispatchMode::Auto);
}

#[test]
fn test_with_mode_override_semantics() {
    let mut svc = make_service(make_account("https://o.example.com", ""), ClientKind::Auto);
    svc.auth_token = "sk-t".to_string();
    svc.override_model = false;
    let svc2 = svc.with_mode(DispatchMode::Codex);
    assert_eq!(svc2.mode(), DispatchMode::Codex);
    assert_eq!(svc2.auth_token, "sk-t"); // with_mode 保留 auth_token
    assert!(!svc2.override_model);
    assert!(svc2.mode_override.is_some());
    // 原服务不受影响（不共享状态）
    assert_eq!(svc.mode(), DispatchMode::Auto);
    assert!(svc.mode_override.is_none());
}

#[test]
fn test_target_url_and_reverse_models_map() {
    let mut direct = make_service(
        make_account("", "https://a.example.com/v1/messages"),
        ClientKind::Anthropic,
    );
    direct.api = Some(OpenaiApi::AnthropicMessages);
    assert_eq!(direct.target_url(), "https://a.example.com/v1/messages");

    let codex = make_service(
        make_account("https://o.example.com/v1", ""),
        ClientKind::Openai,
    );
    assert_eq!(
        codex.target_url(),
        "https://o.example.com/v1/chat/completions"
    );

    let mut mapped = make_service(
        make_account("https://o.example.com/v1", ""),
        ClientKind::Openai,
    );
    mapped.models_map = o2a_config::ModelsMap(vec![
        ("对外名".to_string(), "upstream-a".to_string()),
        ("alias2".to_string(), "upstream-b".to_string()),
        ("skip-empty".to_string(), String::new()),
    ]);
    let rev = mapped.models_map.reverse();
    assert_eq!(rev.len(), 2); // 空上游名被过滤
    assert!(rev.contains(&("upstream-a".to_string(), "对外名".to_string())));
    assert!(mapped.models_map.get("对外名") == Some("upstream-a"));
}

// ---------- load_config：services[].auth_token 解析 ----------

#[test]
fn test_load_config_reads_auth_token() {
    let tmp = tempfile::tempdir().unwrap();
    let cfg = json!({
        "auth_token": "sk-global",
        "accounts": [{"id": "acc-1", "name": "a", "api_key": "k",
                       "openai_url": "https://api.example.com/v1"}],
        "services": [
            {"comment": "t1", "account": "acc-1", "client": "openai",
             "listen_address": 18001, "model": "m1", "auth_token": "  sk-t1  "},
            {"comment": "t2", "account": "acc-1", "client": "openai",
             "listen_address": 18002, "model": "m2"}
        ]
    });
    let p = tmp.path().join("config.json");
    fs::write(&p, cfg.to_string()).unwrap();
    let services = load_config_at(&p);
    let t1 = services.iter().find(|s| s.name == "t1").unwrap();
    let t2 = services.iter().find(|s| s.name == "t2").unwrap();
    assert_eq!(t1.auth_token, "sk-t1"); // 服务级覆盖全局 + strip
    assert_eq!(t2.auth_token, "sk-global"); // 服务级缺省 → 顶层全局兜底
}

// ---------- auth.json 解析（load_auth + resolve_api_key） ----------

#[test]
fn test_load_auth_forms_and_meta_keys() {
    let tmp = tempfile::tempdir().unwrap();
    let p = tmp.path().join("auth.json");
    fs::write(
        &p,
        json!({
            "_readme": "元键跳过",
            "acc-1": {"type": "api_key", "key": "sk-dict"},
            "我的账号": "sk-str",
            "empty-dict": {},
            "null-key": {"key": null}
        })
        .to_string(),
    )
    .unwrap();
    let auth = load_auth_from(&p);
    assert_eq!(auth.get("acc-1").map(String::as_str), Some("sk-dict"));
    assert_eq!(auth.get("我的账号").map(String::as_str), Some("sk-str"));
    assert_eq!(auth.get("empty-dict").map(String::as_str), Some("")); // dict 无 key → ""
    assert_eq!(auth.get("null-key").map(String::as_str), Some(""));
    assert!(!auth.contains_key("_readme"));
}

#[test]
fn test_resolve_api_key_priority() {
    let mut auth = std::collections::HashMap::new();
    auth.insert("acc-1".to_string(), "sk-by-id".to_string());
    auth.insert("acc-name".to_string(), "sk-by-name".to_string());
    // id 优先
    assert_eq!(
        resolve_api_key(&auth, "acc-1", "acc-name", "embedded"),
        "sk-by-id"
    );
    // name 兜底
    assert_eq!(
        resolve_api_key(&auth, "acc-x", "acc-name", "embedded"),
        "sk-by-name"
    );
    // 全缺 → 内嵌
    assert_eq!(
        resolve_api_key(&auth, "acc-x", "acc-y", "embedded"),
        "embedded"
    );
    // 空串视为未提供（继续回退）
    auth.insert("acc-empty".to_string(), String::new());
    assert_eq!(
        resolve_api_key(&auth, "acc-empty", "acc-y", "embedded"),
        "embedded"
    );
}

#[test]
fn test_auth_path_follows_config_dir() {
    let cfg = Path::new("/some/dir/config.json");
    assert_eq!(resolve_auth_path(cfg), Path::new("/some/dir/auth.json"));
}

// ---------- URL 归一化（base.py 行为） ----------

#[test]
fn test_normalize_openai_url() {
    assert_eq!(
        normalize_openai_url("https://api.deepseek.com"),
        "https://api.deepseek.com/chat/completions"
    );
    assert_eq!(
        normalize_openai_url("https://x.example.com/compatible-mode/v1"),
        "https://x.example.com/compatible-mode/v1/chat/completions"
    );
    assert_eq!(
        normalize_openai_url("https://x.example.com/v1/chat/completions"),
        "https://x.example.com/v1/chat/completions"
    );
    assert_eq!(normalize_openai_url(""), "");
    assert_eq!(
        normalize_openai_url("  https://y.example.com/  "),
        "https://y.example.com/chat/completions"
    );
}

#[test]
fn test_normalize_image_url() {
    assert_eq!(
        normalize_image_url("", "https://x.example.com/v1/chat/completions"),
        "https://x.example.com/v1/images/generations"
    );
    assert_eq!(
        normalize_image_url("", "https://x.example.com/v1"),
        "https://x.example.com/v1/images/generations"
    );
    assert_eq!(normalize_image_url("", ""), "");
    assert_eq!(
        normalize_image_url("https://x.example.com/v1/images/generations/", ""),
        "https://x.example.com/v1/images/generations"
    );
    assert_eq!(
        normalize_image_url("https://x.example.com/v1/chat/completions", ""),
        "https://x.example.com/v1/images/generations"
    );
    assert_eq!(
        normalize_image_url("https://x.example.com/compatible-mode/v1", ""),
        "https://x.example.com/compatible-mode/v1/images/generations"
    );
    // DashScope 原生完整端点是 `/generation` 结尾，必须原样保留
    let native =
        "https://dashscope.example.com/api/v1/services/aigc/multimodal-generation/generation";
    assert_eq!(normalize_image_url(native, ""), native);
}

#[test]
fn test_openai_images_protocol_and_dispatch_mode() {
    assert_eq!(
        parse_openai_api("openai-images", "s"),
        Some(OpenaiApi::OpenaiImages)
    );
    let mut svc = make_service(make_account("", ""), ClientKind::Auto);
    svc.api = Some(OpenaiApi::OpenaiImages);
    assert_eq!(svc.mode(), DispatchMode::Images);
    assert_eq!(svc.mode().as_str(), "images");
    assert_eq!(UpstreamApi::default(), UpstreamApi::OpenaiCompletions);
}

#[test]
fn test_load_config_parses_image_endpoint_and_upstream() {
    let tmp = tempfile::tempdir().unwrap();
    let p = tmp.path().join("config.json");
    fs::write(
        &p,
        json!({
            "accounts": [
                {
                    "id": "acc-1", "name": "img", "api_key": "k",
                    "image_url": "https://dashscope.example.com/api/v1/services/aigc/multimodal-generation/generation"
                },
                {
                    "id": "acc-2", "name": "img2", "api_key": "k",
                    "openai_url": "https://x.example.com/v1"
                }
            ],
            "services": [
                {
                    "comment": "img-svc", "account": "acc-1", "api": "openai-images",
                    "upstream_api": "dashscope-images", "listen_address": 18100,
                    "model": "qwen-image-3.0"
                },
                {
                    "comment": "img-svc2", "account": "acc-2", "api": "openai-images",
                    "listen_address": 18101, "model": "gpt-image-1"
                }
            ]
        })
        .to_string(),
    )
    .unwrap();
    let services = load_config_at(&p);
    let a = services.iter().find(|s| s.name == "img-svc").unwrap();
    assert_eq!(a.api, Some(OpenaiApi::OpenaiImages));
    assert_eq!(a.upstream_api, UpstreamApi::DashscopeImages);
    assert_eq!(
        a.account.image_url,
        "https://dashscope.example.com/api/v1/services/aigc/multimodal-generation/generation"
    );
    assert!(a.account.valid(), "只有图片端点的账号也应可服务");
    let b = services.iter().find(|s| s.name == "img-svc2").unwrap();
    assert_eq!(
        b.upstream_api,
        UpstreamApi::OpenaiCompletions,
        "缺省沿用透传"
    );
    assert_eq!(
        b.account.image_url,
        "https://x.example.com/v1/images/generations"
    );
}

#[test]
fn test_normalize_media_urls() {
    assert_eq!(
        normalize_video_url("", "https://x.example.com/v1/chat/completions"),
        "https://x.example.com/v1/videos"
    );
    assert_eq!(
        normalize_video_url("", "https://x.example.com/v1"),
        "https://x.example.com/v1/videos"
    );
    let native_video =
        "https://dashscope.example.com/api/v1/services/aigc/video-generation/video-synthesis";
    assert_eq!(normalize_video_url(native_video, ""), native_video);
    assert_eq!(
        normalize_speech_url("", "https://x.example.com/v1/chat/completions"),
        "https://x.example.com/v1/audio/speech"
    );
    let native_tts = "https://dashscope.example.com/api/v1/services/audio/tts/SpeechSynthesizer";
    assert_eq!(normalize_speech_url(native_tts, ""), native_tts);
    assert_eq!(
        normalize_transcription_url("", "https://x.example.com/v1/chat/completions"),
        "https://x.example.com/v1/audio/transcriptions"
    );
    let native_asr =
        "https://dashscope.example.com/api/v1/services/aigc/multimodal-generation/generation";
    assert_eq!(normalize_transcription_url(native_asr, ""), native_asr);
}

#[test]
fn test_video_audio_protocols_and_dispatch_modes() {
    assert_eq!(
        parse_openai_api("openai-videos", "s"),
        Some(OpenaiApi::OpenaiVideos)
    );
    assert_eq!(
        parse_openai_api("openai-audio", "s"),
        Some(OpenaiApi::OpenaiAudio)
    );
    let mut svc = make_service(make_account("", ""), ClientKind::Auto);
    svc.api = Some(OpenaiApi::OpenaiVideos);
    assert_eq!(svc.mode(), DispatchMode::Videos);
    assert_eq!(svc.mode().as_str(), "videos");
    svc.api = Some(OpenaiApi::OpenaiAudio);
    assert_eq!(svc.mode(), DispatchMode::Audio);
    assert_eq!(svc.mode().as_str(), "audio");
}

#[test]
fn test_load_config_parses_video_audio_endpoints() {
    let tmp = tempfile::tempdir().unwrap();
    let p = tmp.path().join("config.json");
    fs::write(
        &p,
        json!({
            "accounts": [{
                "id": "acc-1", "name": "media", "api_key": "k",
                "video_url": "https://dashscope.example.com/api/v1/services/aigc/video-generation/video-synthesis",
                "speech_url": "https://dashscope.example.com/api/v1/services/audio/tts/SpeechSynthesizer",
                "transcription_url": "https://dashscope.example.com/api/v1/services/aigc/multimodal-generation/generation"
            }],
            "services": [
                {
                    "comment": "video", "account": "acc-1", "api": "openai-videos",
                    "upstream_api": "dashscope-videos", "listen_address": 18110,
                    "model": "qwen-video"
                },
                {
                    "comment": "audio", "account": "acc-1", "api": "openai-audio",
                    "upstream_api": "dashscope-audio", "listen_address": 18111,
                    "model": "qwen-audio"
                }
            ]
        })
        .to_string(),
    )
    .unwrap();
    let services = load_config_at(&p);
    let v = services.iter().find(|s| s.name == "video").unwrap();
    assert_eq!(v.api, Some(OpenaiApi::OpenaiVideos));
    assert_eq!(v.upstream_api, UpstreamApi::DashscopeVideos);
    assert!(v.account.valid(), "只有视频/音频端点的账号也应可服务");
    assert_eq!(
        v.account.video_url,
        "https://dashscope.example.com/api/v1/services/aigc/video-generation/video-synthesis"
    );
    let a = services.iter().find(|s| s.name == "audio").unwrap();
    assert_eq!(a.api, Some(OpenaiApi::OpenaiAudio));
    assert_eq!(a.upstream_api, UpstreamApi::DashscopeAudio);
    assert!(a.account.speech_url.ends_with("/SpeechSynthesizer"));
    assert!(a
        .account
        .transcription_url
        .ends_with("/multimodal-generation/generation"));
}

#[test]
fn test_responses_url() {
    assert_eq!(
        responses_url("https://api.deepseek.com/chat/completions"),
        "https://api.deepseek.com/v1/responses"
    );
    assert_eq!(
        responses_url("https://x.example.com/v1/chat/completions"),
        "https://x.example.com/v1/responses"
    );
}

// ---------- pricing 路径解析（O2A_PRICING / O2A_PLANS，docs §3.1） ----------

static ENV_LOCK: Mutex<()> = Mutex::new(());

#[test]
fn test_pricing_plans_path_resolution_order() {
    let _guard = ENV_LOCK.lock().unwrap();
    let tmp = tempfile::tempdir().unwrap();
    let cfg = tmp.path().join("config.json");

    // 1) config 同目录
    std::env::remove_var("O2A_PRICING");
    std::env::remove_var("O2A_PLANS");
    assert_eq!(
        resolve_pricing_path(Some(&cfg)),
        tmp.path().join("pricing.json")
    );
    assert_eq!(
        resolve_plans_path(Some(&cfg)),
        tmp.path().join("plans.json")
    );

    // 2) env 优先（目录形态 → 目录下文件）
    let env_dir = tempfile::tempdir().unwrap();
    std::env::set_var("O2A_PRICING", env_dir.path());
    std::env::set_var("O2A_PLANS", env_dir.path().join("custom.json"));
    assert_eq!(
        resolve_pricing_path(Some(&cfg)),
        env_dir.path().join("pricing.json")
    );
    assert_eq!(
        resolve_plans_path(Some(&cfg)),
        env_dir.path().join("custom.json")
    );

    // 3) 无 config → cwd 相对路径
    std::env::remove_var("O2A_PRICING");
    std::env::remove_var("O2A_PLANS");
    assert_eq!(resolve_pricing_path(None), Path::new("pricing.json"));

    std::env::remove_var("O2A_PRICING");
    std::env::remove_var("O2A_PLANS");
}

// ---------- 环境变量单服务回退 ----------

#[test]
fn test_env_fallback_single_service() {
    let _guard = ENV_LOCK.lock().unwrap();
    let tmp = tempfile::tempdir().unwrap();
    let p = tmp.path().join("nonexistent.json"); // config 不存在
    std::env::set_var("DASHSCOPE_API_KEY", "sk-env");
    std::env::remove_var("DASHSCOPE_URL");
    std::env::remove_var("PROXY_HOST");
    std::env::remove_var("PROXY_PORT");
    std::env::remove_var("PROXY_MODEL");
    std::env::remove_var("PROXY_MAX_TOKENS");
    let services = load_config_at(&p);
    std::env::remove_var("DASHSCOPE_API_KEY");

    assert_eq!(services.len(), 1);
    let s = &services[0];
    assert_eq!(s.name, "default");
    assert_eq!(s.account.id, "acc-env");
    assert_eq!(s.account.api_key, "sk-env");
    assert_eq!(
        s.account.openai_url,
        "https://dashscope.aliyuncs.com/compatible-mode/v1/chat/completions"
    );
    assert_eq!(s.port, 8317);
    assert_eq!(s.model, "qwen-plus");
    assert_eq!(
        s.max_tokens, None,
        "未声明 PROXY_MAX_TOKENS → 不注入（不再兜 4096）"
    );
    assert_eq!(s.mode(), DispatchMode::Auto);
}

// ---------- StatsSettings（env 优先，等价 setdefault） ----------

#[test]
fn test_stats_settings_resolution() {
    use o2a_config::StatsSettings;
    let _guard = ENV_LOCK.lock().unwrap();
    let cfg = json!({
        "cache_stats_enabled": false,
        "cache_stats_dir": "from/config",
        "cache_stats_retention_days": 7
    });

    // 无 env：config 值生效
    for k in [
        "CACHE_STATS_ENABLED",
        "CACHE_STATS_DIR",
        "CACHE_STATS_RETENTION_DAYS",
    ] {
        std::env::remove_var(k);
    }
    let s = o2a_config::resolve_stats_settings(&cfg);
    assert_eq!(
        s,
        StatsSettings {
            enabled: false,
            dir: "from/config".into(),
            retention_days: 7
        }
    );

    // env 已设置：env 优先（setdefault 语义）
    std::env::set_var("CACHE_STATS_ENABLED", "true");
    std::env::set_var("CACHE_STATS_DIR", "/env/dir");
    std::env::set_var("CACHE_STATS_RETENTION_DAYS", "3");
    let s = o2a_config::resolve_stats_settings(&cfg);
    assert!(s.enabled);
    assert_eq!(s.dir, Path::new("/env/dir"));
    assert_eq!(s.retention_days, 3);

    for k in [
        "CACHE_STATS_ENABLED",
        "CACHE_STATS_DIR",
        "CACHE_STATS_RETENTION_DAYS",
    ] {
        std::env::remove_var(k);
    }
}

// ---------- normalize_pricing_value 单元 ----------

#[test]
fn test_normalize_pricing_value_unit() {
    let (m, e) = normalize_pricing_value(&json!("none"));
    assert!(matches!(m, PricingMode::Subscription));
    assert!(e.is_none());

    let (m, e) = normalize_pricing_value(
        &json!({"mode": "subscription", "plan": "p1", "quota_source": "codex"}),
    );
    assert!(matches!(m, PricingMode::Subscription));
    assert_eq!(e.unwrap().len(), 2);

    // mode 空 → 默认 token
    let (m, _) = normalize_pricing_value(&json!({"plan": "p1"}));
    assert!(matches!(m, PricingMode::Token));

    // 非法 mode → token 且 extra 丢弃
    let (m, e) = normalize_pricing_value(&json!({"mode": "bogus", "plan": "p1"}));
    assert!(matches!(m, PricingMode::Token));
    assert!(e.is_none());

    // 非法字符串 → token
    let (m, _) = normalize_pricing_value(&json!("bogus"));
    assert!(matches!(m, PricingMode::Token));
}

// ---------- 账号级转发默认值（accounts[].defaults 端到端） ----------

/// accounts[] 里的账号级参数（max_tokens / context_1m / thinking_mode / pricing）
/// 经 `load_accounts_at` 与 `load_config_at`（服务内嵌账号）两条路径读出口径一致。
#[test]
fn test_account_defaults_round_trip_from_config() {
    let tmp = tempfile::tempdir().unwrap();
    let p = tmp.path().join("config.json");
    fs::write(
        &p,
        json!({
            "auth_token": "tk",
            "accounts": [
                {"id": "acc-1", "name": "a1", "api_key": "k",
                 "openai_url": "https://api.example.com/v1",
                 "max_tokens": "131072",
                 "context_1m": true,
                 "thinking_mode": "passthrough",
                 "pricing": {"mode": "subscription", "plan": "glm"}},
                // 一字不声明的账号：全默认（未声明）
                {"id": "acc-2", "name": "a2", "api_key": "k2",
                 "openai_url": "https://api.example.com/v1"},
                // 字符串形态 pricing："none" 原样保留
                {"id": "acc-3", "name": "a3", "api_key": "k3",
                 "openai_url": "https://api.example.com/v1",
                 "pricing": "none"},
                // 非法 pricing 类型：忽略（等价未声明）
                {"id": "acc-4", "name": "a4", "api_key": "k4",
                 "openai_url": "https://api.example.com/v1",
                 "pricing": 7,
                 "max_tokens": 0},
            ],
            "services": [
                {"id": "svc-1", "comment": "s1", "account": "acc-1",
                 "listen_address": 18011, "model": "m1"},
            ],
        })
        .to_string(),
    )
    .unwrap();

    let accts = load_accounts_at(&p);
    assert_eq!(accts.len(), 4);
    let by_id = |id: &str| accts.iter().find(|a| a.id == id).unwrap();

    let a1 = by_id("acc-1");
    assert_eq!(a1.defaults.max_tokens, Some(131072));
    assert!(a1.defaults.context_1m);
    assert_eq!(a1.defaults.thinking_mode, Some(ThinkingMode::Passthrough));
    assert_eq!(
        a1.defaults.pricing_raw,
        Some(json!({"mode": "subscription", "plan": "glm"}))
    );
    // 账号级参数不落到服务字段上：服务自身的 max_tokens/thinking_mode 仍按服务声明解析
    assert_eq!(a1.quota_source, "auto");

    let a2 = by_id("acc-2");
    assert_eq!(a2.defaults.max_tokens, None);
    assert!(!a2.defaults.context_1m);
    assert_eq!(a2.defaults.thinking_mode, None);
    assert!(a2.defaults.pricing_raw.is_none());

    let a3 = by_id("acc-3");
    assert_eq!(a3.defaults.pricing_raw, Some(json!("none")));

    let a4 = by_id("acc-4");
    assert!(a4.defaults.pricing_raw.is_none(), "非法 pricing 类型被忽略");
    assert_eq!(a4.defaults.max_tokens, None, "max_tokens <= 0 按未声明");

    // load_config_at：服务内嵌的账号副本带同一份账号级默认值
    let services = load_config_at(&p);
    let s1 = services.iter().find(|s| s.id == "svc-1").unwrap();
    assert_eq!(s1.account.id, "acc-1");
    assert_eq!(s1.account.defaults.max_tokens, Some(131072));
    assert!(s1.account.defaults.context_1m);
    assert_eq!(
        s1.account.defaults.thinking_mode,
        Some(ThinkingMode::Passthrough)
    );
    assert_eq!(
        s1.account.defaults.pricing_raw,
        Some(json!({"mode": "subscription", "plan": "glm"}))
    );
    assert_eq!(
        s1.max_tokens, None,
        "服务自身字段不受账号级默认值影响（且未声明 → 不注入）"
    );
    assert_eq!(s1.thinking_mode, ThinkingMode::Auto);
}

// ---------- 入口（聚合）作为一条服务装载 ----------

/// 顶层 `entry` 块编译成一条 kind=entry 的服务，与普通服务同列返回；
/// `services[]` 里已声明入口时以它为准，不重复合成。
#[test]
fn test_entry_block_loads_as_entry_service() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.json");
    let write = |v: serde_json::Value| fs::write(&path, v.to_string()).unwrap();

    write(json!({
        "auth_token": "tk",
        "accounts": [
            {"id": "acc-1", "name": "a1", "api_key": "k", "openai_url": "http://127.0.0.1:1/v1"},
        ],
        "entry": {
            "enabled": true,
            "listen": true,
            "port": 19150,
            "accounts": ["acc-1"],
            "models": ["m1"],
        },
        "services": [
            {"id": "svc-1", "comment": "s1", "account": "acc-1", "listen_address": 19151, "model": "m1"},
        ],
    }));

    let services = load_config_at(&path);
    assert_eq!(services.len(), 2, "1 普通服务 + 1 入口服务");
    let entry = services.iter().find(|s| s.is_entry()).expect("入口服务");
    assert_eq!(entry.id, ENTRY_SERVICE_ID);
    assert_eq!(entry.port, 19150);
    assert_eq!(entry.members, vec!["acc-1"]);
    assert_eq!(entry.models, vec!["m1"]);
    assert!(entry.enabled);
    // 普通服务不受影响
    let plain = services.iter().find(|s| !s.is_entry()).unwrap();
    assert_eq!(plain.id, "svc-1");
    assert_eq!(plain.port, 19151);
    // 入口不占用账号表：占位账号 id 固定，且不可服务
    assert_eq!(entry.account.id, "entry");
    assert!(!entry.account.valid());

    // services[] 显式声明 kind=entry → 以它为准，不再从顶层 entry 块合成
    write(json!({
        "auth_token": "tk",
        "accounts": [
            {"id": "acc-1", "name": "a1", "api_key": "k", "openai_url": "http://127.0.0.1:1/v1"},
        ],
        "entry": {"enabled": true, "port": 19150, "accounts": ["acc-1"]},
        "services": [
            {"id": "svc-1", "comment": "s1", "account": "acc-1", "listen_address": 19151, "model": "m1"},
            {"id": "svc-entry-custom", "kind": "entry", "comment": "聚合2", "listen_address": 19160,
             "members": ["acc-1"], "models": ["m2"]},
        ],
    }));
    let services = load_config_at(&path);
    let entries: Vec<_> = services.iter().filter(|s| s.is_entry()).collect();
    assert_eq!(entries.len(), 1, "入口只应有一条");
    assert_eq!(entries[0].id, "svc-entry-custom");
    assert_eq!(entries[0].name, "聚合2");
    assert_eq!(entries[0].port, 19160);
    assert_eq!(entries[0].models, vec!["m2"]);
}

/// 没有 entry 块的老配置：服务列表一字不变（不凭空多出入口）。
#[test]
fn test_config_without_entry_block_has_no_entry_service() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.json");
    fs::write(
        &path,
        json!({
            "auth_token": "tk",
            "accounts": [
                {"id": "acc-1", "name": "a1", "api_key": "k", "openai_url": "http://127.0.0.1:1/v1"},
            ],
            "services": [
                {"id": "svc-1", "comment": "s1", "account": "acc-1", "listen_address": 19151, "model": "m1"},
            ],
        })
        .to_string(),
    )
    .unwrap();
    let services = load_config_at(&path);
    assert_eq!(services.len(), 1);
    assert!(!services.iter().any(|s| s.is_entry()));
}
