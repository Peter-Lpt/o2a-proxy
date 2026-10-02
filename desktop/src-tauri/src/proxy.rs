use std::collections::HashMap;
use std::fs::File;
use std::io::{BufRead, BufReader, Read, Write};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use crate::AppState;

/// 事件出口：引擎子进程「启动失败 / 运行后停止」异步通知前端。
/// lib.rs setup 注入 Tauri emit；测试注入记录器。
type EventCallback = Box<dyn Fn(&str, &str, &str) + Send + Sync>;
static EVENT_CB: std::sync::OnceLock<EventCallback> = std::sync::OnceLock::new();

/// 注入事件出口（App 启动时调用一次；重复调用忽略）。
/// kind: "proxy-start-failed" | "proxy-stopped"；payload = {id, message}。
pub fn set_event_callback(cb: EventCallback) {
    let _ = EVENT_CB.set(cb);
}

/// 供桌面端上报自启失败：与子进程启动失败共用同一条事件通道。
pub fn report_start_failure(name: &str, message: &str) {
    emit_proxy_event("proxy-start-failed", name, message);
}

fn emit_proxy_event(kind: &str, name: &str, message: &str) {
    if let Some(cb) = EVENT_CB.get() {
        cb(kind, name, message);
    }
}

/// 测试夹具：确保 engine 二进制存在并拷贝到目标目录（root/o2a-engine）。
/// 二进制来源：workspace target/debug（cargo test 不构建 workspace crate，
/// 缺失时临时 cargo build -p o2a-engine 产出）。
#[cfg(test)]
fn ensure_engine_binary(root: &std::path::Path) -> PathBuf {
    let bin_name = if cfg!(target_os = "windows") {
        "o2a-engine.exe"
    } else {
        "o2a-engine"
    };
    let workspace = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("..");
    let built = workspace.join("target").join("debug").join(bin_name);
    if !built.is_file() {
        let status = std::process::Command::new("cargo")
            .args(["build", "-p", "o2a-engine", "-q"])
            .current_dir(&workspace)
            .status()
            .expect("cargo 不可用，无法构建测试用引擎二进制");
        assert!(status.success(), "cargo build -p o2a-engine 失败");
    }
    let dest = root.join(bin_name);
    std::fs::copy(&built, &dest).unwrap();
    dest
}

fn config_services(state: &AppState) -> Vec<serde_json::Value> {
    crate::read_config_value(state)
        .ok()
        .and_then(|c| c.get("services").cloned())
        .and_then(|v| v.as_array().cloned())
        .unwrap_or_default()
}

fn find_service<'a>(
    services: &'a [serde_json::Value],
    name: &str,
) -> Option<&'a serde_json::Value> {
    services.iter().find(|s| {
        let mode = s.get("mode").and_then(|m| m.as_str()).unwrap_or("claude");
        if mode != "claude" && mode != "codex" && mode != "direct" && mode != "auto" {
            return false;
        }
        // 同时接受 id（ 服务身份 id 化）与 comment（老配置/老脚本兼容），端口亦可用
        let sid = s.get("id").and_then(|v| v.as_str()).unwrap_or("");
        let comment = s.get("comment").and_then(|c| c.as_str()).unwrap_or("");
        let port = s
            .get("listen_address")
            .and_then(|p| p.as_str())
            .unwrap_or("");
        sid == name || comment == name || port == name
    })
}

fn is_service_enabled(svc: &serde_json::Value) -> bool {
    // 与引擎同口径（o2a-config 的 parse_service_enabled）：字符串 "false" 也算停用。
    // 过去这里是 as_bool().unwrap_or(true)，字符串 "false" 会变成「桌面 spawn、引擎退出 1」。
    o2a_config::parse_service_enabled(svc.get("enabled"))
}

/// 子进程是否还在跑：`try_wait` 顺带回收已退出的子进程，因此僵尸不会被当成"运行中"
/// （只判 pid 存在会误报）。桌面端各处判定运行态都走这一处，别再内联 `try_wait`。
pub(crate) fn is_alive(child: &mut std::process::Child) -> bool {
    child.try_wait().ok().flatten().is_none()
}

/// 行级 tee：逐行写日志文件（面板查看）+ 终端（dev/前台运行）；
/// `on_line` 回调用于识别引擎就绪标记（见 spawn_monitor）。
/// 逐行而非分块：保证就绪标记在打印后立即被识别，不被缓冲滞后。
fn tee_lines<R, F>(
    reader: R,
    file: Arc<Mutex<File>>,
    mut term: Box<dyn Write + Send>,
    mut on_line: F,
) where
    R: Read,
    F: FnMut(&str),
{
    let mut reader = BufReader::new(reader);
    let mut line = String::new();
    loop {
        line.clear();
        match reader.read_line(&mut line) {
            Ok(0) | Err(_) => break,
            Ok(_) => {}
        }
        on_line(line.trim_end_matches(['\r', '\n']));
        let bytes = line.as_bytes();
        if let Ok(mut f) = file.lock() {
            let _ = f.write_all(bytes);
            let _ = f.flush();
        }
        let _ = term.write_all(bytes);
        let _ = term.flush();
    }
}

