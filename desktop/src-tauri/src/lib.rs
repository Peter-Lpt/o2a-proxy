mod pricing;
mod proxy;
mod stats;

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
mod ffi {
    #[repr(C)]
    pub struct POINT {
        pub x: i32,
        pub y: i32,
    }

    #[link(name = "user32")]
    extern "system" {
        pub fn GetCursorPos(lpPoint: *mut POINT) -> i32;
    }
}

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
/// 统计记录按 service 名匹配；前端以 id 为身份（ id 化）后，命令层先把 id
/// 翻译为当前名再进 stats 层；带 service_id 的新记录在 stats.rs 读取层
/// 归一化为当前名，改名后的历史统计不丢。
fn resolve_service_name(state: &AppState, service: &str) -> String {
    if service.is_empty() {
        return String::new();
    }
    read_config_value(state)
        .ok()
        .and_then(|c| c.get("services").cloned())
        .and_then(|v| v.as_array().cloned())
        .unwrap_or_default()
        .iter()
        .find(|s| s.get("id").and_then(|v| v.as_str()) == Some(service))
        .and_then(|s| s.get("comment").and_then(|c| c.as_str()).map(String::from))
        .unwrap_or_else(|| service.to_string())
}

fn read_config_value(state: &AppState) -> Result<serde_json::Value, String> {
    let p = config_path(state);
    let mut cfg = if !p.exists() {
        serde_json::json!({})
    } else {
        let s = std::fs::read_to_string(&p).map_err(|e| e.to_string())?;
        serde_json::from_str(&s).map_err(|e| e.to_string())?
    };
    // 合并 auth.json 的 Key（供界面显示）；config.json 本身不含 Key
    let auth = read_auth(state);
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
#[allow(unused_variables)]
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
                win.set_position(tauri::Position::Physical(tauri::PhysicalPosition {
                    x: (pos.0 - size.width as f64 / 2.0) as i32,
                    y: (pos.1 + 12.0) as i32,
                }))
                .map_err(|e| e.to_string())?;
                return Ok(());
            }
        }
    }
    #[cfg(target_os = "windows")]
    {
        let mut pt = ffi::POINT { x: 0, y: 0 };
        unsafe {
            ffi::GetCursorPos(&mut pt);
        }
        let wsize = win.outer_size().map_err(|e| e.to_string())?;
        if let Some(m) = win.current_monitor().map_err(|e| e.to_string())? {
            let wa = m.work_area();
            let wa_right = wa.position.x + wa.size.width as i32;
            let wa_bottom = wa.position.y + wa.size.height as i32;
            let x = (pt.x as i32 - wsize.width as i32 + 18)
                .clamp(wa.position.x, wa_right - wsize.width as i32);
            let y = (wa_bottom - wsize.height as i32 - 10).max(wa.position.y);
            win.set_position(tauri::Position::Physical(tauri::PhysicalPosition { x, y }))
                .map_err(|e| e.to_string())?;
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Commands
// ---------------------------------------------------------------------------

#[tauri::command]
fn read_config(state: State<'_, AppState>) -> Result<serde_json::Value, String> {
    // auth.json 存在但读不出来时必须显式报错：静默降级会让面板显示"Key 全空"，
    // 用户以为是自己的配置丢了（保存侧虽已拒绝覆盖，但展示不能骗人）。
    read_auth_checked(&state)?;
    let mut cfg = read_config_value(&state)?;
    ensure_service_ids_with_registry(&state, &mut cfg);
    Ok(cfg)
}

/// 读取 auth.json：文件不存在 = 空（首次使用）；存在但读/解析失败 = Err。
fn read_auth_checked(state: &AppState) -> Result<serde_json::Value, String> {
    let p = auth_path(state);
    match std::fs::read_to_string(&p) {
        Ok(s) => serde_json::from_str::<serde_json::Value>(&s).map_err(|e| {
            format!(
                "{} 内容无法解析：{e}；面板不会显示账号 Key，保存已被拒绝。请先修复该文件或从 {}.bak 恢复",
                p.display(),
                p.display()
            )
        }),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(serde_json::json!({})),
        Err(e) => Err(format!("{} 读取失败：{e}", p.display())),
    }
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
    match std::fs::read_to_string(&p) {
        Ok(s) => serde_json::from_str::<serde_json::Value>(&s)
            .map(|_| ())
            .map_err(|e| {
                format!(
                    "{} 内容无法解析，为避免服务 id 被重新生成、历史统计失联，已拒绝保存：{e}；\
                     请先修复该文件，或删除它重新生成（代价是历史统计的 id 归属丢失），\
                     也可以从 {}.bak 恢复",
                    p.display(),
                    p.display()
                )
            }),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(format!("{} 读取失败：{e}", p.display())),
    }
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
/// 最终 (comment, id) 对齐回登记表（有变化才写盘）。与引擎侧 o2a/config.py 共用同一份登记表。
fn ensure_service_ids_with_registry(state: &AppState, cfg: &mut serde_json::Value) {
    let Some(services) = cfg.get_mut("services").and_then(|v| v.as_array_mut()) else {
        return;
    };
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
        // 缺失或重复：先按显示名找回，登记 id 未被占用才可用
        let recovered = registry
            .get(&comment)
            .and_then(|v| v.as_str())
            .filter(|x| !x.is_empty() && !seen.contains(*x))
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
    if changed {
        write_service_id_map(state, &registry);
    }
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
            let key = acc
                .get("api_key")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            // 从 config 移除 api_key（新配置不存 Key）
            if let Some(o) = acc.as_object_mut() {
                o.remove("api_key");
            }
            if id.is_empty() {
                continue;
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
                auth.insert(
                    id.clone(),
                    serde_json::json!({ "type": "api_key", "key": key }),
                );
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
    let write = || -> std::io::Result<()> {
        // create_new：临时文件已存在（几乎不可能）就直接报错，不覆盖别人
        let mut f = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&tmp)?;
        f.write_all(content.as_bytes())?;
        // sync_all：让内容先真正落盘，避免只落了随后的 rename 而内容丢失
        f.sync_all()
    };
    if let Err(e) = write() {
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
            let mut dst = std::fs::File::create(&bak)?;
            std::io::copy(&mut src, &mut dst)?;
            dst.sync_all()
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
    let text = serde_json::to_string_pretty(v)
        .map_err(|e| format!("{} 序列化失败: {e}", path.display()))?;
    let tmp = stage_atomic(path, &text)?;
    commit_atomic(path, &tmp)
}

/// 保存前的磁盘现状校验：目标文件不存在（首次保存）视为通过；
/// 存在但读失败或内容不是合法 JSON 时返回可直接照着处理的错误。
/// 必要性：读取端把「读失败/解析失败」静默降级为空对象，若不先校验就覆盖写，
/// 一次手工编辑留下的语法错误（如尾逗号）会让全部配置/密钥被空对象覆盖掉。
fn ensure_parsable(path: &Path) -> Result<(), String> {
    let raw = match std::fs::read_to_string(path) {
        Ok(s) => s,
        // 文件不存在 = 首次保存，按现有行为正常继续
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => {
            return Err(format!(
                "{} 当前内容读取失败，为避免覆盖已拒绝保存：{e}；请先修复该文件或从 {} 恢复",
                path.display(),
                backup_path(path).display()
            ))
        }
    };
    serde_json::from_str::<serde_json::Value>(&raw).map_err(|e| {
        format!(
            "{} 当前内容无法解析，为避免覆盖已拒绝保存：{e}；请先修复该文件或从 {} 恢复",
            path.display(),
            backup_path(path).display()
        )
    })?;
    Ok(())
}

/// `save_config` 的落盘阶段（不依赖 tauri，便于单测）。
/// 顺序：先校验两份文件的磁盘现状（任一不可解析即拒绝、一个文件都不写），
/// 再把两份内容各自写进临时文件；都成功后逐个提交（备份 + rename），
/// 因此第二个文件准备失败时，两个目标文件都保持原样、不会被半途写坏。
fn save_config_files(
    cfg_path: &Path,
    auth_path: &Path,
    cfg: &serde_json::Value,
    auth: &serde_json::Value,
) -> Result<(), String> {
    // 校验先于任何写入：非法内容原样留在磁盘上，供用户修复或从 .bak 恢复
    ensure_parsable(cfg_path)?;
    ensure_parsable(auth_path)?;
    let cfg_text = serde_json::to_string_pretty(cfg)
        .map_err(|e| format!("{} 序列化失败: {e}", cfg_path.display()))?;
    let auth_text = serde_json::to_string_pretty(auth)
        .map_err(|e| format!("{} 序列化失败: {e}", auth_path.display()))?;
    let cfg_tmp = stage_atomic(cfg_path, &cfg_text)?;
    let auth_tmp = match stage_atomic(auth_path, &auth_text) {
        Ok(p) => p,
        Err(e) => {
            // 第二个文件没准备好：删掉第一个的临时文件，两个目标文件都未改动
            let _ = std::fs::remove_file(&cfg_tmp);
            return Err(e);
        }
    };
    if let Err(e) = commit_atomic(cfg_path, &cfg_tmp) {
        // config 提交失败：删掉 auth 的临时文件，两个目标文件都保持原样
        let _ = std::fs::remove_file(&auth_tmp);
        return Err(e);
    }
    commit_atomic(auth_path, &auth_tmp)
}

#[tauri::command]
fn save_config(state: State<'_, AppState>, mut cfg: serde_json::Value) -> Result<(), String> {
    // 磁盘现状校验放在最前面：后面的 ensure_service_ids_with_registry 会写
    // service_ids.json，先校验才能保证「拒绝保存时一个文件都不写」。
    ensure_parsable(&config_path(&state))?;
    ensure_parsable(&auth_path(&state))?;
    ensure_id_map_parsable(&state)?;
    // 汇总形状收口：聚合在磁盘上就是 services[] 里的一条服务（顶层 entry 块折进去并删除）。
    // 放在 id 稳定化之前：折出来的入口服务要参与 id 登记，否则下次加载会换身份、历史统计失联。
    crate::proxy::canonicalize_entry_shape(&mut cfg);
    // 服务 id 稳定化：保存前补齐缺失/重复 id，并把 (comment, id) 对齐到
    // service_ids.json 登记表。避免面板内存/旧快照保存时把“临时生成的 id”写入
    // config 却不同步登记表，导致下次 id 丢失后引擎又随机生成新 id、历史统计失联。
    ensure_service_ids_with_registry(&state, &mut cfg);
    // Key 分流：accounts[].api_key → auth.json；config.json 保持不含 Key（新版本默认）
    let mut auth_obj = read_auth(&state).as_object().cloned().unwrap_or_default();
    split_account_keys(&mut cfg, &mut auth_obj);
    let auth_json = serde_json::Value::Object(auth_obj);
    // 落盘走 save_config_files：先校验磁盘现状（存在但不可解析即拒绝保存），
    // 再各自「临时文件 + sync + 备份 + rename」原子写，避免截断式覆盖。
    save_config_files(&config_path(&state), &auth_path(&state), &cfg, &auth_json)?;
    // 保存后的一致性：配置里已关闭聚合但进程还在跑 —— 关掉就得真的停，
    // 否则端口继续被占、之后所有保存又都不会再热重载它（热重载门看 enabled）。
    let was_running = crate::proxy::entry_running(&state);
    if should_stop_entry_on_save(was_running, crate::proxy::entry_enabled(&state)) {
        match crate::proxy::stop_entry(&state) {
            Ok(()) => eprintln!("聚合已在保存后停止监听（配置里已关闭）"),
            Err(e) => eprintln!("聚合关闭后停止监听失败: {e}"),
        }
    }
    Ok(())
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
            let alive = children
                .get_mut(sid)
                .map(|c| c.try_wait().ok().flatten().is_none())
                .unwrap_or(false);
            parts.push(format!("{sid}\u{1}{name}\u{1}{alive}"));
        }
        // 聚合（统一入口）状态一并进签名：启停后托盘菜单即时重建
        if crate::proxy::entry_enabled(&state) {
            let port = crate::proxy::entry_port(&state);
            let alive = children
                .get_mut(crate::proxy::ENTRY_KEY)
                .map(|c| c.try_wait().ok().flatten().is_none())
                .unwrap_or(false);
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
            children
                .get_mut(&sid)
                .map(|c| c.try_wait().ok().flatten().is_none())
                .unwrap_or(false)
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
    // ：轮询后同步托盘逐服务菜单（运行态变化时托盘文案随之更新）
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
            // 子进程表 key：桌面端以 id 启停（阶段1 id 化）；保留按 name 兼容查找一个版本周期
            let child_key: Option<&str> = if !sid.is_empty() && children.contains_key(&sid) {
                Some(sid.as_str())
            } else if children.contains_key(&name) {
                Some(name.as_str())
            } else {
                None
            };
            let child_alive = child_key
                .and_then(|k| children.get_mut(k))
                .map(|c| c.try_wait().ok().flatten().is_none())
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
    let mut accounts: Vec<String> = Vec::new();
    let mut by_id: HashMap<String, String> = Default::default();
    if let Some(list) = cfg.get("accounts").and_then(|v| v.as_array()) {
        for a in list {
            let id = a
                .get("id")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            let name = a
                .get("name")
                .and_then(|v| v.as_str())
                .filter(|n| !n.trim().is_empty())
                .unwrap_or(&id)
                .to_string();
            if !id.is_empty() {
                by_id.insert(id.clone(), name.clone());
            }
            if !crate::proxy::account_in_entry(&selected, &id, &name) {
                continue; // 未勾选的账号不参与聚合
            }
            if !name.is_empty() && !accounts.contains(&name) {
                accounts.push(name);
            }
        }
    }
    let mut members: Vec<String> = Vec::new();
    if let Some(list) = cfg.get("services").and_then(|v| v.as_array()) {
        for svc in list {
            // 只认 accounts[] 里声明过、且参与聚合的账号：引擎按 --entry-accounts 过滤，
            // 引用了未知/未勾选账号的服务不会被传进去，这里也不列入，保持同一口径。
            let acc = svc.get("account").and_then(|v| v.as_str()).unwrap_or("");
            let Some(acc_name) = by_id.get(acc).cloned() else {
                continue;
            };
            if !crate::proxy::account_in_entry(&selected, acc, &acc_name) {
                continue;
            }
            if !o2a_config::parse_service_enabled(svc.get("enabled")) {
                continue;
            }
            if !accounts.contains(&acc_name) {
                accounts.push(acc_name.clone());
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
        let out = stats::get_stats(
            &stats_dir(&state),
            &svc_name,
            &service,
            &primary_service(&state),
            r,
            start.as_deref(),
            end.as_deref(),
            model.as_deref().unwrap_or(""),
        );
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
// 引擎侧自带 60s TTL；桌面端再加一层多槽缓存（key = account），避免多窗口
// 交替轮询互相顶掉（对齐  多槽缓存方向）。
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
    if !force {
        if let Some(v) = quota_cache_get(account) {
            return Ok(v);
        }
    }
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
                        quota_cache_set(account, v.clone());
                        return Ok(v);
                    }
                }
            }
        }
    }
    // 全部失败：返回过期缓存并标 stale（ 降级展示），否则报错
    if let Some(v) = quota_cache_stale(account) {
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
            let s = resp.into_string().map_err(|e| e.to_string())?;
            let j: serde_json::Value = serde_json::from_str(&s).map_err(|e| e.to_string())?;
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
                    "error": "接口返回了空模型列表",
                    "url": url
                }));
            }
            Ok(serde_json::json!({"ok": true, "models": ids, "url": url}))
        }
        Err(ureq::Error::Status(code, _)) => {
            Ok(serde_json::json!({"ok": false, "error": format!("HTTP {code}"), "url": url}))
        }
        Err(e) => Ok(serde_json::json!({"ok": false, "error": e.to_string(), "url": url})),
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
mod tests {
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
            serde_json::from_str(&std::fs::read_to_string(root.join("auth.json")).unwrap())
                .unwrap();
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
            models_url("https://dashscope.aliyuncs.com/compatible-mode/v1/chat/completions")
                .unwrap(),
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
}

