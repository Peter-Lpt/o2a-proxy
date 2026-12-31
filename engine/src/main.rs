//! o2a-engine：o2a-proxy 的 Rust 引擎二进制（M2 骨架）。
//! 引擎范围：HTTP 服务启动 / 路由与 GET 端点 / 鉴权 / 任务状态 / 热重载 /
//! 父进程 watchdog。
//! CLI：
//!   o2a-engine [--service <id|comment|port>] [--config <路径|目录>] [--auth <路径|目录>]
//!   o2a-engine --service <入口服务 id>     推荐：入口（聚合）也是一条服务，装载/启动/热重载同构
//!   o2a-engine --entry [--entry-port <N>] [--entry-accounts a,b]
//!       兼容路径：等价于按入口服务启动，此处仅覆盖端口与参与账号（缺省沿用配置）

mod attribution;
mod audio;
mod auth;
mod claude;
mod codex;
mod direct;
mod entry;
#[cfg(test)]
mod entry_tests;
mod forward;
mod handlers;
mod image;
#[cfg(test)]
mod m4_tests;
mod m5_quota;
mod models;
mod net;
mod proxy;
#[cfg(test)]
mod proxy_tests;
mod reload;
mod sse_pump;
mod state;
mod stats_sink;
#[cfg(test)]
mod tests;
#[cfg(test)]
mod testutil;
mod upstream;
mod video;

use std::process::ExitCode;
use std::sync::Arc;
#[cfg(unix)]
use std::time::Duration;

use o2a_config::{load_config, Service};
use state::{select_services, EngineState};

#[derive(Default)]
struct Args {
    service: Option<String>,
    config: Option<String>,
    auth: Option<String>,
    /// 统一入口模式：装载全部服务但不绑定独立端口，只开一个入口监听按模型名选服务
    entry: bool,
    /// 统一入口监听端口（缺省 11010）
    entry_port: u16,
    /// 参与聚合的账号（逗号分隔，id 或显示名）；空 = 配置里全部账号。
    /// 桌面端启动聚合时自动把已配置账号填进来（页面上只需配端口）。
    entry_accounts: Vec<String>,
    /// 父进程 PID（桌面端显式传入自身 PID）：watchdog 用它检测父进程退出，
    /// 避免引擎初始化期间父进程就退出时 getppid 快照到 1（launchd 收养）导致永不退出。
    /// 缺省或非正数（含 1）视为无效，回退到快照路径。
    parent: Option<i32>,
}

/// 逐对扫描参数。
fn parse_args(argv: Vec<String>) -> Args {
    let mut args = Args::default();
    let mut it = argv.into_iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "--service" => args.service = it.next(),
            "--config" => args.config = it.next(),
            "--auth" => args.auth = it.next(),
            "--entry" => args.entry = true,
            "--entry-port" => args.entry_port = it.next().and_then(|s| s.parse().ok()).unwrap_or(0),
            "--entry-accounts" => {
                args.entry_accounts = it
                    .next()
                    .map(|v| {
                        v.split(',')
                            .map(str::trim)
                            .filter(|x| !x.is_empty())
                            .map(str::to_string)
                            .collect()
                    })
                    .unwrap_or_default();
            }
            "--parent" => args.parent = it.next().and_then(|s| s.parse().ok()).filter(|&p| p > 1),
            _ => {}
        }
    }
    args
}

