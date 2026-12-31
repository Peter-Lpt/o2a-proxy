//! 命令层单测。
//!
//! 与 `lib.rs` 分开，是因为这一块 700 多行夹在命令层中间，会把
//! 「命令 → 辅助函数 → 命令」的阅读顺序劈成两半。

/// 整条保存流水线 + 引擎装载：模拟 save_config 的落盘顺序（折形状 → id 稳定化 →
/// 密钥分流 → 原子写），断言磁盘上是规范形状、密钥进了 auth.json，
/// 且**引擎能装载**折出来的入口服务 —— 也就是"升级后保存一次即完成收口"。
#[test]
fn saved_config_is_canonical_and_engine_loadable() {
    let root = temp_test_dir("save-pipeline");
    let state = app_state_at(&root);
    let entry_port = free_test_port();
    let svc_port = free_test_port();
    std::fs::write(root.join("config.json"), "{}").unwrap();

    let mut cfg = serde_json::json!({
        "auth_token": "tk",
        "accounts": [{"id": "acc-1", "name": "账号A", "api_key": "sk-secret",
                      "openai_url": "http://127.0.0.1:1/v1"}],
        "entry": {"enabled": true, "listen": true, "port": entry_port,
                  "accounts": ["acc-1"], "models": ["m1"]},
        "services": [{"id": "svc-1", "comment": "正常服务", "account": "acc-1",
                      "listen_address": svc_port, "model": "m1", "enabled": true}],
    });
    crate::proxy::canonicalize_entry_shape(&mut cfg);
    ensure_service_ids_with_registry(&state, &mut cfg);
    let mut auth_obj = read_auth(&state).as_object().cloned().unwrap_or_default();
    split_account_keys(&mut cfg, &mut auth_obj);
    let auth = serde_json::Value::Object(auth_obj);
    save_config_files(
        &root.join("config.json"),
        &root.join("auth.json"),
        &cfg,
        &auth,
    )
    .unwrap();

    // 磁盘：只剩服务形状，且 config.json 里不再有明文密钥
    let cfg_path = root.join("config.json");
    let raw: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&cfg_path).unwrap()).unwrap();
    assert!(raw.get("entry").is_none(), "不该再写 entry 块: {raw}");
    assert!(
        !std::fs::read_to_string(&cfg_path)
            .unwrap()
            .contains("sk-secret"),
        "密钥应分流到 auth.json"
    );
    let auth_raw: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(root.join("auth.json")).unwrap()).unwrap();
    assert!(
        auth_raw.to_string().contains("sk-secret"),
        "auth.json 应拿到密钥: {auth_raw}"
    );

    // 引擎装载：折出来的入口服务带上了端口、参与账号与白名单，且密钥可用
    let services = o2a_config::load_config_at(&cfg_path);
    let entry = services
        .iter()
        .find(|s| s.is_entry())
        .expect("引擎应装出入口服务");
    assert_eq!(entry.port, i64::from(entry_port));
    assert!(entry.autostart, "listen=true ↔ autostart=true");
    assert_eq!(entry.members, vec!["acc-1".to_string()]);
    // 入口服务本身用占位账号（凭证取成员的或入口自己的 auth_token），
    // 真正承载密钥的是成员/普通服务
    assert!(
        entry.api_key().is_empty(),
        "入口服务不该持有账号密钥: {:?}",
        entry.api_key()
    );
    let normal_svc = services
        .iter()
        .find(|s| s.id == "svc-1" && !s.is_entry())
        .expect("普通服务不受影响");
    assert_eq!(
        normal_svc.api_key(),
        "sk-secret",
        "密钥经 auth.json 回填到账号"
    );
    let _ = std::fs::remove_dir_all(&root);
}

/// 登记表里有同名的旧映射时，也不能改掉折出来的入口服务 id：
/// 历史记录挂在 svc-entry 上，id 一变统计就失联。
#[test]
fn entry_service_keeps_id_when_registry_has_an_old_mapping() {
    let root = temp_test_dir("entry-id-registry");
    let state = app_state_at(&root);
    std::fs::write(root.join("config.json"), "{}").unwrap();
    // 模拟旧版本注册过 / 手工改过的同名映射
    std::fs::write(
        root.join("service_ids.json"),
        serde_json::json!({"聚合": "svc-oldrandom"}).to_string(),
    )
    .unwrap();
    let mut cfg = serde_json::json!({
        "accounts": [{"id": "acc-1", "name": "a1", "api_key": "k",
                      "openai_url": "http://127.0.0.1:1/v1"}],
        "entry": {"enabled": true, "port": 19193, "accounts": ["acc-1"], "models": ["m1"]},
        "services": [],
    });
    crate::proxy::canonicalize_entry_shape(&mut cfg);
    ensure_service_ids_with_registry(&state, &mut cfg);
    let entry = cfg["services"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["kind"] == "entry")
        .unwrap();
    assert_eq!(entry["id"], "svc-entry", "已有 id 必须原样保留: {cfg}");
    let map: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(root.join("service_ids.json")).unwrap())
            .unwrap();
    assert_eq!(map["聚合"], "svc-entry", "登记表应对齐到实际 id: {map}");
    let _ = std::fs::remove_dir_all(&root);
}

/// 测试用 AppState：根目录指向临时目录，不依赖真实部署位置。
fn app_state_at(root: &Path) -> AppState {
    AppState {
        root: root.to_path_buf(),
        engine_binary: None,
        settings_file: root.join("settings.json"),
        persistent_config: false,
        children: Arc::new(Mutex::new(std::collections::HashMap::new())),
        shared_float: Mutex::new(String::new()),
        entry_port_seen: Mutex::new(None),
        start_lock: Mutex::new(()),
    }
}

