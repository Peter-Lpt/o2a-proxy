//! Only explicit refreshes for the default CLI identity reach this module.
//! See quota/VibeBar-LICENSE for the original DeepSeek plugin and protocol reference.
use serde_json::{json, Value};
use std::{
    env, fs,
    io::{BufRead, BufReader, Read, Write},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::mpsc,
    time::{Duration, Instant},
};

type Result<T> = std::result::Result<T, String>;
const BAD: &str = "CLI 没有返回可识别的官方额度，请检查登录和版本";
const OFFLINE: &str = "官方额度服务不可用，请检查网络、登录或 CLI 版本";
const ISOLATION: &str = "无法隔离额度查询，未访问原始配置";
const LIMIT: u64 = 512 * 1024;

fn executable(name: &str) -> Result<PathBuf> {
    let mut dirs: Vec<_> = env::split_paths(&env::var_os("PATH").unwrap_or_default())
        .filter(|dir| dir.is_absolute())
        .collect();
    if let Some(home) = env::home_dir() {
        dirs.extend(
            [
                ".local/bin",
                ".bun/bin",
                ".npm-global/bin",
                "AppData/Roaming/npm",
            ]
            .map(|p| home.join(p)),
        );
    }
    #[cfg(unix)]
    dirs.extend(
        [
            "/opt/homebrew/bin",
            "/usr/local/bin",
            "/usr/bin",
            "/Applications/ChatGPT.app/Contents/Resources/codex-cli/CodexCLI.app/Contents/MacOS",
            "/Applications/DeepSeek Harness.app/Contents/Resources/runtime/cli/bin",
        ]
        .map(PathBuf::from),
    );
    #[cfg(windows)]
    let suffixes = [".exe", ".cmd"];
    #[cfg(not(windows))]
    let suffixes = [""];
    for dir in dirs {
        for suffix in suffixes {
            let path = dir.join(format!("{name}{suffix}"));
            if path.is_file() {
                return Ok(path);
            }
        }
    }
    Err(format!("未找到官方 {name} CLI"))
}

/// Synchronous CLI worker, called only from a blocking task. One deadline and a
/// hard total output bound. Never forward stderr, launch arguments or raw lines.
struct Pipe {
    child: Child,
    lines: mpsc::Receiver<String>,
    deadline: Instant,
}