// Last guard for messages emitted by dependencies and user-provided labels.
// Call sites still avoid logging URLs, request/response bodies and credentials.
fn safe_log_line(fields: &str) -> String {
    use std::sync::LazyLock;
    static SECRETS: LazyLock<regex::Regex> = LazyLock::new(|| {
        regex::Regex::new(r#"(?ix)
            [a-z][a-z0-9+.-]{1,15}://[^\s"'<>]+
            | \bsk-[a-z0-9_.-]+
            | \bbearer\s+\S+
            | \b(?:authorization|cookie|x-api-key|api[_-]?key|auth[_-]?token|access[_-]?token|refresh[_-]?token|password|secret)["']?\s*[:=]\s*[^\r\n]*
        "#).expect("static log filter")
    });
    let compact = fields.replace(['\r', '\n'], " ");
    SECRETS.replace_all(&compact, "[已隐藏]").into_owned()
}

#[test]
fn log_filter_covers_signed_urls_and_credentials() {
    let line =
        safe_log_line("GET https://example.org/token?key=x sk-secret\nAuthorization: Bearer tok");
    for value in ["example.org", "sk-secret", "tok", "\n"] {
        assert!(!line.contains(value));
    }
    assert_eq!(safe_log_line("[retry] status=429"), "[retry] status=429");
}

fn init_logging() {
    use tracing_subscriber::fmt::format::Writer as FmtWriter;
    use tracing_subscriber::fmt::FormatFields;
    use tracing_subscriber::{fmt, EnvFilter};
    // 日志行格式："2026-09-03 21:40:09 [INFO] 消息"
    // （本地时间、无 ANSI 色码、等级加方括号；tracing 的 WARN 映射为 WARNING）
    struct PyFormat;
    impl<S, N> fmt::FormatEvent<S, N> for PyFormat
    where
        S: tracing::Subscriber + for<'a> tracing_subscriber::registry::LookupSpan<'a>,
        N: for<'a> fmt::FormatFields<'a> + 'static,
    {
        fn format_event(
            &self,
            ctx: &fmt::FmtContext<'_, S, N>,
            mut w: FmtWriter<'_>,
            event: &tracing::Event<'_>,
        ) -> std::fmt::Result {
            let level = match *event.metadata().level() {
                tracing::Level::WARN => "WARNING".to_string(),
                other => other.to_string(),
            };
            write!(
                w,
                "{} [{}] ",
                chrono::Local::now().format("%Y-%m-%d %H:%M:%S"),
                level
            )?;
            let mut fields = String::new();
            ctx.format_fields(FmtWriter::new(&mut fields), event)?;
            writeln!(w, "{}", safe_log_line(&fields))
        }
    }
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .with_target(false)
        .with_ansi(false)
        .event_format(PyFormat)
        .init();
}

/// 绑定 TCP 监听并设置 SO_REUSEADDR：进程退出后立刻重启（旧连接处于
/// TIME_WAIT）时不再误报 "Address already in use"。
pub fn bind_listener_with_reuse(host: &str, port: u16) -> std::io::Result<tokio::net::TcpListener> {
    use socket2::{Domain, Protocol, Socket, Type};
    let addr: std::net::SocketAddr = format!("{host}:{port}")
        .parse()
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidInput, e))?;
    let socket = Socket::new(Domain::for_address(addr), Type::STREAM, Some(Protocol::TCP))?;
    socket.set_reuse_address(true)?;
    socket.bind(&addr.into())?;
    socket.listen(1024)?;
    socket.set_nonblocking(true)?;
    tokio::net::TcpListener::from_std(socket.into())
}

/// 按 --entry-accounts 选择参与聚合的服务（服务所属账号按 id 或显示名匹配）；空 = 全部保留。
/// 匹配不到的账号（已删除/改名）不猜，结果里自然没有它的服务。
pub fn pick_by_accounts(services: Vec<Service>, wanted: &[String]) -> Vec<Service> {
    if wanted.is_empty() {
        return services;
    }
    let hits = |acc: &o2a_config::Account| wanted.iter().any(|k| k == &acc.id || k == &acc.name);
    let all: Vec<Service> = services.into_iter().filter(|s| hits(&s.account)).collect();
    tracing::info!(
        "[聚合] 参与账号 {} 个 → 服务 {} 个",
        wanted.len(),
        all.len()
    );
    all
}
/// 按参与账号过滤配置账号（id 或显示名匹配）；空 = 全部保留。
pub fn pick_accounts(
    accounts: Vec<o2a_config::Account>,
    wanted: &[String],
) -> Vec<o2a_config::Account> {
    if wanted.is_empty() {
        return accounts;
    }
    accounts
        .into_iter()
        .filter(|a| wanted.iter().any(|k| k == &a.id || k == &a.name))
        .collect()
}