fn free_test_port() -> u16 {
    let l = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
    l.local_addr().unwrap().port()
}

/// 配置收口成"聚合就是 services[] 里的一条服务"之后，状态行里聚合只能出现一次：
/// 不能既有一条来自配置的入口服务行、又有一条派生出来的聚合行。
#[test]
fn status_rows_show_entry_once_under_canonical_shape() {
    let root = temp_test_dir("status-canonical");
    let state = app_state_at(&root);
    let entry_port = free_test_port();
    let mut cfg = serde_json::json!({
        "accounts": [{"id": "acc-1", "name": "账号A", "api_key": "k",
                      "openai_url": "http://127.0.0.1:1/v1"}],
        "entry": {"enabled": true, "port": entry_port, "accounts": ["acc-1"], "models": ["m1"]},
        "services": [{"id": "svc-1", "comment": "正常服务", "account": "acc-1",
                      "listen_address": free_test_port(), "model": "m1", "enabled": true}],
    });
    assert!(
        crate::proxy::canonicalize_entry_shape(&mut cfg),
        "入口块应折成服务"
    );
    std::fs::write(root.join("config.json"), cfg.to_string()).unwrap();

    let status = get_status_impl(&state).unwrap();
    let rows = status["services"].as_array().unwrap();
    assert_eq!(
        rows.len(),
        2,
        "只应是 1 条聚合行 + 1 条普通服务行: {status}"
    );
    assert_eq!(
        rows.iter().filter(|r| r["isEntry"] == true).count(),
        1,
        "聚合行只能有一条: {status}"
    );
    let entry = rows.iter().find(|r| r["isEntry"] == true).unwrap();
    assert_eq!(entry["port"], entry_port, "聚合行端口取配置端口: {entry}");
    assert!(
        rows.iter().any(|r| r["name"] == "正常服务"),
        "普通服务行要在: {status}"
    );
    // 派生出来的聚合行本身带 kind=entry，这里要挡的是"配置里那条入口服务另占一行"
    assert_eq!(
        rows.iter()
            .filter(|r| r["kind"].as_str() == Some("entry") && r["isEntry"] != true)
            .count(),
        0,
        "配置里的入口服务不应另占一行: {status}"
    );
    let _ = std::fs::remove_dir_all(&root);
}

/// 入口成员列表不能把入口服务自己算进去（否则悬浮窗/概览会把聚合当成员）。
#[test]
fn entry_membership_ignores_the_entry_service_row() {
    let mut cfg = serde_json::json!({
        "accounts": [{"id": "acc-1", "name": "账号A"}],
        "entry": {"enabled": true, "port": 19191, "accounts": ["acc-1"], "models": ["m1"]},
        "services": [{"id": "svc-1", "comment": "正常服务", "account": "acc-1",
                      "listen_address": 19192, "model": "m1", "enabled": true}],
    });
    assert!(crate::proxy::canonicalize_entry_shape(&mut cfg));
    let (accounts, members) = entry_membership(&cfg);
    assert_eq!(accounts, vec!["账号A".to_string()]);
    assert_eq!(
        members,
        vec!["正常服务".to_string()],
        "入口服务自己不是成员: {cfg}"
    );
}