impl Drop for Pipe {
    fn drop(&mut self) {
        self.child.stdin.take();
        if !matches!(self.child.try_wait(), Ok(Some(_))) {
            #[cfg(windows)]
            if let Some(root) = env::var_os("SystemRoot") {
                use std::os::windows::process::CommandExt;
                let _ = Command::new(PathBuf::from(root).join("System32/taskkill.exe"))
                    .args(["/T", "/F", "/PID", &self.child.id().to_string()])
                    .creation_flags(0x08000000)
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .status();
            }
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }
}

impl Pipe {
    fn start(
        binary: &Path,
        args: &[&str],
        dir: &Path,
        deadline: Instant,
        dsh_version: Option<&str>,
    ) -> Result<Self> {
        let mut cmd = Command::new(binary);
        cmd.args(args)
            .current_dir(dir)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .env_remove("CLAUDECODE")
            .env_remove("CLAUDE_CODE_REMOTE_SESSION_ID")
            .env("CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC", "1")
            .env("DISABLE_AUTOUPDATER", "1");
        if let Some(version) = dsh_version {
            cmd.env("DSH_HOME", dir).env("VIBEBAR_DSH_VERSION", version);
        }
        if let Some(parent) = binary.parent() {
            let extra = [
                parent,
                Path::new("/opt/homebrew/bin"),
                Path::new("/usr/local/bin"),
            ];
            let path = env::var_os("PATH").unwrap_or_default();
            if let Ok(augmented) = env::join_paths(
                extra
                    .into_iter()
                    .filter(|p| p.is_absolute())
                    .map(Path::to_path_buf)
                    .chain(env::split_paths(&path)),
            ) {
                cmd.env("PATH", augmented);
            }
        }
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            cmd.creation_flags(0x08000000);
        }
        let mut child = cmd.spawn().map_err(|_| "无法启动官方 CLI")?;
        let stdout = child.stdout.take().ok_or(OFFLINE)?;
        let (tx, lines) = mpsc::sync_channel(4);
        std::thread::spawn(move || {
            for line in BufReader::new(stdout.take(LIMIT))
                .lines()
                .map_while(std::result::Result::ok)
            {
                if tx.send(line).is_err() {
                    break;
                }
            }
        });
        Ok(Self {
            child,
            lines,
            deadline,
        })
    }
    fn send(&mut self, v: Value) -> Result<()> {
        writeln!(self.child.stdin.as_mut().ok_or(OFFLINE)?, "{v}").map_err(|_| OFFLINE.into())
    }
    fn line(&self) -> Result<Option<String>> {
        match self
            .lines
            .recv_timeout(self.deadline.saturating_duration_since(Instant::now()))
        {
            Ok(s) => Ok(Some(s)),
            Err(mpsc::RecvTimeoutError::Disconnected) => Ok(None),
            Err(_) => Err("官方额度查询超时".into()),
        }
    }
    fn response(&self, accept: impl Fn(&Value) -> bool) -> Result<Value> {
        while let Some(line) = self.line()? {
            if let Ok(value) = serde_json::from_str::<Value>(&line) {
                if accept(&value) {
                    return Ok(value);
                }
            }
        }
        Err(OFFLINE.into())
    }
}

fn codex(binary: &Path, dir: &Path, deadline: Instant) -> Result<Vec<Value>> {
    let mut cli = Pipe::start(binary, &["app-server", "--stdio"], dir, deadline, None)?;
    cli.send(json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"clientInfo":{"name":"o2a","version":env!("CARGO_PKG_VERSION")}}}))?;
    let reply = cli.response(|v| v["id"] == 1 && v.get("method").is_none())?;
    if !reply["result"].is_object() {
        return Err(BAD.into());
    }
    cli.send(json!({"jsonrpc":"2.0","method":"initialized"}))?;
    cli.send(json!({"jsonrpc":"2.0","id":2,"method":"account/rateLimits/read","params":null}))?;
    let reply = cli.response(|v| v["id"] == 2 && v.get("method").is_none())?;
    if !reply["error"].is_null() {
        return Err("Codex 额度未授权或查询失败，请检查 CLI 登录".into());
    }
    Ok(codex_windows(&reply["result"]))
}

fn codex_windows(result: &Value) -> Vec<Value> {
    let mut rows = vec![];
    let mut pools = vec![];
    if let Some(groups) = result["rateLimitsByLimitId"].as_object() {
        pools.extend(groups.iter().map(|(k, v)| (k.as_str(), v)));
    }
    if pools.is_empty() {
        pools.push(("codex", &result["rateLimits"]));
    }
    for (pool, group) in pools.into_iter().take(32) {
        if pool.len() > 80
            || pool.starts_with("sk-")
            || !pool
                .chars()
                .all(|c| c.is_alphanumeric() || "._- ".contains(c))
        {
            continue;
        }
        for slot in ["primary", "secondary"] {
            let w = &group[slot];
            let Some(percent) = w["usedPercent"]
                .as_f64()
                .or_else(|| w["used_percent"].as_f64())
                .filter(|p| (0.0..=100.0).contains(p))
            else {
                continue;
            };
            let duration = match w["windowDurationMins"]
                .as_u64()
                .or_else(|| w["window_minutes"].as_u64())
            {
                Some(10080) => "7 天".into(),
                Some(n) if n > 0 && n % 60 == 0 => format!("{} 小时", n / 60),
                Some(n) if n > 0 => format!("{n} 分钟"),
                _ => slot.to_owned(),
            };
            let reset = w["resetsAt"]
                .as_i64()
                .or_else(|| w["resets_at"].as_i64())
                .filter(|v| *v > 0)
                .unwrap_or_default();
            rows.push(json!({"label":format!("{pool} · {duration}"),"usedPercent":percent,"resetAt":reset}));
        }
    }
    rows
}

