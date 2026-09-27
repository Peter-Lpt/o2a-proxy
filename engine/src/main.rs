//! o2a-engine：o2a-proxy 的 Rust 引擎二进制（M2 骨架）。
//!
//! 行为基准：Python `o2a/engine.py` 的 serve / _start_service_app / handle_get /
//! _check_auth / _task_* / 热重载 / 父进程 watchdog（见 docs/rust-rewrite.md §3/§4/§11）。
//! M3/M4 将填充 POST 代理分发（claude/codex/direct，当前 501 占位）。
//!
//! CLI（对齐 Python `python -m o2a`）：
//!   o2a-engine [--service <id|comment|port>] [--config <路径|目录>] [--auth <路径|目录>]
//!   o2a-engine --entry [--entry-port <N>] [--entry-accounts a,b]
//!       统一入口（聚合）：单监听按模型名选服务；账号列表限定参与聚合的账号（缺省 = 全部）

mod auth;
mod claude;
mod codex;
mod direct;
mod entry;
mod handlers;
mod proxy;
mod reload;
mod sse_pump;
mod state;
mod stats_sink;
#[cfg(test)]
mod m4_tests;
mod m5_quota;
#[cfg(test)]
mod entry_tests;
#[cfg(test)]
mod proxy_tests;
#[cfg(test)]
mod tests;

use std::process::ExitCode;
use std::sync::Arc;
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

/// 逐对扫描参数（对齐 Python main() 的 argv 索引扫描；未知参数忽略）。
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

fn init_logging() {
    use tracing_subscriber::{fmt, EnvFilter};
    use tracing_subscriber::fmt::format::Writer as FmtWriter;
    use tracing_subscriber::fmt::FormatFields;
    // 日志行格式对齐 Python logging："2026-09-03 21:40:09 [INFO] 消息"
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
            write!(w, "{} [{}] ", chrono::Local::now().format("%Y-%m-%d %H:%M:%S"), level)?;
            ctx.format_fields(w.by_ref(), event)?;
            writeln!(w)
        }
    }
    tracing_subscriber::fmt()
        .with_env_filter(EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")))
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

#[cfg(test)]
mod entry_args_tests {
    use super::parse_args;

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
        assert_eq!(a.entry_accounts, vec!["aliyun".to_string(), "beta".to_string()]);
        // 不传 = 空列表（引擎侧 = 全部账号）
        let b = parse_args(vec!["--entry".to_string()]);
        assert!(b.entry_accounts.is_empty());
    }
}