/// 反复保存不能换服务身份：入口折出来的服务与普通服务都要靠登记表拿回同一个 id，
/// 否则历史统计会随着每次保存失联。
#[test]
fn service_ids_stay_stable_across_repeated_saves() {
    let root = temp_test_dir("entry-id-stable");
    let state = app_state_at(&root);
    std::fs::write(root.join("config.json"), "{}").unwrap();
    let id_of = |cfg: &serde_json::Value, kind: Option<&str>| -> String {
        cfg["services"]
            .as_array()
            .unwrap()
            .iter()
            .find(|s| match kind {
                Some(k) => s["kind"].as_str() == Some(k),
                None => s["kind"].as_str() != Some("entry"),
            })
            .and_then(|s| s["id"].as_str())
            .unwrap_or("")
            .to_string()
    };
    let entry_port = free_test_port();
    let mut first = serde_json::json!({
        "accounts": [{"id": "acc-1", "name": "账号A", "api_key": "k",
                      "openai_url": "http://127.0.0.1:1/v1"}],
        "entry": {"enabled": true, "port": entry_port, "accounts": ["acc-1"], "models": ["m1"]},
        "services": [{"comment": "正常服务", "account": "acc-1",
                      "listen_address": free_test_port(), "model": "m1", "enabled": true}],
    });
    crate::proxy::canonicalize_entry_shape(&mut first);
    ensure_service_ids_with_registry(&state, &mut first);
    let (entry_id, svc_id) = (id_of(&first, Some("entry")), id_of(&first, None));
    assert!(!entry_id.is_empty() && !svc_id.is_empty(), "{first}");

    // 第二次保存：磁盘上已是服务形状，前端仍带一份镜像（面板编辑面）
    let mut second = first.clone();
    second["entry"] = serde_json::json!({"enabled": true, "port": entry_port,
                                            "accounts": ["acc-1"], "models": ["m1"]});
    crate::proxy::canonicalize_entry_shape(&mut second);
    ensure_service_ids_with_registry(&state, &mut second);
    assert_eq!(
        id_of(&second, Some("entry")),
        entry_id,
        "入口服务 id 必须稳定"
    );
    assert_eq!(id_of(&second, None), svc_id, "普通服务 id 必须稳定");
    assert!(second.get("entry").is_none(), "保存后不该再写 entry 块");
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn entry_membership_lists_accounts_and_enabled_services() {
    let cfg = serde_json::json!({
        "accounts": [
            {"id": "acc-1", "name": "aliyun"},
            {"id": "acc-2", "name": "beta"}
        ],
        "services": [
            {"comment": "direct", "account": "acc-1"},
            {"comment": "hermes", "account": "acc-1", "enabled": true},
            {"comment": "Wb", "account": "acc-2"},
            {"comment": "停用服务", "account": "acc-2", "enabled": false},
            {"comment": "孤儿服务", "account": "acc-9"}
        ]
    });
    let (accounts, members) = entry_membership(&cfg);
    assert_eq!(accounts, vec!["aliyun".to_string(), "beta".to_string()]);
    // enabled=false 的服务、以及引用未知账号（acc-9）的服务都不进成员列表
    assert_eq!(
        members,
        vec!["direct".to_string(), "hermes".to_string(), "Wb".to_string()]
    );
}

/// 聚合页只勾了一个账号：未勾选账号既不列入参与账号，也不贡献成员服务。
#[test]
fn entry_membership_prefers_id_over_another_accounts_name() {
    let cfg = serde_json::json!({
        "accounts": [{"id":"first","name":"chosen"}, {"id":"chosen","name":"second"}],
        "services": [
            {"kind":"entry","members":["chosen"]},
            {"comment":"excluded","account":"first"},
            {"comment":"included","account":"chosen"}
        ]
    });
    let (accounts, members) = entry_membership(&cfg);
    assert_eq!(accounts, ["second"]);
    assert_eq!(members, ["included"]);
}

#[test]
fn entry_membership_respects_selected_accounts() {
    let cfg = serde_json::json!({
        "entry": {"accounts": ["acc-2"]},
        "accounts": [
            {"id": "acc-1", "name": "aliyun"},
            {"id": "acc-2", "name": "beta"}
        ],
        "services": [
            {"comment": "direct", "account": "acc-1"},
            {"comment": "Wb", "account": "acc-2"}
        ]
    });
    let (accounts, members) = entry_membership(&cfg);
    assert_eq!(accounts, vec!["beta".to_string()]);
    assert_eq!(members, vec!["Wb".to_string()]);

    // 显示名同样认（引擎 pick_by_accounts 也是 id / 显示名两路匹配）
    let cfg = serde_json::json!({
        "entry": {"accounts": ["aliyun"]},
        "accounts": [
            {"id": "acc-1", "name": "aliyun"},
            {"id": "acc-2", "name": "beta"}
        ],
        "services": [
            {"comment": "direct", "account": "acc-1"},
            {"comment": "Wb", "account": "acc-2"}
        ]
    });
    let (accounts, members) = entry_membership(&cfg);
    assert_eq!(accounts, vec!["aliyun".to_string()]);
    assert_eq!(members, vec!["direct".to_string()]);
}

use super::*;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::thread;

#[test]
fn split_account_keys_moves_and_keeps() {
    let mut cfg = serde_json::json!({
        "accounts": [
            {"id": "acc-1", "name": "A", "api_key": "sk-1", "openai_url": "x"},
            {"id": "acc-2", "name": "B", "api_key": ""}
        ]
    });
    let mut auth = serde_json::Map::new();
    auth.insert(
        "acc-0".to_string(),
        serde_json::json!({ "type": "api_key", "key": "old" }),
    );
    split_account_keys(&mut cfg, &mut auth);
    // config 不再含 api_key
    assert!(cfg["accounts"][0].get("api_key").is_none());
    assert!(cfg["accounts"][1].get("api_key").is_none());
    // 有 key 的账号写入 auth（按 id）
    assert_eq!(auth["acc-1"]["key"], "sk-1");
    assert_eq!(auth["acc-1"]["type"], "api_key");
    // 空 key 不产生条目
    assert!(auth.get("acc-2").is_none());
    // 已有条目保留
    assert_eq!(auth["acc-0"]["key"], "old");
}

#[test]
fn split_account_keys_clears_removed_key() {
    let mut cfg = serde_json::json!({
        "accounts": [{"id": "acc-1", "name": "A", "api_key": ""}]
    });
    let mut auth = serde_json::Map::new();
    auth.insert(
        "acc-1".to_string(),
        serde_json::json!({ "type": "api_key", "key": "sk-old" }),
    );
    auth.insert(
        "A".to_string(),
        serde_json::json!({ "type": "api_key", "key": "sk-old-name" }),
    );
    split_account_keys(&mut cfg, &mut auth);
    // 清空 key 后，auth 中 id 与 name 键一并移除
    assert!(auth.get("acc-1").is_none());
    assert!(auth.get("A").is_none());
}

#[test]
fn models_url_derivation() {
    assert_eq!(
        models_url("https://dashscope.aliyuncs.com/compatible-mode/v1/chat/completions").unwrap(),
        "https://dashscope.aliyuncs.com/compatible-mode/v1/models"
    );
    assert_eq!(
        models_url("https://api.deepseek.com/v1/chat/completions/").unwrap(),
        "https://api.deepseek.com/v1/models"
    );
    assert_eq!(
        models_url("https://api.example.com/v1/").unwrap(),
        "https://api.example.com/v1/models"
    );
    assert!(models_url("   ").is_none());
}

#[test]
fn fetch_models_parses_list() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    thread::spawn(move || {
        if let Ok((mut stream, _)) = listener.accept() {
            // 先读掉请求头，避免未读数据导致 Windows 关闭时发 RST
            let mut buf = [0u8; 4096];
            let _ = stream.read(&mut buf);
            let body =
                "{\"data\":[{\"id\":\"b-model\"},{\"id\":\"a-model\"},{\"id\":\"a-model\"}]}";
            let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
            let _ = stream.write_all(resp.as_bytes());
        }
    });
    let res = fetch_models_impl(
        &format!("http://127.0.0.1:{port}/v1/chat/completions"),
        "sk-test",
    )
    .unwrap();
    assert_eq!(res["ok"], true, "res = {res}");
    assert_eq!(res["models"], serde_json::json!(["a-model", "b-model"]));
}

