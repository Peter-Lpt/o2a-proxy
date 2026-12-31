mod agents;
pub mod logsetup;
mod proxy;
mod stats;

use o2a_config::storage::ConfigStore;
use std::collections::HashMap;
use std::io::Write;
use std::net::{TcpStream, ToSocketAddrs};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tauri::menu::{Menu, MenuItem, Submenu};
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use tauri::{Emitter, Manager, RunEvent, State, WebviewUrl, WebviewWindowBuilder, WindowEvent};

#[cfg(target_os = "windows")]
mod win_tcp;

#[cfg(target_os = "windows")]
// 这些名字直接照抄 Win32 头文件，改成 Handle/Hwnd/Point 反而和官方文档对不上。
#[allow(clippy::upper_case_acronyms)]
mod ffi {
    pub type HANDLE = isize;
    pub type HWND = isize;

    #[repr(C)]
    pub struct POINT {
        pub x: i32,
        pub y: i32,
    }

    pub const SM_CXSCREEN: i32 = 0;
    pub const SM_CYSCREEN: i32 = 1;

    pub const PROCESS_QUERY_LIMITED_INFORMATION: u32 = 0x1000;
    pub const TOKEN_QUERY: u32 = 0x0008;
    /// `TOKEN_INFORMATION_CLASS::TokenIntegrityLevel`
    pub const TOKEN_INTEGRITY_LEVEL: i32 = 25;

    #[link(name = "user32")]
    extern "system" {
        pub fn GetCursorPos(lpPoint: *mut POINT) -> i32;
        /// 无 IPC 的同步查询：getter 在事件循环未跑起来时会失败，这里作为降级来源。
        pub fn GetSystemMetrics(nIndex: i32) -> i32;
        /// 桌面外壳窗口（归 explorer.exe 所有）：用于取资源管理器的完整性级别。
        pub fn GetShellWindow() -> HWND;
        pub fn GetWindowThreadProcessId(hWnd: HWND, lpdwProcessId: *mut u32) -> u32;
    }

    #[link(name = "kernel32")]
    extern "system" {
        pub fn OpenProcess(dwDesiredAccess: u32, bInheritHandle: i32, dwProcessId: u32) -> HANDLE;
        pub fn CloseHandle(hObject: HANDLE) -> i32;
    }

    #[link(name = "advapi32")]
    extern "system" {
        pub fn OpenProcessToken(
            ProcessHandle: HANDLE,
            DesiredAccess: u32,
            TokenHandle: *mut HANDLE,
        ) -> i32;
        pub fn GetTokenInformation(
            TokenHandle: HANDLE,
            TokenInformationClass: i32,
            TokenInformation: *mut core::ffi::c_void,
            TokenInformationLength: u32,
            ReturnLength: *mut u32,
        ) -> i32;
        pub fn GetSidSubAuthorityCount(pSid: *mut core::ffi::c_void) -> *mut u8;
        pub fn GetSidSubAuthority(pSid: *mut core::ffi::c_void, nSubAuthority: u32) -> *mut u32;
    }
}

/// 取某进程的完整性级别 RID（4096=Low、8192=Medium、12288=High、16384=System）。
///
/// 只在托盘自检失败时调用，用来把「为什么 NIM_ADD 没生效」写清楚：Windows 会让
/// 进程以「用户 IL 与可执行文件 IL 的较小者」运行，而可执行文件或它所在目录若被
/// 外部工具追加了显式完整性标签（`icacls` 可见 `Mandatory Label\Medium ...`），
/// 进程就会被降级为 Medium；此时它连自己的托盘项都注册不进 High 的 explorer。
#[cfg(target_os = "windows")]
fn process_integrity_rid(pid: u32) -> Option<u32> {
    unsafe {
        let proc = ffi::OpenProcess(ffi::PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if proc == 0 {
            return None;
        }
        let mut token: ffi::HANDLE = 0;
        if ffi::OpenProcessToken(proc, ffi::TOKEN_QUERY, &mut token) == 0 {
            ffi::CloseHandle(proc);
            return None;
        }
        let mut needed: u32 = 0;
        // 先问长度（首次调用必然失败，只为拿 ReturnLength）
        ffi::GetTokenInformation(
            token,
            ffi::TOKEN_INTEGRITY_LEVEL,
            std::ptr::null_mut(),
            0,
            &mut needed,
        );
        let mut buf = vec![0u8; needed.max(16) as usize];
        let ok = ffi::GetTokenInformation(
            token,
            ffi::TOKEN_INTEGRITY_LEVEL,
            buf.as_mut_ptr() as *mut core::ffi::c_void,
            buf.len() as u32,
            &mut needed,
        );
        let mut rid = None;
        if ok != 0 {
            // TOKEN_MANDATORY_LABEL { SID_AND_ATTRIBUTES { PSID Sid; DWORD Attributes } }
            let sid = *(buf.as_ptr() as *const *mut core::ffi::c_void);
            if !sid.is_null() {
                let count_ptr = ffi::GetSidSubAuthorityCount(sid);
                if !count_ptr.is_null() {
                    let count = *count_ptr as u32;
                    if count > 0 {
                        let last = ffi::GetSidSubAuthority(sid, count - 1);
                        if !last.is_null() {
                            rid = Some(*last);
                        }
                    }
                }
            }
        }
        ffi::CloseHandle(token);
        ffi::CloseHandle(proc);
        rid
    }
}

#[cfg(target_os = "windows")]
fn integrity_name(rid: u32) -> &'static str {
    match rid {
        0 => "Untrusted",
        4096 => "Low",
        8192 => "Medium",
        8448 => "MediumPlus",
        12288 => "High",
        16384 => "System",
        _ => "Unknown",
    }
}

/// 资源管理器（桌面外壳）的完整性级别 RID。
#[cfg(target_os = "windows")]
fn shell_integrity_rid() -> Option<u32> {
    unsafe {
        let hwnd = ffi::GetShellWindow();
        if hwnd == 0 {
            return None;
        }
        let mut pid: u32 = 0;
        ffi::GetWindowThreadProcessId(hwnd, &mut pid);
        if pid == 0 {
            return None;
        }
        process_integrity_rid(pid)
    }
}

/// 原生面板的默认逻辑尺寸，供创建窗口、定位和恢复尺寸共用。
const PANEL_W: i32 = 430;
const PANEL_H: i32 = 740;

pub struct AppState {
    /// 引擎根目录：定位 o2a-engine 二进制（启动时解析一次，不随 UI 设置变化）。
    pub root: PathBuf,
    /// 引擎二进制路径（o2a-engine）。None = 未找到二进制（start_service 将报错）
    pub engine_binary: Option<PathBuf>,
    /// UI 保存的配置文件位置覆盖（settings.json，位于系统用户配置目录，win/mac 各自的标准位置）
    pub settings_file: PathBuf,
    /// 绿色版（root 来自打包资源目录）：未显式指定统一位置时，数据落到持久用户目录，
    /// 避免解压临时目录被清理导致配置丢失
    pub persistent_config: bool,
    /// 子进程管理表：Arc 包一层便于监视线程独立持有（不拖住整个 AppState 的借用生命周期）
    pub children: Arc<Mutex<HashMap<String, std::process::Child>>>,
    /// 启动串行锁：把「查是否已在运行 → spawn → 登记进 children」整段锁住。
    /// 不加这把锁时，两次并发启动（连点按钮、自动启动与点击撞上）会各 spawn 一个进程，
    /// 后登记的句柄覆盖先登记的 → 先那个变成**失管的监听进程**（面板停不掉、端口不释放）。
    pub start_lock: Mutex<()>,
    /// 共享悬浮窗当前显示的服务（空串 = 全部视图）。
    /// 用于区分"切到不同服务"（保持打开只换内容）与"切到同一服务"（开关）。
    pub shared_float: Mutex<String>,
    /// 入口进程最近一次被探到的真实端口：配置改了端口而入口尚未换绑时，
    /// 仍然要能按旧的运行端口把 /_reload 送进去。
    pub entry_port_seen: Mutex<Option<u16>>,
}

/// 引擎根目录标记：o2a-engine 二进制（Rust 引擎/打包版）或 config.json（开发态）。
fn is_engine_root(dir: &Path) -> bool {
    engine_binary_name()
        .map(|name| dir.join(&name).is_file())
        .unwrap_or(false)
        || dir.join("config.json").is_file()
}

/// 引擎二进制文件名（平台差异）。
fn engine_binary_name() -> Option<String> {
    if cfg!(target_os = "windows") {
        Some("o2a-engine.exe".to_string())
    } else {
        Some("o2a-engine".to_string())
    }
}

/// 引擎二进制定位：O2A_ENGINE env（显式文件）> root 下 o2a-engine(.exe) >
/// 桌面端可执行文件同目录 > 打包资源目录（Contents/Resources）。
/// 最后一项兜底：打包版若从项目根目录（cwd）启动，`find_root` 会按开发态
/// 判定 root=项目根，此时引擎其实只存在于资源目录里。
fn resolve_engine_binary(root: &Path, resource_dir: Option<&Path>) -> Option<PathBuf> {
    if let Ok(p) = std::env::var("O2A_ENGINE") {
        let p = PathBuf::from(p);
        if p.is_file() {
            return Some(p);
        }
    }
    let name = engine_binary_name()?;
    let mut candidates: Vec<PathBuf> = vec![root.join(&name)];
    if let Some(exe_dir) = std::env::current_exe()
        .ok()
        .and_then(|e| e.parent().map(|d| d.to_path_buf()))
    {
        candidates.push(exe_dir.join(&name));
    }
    if let Some(res) = resource_dir {
        candidates.push(res.join(&name));
    }
    candidates.into_iter().find(|c| c.is_file())
}

/// 定位引擎根目录（含引擎入口的目录）。优先级：
/// 1. O2A_ROOT 环境变量（显式指定，含引擎标记才用）
/// 2. 开发模式：从 cwd 向上最多 6 层找含 config.json 的目录
/// 3. 打包资源目录（绿色版内嵌引擎）——仅当 cwd 向上找不到时兜底，
///    避免 dev 模式下 resource_dir（target/debug）混入引擎文件时被误判为打包版
fn find_root(app: &tauri::App) -> PathBuf {
    if let Ok(p) = std::env::var("O2A_ROOT") {
        if is_engine_root(Path::new(&p)) {
            return PathBuf::from(p);
        }
    }
    let mut dir = std::env::current_dir().unwrap_or_default();
    for _ in 0..6 {
        if is_engine_root(&dir) {
            return dir;
        }
        if !dir.pop() {
            break;
        }
    }
    if let Ok(dir) = app.path().resource_dir() {
        if is_engine_root(&dir) {
            return dir;
        }
    }
    std::env::current_dir().unwrap_or_default()
}

/// 把可能是目录的路径归一化为具体文件：已存在目录或以分隔符结尾 → 目录下 filename；否则当作文件。
fn to_file_if_dir(p: &Path, filename: &str) -> PathBuf {
    let s = p.to_string_lossy();
    if p.is_dir() || s.ends_with('/') || s.ends_with('\\') {
        p.join(filename)
    } else {
        p.to_path_buf()
    }
}

fn env_resolved_path_opt(env: &str, filename: &str) -> Option<PathBuf> {
    let raw = std::env::var_os(env)
        .map(PathBuf::from)
        .filter(|p| !p.as_os_str().is_empty())?;
    Some(to_file_if_dir(&raw, filename))
}

/// UI 保存的配置位置（settings.json 的 "config" 字段）。
/// 位置不能存进 config.json 自身（鸡生蛋），故放系统用户配置目录：
/// Windows `%APPDATA%\com.o2aproxy.desktop\settings.json`，
/// macOS `~/Library/Application Support/com.o2aproxy.desktop/settings.json`。
fn settings_path(app: &tauri::App) -> PathBuf {
    app.path()
        .app_config_dir()
        .ok()
        .map(|d| d.join("settings.json"))
        .unwrap_or_else(|| {
            std::env::current_dir()
                .unwrap_or_default()
                .join("o2a-settings.json")
        })
}

fn saved_config_override(settings_file: &Path) -> Option<PathBuf> {
    let raw = std::fs::read_to_string(settings_file).ok()?;
    let v: serde_json::Value = serde_json::from_str(&raw).ok()?;
    let s = v.get("config")?.as_str()?.trim();
    if s.is_empty() {
        return None;
    }
    Some(PathBuf::from(s))
}

/// UI 保存的「统一位置」（settings.json 的 "root" 字段，一个目录）。
/// 该目录统一承载 config.json / auth.json / pricing.json / plans.json /
/// cache_stats / logs，见 [`base_dir`]。
fn saved_root_override(settings_file: &Path) -> Option<PathBuf> {
    let raw = std::fs::read_to_string(settings_file).ok()?;
    let v: serde_json::Value = serde_json::from_str(&raw).ok()?;
    let s = v.get("root")?.as_str()?.trim();
    if s.is_empty() {
        return None;
    }
    let p = PathBuf::from(s);
    if p.is_dir() {
        Some(p)
    } else {
        // 目录被删除/改名后不再生效，避免所有路径指向不存在的位置
        None
    }
}

/// 统一位置（base dir）：config.json / auth.json / pricing.json / plans.json /
/// cache_stats / logs 六类文件的共同基目录。优先级：
/// 1. `O2A_ROOT` 环境变量（含引擎标记才认，与 [`find_root`] 同判据；启动脚本/命令行覆盖）
/// 2. UI 保存的「统一位置」（settings.json 的 "root"）
/// 3. 绿色版：持久用户目录（settings.json 同目录，避免写进 .app 包内）
/// 4. 引擎根目录（[`AppState::root`]，开发态即项目根）
fn base_dir(state: &AppState) -> PathBuf {
    if let Ok(p) = std::env::var("O2A_ROOT") {
        let p = PathBuf::from(p);
        if is_engine_root(&p) {
            return p;
        }
    }
    if let Some(p) = saved_root_override(&state.settings_file) {
        return p;
    }
    if state.persistent_config {
        if let Some(d) = state.settings_file.parent() {
            return d.to_path_buf();
        }
    }
    state.root.clone()
}

/// config.json 位置优先级：O2A_CONFIG 环境变量 > 旧版「配置文件位置」设置 > 统一位置。
fn config_path(state: &AppState) -> PathBuf {
    if let Some(p) = env_resolved_path_opt("O2A_CONFIG", "config.json") {
        return p;
    }
    if let Some(p) = saved_config_override(&state.settings_file) {
        return to_file_if_dir(&p, "config.json");
    }
    base_dir(state).join("config.json")
}

/// auth.json 位置：优先 O2A_AUTH 环境变量；未指定时跟随 config.json 所在目录，
/// 保证整套配置一起迁移。
fn auth_path(state: &AppState) -> PathBuf {
    if let Some(p) = env_resolved_path_opt("O2A_AUTH", "auth.json") {
        return p;
    }
    config_path(state)
        .parent()
        .map(|d| d.join("auth.json"))
        .unwrap_or_else(|| base_dir(state).join("auth.json"))
}

/// pricing.json 位置：O2A_PRICING 环境变量 > 统一位置。
fn pricing_path(state: &AppState) -> PathBuf {
    env_resolved_path_opt("O2A_PRICING", "pricing.json")
        .unwrap_or_else(|| base_dir(state).join("pricing.json"))
}

/// plans.json 位置：O2A_PLANS 环境变量 > 统一位置。
fn plans_path(state: &AppState) -> PathBuf {
    env_resolved_path_opt("O2A_PLANS", "plans.json")
        .unwrap_or_else(|| base_dir(state).join("plans.json"))
}