/// 按 --entry-accounts 选择参与聚合的服务（服务所属账号按 id 或显示名匹配）；空 = 全部保留。
/// 匹配不到的账号（已删除/改名）不猜，结果里自然没有它的服务。
pub fn pick_by_accounts(services: Vec<Service>, wanted: &[String]) -> Vec<Service> {
    if wanted.is_empty() {
        return services;
    }
    let hits = |acc: &o2a_config::Account| wanted.iter().any(|k| k == &acc.id || k == &acc.name);
    let all: Vec<Service> = services
        .into_iter()
        .filter(|s| hits(&s.account))
        .collect();
    tracing::info!("[聚合] 参与账号 {} 个 → 服务 {} 个", wanted.len(), all.len());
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
    // --config / --auth 写等价 env（对齐 Python main() 的 os.environ 方式，
    // load_config / 路径解析统一走 env 语义）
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
        tracing::error!("没有可用的服务（请检查 config.json 的 services 与 API key）");
        return ExitCode::from(1);
    }
    let run = if args.entry {
        run_engine_entry(selected, args.entry_port, args.entry_accounts, args.parent)
    } else {
        run_engine(selected, args.service, args.parent)
    };
    match run {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            tracing::error!("{e:#}");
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

/// 统一入口模式：不绑定独立端口，只开一个入口监听（§4.1 目标形态）。
fn run_engine_entry(
    services: Vec<Service>,
    port: u16,
    accounts: Vec<String>,
    parent: Option<i32>,
) -> anyhow::Result<()> {
    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?;
    rt.block_on(serve_entry(services, port, accounts, parent))
}

async fn serve_entry(
    services: Vec<Service>,
    port: u16,
    accounts: Vec<String>,
    parent_arg: Option<i32>,
) -> anyhow::Result<()> {
    let state = Arc::new(EngineState::new(o2a_config::resolve_config_path(), None)?);
    // 顶层 entry 块：端口（CLI > config > 11010）/ 凭证覆盖 / 重名提供方指定
    let cfg_raw: serde_json::Value = std::fs::read_to_string(&state.config_path)
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or(serde_json::json!({}));
    let entry_cfg = o2a_config::resolve_entry_settings(&cfg_raw);
    let port = if port > 0 { port } else { entry_cfg.port };
    // 聚合单位 = 账号：config 的 entry.accounts 优先（桌面端勾选、热重载即时生效），
    // 为空才回退启动参数 --entry-accounts（也空 = 全部账号）。
    let accounts = if entry_cfg.accounts.is_empty() {
        accounts
    } else {
        entry_cfg.accounts.clone()
    };
    let services = pick_by_accounts(services, &accounts);
    // 参与账号（聚合单位 = 账号）：配置账号按同一口径过滤；没有服务的账号照样参与
    let all_accounts = pick_accounts(o2a_config::load_accounts_at(&state.config_path), &accounts);
    let top_token = cfg_raw
        .get("auth_token")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("")
        .trim()
        .to_string();
    // 账号聚合的名字来源：各参与账号的上游 /models（启动即拉，失败回退服务发布名）
    let upstream = entry::fetch_upstream_names(&all_accounts).await;
    // 账号直达：没有非钉选服务的账号 → 用它的端点 + 密钥直接转发
    let directs = entry::account_direct_services(&all_accounts, &services, &top_token);
    let mut states = Vec::new();
    for svc in services {
        tracing::info!(
            "入口装载: {} mode={} model={}",
            svc.name,
            svc.mode().as_str(),
            svc.model
        );
        states.push(state.build_service_state(svc));
    }
    for d in directs {
        tracing::info!("入口装载(账号直达): {}", d.name);
        states.push(state.build_service_state(d));
    }
    let es = Arc::new(entry::EntryState::build_with(
        states,
        all_accounts,
        upstream,
        &entry_cfg,
    ));
    // 重名检测提示（启用门禁在桌面端；引擎侧至少把歧义裸名打出来）
    // 重名检测提示（启用门禁在桌面端；引擎侧至少把跨账号重名打出来）
    for (name, accounts) in es.ambiguous_names() {
        tracing::warn!(
            "[重名检测] 裸名 '{name}' 由 {} 个账号提供（{}）；入口调用需用 账号名/{name}",
            accounts.len(),
            accounts.join(", ")
        );
    }
    let listener = bind_listener_with_reuse("127.0.0.1", port)?;
    tracing::info!(
        "统一入口启动: http://127.0.0.1:{port} （{} 个服务，{} 个对外名）",
        es.states.len(),
        es.candidates.len()
    );
    spawn_watchdog(parent_arg);
    // 可热重载入口：POST /_reload 按磁盘上的最新 config.json 重建名字表（端口不变）
    let app = entry::EntryApp::new(es, Arc::clone(&state), accounts, port);
    let router = entry::build_router(app);
    let (tx, mut rx) = tokio::sync::watch::channel(false);
    let join = tokio::spawn(async move {
        let _ = axum::serve(listener, router)
            .with_graceful_shutdown(async move {
                let _ = rx.changed().await;
            })
            .await;
    });
    tokio::signal::ctrl_c().await.ok();
    tracing::info!("收到中断信号，关闭统一入口");
    let _ = tx.send(true);
    let _ = tokio::time::timeout(Duration::from_secs(5), join).await;
    Ok(())
}
async fn serve_all(
    services: Vec<Service>,
    filter: Option<String>,
    parent_arg: Option<i32>,
) -> anyhow::Result<()> {
    let state = Arc::new(EngineState::new(o2a_config::resolve_config_path(), filter)?);
    let mut started: Vec<(String, state::RunnerHandle)> = Vec::new();
    for svc in services {
        match state.start_service(svc.clone()).await {
            Ok(handle) => {
                tracing::info!(
                    "代理启动: http://{}:{} mode={} target={} model={}",
                    svc.host,
                    svc.port,
                    svc.mode().as_str(),
                    svc.target_url(),
                    svc.model
                );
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
                tracing::error!("启动失败: {e:#}");
                for (_, h) in started {
                    h.shutdown().await;
                }
                return Err(e);
            }
        }
    }
    state
        .runners
        .write()
        .unwrap()
        .extend(started);

    // 父进程存活检测。优先用桌面端显式传入的 --parent（PID 在 spawn 前确定），
    // 不受引擎启动耗时影响：此前用启动时 getppid 快照，若父进程在引擎初始化
    // 期间就退出，快照会记到 1（launchd 收养的孤儿），getppid() 恒定等于它，
    // watchdog 永不触发，服务残留。
    spawn_watchdog(parent_arg);
    #[cfg(unix)]
    spawn_sighup_handler(state.clone());

    tokio::signal::ctrl_c().await.ok();
    tracing::info!("收到中断信号，关闭代理");
    state.shutdown_all().await;
    Ok(())
}

/// 父进程退出后自动关闭（对齐 `_parent_watchdog`：线程 2s 检查 getppid 变化）。
/// Windows 无 getppid 等价（Python os.getppid 在 Windows 可用但语义弱），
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
                    tracing::info!("无 --parent 且父进程为 init，跳过跟随退出检测");
                    return;
                }
                snap
            }
        };
        std::thread::spawn(move || loop {
            std::thread::sleep(Duration::from_secs(2));
            if unsafe { libc::getppid() } != parent {
                tracing::info!("检测到父进程已退出，代理自动关闭");
                std::process::exit(0);
            }
        });
    }
}

/// SIGHUP 热重载（仅 POSIX；Windows 走 POST /_reload，对齐 Python 注册逻辑）。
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