/// 进程内唯一的临时目录（不引第三方 crate；由用例末尾自行清理）。
fn temp_test_dir(tag: &str) -> PathBuf {
    use std::sync::atomic::{AtomicU64, Ordering};
    static SEQ: AtomicU64 = AtomicU64::new(0);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let dir = std::env::temp_dir().join(format!(
        "o2a-save-cfg-{tag}-{}-{nanos}-{}",
        std::process::id(),
        SEQ.fetch_add(1, Ordering::Relaxed)
    ));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn read_json(p: &Path) -> serde_json::Value {
    serde_json::from_str(&std::fs::read_to_string(p).unwrap()).unwrap()
}

/// 正常保存：两份文件都写成可解析内容；第二次保存时 .bak 里是上一次的内容，
/// 且目录里不残留临时文件。
#[test]
fn save_config_files_writes_atomically_and_keeps_backup() {
    let dir = temp_test_dir("bak");
    let cfg_p = dir.join("config.json");
    let auth_p = dir.join("auth.json");
    let cfg1 = serde_json::json!({"services": [{"id": "svc-1"}]});
    let auth1 = serde_json::json!({"acc-1": {"type": "api_key", "key": "sk-1"}});
    save_config_files(&cfg_p, &auth_p, &cfg1, &auth1).unwrap();
    assert_eq!(read_json(&cfg_p), cfg1);
    assert_eq!(read_json(&auth_p), auth1);
    // 首次保存磁盘上没有原文件，不产生备份
    assert!(!dir.join("config.json.bak").exists());
    assert!(!dir.join("auth.json.bak").exists());
    // 临时文件已被 rename 掉，不残留
    assert!(std::fs::read_dir(&dir).unwrap().all(|e| {
        let n = e.unwrap().file_name().to_string_lossy().to_string();
        !n.ends_with(".tmp")
    }));

    let cfg2 = serde_json::json!({"services": [{"id": "svc-2"}]});
    let auth2 = serde_json::json!({"acc-2": {"type": "api_key", "key": "sk-2"}});
    save_config_files(&cfg_p, &auth_p, &cfg2, &auth2).unwrap();
    // 第二次保存：.bak 是上一次的内容，目标文件是本次内容
    assert_eq!(read_json(&dir.join("config.json.bak")), cfg1);
    assert_eq!(read_json(&dir.join("auth.json.bak")), auth1);
    assert_eq!(read_json(&cfg_p), cfg2);
    assert_eq!(read_json(&auth_p), auth2);
    let _ = std::fs::remove_dir_all(&dir);
}

/// config.json 内容非法：拒绝保存，磁盘上的非法内容逐字节保留，
/// auth.json 一个字节都没写，也没有产生备份。
#[test]
fn save_config_files_refuses_to_overwrite_unparsable_config() {
    let dir = temp_test_dir("refuse-cfg");
    let cfg_p = dir.join("config.json");
    let auth_p = dir.join("auth.json");
    // 合法 JSON 尾部多一个逗号——手工编辑最容易留下的写法
    let broken = b"{\n  \"services\": [],\n}\n";
    std::fs::write(&cfg_p, broken).unwrap();
    let err = save_config_files(
        &cfg_p,
        &auth_p,
        &serde_json::json!({"accounts": []}),
        &serde_json::json!({"acc-1": {"type": "api_key", "key": "sk-1"}}),
    )
    .unwrap_err();
    assert!(err.contains("config.json"), "err = {err}");
    assert!(err.contains("已拒绝保存"), "err = {err}");
    assert!(err.contains("config.json.bak"), "err = {err}");
    assert_eq!(std::fs::read(&cfg_p).unwrap(), broken.to_vec());
    assert!(!auth_p.exists(), "auth.json 不应被写入");
    assert!(!dir.join("config.json.bak").exists());
    let _ = std::fs::remove_dir_all(&dir);
}

/// auth.json 内容非法（Key 会被读成空对象）时同样拒绝保存：
/// config.json 也不允许被改动，避免"面板 Key 全空 → 保存 → 密钥条目全删"。
#[test]
fn save_config_files_refuses_to_overwrite_unparsable_auth() {
    let dir = temp_test_dir("refuse-auth");
    let cfg_p = dir.join("config.json");
    let auth_p = dir.join("auth.json");
    let cfg_old = serde_json::json!({"services": [{"id": "svc-1"}]});
    std::fs::write(&cfg_p, serde_json::to_string_pretty(&cfg_old).unwrap()).unwrap();
    let cfg_before = std::fs::read(&cfg_p).unwrap();
    let broken = b"{\"acc-1\": {\"key\": \"sk-1\",}}\n";
    std::fs::write(&auth_p, broken).unwrap();
    let err = save_config_files(
        &cfg_p,
        &auth_p,
        &serde_json::json!({"services": []}),
        &serde_json::json!({}),
    )
    .unwrap_err();
    assert!(err.contains("auth.json"), "err = {err}");
    assert!(err.contains("已拒绝保存"), "err = {err}");
    assert_eq!(std::fs::read(&auth_p).unwrap(), broken.to_vec());
    assert_eq!(std::fs::read(&cfg_p).unwrap(), cfg_before);
    let _ = std::fs::remove_dir_all(&dir);
}

/// 首次保存（两个文件都不存在）按现有行为正常创建。
#[test]
fn save_config_files_first_save_creates_files() {
    let dir = temp_test_dir("first");
    let cfg_p = dir.join("config.json");
    let auth_p = dir.join("auth.json");
    assert!(!cfg_p.exists() && !auth_p.exists());
    let cfg = serde_json::json!({"services": [{"id": "svc-1", "comment": "A"}]});
    let auth = serde_json::json!({"acc-1": {"type": "api_key", "key": "sk-1"}});
    save_config_files(&cfg_p, &auth_p, &cfg, &auth).unwrap();
    assert!(cfg_p.is_file() && auth_p.is_file());
    assert_eq!(read_json(&cfg_p), cfg);
    assert_eq!(read_json(&auth_p), auth);
    let _ = std::fs::remove_dir_all(&dir);
}

/// 服务 id 登记表：损坏时拒绝保存（否则所有服务换 id、历史统计失联），
/// 写入走原子替换并留下备份。
#[test]
fn id_map_is_guarded_and_written_atomically() {
    let root = std::env::temp_dir().join(format!("o2a-idmap-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    let state = AppState {
        root: root.clone(),
        engine_binary: None,
        settings_file: root.join("settings.json"),
        persistent_config: false,
        children: Arc::new(Mutex::new(std::collections::HashMap::new())),
        shared_float: Mutex::new(String::new()),
        entry_port_seen: Mutex::new(None),
        start_lock: Mutex::new(()),
    };
    // 不存在 = 首次使用，放行
    assert!(ensure_id_map_parsable(&state).is_ok());
    // 合法内容：读取可用；再写一次会留下备份且不残留临时文件
    let mut map = serde_json::Map::new();
    map.insert("svc".into(), serde_json::json!("svc-1"));
    write_service_id_map(&state, &map);
    assert!(ensure_id_map_parsable(&state).is_ok());
    assert_eq!(
        read_service_id_map(&state)
            .get("svc")
            .and_then(|v| v.as_str()),
        Some("svc-1")
    );
    let mut map2 = serde_json::Map::new();
    map2.insert("svc".into(), serde_json::json!("svc-2"));
    write_service_id_map(&state, &map2);
    assert!(
        root.join("service_ids.json.bak").exists(),
        "第二次写入应留下备份"
    );
    let leftovers: Vec<String> = std::fs::read_dir(&root)
        .unwrap()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().to_string())
        .filter(|n| n.ends_with(".tmp"))
        .collect();
    assert!(leftovers.is_empty(), "不应残留临时文件: {leftovers:?}");
    // 损坏 = 拒绝保存，并给出恢复路径
    std::fs::write(root.join("service_ids.json"), "{oops").unwrap();
    let err = ensure_id_map_parsable(&state).unwrap_err();
    assert!(err.contains("service_ids.json"), "{err}");
    assert!(err.contains("已拒绝保存"), "{err}");
    assert!(err.contains(".bak"), "{err}");
    let _ = std::fs::remove_dir_all(&root);
}

/// ensure_parsable：文件不存在（首次保存）放行；存在且合法放行；
/// 存在但内容非法、或路径不可读（这里用目录）拒绝。
#[test]
fn ensure_parsable_allows_missing_and_rejects_broken() {
    let dir = temp_test_dir("parsable");
    let p = dir.join("config.json");
    assert!(ensure_parsable(&p).is_ok());
    std::fs::write(&p, "{}").unwrap();
    assert!(ensure_parsable(&p).is_ok());
    std::fs::write(&p, "{oops").unwrap();
    let err = ensure_parsable(&p).unwrap_err();
    assert!(err.contains("无法解析"), "err = {err}");
    assert!(ensure_parsable(&dir).is_err(), "目录不可按文件读取");
    let _ = std::fs::remove_dir_all(&dir);
}

/// 保存后是否要停掉运行中的入口：只有"在跑但配置里已关闭"才停。
#[test]
fn stop_entry_on_save_truth_table() {
    assert!(should_stop_entry_on_save(true, false), "关掉就得真停");
    assert!(!should_stop_entry_on_save(true, true), "仍启用则不动");
    assert!(!should_stop_entry_on_save(false, false), "本来没跑");
    assert!(!should_stop_entry_on_save(false, true));
}

/// auth.json 读取：不存在 = 空；存在但解析失败 = Err（面板要显式报错，不能静默成空 Key）。
#[test]
fn read_auth_checked_distinguishes_missing_and_broken() {
    let root = std::env::temp_dir().join(format!("o2a-auth-check-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    let state = AppState {
        root: root.clone(),
        engine_binary: None,
        settings_file: root.join("settings.json"),
        persistent_config: false,
        children: Arc::new(Mutex::new(std::collections::HashMap::new())),
        shared_float: Mutex::new(String::new()),
        entry_port_seen: Mutex::new(None),
        start_lock: Mutex::new(()),
    };
    // 不存在 → 空对象（首次使用）
    assert_eq!(read_auth_checked(&state).unwrap(), serde_json::json!({}));
    // 合法 → 原样读出
    std::fs::write(root.join("auth.json"), r#"{"acc-1":{"key":"sk-1"}}"#).unwrap();
    assert_eq!(read_auth_checked(&state).unwrap()["acc-1"]["key"], "sk-1");
    // 损坏 → Err，且提示里带路径与"保存已被拒绝"
    std::fs::write(
        root.join("auth.json"),
        r#"{
 "acc-1": ,
}
"#,
    )
    .unwrap();
    let err = read_auth_checked(&state).unwrap_err();
    assert!(err.contains("auth.json"), "{err}");
    assert!(err.contains("保存已被拒绝"), "{err}");
    let _ = std::fs::remove_dir_all(&root);
}

/// 入口接入凭证必须取自派生出的入口服务，而不是已被保存折叠删除的顶层 `entry` 块：
/// `services[]` 形状（保存后的唯一形状）与顶层块两种都认，都为空才回退顶层 token。
/// 这条用例专门锁场景：保存过一次后磁盘上没有 `cfg["entry"]`。
#[test]
fn entry_token_follows_derived_entry_service_not_top_level() {
    // 保存过一次后的形状：顶层 entry 块已被折进 services[] 并删除
    let folded = serde_json::json!({
        "auth_token": "top",
        "services": [{"id": o2a_config::ENTRY_SERVICE_ID, "kind": "entry",
                      "auth_token": "entry-own"}]
    });
    assert_eq!(entry_token_or_top(&folded, "top"), "entry-own");
    // 旧形状：还没有保存过，只有顶层 entry 块
    let block = serde_json::json!({
        "auth_token": "top",
        "entry": {"auth_token": "entry-own"}
    });
    assert_eq!(entry_token_or_top(&block, "top"), "entry-own");
    // 入口服务没有独立凭证（空/空白）→ 回退顶层 token
    let blank = serde_json::json!({
        "auth_token": "top",
        "services": [{"id": o2a_config::ENTRY_SERVICE_ID, "kind": "entry",
                      "auth_token": "  "}]
    });
    assert_eq!(entry_token_or_top(&blank, "top"), "top");
    let no_entry = serde_json::json!({"auth_token": "top"});
    assert_eq!(entry_token_or_top(&no_entry, "top"), "top");
}

/// settings.json 走与 config/auth 同一套原子替换：写入后内容完整可解析、
/// 覆盖写把旧内容留进 `.bak`、不残留临时文件；落盘失败返回错误，
/// 而不是像截断写那样留下空文件让位置设置静默丢失。
#[test]
fn settings_file_write_is_atomic_and_parsable() {
    let dir = temp_test_dir("settings-atomic");
    let p = dir.join("settings.json");
    let v1 = serde_json::json!({"root": "/tmp/a"});
    save_settings_file(&p, &v1).unwrap();
    assert_eq!(read_json(&p), v1, "首次写入内容可解析");
    assert!(
        !dir.join("settings.json.bak").exists(),
        "首次写入原文件不存在，不产生备份"
    );

    let v2 = serde_json::json!({"root": "/tmp/b"});
    save_settings_file(&p, &v2).unwrap();
    assert_eq!(read_json(&p), v2, "覆盖写后内容可解析");
    assert_eq!(
        read_json(&dir.join("settings.json.bak")),
        v1,
        "旧内容进备份"
    );

    let leftovers: Vec<String> = std::fs::read_dir(&dir)
        .unwrap()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().to_string())
        .filter(|n| n.ends_with(".tmp"))
        .collect();
    assert!(leftovers.is_empty(), "不应残留临时文件: {leftovers:?}");

    // 父目录不存在 → 明确报错，且不产生（空的）目标文件
    let bad = dir.join("missing").join("settings.json");
    assert!(save_settings_file(&bad, &v2).is_err());
    assert!(!bad.exists());
    let _ = std::fs::remove_dir_all(&dir);
}

/// 入口服务 id 被旧版本写成了前端选择键（`__entry__`）时，保存管线必须把它归一成
/// `svc-entry`：前端统计按回退 id 查询，id 对不上聚合页就永远是"暂无数据"。
/// 合法但非缺省的 id（如 `svc-entry-x`）仍要保留 —— 那是配置里的真实身份。
#[test]
fn canonicalize_heals_reserved_entry_id() {
    let mut cfg = serde_json::json!({
        "services": [
            {"id": "__entry__", "kind": "entry", "comment": "聚合", "listen_address": 19191},
            {"id": "svc-1", "comment": "普通", "account": "acc-1", "listen_address": 19192},
        ],
    });
    assert!(crate::proxy::canonicalize_entry_shape(&mut cfg));
    let entries: Vec<_> = cfg["services"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|s| s["kind"] == "entry")
        .collect();
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0]["id"], o2a_config::ENTRY_SERVICE_ID);
    assert_eq!(cfg["services"][1]["id"], "svc-1", "普通服务 id 不动");
}