/// 统计目录缺省值（配置里未写 cache_stats_dir 时）：统一位置下的 data/cache_stats。
fn default_stats_dir(state: &AppState) -> PathBuf {
    base_dir(state).join("data").join("cache_stats")
}

/// 代理日志目录：统一位置下的 logs/（不存在时按需创建，见 proxy::log_path）。
fn logs_dir(state: &AppState) -> PathBuf {
    base_dir(state).join("logs")
}

#[cfg(test)]
fn read_auth(state: &AppState) -> serde_json::Value {
    let p = auth_path(state);
    std::fs::read_to_string(p)
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_else(|| serde_json::json!({}))
}

/// 从 auth.json 按账号 id → name 顺序取 key（值支持 {type, key} 或纯字符串）。
fn auth_key_for(auth: &serde_json::Value, id: &str, name: &str) -> Option<String> {
    let obj = auth.as_object()?;
    for k in [id, name] {
        if k.is_empty() {
            continue;
        }
        if let Some(v) = obj.get(k) {
            let key = if v.is_string() {
                v.as_str().map(String::from)
            } else {
                v.get("key").and_then(|x| x.as_str()).map(String::from)
            };
            if let Some(k2) = key {
                if !k2.is_empty() {
                    return Some(k2);
                }
            }
        }
    }
    None
}

/// 统计目录解析：配置里显式指定（相对路径基于统一位置）则用之，否则用缺省目录。
fn stats_dir(state: &AppState) -> PathBuf {
    match read_config_value(state).ok().and_then(|c| {
        c.get("cache_stats_dir")
            .and_then(|v| v.as_str())
            .map(String::from)
    }) {
        Some(dir) if !dir.trim().is_empty() => {
            let p = PathBuf::from(dir.trim());
            if p.is_absolute() {
                p
            } else {
                base_dir(state).join(p)
            }
        }
        _ => default_stats_dir(state),
    }
}

fn primary_service(state: &AppState) -> String {
    read_config_value(state)
        .ok()
        .and_then(|c| c.get("services").cloned())
        .and_then(|v| v.as_array().cloned())
        .unwrap_or_default()
        .iter()
        .find(|s| {
            let mode = s.get("mode").and_then(|m| m.as_str()).unwrap_or("claude");
            mode == "claude" || mode == "codex" || mode == "direct"
        })
        .and_then(|s| s.get("comment").and_then(|c| c.as_str()).map(String::from))
        .unwrap_or_default()
}

/// 服务 id → 当前显示名（comment）翻译。
/// 统计记录按 service 名匹配；前端以服务 id 为身份后，命令层先把 id
/// 翻译为当前名再进 stats 层；带 service_id 的新记录在 stats.rs 读取层
/// 归一化为当前名，改名后的历史统计不丢。
///
/// 入口（聚合）单独先判：前端选择键 `__entry__` 会被 entryShape 回退成
/// `svc-entry`，而磁盘上的入口服务 id 可能是任一种（旧版本甚至把选择键写了进去），
/// 只按 id 精确匹配会翻译失败、把 `svc-entry` 当服务名，聚合统计就永远查不到。
fn resolve_service_name(state: &AppState, service: &str) -> String {
    if service.is_empty() {
        return String::new();
    }
    let cfg = match read_config_value(state) {
        Ok(c) => c,
        Err(_) => return service.to_string(),
    };
    if let Some(entry) = o2a_config::entry_service(&cfg) {
        let entry_id = entry.get("id").and_then(|v| v.as_str()).unwrap_or("");
        let entry_name = entry.get("comment").and_then(|v| v.as_str()).unwrap_or("");
        if !entry_name.is_empty()
            && (service == entry_id
                || service == entry_name
                || o2a_config::is_reserved_service_id(service))
        {
            return entry_name.to_string();
        }
    }
    cfg.get("services")
        .and_then(|v| v.as_array())
        .into_iter()
        .flatten()
        .find(|s| s.get("id").and_then(|v| v.as_str()) == Some(service))
        .and_then(|s| s.get("comment").and_then(|c| c.as_str()).map(String::from))
        .unwrap_or_else(|| service.to_string())
}

fn config_store(state: &AppState) -> Result<ConfigStore, String> {
    ConfigStore::open(&config_path(state), &auth_path(state))
}

fn config_revision(cfg: Option<&serde_json::Value>, auth: Option<&serde_json::Value>) -> String {
    use sha2::{Digest, Sha256};
    let mut hash = Sha256::new();
    // Hash the unmerged pair so even edits to an unused auth entry invalidate old forms.
    serde_json::to_writer(&mut hash, &(cfg, auth)).expect("JSON values serialize");
    format!("{:x}", hash.finalize())
}

fn read_config_value(state: &AppState) -> Result<serde_json::Value, String> {
    merged_config(&config_store(state)?, false)
}

fn merged_config(store: &ConfigStore, editing: bool) -> Result<serde_json::Value, String> {
    let (cfg, auth) = store.read()?;
    let revision = editing.then(|| config_revision(cfg.as_ref(), auth.as_ref()));
    let mut cfg = cfg.unwrap_or_else(|| serde_json::json!({}));
    if let Some(revision) = revision {
        cfg["_o2aRevision"] = revision.into();
    }
    let auth = auth.unwrap_or_default();
    if let Some(accounts) = cfg.get_mut("accounts").and_then(|a| a.as_array_mut()) {
        for acc in accounts {
            let id = acc
                .get("id")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            let name = acc
                .get("name")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            if let Some(key) = auth_key_for(&auth, &id, &name) {
                if let Some(o) = acc.as_object_mut() {
                    o.insert("api_key".to_string(), serde_json::json!(key));
                }
            }
        }
    }
    Ok(cfg)
}

fn open_path(p: &Path) -> Result<(), String> {
    #[cfg(target_os = "windows")]
    {
        use std::os::windows::process::CommandExt;
        // CREATE_NO_WINDOW：避免打开资源管理器时闪烁 cmd 窗口
        std::process::Command::new("cmd")
            .arg("/C")
            .arg("start")
            .arg("")
            .arg(p)
            .creation_flags(0x08000000)
            .spawn()
            .map_err(|e| e.to_string())?;
    }
    #[cfg(target_os = "macos")]
    {
        std::process::Command::new("open")
            .arg(p)
            .spawn()
            .map_err(|e| e.to_string())?;
    }
    #[cfg(target_os = "linux")]
    {
        std::process::Command::new("xdg-open")
            .arg(p)
            .spawn()
            .map_err(|e| e.to_string())?;
    }
    Ok(())
}

/// 端口是否有进程在 listen。
/// Windows 走系统监听表（见 `win_tcp`）：那里连未监听端口不返回 RST 而是丢弃 SYN，
/// connect 探测要烧满超时（实测 200ms/端口；mac/Linux 立即 RST，~0.2ms）。
/// 表查询不可用时回退 connect 探测（结论一致，只是慢）。
pub(crate) fn port_open(host: &str, port: u16) -> bool {
    #[cfg(target_os = "windows")]
    if let Some(listening) = win_tcp::is_listening(host, port) {
        return listening;
    }
    connect_probe(host, port)
}

fn connect_probe(host: &str, port: u16) -> bool {
    let addr = (host, port)
        .to_socket_addrs()
        .ok()
        .and_then(|mut it| it.next());
    let Some(addr) = addr else {
        return false;
    };
    TcpStream::connect_timeout(&addr, Duration::from_millis(200)).is_ok()
}

/// 探测某服务端点的 /status，返回任务状态（active 等）。失败返回 None。
fn fetch_task_status(host: &str, port: u16, token: &str) -> Option<serde_json::Value> {
    let url = format!("http://{host}:{port}/status");
    let mut req = ureq::get(&url).timeout(Duration::from_millis(800));
    if !token.is_empty() {
        req = req.set("Authorization", &format!("Bearer {token}"));
    }
    let resp = req.call().ok()?;
    let body = resp.into_string().ok()?;
    serde_json::from_str(&body).ok()
}

/// 把面板定位到托盘图标附近（macOS 用托盘坐标，Windows 用鼠标位置 + 工作区）。
#[allow(
    unused_variables,
    reason = "参数按平台分支取用：Linux 上 app/win 可能整套用不到"
)]
fn position_panel(app: &tauri::AppHandle, win: &tauri::WebviewWindow) -> Result<(), String> {
    #[cfg(target_os = "macos")]
    {
        if let Some(tray) = app.tray_by_id("main") {
            if let Ok(Some(rect)) = tray.rect() {
                let size = win.outer_size().map_err(|e| e.to_string())?;
                let pos = match rect.position {
                    tauri::Position::Physical(p) => (p.x as f64, p.y as f64),
                    tauri::Position::Logical(l) => {
                        let scale = win.scale_factor().map_err(|e| e.to_string())?;
                        (l.x * scale, l.y * scale)
                    }
                };
                let mut x = (pos.0 - size.width as f64 / 2.0) as i32;
                let mut y = (pos.1 + 12.0) as i32;
                if let Ok(Some(m)) = app.monitor_from_point(pos.0, pos.1) {
                    let area = m.work_area();
                    let right = area.position.x + area.size.width as i32;
                    let bottom = area.position.y + area.size.height as i32;
                    x = x.clamp(
                        area.position.x,
                        (right - size.width as i32).max(area.position.x),
                    );
                    y = y.clamp(
                        area.position.y,
                        (bottom - size.height as i32).max(area.position.y),
                    );
                } else if let Ok(Some(m)) = app.primary_monitor() {
                    // macOS can report an off-screen status item while the menu
                    // bar is full. Keep a newly opened panel within the work area.
                    let area = m.work_area();
                    let inset = (12.0 * m.scale_factor()).round() as i32;
                    x = area.position.x
                        + (area.size.width as i32 - size.width as i32 - inset).max(0);
                    y = area.position.y
                        + inset.min((area.size.height as i32 - size.height as i32).max(0));
                } else {
                    return win.center().map_err(|e| e.to_string());
                }
                win.set_position(tauri::PhysicalPosition::new(x, y))
                    .map_err(|e| e.to_string())?;
                return Ok(());
            }
        }
    }
    #[cfg(target_os = "windows")]
    {
        // 这里的 outer_size() / current_monitor() 是 getter（内部 rx.recv() 等主线程回包），
        // 一旦在事件循环起来之前调用就会 FailedToReceiveMessage。定位只是「锦上添花」，
        // Windows 分支任何一步取不到都必须降级继续，绝不能把错误往上抛成 setup hook
        // 失败（双击闪退）。
        let mut pt = ffi::POINT { x: 0, y: 0 };
        unsafe {
            ffi::GetCursorPos(&mut pt);
        }
        // 取工作区：优先 current_monitor()，失败则用 Win32 直接问主屏尺寸（无 IPC）
        let (wa_x, wa_y, wa_w, wa_h) = match win.current_monitor() {
            Ok(Some(m)) => {
                let wa = m.work_area();
                (
                    wa.position.x,
                    wa.position.y,
                    wa.size.width as i32,
                    wa.size.height as i32,
                )
            }
            _ => unsafe {
                (
                    0,
                    0,
                    ffi::GetSystemMetrics(ffi::SM_CXSCREEN),
                    ffi::GetSystemMetrics(ffi::SM_CYSCREEN),
                )
            },
        };
        // 取窗口尺寸：取不到就用创建时声明的默认尺寸，避免定位彻底失效
        let (w, h) = match win.outer_size() {
            Ok(s) => (s.width as i32, s.height as i32),
            Err(_) => (PANEL_W, PANEL_H),
        };
        let wa_right = wa_x + wa_w;
        let wa_bottom = wa_y + wa_h;
        let x = (pt.x - w + 18).clamp(wa_x, (wa_right - w).max(wa_x));
        let y = (wa_bottom - h - 10).max(wa_y);
        // setter 不阻塞；失败也忽略
        let _ = win.set_position(tauri::Position::Physical(tauri::PhysicalPosition { x, y }));
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Commands
// ---------------------------------------------------------------------------

#[tauri::command]
async fn read_config(app: tauri::AppHandle) -> Result<serde_json::Value, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let state = app.state::<AppState>();
        let store = config_store(&state)?;
        let mut cfg = merged_config(&store, true)?;
        ensure_id_map_parsable(&state)?;
        ensure_service_ids_with_registry(&state, &mut cfg);
        Ok(cfg)
    })
    .await
    .map_err(|_| "读取配置任务中断")?
}

#[tauri::command]
async fn restore_config_backup(app: tauri::AppHandle) -> Result<(), String> {
    tauri::async_runtime::spawn_blocking(move || {
        let store = config_store(&app.state::<AppState>())?;
        match store.read() {
            Err(e) if e.starts_with("[CONFIG_INVALID]") => store.restore_backup(),
            Err(e) => Err(e),
            Ok(_) => Err("当前配置可读，已取消恢复以免覆盖新版本".into()),
        }
    })
    .await
    .map_err(|_| "恢复配置任务中断")?
}

/// 读一个 JSON 文件：不存在 → `Ok(None)`（首次使用，由调用方按自己的语义放行），
/// 读失败 / 解析失败 → `Err(原因)`。
///
/// 三个调用点（auth.json / config.json / service_ids.json）共用这一套读盘错误，各自再往上
/// 贴"后果与补救"——建议文案不同，但"文件不存在 = 首次使用"这条语义必须一致，
/// 否则会出现"某个文件不存在被当成损坏、另一个被放行"这种同源不一致。
fn read_json_opt(path: &Path) -> Result<Option<serde_json::Value>, String> {
    let raw = match std::fs::read_to_string(path) {
        Ok(s) => s,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(format!("{} 读取失败：{e}", path.display())),
    };
    serde_json::from_str(&raw)
        .map(Some)
        .map_err(|e| format!("{} 内容无法解析：{e}", path.display()))
}

/// 读取 auth.json：文件不存在 = 空（首次使用）；存在但读/解析失败 = Err。
#[cfg(test)]
fn read_auth_checked(state: &AppState) -> Result<serde_json::Value, String> {
    let p = auth_path(state);
    read_json_opt(&p)
        .map(|v| v.unwrap_or_else(|| serde_json::json!({})))
        .map_err(|e| {
            format!(
                "{e}；面板不会显示账号 Key，保存已被拒绝。请先修复该文件或从 {}.bak 恢复",
                p.display()
            )
        })
}

/// 服务 id 登记表（comment → id），与 config.json 同目录（service_ids.json）。
/// config 被旧快照覆盖保存而丢失 id 时，按显示名找回**同一个** id，
/// 而不是重新随机生成 —— 否则每次覆盖保存都会让全部服务换身份，历史统计失联。
fn service_id_map_path(state: &AppState) -> PathBuf {
    let mut p = config_path(state);
    p.set_file_name("service_ids.json");
    p
}

fn read_service_id_map(state: &AppState) -> serde_json::Map<String, serde_json::Value> {
    std::fs::read_to_string(service_id_map_path(state))
        .ok()
        .and_then(|s| serde_json::from_str::<serde_json::Value>(&s).ok())
        .and_then(|v| v.as_object().cloned())
        .unwrap_or_default()
}

/// 写服务 id 登记表：走与 config/auth 相同的「临时文件 + sync + 备份 + rename」，
/// 失败只记日志不阻断保存 —— 这张表是"找回 id"的辅助数据，丢了不会让配置写不进去，
/// 但截断写会让它整个失效（下次加载所有服务换身份、历史统计失联），所以不能忽略。
fn write_service_id_map(state: &AppState, map: &serde_json::Map<String, serde_json::Value>) {
    let Ok(s) = serde_json::to_string_pretty(map) else {
        eprintln!("服务 id 登记表序列化失败，跳过写入");
        return;
    };
    let path = service_id_map_path(state);
    let staged = match stage_atomic(&path, &s) {
        Ok(tmp) => tmp,
        Err(e) => {
            eprintln!("服务 id 登记表写入临时文件失败: {e}");
            return;
        }
    };
    if let Err(e) = commit_atomic(&path, &staged) {
        eprintln!("服务 id 登记表落盘失败: {e}");
    }
}

