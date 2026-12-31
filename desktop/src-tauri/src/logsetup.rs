//! 极简文件日志：把 `log` 门面（tauri / tauri-runtime-wry / wry 内部都在用）
//! 与 panic 信息写到 exe 同目录的 `o2a-desktop.log`。
//!
//! 为什么需要它：`tauri-runtime-wry` 把窗口/WebView 创建失败一律走
//! `log::error!`（见 `tauri-runtime-wry-2.11.4/src/lib.rs:4071` 与 `:4081`），
//! 而 release 版 `windows_subsystem = "windows"` 没有控制台，desktop crate 也没装
//! logger，于是「窗口没出来」这件事在外部完全静默。装一个 logger 才能看到真实原因。
//!
//! 开关：环境变量 `O2A_LOG` = off | error | warn | info（默认）| debug | trace。

use std::fs::File;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

pub(crate) fn safe_line(line: &str) -> &str {
    const HIDDEN: &str = "[已隐藏可能含敏感信息的日志]\n";
    if line.len() > 65536 {
        return HIDDEN;
    }
    let lower = line.to_ascii_lowercase();
    // Include legacy engine output, JSON fields, query strings and header dumps.
    let protected = [
        "authorization",
        "bearer",
        "x-api-key",
        "api_key",
        "api-key",
        "auth_token",
        "access_token",
        "refresh_token",
        "accesstoken",
        "refreshtoken",
        "authtoken",
        "cookie",
        "password",
        "sk-",
        "token=",
        "secret=",
        "apikey",
        "private key",
        "\"key\"",
        "\"token\"",
        "\"secret\"",
        "\"prompt\"",
        "\"messages\"",
        "oc-session",
        "x-session-id",
        "session_id",
    ];
    if protected.iter().any(|marker| lower.contains(marker))
        || lower.contains("://")
        || lower
            .split_whitespace()
            .any(|word| matches!(word, "token" | "secret" | "key"))
    {
        HIDDEN
    } else {
        line
    }
}

fn open_log(path: &Path) -> std::io::Result<File> {
    match std::fs::symlink_metadata(path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            if let Err(e) = o2a_config::storage::create_private(path) {
                if e.kind() != std::io::ErrorKind::AlreadyExists {
                    return Err(e);
                }
            }
        }
        Err(e) => return Err(e),
        Ok(m) if !m.is_file() => return Err(std::io::ErrorKind::InvalidInput.into()),
        Ok(_) => {}
    }
    let file = File::options().append(true).open(path)?;
    let current = std::fs::symlink_metadata(path)?;
    if !current.is_file() {
        return Err(std::io::ErrorKind::InvalidInput.into());
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};
        let meta = file.metadata()?;
        if meta.nlink() != 1 || current.ino() != meta.ino() || current.dev() != meta.dev() {
            return Err(std::io::ErrorKind::InvalidInput.into());
        }
        if meta.mode() & 0o077 != 0 {
            file.set_permissions(std::fs::Permissions::from_mode(meta.mode() & 0o600))?;
        }
    }
    Ok(file)
}

pub(crate) struct RollingLog {
    path: PathBuf,
    file: Option<File>,
    size: u64,
    limit: u64,
}

impl RollingLog {
    pub fn open(path: PathBuf, limit: u64) -> std::io::Result<Self> {
        let file = open_log(&path)?;
        let size = file.metadata()?.len();
        Ok(Self {
            path,
            file: Some(file),
            size,
            limit,
        })
    }

    pub fn append(&mut self, line: &[u8]) -> std::io::Result<()> {
        if self.size.saturating_add(line.len() as u64) > self.limit {
            self.file.take();
            if !crate::proxy::rotate_log_if_needed(&self.path, 0) && self.path.try_exists()? {
                return Err(std::io::Error::other("日志轮转失败"));
            }
            self.size = 0;
        }
        if self.file.is_none() {
            self.file = Some(open_log(&self.path)?);
        }
        self.file.as_mut().unwrap().write_all(line)?;
        self.size += line.len() as u64;
        Ok(())
    }
}

struct FileLogger {
    output: Mutex<Option<RollingLog>>,
    level: log::LevelFilter,
}