fn main() -> ExitCode {
    let args = parse_args(std::env::args().skip(1).collect());
    // --config / --auth 统一写入等价 env（load_config / 路径解析都走 env 语义）
    if let Some(c) = &args.config {
        std::env::set_var("O2A_CONFIG", c);
    }
    if let Some(a) = &args.auth {
        std::env::set_var("O2A_AUTH", a);
    }
    init_logging();
    let services = load_config();
    let selected = select_services(services, args.service.as_deref());
    if selected.is_empty() && !args.entry {
        // 入口模式允许 0 服务：账号直达也能聚合（服务全空不拦启动）
        tracing::error!("[engine] 没有可用的服务（请检查 config.json 的 services 与 API key）");
        return ExitCode::from(1);
    }
    let run = if args.entry {
        run_engine_entry(args.entry_port, args.entry_accounts, args.parent)
    } else {
        run_engine(selected, args.service, args.parent)
    };
    match run {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            tracing::error!("[engine] {e:#}");
            ExitCode::from(1)
        }
    }
}

fn run_engine(
    services: Vec<Service>,
    filter: Option<String>,
    parent: Option<i32>,
) -> anyhow::Result<()> {
    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?;
    rt.block_on(serve_all(services, filter, parent))
}

/// 统一入口模式：入口本身也是一条服务，这里只负责把命令行参数并进它的字段，
/// 随后走与普通服务完全相同的启动/状态/关闭路径。
fn run_engine_entry(port: u16, accounts: Vec<String>, parent: Option<i32>) -> anyhow::Result<()> {
    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?;
    rt.block_on(serve_entry(port, accounts, parent))
}

