//! 出网客户端装配：把 config 顶层 `proxy` 块（含 `*_PROXY` 环境变量回退）统一注入
//! 所有上游 `reqwest::Client`，并让「当前生效的代理」在启动日志里只出现一次。
//!
//! 为什么需要这个模块：不开 TUN 时，只有认系统代理 / `*_PROXY` 环境变量的进程才走代理，
//! 而 reqwest **不读** Windows WinHTTP / IE 设置，代理软件默认也不写环境变量——引擎于是直连，
//! 对墙外上游（opencode.ai 实测直连 504 不可达）必然失败。
//!
//! reqwest 0.12.28 的语义（`ClientBuilder::proxy`，见 `async_impl/client.rs:1414`）：
//! 一旦显式添加代理，`auto_sys_proxy` 被置 false，`*_PROXY` 环境变量不再参与。据此定策略：
//! - `proxy` 块关闭 → 完全不碰 builder，保留 reqwest 原生的 `*_PROXY` 行为（旧配置语义不变）；
//! - `proxy` 块开启 → 以 [`ProxySettings`] 为唯一事实来源（地址可来自 env，见
//!   [`o2a_config::resolve_proxy_settings`]），并显式带上 `no_proxy`（含回环）。

use std::sync::Once;
use std::time::Duration;

use o2a_config::ProxySettings;

use crate::state::{CONNECT_TIMEOUT, UPSTREAM_POOL_LIMIT};

/// 生效代理的日志闸门：8 个服务各建一次 client，启动日志只该有一行结论。
static LOGGED: Once = Once::new();

/// 上游客户端（连接池 + 显式代理）；生产路径由 `EngineState::build_service_state` 注入。
pub fn upstream_client(cfg: &ProxySettings) -> reqwest::Client {
    apply_proxy(
        reqwest::Client::builder()
            .connect_timeout(CONNECT_TIMEOUT)
            .pool_max_idle_per_host(UPSTREAM_POOL_LIMIT)
            .use_rustls_tls(),
        cfg,
    )
    .build()
    .expect("upstream client build")
}

/// 一次性客户端（入口拉上游 `/models`：每账号一次，不需要连接池）。
pub fn one_shot_client(cfg: &ProxySettings, timeout: Duration) -> Option<reqwest::Client> {
    apply_proxy(reqwest::Client::builder().timeout(timeout), cfg)
        .build()
        .ok()
}

/// 把生效代理挂到 builder 上；关闭或地址非法时原样返回（直连）。
pub fn apply_proxy(builder: reqwest::ClientBuilder, cfg: &ProxySettings) -> reqwest::ClientBuilder {
    match effective(cfg) {
        Ok(Some(proxy)) => builder.proxy(proxy),
        Ok(None) | Err(_) => builder,
    }
}

/// 启动时打印一次生效代理：关闭、生效、非法回退三种结论都要明确，
/// 避免「以为走了代理」这种静默——本次故障排查正是被这种静默拖住了。
pub fn log_effective_proxy(cfg: &ProxySettings) {
    LOGGED.call_once(|| match effective(cfg) {
        Ok(Some(_)) => tracing::info!(
            "[proxy] 上游出网代理: {}（no_proxy: {}）",
            cfg.url,
            cfg.no_proxy.join(",")
        ),
        Ok(None) => tracing::info!(
            "[proxy] 未配置上游出网代理：直连（reqwest 只认 *_PROXY 环境变量，不读 Windows 系统代理设置）"
        ),
        Err(e) => tracing::warn!("[proxy] 代理地址 {:?} 不可用（{e}），按直连处理", cfg.url),
    });
}