/// 保存前检查登记表能否解析：损坏时**拒绝保存**（与 config/auth 同一策略）。
///
/// 理由是后果不可逆：登记表是"显示名 → 服务 id"的找回依据，损坏后静默重建会让所有服务
/// 换一批 id，历史统计再也对不上。文件不存在 = 首次使用，放行。
fn ensure_id_map_parsable(state: &AppState) -> Result<(), String> {
    let p = service_id_map_path(state);
    read_json_opt(&p)
        .and_then(|value| {
            if value.is_some_and(|v| {
                !v.as_object()
                    .is_some_and(|m| m.values().all(|id| id.is_string()))
            }) {
                return Err("service_ids.json 登记表格式错误".into());
            }
            Ok(())
        })
        .map_err(|e| {
            format!(
                "{e}；为避免服务 id 被重新生成、历史统计失联，已拒绝保存。请先修复该文件，\
             或删除它重新生成（代价是历史统计的 id 归属丢失），也可以从 {}.bak 恢复",
                p.display()
            )
        })
}

fn new_random_service_id() -> String {
    use std::sync::atomic::{AtomicU64, Ordering};
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let mut x = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(0)
        ^ COUNTER.fetch_add(0x9E37_79B9_7F4A_7C15, Ordering::Relaxed);
    // splitmix64 终混
    x = x.wrapping_add(0x9E37_79B9_7F4A_7C15);
    let mut z = x;
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^= z >> 31;
    format!("svc-{:08x}", (z & 0xFFFF_FFFF) as u32)
}

/// 缺失/重复 id 的补齐：优先按显示名从登记表找回，找不到才生成新 id；
/// 最终 (comment, id) 对齐回登记表（有变化才写盘）。与引擎侧共用同一份登记表。
fn ensure_service_ids_with_registry(state: &AppState, cfg: &mut serde_json::Value) {
    if let Some(map) = prepare_service_ids(state, cfg) {
        write_service_id_map(state, &map);
    }
}

fn prepare_service_ids(
    state: &AppState,
    cfg: &mut serde_json::Value,
) -> Option<serde_json::Map<String, serde_json::Value>> {
    let services = cfg.get_mut("services")?.as_array_mut()?;
    let mut registry = read_service_id_map(state);
    let mut seen: std::collections::HashSet<String> = std::collections::HashSet::new();
    let mut changed = false;
    for s in services.iter_mut() {
        let comment = s
            .get("comment")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        let id = s
            .get("id")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        if !id.is_empty() && !seen.contains(&id) {
            seen.insert(id);
            continue;
        }
        // 缺失或重复：先按显示名找回，登记 id 未被占用才可用。
        // 登记表里可能存着前端选择键（旧版本把 `__entry__` 当成入口 id 写进去过）：
        // 找回来等于把 bug 再写一遍，必须跳过、走重新生成。
        let recovered = registry
            .get(&comment)
            .and_then(|v| v.as_str())
            .filter(|x| {
                !x.is_empty() && !seen.contains(*x) && !o2a_config::is_reserved_service_id(x)
            })
            .map(|x| x.to_string());
        let new_id = recovered.unwrap_or_else(|| {
            let mut id = new_random_service_id();
            while seen.contains(&id) {
                id = new_random_service_id();
            }
            id
        });
        seen.insert(new_id.clone());
        if let Some(o) = s.as_object_mut() {
            o.insert("id".to_string(), serde_json::json!(new_id));
        }
        changed = true;
    }
    // (comment, id) 对齐回登记表；改名后旧键保留（回滚旧快照时仍可找回）
    for s in services.iter() {
        let comment = s.get("comment").and_then(|v| v.as_str()).unwrap_or("");
        let id = s.get("id").and_then(|v| v.as_str()).unwrap_or("");
        if comment.is_empty() || id.is_empty() {
            continue;
        }
        if registry.get(comment).and_then(|v| v.as_str()) != Some(id) {
            registry.insert(comment.to_string(), serde_json::json!(id));
            changed = true;
        }
    }
    changed.then_some(registry)
}

/// 将 cfg 中 accounts[].api_key 抽取到 auth 映射（按账号 id），并从 cfg 移除。
/// key 为空时同步删除 auth 中对应条目（含 name 键），保证清空后不残留旧 Key。
fn split_account_keys(
    cfg: &mut serde_json::Value,
    auth: &mut serde_json::Map<String, serde_json::Value>,
) {
    if let Some(accounts) = cfg.get_mut("accounts").and_then(|a| a.as_array_mut()) {
        for acc in accounts.iter_mut() {
            let id = acc
                .get("id")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            let id = if id.is_empty() {
                acc.get("name")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_owned()
            } else {
                id
            };
            // Old forms may omit the field. Only an explicit blank clears it.
            let Some(key) = acc
                .get("api_key")
                .and_then(|v| v.as_str())
                .map(str::to_owned)
            else {
                continue;
            };
            if id.is_empty() {
                continue;
            }
            // 从 config 移除 api_key（新配置不存 Key）
            if let Some(o) = acc.as_object_mut() {
                o.remove("api_key");
            }
            if key.trim().is_empty() {
                // 清空 Key：同步移除 auth.json 对应条目（按 id 与 name）
                auth.remove(&id);
                if let Some(name) = acc.get("name").and_then(|v| v.as_str()) {
                    if !name.is_empty() {
                        auth.remove(name);
                    }
                }
            } else {
                let mut entry = auth
                    .get(&id)
                    .and_then(|v| v.as_object().cloned())
                    .unwrap_or_default();
                entry.entry("type").or_insert_with(|| "api_key".into());
                entry.insert("key".into(), key.into());
                auth.insert(id, entry.into());
            }
        }
    }
}

// ---------------------------------------------------------------------------
// 配置落盘：先校验磁盘现状，再同目录临时文件 + rename 的原子写 + 备份
// ---------------------------------------------------------------------------

/// 备份文件路径：目标同目录下的 `<文件名>.bak`。
fn backup_path(path: &Path) -> PathBuf {
    let mut name = path
        .file_name()
        .map(|n| n.to_os_string())
        .unwrap_or_default();
    name.push(".bak");
    path.with_file_name(name)
}

/// 临时文件名后缀：进程 id + 纳秒时间戳 + 进程内自增序号。
/// 三者叠加足以避免同目录下并发保存（或多线程）互相踩到对方的临时文件。
fn temp_file_suffix() -> String {
    use std::sync::atomic::{AtomicU64, Ordering};
    static SEQ: AtomicU64 = AtomicU64::new(0);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    format!(
        "{}-{}-{}",
        std::process::id(),
        nanos,
        SEQ.fetch_add(1, Ordering::Relaxed)
    )
}

/// 把内容写进目标同目录的临时文件并 `sync_all()`，返回临时文件路径。
/// 此步不触碰目标文件：只有全部待写文件都准备好之后，调用方才逐个提交，
/// 因此中途失败时磁盘上的原文件一律保持原样。
fn stage_atomic(path: &Path, content: &str) -> Result<PathBuf, String> {
    let file_name = path
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_else(|| "data".to_string());
    // 临时文件与目标同目录：rename 在同一文件系统内才是原子的
    let tmp = path.with_file_name(format!(".{file_name}.{}.tmp", temp_file_suffix()));
    let mut file = o2a_config::storage::create_private(&tmp)
        .map_err(|e| format!("{} 创建临时文件失败: {e}", path.display()))?;
    if let Err(e) = file
        .write_all(content.as_bytes())
        .and_then(|()| file.sync_all())
    {
        drop(file);
        let _ = std::fs::remove_file(&tmp);
        return Err(format!("{} 写入临时文件失败: {e}", path.display()));
    }
    Ok(tmp)
}

/// 提交一个已 staged 的临时文件：先把原文件复制为 `<文件名>.bak`
/// （原文件不存在时跳过，即首次保存不产生备份），再 rename 覆盖目标。
/// rename 在同一文件系统内原子：要么仍是旧内容，要么已是完整新内容，
/// 不会出现被截断的中间态；备份或 rename 任一步失败都保留原文件并返回错误。
fn commit_atomic(path: &Path, tmp: &Path) -> Result<(), String> {
    if path.exists() {
        let bak = backup_path(path);
        let backup = || -> std::io::Result<()> {
            let mut src = std::fs::File::open(path)?;
            let temp = path.with_file_name(format!(".backup.{}.tmp", temp_file_suffix()));
            let mut dst = o2a_config::storage::create_private(&temp)?;
            let copied = std::io::copy(&mut src, &mut dst).and_then(|_| dst.sync_all());
            drop(dst);
            let result = copied.and_then(|()| std::fs::rename(&temp, &bak));
            if result.is_err() {
                let _ = std::fs::remove_file(&temp);
            }
            result
        };
        if let Err(e) = backup() {
            let _ = std::fs::remove_file(tmp);
            return Err(format!(
                "{} 备份失败，已放弃本次写入（{} 未改动）: {e}",
                bak.display(),
                path.display()
            ));
        }
    }
    if let Err(e) = std::fs::rename(tmp, path) {
        let _ = std::fs::remove_file(tmp);
        return Err(format!("{} 覆盖失败，原文件保持不变: {e}", path.display()));
    }
    Ok(())
}

/// settings.json 落盘（不依赖 tauri，便于单测）。
/// 与 config/auth 走同一套原子替换：同目录临时文件 → sync → 备份 → rename。
/// 为什么不沿用截断式 `fs::write`：这份文件决定「所有配置文件在哪」，
/// 一旦写到一半失败或序列化失败被写成空文件，位置设置会静默丢失、回落到默认目录。
fn save_settings_file(path: &Path, v: &serde_json::Value) -> Result<(), String> {
    ensure_parsable(path)?;
    let text = serde_json::to_string_pretty(v)
        .map_err(|e| format!("{} 序列化失败: {e}", path.display()))?;
    let tmp = stage_atomic(path, &text)?;
    commit_atomic(path, &tmp)
}

fn ensure_parsable(path: &Path) -> Result<(), String> {
    read_json_opt(path).map(|_| ())
}

#[tauri::command]
async fn export_report(
    app: tauri::AppHandle,
    kind: String,
    content: String,
) -> Result<bool, String> {
    use tauri_plugin_dialog::DialogExt;
    let (name, ext) = match kind.as_str() {
        "usage" => ("agent-usage", "csv"),
        "diagnostics" => ("o2a-diagnostics", "txt"),
        _ => return Err("不支持的导出格式".into()),
    };
    tauri::async_runtime::spawn_blocking(move || {
        let selection = app
            .dialog()
            .file()
            .add_filter(name, &[ext])
            .set_file_name(format!("{name}.{ext}"))
            .blocking_save_file();
        let Some(file) = selection else {
            return Ok(false);
        };
        let path = file.into_path().map_err(|_| "请保存到本地目录")?;
        if path
            .extension()
            .and_then(|s| s.to_str())
            .is_none_or(|v| !v.eq_ignore_ascii_case(ext))
        {
            return Err(format!("请选择 .{ext} 文件"));
        }
        let tmp =
            stage_atomic(&path, &content).map_err(|_| "无法写入导出文件，请检查权限和可用空间")?;
        if std::fs::rename(&tmp, &path).is_err() {
            let _ = std::fs::remove_file(tmp);
            return Err("无法保存导出文件，请关闭占用文件的程序后重试".into());
        }
        Ok(true)
    })
    .await
    .map_err(|_| "导出任务中断")?
}

#[cfg(test)]
fn save_config_files(
    cfg_path: &Path,
    auth_path: &Path,
    cfg: &serde_json::Value,
    auth: &serde_json::Value,
) -> Result<(), String> {
    ConfigStore::open(cfg_path, auth_path)?.save(cfg, auth)
}

fn persist_config(
    state: &AppState,
    mut cfg: serde_json::Value,
    expected_revision: &str,
) -> Result<String, String> {
    let store = config_store(state)?;
    let (current, auth) = store.read()?;
    if config_revision(current.as_ref(), auth.as_ref()) != expected_revision {
        return Err("[CONFIG_CONFLICT] 配置或凭据已被其他窗口修改，请重新加载后再保存".into());
    }
    ensure_id_map_parsable(state)?;
    // 汇总形状收口：聚合在磁盘上就是 services[] 里的一条服务（顶层 entry 块折进去并删除）。
    // 放在 id 稳定化之前：折出来的入口服务要参与 id 登记，否则下次加载会换身份、历史统计失联。
    crate::proxy::canonicalize_entry_shape(&mut cfg);
    // 服务 id 稳定化：保存前补齐缺失/重复 id，并把 (comment, id) 对齐到
    // service_ids.json 登记表。避免面板内存/旧快照保存时把“临时生成的 id”写入
    // config 却不同步登记表，导致下次 id 丢失后引擎又随机生成新 id、历史统计失联。
    let registry = prepare_service_ids(state, &mut cfg);
    let mut auth_obj = auth
        .and_then(|v| v.as_object().cloned())
        .unwrap_or_default();
    split_account_keys(&mut cfg, &mut auth_obj);
    let auth_json = serde_json::Value::Object(auth_obj);
    store.save(&cfg, &auth_json)?;
    // The registry is derived from the committed service IDs. Never advance it on a failed save.
    if let Some(map) = registry {
        write_service_id_map(state, &map);
    }
    Ok(config_revision(Some(&cfg), Some(&auth_json)))
}

#[tauri::command]
async fn save_config(
    app: tauri::AppHandle,
    cfg: serde_json::Value,
    expected_revision: String,
) -> Result<String, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let state = app.state::<AppState>();
        let revision = persist_config(&state, cfg, &expected_revision)?;
        // 保存后的一致性：配置里已关闭聚合但进程还在跑 —— 关掉就得真的停，
        // 否则端口继续被占、之后所有保存又都不会再热重载它（热重载门看 enabled）。
        let was_running = crate::proxy::entry_running(&state);
        if should_stop_entry_on_save(was_running, crate::proxy::entry_enabled(&state)) {
            match crate::proxy::stop_entry(&state) {
                Ok(()) => eprintln!("聚合已在保存后停止监听（配置里已关闭）"),
                Err(e) => eprintln!("聚合关闭后停止监听失败: {e}"),
            }
        }
        Ok(revision)
    })
    .await
    .map_err(|_| "保存配置任务中断")?
}

/// 保存后是否需要停掉运行中的入口：配置里已关闭、但进程还在跑。
fn should_stop_entry_on_save(entry_running: bool, enabled_now: bool) -> bool {
    entry_running && !enabled_now
}

#[tauri::command]
fn is_port_open(host: String, port: u16) -> bool {
    crate::port_open(&host, port)
}

/// 托盘菜单重建的签名（启用的服务 id + 名称 + 运行态）。
/// 状态轮询每 3s 调一次 rebuild_tray_menu，签名未变即直接返回，避免持续的系统 shell 调用。
static TRAY_SIG: Mutex<Option<String>> = Mutex::new(None);

/// children 表里的子进程是否还在跑（缺键 = 从未启动过 → false）。
fn child_running(
    children: &mut std::collections::HashMap<String, std::process::Child>,
    key: &str,
) -> bool {
    children
        .get_mut(key)
        .map(crate::proxy::is_alive)
        .unwrap_or(false)
}