async fn serve_entry(
    port: u16,
    accounts: Vec<String>,
    parent_arg: Option<i32>,
) -> anyhow::Result<()> {
    let config_path = o2a_config::resolve_config_path();
    let mut entry_svc = o2a_config::load_config_at(&config_path)
        .into_iter()
        .find(|s| s.is_entry())
        .ok_or_else(|| anyhow::anyhow!("config.json 缺少 entry 配置块，无法以入口模式启动"))?;
    // 过滤到入口自身：热重载 diff 只作用在这条服务上（与 --service 形态一致）。
    let mut engine = EngineState::new(config_path, Some(entry_svc.id.clone()))?;
    // `--entry-accounts` 仅在配置未指定参与账号时作为兜底。
    engine.entry_cli_members = accounts.clone();
    let state = Arc::new(engine);
    if port > 0 {
        entry_svc.port = port as i64;
    }
    // `--entry` 是显式启动：不受配置里的 enabled 开关影响（该开关是桌面端的自动启动门）。
    entry_svc.enabled = true;
    tracing::warn!(
        "[聚合] 以 --entry 启动：该开关为兼容保留，推荐改用 `--service {}`（入口已作为一条服务装载）",
        entry_svc.id
    );
    tracing::info!(
        "统一入口启动: 端口 {} （{} 个服务装载中）",
        entry_svc.port,
        entry_svc.members.len()
    );
    // 先注册关闭信号再绑端口：启动瞬间收到 SIGTERM 也不会被默认处置强杀
    let mut signals = ShutdownSignals::register();
    let handle = state.start_service(entry_svc.clone()).await?;
    state
        .runners
        .write()
        .unwrap_or_else(|e| e.into_inner())
        .insert(entry_svc.id.clone(), handle);
    spawn_watchdog(parent_arg);
    let sig = signals.wait().await;
    tracing::info!("[engine] 收到 {sig}，关闭统一入口");
    state.shutdown_all().await;
    Ok(())
}
async fn serve_all(
    services: Vec<Service>,
    filter: Option<String>,
    parent_arg: Option<i32>,
) -> anyhow::Result<()> {
    // 未显式指定服务时（`o2a-engine` 裸跑）入口不随之启动：入口由 `--service <id>`
    // 或桌面端单独拉起，避免与独立运行的入口进程抢同一个端口。
    let explicit_filter = filter.is_some();
    // 先注册关闭信号（改掉默认处置），后面的绑定与启动完成之后再等待它
    let mut signals = ShutdownSignals::register();
    let state = Arc::new(EngineState::new(o2a_config::resolve_config_path(), filter)?);
    let mut started: Vec<(String, state::RunnerHandle)> = Vec::new();
    for svc in services {
        if svc.is_entry() && !explicit_filter {
            tracing::info!(
                "跳过统一入口 '{}'（未显式指定；用 --service {} 或桌面端「聚合」页启动）",
                svc.name,
                svc.id
            );
            continue;
        }
        match state.start_service(svc.clone()).await {
            Ok(handle) => {
                if svc.is_entry() {
                    tracing::info!(
                        "统一入口启动: 端口 {} 参与账号数 {}",
                        svc.port,
                        svc.members.len()
                    );
                } else {
                    tracing::info!("代理启动: 端口 {} mode={}", svc.port, svc.mode().as_str());
                }
                if svc.auth_token.is_empty() {
                    tracing::warn!(
                        "[安全] 服务 {} 未配置 auth_token（services[].auth_token 与顶层均未配置），端口 {} 无接入鉴权（可在 config.json 中设置）",
                        svc.name,
                        svc.port
                    );
                }
                started.push((svc.id.clone(), handle));
            }
            Err(e) => {
                tracing::error!("[engine] 启动失败: {e:#}");
                for (_, h) in started {
                    h.shutdown().await;
                }
                return Err(e);
            }
        }
    }
    // 毒锁降级：持锁者 panic 不该让整个引擎跟着挂（单服务失败只回滚该服务）
    state
        .runners
        .write()
        .unwrap_or_else(|e| e.into_inner())
        .extend(started);

    // 父进程存活检测。优先用桌面端显式传入的 --parent（PID 在 spawn 前确定），
    // 不受引擎启动耗时影响：此前用启动时 getppid 快照，若父进程在引擎初始化
    // 期间就退出，快照会记到 1（launchd 收养的孤儿），getppid() 恒定等于它，
    // watchdog 永不触发，服务残留。
    spawn_watchdog(parent_arg);
    #[cfg(unix)]
    spawn_sighup_handler(state.clone());

    let sig = signals.wait().await;
    tracing::info!("[engine] 收到 {sig}，关闭代理");
    state.shutdown_all().await;
    Ok(())
}

/// 关闭信号：Ctrl-C（SIGINT）与 SIGTERM 走同一条优雅关闭路径。
///
/// **必须在绑定端口之前注册**（`register`），启动完成后再 `wait`：注册动作本身就替换掉
/// 默认处置，否则"刚起来就收到 SIGTERM"会被默认处置直接杀掉 —— 端口已经对外可用，
/// 调用方以为在优雅关闭，实际在途请求被截断、统计来不及落盘。
/// 进程管理器（systemd / launchd / 自定义 supervisor）默认发的正是 SIGTERM。
struct ShutdownSignals {
    #[cfg(unix)]
    term: Option<tokio::signal::unix::Signal>,
}

impl ShutdownSignals {
    fn register() -> Self {
        #[cfg(unix)]
        {
            use tokio::signal::unix::{signal, SignalKind};
            let term = match signal(SignalKind::terminate()) {
                Ok(s) => Some(s),
                Err(e) => {
                    tracing::debug!("[signal] SIGTERM 注册失败（退回仅监听 SIGINT）: {e}");
                    None
                }
            };
            Self { term }
        }
        #[cfg(not(unix))]
        {
            Self {}
        }
    }

    async fn wait(&mut self) -> &'static str {
        #[cfg(unix)]
        {
            match self.term.as_mut() {
                Some(term) => tokio::select! {
                    _ = tokio::signal::ctrl_c() => "SIGINT",
                    _ = term.recv() => "SIGTERM",
                },
                None => {
                    tokio::signal::ctrl_c().await.ok();
                    "SIGINT"
                }
            }
        }
        #[cfg(not(unix))]
        {
            tokio::signal::ctrl_c().await.ok();
            "SIGINT"
        }
    }
}

