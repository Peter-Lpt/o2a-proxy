//! Desktop-only, opt-in sources. No discovery or indexing in the forwarding process.
mod collect;
mod ledger;
pub mod local;
mod quota;
use crate::{base_dir, config_path, pricing_path, stats_dir, AppState};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{
    collections::{HashMap, HashSet},
    fs,
    path::{Path, PathBuf},
    sync::{LazyLock, Mutex},
    time::{Duration, Instant},
};
use tauri::{AppHandle, Manager};

/// A new instance can reuse a known format without changing the view or
/// discovery logic. Only adapters with a known identity get a quota callback.
struct Adapter {
    kind: &'static str,
    name: &'static str,
    local: Option<Local>,
    official: Option<fn() -> Result<Value, String>>,
    cost: bool,
}
struct Local {
    codec: &'static str,
    variable: &'static str,
    home: &'static str,
    child: &'static str,
}
impl Adapter {
    fn path(&self) -> Option<PathBuf> {
        let local = self.local.as_ref()?;
        let root = std::env::var_os(local.variable)
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .or_else(|| std::env::home_dir().map(|p| p.join(local.home)))?;
        if self.kind == "workbuddy" && !root.exists() && root.ends_with(".workbuddy") {
            return Some(root.with_file_name(".WorkBuddy").join(local.child));
        }
        Some(root.join(local.child))
    }
    fn describe(&self) -> Value {
        let p = self.path().unwrap_or_default();
        let mut caps = vec!["代理关联", "代理速度"];
        if self.local.is_some() {
            caps.extend(["本地 Token", "缓存", "会话"])
        }
        if self.cost {
            caps.push("费用")
        }
        if self.official.is_some() {
            caps.push("官方额度")
        }
        json!({"kind":self.kind,"name":self.name,"path":p,"detected":p.exists(),
            "capabilities":caps,"officialQuota":self.official.is_some()})
    }
}
const fn local(
    kind: &'static str,
    name: &'static str,
    variable: &'static str,
    home: &'static str,
    child: &'static str,
    codec: &'static str,
) -> Adapter {
    Adapter {
        kind,
        name,
        local: Some(Local {
            codec,
            variable,
            home,
            child,
        }),
        official: None,
        cost: false,
    }
}
const ADAPTERS: &[Adapter] = &[
    local(
        "antigravity",
        "Antigravity",
        "O2A_AGY_HOME",
        ".gemini/antigravity",
        "conversations",
        "antigravity",
    ),
    local(
        "zcode",
        "ZCode",
        "O2A_ZCODE_HOME",
        ".zcode",
        "cli/db/db.sqlite",
        "zcode",
    ),
    local(
        "workbuddy",
        "WorkBuddy",
        "O2A_WORKBUDDY_HOME",
        ".workbuddy",
        "projects",
        "workbuddy",
    ),
    local(
        "doubaowork",
        "豆包工作",
        "O2A_VIBEBAR_HOME",
        "Library/Application Support/vibebar",
        "doubaowork-usage.sqlite",
        "doubaowork",
    ),
    local(
        "omp",
        "Oh My Pi",
        "OMP_AGENT_DIR",
        ".omp/agent",
        "sessions",
        "pi",
    ),
    local(
        "openclaw",
        "OpenClaw",
        "OPENCLAW_STATE_DIR",
        ".openclaw",
        "agents",
        "openclaw",
    ),
    local(
        "opencode",
        "OpenCode",
        "OPENCODE_DATA_DIR",
        ".local/share/opencode",
        "opencode.db",
        "opencode",
    ),
    local(
        "gemini",
        "Gemini CLI",
        "O2A_GEMINI_HOME",
        ".gemini",
        "tmp",
        "gemini",
    ),
    local(
        "kimi",
        "Kimi Code",
        "O2A_KIMI_HOME",
        ".kimi-code",
        "sessions",
        "kimi",
    ),
    local(
        "qwen",
        "Qwen Code",
        "O2A_QWEN_HOME",
        ".qwen",
        "projects",
        "qwen",
    ),
    Adapter {
        kind: "dsh",
        name: "DeepSeek Harness",
        local: Some(Local {
            codec: "dsh",
            variable: "DSH_HOME",
            home: ".dsh",
            child: "sessions",
        }),
        official: Some(|| quota::fetch("dsh")),
        cost: false,
    },
    Adapter {
        kind: "pi",
        name: "Pi",
        local: Some(Local {
            codec: "pi",
            variable: "PI_CODING_AGENT_DIR",
            home: ".pi/agent",
            child: "sessions",
        }),
        official: None,
        cost: true,
    },
    Adapter {
        kind: "codex",
        name: "Codex",
        local: Some(Local {
            codec: "codex",
            variable: "CODEX_HOME",
            home: ".codex",
            child: "sessions",
        }),
        official: Some(|| quota::fetch("codex")),
        cost: false,
    },
    Adapter {
        kind: "claude",
        name: "Claude Code",
        local: Some(Local {
            codec: "claude",
            variable: "CLAUDE_CONFIG_DIR",
            home: ".claude",
            child: "projects",
        }),
        official: Some(|| quota::fetch("claude")),
        cost: false,
    },
    Adapter {
        kind: "hermes",
        name: "Hermes",
        local: Some(Local {
            codec: "hermes",
            variable: "HERMES_HOME",
            home: ".hermes",
            child: "state.db",
        }),
        official: None,
        cost: true,
    },
    Adapter {
        kind: "generic",
        name: "通用代理",
        local: None,
        official: None,
        cost: false,
    },
];
fn adapter(kind: &str) -> Option<&'static Adapter> {
    ADAPTERS.iter().find(|a| a.kind == kind)
}
fn adapters() -> Vec<Value> {
    ADAPTERS.iter().map(Adapter::describe).collect()
}
#[derive(Default, Clone, Serialize, Deserialize, Debug, PartialEq)]
pub struct Source {
    id: String,
    kind: String,
    name: String,
    path: String,
    enabled: bool,
    direct: bool,
}
#[derive(Default, Serialize, Deserialize, Clone, PartialEq)]
struct Settings {
    sources: Vec<Source>,
}
fn read_json(path: &Path) -> Option<Value> {
    serde_json::from_slice(&fs::read(path).ok()?).ok()
}
fn file(root: &Path) -> PathBuf {
    root.join("data/agents/sources.json")
}
fn valid_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 64
        && id
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || c == b'-' || c == b'_')
}
impl Settings {
    fn read(root: &Path) -> Result<Self, String> {
        let p = file(root);
        if !p.try_exists().map_err(|e| e.to_string())? {
            return Ok(Self::default());
        }
        let cfg: Self = serde_json::from_slice(&fs::read(p).map_err(|e| e.to_string())?)
            .map_err(|_| "来源配置损坏，请检查 sources.json")?;
        if cfg.sources.iter().any(|s| !valid_id(&s.id)) {
            return Err("来源 ID 无效".into());
        }
        Ok(cfg)
    }
    fn save(&mut self, mut s: Source) -> Result<String, String> {
        s.name = s.name.trim().into();
        if s.name.is_empty() || s.name.chars().count() > 80 || s.name.contains(char::is_control) {
            return Err("请填写 1–80 字的实例名称".into());
        }
        let a = adapter(&s.kind).ok_or("不支持的适配器")?;
        if !s.path.is_empty() {
            if let Some(relative) = s.path.strip_prefix("~/") {
                s.path = std::env::home_dir()
                    .ok_or("无法定位主目录")?
                    .join(relative)
                    .to_string_lossy()
                    .into_owned()
            }
            let path = Path::new(&s.path);
            if a.local.is_none() || !path.is_absolute() || path.parent().is_none() {
                return Err("请指定有效的绝对路径".into());
            }
            let norm = |p: &Path| p.canonicalize().unwrap_or_else(|_| p.to_owned());
            if s.enabled
                && self.sources.iter().any(|other| {
                    other.enabled
                        && other.id != s.id
                        && s.kind == other.kind
                        && !other.path.is_empty()
                        && norm(Path::new(&other.path)) == norm(path)
                })
            {
                return Err("同一数据路径已经启用，请为不同实例指定独立路径".into());
            }
        } else {
            s.direct = false
        }
        if s.id.is_empty() {
            s.id = format!(
                "ag-{}",
                crate::new_random_service_id().trim_start_matches("svc-")
            );
            if self.sources.iter().any(|a| a.id == s.id) {
                return Err("请重试生成 ID".into());
            }
            self.sources.push(s.clone())
        } else {
            let current = self
                .sources
                .iter_mut()
                .find(|a| a.id == s.id && a.kind == s.kind)
                .ok_or("实例已移除或类型发生变化")?;
            *current = s.clone();
        }
        Ok(s.id)
    }
}
static EDIT: Mutex<()> = Mutex::new(());
fn edit<T>(
    app: &AppHandle,
    f: impl FnOnce(&mut Settings) -> Result<T, String>,
) -> Result<T, String> {
    let state = app.state::<AppState>();
    let root = base_dir(&state);
    let _guard = EDIT.lock().map_err(|_| "来源配置不可用")?;
    let mut cfg = Settings::read(&root)?;
    let res = f(&mut cfg)?;
    let p = file(&root);
    fs::create_dir_all(p.parent().unwrap()).map_err(|e| e.to_string())?;
    crate::save_settings_file(&p, &json!(cfg))?;
    Ok(res)
}
#[tauri::command]
pub async fn agent_save(app: AppHandle, source: Source) -> Result<String, String> {
    edit(&app, |cfg| cfg.save(source))
}
#[tauri::command]
pub async fn agent_remove(app: AppHandle, id: String) -> Result<(), String> {
    edit(&app, |cfg| {
        let idx = cfg
            .sources
            .iter()
            .position(|s| s.id == id)
            .ok_or("实例已移除")?;
        cfg.sources.remove(idx);
        Ok(())
    })?;
    let dir = cache(&base_dir(&app.state::<AppState>()), &id);
    tauri::async_runtime::spawn_blocking(move || {
        if let Ok(_guard) = RUNTIME.lock() {
            // Never recursively remove a user-supplied tree or follow a cache symlink.
            if dir.symlink_metadata().is_ok_and(|m| m.is_dir()) {
                for entry in fs::read_dir(&dir).into_iter().flatten().flatten() {
                    let name = entry.file_name();
                    let name = name.to_string_lossy();
                    if name.starts_with("usage-v1-")
                        && name.ends_with(".json")
                        && entry.file_type().is_ok_and(|f| f.is_file())
                    {
                        let _ = fs::remove_file(entry.path());
                    }
                }
                let _ = fs::remove_dir(dir);
            }
        }
    });
    Ok(())
}
#[derive(Default)]
struct Runtime {
    root: PathBuf,
    index: ledger::Index,
    settings: Settings,
    flows: Vec<ledger::Flow>,
    states: Vec<Value>,
    warnings: Vec<String>,
    failures: HashMap<String, (u32, Instant, String)>,
    updated: i64,
}
static RUNTIME: LazyLock<Mutex<Runtime>> = LazyLock::new(Default::default);
fn cache(root: &Path, id: &str) -> PathBuf {
    root.join("data/agents/index").join(id)
}
fn now() -> i64 {
    chrono::Local::now().timestamp()
}
impl Runtime {
    fn sync(&mut self, state: &AppState, force: bool) -> Result<(), String> {
        let root = base_dir(state);
        let cfg = Settings::read(&root)?;
        if self.root == root
            && self.settings == cfg
            && now().abs_diff(self.updated) < if force { 1 } else { 30 }
        {
            return Ok(());
        }
        if self.settings != cfg || self.root != root {
            self.failures.clear()
        }
        self.warnings.clear();
        self.states.clear();
        let proxy = self.index.load(
            &stats_dir(state),
            &config_path(state),
            &pricing_path(state),
            crate::proxy::entry_service_id(state),
            &mut self.warnings,
        );
        let mut scans = Vec::new();
        for s in &cfg.sources {
            let mut status = "仅代理".to_string();
            let mut scan = collect::Scan::default();
            let mut updated = 0;
            if !s.enabled {
                status = "已禁用".into()
            } else if !s.path.is_empty() {
                let retry = self
                    .failures
                    .get(&s.id)
                    .filter(|(_, until, _)| !force && *until > Instant::now());
                if let Some((_, _, message)) = retry {
                    status = format!("未同步 · {message}（等待重试）");
                } else {
                    let result = adapter(&s.kind)
                        .and_then(|a| a.local.as_ref())
                        .ok_or_else(|| "不支持该本地适配器".to_owned())
                        .and_then(|local| {
                            collect::scan(local.codec, Path::new(&s.path), &cache(&root, &s.id))
                        });
                    match result {
                        Ok(v) => {
                            self.failures.remove(&s.id);
                            updated = now();
                            scan = v;
                            status = if !scan.warning.is_empty() {
                                scan.warning.clone()
                            } else if scan.events.is_empty() {
                                "暂无用量".into()
                            } else {
                                "已同步".into()
                            };
                        }
                        Err(e) => {
                            let step = self
                                .failures
                                .get(&s.id)
                                .map_or(0, |(n, _, _)| (*n + 1).min(4));
                            status = format!("未同步 · {e}");
                            self.failures.insert(
                                s.id.clone(),
                                (step, Instant::now() + Duration::from_secs(60 << step), e),
                            );
                        }
                    }
                }
            }
            let mut item = json!(s);
            item["status"] = json!(status);
            item["updatedAt"] = json!(updated);
            item["bytes"] = json!(scan.bytes);
            item["sessions"] = json!(scan
                .events
                .iter()
                .map(|e| &e.session)
                .filter(|id| !id.is_empty())
                .collect::<HashSet<_>>()
                .len());
            item["lastActivity"] =
                json!(scan.events.iter().map(|e| e.timestamp).max().unwrap_or(0));
            item["quota"] = if scan.quota.is_array() {
                scan.quota
            } else {
                json!([])
            };
            self.states.push(item);
            scans.push(scan.events);
        }
        let local = cfg
            .sources
            .iter()
            .zip(&scans)
            .flat_map(|(s, list)| list.iter().map(move |e| (s, e)))
            .collect();
        self.flows = ledger::reconcile(proxy, local, &mut self.warnings);
        self.settings = cfg;
        self.updated = now();
        self.root = root;
        Ok(())
    }
    fn report(&self, start: &str, end: &str) -> Value {
        let flows: Vec<_> = self
            .flows
            .iter()
            .filter(|r| r.day() >= start && (end.is_empty() || r.day() <= end))
            .collect();
        // Overlay official snapshots at read time, even when the scan is cached.
        let mut sources = self.states.clone();
        if let Ok(store) = QUOTAS.try_lock() {
            for (source, item) in self.settings.sources.iter().zip(&mut sources) {
                if let Some((at, Ok(q))) = store.get(&(self.root.clone(), source.id.clone())) {
                    if source.enabled
                        && default_source(source)
                        && at.elapsed() < QUOTA_TTL
                        && q[0]["updatedAt"].as_i64() > item["quota"][0]["updatedAt"].as_i64()
                    {
                        item["quota"] = q.clone();
                    }
                }
            }
        }
        json!({"sources":sources,"adapters":adapters(),"flows":flows,"updatedAt":self.updated,
        "warnings":self.warnings})
    }
}
#[tauri::command]
pub async fn agent_report(
    app: AppHandle,
    start: String,
    end: String,
    force: bool,
) -> Result<Value, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let mut rt = RUNTIME.lock().map_err(|_| "索引不可用")?;
        rt.sync(&app.state::<AppState>(), force)?;
        Ok(rt.report(&start, &end))
    })
    .await
    .map_err(|e| e.to_string())?
}
fn default_source(s: &Source) -> bool {
    collect::default_path(&s.kind).is_some_and(|p| p == Path::new(&s.path))
}
const QUOTA_TTL: Duration = Duration::from_secs(120);
type QuotaCache = HashMap<(PathBuf, String), (Instant, Result<Value, String>)>;
static QUOTAS: LazyLock<Mutex<QuotaCache>> = LazyLock::new(Default::default);
#[tauri::command]
pub async fn agent_quota(app: AppHandle, id: String) -> Result<Value, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let root = base_dir(&app.state::<AppState>());
        let cfg = Settings::read(&root)?;
        let s = cfg
            .sources
            .iter()
            .find(|s| s.enabled && s.id == id)
            .ok_or("请先启用来源")?;
        if !default_source(s) {
            return Err("官方查询仅支持默认客户端路径，无法验证当前实例身份".into());
        }
        query_quota(root, id, &s.kind)
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
pub async fn local_agent_quota(app: AppHandle, kind: String) -> Result<Value, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let root = base_dir(&app.state::<AppState>());
        query_quota(root, format!("local:{kind}"), &kind)
    })
    .await
    .map_err(|e| e.to_string())?
}

