//! Local usage indexing and manual CLI quota queries.
mod analytics;
mod collect;
pub mod local;
mod preferences;
mod quota;

use crate::{base_dir, AppState};
use serde_json::Value;
use std::{
    collections::HashMap,
    path::PathBuf,
    sync::{LazyLock, Mutex},
    time::{Duration, Instant},
};
use tauri::{AppHandle, Manager};

struct Adapter {
    kind: &'static str,
    name: &'static str,
    variable: &'static str,
    home: &'static str,
    child: &'static str,
    official: Option<fn() -> Result<Value, String>>,
}
impl Adapter {
    fn path(&self) -> Option<PathBuf> {
        let root = std::env::var_os(self.variable)
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .or_else(|| std::env::home_dir().map(|p| p.join(self.home)))?;
        if self.kind == "workbuddy" && !root.exists() && root.ends_with(".workbuddy") {
            return Some(root.with_file_name(".WorkBuddy").join(self.child));
        }
        Some(root.join(self.child))
    }
}
const fn local(
    kind: &'static str,
    name: &'static str,
    variable: &'static str,
    home: &'static str,
    child: &'static str,
    official: Option<fn() -> Result<Value, String>>,
) -> Adapter {
    Adapter {
        kind,
        name,
        variable,
        home,
        child,
        official,
    }
}
const ADAPTERS: &[Adapter] = &[
    local(
        "antigravity",
        "Antigravity",
        "O2A_AGY_HOME",
        ".gemini/antigravity",
        "conversations",
        None,
    ),
    local(
        "zcode",
        "ZCode",
        "O2A_ZCODE_HOME",
        ".zcode",
        "cli/db/db.sqlite",
        None,
    ),
    local(
        "workbuddy",
        "WorkBuddy",
        "O2A_WORKBUDDY_HOME",
        ".workbuddy",
        "projects",
        None,
    ),
    local(
        "doubaowork",
        "豆包工作",
        "O2A_VIBEBAR_HOME",
        "Library/Application Support/vibebar",
        "doubaowork-usage.sqlite",
        None,
    ),
    local(
        "omp",
        "Oh My Pi",
        "OMP_AGENT_DIR",
        ".omp/agent",
        "sessions",
        None,
    ),
    local(
        "openclaw",
        "OpenClaw",
        "OPENCLAW_STATE_DIR",
        ".openclaw",
        "agents",
        None,
    ),
    local(
        "opencode",
        "OpenCode",
        "OPENCODE_DATA_DIR",
        ".local/share/opencode",
        "opencode.db",
        None,
    ),
    local(
        "gemini",
        "Gemini CLI",
        "O2A_GEMINI_HOME",
        ".gemini",
        "tmp",
        None,
    ),
    local(
        "kimi",
        "Kimi Code",
        "O2A_KIMI_HOME",
        ".kimi-code",
        "sessions",
        None,
    ),
    local(
        "qwen",
        "Qwen Code",
        "O2A_QWEN_HOME",
        ".qwen",
        "projects",
        None,
    ),
    local(
        "dsh",
        "DeepSeek Harness",
        "DSH_HOME",
        ".dsh",
        "sessions",
        Some(|| quota::fetch("dsh")),
    ),
    local(
        "pi",
        "Pi",
        "PI_CODING_AGENT_DIR",
        ".pi/agent",
        "sessions",
        None,
    ),
    local(
        "codex",
        "Codex",
        "CODEX_HOME",
        ".codex",
        "sessions",
        Some(|| quota::fetch("codex")),
    ),
    local(
        "claude",
        "Claude Code",
        "CLAUDE_CONFIG_DIR",
        ".claude",
        "projects",
        Some(|| quota::fetch("claude")),
    ),
    local(
        "hermes",
        "Hermes",
        "HERMES_HOME",
        ".hermes",
        "state.db",
        None,
    ),
];
fn adapter(kind: &str) -> Option<&'static Adapter> {
    ADAPTERS.iter().find(|a| a.kind == kind)
}
const QUOTA_TTL: Duration = Duration::from_secs(120);
type QuotaCache = HashMap<(PathBuf, String), (Instant, Result<Value, String>)>;
static QUOTAS: LazyLock<Mutex<QuotaCache>> = LazyLock::new(Default::default);
#[tauri::command]
pub async fn local_agent_quota(app: AppHandle, kind: String) -> Result<Value, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let root = base_dir(&app.state::<AppState>());
        if preferences::paused(&root.join("data/agents/local"), &kind)? {
            return Err("采集已暂停".into());
        }
        query_quota(root, &kind)
    })
    .await
    .map_err(|e| e.to_string())?
}

fn query_quota(root: PathBuf, kind: &str) -> Result<Value, String> {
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
        .entry((root, kind.to_owned()))
        .or_insert_with(|| (Instant::now(), fetch()));
    value.clone()
}

#[test]
fn local_sources_are_unique_and_quota_is_opt_in() {
    let mut kinds = std::collections::HashSet::new();
    for a in ADAPTERS {
        assert!(kinds.insert(a.kind));
        assert_eq!(
            a.official.is_some(),
            matches!(a.kind, "dsh" | "codex" | "claude")
        );
    }
    assert!(query_quota(PathBuf::new(), "pi").is_err());
}