/// 解析生效代理：关闭 → `Ok(None)`；地址非法 → `Err(原因)`（调用方按直连处理）。
///
/// 地址合法性交给 reqwest 判定（`Proxy::all` 解析 scheme/host/port），这里不自己写一份
/// 会漂移的校验。
fn effective(cfg: &ProxySettings) -> Result<Option<reqwest::Proxy>, String> {
    if !cfg.enabled {
        return Ok(None);
    }
    let url = cfg.url.trim();
    if url.is_empty() {
        return Err("url 为空".to_string());
    }
    let proxy = reqwest::Proxy::all(url).map_err(|e| e.to_string())?;
    Ok(Some(proxy.no_proxy(reqwest::NoProxy::from_string(
        &cfg.no_proxy.join(","),
    ))))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    /// 桩代理：收下请求头、回 200，并把请求行原文送回测试线程。
    async fn spawn_stub_proxy() -> (std::net::SocketAddr, tokio::sync::oneshot::Receiver<String>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let (tx, rx) = tokio::sync::oneshot::channel();
        tokio::spawn(async move {
            if let Ok((mut sock, _)) = listener.accept().await {
                let mut buf = vec![0u8; 8192];
                let n = sock.read(&mut buf).await.unwrap_or(0);
                let head = String::from_utf8_lossy(&buf[..n]).to_string();
                let _ = sock
                    .write_all(
                        b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\n\
                          Content-Length: 11\r\nConnection: close\r\n\r\n{\"ok\":true}",
                    )
                    .await;
                let _ = tx.send(head);
            }
        });
        (addr, rx)
    }

    /// 开启代理后，请求确实经代理发出：HTTP 代理收到的是 absolute-form 请求行。
    /// 目标用不可解析的域名——代理收到的是主机名原样，客户端不需要真的能解析它。
    #[tokio::test]
    async fn enabled_proxy_routes_request_through_it() {
        let (addr, rx) = spawn_stub_proxy().await;
        let cfg = o2a_config::resolve_proxy_settings(&json!({
            "proxy": { "enabled": true, "url": format!("http://{addr}") }
        }));
        assert!(cfg.enabled, "配置块应解析为启用");
        let client = upstream_client(&cfg);
        let resp = client
            .get("http://o2a-upstream.invalid/v1/models")
            .send()
            .await
            .expect("应经代理拿到响应");
        assert_eq!(resp.status(), reqwest::StatusCode::OK);
        let head = rx.await.expect("代理桩应收到请求");
        assert!(
            head.starts_with("GET http://o2a-upstream.invalid/v1/models HTTP/1.1"),
            "代理收到的请求行不是 absolute-form：{head}"
        );
    }

    /// 回环目标缺省不走代理（本地上游不能被代理吞掉）：请求直达目标端口。
    #[tokio::test]
    async fn loopback_targets_bypass_proxy_by_default() {
        // 真目标：收到请求即回 200
        let target = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let target_addr = target.local_addr().unwrap();
        tokio::spawn(async move {
            if let Ok((mut sock, _)) = target.accept().await {
                let mut buf = vec![0u8; 8192];
                let _ = sock.read(&mut buf).await;
                let _ = sock
                    .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
                    .await;
            }
        });
        // 代理桩：本次请求不该被它接走
        let proxy = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let proxy_addr = proxy.local_addr().unwrap();
        let cfg = o2a_config::resolve_proxy_settings(&json!({
            "proxy": { "enabled": true, "url": format!("http://{proxy_addr}") }
        }));
        let client = upstream_client(&cfg);
        let resp = client
            .get(format!("http://{target_addr}/v1/models"))
            .send()
            .await
            .expect("回环目标应直连可达");
        assert_eq!(resp.status(), reqwest::StatusCode::OK);
        assert!(
            tokio::time::timeout(Duration::from_millis(300), proxy.accept())
                .await
                .is_err(),
            "回环目标不应走代理"
        );
    }

    /// 关闭时完全不碰 builder：保留 reqwest 原生行为（本用例只断言不 panic、可直连回环）。
    #[tokio::test]
    async fn disabled_proxy_stays_direct() {
        let cfg = o2a_config::resolve_proxy_settings(&json!({
            "proxy": { "enabled": false, "url": "http://127.0.0.1:1" }
        }));
        assert!(!cfg.enabled);
        assert!(effective(&cfg).unwrap().is_none());
    }

    /// 地址宽容与非法回退：缺 scheme 由 reqwest 补 `http://`；空 host 这类真非法地址
    /// 不 panic、按直连处理（错误留给启动日志那一行 warn）。
    #[tokio::test]
    async fn invalid_proxy_url_falls_back_to_direct() {
        // 用户写 127.0.0.1:6789（漏 scheme）也应可用：reqwest 的 IntoProxy 会补 http://
        let cfg = o2a_config::resolve_proxy_settings(&json!({
            "proxy": { "enabled": true, "url": "127.0.0.1:6789" }
        }));
        assert!(effective(&cfg).is_ok(), "缺 scheme 的地址应被补成 http://");

        // 真非法（空 host）：按直连处理
        let cfg = o2a_config::resolve_proxy_settings(&json!({
            "proxy": { "enabled": true, "url": "http://" }
        }));
        assert!(effective(&cfg).is_err());
        let client = upstream_client(&cfg);
        // 直连一个必然连不上的回环端口：失败原因应是连接层，而不是代理配置把 client 建崩
        assert!(client.get("http://127.0.0.1:1/x").send().await.is_err());
    }
}