///  托盘逐服务启停：按当前配置重建托盘菜单（含每服务 启动/停止 项）。
/// 由 get_status 轮询调用（唯一调用点）—— 面板打开期间保持菜单与运行态同步。
fn rebuild_tray_menu(app: &tauri::AppHandle) -> tauri::Result<()> {
    use tauri::menu::{MenuItem, PredefinedMenuItem, Submenu};
    let state = app.state::<AppState>();
    let cfg = read_config_value(&state).unwrap_or(serde_json::json!({}));
    let services = cfg
        .get("services")
        .and_then(|s| s.as_array())
        .cloned()
        .unwrap_or_default();
    let sig = {
        let mut children = state.children.lock().unwrap();
        let mut parts: Vec<String> = Vec::new();
        for s in &services {
            if !o2a_config::parse_service_enabled(s.get("enabled")) {
                continue;
            }
            let sid = s.get("id").and_then(|v| v.as_str()).unwrap_or("");
            if sid.is_empty() {
                continue;
            }
            let name = s.get("comment").and_then(|v| v.as_str()).unwrap_or("");
            let alive = child_running(&mut children, sid);
            parts.push(format!("{sid}\u{1}{name}\u{1}{alive}"));
        }
        // 聚合（统一入口）状态一并进签名：启停后托盘菜单即时重建
        if crate::proxy::entry_enabled(&state) {
            let port = crate::proxy::entry_port(&state);
            let alive = child_running(&mut children, crate::proxy::ENTRY_KEY);
            parts.push(format!(
                "{}\u{1}聚合 :{port}\u{1}{alive}",
                crate::proxy::ENTRY_KEY
            ));
        }
        parts.join("\u{2}")
    };
    {
        let mut last = TRAY_SIG.lock().unwrap();
        if last.as_deref() == Some(sig.as_str()) {
            return Ok(());
        }
        *last = Some(sig);
    }
    let panel_i = MenuItem::with_id(app, "panel", "打开面板", true, None::<&str>)?;
    let float_i = MenuItem::with_id(app, "float", "悬浮看板", true, None::<&str>)?;
    let start_all_i = MenuItem::with_id(app, "start_all", "启动全部代理", true, None::<&str>)?;
    let stop_all_i = MenuItem::with_id(app, "stop_all", "停止全部代理", true, None::<&str>)?;
    let proxy_sub = Submenu::with_id(app, "proxy", "代理", true)?;
    proxy_sub.append(&start_all_i)?;
    proxy_sub.append(&stop_all_i)?;
    proxy_sub.append(&PredefinedMenuItem::separator(app)?)?;
    for s in &services {
        let enabled = o2a_config::parse_service_enabled(s.get("enabled"));
        if !enabled {
            continue;
        }
        let sid = s
            .get("id")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        let name = s
            .get("comment")
            .and_then(|c| c.as_str())
            .unwrap_or("")
            .to_string();
        if sid.is_empty() {
            continue;
        }
        let running = {
            let mut children = state.children.lock().unwrap();
            child_running(&mut children, &sid)
        };
        let label = if running {
            format!("● 停止 {}", if name.is_empty() { &sid } else { &name })
        } else {
            format!("○ 启动 {}", if name.is_empty() { &sid } else { &name })
        };
        let id = format!("svc:toggle:{sid}");
        let item = MenuItem::with_id(app, id.as_str(), label.as_str(), true, None::<&str>)?;
        proxy_sub.append(&item)?;
    }
    // 统一入口（聚合）：一个端口 + 一份凭证，靠模型名选服务。启用后才出现在菜单里。
    if crate::proxy::entry_enabled(&state) {
        let port = crate::proxy::entry_port(&state);
        let running = crate::proxy::entry_running(&state);
        let label = if running {
            format!("● 停止 聚合 :{port}")
        } else {
            format!("○ 启动 聚合 :{port}")
        };
        let entry_item =
            MenuItem::with_id(app, "entry:toggle", label.as_str(), true, None::<&str>)?;
        proxy_sub.append(&entry_item)?;
    }
    let open_cfg_i = MenuItem::with_id(app, "open_cfg", "打开 config.json", true, None::<&str>)?;
    let quit_i = MenuItem::with_id(app, "quit", "退出", true, None::<&str>)?;
    let menu = tauri::menu::Menu::with_items(
        app,
        &[&panel_i, &float_i, &proxy_sub, &open_cfg_i, &quit_i],
    )?;
    if let Some(tray) = app.tray_by_id("main") {
        tray.set_menu(Some(menu))?;
    }
    Ok(())
}

///  热重载触发：对每个监听中的服务端口 POST /_reload（带接入凭证）。
/// 引擎收到后按 id diff 重载（原地生效/换端口重启）；失败保持旧配置。
fn reload_engine_impl(state: &AppState) -> Result<serde_json::Value, String> {
    let cfg = read_config_value(state)?;
    let top_token = cfg
        .get("auth_token")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    let services = cfg
        .get("services")
        .and_then(|s| s.as_array())
        .cloned()
        .unwrap_or_default();
    let mut reloaded = 0usize;
    let mut skipped = 0usize;
    let mut errors: Vec<String> = Vec::new();
    // 统一入口（聚合）也是桌面端托管的进程，必须一起重载：
    // 它装载全部参与服务并按模型名建路由表，光靠逐服务端口重载不会更新它。
    if crate::proxy::entry_enabled(state) && crate::proxy::entry_running(state) {
        let token = entry_token_or_top(&cfg, &top_token);
        // 端口候选：先是记住的真实端口（配置刚改端口时入口仍在旧端口），再配置端口。
        // 命中即记住，供之后的探活/额度查询继续使用。
        let mut done = false;
        let mut last_err = String::new();
        for cand in crate::proxy::entry_port_candidates(state) {
            let mut port = cand;
            if let Some(st) = fetch_task_status("127.0.0.1", cand, &token) {
                if let Some(p) = st.get("port").and_then(|v| v.as_u64()).filter(|p| *p > 0) {
                    port = p as u16;
                }
                crate::proxy::remember_entry_port(state, port);
            }
            let url = format!("http://127.0.0.1:{port}/_reload");
            let mut req = ureq::post(&url).timeout(Duration::from_secs(5));
            if !token.is_empty() {
                req = req.set("Authorization", &format!("Bearer {token}"));
            }
            match req.call() {
                Ok(resp) if resp.status() == 200 => {
                    crate::proxy::remember_entry_port(state, port);
                    reloaded += 1;
                    done = true;
                    break;
                }
                Ok(resp) => {
                    last_err = format!("聚合 :{port}: HTTP {}", resp.status());
                }
                Err(e) => {
                    last_err = format!("聚合 :{port} {e}");
                }
            }
        }
        if !done {
            skipped += 1;
            if !last_err.is_empty() {
                errors.push(last_err);
            }
        }
    }
    for s in &services {
        // 入口服务由上面的入口分支重载过了（同一进程、同一 /_reload），别重复发一次
        if s.get("kind").and_then(|k| k.as_str()) == Some("entry") {
            continue;
        }
        let host = s
            .get("listen_host")
            .and_then(|v| v.as_str())
            .unwrap_or("127.0.0.1")
            .to_string();
        let port = s
            .get("listen_address")
            .and_then(|v| v.as_u64().map(|n| n as u16))
            .or_else(|| {
                s.get("listen_address")
                    .and_then(|v| v.as_str())
                    .and_then(|x| x.parse().ok())
            })
            .unwrap_or(0);
        if port == 0 || !crate::port_open(&host, port) {
            continue; // 未运行的服务无需重载
        }
        let name = s
            .get("comment")
            .and_then(|c| c.as_str())
            .unwrap_or("")
            .to_string();
        let mut token = s
            .get("auth_token")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        if token.is_empty() {
            token = top_token.clone();
        }
        let url = format!("http://{host}:{port}/_reload");
        let mut req = ureq::post(&url).timeout(Duration::from_secs(3));
        if !token.is_empty() {
            req = req.set("Authorization", &format!("Bearer {token}"));
        }
        match req.call() {
            Ok(resp) if resp.status() == 200 => reloaded += 1,
            Ok(resp) => {
                let label = if name.is_empty() {
                    format!(":{port}")
                } else {
                    name.clone()
                };
                errors.push(format!("{}: HTTP {}", label, resp.status()));
            }
            Err(e) => {
                skipped += 1;
                errors.push(format!(":{} {e}", port));
            }
        }
    }
    Ok(serde_json::json!({"reloaded": reloaded, "skipped": skipped, "errors": errors}))
}

#[tauri::command]
async fn reload_engine(app: tauri::AppHandle) -> Result<serde_json::Value, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let state = app.state::<AppState>();
        reload_engine_impl(&state)
    })
    .await
    .map_err(|e| e.to_string())?
}

/// 把 `/_refresh_models` 的失败翻成用户能照着做的句子。
///
/// 旧引擎没有这条端点：未知 POST 落到聊天处理器解析 JSON，回 400 `invalid json`。
/// 若把 ureq 的 `Display` 原样塞进 toast（`http://127.0.0.1:11010/_refresh_models: status code 400`），
/// 用户看到的只是一条 URL —— 既看不出是版本错位，也不知道该做什么。
fn refresh_models_error(port: u16, status: u16, body: &str) -> String {
    let mut msg = format!("聚合 :{port} · 引擎 HTTP {status}");
    let detail = first_line(body);
    if !detail.is_empty() {
        msg.push('「');
        msg.push_str(&detail);
        msg.push('」');
    }
    if matches!(status, 400 | 404 | 405) {
        msg.push_str("——该引擎多半是旧版本（不认得 POST /_refresh_models）。面板与引擎必须同版本：请用当前源码重新构建并替换后再试");
    }
    msg
}

/// 响应体可能是一整段 JSON：只取首行并截断，避免撑爆 toast。
fn first_line(body: &str) -> String {
    let line = body.lines().next().unwrap_or("").trim();
    let total = line.chars().count();
    let mut out: String = line.chars().take(160).collect();
    if out.chars().count() < total {
        out.push('…');
    }
    out
}

/// 路由刷新使用磁盘配置。另一窗口修改了参与账号时，旧面板不得触发新账号的探测。
fn refresh_entry_models_impl(
    state: &AppState,
    expected_revision: &str,
) -> Result<serde_json::Value, String> {
    let cfg = merged_config(&config_store(state)?, true)?;
    if cfg["_o2aRevision"].as_str() != Some(expected_revision) {
        return Err("配置已被其他窗口修改，请重新读取配置后再刷新".into());
    }
    if !crate::proxy::entry_service(&cfg).is_some_and(|svc| svc["enabled"] == true) {
        return Err("聚合未启用：勾选「启用聚合」并保存后再刷新".to_string());
    }
    if !crate::proxy::entry_running(state) {
        return Err("聚合未在监听：先启动监听再刷新上游模型".to_string());
    }
    let top_token = cfg
        .get("auth_token")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    let token = entry_token_or_top(&cfg, &top_token);
    let mut last_err = String::new();
    for cand in crate::proxy::entry_port_candidates(state) {
        let mut port = cand;
        if let Some(st) = fetch_task_status("127.0.0.1", cand, &token) {
            if let Some(p) = st.get("port").and_then(|v| v.as_u64()).filter(|p| *p > 0) {
                port = p as u16;
            }
            crate::proxy::remember_entry_port(state, port);
        }
        let url = format!("http://127.0.0.1:{port}/_refresh_models");
        // 各账号并发拉上游，单个 5s 超时；这边给足 20s，别在慢账号上提前放弃
        let mut req = ureq::post(&url).timeout(Duration::from_secs(20));
        if !token.is_empty() {
            req = req.set("Authorization", &format!("Bearer {token}"));
        }
        match req.call() {
            Ok(resp) if resp.status() == 200 => {
                let names = resp
                    .into_string()
                    .ok()
                    .and_then(|body| serde_json::from_str::<serde_json::Value>(&body).ok())
                    .and_then(|v| v.get("names").and_then(|n| n.as_u64()))
                    .unwrap_or(0);
                crate::proxy::remember_entry_port(state, port);
                return Ok(serde_json::json!({"port": port, "names": names}));
            }
            Ok(resp) => {
                // 兜底：ureq 2 默认把 4xx/5xx 变成 `Err(Error::Status(..))`（见下面的分支），
                // 只有未来改用宽松模式时才会走到这里。
                let status = resp.status();
                let body = resp.into_string().unwrap_or_default();
                last_err = refresh_models_error(port, status, &body);
            }
            Err(e) => {
                last_err = match e {
                    ureq::Error::Status(status, resp) => {
                        let body = resp.into_string().unwrap_or_default();
                        refresh_models_error(port, status, &body)
                    }
                    other => format!("聚合 :{port} · {other}"),
                };
            }
        }
    }
    Err(if last_err.is_empty() {
        "聚合未在监听：找不到可用的入口端口".to_string()
    } else {
        last_err
    })
}

#[tauri::command]
async fn refresh_entry_models(
    app: tauri::AppHandle,
    expected_revision: String,
) -> Result<serde_json::Value, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let state = app.state::<AppState>();
        refresh_entry_models_impl(&state, &expected_revision)
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
async fn get_status(app: tauri::AppHandle) -> Result<serde_json::Value, String> {
    // 异步命令跑在 Tauri 线程池；内部含端口探测（200ms/服务超时），
    // 用 spawn_blocking 挪到阻塞线程池，避免占住异步运行时线程。
    let app_for_tray = app.clone();
    let out = tauri::async_runtime::spawn_blocking(move || {
        let state = app.state::<AppState>();
        get_status_impl(&state)
    })
    .await
    .map_err(|e| e.to_string())?;
    let out = out?;
    // 轮询后同步托盘逐服务菜单（运行态变化时托盘文案随之更新）
    let _ = rebuild_tray_menu(&app_for_tray);
    Ok(out)
}

/// get_status 的单服务快照：配置字段 + 受管子进程存活态。
/// 端口探测与 /status 请求都在锁外进行，故先把这些字段搬出来。
struct StatusRow {
    sid: String,
    name: String,
    enabled: bool,
    port: u16,
    host: String,
    mode: String,
    model: serde_json::Value,
    context_1m: serde_json::Value,
    token: String,
    child_alive: bool,
}