fn log_path(state: &AppState, name: &str) -> PathBuf {
    let safe: String = name
        .chars()
        .map(|c| {
            if c.is_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect();
    // 日志统一收拢到统一位置下的 logs/（目录不存在时自动创建）
    let dir = crate::logs_dir(state);
    let _ = std::fs::create_dir_all(&dir);
    dir.join(format!("proxy_{}.log", safe))
}

/// 服务日志的单文件上限：启动时超过它就轮转一代，避免长期运行无限增长。
pub const LOG_ROTATE_BYTES: u64 = 5 * 1024 * 1024;

/// 启动前按需轮转日志：超过上限就把当前文件改名成 `<名字>.1`（覆盖上一代），随后新建空文件。
///
/// 只在 spawn 之前做：运行中的子进程还握着旧 fd，改名不影响它继续写旧文件（不会撕裂）。
/// 返回是否发生了轮转。
pub fn rotate_log_if_needed(path: &std::path::Path, cap: u64) -> bool {
    let Ok(meta) = std::fs::metadata(path) else {
        return false; // 还不存在：首次启动
    };
    if meta.len() <= cap {
        return false;
    }
    let mut rotated = path.as_os_str().to_os_string();
    rotated.push(".1");
    let rotated = PathBuf::from(rotated);
    // 覆盖上一代：先删旧的 `.1`，再改名（改名在同一目录内是原子的）
    let _ = std::fs::remove_file(&rotated);
    match std::fs::rename(path, &rotated) {
        Ok(()) => true,
        Err(e) => {
            eprintln!("日志轮转失败（继续追加写原文件）: {e}");
            false
        }
    }
}

/// 打开服务日志（必要时先轮转）：追加写、保留历史，统一收拢在 `logs/proxy_<名字>.log`。
/// 返回 (日志句柄, 日志路径)：路径同时要传给子进程监视，用于追加/读取尾部。
fn open_service_log(
    state: &AppState,
    name: &str,
) -> Result<(Arc<Mutex<std::fs::File>>, PathBuf), String> {
    let log = log_path(state, name);
    rotate_log_if_needed(&log, LOG_ROTATE_BYTES);
    let file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&log)
        .map_err(|e| format!("无法创建日志文件: {e}"))?;
    Ok((Arc::new(Mutex::new(file)), log))
}

fn read_log_tail(p: &std::path::Path, max: usize) -> String {
    let Ok(mut f) = File::open(p) else {
        return String::new();
    };
    let mut s = String::new();
    if f.read_to_string(&mut s).is_err() {
        return String::new();
    }
    let bytes = s.as_bytes();
    let mut idx = bytes.len().saturating_sub(max);
    while idx < bytes.len() && (bytes[idx] & 0xC0) == 0x80 {
        idx += 1;
    }
    s[idx..].trim().to_string()
}

fn service_host_port(svc: &serde_json::Value) -> (String, u16) {
    let host = svc
        .get("listen_host")
        .and_then(|v| v.as_str())
        .unwrap_or("127.0.0.1")
        .to_string();
    let port: u16 = svc
        .get("listen_address")
        .and_then(|v| v.as_u64().map(|n| n as u16))
        .or_else(|| {
            svc.get("listen_address")
                .and_then(|v| v.as_str())
                .and_then(|x| x.parse().ok())
        })
        .unwrap_or(0);
    (host, port)
}

pub fn start_service(state: &AppState, name: &str) -> Result<(), String> {
    // 整段串行：「查是否已在运行 → spawn → 登记」必须原子，否则并发启动会留下失管进程
    let _starting = state.start_lock.lock().unwrap_or_else(|e| e.into_inner());
    let services = config_services(state);
    let svc = match find_service(&services, name) {
        Some(s) => s,
        None => return Err(format!("未找到服务: {name}")),
    };
    if !is_service_enabled(svc) {
        return Err(format!(
            "服务已停用（enabled=false），请先在面板启用: {name}"
        ));
    }
    // 启动验证用 host/port（引擎将绑定到此地址；在 spawn 前取出，避免借用冲突）
    let (host, port) = service_host_port(svc);
    let already_running = {
        let mut children = state.children.lock().unwrap();
        match children.get_mut(name) {
            Some(child) => {
                if is_alive(child) {
                    true
                } else {
                    children.remove(name);
                    false
                }
            }
            None => false,
        }
    };
    if already_running {
        return Ok(());
    }
    // 追加写而非覆盖：保留历史日志，便于回溯（旧布局下的根目录 proxy_*.log 历史不会丢失）；
    // 超过上限时在启动这一刻先轮转一代，避免长期运行无限增长
    let (file, log) = open_service_log(state, name)?;
    // 配置位置显式传给子进程：可能来自环境变量或 UI 保存的 settings.json（子进程读不到后者），
    // 保证子进程与桌面端读写同一份 config.json / auth.json。
    let config_path = crate::config_path(state);
    let auth_path = crate::auth_path(state);
    // 配置未显式指定统计目录时，把默认目录传给引擎，保证两端路径一致
    let has_stats_dir = crate::read_config_value(state)
        .ok()
        .and_then(|c| {
            c.get("cache_stats_dir")
                .and_then(|v| v.as_str())
                .map(|s| !s.trim().is_empty())
        })
        .unwrap_or(false);

    // Rust 引擎：显式传 CLI 参数（--service/--config/--auth），不依赖 cwd 探测
    let Some(bin) = &state.engine_binary else {
        return Err("未找到 o2a-engine 引擎二进制（O2A_ENGINE / 项目根 / 程序同目录）".to_string());
    };
    let mut cmd = Command::new(bin);
    cmd.arg("--service")
        .arg(name)
        .arg("--config")
        .arg(&config_path)
        .arg("--auth")
        .arg(&auth_path);
    // 显式传桌面端自身 PID：引擎 watchdog 以它为父进程基准。
    // 引擎初始化耗时可能超过桌面端退出窗口，若引擎自己快照 getppid()，
    // 父进程已死时快照到 1（孤儿）永不退出；传 PID 则无此竞态。
    cmd.arg("--parent").arg(std::process::id().to_string());
    // 定价文件：统一位置下存在时显式传入（引擎默认解析为 env > config 同目录 > cwd）
    let pricing = crate::pricing_path(state);
    let plans = crate::plans_path(state);
    if pricing.is_file() {
        cmd.env("O2A_PRICING", &pricing);
    }
    if plans.is_file() {
        cmd.env("O2A_PLANS", &plans);
    }
    // cwd 设为统一位置：引擎对相对路径（cache_stats_dir / 本地 token 文件）的
    // 解析基准与桌面端一致
    cmd.current_dir(crate::base_dir(state))
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    // Windows 下禁用子进程控制台窗口（CREATE_NO_WINDOW）：
    // 否则从 GUI 桌面端启动引擎子进程时会弹出一个 cmd 黑窗。
    #[cfg(target_os = "windows")]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x08000000);
    }
    if !has_stats_dir {
        cmd.env("CACHE_STATS_DIR", crate::default_stats_dir(state));
    }
    // 配置位置显式传给子进程（--config/--auth 与 env 双保险，与旧逻辑一致）
    cmd.env("O2A_CONFIG", &config_path);
    cmd.env("O2A_AUTH", &auth_path);
    let mut child = cmd.spawn().map_err(|e| format!("启动失败: {e}"))?;
    let pid = child.id();
    let stdout = child
        .stdout
        .take()
        .map(|r| Box::new(r) as Box<dyn Read + Send>);
    let stderr = child
        .stderr
        .take()
        .map(|r| Box::new(r) as Box<dyn Read + Send>);
    state
        .children
        .lock()
        .unwrap()
        .insert(name.to_string(), child);
    // spawn 即返回：不再同步等待验证窗口（旧行为固定等 1.2s）。
    // 就绪/失败由监视线程异步检测并事件通知前端：
    // - 就绪：引擎绑定端口后向 stdout 打印「代理启动: http://...」，行级 tee 识别该标记；
    // - 失败：进程退出且从未就绪 → proxy-start-failed 事件（附日志尾部）；
    // - 运行后停止/退出：proxy-stopped 事件（前端刷新状态）。
    spawn_monitor(
        Arc::clone(&state.children),
        MonitorSpec {
            key: name,
            pid,
            file,
            log: &log,
            stdout,
            stderr,
            host: &host,
            port,
            expect_entry: false,
        },
    );
    Ok(())
}

/// 引擎子进程监视：就绪标记识别 + 退出检测 + 事件通知。
/// 三个线程：stdout 行级 tee（识别就绪标记）/ stderr 行级 tee / 退出轮询。
/// 只持有 children 的 Arc（不拖住整个 AppState 的借用生命周期，线程可 'static）。
/// 跨平台：BufReader 逐行读、TcpStream 探测、线程模型在 Windows/macOS/Linux
/// 语义一致；Rust 的 stdout 为行缓冲（LineWriter），标记打印后可实时被识别。
/// 一个子进程的监视参数。
///
/// 收成结构体是因为这 9 项里同类型相邻的太多（`name`/`host`/`log`、`pid`/`port`），
/// 位置传参时传错一栏编译器不会报错，而后果是"监控了错误的端口/写错日志文件"。
struct MonitorSpec<'a> {
    /// children 表里的键
    key: &'a str,
    pid: u32,
    /// 日志文件（tee 与退出时打印尾部都用它）
    file: Arc<Mutex<File>>,
    log: &'a std::path::Path,
    stdout: Option<Box<dyn Read + Send>>,
    stderr: Option<Box<dyn Read + Send>>,
    host: &'a str,
    port: u16,
    /// true = 聚合入口子进程：就绪标记必须是「统一入口启动」。
    /// 旧引擎二进制不认识 --entry 时会退回普通模式（逐服务绑端口、日志「代理启动」），
    /// 那是级联起全部服务而不是启动失败 —— 见 wrong_mode 处理。
    expect_entry: bool,
}

fn spawn_monitor(children: Arc<Mutex<HashMap<String, Child>>>, spec: MonitorSpec<'_>) {
    let MonitorSpec {
        key: name,
        pid,
        file,
        log,
        stdout,
        stderr,
        host,
        port,
        expect_entry,
    } = spec;
    let ready = Arc::new(AtomicBool::new(false));
    // 聚合入口「起错模式」标志：引擎二进制过旧（无 --entry）时会被当成普通模式拉起，
    // 静默绑满所有服务端口。识别到即杀掉，避免“点聚合 = 起全部服务”。
    let wrong_mode = Arc::new(AtomicBool::new(false));
    if let Some(out) = stdout {
        let file = Arc::clone(&file);
        let ready = Arc::clone(&ready);
        let wrong_mode = Arc::clone(&wrong_mode);
        thread::spawn(move || {
            tee_lines(out, file, Box::new(std::io::stdout()), move |line| {
                if expect_entry && line.contains("代理启动") {
                    wrong_mode.store(true, Ordering::SeqCst);
                    return;
                }
                let marker = if expect_entry {
                    "统一入口启动"
                } else {
                    "代理启动"
                };
                if !ready.load(Ordering::SeqCst) && line.contains(marker) {
                    ready.store(true, Ordering::SeqCst);
                }
            });
        });
    }
    if let Some(err) = stderr {
        thread::spawn(move || tee_lines(err, file, Box::new(std::io::stderr()), |_| {}));
    }
    let name = name.to_string();
    let host = host.to_string();
    let log = log.to_path_buf();
    let ready = Arc::clone(&ready);
    let wrong_mode = Arc::clone(&wrong_mode);
    thread::spawn(move || loop {
        thread::sleep(Duration::from_millis(150));
        // 起错模式：旧引擎按普通模式绑了全部服务端口，先杀掉它（端口随之释放）再报错
        if wrong_mode.load(Ordering::SeqCst) {
            let mut children = children.lock().unwrap();
            if let Some(mut c) = children.remove(&name) {
                let _ = c.kill();
                let _ = c.wait();
            }
            drop(children);
            emit_proxy_event(
                "proxy-start-failed",
                &name,
                "聚合启动失败：引擎二进制不支持 --entry（疑似旧版 o2a-engine），已按普通模式把全部服务都启动；请重新构建/替换 o2a-engine 后重试",
            );
            break;
        }
        let mut children = children.lock().unwrap();
        match children.get_mut(&name) {
            // 仍是本实例：检查退出；就绪标记识别失败时端口可达也视为就绪
            // （兜底，与 toggle_service 的 port_open 判定一致）
            Some(c) if c.id() == pid => match c.try_wait() {
                Ok(None) => {
                    if !ready.load(Ordering::SeqCst) && port > 0 && crate::port_open(&host, port) {
                        ready.store(true, Ordering::SeqCst);
                    }
                }
                Ok(Some(_)) => {
                    children.remove(&name);
                    drop(children);
                    handle_child_exit(&name, &ready, &log);
                    break;
                }
                Err(_) => break,
            },
            // 已被移除（stop_service 用户停止）或被新实例替换（重启）：
            // 本实例的监视到此结束，不发事件（主动停止不误报启动失败）
            _ => break,
        }
    });
}