/// 父进程退出后自动关闭（线程 2s 检查 getppid 变化）。
/// Windows 无 getppid 等价物（语义弱，不可靠），
/// 桌面端本就通过子进程句柄管理生命周期，此处 cfg 跳过。
///
/// `parent_arg` 为桌面端显式传入的 `--parent`：PID 在 spawn 前就确定，父进程退出后
/// `getppid()` 变成 1 与该 PID 不等，watchdog 正常触发（无启动竞态，故无需额外判定）。
/// 未传 `--parent`（命令行独立运行）时取启动时的 getppid 快照；快照为 1 无法区分
/// 「父进程在初始化期间退出的孤儿」与「systemd/launchd/nohup 正常收养」，
/// 后者父进程恒为 1，据此退出会误杀独立部署，故此时不安装 watchdog。
fn spawn_watchdog(parent_arg: Option<i32>) {
    #[cfg(not(unix))]
    let _ = parent_arg;
    #[cfg(unix)]
    {
        let parent = match parent_arg {
            Some(p) => p,
            None => {
                let snap = unsafe { libc::getppid() };
                if snap <= 1 {
                    tracing::info!("[engine] 无 --parent 且父进程为 init，跳过跟随退出检测");
                    return;
                }
                snap
            }
        };
        std::thread::spawn(move || loop {
            std::thread::sleep(Duration::from_secs(2));
            if unsafe { libc::getppid() } != parent {
                tracing::info!("[engine] 检测到父进程已退出，代理自动关闭");
                std::process::exit(0);
            }
        });
    }
}

/// SIGHUP 热重载（仅 POSIX；Windows 走 POST /_reload）。
#[cfg(unix)]
fn spawn_sighup_handler(state: Arc<EngineState>) {
    use tokio::signal::unix::{signal, SignalKind};
    match signal(SignalKind::hangup()) {
        Ok(mut hup) => {
            tokio::spawn(async move {
                while hup.recv().await.is_some() {
                    tracing::info!("[reload] SIGHUP 触发热重载");
                    tokio::spawn(reload::do_reload(state.clone()));
                }
            });
        }
        Err(e) => tracing::debug!("[reload] SIGHUP 注册失败（不影响运行）: {e}"),
    }
}

#[cfg(test)]
mod entry_args_tests {
    use super::parse_args;

    /// `--parent` 的 pid 过滤：1（init）视作"没有父进程"，非法值同样不放行。
    #[test]
    fn parent_pid_filter_treats_init_as_absent() {
        let a = parse_args(vec![
            "--service".into(),
            "svc-1".into(),
            "--parent".into(),
            "4321".into(),
        ]);
        assert_eq!(a.parent, Some(4321));
        // 1 = init：supervisor 传它等于"不跟随"，不能当成真父进程（否则看门狗 2 秒内就会退出）
        let b = parse_args(vec!["--parent".into(), "1".into()]);
        assert_eq!(b.parent, None);
        let c = parse_args(vec!["--parent".into(), "abc".into()]);
        assert_eq!(c.parent, None);
        let d = parse_args(vec!["--parent".into(), "0".into()]);
        assert_eq!(d.parent, None);
    }

    #[test]
    fn entry_accounts_csv_parses_and_tolerates_gaps() {
        let a = parse_args(vec![
            "--entry".to_string(),
            "--entry-port".to_string(),
            "11010".to_string(),
            "--entry-accounts".to_string(),
            " aliyun , beta ,,  ".to_string(),
        ]);
        assert!(a.entry);
        assert_eq!(a.entry_port, 11010);
        assert_eq!(
            a.entry_accounts,
            vec!["aliyun".to_string(), "beta".to_string()]
        );
        // 不传 = 空列表（引擎侧 = 全部账号）
        let b = parse_args(vec!["--entry".to_string()]);
        assert!(b.entry_accounts.is_empty());
    }
}