fn get_status_impl(state: &AppState) -> Result<serde_json::Value, String> {
    let cfg = read_config_value(state)?;
    let top_token = cfg
        .get("auth_token")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    let services = cfg
        .get("services")
        .cloned()
        .unwrap_or_else(|| serde_json::json!([]));
    // 锁内只取快照、随即放锁：端口探测（Windows 监听表 ~1ms，回退 connect 最坏 200ms）
    // 与 /status 请求（超时 800ms）都是阻塞 I/O，持锁探测会让启停/托盘排在锁后面。
    let rows: Vec<StatusRow> = {
        let mut children = state.children.lock().unwrap();
        let mut rows = Vec::new();
        for s in services
            .as_array()
            .map(|a| a.as_slice())
            .unwrap_or_default()
        {
            // 入口服务不在普通服务行里出现：它有下面单独派生的聚合行（带真实端口、
            // 任务快照与参与账号），否则状态列表/托盘/悬浮窗会同一实体出现两行。
            if s.get("kind").and_then(|k| k.as_str()) == Some("entry") {
                continue;
            }
            let mode = s.get("mode").and_then(|m| m.as_str()).unwrap_or("claude");
            if mode != "claude" && mode != "codex" && mode != "direct" && mode != "auto" {
                continue;
            }
            let sid = s
                .get("id")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            let name = s
                .get("comment")
                .and_then(|c| c.as_str())
                .unwrap_or("")
                .to_string();
            // 子进程表 key：桌面端以 id 启停；保留按 name 的兼容查找（兼容期内）
            let child_key: Option<&str> = if !sid.is_empty() && children.contains_key(&sid) {
                Some(sid.as_str())
            } else if children.contains_key(&name) {
                Some(name.as_str())
            } else {
                None
            };
            let child_alive = child_key
                .map(|k| child_running(&mut children, k))
                .unwrap_or(false);
            let mut token = s
                .get("auth_token")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            if token.is_empty() {
                token = top_token.clone();
            }
            rows.push(StatusRow {
                sid,
                name,
                enabled: o2a_config::parse_service_enabled(s.get("enabled")),
                port: s
                    .get("listen_address")
                    .and_then(|v| v.as_u64().map(|n| n as u16))
                    .or_else(|| {
                        s.get("listen_address")
                            .and_then(|v| v.as_str())
                            .and_then(|x| x.parse().ok())
                    })
                    .unwrap_or(0),
                host: s
                    .get("listen_host")
                    .and_then(|v| v.as_str())
                    .unwrap_or("127.0.0.1")
                    .to_string(),
                mode: mode.to_string(),
                model: s.get("model").cloned().unwrap_or(serde_json::Value::Null),
                context_1m: s
                    .get("context_1m")
                    .cloned()
                    .unwrap_or(serde_json::Value::Bool(false)),
                token,
                child_alive,
            });
        }
        rows
    };
    let mut out = Vec::with_capacity(rows.len());
    for r in rows {
        let running = r.child_alive || (r.port > 0 && port_open(&r.host, r.port));
        let mut svc = serde_json::json!({
            "id": r.sid,
            "name": r.name,
            "running": running,
            "enabled": r.enabled,
            "port": r.port,
            "host": r.host,
            "mode": r.mode,
            "model": r.model,
            "context_1m": r.context_1m,
        });
        // 服务在跑时探 /status 拿实时任务状态（active/last_finish 等）
        if running && r.port > 0 {
            if let Some(task) = fetch_task_status(&r.host, r.port, &r.token) {
                svc["task"] = task;
            }
        }
        out.push(svc);
    }
    // 入口按"服务形状"派生（services[] 里的 kind=entry 优先，否则由顶层 entry 块派生），
    // 下面所有字段都从这一份派生结果取，避免多处各自读配置造成口径漂移。
    let entry_svc = crate::proxy::entry_service(&cfg);
    let entry_enabled = entry_svc
        .as_ref()
        .and_then(|s| s.get("enabled").and_then(|v| v.as_bool()))
        .unwrap_or(false);
    let entry_configured_port = entry_svc
        .as_ref()
        .and_then(|s| s.get("listen_address").and_then(|p| p.as_u64()))
        .and_then(|p| u16::try_from(p).ok())
        .filter(|p| *p > 0)
        .unwrap_or(o2a_config::DEFAULT_ENTRY_PORT);
    let entry_port = entry_configured_port;
    // 聚合（统一入口）伪服务行：进入 services 列表，顶部运行列表 / 悬浮窗自动获得
    let entry_running = crate::proxy::entry_running(state);
    // 运行中先探一次 /status：拿真实监听端口与装载计数，之后一律以运行事实为准
    // （配置里的端口只在未运行时作为显示值）。
    let mut entry_task = serde_json::Value::Null;
    let mut entry_live_port = entry_port;
    if entry_running {
        let token = entry_token_or_top(&cfg, &top_token);
        // 逐个候选探活：先上次记住的真实端口（配置改端口后入口还在旧端口），
        // 再配置端口；探到即记住。
        for cand in crate::proxy::entry_port_candidates(state) {
            if let Some(task) = fetch_task_status("127.0.0.1", cand, &token) {
                if let Some(p) = task.get("port").and_then(|v| v.as_u64()).filter(|p| *p > 0) {
                    entry_live_port = p as u16;
                    crate::proxy::remember_entry_port(state, entry_live_port);
                } else {
                    entry_live_port = cand;
                    crate::proxy::remember_entry_port(state, cand);
                }
                entry_task = task.clone();
                break;
            }
        }
    }
    // 展示名/启用态/参与账号等都来自派生出的入口服务；`id` 仍用 ENTRY_KEY 作为
    // 前端选择键（聚合不是 services[] 里的一条时没有稳定位置），真实服务 id 另给 serviceId。
    let entry_comment = entry_svc
        .as_ref()
        .and_then(|s| s.get("comment").and_then(|v| v.as_str()))
        .filter(|s| !s.trim().is_empty())
        .unwrap_or("聚合")
        .to_string();
    let entry_service_id = entry_svc
        .as_ref()
        .and_then(|s| s.get("id").and_then(|v| v.as_str()))
        .filter(|s| !s.trim().is_empty())
        .unwrap_or(o2a_config::ENTRY_SERVICE_ID)
        .to_string();
    let mut entry_row = serde_json::json!({
        "id": crate::proxy::ENTRY_KEY,
        "serviceId": entry_service_id,
        "kind": "entry",
        "name": entry_comment,
        "running": entry_running,
        "enabled": entry_enabled,
        "port": entry_live_port,
        "host": "127.0.0.1",
        // 前端服务行与顶部标签按 listen_address 取端口（与真实服务同一字段），两处都给全
        "listen_address": entry_live_port,
        "listen_host": "127.0.0.1",
        "mode": "entry",
        "model": "按模型名路由",
        "comment": entry_comment,
        "isEntry": true,
    });
    // 任务快照（active / active_streams / 装载计数）：服务行与 entry 对象两处都给
    if !entry_task.is_null() {
        entry_row["task"] = entry_task.clone();
    }
    // 聚合成员（参与聚合的账号下、enabled 服务的显示名）：悬浮窗据此展示聚合实时调用
    let (entry_accounts, entry_members) = entry_membership(&cfg);
    entry_row["accounts"] = serde_json::json!(entry_accounts);
    entry_row["members"] = serde_json::json!(entry_members);
    // 聚合放在服务列表最前：与真实服务同列展示、同受状态条/悬浮窗驱动
    out.insert(0, entry_row);
    // 账号 id → 显示名：悬浮窗/预览要把记录的 account（id）显示成账号名，
    // 统计页拿的是配置快照，悬浮窗只有 status，所以这里带上一份轻量映射。
    let accounts_map: Vec<serde_json::Value> = cfg
        .get("accounts")
        .and_then(|v| v.as_array())
        .map(|list| {
            list.iter()
                .filter_map(|a| {
                    let id = a.get("id").and_then(|v| v.as_str()).unwrap_or("").trim();
                    if id.is_empty() {
                        return None;
                    }
                    let name = a.get("name").and_then(|v| v.as_str()).unwrap_or("").trim();
                    Some(serde_json::json!({
                        "id": id,
                        "name": if name.is_empty() { id } else { name }
                    }))
                })
                .collect()
        })
        .unwrap_or_default();
    Ok(serde_json::json!({
        "root": state.root.to_string_lossy().to_string(),
        "statsDir": stats_dir(state).to_string_lossy().to_string(),
        "services": out,
        // 账号 id → 显示名（悬浮窗实时调用按账号显示；聚合与全部视图共用）
        "accounts": accounts_map,
        "entry": {
            "enabled": entry_enabled,
            "id": entry_service_id,
            "kind": "entry",
            "name": entry_comment,
            // 运行中给真实端口，未运行给配置端口（前端展示与探测都以此为准）
            "port": entry_live_port,
            "configPort": entry_port,
            "running": entry_running,
            "accounts": serde_json::json!(entry_accounts),
            "members": serde_json::json!(entry_members),
            "task": entry_task,
        },
    }))
}

/// 入口接入凭证：从派生出的入口服务对象取（`services[]` 里的 `kind:"entry"` 优先，
/// 回退顶层 `entry` 块），为空才回退顶层 auth_token —— 与引擎 token_set 同源：
/// 入口服务自己的 auth_token 非空时它是唯一凭证。
/// 不能直接读 `cfg["entry"]`：保存会把顶层块折进 `services[]` 并删除，
/// 那样保存过一次后就永远只认顶层 token，给聚合页填过独立 token 的用户探活全部 401。
fn entry_token_or_top(cfg: &serde_json::Value, top_token: &str) -> String {
    crate::proxy::entry_service(cfg)
        .as_ref()
        .and_then(|s| s.get("auth_token"))
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|t| !t.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| top_token.to_string())
}

/// 聚合成员：参与账号的显示名 + 这些账号下 enabled 服务的显示名。聚合单位是账号，
/// 参与哪些账号由聚合页勾选（entry.accounts，空 = 全部）决定，与引擎 --entry-accounts 同口径。
/// 悬浮窗据此把「聚合」当作可观测目标（记录按真实服务记账）。
fn entry_membership(cfg: &serde_json::Value) -> (Vec<String>, Vec<String>) {
    let selected = crate::proxy::entry_selected_accounts(cfg);
    let configured = cfg
        .get("accounts")
        .and_then(|v| v.as_array())
        .into_iter()
        .flatten()
        .enumerate()
        .map(|(index, a)| {
            let id = a
                .get("id")
                .and_then(|v| v.as_str())
                .filter(|id| !id.is_empty())
                .map(str::to_owned)
                .unwrap_or_else(|| format!("acc-{}", index + 1));
            let name = a
                .get("name")
                .and_then(|v| v.as_str())
                .filter(|n| !n.trim().is_empty())
                .unwrap_or(&id)
                .to_string();
            (id, name)
        })
        .collect::<Vec<_>>();
    let ids = o2a_config::model::entry_member_ids(
        configured
            .iter()
            .map(|(id, name)| (id.as_str(), name.as_str())),
        &selected,
    );
    let mut accounts: Vec<String> = Vec::new();
    for (id, name) in configured {
        if ids.contains(&id) && !accounts.contains(&name) {
            accounts.push(name);
        }
    }
    let mut members: Vec<String> = Vec::new();
    if let Some(list) = cfg.get("services").and_then(|v| v.as_array()) {
        for svc in list {
            // 只认 accounts[] 里声明过、且参与聚合的账号：引擎按 --entry-accounts 过滤，
            // 引用了未知/未勾选账号的服务不会被传进去，这里也不列入，保持同一口径。
            let acc = svc.get("account").and_then(|v| v.as_str()).unwrap_or("");
            if !ids.contains(acc) {
                continue;
            }
            if !o2a_config::parse_service_enabled(svc.get("enabled")) {
                continue;
            }
            if let Some(c) = svc.get("comment").and_then(|v| v.as_str()) {
                if !c.is_empty() && !members.contains(&c.to_string()) {
                    members.push(c.to_string());
                }
            }
        }
    }
    (accounts, members)
}

#[tauri::command]
async fn start_service(app: tauri::AppHandle, name: String) -> Result<(), String> {
    // start_service 内部含进程 spawn，属阻塞操作，
    // spawn_blocking 挪到阻塞线程池，避免拖住主线程/异步运行时。
    // 启动失败不再从返回值同步回报：就绪/失败由监视线程发事件（proxy-start-failed / proxy-stopped），
    // 前端 PanelApp 监听后 toast + 刷新状态。
    let app2 = app.clone();
    let res = tauri::async_runtime::spawn_blocking(move || {
        let state = app2.state::<AppState>();
        proxy::start_service(&state, &name)
    })
    .await
    .map_err(|e| e.to_string())?;
    res?;
    update_tray_tooltip(&app);
    Ok(())
}

#[tauri::command]
async fn stop_service(app: tauri::AppHandle, name: String) -> Result<(), String> {
    // child.wait() 等待子进程退出，同样放阻塞线程池
    let app2 = app.clone();
    let res = tauri::async_runtime::spawn_blocking(move || {
        let state = app2.state::<AppState>();
        proxy::stop_service(&state, &name)
    })
    .await
    .map_err(|e| e.to_string())?;
    res?;
    update_tray_tooltip(&app);
    Ok(())
}

#[tauri::command]
async fn toggle_service(app: tauri::AppHandle, name: String) -> Result<(), String> {
    let app2 = app.clone();
    let res = tauri::async_runtime::spawn_blocking(move || {
        let state = app2.state::<AppState>();
        proxy::toggle_service(&state, &name)
    })
    .await
    .map_err(|e| e.to_string())?;
    res?;
    update_tray_tooltip(&app);
    Ok(())
}

/// 启动全部代理。仅供托盘菜单内部调用，不开放 IPC（前端走逐服务 start_service）。
async fn start_all(app: tauri::AppHandle) -> Result<(), String> {
    let app2 = app.clone();
    let res = tauri::async_runtime::spawn_blocking(move || {
        let state = app2.state::<AppState>();
        proxy::start_all(&state)
    })
    .await
    .map_err(|e| e.to_string())?;
    res?;
    update_tray_tooltip(&app);
    Ok(())
}

#[tauri::command]
async fn start_entry(app: tauri::AppHandle) -> Result<(), String> {
    let app2 = app.clone();
    let res = tauri::async_runtime::spawn_blocking(move || {
        let state = app2.state::<AppState>();
        crate::proxy::start_entry(&state)
    })
    .await
    .map_err(|e| e.to_string())?;
    res?;
    update_tray_tooltip(&app);
    Ok(())
}

#[tauri::command]
async fn stop_entry(app: tauri::AppHandle) -> Result<(), String> {
    let app2 = app.clone();
    let res = tauri::async_runtime::spawn_blocking(move || {
        let state = app2.state::<AppState>();
        crate::proxy::stop_entry(&state)
    })
    .await
    .map_err(|e| e.to_string())?;
    res?;
    update_tray_tooltip(&app);
    Ok(())
}

/// 停止全部代理。仅供托盘菜单内部调用，不开放 IPC。
async fn stop_all(app: tauri::AppHandle) -> Result<(), String> {
    let app2 = app.clone();
    let res = tauri::async_runtime::spawn_blocking(move || {
        let state = app2.state::<AppState>();
        proxy::stop_all(&state)
    })
    .await
    .map_err(|e| e.to_string())?;
    res?;
    update_tray_tooltip(&app);
    Ok(())
}

#[tauri::command]
async fn get_stats(
    app: tauri::AppHandle,
    service: String,
    range: Option<String>,
    start: Option<String>,
    end: Option<String>,
    model: Option<String>,
) -> Result<serde_json::Value, String> {
    // 全量读 jsonl + 按月重算费用较重，异步执行 + stats.rs 内部 TTL 缓存
    tauri::async_runtime::spawn_blocking(move || {
        let state = app.state::<AppState>();
        let svc_name = resolve_service_name(&state, &service);
        let r = range.as_deref().unwrap_or("today");
        let out = stats::get_stats(&stats::StatsQuery {
            dir: &stats_dir(&state),
            service: &svc_name,
            service_id: &service,
            primary: &primary_service(&state),
            range: r,
            start: start.as_deref(),
            end: end.as_deref(),
            model: model.as_deref().unwrap_or(""),
        });
        out
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
async fn get_daily(
    app: tauri::AppHandle,
    service: String,
    start: String,
    end: String,
    model: Option<String>,
) -> Result<serde_json::Value, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let state = app.state::<AppState>();
        let svc_name = resolve_service_name(&state, &service);
        stats::get_daily(
            &stats_dir(&state),
            &svc_name,
            &service,
            &primary_service(&state),
            &start,
            &end,
            model.as_deref().unwrap_or(""),
        )
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
async fn get_live(
    app: tauri::AppHandle,
    service: String,
    model: Option<String>,
) -> Result<serde_json::Value, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let state = app.state::<AppState>();
        let svc_name = resolve_service_name(&state, &service);
        stats::get_live(
            &stats_dir(&state),
            &svc_name,
            &service,
            &primary_service(&state),
            model.as_deref().unwrap_or(""),
        )
    })
    .await
    .map_err(|e| e.to_string())?
}

fn models_url(base: &str) -> Option<String> {
    // 与旧版 Electron 客户端一致：去掉 /chat/completions 后请求 /models
    let mut u = base.trim().trim_end_matches('/').to_string();
    if u.is_empty() {
        return None;
    }
    if let Some(stripped) = u.strip_suffix("/chat/completions") {
        u = stripped.to_string();
    }
    Some(format!("{u}/models"))
}