/// 子进程退出后的通知逻辑：
/// - 已就绪：视为运行后停止/退出（含用户停止——但用户停止会先移除管理表，
///   监视线程因 pid 不匹配提前退出，不会走到这里），通知前端刷新状态；
/// - 未就绪：启动失败，附日志尾部推送错误事件。
fn handle_child_exit(name: &str, ready: &AtomicBool, log: &std::path::Path) {
    if ready.load(Ordering::SeqCst) {
        emit_proxy_event("proxy-stopped", name, "");
        return;
    }
    // 稍等日志 tee 线程把尾部写完再读，保证错误信息完整
    thread::sleep(Duration::from_millis(200));
    let tail = read_log_tail(log, 1500);
    let msg = if tail.is_empty() {
        "代理启动后立即退出（无日志输出，请检查端口占用与 API key）".to_string()
    } else {
        format!("代理启动失败，日志：{tail}")
    };
    emit_proxy_event("proxy-start-failed", name, &msg);
}

/// 停止一个受管子进程（内部实现，不做入口守卫）。
fn stop_child(state: &AppState, name: &str) -> Result<(), String> {
    let mut children = state.children.lock().unwrap();
    if let Some(mut child) = children.remove(name) {
        let _ = child.kill();
        // 最多等 3s 让子进程退出；超时则再次强杀兜底，
        // 避免挂死的子进程让 wait() 永久占住阻塞线程池线程。
        let deadline = std::time::Instant::now() + Duration::from_millis(3000);
        loop {
            if child.try_wait().map_err(|e| e.to_string())?.is_some() {
                break;
            }
            if std::time::Instant::now() >= deadline {
                let _ = child.kill();
                let _ = child.wait();
                break;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    }
    Ok(())
}

/// 通用停机入口：聚合是构造出来的服务，永远不会出现在 `services[]` 里，
/// 而保存配置会按"被删除的服务"逐个清理——必须在这里挡住，避免误停入口。
/// 入口请走 [`stop_entry`]。
pub fn stop_service(state: &AppState, name: &str) -> Result<(), String> {
    if name == ENTRY_KEY {
        return Err("聚合入口不使用服务停机路径（请用「停止监听」）".to_string());
    }
    stop_child(state, name)
}

pub fn toggle_service(state: &AppState, name: &str) -> Result<(), String> {
    let services = config_services(state);
    let Some(svc) = find_service(&services, name) else {
        return Err(format!("未找到服务: {name}"));
    };
    let svc = svc.clone();

    // 自己管理的子进程还在运行 -> 停止
    let child_alive = {
        let mut children = state.children.lock().unwrap();
        children.get_mut(name).map(is_alive).unwrap_or(false)
    };
    if child_alive {
        return stop_service(state, name);
    }

    // 进程不在本客户端管理内，但端口被监听（可能是外部启动）-> 提示无法停止，而不是误启动
    let (host, port) = service_host_port(&svc);
    if port > 0 && crate::port_open(&host, port) {
        return Err(format!(
            "端口 {port} 已有进程监听（可能由外部启动），客户端无法停止；请手动关闭该进程后重试"
        ));
    }

    start_service(state, name)
}

/// 服务的启停 key：优先 id（稳定身份），老配置回退 comment；无身份返回 None。
fn service_start_key(svc: &serde_json::Value) -> Option<String> {
    let name = svc
        .get("id")
        .and_then(|v| v.as_str())
        .filter(|v| !v.is_empty())
        .or_else(|| svc.get("comment").and_then(|c| c.as_str()))
        .unwrap_or("")
        .to_string();
    if name.is_empty() {
        None
    } else {
        Some(name)
    }
}

pub fn start_all(state: &AppState) -> Result<(), String> {
    let services = config_services(state);
    let mut last_err = None;
    for s in &services {
        // enabled=false：停用态不参与 start_all
        if !is_service_enabled(s) {
            continue;
        }
        let Some(name) = service_start_key(s) else {
            continue;
        };
        // start_service 即返回（就绪/失败异步通知），无需并行
        if let Err(e) = start_service(state, &name) {
            last_err = Some(e);
        }
    }
    match last_err {
        Some(e) => Err(e),
        None => Ok(()),
    }
}

/// 启动 autostart=true 且 enabled 的服务（App 启动时自动拉起， 生命周期）。
pub fn start_autostart(state: &AppState) -> Result<(), String> {
    let services = config_services(state);
    let mut last_err = None;
    for s in &services {
        let auto = s
            .get("autostart")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        if !auto || !is_service_enabled(s) {
            continue;
        }
        // 入口服务由聚合自己的路径启动（children 里用 ENTRY_KEY 记账），这里必须跳过：
        // 否则会再 spawn 一个进程去抢同一个端口。
        if s.get("kind").and_then(|k| k.as_str()) == Some("entry") {
            continue;
        }
        let Some(name) = service_start_key(s) else {
            continue;
        };
        if let Err(e) = start_service(state, &name) {
            last_err = Some(e);
        }
    }
    match last_err {
        Some(e) => Err(e),
        None => Ok(()),
    }
}

pub fn stop_all(state: &AppState) -> Result<(), String> {
    let names: Vec<String> = state.children.lock().unwrap().keys().cloned().collect();
    for n in names {
        let _ = stop_child(state, &n);
    }
    Ok(())
}

/// 统一入口引擎在 children 表里的 key（区别于服务 id / comment）。
pub const ENTRY_KEY: &str = "__entry__";

/// 入口（聚合）统一按"服务形状"派生：桌面端与引擎读的是同一份字段。
///
/// 两种配置形状都认：
/// - `services[]` 里已有 `kind: "entry"`（引擎在加载期会把顶层 `entry` 块编译成这种服务，
///   用户也可以手写成服务）→ 直接用那一条；
/// - 只有顶层 `entry` 块 → 按同一字段名派生成服务对象（id 固定 `svc-entry`）。
///
/// 返回对象字段：`id` / `kind` / `comment` / `listen_address` / `listen_host` /
/// `members`（参与账号）/ `models` / `model` / `override_model` / `providers` /
/// `auth_token` / `enabled` / `autostart`（= 顶层 `listen`）。
pub fn entry_service(cfg: &serde_json::Value) -> Option<serde_json::Value> {
    let from_services = cfg
        .get("services")
        .and_then(|v| v.as_array())
        .and_then(|list| {
            list.iter()
                .find(|s| s.get("kind").and_then(|k| k.as_str()) == Some("entry"))
        });
    if let Some(svc) = from_services {
        let mut out = svc.clone();
        normalize_entry_service(&mut out, None);
        return Some(out);
    }
    let e = cfg.get("entry")?.as_object()?;
    let mut out = serde_json::json!({
        "id": o2a_config::ENTRY_SERVICE_ID,
        "kind": "entry",
        "comment": e.get("comment").and_then(|v| v.as_str()).unwrap_or("聚合"),
        "listen_address": e.get("port").cloned().unwrap_or(serde_json::json!(o2a_config::DEFAULT_ENTRY_PORT)),
        "listen_host": "127.0.0.1",
        "members": e.get("accounts").cloned().unwrap_or(serde_json::json!([])),
        "models": e.get("models").cloned().unwrap_or(serde_json::json!([])),
        "model": e.get("model").cloned().unwrap_or(serde_json::json!("")),
        "override_model": e.get("override_model").cloned().unwrap_or(serde_json::json!(false)),
        "providers": e.get("providers").cloned().unwrap_or(serde_json::json!({})),
        "auth_token": e.get("auth_token").cloned().unwrap_or(serde_json::json!("")),
        "enabled": e.get("enabled").cloned().unwrap_or(serde_json::json!(false)),
        // 顶层 `listen` 的语义 = 随应用自动监听，对应服务的 autostart
        "autostart": e.get("listen").cloned().unwrap_or(serde_json::json!(true)),
    });
    normalize_entry_service(&mut out, Some(e));
    Some(out)
}

/// 统一入口服务对象的字段兜底（缺 id/comment/端口时给默认值，端口非法时回退缺省）。
fn normalize_entry_service(
    svc: &mut serde_json::Value,
    entry_block: Option<&serde_json::Map<String, serde_json::Value>>,
) {
    let Some(obj) = svc.as_object_mut() else {
        return;
    };
    let id = obj
        .get("id")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| o2a_config::ENTRY_SERVICE_ID.to_string());
    obj.insert("id".into(), serde_json::json!(id));
    obj.insert("kind".into(), serde_json::json!("entry"));
    if !obj
        .get("comment")
        .and_then(|v| v.as_str())
        .map(|s| !s.trim().is_empty())
        .unwrap_or(false)
    {
        obj.insert("comment".into(), serde_json::json!("聚合"));
    }
    let port_ok = obj
        .get("listen_address")
        .and_then(|p| p.as_u64())
        .map(|p| p > 0 && p <= 65535)
        .unwrap_or(false);
    if !port_ok {
        // 旧写法可能把端口放在顶层 entry.port（这里已由派生逻辑带入），非法就回退缺省
        let fallback = entry_block
            .and_then(|e| e.get("port"))
            .and_then(|p| p.as_u64())
            .filter(|p| *p > 0 && *p <= 65535)
            .unwrap_or(o2a_config::DEFAULT_ENTRY_PORT as u64);
        obj.insert("listen_address".into(), serde_json::json!(fallback));
    }
    if obj.get("members").is_none() {
        obj.insert("members".into(), serde_json::json!([]));
    }
}

/// 把配置规范化成"聚合就是 `services[]` 里的一条服务"这一种形状。
///
/// 顶层 `entry` 块是历史写法（引擎加载期会把它编译成入口服务），这里在**保存前**把它
/// 折算进 `services[]` 并删掉块本身 —— 磁盘上只留一种形状，读取端、校验、服务列表都
/// 不再需要"两套写法"。两种形状同时存在时以块的字段为准（它是用户在聚合页编辑的那份），
/// 但保留服务上的 id / 显示名与其它字段。返回是否发生了改写。
pub fn canonicalize_entry_shape(cfg: &mut serde_json::Value) -> bool {
    let Some(root) = cfg.as_object_mut() else {
        return false;
    };
    let block = root
        .get("entry")
        .and_then(|v| v.as_object())
        .cloned()
        .unwrap_or_default();
    // services[] 里已有的入口服务（按 kind 找；没有 kind 但 id/名字等于入口身份的也算）
    let entry_id_pref = block
        .get("id")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(o2a_config::ENTRY_SERVICE_ID)
        .to_string();
    let entry_name_pref = block
        .get("comment")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("聚合")
        .to_string();
    let mut services: Vec<serde_json::Value> = root
        .get("services")
        .and_then(|v| v.as_array())
        .cloned()
        .unwrap_or_default();
    let existing = services.iter().position(|s| {
        s.get("kind").and_then(|k| k.as_str()) == Some("entry")
            || s.get("id").and_then(|v| v.as_str()) == Some(entry_id_pref.as_str())
    });
    let block_present = root.contains_key("entry");
    if !block_present && existing.is_none() {
        return false; // 没有聚合配置，别凭空造一条
    }

    // 由块派生/合并出入口服务对象
    let mut svc = match existing {
        Some(i) => services[i].clone(),
        None => serde_json::json!({
            "id": entry_id_pref,
            "kind": "entry",
            "comment": entry_name_pref,
            "listen_host": "127.0.0.1",
        }),
    };
    {
        let Some(obj) = svc.as_object_mut() else {
            return false;
        };
        obj.insert("kind".into(), serde_json::json!("entry"));
        if !obj
            .get("id")
            .and_then(|v| v.as_str())
            .map(|s| !s.trim().is_empty())
            .unwrap_or(false)
        {
            obj.insert("id".into(), serde_json::json!(entry_id_pref));
        }
        if !obj
            .get("comment")
            .and_then(|v| v.as_str())
            .map(|s| !s.trim().is_empty())
            .unwrap_or(false)
        {
            obj.insert("comment".into(), serde_json::json!(entry_name_pref));
        }
        // 块存在时，块里的字段是用户在聚合页编辑的那份 → 覆盖到服务上
        let map = |k: &str, from: &serde_json::Map<String, serde_json::Value>| from.get(k).cloned();
        if block_present {
            if let Some(v) = map("enabled", &block) {
                obj.insert("enabled".into(), v);
            }
            if let Some(v) = map("listen", &block) {
                // 配置页的 listen ↔ 服务的 autostart
                obj.insert("autostart".into(), v);
            }
            if let Some(v) = map("port", &block) {
                obj.insert("listen_address".into(), v);
            }
            if let Some(v) = map("auth_token", &block) {
                obj.insert("auth_token".into(), v);
            }
            if let Some(v) = map("accounts", &block) {
                obj.insert("members".into(), v);
            }
            if let Some(v) = map("models", &block) {
                obj.insert("models".into(), v);
            }
            if let Some(v) = map("model", &block) {
                obj.insert("model".into(), v);
            }
            if let Some(v) = map("override_model", &block) {
                obj.insert("override_model".into(), v);
            }
            if let Some(v) = map("providers", &block) {
                obj.insert("providers".into(), v);
            }
        }
        if obj.get("listen_host").is_none() {
            obj.insert("listen_host".into(), serde_json::json!("127.0.0.1"));
        }
        if obj.get("members").is_none() {
            obj.insert("members".into(), serde_json::json!([]));
        }
        if obj.get("models").is_none() {
            obj.insert("models".into(), serde_json::json!([]));
        }
        if obj.get("providers").is_none() {
            obj.insert("providers".into(), serde_json::json!({}));
        }
        if obj.get("override_model").is_none() {
            obj.insert("override_model".into(), serde_json::json!(false));
        }
    }
    normalize_entry_service(&mut svc, if block_present { Some(&block) } else { None });
    match existing {
        Some(i) => services[i] = svc,
        None => services.push(svc),
    }
    root.insert("services".into(), serde_json::Value::Array(services));
    root.remove("entry");
    true
}

/// 入口监听端口（缺省 11010）：来自派生出的入口服务，非法值回退缺省。
pub fn entry_port(state: &AppState) -> u16 {
    crate::read_config_value(state)
        .ok()
        .and_then(|c| entry_service(&c))
        .and_then(|s| s.get("listen_address").and_then(|p| p.as_u64()))
        .and_then(|p| u16::try_from(p).ok())
        .filter(|p| *p > 0)
        .unwrap_or(o2a_config::DEFAULT_ENTRY_PORT)
}

/// 入口是否启用（`enabled`）。
pub fn entry_enabled(state: &AppState) -> bool {
    entry_field_bool(state, "enabled", false)
}

/// 是否随应用自动监听端口：服务形状里的 `autostart`（旧写法为顶层 `entry.listen`）。
/// false = 聚合仍作为一条服务存在（选择/路由表/重名指定都有效），只是不自动占端口。
pub fn entry_listen(state: &AppState) -> bool {
    entry_field_bool(state, "autostart", true)
}

fn entry_field_bool(state: &AppState, key: &str, default: bool) -> bool {
    crate::read_config_value(state)
        .ok()
        .and_then(|c| entry_service(&c))
        .and_then(|s| s.get(key).and_then(|v| v.as_bool()))
        .unwrap_or(default)
}

/// 聚合页勾选的参与账号（派生对象的 `members`，值为账号 id 或显示名）；空 = 未做限制。
pub fn entry_selected_accounts(cfg: &serde_json::Value) -> Vec<String> {
    entry_service(cfg)
        .and_then(|s| s.get("members").cloned())
        .and_then(|v| v.as_array().cloned())
        .map(|list| {
            list.iter()
                .filter_map(|a| a.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default()
}

/// 账号是否参与聚合：未勾选任何账号 = 全部参与；否则按 id 或显示名匹配
/// （与引擎 pick_by_accounts 同一口径）。
pub fn account_in_entry(selected: &[String], id: &str, name: &str) -> bool {
    selected.is_empty() || selected.iter().any(|k| k == id || k == name)
}

/// 统一入口引擎是否存活（本桌面端管理的子进程）。
pub fn entry_running(state: &AppState) -> bool {
    let mut children = state.children.lock().unwrap();
    children.get_mut(ENTRY_KEY).map(is_alive).unwrap_or(false)
}

/// 入口当前可达端口候选：优先最近一次探到的真实端口（配置改端口后入口可能
/// 还没换绑），其次配置端口；两者相同只留一个。
pub fn entry_port_candidates(state: &AppState) -> Vec<u16> {
    let mut out: Vec<u16> = Vec::new();
    if let Some(p) = *state.entry_port_seen.lock().unwrap() {
        if p > 0 {
            out.push(p);
        }
    }
    let configured = entry_port(state);
    if configured > 0 && !out.contains(&configured) {
        out.push(configured);
    }
    out
}

/// 记下入口真实端口（探活/reload 成功后调用）。
pub fn remember_entry_port(state: &AppState, port: u16) {
    if port == 0 {
        return;
    }
    *state.entry_port_seen.lock().unwrap() = Some(port);
}

/// 入口服务的 id：`services[]` 里 `kind=entry` 的那条优先（用户可自定义），
/// 否则用顶层 `entry` 块编译出的固定 id（引擎加载期合成）。
pub fn entry_service_id(state: &AppState) -> String {
    if let Ok(cfg) = crate::read_config_value(state) {
        if let Some(id) = cfg
            .get("services")
            .and_then(|v| v.as_array())
            .and_then(|list| {
                list.iter()
                    .find(|s| s.get("kind").and_then(|k| k.as_str()) == Some("entry"))
                    .and_then(|s| s.get("id"))
                    .and_then(|v| v.as_str())
            })
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            return id.to_string();
        }
    }
    o2a_config::ENTRY_SERVICE_ID.to_string()
}

/// 入口进程的命令行参数：与服务完全同一条 `--service <id>` 路径
/// （装载/启动/状态/热重载都由引擎按服务种类分派），不再使用 `--entry` 专用开关。
///
/// 参与账号由配置的 `entry.accounts`（编译为服务的 members）决定；
/// 这里不传 `--entry-accounts`，避免把"全部账号参与"固化成启动那一刻的快照。
fn entry_command_args(
    entry_id: &str,
    config: &std::path::Path,
    auth: &std::path::Path,
) -> Vec<String> {
    vec![
        "--service".to_string(),
        entry_id.to_string(),
        "--config".to_string(),
        config.display().to_string(),
        "--auth".to_string(),
        auth.display().to_string(),
        "--parent".to_string(),
        std::process::id().to_string(),
    ]
}

/// 启动统一入口引擎：作为一条 `kind=entry` 的服务，参数与普通服务一致。
/// 端口/凭证/参与账号/白名单由 config.json 的入口配置决定，引擎自读。
pub fn start_entry(state: &AppState) -> Result<(), String> {
    // 与 start_service 同一把锁：入口同样是"查运行态 → 探端口 → spawn → 登记"，
    // 并发调用会重复拉起（先起的那个没人管，端口一直占着）
    let _starting = state.start_lock.lock().unwrap_or_else(|e| e.into_inner());
    if entry_running(state) {
        return Ok(());
    }
    if !entry_enabled(state) {
        return Err("聚合未启用：请先在「聚合」页勾选启用并保存".to_string());
    }
    let port = entry_port(state);
    if port > 0 && crate::port_open("127.0.0.1", port) {
        return Err(format!(
            "端口 {port} 已有进程监听（可能是外部启动的入口或其它程序），请先处理后再启动"
        ));
    }
    let Some(bin) = &state.engine_binary else {
        return Err("未找到 o2a-engine 引擎二进制（O2A_ENGINE / 项目根 / 程序同目录）".to_string());
    };
    let config_path = crate::config_path(state);
    let auth_path = crate::auth_path(state);
    let has_stats_dir = crate::read_config_value(state)
        .ok()
        .and_then(|c| {
            c.get("cache_stats_dir")
                .and_then(|v| v.as_str())
                .map(|s| !s.trim().is_empty())
        })
        .unwrap_or(false);
    let (file, log) = open_service_log(state, "__entry__")?;
    let mut cmd = Command::new(bin);
    for a in entry_command_args(&entry_service_id(state), &config_path, &auth_path) {
        cmd.arg(a);
    }
    let pricing = crate::pricing_path(state);
    let plans = crate::plans_path(state);
    if pricing.is_file() {
        cmd.env("O2A_PRICING", &pricing);
    }
    if plans.is_file() {
        cmd.env("O2A_PLANS", &plans);
    }
    cmd.current_dir(crate::base_dir(state))
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(target_os = "windows")]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x08000000);
    }
    if !has_stats_dir {
        cmd.env("CACHE_STATS_DIR", crate::default_stats_dir(state));
    }
    cmd.env("O2A_CONFIG", &config_path);
    cmd.env("O2A_AUTH", &auth_path);
    let mut child = cmd.spawn().map_err(|e| format!("启动失败: {e}"))?;
    let pid = child.id();
    let stdout = child
        .stdout
        .take()
        .map(|r| Box::new(r) as Box<dyn Read + Send>);
    let stderr = child
        .stderr
        .take()
        .map(|r| Box::new(r) as Box<dyn Read + Send>);
    state
        .children
        .lock()
        .unwrap()
        .insert(ENTRY_KEY.to_string(), child);
    spawn_monitor(
        Arc::clone(&state.children),
        MonitorSpec {
            key: ENTRY_KEY,
            pid,
            file,
            log: &log,
            stdout,
            stderr,
            host: "127.0.0.1",
            port,
            expect_entry: true,
        },
    );
    Ok(())
}