// Adapted from VibeBar's DSH profile. credentials-local uses atomic replacement.
// No read/copy by the desktop, no fallback to launching in the real DSH_HOME.
fn profile(dir: &Path, original: &Path, legacy: bool) -> std::io::Result<()> {
    let target = dir.join(".credentials.yaml");
    #[cfg(unix)]
    std::os::unix::fs::symlink(original, target)?;
    #[cfg(windows)]
    std::os::windows::fs::symlink_file(original, target)?;
    let profile = dir.join("profiles/o2a");
    fs::create_dir_all(&profile)?;
    fs::write(
        profile.join("package.json"),
        r#"{"name":"o2a","private":true,"dsh":{"profile":{"bundles":[]}}}"#,
    )?;
    let plugin = profile.join("balance.mjs");
    fs::write(&plugin, include_str!("quota/dsh_balance.mjs"))?;
    let entry = serde_json::to_string(&plugin)?;
    let suffix = if legacy { "-platform" } else { "" };
    fs::write(
        profile.join("cordis.patch.yml"),
        format!(
            r#"- insert:
    - name: '@deepseek-ai/dsh-credentials-local'
      config:
        watch: false
    - name: '@deepseek-ai/dsh-authorization'
    - name: '@deepseek-ai/dsh-deepseek-account{suffix}'
    - name: {entry}
"#
        ),
    )
}

fn dsh(binary: &Path, dir: &Path, deadline: Instant) -> Result<Vec<Value>> {
    let sessions = super::collect::default_path("dsh").ok_or(ISOLATION)?;
    let original = sessions
        .parent()
        .filter(|p| p.is_absolute())
        .ok_or(ISOLATION)?
        .join(".credentials.yaml");
    if !original.is_file() {
        return Err("dsh 未授权，请先在官方客户端登录".into());
    }
    let version = Pipe::start(binary, &["--version"], dir, deadline, Some(""))?
        .line()?
        .ok_or(BAD)?;
    let version = version.trim().trim_start_matches('v');
    if version.len() > 60
        || !version.split(['-', '+']).next().is_some_and(|s| {
            s.split('.').count() == 3 && s.split('.').all(|part| part.parse::<u32>().is_ok())
        })
    {
        return Err(BAD.into());
    }
    profile(dir, &original, version.starts_with("0.1.")).map_err(|_| ISOLATION)?;
    let cli = Pipe::start(binary, &["--profile", "o2a"], dir, deadline, Some(version))?;
    while let Some(line) = cli.line()? {
        if let Some(payload) = line.strip_prefix("VIBEBAR_DSH=") {
            return wallets(&serde_json::from_str(payload).map_err(|_| BAD)?);
        }
    }
    Err(OFFLINE.into())
}

fn wallets(data: &Value) -> Result<Vec<Value>> {
    match data["status"].as_str() {
        Some("signed-out") => return Err("dsh 未授权，请先在官方客户端登录".into()),
        Some("ready") => {}
        _ => return Err(OFFLINE.into()),
    }
    let mut rows = vec![];
    for (field, label) in [("recharge", "充值余额"), ("bonus", "赠送余额")] {
        for wallet in data[field].as_array().ok_or(BAD)?.iter().take(8) {
            let unit = wallet["currency"]
                .as_str()
                .filter(|u| matches!(*u, "CNY" | "USD"))
                .ok_or(BAD)?;
            let amount = wallet["balance"]
                .as_f64()
                .or_else(|| wallet["balance"].as_str()?.parse::<f64>().ok())
                .filter(|v| v.is_finite())
                .ok_or(BAD)?;
            rows.push(json!({"label":format!("dsh · {label} ({unit})"),"remaining":amount,"unit":unit,"usedPercent":null,"resetAt":0}));
        }
    }
    Ok(rows)
}