impl log::Log for FileLogger {
    fn enabled(&self, metadata: &log::Metadata<'_>) -> bool {
        metadata.level() <= self.level
    }

    fn log(&self, record: &log::Record<'_>) {
        if !self.enabled(record.metadata()) {
            return;
        }
        let ts = chrono::Local::now().format("%Y-%m-%d %H:%M:%S%.3f");
        let line = format!(
            "[{ts}] {:<5} {}: {}\n",
            record.level(),
            record.target(),
            record.args()
        );
        if let Ok(mut log) = self.output.lock() {
            if let Some(file) = log.as_mut() {
                if let Err(err) = file.append(safe_line(&line).as_bytes()) {
                    eprintln!("桌面日志写入失败（{}）", err.kind());
                }
            }
        }
    }

    fn flush(&self) {}
}

fn log_path() -> PathBuf {
    if let Some(p) = std::env::var_os("O2A_LOG_FILE") {
        return PathBuf::from(p);
    }
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            return dir.join("o2a-desktop.log");
        }
    }
    std::env::temp_dir().join("o2a-desktop.log")
}

pub fn init() {
    let path = log_path();
    let level = match std::env::var("O2A_LOG").ok().as_deref() {
        Some("off") => log::LevelFilter::Off,
        Some("error") => log::LevelFilter::Error,
        Some("warn") => log::LevelFilter::Warn,
        Some("debug") => log::LevelFilter::Debug,
        Some("trace") => log::LevelFilter::Trace,
        _ => log::LevelFilter::Info,
    };

    // log::set_logger 要求 'static；泄漏一个 Box 换来免锁的一次性初始化。
    let logger = Box::leak(Box::new(FileLogger {
        output: Mutex::new(if level == log::LevelFilter::Off {
            None
        } else {
            RollingLog::open(path, crate::proxy::LOG_ROTATE_BYTES)
                .map_err(|e| {
                    eprintln!("桌面日志打开失败（{}）", e.kind());
                })
                .ok()
        }),
        level,
    }));
    let installed = log::set_logger(logger).is_ok();
    log::set_max_level(level);

    // panic 也要落盘：release 没有控制台，否则闪退后什么都看不到。
    std::panic::set_hook(Box::new(move |info| {
        // Panic payloads can contain a serialized request or a malformed credential.
        let line = info.location().map(|location| location.line()).unwrap_or(0);
        log::error!("桌面进程异常，代码行 {line}");
        eprintln!("桌面进程异常，代码行 {line}");
    }));

    if installed {
        log::info!(
            "o2a-desktop {} logger ready (level={level})",
            env!("CARGO_PKG_VERSION")
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn live_rotation_and_sensitive_lines() {
        for line in [
            "Authorization: Bearer fixture",
            "https://user:fixture@test.invalid",
            "https://test.invalid/?token=fixture",
            "https://test.invalid/fixture/v1",
            "api_key=fixture",
            "sk-fixture",
            r#"{"key":"fixture"}"#,
            r#"{"secret":"fixture"}"#,
            "cookie = fixture",
            "accessToken: fixture",
            "Bearer\tfixture",
        ] {
            assert!(!safe_line(line).contains("fixture"));
        }
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("test.log");
        let mut writer = RollingLog::open(path.clone(), 8).unwrap();
        for line in ["first", "second", "third"] {
            writer.append(line.as_bytes()).unwrap();
        }
        assert_eq!(std::fs::read_to_string(path).unwrap(), "third");
        assert_eq!(
            std::fs::read_to_string(dir.path().join("test.log.1")).unwrap(),
            "second"
        );
    }

    #[cfg(unix)]
    #[test]
    fn private_append_rejects_links_and_preserves_parallel_writes() {
        use std::os::unix::fs::PermissionsExt;
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("proxy.log");
        std::fs::write(&path, "start").unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
        let mut one = open_log(&path).unwrap();
        let mut two = open_log(&path).unwrap();
        one.write_all(b"1").unwrap();
        two.write_all(b"2").unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"start12");
        assert_eq!(path.metadata().unwrap().permissions().mode() & 0o777, 0o600);
        std::fs::hard_link(&path, root.path().join("linked")).unwrap();
        assert!(open_log(&path).is_err());
    }
}