// ---------------------------------------------------------------------------
//  端隔离：额度只存在引擎一份实现，桌面端仅转发 + 缓存（不重写适配逻辑）。
// 引擎侧自带 60s TTL；桌面端再加一层多槽缓存（按账号和配置摘要隔离），避免多窗口
// 交替轮询互相顶掉（对齐多槽缓存方向）。
// ---------------------------------------------------------------------------
static QUOTA_CACHE: std::sync::Mutex<
    Option<std::collections::HashMap<String, (std::time::Instant, serde_json::Value)>>,
> = std::sync::Mutex::new(None);
const QUOTA_CACHE_TTL_SECS: u64 = 60;
const QUOTA_CACHE_MAX: usize = 32;

fn quota_cache_get(key: &str) -> Option<serde_json::Value> {
    let guard = QUOTA_CACHE.lock().unwrap();
    let map = guard.as_ref()?;
    let (ts, value) = map.get(key)?;
    if ts.elapsed() < Duration::from_secs(QUOTA_CACHE_TTL_SECS) {
        return Some(value.clone());
    }
    None
}

fn quota_cache_stale(key: &str) -> Option<serde_json::Value> {
    let guard = QUOTA_CACHE.lock().unwrap();
    let map = guard.as_ref()?;
    let (_, value) = map.get(key)?;
    let mut v = value.clone();
    v["stale"] = serde_json::json!(true);
    Some(v)
}

fn quota_cache_set(key: &str, value: serde_json::Value) {
    let mut guard = QUOTA_CACHE.lock().unwrap();
    let map = guard.get_or_insert_with(std::collections::HashMap::new);
    if map.len() >= QUOTA_CACHE_MAX && !map.contains_key(key) {
        // 淘汰最旧条目
        if let Some(oldest) = map
            .iter()
            .min_by_key(|(_, (t, _))| *t)
            .map(|(k, _)| k.clone())
        {
            map.remove(&oldest);
        }
    }
    map.insert(key.to_string(), (std::time::Instant::now(), value));
}

fn quota_cache_key(cfg: &serde_json::Value, account: &str) -> String {
    use sha2::{Digest, Sha256};
    // 旧版配置可能只在服务内定义账号，保留这条回退路径。
    let source = cfg["accounts"]
        .as_array()
        .and_then(|rows| rows.iter().find(|row| row["id"].as_str() == Some(account)))
        .unwrap_or(cfg);
    let bytes = serde_json::to_vec(&(account, source, &cfg["cache_stats_dir"]))
        .expect("quota configuration is JSON");
    format!("{:x}", Sha256::digest(bytes))
}

/// 取某账号的额度快照：找该账号绑定的运行中服务的端口 → 引擎 GET /quota。
/// 无运行中的引擎 → 返回错误（前端隐藏额度卡，不影响其他渲染）。
fn get_quota_impl(
    state: &AppState,
    account: &str,
    force: bool,
) -> Result<serde_json::Value, String> {
    if account.is_empty() {
        return Err("账号未指定".into());
    }
    let cfg = read_config_value(state)?;
    let key = quota_cache_key(&cfg, account);
    if !force {
        if let Some(v) = quota_cache_get(&key) {
            return Ok(v);
        }
    }
    let top_token = cfg
        .get("auth_token")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    let services = cfg
        .get("services")
        .and_then(|s| s.as_array())
        .cloned()
        .unwrap_or_default();
    // 目标账号绑定的服务优先，其次任意运行中的服务（引擎进程可查任意账号）
    let mut candidates: Vec<(String, u16, String)> = Vec::new();
    // 统一入口（聚合）兜底候选：/quota 是账号维度、与当前服务无关，入口端口一样能查。
    // 「仅入口」模式（所有服务都停着，只有聚合在跑）下这是唯一可用候选。
    if crate::proxy::entry_enabled(state) && crate::proxy::entry_running(state) {
        let token = entry_token_or_top(&cfg, &top_token);
        // 同热重载：按"记住的真实端口 → 配置端口"依次尝试（两者可能短暂分叉）
        for cand in crate::proxy::entry_port_candidates(state) {
            let mut port = cand;
            if let Some(st) = fetch_task_status("127.0.0.1", cand, &token) {
                if let Some(p) = st.get("port").and_then(|v| v.as_u64()).filter(|p| *p > 0) {
                    port = p as u16;
                }
                crate::proxy::remember_entry_port(state, port);
            }
            candidates.push(("127.0.0.1".to_string(), port, token.clone()));
        }
    }
    for s in &services {
        let acc = s.get("account").and_then(|v| v.as_str()).unwrap_or("");
        let sid = s.get("id").and_then(|v| v.as_str()).unwrap_or("");
        let bound = acc == account || sid == account;
        let host = s
            .get("listen_host")
            .and_then(|v| v.as_str())
            .unwrap_or("127.0.0.1")
            .to_string();
        let port = s
            .get("listen_address")
            .and_then(|v| v.as_u64().map(|n| n as u16))
            .or_else(|| {
                s.get("listen_address")
                    .and_then(|v| v.as_str())
                    .and_then(|x| x.parse().ok())
            })
            .unwrap_or(0);
        if port == 0 {
            continue;
        }
        let mut token = s
            .get("auth_token")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        if token.is_empty() {
            token = top_token.clone();
        }
        if bound {
            candidates.insert(0, (host, port, token));
        } else {
            candidates.push((host, port, token));
        }
    }
    for (host, port, token) in candidates {
        if !crate::port_open(&host, port) {
            continue;
        }
        let url = format!("http://{host}:{port}/quota?account={account}");
        let mut req = ureq::get(&url).timeout(Duration::from_secs(2));
        if !token.is_empty() {
            req = req.set("Authorization", &format!("Bearer {token}"));
        }
        if let Ok(resp) = req.call() {
            if let Ok(s) = resp.into_string() {
                if let Ok(v) = serde_json::from_str::<serde_json::Value>(&s) {
                    if v.get("error").is_none() {
                        quota_cache_set(&key, v.clone());
                        return Ok(v);
                    }
                }
            }
        }
    }
    // 全部失败：返回过期缓存并标 stale（降级展示），否则报错
    if let Some(v) = quota_cache_stale(&key) {
        return Ok(v);
    }
    Err("额度不可用（引擎未运行或端口不可达）".into())
}

#[tauri::command]
async fn get_quota(
    app: tauri::AppHandle,
    account: String,
    force: bool,
) -> Result<serde_json::Value, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let state = app.state::<AppState>();
        get_quota_impl(&state, &account, force)
    })
    .await
    .map_err(|e| e.to_string())?
}

fn fetch_models_impl(base_url: &str, api_key: &str) -> Result<serde_json::Value, String> {
    let Some(url) = models_url(base_url) else {
        return Ok(serde_json::json!({"ok": false, "error": "API 地址为空"}));
    };
    let mut req = ureq::get(&url).timeout(Duration::from_secs(8));
    let key = api_key.trim();
    if !key.is_empty() {
        req = req.set("Authorization", &format!("Bearer {key}"));
    }
    match req.call() {
        Ok(resp) => {
            use std::io::Read;
            let mut body = Vec::new();
            const MAX_MODELS_RESPONSE: u64 = 4 * 1024 * 1024;
            resp.into_reader()
                .take(MAX_MODELS_RESPONSE + 1)
                .read_to_end(&mut body)
                .map_err(|_| "无法读取模型列表")?;
            if body.len() as u64 > MAX_MODELS_RESPONSE {
                return Err("模型列表响应过大".into());
            }
            let j: serde_json::Value =
                serde_json::from_slice(&body).map_err(|_| "模型列表格式无效")?;
            let arr = if j.is_array() {
                j.as_array().cloned().unwrap_or_default()
            } else if let Some(d) = j.get("data").and_then(|v| v.as_array()) {
                d.clone()
            } else if let Some(m) = j.get("models").and_then(|v| v.as_array()) {
                m.clone()
            } else {
                Vec::new()
            };
            let mut seen = std::collections::HashSet::new();
            let mut ids: Vec<String> = Vec::new();
            for m in arr {
                let id = if m.is_string() {
                    m.as_str().map(String::from)
                } else {
                    m.get("id")
                        .and_then(|v| v.as_str())
                        .map(String::from)
                        .or_else(|| m.get("name").and_then(|v| v.as_str()).map(String::from))
                };
                if let Some(id) = id {
                    let id = id.trim().to_string();
                    if !id.is_empty() && seen.insert(id.clone()) {
                        ids.push(id);
                    }
                }
            }
            ids.sort();
            if ids.is_empty() {
                return Ok(serde_json::json!({
                    "ok": false,
                    "error": "接口返回了空模型列表"
                }));
            }
            Ok(serde_json::json!({"ok": true, "models": ids}))
        }
        Err(ureq::Error::Status(code, _)) => {
            Ok(serde_json::json!({"ok": false, "error": format!("HTTP {code}")}))
        }
        Err(_) => {
            Ok(serde_json::json!({"ok": false, "error": "模型接口不可达，请检查网络和端点设置"}))
        }
    }
}

#[tauri::command]
async fn fetch_models(base_url: String, api_key: String) -> Result<serde_json::Value, String> {
    // ureq 同步 HTTP（8s 超时）放阻塞线程池，端点不可达时不再冻结 UI
    tauri::async_runtime::spawn_blocking(move || fetch_models_impl(&base_url, &api_key))
        .await
        .map_err(|e| e.to_string())?
}

#[cfg(test)]
mod tests;

/// 日志视图：列出 logs/ 下的日志文件，并可选读取其中一个的尾部。
///
/// 面板原来只能「打开 config.json」，出问题时用户得自己去资源管理器翻 logs/。
/// 这里把「有哪些日志 / 最新几行是什么」直接送到前端；`name` 为空时只列目录。
/// 读取上限 256 KB 且从中间截断时对齐到 UTF-8 边界，避免返回半个汉字。
#[tauri::command]
fn read_proxy_log(
    state: State<'_, AppState>,
    name: Option<String>,
    max_bytes: Option<usize>,
) -> Result<serde_json::Value, String> {
    log_snapshot(&logs_dir(&state), name, max_bytes)
}

fn log_snapshot(
    dir: &Path,
    name: Option<String>,
    max_bytes: Option<usize>,
) -> Result<serde_json::Value, String> {
    use std::io::{Read, Seek, SeekFrom};
    let mut files = Vec::new();
    match std::fs::symlink_metadata(dir) {
        Ok(meta) if !meta.is_dir() => return Err("日志目录无效".into()),
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
            return Err("无法检查日志目录权限".into())
        }
        _ => {}
    }
    if dir.exists() {
        for e in std::fs::read_dir(dir).map_err(|_| "无法列出日志")? {
            let e = e.map_err(|_| "无法读取日志信息")?;
            let Ok(filename) = e.file_name().into_string() else {
                continue;
            };
            let base = filename.strip_suffix(".1").unwrap_or(&filename);
            if !base.starts_with("proxy_")
                || !base.ends_with(".log")
                || base.contains(['/', '\\', ':'])
                || base.contains("..")
            {
                continue;
            }
            let Ok(md) = e.metadata() else { continue };
            if !md.is_file() {
                continue;
            }
            #[cfg(unix)]
            {
                use std::os::unix::fs::MetadataExt;
                if md.nlink() != 1 {
                    continue;
                }
            }
            let modified = md
                .modified()
                .ok()
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .map(|d| d.as_millis() as u64)
                .unwrap_or(0);
            files.push(serde_json::json!({
                "name": e.file_name().to_string_lossy(),
                "size": md.len(),
                "modified": modified,
            }));
        }
    }
    files.sort_by(|a, b| {
        b["modified"]
            .as_u64()
            .unwrap_or(0)
            .cmp(&a["modified"].as_u64().unwrap_or(0))
    });
    let mut out = serde_json::json!({
        "dir": dir.to_string_lossy(),
        "files": files,
    });
    if let Some(n) = name.filter(|n| !n.trim().is_empty()) {
        if !out["files"]
            .as_array()
            .is_some_and(|items| items.iter().any(|f| f["name"] == n))
        {
            return Err("日志不存在或文件类型不受支持".into());
        }
        let path = dir.join(&n);
        let mut file = std::fs::File::open(&path).map_err(|_| "无法打开日志")?;
        let meta = file.metadata().map_err(|_| "无法读取日志信息")?;
        let current = std::fs::symlink_metadata(&path).map_err(|_| "日志已轮转，请刷新")?;
        if !current.is_file() || !meta.is_file() {
            return Err("日志文件无效".into());
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            if current.ino() != meta.ino() || current.dev() != meta.dev() || meta.nlink() != 1 {
                return Err("日志已轮转，请刷新".into());
            }
        }
        let cap = max_bytes.unwrap_or(256 * 1024).clamp(4096, 256 * 1024) as u64;
        let offset = meta.len().saturating_sub(cap);
        let truncated = offset > 0;
        file.seek(SeekFrom::Start(offset))
            .map_err(|_| "日志定位失败")?;
        let mut bytes = Vec::new();
        file.take(cap)
            .read_to_end(&mut bytes)
            .map_err(|_| "日志读取失败")?;
        // Never show a partial line whose credential marker might have been cut off.
        let text: String = String::from_utf8_lossy(&bytes)
            .split_inclusive('\n')
            .skip(usize::from(truncated))
            .map(logsetup::safe_line)
            .collect();
        out["name"] = serde_json::json!(n);
        out["text"] = serde_json::json!(text);
        out["truncated"] = serde_json::json!(truncated);
    }
    Ok(out)
}

#[tauri::command]
fn open_config_file(state: State<'_, AppState>) -> Result<(), String> {
    let p = config_path(&state);
    let _store = config_store(&state)?;
    if !p.try_exists().map_err(|e| e.to_string())? {
        // 首次创建也走原子替换：用户可能正好同时点开外部编辑器，
        // 截断写会让它读到半截内容（内容虽小，口径统一更重要）。
        let tmp = stage_atomic(&p, "{}\n")?;
        commit_atomic(&p, &tmp)?;
    }
    open_path(&p)
}

/// 通知前端面板可见性：隐藏时前端暂停轮询，避免空转与卡顿。
fn emit_panel_visible(app: &tauri::AppHandle, visible: bool) {
    let _ = app.emit("panel-visible", visible);
}

/// 查询当前生效的配置文件位置（用于 UI 展示与编辑）。
#[tauri::command]
fn get_config_location(state: State<'_, AppState>) -> serde_json::Value {
    location_info(&state)
}

/// 当前生效位置信息：统一位置 + 六类文件的实际路径 + 来源。
/// `source`：env（O2A_ROOT/O2A_CONFIG 等环境变量）> settings（UI 保存的统一位置）
/// > green（绿色版持久目录）> default（引擎根/项目根）。
fn location_info(state: &AppState) -> serde_json::Value {
    let saved_root = saved_root_override(&state.settings_file);
    let legacy_config = saved_config_override(&state.settings_file);
    // O2A_ROOT 是整体覆盖（统一位置本身），此时 UI 设置完全无效 → 锁定卡片
    let env_locked = std::env::var_os("O2A_ROOT")
        .map(|v| !v.is_empty())
        .unwrap_or(false);
    // 其余环境变量只覆盖单项（config / auth / 定价 / 套餐 / 统计），提示但不锁定
    let env_overrides: Vec<&str> = [
        "O2A_CONFIG",
        "O2A_AUTH",
        "O2A_PRICING",
        "O2A_PLANS",
        "CACHE_STATS_DIR",
    ]
    .into_iter()
    .filter(|k| std::env::var_os(k).map(|v| !v.is_empty()).unwrap_or(false))
    .collect();
    let source = if env_locked {
        "env"
    } else if saved_root.is_some() || legacy_config.is_some() {
        "settings"
    } else if state.persistent_config {
        "green"
    } else {
        "default"
    };
    let base = base_dir(state);
    serde_json::json!({
        "base": base,
        "config": config_path(state),
        "auth": auth_path(state),
        "pricing": pricing_path(state),
        "plans": plans_path(state),
        "stats": stats_dir(state),
        "logs": logs_dir(state),
        "source": source,
        "envLocked": env_locked,
        "envOverrides": env_overrides,
        "saved": saved_root.or(legacy_config),
        "settings_file": state.settings_file,
    })
}