fn claude(binary: &Path, dir: &Path, deadline: Instant) -> Result<Vec<Value>> {
    let status = Pipe::start(binary, &["auth", "status"], dir, deadline, None)?;
    let mut auth = String::new();
    while let Some(line) = status.line()? {
        auth.push_str(&line)
    }
    let auth: Value = serde_json::from_str(&auth).map_err(|_| BAD)?;
    if auth["loggedIn"] != true {
        return Err("Claude Code 未授权，请先在官方客户端登录".into());
    }
    if auth["authMethod"] != "claude.ai"
        || auth["apiProvider"] != "firstParty"
        || auth["apiKeySource"]
            .as_str()
            .is_some_and(|s| !matches!(s, "" | "none"))
    {
        return Err("当前 Claude Code 登录方式不支持订阅查询".into());
    }
    // Require the built-in local command on this very process. Never fall back
    // to free-form print mode, or pass a user-supplied command, input or tool.
    let mut cli = Pipe::start(
        binary,
        &[
            "--print",
            "--input-format",
            "stream-json",
            "--output-format",
            "stream-json",
            "--verbose",
            "--no-session-persistence",
            "--strict-mcp-config",
            "--setting-sources",
            "",
            "--tools",
            "",
        ],
        dir,
        deadline,
        None,
    )?;
    cli.send(
        json!({"type":"control_request","request_id":"init","request":{"subtype":"initialize"}}),
    )?;
    let init =
        cli.response(|v| v["type"] == "control_response" && v["response"]["request_id"] == "init")?;
    if !has_usage(&init) {
        return Err("当前 Claude Code 未声明内置 /usage，已跳过查询".into());
    }
    cli.send(json!({"type":"user","session_id":"","message":{"role":"user","content":"/usage"},"parent_tool_use_id":null}))?;
    cli.child.stdin.take();
    let answer = cli.response(|v| v["type"] == "result")?;
    if answer["is_error"] == true || answer["local_command"] != "usage" {
        return Err(BAD.into());
    }
    Ok(claude_windows(answer["result"].as_str().ok_or(BAD)?))
}

fn has_usage(init: &Value) -> bool {
    let Some(commands) = init
        .pointer("/response/response/commands")
        .and_then(Value::as_array)
    else {
        return false;
    };
    let mut matches = commands.iter().filter(|v| v["name"] == "usage");
    let Some(item) = matches.next() else {
        return false;
    };
    matches.next().is_none()
        && item["description"]
            .as_str()
            .is_some_and(|s| s.starts_with("Show session cost, plan usage"))
        && item["aliases"]
            .as_array()
            .is_some_and(|a| a.contains(&json!("cost")))
}

fn claude_windows(text: &str) -> Vec<Value> {
    let mut rows = vec![];
    let mut label = None;
    for line in text.lines().map(str::trim) {
        let line = line.to_ascii_lowercase();
        if line.starts_with("current session") {
            label = Some("本次会话");
        } else if line.starts_with("current week") {
            label = match line.split(':').next().unwrap_or_default().trim() {
                "current week" | "current week (all models)" => Some("本周 · 全部模型"),
                "current week (sonnet)" | "current week (sonnet only)" => Some("本周 · Sonnet"),
                "current week (opus)" | "current week (opus only)" => Some("本周 · Opus"),
                _ => None,
            };
        } else if line.starts_with("extra usage") || line.starts_with("what's contributing") {
            break;
        }
        let Some((before, after)) = line.split_once('%') else {
            continue;
        };
        let Some(name) = label.take() else { continue };
        let Some(value) = before
            .rsplit([' ', ':'])
            .next()
            .and_then(|s| s.parse::<f64>().ok())
            .filter(|v| (0.0..=100.0).contains(v))
        else {
            continue;
        };
        let used = if after.trim().starts_with("used") {
            value
        } else if after.trim().starts_with("left") || after.trim().starts_with("remaining") {
            100. - value
        } else {
            continue;
        };
        rows.push(json!({"label":name,"usedPercent":used,"resetAt":0}));
    }
    rows
}