/// 统计取数的 selector 必须翻译回入口当前显示名：前端可能传回退 id `svc-entry`、
/// 旧选择键 `__entry__`，而磁盘上的入口 id 又可能是任一种写法（旧版本写坏了）。
/// 翻译不出来时后端会把 `svc-entry` 当服务名，按名和按 id 都匹配不上历史记录。
#[test]
fn resolve_service_name_maps_entry_selectors_to_display_name() {
    let root = temp_test_dir("resolve-entry-name");
    let state = app_state_at(&root);
    std::fs::write(
        root.join("config.json"),
        serde_json::json!({
            "services": [
                {"id": "__entry__", "kind": "entry", "comment": "聚合", "listen_address": 19191},
                {"id": "svc-1", "comment": "正常服务", "account": "acc-1", "listen_address": 19192},
            ],
        })
        .to_string(),
    )
    .unwrap();

    for selector in ["svc-entry", "__entry__", "__all__", "聚合"] {
        assert_eq!(
            resolve_service_name(&state, selector),
            "聚合",
            "selector={selector}"
        );
    }
    assert_eq!(resolve_service_name(&state, "svc-1"), "正常服务");
    assert_eq!(
        resolve_service_name(&state, "svc-unknown"),
        "svc-unknown",
        "未知 selector 原样返回（兼容旧调用）"
    );
    assert_eq!(resolve_service_name(&state, ""), "");
    let _ = std::fs::remove_dir_all(&root);
}

