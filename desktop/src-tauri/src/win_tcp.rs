//! Windows 监听表查询：`GetExtendedTcpTable(TCP_TABLE_OWNER_PID_LISTENER)`。
//!
//! 用途：判断「某端口是否有进程在 listen」，替代 connect 探测。
//! 动机：Windows 上连未监听的端口不返回 RST 而是丢弃 SYN，connect 必须烧满超时
//! （实测 200ms/端口；mac/Linux 回环未监听端口立即 RST，~0.2ms）。逐服务探测的
//! get_status / 端口预检 / reload / 额度刷新因此被放大成秒级。查监听表是一次系统
//! 调用（~1ms），且不受 accept 队列占满影响（connect 在队列满时会误判为未监听）。

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

const AF_INET: u32 = 2;
const AF_INET6: u32 = 23;
const TCP_TABLE_OWNER_PID_LISTENER: u32 = 3;
const NO_ERROR: u32 = 0;
const ERROR_INSUFFICIENT_BUFFER: u32 = 122;

/// `MIB_TCPROW_OWNER_PID`：IPv4 表行（24 字节）。
/// 字段顺序照 SDK `tcpmib.h`：remote 地址/端口在 owning_pid 之前（漏了它们会步长错位）。
#[repr(C)]
struct MibTcpRowOwnerPid {
    #[allow(dead_code)]
    state: u32,
    local_addr: u32,
    local_port: u32,
    #[allow(dead_code)]
    remote_addr: u32,
    #[allow(dead_code)]
    remote_port: u32,
    #[allow(dead_code)]
    owning_pid: u32,
}

/// `MIB_TCP6ROW_OWNER_PID`：IPv6 表行（56 字节）
#[repr(C)]
struct MibTcp6RowOwnerPid {
    local_addr: [u8; 16],
    #[allow(dead_code)]
    local_scope_id: u32,
    local_port: u32,
    #[allow(dead_code)]
    remote_addr: [u8; 16],
    #[allow(dead_code)]
    remote_scope_id: u32,
    #[allow(dead_code)]
    remote_port: u32,
    #[allow(dead_code)]
    state: u32,
    #[allow(dead_code)]
    owning_pid: u32,
}

#[link(name = "iphlpapi")]
extern "system" {
    fn GetExtendedTcpTable(
        table: *mut u8,
        size: *mut u32,
        order: i32,
        af: u32,
        table_class: u32,
        reserved: u32,
    ) -> u32;
}

/// 取回指定地址族的 LISTEN 表原始缓冲（首 4 字节为行数）。
/// 查询失败返回 None，由调用方回退 connect 探测。
fn listener_table(af: u32) -> Option<Vec<u8>> {
    // 首次以空缓冲探所需大小：预期 ERROR_INSUFFICIENT_BUFFER 并回填 size
    let mut size: u32 = 0;
    let ret = unsafe {
        GetExtendedTcpTable(
            std::ptr::null_mut(),
            &mut size,
            0,
            af,
            TCP_TABLE_OWNER_PID_LISTENER,
            0,
        )
    };
    if ret != ERROR_INSUFFICIENT_BUFFER {
        return None;
    }
    // 两次调用之间表可能变长 → 按新 size 重试（上限 3 次）
    for _ in 0..3 {
        let mut buf = vec![0u8; size as usize];
        let ret = unsafe {
            GetExtendedTcpTable(
                buf.as_mut_ptr(),
                &mut size,
                0,
                af,
                TCP_TABLE_OWNER_PID_LISTENER,
                0,
            )
        };
        if ret == NO_ERROR {
            return Some(buf);
        }
        if ret != ERROR_INSUFFICIENT_BUFFER {
            return None;
        }
    }
    None
}

fn row_count(buf: &[u8]) -> usize {
    u32::from_ne_bytes([buf[0], buf[1], buf[2], buf[3]]) as usize
}

/// 表内 `dwLocalPort` 为网络字节序、存放在 DWORD 低 16 位。
fn decode_port(raw: u32) -> u16 {
    u16::from_be((raw & 0xFFFF) as u16)
}

fn read_u32(buf: &[u8], off: usize) -> u32 {
    u32::from_ne_bytes([buf[off], buf[off + 1], buf[off + 2], buf[off + 3]])
}