pub fn fetch(kind: &str) -> Result<Value> {
    let query = match kind {
        "dsh" => dsh,
        "codex" => codex,
        "claude" => claude,
        _ => return Err("此适配器不支持官方额度".into()),
    };
    let binary = executable(kind)?;
    let mut temp = tempfile::Builder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        temp.permissions(fs::Permissions::from_mode(0o700));
    }
    let dir = temp.prefix("o2a-quota-").tempdir().map_err(|_| ISOLATION)?;
    let mut rows = query(
        &binary,
        dir.path(),
        Instant::now() + Duration::from_secs(15),
    )?;
    if rows.is_empty() {
        return Err(BAD.into());
    }
    let now = chrono::Utc::now().timestamp();
    for row in &mut rows {
        row["updatedAt"] = json!(now)
    }
    Ok(Value::Array(rows))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn codex_separates_windows_and_ignores_duplicate_summary() {
        let value = json!({"rateLimits":{"primary":{"usedPercent":70}},
            "rateLimitsByLimitId":{"codex":{"primary":{"usedPercent":0,"windowDurationMins":300,"resetsAt":500},
                "secondary":{"usedPercent":40.5,"windowDurationMins":10080}},
                "review":{"primary":{"usedPercent":140}}}});
        let rows = codex_windows(&value);
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0]["resetAt"], 500);
        assert_eq!(rows[0]["usedPercent"], 0.);
        assert_eq!(rows[1]["usedPercent"], 40.5);
        assert!(codex_windows(&json!({})).is_empty());
    }

    #[test]
    fn dsh_separates_wallets_and_units() {
        let mut data = json!({"status":"ready","recharge":[{"currency":"USD","balance":"2.5"}],
            "bonus":[{"currency":"CNY","balance":"0"}]});
        let rows = wallets(&data).unwrap();
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0]["remaining"], 2.5);
        assert_eq!(rows[1]["unit"], "CNY");
        data["bonus"][0]["balance"] = json!("NaN");
        assert!(wallets(&data).is_err());
        assert!(wallets(&json!({"status":"signed-out"})).is_err());
    }

    #[test]
    fn claude_requires_known_local_command_and_discards_unrelated_percentages() {
        assert!(!has_usage(
            &json!({"response":{"response":{"commands":[{"name":"usage"}]}}})
        ));
        assert!(has_usage(
            &json!({"response":{"response":{"commands":[{"name":"usage","aliases":["cost"],"description":"Show session cost, plan usage, and more"}]}}})
        ));
        let rows=claude_windows("Current session: 2% used\nCurrent week (all models)\n75.5% left\nWhat's contributing to your usage?\n99% private");
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[1]["usedPercent"], 24.5);
        assert!(fetch("unknown").is_err());
    }

    #[cfg(unix)]
    #[test]
    fn disposable_profile_only_links_and_replaces_its_own_entry() {
        let tmp = tempfile::tempdir().unwrap();
        let sandbox = tempfile::tempdir().unwrap();
        let source = tmp.path().join("fixture");
        fs::write(&source, b"opaque fixture").unwrap();
        profile(sandbox.path(), &source, true).unwrap();
        let path = sandbox.path().join(".credentials.yaml");
        assert!(path.is_symlink());
        let fresh = sandbox.path().join("fresh");
        fs::write(&fresh, b"updated").unwrap();
        fs::rename(fresh, path).unwrap();
        assert_eq!(fs::read(&source).unwrap(), b"opaque fixture");
    }
}