/// UI 保存统一位置；path 为空串 = 恢复默认。
/// path 可以是目录（推荐），也可以是 config.json 文件路径 —— 后者取所在目录作为统一位置。
/// 返回保存后生效的位置信息（同 get_config_location）。
#[tauri::command]
fn set_config_location(
    state: State<'_, AppState>,
    path: String,
) -> Result<serde_json::Value, String> {
    let raw = path.trim().to_string();

    // 读旧设置（文件可能不存在），保持其他字段
    let mut v = std::fs::read_to_string(&state.settings_file)
        .ok()
        .and_then(|s| serde_json::from_str::<serde_json::Value>(&s).ok())
        .unwrap_or_else(|| serde_json::json!({}));

    if raw.is_empty() {
        // 恢复默认：移除 override，重新走环境变量 / 引擎根
        if let Some(obj) = v.as_object_mut() {
            obj.remove("root");
            obj.remove("config");
        }
    } else {
        let loc = PathBuf::from(&raw);
        // 目录 → 目录本身；文件（如 .../config.json）→ 所在目录
        let base = if loc.is_dir() {
            loc.clone()
        } else {
            loc.parent().map(|p| p.to_path_buf()).unwrap_or_default()
        };
        if base.as_os_str().is_empty() || !base.is_dir() {
            return Err(format!("目录不存在: {}", base.display()));
        }
        if !base.join("config.json").exists() {
            // 允许首次创建，仅提示（位置仍生效）
            // 目录写权限不可用时后续保存配置会报错，这里能提前发现
            let probe = base.join(".o2a-write-test");
            match std::fs::write(&probe, b"") {
                Ok(()) => {
                    let _ = std::fs::remove_file(&probe);
                }
                Err(e) => return Err(format!("目录不可写: {} ({e})", base.display())),
            }
        }
        if let Some(obj) = v.as_object_mut() {
            // 统一位置：同时清掉旧版「config 文件位置」覆盖，避免它抢优先级
            obj.remove("config");
            obj.insert(
                "root".into(),
                serde_json::Value::String(base.to_string_lossy().to_string()),
            );
            obj.insert(
                "_readme".into(),
                serde_json::Value::String(
                    "由 o2a-proxy 桌面端写入：统一位置目录（config.json / auth.json / pricing.json / plans.json / cache_stats / logs 均在此目录下；环境变量 O2A_ROOT 等优先级更高）".into(),
                ),
            );
        }
    }

    if let Some(parent) = state.settings_file.parent() {
        std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    save_settings_file(&state.settings_file, &v)?;

    Ok(location_info(&state))
}

/// 通知前端悬浮窗可见性（按窗口 label）：隐藏时暂停轮询。
fn emit_float_visible(app: &tauri::AppHandle, label: &str, visible: bool) {
    let _ = app.emit(
        "float-visible",
        serde_json::json!({ "label": label, "visible": visible }),
    );
}

#[tauri::command]
fn toggle_panel(app: tauri::AppHandle) -> Result<bool, String> {
    if let Some(w) = app.get_webview_window("panel") {
        let visible = w.is_visible().map_err(|e| e.to_string())?;
        if visible {
            w.hide().map_err(|e| e.to_string())?;
        } else {
            // 定位是「锦上添花」，失败不能阻断显示：position_panel 内部会调
            // outer_size()/current_monitor()/scale_factor() 这类 getter，
            // 极端时机（事件循环尚未就绪）会返回 FailedToReceiveMessage。
            // 以前这里用 `?` 直接返回错误，于是热键唤出时面板「该显示却显示不出来」。
            if let Err(e) = position_panel(&app, &w) {
                log::warn!("面板定位失败（忽略，仍然显示）: {e}");
            }
            mark_panel_shown();
            w.show().map_err(|e| e.to_string())?;
            w.set_focus().map_err(|e| e.to_string())?;
        }
        emit_panel_visible(&app, !visible);
        Ok(!visible)
    } else {
        Err("panel window missing".into())
    }
}

#[tauri::command]
fn hide_panel(app: tauri::AppHandle) -> Result<(), String> {
    if let Some(w) = app.get_webview_window("panel") {
        w.hide().map_err(|e| e.to_string())?;
    }
    emit_panel_visible(&app, false);
    Ok(())
}

/// 全平台统一：单共享悬浮窗。
/// 切到不同服务 → 保持打开、只换内容（float-switch 事件驱动前端切换）；
/// 切到同一服务 → 开关（toggle）语义。透明 WebView2 无法运行时创建
/// （会卡死事件循环，已验证），只能在 setup 预创建 1 个共享窗口；
/// 统一后 macOS/Linux 也走同一套单窗逻辑。
fn toggle_float_shared(app: &tauri::AppHandle, service: &str) -> Result<bool, String> {
    let label = "float";
    let Some(w) = app.get_webview_window(label) else {
        // 兜底：正常不会走到（setup 已预创建共享悬浮窗）
        let w = create_float_window(app, label, service).map_err(|e| e.to_string())?;
        w.show().map_err(|e| e.to_string())?;
        ensure_on_screen(&w);
        w.set_focus().map_err(|e| e.to_string())?;
        emit_float_visible(app, label, true);
        return Ok(true);
    };
    let state = app.state::<AppState>();
    let mut cur = state.shared_float.lock().unwrap();
    let is_visible = w.is_visible().map_err(|e| e.to_string())?;
    if service == cur.as_str() {
        // 同一服务：开关
        if is_visible {
            w.hide().map_err(|e| e.to_string())?;
            *cur = String::new(); // 关闭后重置为默认（全部视图），重开不再停留旧服务
            emit_float_visible(app, label, false);
            return Ok(false);
        }
        w.show().map_err(|e| e.to_string())?;
        ensure_on_screen(&w);
        w.set_focus().map_err(|e| e.to_string())?;
        emit_float_visible(app, label, true);
        return Ok(true);
    }
    // 不同服务：切换显示，保持打开（窗口内直接切换，不先关再开）
    *cur = service.to_string();
    drop(cur);
    let _ = app.emit(
        "float-switch",
        serde_json::json!({ "label": label, "service": service }),
    );
    if !is_visible {
        w.show().map_err(|e| e.to_string())?;
        ensure_on_screen(&w);
    }
    w.set_focus().map_err(|e| e.to_string())?;
    emit_float_visible(app, label, true);
    Ok(true)
}

/// 窗口若完全落在所有显示器工作区之外（拔掉副屏/历史位置失效/被拖出屏幕），
/// show 之后用户既看不见也点不到，表现为「点击悬浮没反应、窗口找不到」。
/// 检测到完全离屏时拉回居中。
fn ensure_on_screen(w: &tauri::WebviewWindow) {
    let Ok(pos) = w.outer_position() else { return };
    let Ok(size) = w.outer_size() else { return };
    let Ok(monitors) = w.available_monitors() else {
        return;
    };
    let (x, y, rw, rh) = (pos.x, pos.y, size.width as i32, size.height as i32);
    // 与任一工作区至少有 60×60 的可见交集才算「找得到」
    let inside = monitors.iter().any(|m| {
        let wa = m.work_area();
        let (mx, my) = (wa.position.x, wa.position.y);
        let (mw, mh) = (wa.size.width as i32, wa.size.height as i32);
        x + rw > mx + 60 && x < mx + mw - 60 && y + rh > my + 60 && y < my + mh - 60
    });
    if !inside {
        let _ = w.center();
    }
}

// macOS/Linux 旧实现（每服务独立窗口）已移除：需求统一为单共享悬浮窗，
// 全平台都走 toggle_float_shared。
// 仅供托盘菜单与全局快捷键内部调用，不开放 IPC（前端切悬浮窗走 toggle_float_for）。
fn toggle_float(app: tauri::AppHandle) -> Result<bool, String> {
    // 全部视图（托盘入口）
    toggle_float_shared(&app, "")
}

// 创建悬浮窗（全平台统一预创建 1 个共享窗口，label 固定为 "float"）。
// 必须在 setup 阶段（事件循环启动前）创建：运行时动态创建透明 WebView2
// 窗口，其 wait_with_pump 消息泵会与主事件循环的 GetMessage 竞争，导致
// 初始化回调丢失 —— 表现为窗口空白、应用事件循环卡死（后续命令与退出均
// 失效，已实测验证）。macOS/Linux 的 WKWebView/WebKitGTK 虽无此问题，
// 但统一逻辑后也一并预创建，保持行为一致。
// 创建时 URL 带 service（初始显示的服务）与 label（事件过滤）。
fn create_float_window(
    app: &tauri::AppHandle,
    label: &str,
    service: &str,
) -> Result<tauri::WebviewWindow, tauri::Error> {
    let url = if service.is_empty() {
        format!("index.html#/float?label={}", urlenc(label))
    } else {
        format!(
            "index.html#/float?service={}&label={}",
            urlenc(service),
            urlenc(label)
        )
    };
    let w = WebviewWindowBuilder::new(app, label, WebviewUrl::App(url.into()))
        .title("o2a-proxy 悬浮看板")
        .inner_size(434.0, 234.0)
        .min_inner_size(300.0, 170.0)
        .resizable(true)
        .decorations(false)
        .transparent(true)
        .always_on_top(true)
        .skip_taskbar(true)
        .visible(false)
        // macOS 默认 acceptsFirstMouse=false：首次点击只会激活窗口而不会传递，
        // 导致必须先点一次聚焦才能拖动。设为 true 后首次点击即可直接拖动。
        .accept_first_mouse(true)
        .build()?;
    w.on_window_event(hide_on_close(app.clone(), label.to_string()));
    Ok(w)
}

fn urlenc(s: &str) -> String {
    let mut out = String::new();
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{:02X}", b));
        }
    }
    out
}

#[tauri::command]
fn toggle_float_for(app: tauri::AppHandle, service: String) -> Result<bool, String> {
    // 面板"悬浮"按钮：当前选中服务（空串=全部）
    toggle_float_shared(&app, &service)
}

/// 恢复悬浮窗尺寸（用户上次缩放记忆，前端 localStorage 持久化）
#[tauri::command]
fn set_float_size(app: tauri::AppHandle, width: f64, height: f64) -> Result<(), String> {
    if let Some(w) = app.get_webview_window("float") {
        w.set_size(tauri::LogicalSize::new(width.max(300.0), height.max(170.0)))
            .map_err(|e| e.to_string())?;
    }
    Ok(())
}

/// 托盘 tooltip 动态状态：桌面端托管的运行中服务数（聚合入口不计入服务数）。
/// children 仅含桌面端启动的子进程；外部启动的引擎进程不统计（仅作提示）。
fn update_tray_tooltip(app: &tauri::AppHandle) {
    if let Some(tray) = app.tray_by_id("main") {
        let state = app.state::<AppState>();
        let guard = state.children.lock().unwrap();
        let entry = guard.get(crate::proxy::ENTRY_KEY).is_some();
        let running = guard
            .keys()
            .filter(|k| *k != crate::proxy::ENTRY_KEY)
            .count();
        drop(guard);
        let suffix = if entry { " · 聚合入口已开" } else { "" };
        let _ = tray.set_tooltip(Some(format!(
            "o2a-proxy · {} 个服务运行中{suffix}",
            running
        )));
    }
}
/// 托盘注册失败时的可读诊断：把自身与 explorer 的完整性级别一起打出来。
///
/// Windows 用「用户 IL 与可执行文件 IL 的较小者」创建进程，而 `Shell_NotifyIconW`
/// 是一次向 explorer 的跨进程调用，低 IL 进程的请求会被 UIPI 静默丢弃；tray-icon
/// 又把这个失败吞掉（只留注释，见 `mod.rs:153`），所以必须自己把两边 IL 摆出来，
/// 否则日志里只有一句「没出现在通知区域」，仍然查不出所以然。
#[cfg(target_os = "windows")]
fn report_tray_registration_failure() {
    let own = std::process::id();
    let own_rid = process_integrity_rid(own);
    let shell_rid = shell_integrity_rid();
    let name = |rid: Option<u32>| match rid {
        Some(rid) => format!("{}(S-1-16-{rid})", integrity_name(rid)),
        None => "读取失败".to_string(),
    };
    let mismatch = matches!((own_rid, shell_rid), (Some(a), Some(b)) if a < b);
    log::warn!(
        "托盘图标未出现在通知区域（NIM_ADD 未生效）。本进程完整性={}，explorer={}{}",
        name(own_rid),
        name(shell_rid),
        if mismatch {
            "。完整性级别低于 explorer，Shell_NotifyIcon 会被 UIPI 丢弃：\
             用 `desktop/scripts/fix-integrity-label.ps1 -Report` 查看可执行文件\
             及其目录是否带 Medium 完整性标签（icacls <path> 也能看到 \
             `Mandatory Label\\Medium Mandatory Level`），清除后重启应用即可恢复。"
        } else {
            "。两边完整性级别一致，请检查任务栏资源管理器（explorer.exe）是否异常，\
             必要时重启 explorer 后重试。"
        }
    );
}

#[tauri::command]
fn quit_app(app: tauri::AppHandle) {
    app.exit(0);
}

// ---------------------------------------------------------------------------
// App entry
// ---------------------------------------------------------------------------

fn hide_on_close(app: tauri::AppHandle, label: String) -> impl Fn(&WindowEvent) + Send + 'static {
    move |event| {
        if let WindowEvent::CloseRequested { api, .. } = event {
            if let Some(w) = app.get_webview_window(label.as_str()) {
                let _ = w.hide();
            }
            emit_float_visible(&app, &label, false);
            api.prevent_close();
        }
    }
}

/// 面板「刚被程序化显示」的守卫时间戳（毫秒，unix epoch）。
///
/// 背景：`panel_events` 里 `Focused(false)` 会立刻 hide 面板（托盘弹层语义）。
/// 但 Windows 有前台锁（foreground lock）：双击 exe 启动时本进程不是前台进程，
/// `set_focus()` 只能让任务栏闪一下，抢不到前台 → 面板 show 后 **1ms 内**就收到
/// `Focused(false)`，被这条逻辑当场 hide 掉。用户看到的就是「双击后什么都没有」。
/// 因此程序化 show 之后给一个宽限期，期内忽略失焦自动收起。
static PANEL_SHOW_GUARD_MS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
const PANEL_SHOW_GUARD: u64 = 1500;

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// 标记「刚刚程序化显示过面板」，用于 `Focused(false)` 的宽限期判断。
fn mark_panel_shown() {
    PANEL_SHOW_GUARD_MS.store(now_ms(), std::sync::atomic::Ordering::Relaxed);
}

fn panel_show_guarded() -> bool {
    let shown = PANEL_SHOW_GUARD_MS.load(std::sync::atomic::Ordering::Relaxed);
    shown != 0 && now_ms().saturating_sub(shown) < PANEL_SHOW_GUARD
}

