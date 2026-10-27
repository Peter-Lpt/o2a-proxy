//! 极简文件日志：把 `log` 门面（tauri / tauri-runtime-wry / wry 内部都在用）
//! 与 panic 信息写到 exe 同目录的 `o2a-desktop.log`。
//!
//! 为什么需要它：`tauri-runtime-wry` 把窗口/WebView 创建失败一律走
//! `log::error!`（见 `tauri-runtime-wry-2.11.4/src/lib.rs:4071` 与 `:4081`），
//! 而 release 版 `windows_subsystem = "windows"` 没有控制台，desktop crate 也没装
//! logger，于是「窗口没出来」这件事在外部完全静默。装一个 logger 才能看到真实原因。
//!
//! 开关：环境变量 `O2A_LOG` = off | error | warn | info（默认）| debug | trace。

use std::io::Write;
use std::path::PathBuf;

struct FileLogger {
    path: PathBuf,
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
        if let Ok(mut f) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.path)
        {
            let _ = f.write_all(line.as_bytes());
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
        path: path.clone(),
        level,
    }));
    let installed = log::set_logger(logger).is_ok();
    log::set_max_level(level);

    // panic 也要落盘：release 没有控制台，否则闪退后什么都看不到。
    let panic_path = path.clone();
    std::panic::set_hook(Box::new(move |info| {
        let msg = format!("[PANIC] {info}\n");
        if let Ok(mut f) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&panic_path)
        {
            let _ = f.write_all(msg.as_bytes());
        }
        eprintln!("{msg}");
    }));

    if installed {
        log::info!(
            "=== o2a-desktop logger ready (level={level}, log={}) exe={:?} argv={:?} ===",
            path.display(),
            std::env::current_exe().ok(),
            std::env::args().collect::<Vec<_>>()
        );
    }
}