/// 停止统一入口引擎（唯一被允许以入口 key 停机的路径）。
pub fn stop_entry(state: &AppState) -> Result<(), String> {
    stop_child(state, ENTRY_KEY)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    /// 测试用事件记录器：所有 emit_proxy_event 事件追加到全局缓冲，
    /// 供 wait_event 轮询断言（cargo test 并行运行共用同一进程，OnceLock 只注册一次）。
    static RECORDED: Mutex<Vec<(String, String, String)>> = Mutex::new(Vec::new());

    fn ensure_recorder() {
        static ONCE: std::sync::Once = std::sync::Once::new();
        ONCE.call_once(|| {
            set_event_callback(Box::new(|kind, name, message| {
                RECORDED.lock().unwrap().push((
                    kind.to_string(),
                    name.to_string(),
                    message.to_string(),
                ));
            }));
        });
    }

    /// 轮询等待某服务的指定事件，返回 message；超时返回 None。
    fn wait_event(kind: &str, name: &str, timeout: Duration) -> Option<String> {
        let deadline = std::time::Instant::now() + timeout;
        loop {
            if let Some((_, _, m)) = RECORDED
                .lock()
                .unwrap()
                .iter()
                .rev()
                .find(|(k, n, _)| k == kind && n == name)
            {
                return Some(m.clone());
            }
            if std::time::Instant::now() >= deadline {
                return None;
            }
            thread::sleep(Duration::from_millis(100));
        }
    }

    #[test]
    fn settings_override_resolves_config_and_auth() {
        // 环境变量优先级高于设置：测试环境若设置了 O2A_CONFIG / O2A_ROOT 则跳过（不保证设置生效）
        if std::env::var_os("O2A_CONFIG").is_some() || std::env::var_os("O2A_ROOT").is_some() {
            return;
        }
        let root = std::env::temp_dir().join(format!("o2a_settings_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let settings = root.join("settings.json");
        let state = AppState {
            root: root.clone(),
            engine_binary: None,
            settings_file: settings.clone(),
            persistent_config: false,
            children: Arc::new(Mutex::new(std::collections::HashMap::new())),
            shared_float: Mutex::new(String::new()),
            entry_port_seen: Mutex::new(None),
            start_lock: Mutex::new(()),
        };

        // 1) 无设置：默认项目根，auth 跟随
        assert_eq!(crate::config_path(&state), root.join("config.json"));
        assert_eq!(crate::auth_path(&state), root.join("auth.json"));

        // 2) 设置指向目录（已存在）：取目录下 config.json，auth 跟随同目录
        let cfg_dir = root.join("cfg");
        std::fs::create_dir_all(&cfg_dir).unwrap();
        std::fs::write(
            &settings,
            serde_json::to_string(&serde_json::json!({"config": cfg_dir})).unwrap(),
        )
        .unwrap();
        assert_eq!(crate::config_path(&state), cfg_dir.join("config.json"));
        assert_eq!(crate::auth_path(&state), cfg_dir.join("auth.json"));

        // 3) 设置指向具体文件：config 用该文件，auth 跟随其父目录
        let cfg_file = root.join("conf").join("my-config.json");
        std::fs::create_dir_all(cfg_file.parent().unwrap()).unwrap();
        std::fs::write(
            &settings,
            serde_json::to_string(&serde_json::json!({"config": cfg_file})).unwrap(),
        )
        .unwrap();
        assert_eq!(crate::config_path(&state), cfg_file);
        assert_eq!(
            crate::auth_path(&state),
            root.join("conf").join("auth.json")
        );

        // 4) 尾部分隔符视为目录
        assert_eq!(
            crate::to_file_if_dir(&cfg_dir.join(""), "config.json"),
            cfg_dir.join("config.json")
        );

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn unified_location_derives_all_paths() {
        // 环境变量优先级更高：设置了位置类环境变量则跳过（不保证 UI 设置生效）
        if [
            "O2A_ROOT",
            "O2A_CONFIG",
            "O2A_AUTH",
            "O2A_PRICING",
            "O2A_PLANS",
            "CACHE_STATS_DIR",
        ]
        .iter()
        .any(|k| std::env::var_os(k).is_some())
        {
            return;
        }
        let root = std::env::temp_dir().join(format!("o2a_unified_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let settings = root.join("settings.json");
        let state = AppState {
            root: root.clone(),
            engine_binary: None,
            settings_file: settings.clone(),
            persistent_config: false,
            children: Arc::new(Mutex::new(std::collections::HashMap::new())),
            shared_float: Mutex::new(String::new()),
            entry_port_seen: Mutex::new(None),
            start_lock: Mutex::new(()),
        };

        // 1) 未设置统一位置：六类路径全部落在引擎根
        assert_eq!(crate::base_dir(&state), root);
        assert_eq!(crate::config_path(&state), root.join("config.json"));
        assert_eq!(crate::auth_path(&state), root.join("auth.json"));
        assert_eq!(crate::pricing_path(&state), root.join("pricing.json"));
        assert_eq!(crate::plans_path(&state), root.join("plans.json"));
        assert_eq!(crate::logs_dir(&state), root.join("logs"));
        assert_eq!(
            crate::default_stats_dir(&state),
            root.join("data").join("cache_stats")
        );

        // 2) 设置统一位置（目录）：六类路径全部跟随，一处设置即全部统一
        let base = root.join("shared-data");
        std::fs::create_dir_all(&base).unwrap();
        std::fs::write(
            &settings,
            serde_json::to_string(&serde_json::json!({"root": base})).unwrap(),
        )
        .unwrap();
        assert_eq!(crate::base_dir(&state), base);
        assert_eq!(crate::config_path(&state), base.join("config.json"));
        assert_eq!(crate::auth_path(&state), base.join("auth.json"));
        assert_eq!(crate::pricing_path(&state), base.join("pricing.json"));
        assert_eq!(crate::plans_path(&state), base.join("plans.json"));
        assert_eq!(crate::logs_dir(&state), base.join("logs"));
        assert_eq!(
            crate::stats_dir(&state),
            base.join("data").join("cache_stats")
        );

        // 3) 统一位置目录失效（被删除）后不再生效，回落引擎根
        std::fs::remove_dir_all(&base).unwrap();
        assert_eq!(crate::base_dir(&state), root);

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn start_service_failure_notified_via_event() {
        // start_service 即返回成功；启动失败由监视线程推 proxy-start-failed 事件。
        // 引擎二进制 + 缺 API Key 配置：select_services 过滤后无可用服务 → 启动即退出
        // （确定性失败，避免 Windows 端口复用语义差异）
        let root = std::env::temp_dir().join(format!("o2a_proxy_svc_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();

        ensure_engine_binary(&root);
        ensure_recorder();

        let cfg = serde_json::json!({
            "cache_stats_enabled": false,
            "services": [{
                "comment": "svc-fail-exit",
                "mode": "claude",
                "model": "m",
                "listen_address": 18999,
                "openai_base_url": "http://127.0.0.1:1/v1",
                "openai_api_key": ""
            }]
        });
        std::fs::write(
            root.join("config.json"),
            serde_json::to_string(&cfg).unwrap(),
        )
        .unwrap();

        let state = AppState {
            root: root.clone(),
            engine_binary: Some(root.join("o2a-engine")),
            settings_file: root.join("settings.json"),
            persistent_config: false,
            children: Arc::new(Mutex::new(std::collections::HashMap::new())),
            shared_float: Mutex::new(String::new()),
            entry_port_seen: Mutex::new(None),
            start_lock: Mutex::new(()),
        };
        let res = start_service(&state, "svc-fail-exit");
        assert!(
            res.is_ok(),
            "start_service 应即返回成功，失败走异步事件；实际: {res:?}"
        );

        // 等待失败事件（引擎缺 key 立即退出 → 监视线程轮询到退出后推送）
        let msg = wait_event(
            "proxy-start-failed",
            "svc-fail-exit",
            Duration::from_secs(15),
        )
        .unwrap_or_else(|| panic!("未收到启动失败事件"));
        assert!(
            msg.contains("启动失败") || msg.contains("立即退出"),
            "失败信息应包含原因，实际: {msg}"
        );
        assert!(
            state.children.lock().unwrap().is_empty(),
            "失败后子进程应从管理表移除"
        );

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn start_service_ready_then_self_exit_notifies() {
        // 成功路径：引擎带有效 key 正常绑定端口（stdout 打印就绪标记）→
        // start_service 即返回且子进程存活；外部杀掉进程（模拟自行退出）→
        // 监视线程推 proxy-stopped 事件并从管理表移除。
        let root =
            std::env::temp_dir().join(format!("o2a_proxy_ready_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();

        ensure_engine_binary(&root);
        ensure_recorder();

        let cfg = serde_json::json!({
            "cache_stats_enabled": false,
            "services": [{
                "comment": "svc-ready-exit",
                "mode": "claude",
                "model": "m",
                "listen_address": 18998,
                "openai_base_url": "http://127.0.0.1:1/v1",
                "openai_api_key": "sk-test"
            }]
        });
        std::fs::write(
            root.join("config.json"),
            serde_json::to_string(&cfg).unwrap(),
        )
        .unwrap();

        let state = AppState {
            root: root.clone(),
            engine_binary: Some(root.join("o2a-engine")),
            settings_file: root.join("settings.json"),
            persistent_config: false,
            children: Arc::new(Mutex::new(std::collections::HashMap::new())),
            shared_float: Mutex::new(String::new()),
            entry_port_seen: Mutex::new(None),
            start_lock: Mutex::new(()),
        };
        let res = start_service(&state, "svc-ready-exit");
        assert!(res.is_ok(), "start_service 应即返回成功；实际: {res:?}");
        assert!(
            state
                .children
                .lock()
                .unwrap()
                .contains_key("svc-ready-exit"),
            "即返回后子进程应已登记"
        );

        // 等引擎绑定端口（就绪）
        let deadline = std::time::Instant::now() + Duration::from_secs(15);
        let mut bound = false;
        while std::time::Instant::now() < deadline {
            if crate::port_open("127.0.0.1", 18998) {
                bound = true;
                break;
            }
            thread::sleep(Duration::from_millis(100));
        }
        assert!(bound, "引擎应在 15s 内绑定端口 18998");

        // 外部杀掉引擎（非 stop_service 路径，模拟自行退出/崩溃）
        let pid = state
            .children
            .lock()
            .unwrap()
            .get("svc-ready-exit")
            .map(|c| c.id())
            .expect("子进程应在管理表中");
        let mut kill = Command::new(if cfg!(windows) { "taskkill" } else { "kill" });
        if cfg!(windows) {
            kill.arg("/F").arg("/PID").arg(pid.to_string());
        } else {
            kill.arg("-9").arg(pid.to_string());
        }
        let _ = kill.output();

        // 监视线程应推 proxy-stopped 事件并移除管理表项
        assert!(
            wait_event("proxy-stopped", "svc-ready-exit", Duration::from_secs(15)).is_some(),
            "未收到 proxy-stopped 事件"
        );
        assert!(
            state.children.lock().unwrap().is_empty(),
            "退出后子进程应从管理表移除"
        );

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn toggle_stops_running_child() {
        let root =
            std::env::temp_dir().join(format!("o2a_proxy_toggle_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let cfg = serde_json::json!({
            "cache_stats_enabled": false,
            "services": [{
                "comment": "svc1",
                "mode": "claude",
                "model": "m",
                "listen_address": 18999,
                "openai_base_url": "http://127.0.0.1:1/v1",
                "openai_api_key": "sk-test"
            }]
        });
        std::fs::write(
            root.join("config.json"),
            serde_json::to_string(&cfg).unwrap(),
        )
        .unwrap();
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
        // 模拟一个运行中的子进程（跨平台 sleep 进程）
        let mut cmd = if cfg!(windows) {
            let mut c = Command::new("ping");
            c.args(["-n", "30", "127.0.0.1"]);
            c
        } else {
            let mut c = Command::new("sleep");
            c.arg("30");
            c
        };
        let child = cmd.spawn().unwrap();
        state
            .children
            .lock()
            .unwrap()
            .insert("svc1".to_string(), child);

        let res = toggle_service(&state, "svc1");
        assert!(res.is_ok(), "停止运行中的子进程应成功，实际: {res:?}");
        assert!(
            state.children.lock().unwrap().is_empty(),
            "停止后子进程应从管理表移除"
        );

        let _ = std::fs::remove_dir_all(&root);
    }

    /// 入口进程走与服务一致的 `--service <id>` 参数，且不再传参与账号列表
    /// 测试用 AppState 与空闲端口（proxy.rs 的用例此前各自内联，这里抽出复用）。
    fn app_state_at(root: &std::path::Path) -> AppState {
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

    /// 并发启动只会 spawn 一次：否则后登记的句柄覆盖先登记的，先那个变成失管进程
    /// （面板停不掉、端口不释放）。用假引擎脚本记录"被启动过几次"来断言。
    #[test]
    fn concurrent_starts_spawn_only_once() {
        let root = std::env::temp_dir().join(format!("o2a-start-race-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        // 假引擎：每次被启动就往 hits 里追加一行，然后睡一会儿（模拟引擎进程在跑）
        let hits = root.join("hits.txt");
        let fake = root.join("fake-engine.sh");
        std::fs::write(
            &fake,
            format!(
                "#!/bin/sh\necho run >> '{}'\nsleep 3\n",
                hits.to_string_lossy()
            ),
        )
        .unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mut perm = std::fs::metadata(&fake).unwrap().permissions();
            perm.set_mode(0o755);
            std::fs::set_permissions(&fake, perm).unwrap();
        }
        let port = free_test_port();
        std::fs::write(
            root.join("config.json"),
            serde_json::json!({
                "services": [{"id": "svc-1", "comment": "并发服务", "account": "acc-1",
                              "listen_address": port, "model": "m1", "enabled": true}]
            })
            .to_string(),
        )
        .unwrap();
        let mut state = app_state_at(&root);
        state.engine_binary = Some(fake);
        let state = Arc::new(state);

        // 四个线程同时启动同一个服务
        let mut handles = Vec::new();
        for _ in 0..4 {
            let st = Arc::clone(&state);
            handles.push(std::thread::spawn(move || start_service(&st, "svc-1")));
        }
        for h in handles {
            let _ = h.join();
        }
        // 只应被启动一次（spawn 立即返回，子进程写文件是异步的，先给它一点时间）
        let count_runs = || {
            std::fs::read_to_string(&hits)
                .unwrap_or_default()
                .lines()
                .filter(|l| !l.trim().is_empty())
                .count()
        };
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while count_runs() == 0 && std::time::Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        // 再等一小会儿，确认没有"迟到的第二个进程"补上一行
        std::thread::sleep(std::time::Duration::from_millis(400));
        let runs = count_runs();
        assert_eq!(runs, 1, "并发启动只允许 spawn 一次，实际 {runs} 次");
        // 且登记表里确实有这个服务的句柄（可被停止）
        assert!(state.children.lock().unwrap().contains_key("svc-1"));
        let _ = stop_service(&state, "svc-1");
        let _ = std::fs::remove_dir_all(&root);
    }

    /// 日志轮转：超过上限才轮转，只保留一代，且不动没超限的文件。
    #[test]
    fn log_rotation_keeps_one_generation() {
        let root = std::env::temp_dir().join(format!("o2a-logrot-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let log = root.join("proxy_svc.log");
        // 1) 文件不存在：不轮转
        assert!(!rotate_log_if_needed(&log, 100));
        // 2) 未超上限：不动
        std::fs::write(&log, vec![b'a'; 50]).unwrap();
        assert!(!rotate_log_if_needed(&log, 100));
        assert_eq!(std::fs::metadata(&log).unwrap().len(), 50);
        // 3) 超上限：改名为 .1，原路径空出来（下次启动会新建空文件继续追加）
        std::fs::write(&log, vec![b'b'; 200]).unwrap();
        assert!(rotate_log_if_needed(&log, 100));
        assert!(!log.exists(), "原文件应已被改名");
        let rotated = root.join("proxy_svc.log.1");
        assert_eq!(std::fs::metadata(&rotated).unwrap().len(), 200);
        // 4) 再轮转一代：旧的 .1 被覆盖（只留一代）
        std::fs::write(&log, vec![b'c'; 300]).unwrap();
        assert!(rotate_log_if_needed(&log, 100));
        let body = std::fs::read(&rotated).unwrap();
        assert_eq!(body.len(), 300);
        assert!(body.iter().all(|b| *b == b'c'), "应只剩最新一代");
        let _ = std::fs::remove_dir_all(&root);
    }

    /// （参与账号由配置决定，留空 = 全部账号，动态生效）。
    #[test]
    fn entry_args_follow_service_path() {
        let cfg = std::path::Path::new("/tmp/c/config.json");
        let auth = std::path::Path::new("/tmp/c/auth.json");
        let args = entry_command_args(o2a_config::ENTRY_SERVICE_ID, cfg, auth);
        assert_eq!(args[0], "--service");
        assert_eq!(args[1], o2a_config::ENTRY_SERVICE_ID);
        assert!(!args.iter().any(|a| a == "--entry"), "不再使用入口专用开关");
        assert!(
            !args.iter().any(|a| a == "--entry-accounts"),
            "不再下发参与账号快照"
        );
        assert!(args.iter().any(|a| a == "--config"));
        assert!(args.iter().any(|a| a == "--parent"));
    }

    /// 保存配置会按"被删除的服务"逐个停机：通用停机路径必须拒绝入口 key，
    /// 入口只能经 stop_entry 停止。
    #[cfg(unix)]
    #[test]
    fn stop_service_refuses_entry_key() {
        let root = std::env::temp_dir().join(format!("o2a-stop-guard-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&root);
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
        let mut cmd = std::process::Command::new("sleep");
        cmd.arg("30");
        let child = cmd.spawn().unwrap();
        state
            .children
            .lock()
            .unwrap()
            .insert(ENTRY_KEY.to_string(), child);
        assert!(entry_running(&state));

        let refused = stop_service(&state, ENTRY_KEY);
        assert!(refused.is_err(), "通用停机必须拒绝入口");
        assert!(entry_running(&state), "入口不应被通用路径停掉");

        stop_entry(&state).unwrap();
        assert!(!entry_running(&state), "stop_entry 是允许的停机路径");
        let _ = std::fs::remove_dir_all(&root);
    }

    /// 入口服务 id：services[] 里显式声明的入口优先，否则用固定 id。
    #[test]
    fn entry_service_id_prefers_explicit_entry_service() {
        let root = std::env::temp_dir().join(format!("o2a-entry-id-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&root);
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
        // 默认：由顶层 entry 块编译出的固定 id
        std::fs::write(
            root.join("config.json"),
            serde_json::json!({"entry": {"enabled": true}, "services": []}).to_string(),
        )
        .unwrap();
        assert_eq!(entry_service_id(&state), o2a_config::ENTRY_SERVICE_ID);

        // 显式声明 kind=entry 服务 → 用它的 id
        std::fs::write(
            root.join("config.json"),
            serde_json::json!({
                "services": [
                    {"id": "svc-1", "comment": "s1", "account": "a", "listen_address": 1, "model": "m"},
                    {"id": "svc-entry-x", "kind": "entry", "comment": "聚合", "listen_address": 2},
                ]
            })
            .to_string(),
        )
        .unwrap();
        assert_eq!(entry_service_id(&state), "svc-entry-x");
        let _ = std::fs::remove_dir_all(&root);
    }

    /// 入口端口候选：先记住的真实端口，再配置端口，相同则只留一个。
    #[test]
    fn entry_port_candidates_prefer_remembered_port() {
        let root = std::env::temp_dir().join(format!("o2a-entry-port-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&root);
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
        std::fs::write(
            root.join("config.json"),
            serde_json::json!({"entry": {"enabled": true, "port": 19110}}).to_string(),
        )
        .unwrap();
        assert_eq!(
            entry_port_candidates(&state),
            vec![19110],
            "未探到过 → 用配置端口"
        );

        remember_entry_port(&state, 19120);
        assert_eq!(
            entry_port_candidates(&state),
            vec![19120, 19110],
            "记住的真实端口优先（配置改端口后入口可能还没换绑）"
        );

        remember_entry_port(&state, 19110);
        assert_eq!(
            entry_port_candidates(&state),
            vec![19110],
            "与配置相同只留一个"
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    /// 入口按"服务形状"派生：顶层 entry 块 → 服务字段；services[] 里显式声明的入口优先。
    #[test]
    fn entry_service_derives_and_prefers_explicit_service() {
        // 1) 只有 entry 块：字段按服务形状派生
        let cfg = serde_json::json!({
            "entry": {
                "enabled": true,
                "listen": false,
                "port": 19150,
                "accounts": ["acc-1", " acc-2 ", ""],
                "models": ["m1"],
                "model": "m1",
                "providers": {"m1": "acc-1"},
            }
        });
        let svc = entry_service(&cfg).expect("entry 块应派生出服务形状");
        assert_eq!(svc["id"], o2a_config::ENTRY_SERVICE_ID);
        assert_eq!(svc["kind"], "entry");
        assert_eq!(svc["comment"], "聚合");
        assert_eq!(svc["listen_address"], 19150);
        assert_eq!(svc["enabled"], true);
        assert_eq!(svc["autostart"], false, "listen=false 对应 autostart=false");
        assert_eq!(svc["members"].as_array().unwrap().len(), 3);
        assert_eq!(svc["models"][0], "m1");
        assert_eq!(svc["providers"]["m1"], "acc-1");

        // 2) services[] 里显式声明入口 → 用它，不被 entry 块覆盖
        let cfg = serde_json::json!({
            "entry": {"enabled": true, "port": 19150},
            "services": [
                {"id": "svc-1", "comment": "普通", "account": "a", "listen_address": 19151, "model": "m"},
                {"id": "svc-entry-x", "kind": "entry", "comment": "聚合2", "listen_address": 19160,
                 "members": ["acc-9"]},
            ],
        });
        let svc = entry_service(&cfg).unwrap();
        assert_eq!(svc["id"], "svc-entry-x");
        assert_eq!(svc["comment"], "聚合2");
        assert_eq!(svc["listen_address"], 19160);
        assert_eq!(svc["members"][0], "acc-9");
        // 缺 comment / 缺 members 时补默认，不 panic
        let cfg = serde_json::json!({"services": [{"id": "e1", "kind": "entry"}]});
        let svc = entry_service(&cfg).unwrap();
        assert_eq!(svc["comment"], "聚合");
        assert_eq!(svc["members"].as_array().unwrap().len(), 0);
        assert_eq!(svc["listen_address"], o2a_config::DEFAULT_ENTRY_PORT);

        // 3) 没有入口配置 → None（不影响老配置）
        assert!(entry_service(&serde_json::json!({"services": []})).is_none());

        // 4) 非法端口 → 回退缺省
        let cfg = serde_json::json!({"entry": {"port": 70000}});
        assert_eq!(
            entry_service(&cfg).unwrap()["listen_address"],
            o2a_config::DEFAULT_ENTRY_PORT
        );
    }

    /// 入口各项读取统一走派生形状：两种配置形状给出同样的结果。
    #[test]
    fn entry_helpers_follow_service_shape() {
        let root = std::env::temp_dir().join(format!("o2a-entry-shape-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&root);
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
        let write =
            |v: serde_json::Value| std::fs::write(root.join("config.json"), v.to_string()).unwrap();

        // 旧写法：顶层 entry 块
        write(
            serde_json::json!({"entry": {"enabled": true, "listen": false, "port": 19170,
                                           "accounts": ["acc-1"]}}),
        );
        assert_eq!(entry_port(&state), 19170);
        assert!(entry_enabled(&state));
        assert!(!entry_listen(&state), "listen=false → 不随应用自动监听");
        assert_eq!(
            entry_selected_accounts(
                &serde_json::from_str::<serde_json::Value>(
                    &std::fs::read_to_string(root.join("config.json")).unwrap()
                )
                .unwrap()
            ),
            vec!["acc-1".to_string()]
        );

        // 新写法：services[] 里的 kind=entry
        write(
            serde_json::json!({"entry": {"enabled": false, "port": 19170},
                                 "services": [{"id": "svc-e", "kind": "entry",
                                               "listen_address": 19180, "enabled": true,
                                               "autostart": true, "members": ["acc-2"]}]}),
        );
        assert_eq!(entry_port(&state), 19180, "显式入口服务优先");
        assert!(entry_enabled(&state));
        assert!(entry_listen(&state));
        let cfg: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(root.join("config.json")).unwrap())
                .unwrap();
        assert_eq!(entry_selected_accounts(&cfg), vec!["acc-2".to_string()]);
        let _ = std::fs::remove_dir_all(&root);
    }

    /// 保存时把顶层 entry 块折成 services[] 里的入口服务，并删掉块本身。
    #[test]
    fn canonicalize_entry_shape_folds_block_into_service() {
        // 1) 只有 entry 块 → 造出入口服务并删块
        let mut cfg = serde_json::json!({
            "entry": {"enabled": true, "listen": false, "port": 19190,
                      "auth_token": "tk", "accounts": ["acc-1"], "models": ["m1"],
                      "model": "m1", "override_model": true, "providers": {"m1": "acc-1"}},
            "services": [{"id": "svc-1", "comment": "别的", "account": "acc-1",
                          "listen_address": 19191, "model": "m"}],
        });
        assert!(canonicalize_entry_shape(&mut cfg));
        assert!(cfg.get("entry").is_none(), "块应被删除: {cfg}");
        let svcs = cfg["services"].as_array().unwrap();
        assert_eq!(svcs.len(), 2, "入口服务应追加成一条: {cfg}");
        let e = svcs.iter().find(|s| s["kind"] == "entry").unwrap();
        assert_eq!(e["id"], o2a_config::ENTRY_SERVICE_ID);
        assert_eq!(e["comment"], "聚合");
        assert_eq!(e["listen_address"], 19190);
        assert_eq!(e["autostart"], false, "listen=false ↔ autostart=false");
        assert_eq!(e["enabled"], true);
        assert_eq!(e["auth_token"], "tk");
        assert_eq!(e["members"][0], "acc-1");
        assert_eq!(e["models"][0], "m1");
        assert_eq!(e["override_model"], true);
        assert_eq!(e["providers"]["m1"], "acc-1");
        // 入口字段仍能派生出来（聚合页/状态行读的就是它）
        assert_eq!(entry_port_of(&cfg), 19190);
        assert!(entry_enabled_of(&cfg));

        // 2) 两种形状同时存在 → 以块为准，保留服务上的 id/显示名，不重复添加
        let mut cfg = serde_json::json!({
            "entry": {"enabled": false, "port": 19195, "accounts": ["acc-2"]},
            "services": [
                {"id": "svc-entry-x", "kind": "entry", "comment": "我的聚合",
                 "listen_address": 19196, "members": ["acc-9"], "enabled": true},
            ],
        });
        assert!(canonicalize_entry_shape(&mut cfg));
        assert!(cfg.get("entry").is_none());
        let svcs = cfg["services"].as_array().unwrap();
        assert_eq!(svcs.len(), 1, "不该多出一条: {cfg}");
        assert_eq!(svcs[0]["id"], "svc-entry-x", "服务 id 保留");
        assert_eq!(svcs[0]["comment"], "我的聚合", "服务显示名保留");
        assert_eq!(svcs[0]["listen_address"], 19195, "端口以块为准");
        assert_eq!(svcs[0]["enabled"], false);
        assert_eq!(svcs[0]["members"][0], "acc-2");

        // 3) 只有入口服务（新写法）→ 形状不动：不造块、不增删服务、id/显示名不变
        //    （可选的 members/models/providers 等缺失字段会被补齐，属归一化而非形状变化）
        let mut cfg = serde_json::json!({
            "services": [{"id": "svc-entry", "kind": "entry", "comment": "聚合",
                          "listen_address": 19197}],
        });
        canonicalize_entry_shape(&mut cfg);
        assert!(cfg.get("entry").is_none(), "不该凭空造出 entry 块");
        let svcs = cfg["services"].as_array().unwrap();
        assert_eq!(svcs.len(), 1);
        assert_eq!(svcs[0]["id"], "svc-entry");
        assert_eq!(svcs[0]["comment"], "聚合");
        assert_eq!(svcs[0]["listen_address"], 19197);
        assert_eq!(svcs[0]["members"].as_array().unwrap().len(), 0);

        // 4) 两者都没有 → 不凭空造服务
        let mut cfg = serde_json::json!({"services": [], "accounts": []});
        assert!(!canonicalize_entry_shape(&mut cfg));
        assert!(cfg["services"].as_array().unwrap().is_empty());
    }

    /// 测试内的小helper：从配置直接派生入口端口/启用态。
    fn entry_port_of(cfg: &serde_json::Value) -> u16 {
        entry_service(cfg)
            .and_then(|s| s.get("listen_address").and_then(|v| v.as_u64()))
            .map(|p| p as u16)
            .unwrap_or(0)
    }

    fn entry_enabled_of(cfg: &serde_json::Value) -> bool {
        entry_service(cfg)
            .and_then(|s| s.get("enabled").and_then(|v| v.as_bool()))
            .unwrap_or(false)
    }

    /// 保存后的磁盘形状必须能被引擎装载：入口块折进 services[] 后，引擎应当把它
    /// 编译成入口服务（kind=entry、id/端口/参与账号/白名单都对），不再依赖顶层块。
    #[test]
    fn canonicalized_config_loads_as_entry_service() {
        let dir = std::env::temp_dir().join(format!("o2a-canon-load-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("config.json");
        let mut cfg = serde_json::json!({
            "auth_token": "tk",
            "accounts": [{"id": "acc-1", "name": "a1", "api_key": "k",
                          "openai_url": "http://127.0.0.1:1/v1"}],
            "entry": {"enabled": true, "listen": true, "port": 19199,
                      "accounts": ["acc-1"], "models": ["m1"], "override_model": false},
            "services": [{"id": "svc-1", "comment": "s1", "account": "acc-1",
                          "listen_address": 19198, "model": "m1", "models": ["m1"]}],
        });
        assert!(canonicalize_entry_shape(&mut cfg));
        std::fs::write(&path, cfg.to_string()).unwrap();

        let services = o2a_config::load_config_at(&path);
        let entry = services
            .iter()
            .find(|s| s.is_entry())
            .expect("折出来的入口服务应被引擎装载成 kind=entry");
        assert_eq!(entry.id, o2a_config::ENTRY_SERVICE_ID);
        assert_eq!(entry.port, 19199, "端口应来自 entry.port");
        assert!(entry.enabled, "enabled 应跟随 entry.enabled");
        assert!(entry.autostart, "listen=true ↔ autostart=true");
        assert_eq!(entry.members, vec!["acc-1".to_string()]);
        // 顶层块已删除，引擎仍能装出入口服务（不再依赖它）
        let raw: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert!(raw.get("entry").is_none());
        // 普通服务不受影响
        assert!(services.iter().any(|s| s.id == "svc-1" && !s.is_entry()));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