fn query_quota(root: PathBuf, id: String, kind: &str) -> Result<Value, String> {
    let fetch = adapter(kind)
        .and_then(|a| a.official)
        .ok_or("此适配器不支持官方额度")?;
    let mut store = QUOTAS
        .try_lock()
        .map_err(|_| "其他额度查询进行中，请稍后重试")?;
    store.retain(|_, (at, result)| {
        at.elapsed()
            < if result.is_ok() {
                QUOTA_TTL
            } else {
                Duration::from_secs(30)
            }
    });
    let (_, value) = store
        .entry((root, id))
        .or_insert_with(|| (Instant::now(), fetch()));
    value.clone()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn reports_drop_expired_official_quota_without_rescanning() {
        let mut rt = Runtime::default();
        let id = "ag-test-expiry".to_string();
        let Some(path) = collect::default_path("codex") else {
            return;
        };
        rt.settings.sources.push(Source {
            id: id.clone(),
            kind: "codex".into(),
            enabled: true,
            path: path.to_string_lossy().into_owned(),
            ..Default::default()
        });
        rt.states.push(json!({"quota":[{"updatedAt":1}]}));
        let key = (rt.root.clone(), id);
        let now = Instant::now();
        QUOTAS
            .lock()
            .unwrap()
            .insert(key.clone(), (now, Ok(json!([{"updatedAt":2}]))));
        assert_eq!(rt.report("", "")["sources"][0]["quota"][0]["updatedAt"], 2);
        QUOTAS.lock().unwrap().get_mut(&key).unwrap().0 = now - QUOTA_TTL;
        assert_eq!(rt.report("", "")["sources"][0]["quota"][0]["updatedAt"], 1);
        QUOTAS.lock().unwrap().remove(&key);
    }
    #[test]
    fn adapter_contract() {
        let mut kinds = HashSet::new();
        for adapter in adapters() {
            let kind = adapter["kind"].as_str().unwrap().to_owned();
            assert!(kinds.insert(kind.clone()));
            assert_eq!(adapter["path"] == "", kind == "generic");
            assert!(adapter["capabilities"]
                .as_array()
                .unwrap()
                .contains(&json!("代理关联")));
            let mut cfg = Settings::default();
            let id = cfg
                .save(Source {
                    kind: kind.clone(),
                    name: "instance".into(),
                    enabled: true,
                    ..Default::default()
                })
                .unwrap();
            assert!(valid_id(&id));
            let mut s = cfg.sources[0].clone();
            s.name = "renamed".into();
            s.enabled = false;
            assert_eq!(cfg.save(s).unwrap(), id);
            assert_eq!(cfg.sources.len(), 1);
            let root = tempfile::tempdir().unwrap();
            let path = file(root.path());
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            crate::save_settings_file(&path, &json!(cfg)).unwrap();
            assert_eq!(Settings::read(root.path()).unwrap().sources, cfg.sources);
        }
    }
}