/// 登记表里存着前端选择键（旧版本把 `__entry__` 当成入口 id 写过 registry）时不能被
/// "找回"：那等于把 bug 再写一遍，缺失 id 必须重新生成。
#[test]
fn reserved_ids_in_registry_are_never_recovered() {
    let root = temp_test_dir("reserved-registry");
    let state = app_state_at(&root);
    std::fs::write(
        root.join("service_ids.json"),
        r#"{"聚合":"__entry__","普通":"svc-keep"}"#,
    )
    .unwrap();
    let mut cfg = serde_json::json!({
        "services": [
            {"kind": "entry", "comment": "聚合", "listen_address": 19191},
            {"comment": "普通", "account": "acc-1", "listen_address": 19192},
        ],
    });
    ensure_service_ids_with_registry(&state, &mut cfg);
    let ids: Vec<_> = cfg["services"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s["id"].as_str().unwrap().to_string())
        .collect();
    assert_ne!(ids[0], "__entry__", "选择键不得被找回: {cfg}");
    assert!(ids[0].starts_with("svc-"), "应重新生成: {cfg}");
    assert_eq!(ids[1], "svc-keep", "合法登记 id 照常找回: {cfg}");
    let _ = std::fs::remove_dir_all(&root);
}

/// `/_refresh_models` 的失败文案：旧引擎的 400 `invalid json` 必须翻成"版本不一致"，
/// 而不是把 ureq 的 `http://…: status code 400` 原样丢给用户（这就是问题的现场）。
#[test]
fn refresh_models_error_names_version_mismatch() {
    // 旧引擎：未知 POST 落到聊天处理器
    let old = refresh_models_error(11010, 400, r#"{"error":{"message":"invalid json"}}"#);
    assert!(old.contains("聚合 :11010"), "{old}");
    assert!(old.contains("HTTP 400"), "{old}");
    assert!(old.contains("invalid json"), "响应体要带上: {old}");
    assert!(old.contains("旧版本"), "400 要提示版本错位: {old}");
    assert!(old.contains("同版本"), "{old}");
    assert!(!old.contains("http://"), "不该把内部 URL 塞给用户: {old}");

    // 新引擎刷新失败：500 + 自己的错误体，不能误报成"旧版本"
    let failed = refresh_models_error(
        11010,
        500,
        r#"{"status":"error","error":"upstream timeout"}"#,
    );
    assert!(failed.contains("upstream timeout"), "{failed}");
    assert!(
        !failed.contains("旧版本"),
        "500 是刷新失败，不是版本问题: {failed}"
    );

    // 超长响应体：只留首行 + 截断
    let long = format!("{}\n第二行不该出现", "x".repeat(500));
    let msg = refresh_models_error(19001, 500, &long);
    assert!(msg.contains('…'), "超长要截断: {msg}");
    assert!(!msg.contains("第二行"), "只取首行: {msg}");
    assert!(msg.chars().count() < 320, "toast 不能无限长: {msg}");
}

/// 打包时"引擎编到哪"与 `resources` "从哪取"必须是同一个目录。
///
/// 历史上这两处各写各的：`beforeBuildCommand` 的 cwd 是 `desktop/`，却写了 `../../target`，
/// 于是引擎编到了仓库外的 `demo/target`；而 `tauri.macos.conf.json` 的 `../../target`
/// 相对 `src-tauri/` 解析、仍取仓库里的旧引擎 —— `pnpm tauri build` 明明成功，
/// 包里却是几个月前的引擎，面板调 `/_refresh_models` 直接 400。
/// 这里按两侧各自的 cwd 做词法归一后比对目录，不需要真的打包。
#[test]
fn packaged_engine_comes_from_the_dir_before_build_writes() {
    let conf: serde_json::Value = serde_json::from_str(include_str!("../tauri.conf.json")).unwrap();
    let cmd = conf["build"]["beforeBuildCommand"].as_str().unwrap();
    assert!(
        cmd.contains("-p o2a-engine") && cmd.contains("--release"),
        "{cmd}"
    );
    let target_dir = cmd
        .split("--target-dir ")
        .nth(1)
        .and_then(|s| s.split_whitespace().next())
        .expect("beforeBuildCommand 必须显式指定 --target-dir（外部 CARGO_TARGET_DIR 不可信）");
    // beforeBuildCommand 由 Tauri 在 `desktop/` 下执行（`cd desktop && pnpm tauri build`）。
    let built = normalize_path(
        &Path::new("desktop")
            .join(target_dir)
            .join("release")
            .join("o2a-engine"),
    );

    // resources 的路径相对 tauri.conf.json 所在目录（`desktop/src-tauri/`）。
    let macos: serde_json::Value =
        serde_json::from_str(include_str!("../tauri.macos.conf.json")).unwrap();
    let src = macos["bundle"]["resources"]
        .as_object()
        .unwrap()
        .keys()
        .find(|k| k.ends_with("/o2a-engine"))
        .unwrap();
    let bundled = normalize_path(&Path::new("desktop/src-tauri").join(src));

    assert_eq!(
        built.parent(),
        bundled.parent(),
        "引擎构建目录 {built:?} 与打包取的目录 {bundled:?} 不一致 —— 包里会打进旧引擎"
    );
}

/// 只做词法归一（不碰文件系统）：`a/../b` → `b`；开头的 `..` 原样保留。
fn normalize_path(p: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for c in p.components() {
        match c {
            std::path::Component::ParentDir => {
                if !out.pop() {
                    out.push("..");
                }
            }
            std::path::Component::CurDir => {}
            other => out.push(other.as_os_str()),
        }
    }
    out
}

#[test]
fn quota_cache_isolated_after_account_changes() {
    let mut cfg = serde_json::json!({"accounts":[{"id":"a","api_key":"fixture","openai_url":"https://one.invalid"}]});
    let key = quota_cache_key(&cfg, "a");
    quota_cache_set(&key, serde_json::json!({"stale":false}));
    assert!(quota_cache_get(&key).is_some());
    cfg["accounts"][0]["api_key"] = "changed".into();
    assert!(quota_cache_stale(&quota_cache_key(&cfg, "a")).is_none());
    cfg["accounts"][0]["api_key"] = "fixture".into();
    cfg["accounts"][0]["openai_url"] = "https://two.invalid".into();
    assert!(quota_cache_get(&quota_cache_key(&cfg, "a")).is_none());
}

#[test]
fn stale_window_cannot_refresh_another_account_selection() {
    let root = tempfile::tempdir().unwrap();
    let state = app_state_at(root.path());
    let service = serde_json::json!({"id":"svc-entry","kind":"entry","comment":"entry",
        "enabled":true,"members":["a"],"listen_address":19159});
    let mut cfg = serde_json::json!({"accounts":[{"id":"a"},{"id":"b"}],"services":[service]});
    let first = persist_config(&state, cfg.clone(), &config_revision(None, None)).unwrap();
    cfg["services"][0]["members"] = serde_json::json!(["b"]);
    let current = persist_config(&state, cfg, &first).unwrap();
    assert!(refresh_entry_models_impl(&state, &first)
        .unwrap_err()
        .contains("其他窗口"));
    assert!(refresh_entry_models_impl(&state, &current)
        .unwrap_err()
        .contains("未在监听"));
}

#[test]
fn stale_form_cannot_replace_credentials_or_advance_service_ids() {
    let root = tempfile::tempdir().unwrap();
    let state = app_state_at(root.path());
    let cfg = serde_json::json!({"accounts":[{"name":"legacy", "api_key":"fixture"}],
        "services":[{"id":"svc-1","comment":"old"}]});
    let first = config_revision(None, None);
    let next = persist_config(&state, cfg.clone(), &first).unwrap();
    assert_eq!(
        read_json(&root.path().join("auth.json"))["legacy"]["key"],
        "fixture"
    );
    assert!(read_json(&root.path().join("config.json"))["accounts"][0]
        .get("api_key")
        .is_none());
    assert_eq!(
        merged_config(&config_store(&state).unwrap(), true).unwrap()["_o2aRevision"],
        next
    );
    let mut changed = cfg.clone();
    changed["services"][0]["comment"] = "stale".into();
    changed["accounts"][0]["api_key"] = "outdated".into();
    assert!(persist_config(&state, changed.clone(), &first)
        .unwrap_err()
        .contains("CONFIG_CONFLICT"));
    assert!(read_json(&root.path().join("service_ids.json"))
        .get("stale")
        .is_none());
    std::fs::write(root.path().join("auth.json"), r#"{"legacy":"new"}"#).unwrap();
    assert!(persist_config(&state, changed, &next)
        .unwrap_err()
        .contains("CONFIG_CONFLICT"));
    assert_eq!(
        read_config_value(&state).unwrap()["accounts"][0]["api_key"],
        "new"
    );
}

#[test]
fn missing_key_field_is_distinct_from_explicit_clear() {
    let mut cfg = serde_json::json!({"accounts":[{"id":"a"},{"id":"b","api_key":"next"}]});
    let mut auth = serde_json::json!({"a":"unchanged","b":{"key":"old","metadata":42}});
    split_account_keys(&mut cfg, auth.as_object_mut().unwrap());
    assert_eq!(auth["a"], "unchanged");
    assert_eq!(auth["b"]["metadata"], 42);
    assert_eq!(auth["b"]["key"], "next");
}

#[test]
fn log_view_excludes_links_non_logs_and_partial_credentials() {
    let root = tempfile::tempdir().unwrap();
    let dir = root.path();
    let name = "proxy_demo.log";
    std::fs::write(
        dir.join(name),
        format!(
            "Bearer {}\nAuthorization: fixture\nready\n",
            "x".repeat(5000)
        ),
    )
    .unwrap();
    std::fs::write(dir.join("auth.json"), "private").unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink(dir.join("auth.json"), dir.join("proxy_link.log")).unwrap();
    let out = log_snapshot(dir, Some(name.into()), Some(4096)).unwrap();
    assert_eq!(out["files"].as_array().unwrap().len(), 1);
    let text = out["text"].as_str().unwrap();
    assert!(text.contains("ready") && !text.contains("fixture") && !text.contains("xxx"));
    assert_eq!(out["truncated"], true);
    for invalid in ["../auth.json", "auth.json", "proxy_link.log"] {
        assert!(log_snapshot(dir, Some(invalid.into()), None).is_err());
    }
}