/// IPv4 表内所有 LISTEN 端点（`dwLocalAddr` 按内存序即网络序存放）。
fn listeners_v4() -> Option<Vec<(IpAddr, u16)>> {
    let buf = listener_table(AF_INET)?;
    let stride = std::mem::size_of::<MibTcpRowOwnerPid>();
    let addr_off = std::mem::offset_of!(MibTcpRowOwnerPid, local_addr);
    let port_off = std::mem::offset_of!(MibTcpRowOwnerPid, local_port);
    let mut out = Vec::new();
    for i in 0..row_count(&buf) {
        let row = 4 + i * stride;
        if row + stride > buf.len() {
            break;
        }
        let addr = read_u32(&buf, row + addr_off).to_ne_bytes();
        out.push((
            IpAddr::V4(Ipv4Addr::from(addr)),
            decode_port(read_u32(&buf, row + port_off)),
        ));
    }
    Some(out)
}

/// IPv6 表内所有 LISTEN 端点。
fn listeners_v6() -> Option<Vec<(IpAddr, u16)>> {
    let buf = listener_table(AF_INET6)?;
    let stride = std::mem::size_of::<MibTcp6RowOwnerPid>();
    let addr_off = std::mem::offset_of!(MibTcp6RowOwnerPid, local_addr);
    let port_off = std::mem::offset_of!(MibTcp6RowOwnerPid, local_port);
    let mut out = Vec::new();
    for i in 0..row_count(&buf) {
        let row = 4 + i * stride;
        if row + stride > buf.len() {
            break;
        }
        let mut addr = [0u8; 16];
        addr.copy_from_slice(&buf[row + addr_off..row + addr_off + 16]);
        out.push((
            IpAddr::V6(Ipv6Addr::from(addr)),
            decode_port(read_u32(&buf, row + port_off)),
        ));
    }
    Some(out)
}

/// `host:port` 是否有进程在 listen。
///
/// - `None`：`host` 不是 IP 字面量，或两次表查询都失败 → 调用方回退 connect 探测
/// - `Some(false)`：表可用且无匹配端点
///
/// 匹配规则：端口相同且（表内地址为通配 `0.0.0.0`/`::`，或与 `host` 完全一致）。
/// 不做跨地址族通配匹配：Windows 的 `::` 默认 `IPV6_V6ONLY=1`，不接收 IPv4 连接，
/// 匹配会把未监听误判成监听（后果是服务无法启动）。
pub fn is_listening(host: &str, port: u16) -> Option<bool> {
    let ip: IpAddr = host.parse().ok()?;
    let (v4, v6) = (listeners_v4(), listeners_v6());
    if v4.is_none() && v6.is_none() {
        return None;
    }
    let hit = |list: &Option<Vec<(IpAddr, u16)>>| {
        list.as_ref()
            .map(|l| {
                l.iter()
                    .any(|(a, p)| *p == port && (a.is_unspecified() || *a == ip))
            })
            .unwrap_or(false)
    };
    Some(hit(&v4) || hit(&v6))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;

    /// 监听中的端口：本地起一个 listener，表查询应命中
    #[test]
    fn listening_port_hit() {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = l.local_addr().unwrap().port();
        assert_eq!(is_listening("127.0.0.1", port), Some(true));
    }

    /// 通配地址绑定：查具体回环地址也应命中
    #[test]
    fn wildcard_bind_hit() {
        let l = TcpListener::bind("0.0.0.0:0").unwrap();
        let port = l.local_addr().unwrap().port();
        assert_eq!(is_listening("127.0.0.1", port), Some(true));
    }

    /// IPv6 回环绑定：IPv6 表行步长（56 字节）与端口偏移正确
    #[test]
    fn ipv6_loopback_hit() {
        let Ok(l) = TcpListener::bind("[::1]:0") else {
            return; // 系统未启用 IPv6
        };
        let port = l.local_addr().unwrap().port();
        assert_eq!(is_listening("::1", port), Some(true));
    }

    /// 关闭的端口：拿一个 listener 的端口后释放，表内应无端点
    #[test]
    fn closed_port_miss() {
        let port = {
            let l = TcpListener::bind("127.0.0.1:0").unwrap();
            l.local_addr().unwrap().port()
        };
        assert_eq!(is_listening("127.0.0.1", port), Some(false));
    }

    /// 非 IP 字面量 → 交回退路径（connect 探测）
    #[test]
    fn non_ip_host_falls_back() {
        assert_eq!(is_listening("localhost", 11011), None);
    }

    /// 与 connect 探测结论一致（监听 / 关闭两种情形）
    #[test]
    fn agrees_with_connect_probe() {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let open = l.local_addr().unwrap().port();
        let closed = {
            let l2 = TcpListener::bind("127.0.0.1:0").unwrap();
            l2.local_addr().unwrap().port()
        };
        assert_eq!(
            is_listening("127.0.0.1", open),
            Some(crate::port_open("127.0.0.1", open))
        );
        assert_eq!(
            is_listening("127.0.0.1", closed),
            Some(crate::port_open("127.0.0.1", closed))
        );
    }
}