#[tauri::command]
fn open_config_file(state: State<'_, AppState>) -> Result<(), String> {
    let p = config_path(&state);
    if !p.exists() {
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
            position_panel(&app, &w)?;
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
    }
    w.set_focus().map_err(|e| e.to_string())?;
    emit_float_visible(app, label, true);
    Ok(true)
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
            // 类 popover 行为：面板失焦即收起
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
            read_config,
            save_config,
            get_status,
            is_port_open,
            get_quota,
            reload_engine,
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
            get_config_location,
            set_config_location,
            toggle_panel,
            hide_panel,
            toggle_float_for,
            set_float_size,
            quit_app,
        ])
        .setup(|app| {
            // 全局快捷键注册（注册失败不阻塞启动：个别平台/桌面环境可能占用）
            {
                use tauri_plugin_global_shortcut::{Code, GlobalShortcutExt, Modifiers, Shortcut};
                let gs = app.global_shortcut();
                let ctrl_alt = Modifiers::CONTROL | Modifiers::ALT;
                let _ = gs.register(Shortcut::new(Some(ctrl_alt), Code::KeyO));
                let _ = gs.register(Shortcut::new(Some(ctrl_alt), Code::KeyF));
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
            // 引擎二进制定位；缺失时 start_service 将报错（不再回退 python 引擎）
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
                                children
                                    .get_mut(&sid)
                                    .map(|c| c.try_wait().ok().flatten().is_none())
                                    .unwrap_or(false)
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

            let panel =
                WebviewWindowBuilder::new(app, "panel", WebviewUrl::App("index.html".into()))
                    .title("o2a-proxy")
                    .inner_size(430.0, 740.0)
                    // 可缩放：大屏可拉高查看更多统计；紧凑布局由 CSS 媒体查询适配
                    .resizable(true)
                    .min_inner_size(430.0, 560.0)
                    .decorations(false)
                    .transparent(true)
                    .skip_taskbar(true)
                    .visible(false)
                    .build()?;
            panel.on_window_event(panel_events(app.handle().clone()));
            // 启动即显示面板（绿色版/双击启动必须有可见反馈；
            // 设 O2A_SHOW_PANEL=0 可恢复纯托盘模式）
            if std::env::var_os("O2A_SHOW_PANEL")
                .map(|v| v == "0")
                .unwrap_or(false)
            {
                // 纯托盘模式：保持隐藏
            } else {
                position_panel(app.handle(), &panel)?;
                panel.show()?;
                panel.set_focus()?;
                emit_panel_visible(app.handle(), true);
            }

            // 全平台统一：预创建 1 个共享悬浮窗（隐藏），显示哪个服务由
            // float-switch 事件切换（见 toggle_float_shared）。必须在此阶段
            // 创建：运行时动态创建透明 WebView2 会卡死事件循环（已实测验证），
            // macOS/Linux 也统一预创建，走同一套单窗逻辑。
            create_float_window(app.handle(), "float", "")?;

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
                for (_, child) in children.iter_mut() {
                    let _ = child.kill();
                }
            }
        });
}