fn panel_events(app: tauri::AppHandle) -> impl Fn(&WindowEvent) + Send + 'static {
    move |event| match event {
        WindowEvent::CloseRequested { api, .. } => {
            if let Some(w) = app.get_webview_window("panel") {
                let _ = w.hide();
            }
            emit_panel_visible(&app, false);
            api.prevent_close();
        }
        WindowEvent::Focused(false) => {
            // 类 popover 行为：面板失焦即收起。
            // 刚程序化显示（启动/托盘唤出）的宽限期内不收起：此时抢不到前台是
            // Windows 前台锁的正常表现，不是用户点了别处。
            if panel_show_guarded() {
                log::debug!("PANEL_FOCUS_LOST ignored (startup grace)");
                return;
            }
            if let Some(w) = app.get_webview_window("panel") {
                let _ = w.hide();
            }
            emit_panel_visible(&app, false);
        }
        _ => {}
    }
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    // 必须在 Builder 之前：tauri-runtime-wry 的窗口/WebView 创建失败只走 log::error!，
    // 没有 logger 时（release 无控制台）这类失败完全静默，只能看到「进程活着但没窗口」。
    logsetup::init();
    tauri::Builder::default()
        // 全局快捷键：Ctrl+Alt+O 唤出面板 / Ctrl+Alt+F 唤出悬浮窗
        .plugin(
            tauri_plugin_global_shortcut::Builder::new()
                .with_handler(|app, shortcut, event| {
                    if event.state() != tauri_plugin_global_shortcut::ShortcutState::Pressed {
                        return;
                    }
                    let ctrl_alt = tauri_plugin_global_shortcut::Modifiers::CONTROL
                        | tauri_plugin_global_shortcut::Modifiers::ALT;
                    if shortcut.matches(ctrl_alt, tauri_plugin_global_shortcut::Code::KeyO) {
                        let _ = toggle_panel(app.clone());
                    } else if shortcut.matches(ctrl_alt, tauri_plugin_global_shortcut::Code::KeyF) {
                        let _ = toggle_float(app.clone());
                    }
                })
                .build(),
        )
        .plugin(tauri_plugin_dialog::init())
        .invoke_handler(tauri::generate_handler![
            agents::local::local_agent_usage,
            agents::local::set_agent_paused,
            agents::local::clear_agent_index,
            agents::local_agent_quota,
            read_config,
            save_config,
            restore_config_backup,
            export_report,
            get_status,
            is_port_open,
            get_quota,
            reload_engine,
            refresh_entry_models,
            start_service,
            stop_service,
            start_entry,
            stop_entry,
            toggle_service,
            get_stats,
            get_daily,
            get_live,
            fetch_models,
            open_config_file,
            read_proxy_log,
            get_config_location,
            set_config_location,
            toggle_panel,
            hide_panel,
            toggle_float_for,
            set_float_size,
            quit_app,
        ])
        .setup(|app| {
            // 全局快捷键注册（注册失败不阻塞启动：个别平台/桌面环境可能被别的
            // 软件占用，例如 QQ/微信/输入法常抢 Ctrl+Alt+O、Ctrl+Alt+F）。
            // 以前这里用 `let _ =` 静默吞错，用户按了没反应也查不到原因，
            // 现在失败会落到日志里（o2a-desktop.log），便于提示用户改配置。
            {
                use tauri_plugin_global_shortcut::{Code, GlobalShortcutExt, Modifiers, Shortcut};
                let gs = app.global_shortcut();
                let ctrl_alt = Modifiers::CONTROL | Modifiers::ALT;
                for (code, name) in [(Code::KeyO, "Ctrl+Alt+O"), (Code::KeyF, "Ctrl+Alt+F")] {
                    if let Err(e) = gs.register(Shortcut::new(Some(ctrl_alt), code)) {
                        log::warn!("全局快捷键 {name} 注册失败（可能被其它软件占用）: {e}");
                    } else {
                        log::info!("全局快捷键 {name} 注册成功");
                    }
                }
            }
            // macOS：纯菜单栏应用（无 Dock 图标），与原 Electron 行为一致
            #[cfg(target_os = "macos")]
            app.set_activation_policy(tauri::ActivationPolicy::Accessory);

            let root = find_root(app);
            // 绿色版判定：root 来自打包资源目录（非 O2A_ROOT、非开发目录）
            let resource_dir = app.path().resource_dir().ok();
            let resource_root = resource_dir.clone().filter(|d| is_engine_root(d));
            let persistent_config =
                std::env::var_os("O2A_ROOT").is_none() && resource_root.as_ref() == Some(&root);
            // 引擎二进制定位；缺失时 start_service 将报错（无回退引擎）
            let engine_binary = resolve_engine_binary(&root, resource_dir.as_deref());
            let state = AppState {
                root: root.clone(),
                engine_binary,
                settings_file: settings_path(app),
                persistent_config,
                children: Arc::new(Mutex::new(HashMap::new())),
                shared_float: Mutex::new(String::new()),
                entry_port_seen: Mutex::new(None),
                start_lock: Mutex::new(()),
            };
            app.manage(state);

            // 托盘菜单：先于任何窗口创建，托盘图标立即出现。
            // Windows 上 WebView2 窗口初始化耗时 0.5~2s/个（面板 + 悬浮窗共
            // 6 个），若等全部建完再创建托盘，图标会延迟很久才显示。
            let panel_i = MenuItem::with_id(app, "panel", "打开面板", true, None::<&str>)?;
            let float_i = MenuItem::with_id(app, "float", "悬浮看板", true, None::<&str>)?;
            let start_all_i =
                MenuItem::with_id(app, "start_all", "启动全部代理", true, None::<&str>)?;
            let stop_all_i =
                MenuItem::with_id(app, "stop_all", "停止全部代理", true, None::<&str>)?;
            let open_cfg_i =
                MenuItem::with_id(app, "open_cfg", "打开 config.json", true, None::<&str>)?;
            let quit_i = MenuItem::with_id(app, "quit", "退出", true, None::<&str>)?;
            let proxy_menu = Submenu::with_items(app, "代理", true, &[&start_all_i, &stop_all_i])?;
            let menu = Menu::with_items(
                app,
                &[&panel_i, &float_i, &proxy_menu, &open_cfg_i, &quit_i],
            )?;

            TrayIconBuilder::with_id("main")
                // 用与应用图标同款的托盘图标（22x22/@2x），避免默认图标在菜单栏渲染过小失真
                .icon(tauri::include_image!("icons/tray-icon.png"))
                .icon_as_template(false)
                // 初始 tooltip：不设的话图标在通知区域里是一条「无名」空白项，
                // 用户悬停无提示，难以确认是哪个程序（也便于自动化按名字定位）。
                .tooltip("o2a-proxy")
                .menu(&menu)
                .show_menu_on_left_click(false)
                .on_menu_event(|app, event| match event.id().as_ref() {
                    "panel" => {
                        let _ = toggle_panel(app.clone());
                    }
                    "float" => {
                        let _ = toggle_float(app.clone());
                    }
                    "start_all" => {
                        // start_service 即返回（就绪/失败异步通知），异步执行避免卡住托盘 UI
                        let app = app.clone();
                        tauri::async_runtime::spawn(async move {
                            let _ = start_all(app).await;
                        });
                    }
                    "stop_all" => {
                        let app = app.clone();
                        tauri::async_runtime::spawn(async move {
                            let _ = stop_all(app).await;
                        });
                    }
                    "entry:toggle" => {
                        // 聚合启停（未启用配置时 start_entry 会给出明确错误提示）
                        let app = app.clone();
                        tauri::async_runtime::spawn_blocking(move || {
                            let state = app.state::<AppState>();
                            let res = if crate::proxy::entry_running(&state) {
                                crate::proxy::stop_entry(&state)
                            } else {
                                crate::proxy::start_entry(&state)
                            };
                            if let Err(e) = res {
                                eprintln!("托盘启停聚合失败: {e}");
                            }
                        });
                    }
                    id if id.starts_with("svc:toggle:") => {
                        //  托盘逐服务启停：id 形如 svc:toggle:<服务id>
                        let sid = id.trim_start_matches("svc:toggle:").to_string();
                        let app = app.clone();
                        tauri::async_runtime::spawn(async move {
                            let state = app.state::<AppState>();
                            let running = {
                                let mut children = state.children.lock().unwrap();
                                child_running(&mut children, &sid)
                            };
                            let res = if running {
                                crate::proxy::stop_service(&state, &sid)
                            } else {
                                crate::proxy::start_service(&state, &sid)
                            };
                            if let Err(e) = res {
                                eprintln!("托盘启停服务失败 {sid}: {e}");
                            }
                        });
                    }
                    "open_cfg" => {
                        let state = app.state::<AppState>();
                        let _ = open_config_file(state);
                    }
                    "quit" => app.exit(0),
                    _ => {}
                })
                .on_tray_icon_event(|tray, event| {
                    if let TrayIconEvent::Click {
                        button: MouseButton::Left,
                        button_state: MouseButtonState::Up,
                        ..
                    } = event
                    {
                        let _ = toggle_panel(tray.app_handle().clone());
                    }
                })
                .build(app)?;

            // 托盘注册自检：tray-icon 内部 `register_tray_icon` 在
            // `Shell_NotifyIconW(NIM_ADD)` 失败时只记一条注释就继续返回 Ok
            // （tray-icon-0.24.2/src/platform_impl/windows/mod.rs:153），
            // 于是「图标没进通知区域」在应用侧完全静默 —— 排查时会误以为托盘建好了。
            // 这里用 `rect()`（内部走 Shell_NotifyIconGetRect）反查一次真实登记状态，
            // 查不到就把最可能的原因写进日志，避免下次又靠外部工具反推。
            #[cfg(target_os = "windows")]
            {
                match app.tray_by_id("main").and_then(|t| t.rect().ok().flatten()) {
                    Some(r) => log::info!("托盘图标已注册到通知区域: {r:?}"),
                    None => {
                        // NIM_ADD 是投递给 explorer 的跨进程调用，刚 build 完可能还没被处理；
                        // 等一会再查一次，避免把「时序抖动」误判成失败。
                        let handle = app.handle().clone();
                        std::thread::spawn(move || {
                            std::thread::sleep(std::time::Duration::from_millis(2000));
                            if let Some(r) = handle
                                .tray_by_id("main")
                                .and_then(|t| t.rect().ok().flatten())
                            {
                                log::info!("托盘图标已注册到通知区域（延迟确认）: {r:?}");
                                return;
                            }
                            report_tray_registration_failure();
                        });
                    }
                }
            }

            // 启动即把 tooltip 刷成真实状态（set_tooltip 是纯 setter，
            // 不走事件循环回包，setup 阶段调用安全）。
            update_tray_tooltip(app.handle());

            let panel =
                WebviewWindowBuilder::new(app, "panel", WebviewUrl::App("index.html".into()))
                    .title("o2a-proxy")
                    .inner_size(PANEL_W.into(), PANEL_H.into())
                    // 可缩放：大屏可拉高查看更多统计；紧凑布局由 CSS 媒体查询适配
                    .resizable(true)
                    .min_inner_size(430.0, 560.0)
                    .decorations(false)
                    .transparent(true)
                    .skip_taskbar(true)
                    .visible(false)
                    .build()?;
            panel.on_window_event(panel_events(app.handle().clone()));

            // 全平台统一：预创建 1 个共享悬浮窗（隐藏），显示哪个服务由
            // float-switch 事件切换（见 toggle_float_shared）。必须在此阶段
            // 创建：运行时动态创建透明 WebView2 会卡死事件循环（已实测验证），
            // macOS/Linux 也统一预创建，走同一套单窗逻辑。
            //
            // 注意顺序：必须**在** panel.show() 之前建好。新建 HWND 会抢一次前台，
            // 若放在 show 之后，panel 刚可见就收到 Focused(false)，
            // 被 panel_events 的「失焦即收起」逻辑立刻 hide 掉 —— 表现就是
            // 双击 exe 后面板一闪而过、看起来「没有程序」。
            create_float_window(app.handle(), "float", "")?;

            // 启动即显示面板（绿色版/双击启动必须有可见反馈；
            // 设 O2A_SHOW_PANEL=0 可恢复纯托盘模式）
            //
            // 注意：这里**只能**用 setter（show/set_focus），不能调 position_panel。
            // position_panel 里用到 outer_size()/current_monitor()/scale_factor()，
            // 它们在 tauri-runtime-wry 里是 getter（`send_user_message` + `rx.recv()`，
            // 见 tauri-runtime-wry-2.11.4/src/lib.rs:197 的 `getter!` 宏）：
            // setup 阶段事件循环还没跑起来，消息投递出去没人处理 → recv 立刻断开 →
            // `Error::FailedToReceiveMessage`（"failed to receive message from webview"），
            // 再被 `?` 一路抛成 setup hook 错误，整个 app 直接 panic 退出（双击闪退）。
            // 定位改为延迟到事件循环启动后再做（此时 getter 能被正常处理）。
            if std::env::var_os("O2A_SHOW_PANEL")
                .map(|v| v == "0")
                .unwrap_or(false)
            {
                // 纯托盘模式：保持隐藏
            } else {
                // setter 走 send_event 队列，不阻塞、不会在 setup 阶段失败；失败也只降级不致命
                mark_panel_shown();
                if let Err(e) = panel.show() {
                    eprintln!("显示面板失败: {e}");
                }
                if let Err(e) = panel.set_focus() {
                    eprintln!("聚焦面板失败: {e}");
                }
                emit_panel_visible(app.handle(), true);
                // 事件循环起来后再按鼠标位置/工作区贴边定位（失败静默：位置不对也比崩溃强）
                let panel_for_pos = panel.clone();
                let handle_for_pos = app.handle().clone();
                tauri::async_runtime::spawn_blocking(move || {
                    std::thread::sleep(std::time::Duration::from_millis(120));
                    if let Err(e) = position_panel(&handle_for_pos, &panel_for_pos) {
                        eprintln!("面板定位失败（忽略）: {e}");
                    }
                });
            }

            // 引擎子进程「启动失败 / 运行后停止」事件出口：proxy.rs 监视线程
            // 通过它把事件推给前端（PanelApp 监听 toast + 刷新状态）。
            // AppHandle 跨平台一致，事件对所有窗口广播。
            {
                let handle = app.handle().clone();
                crate::proxy::set_event_callback(Box::new(move |kind, name, message| {
                    let _ =
                        handle.emit(kind, serde_json::json!({ "id": name, "message": message }));
                }));
            }

            // autostart：短延迟（300ms）等窗口/托盘初始化完成后，
            // 自动拉起标记 autostart=true 的服务（start_service 即返回，阻塞线程池里执行）
            let app2 = app.handle().clone();
            tauri::async_runtime::spawn(async move {
                let _ = tauri::async_runtime::spawn_blocking(move || {
                    std::thread::sleep(std::time::Duration::from_millis(300));
                    let state = app2.state::<AppState>();
                    let _ = crate::proxy::start_autostart(&state);
                    // 聚合：启用且允许监听才随应用拉起（listen=false 只作为服务定义存在）
                    if crate::proxy::entry_enabled(&state) && crate::proxy::entry_listen(&state) {
                        // 端口被占用是这条路径上最常见的失败，不能静默：
                        // 否则用户只看到「已停止」，还得自己去翻日志。
                        if let Err(e) = crate::proxy::start_entry(&state) {
                            eprintln!("聚合自启失败: {e}");
                            crate::proxy::report_start_failure(crate::proxy::ENTRY_KEY, &e);
                        }
                    }
                })
                .await;
            });

            Ok(())
        })
        .build(tauri::generate_context!())
        .expect("error while building tauri application")
        .run(|app, event| {
            if let RunEvent::Exit = event {
                let state = app.state::<AppState>();
                let mut children = state.children.lock().unwrap();
                for child in children.values_mut() {
                    let _ = child.kill();
                }
            }
        });
}
