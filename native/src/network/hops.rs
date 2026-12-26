//! 只对已通过官方服务 HTTPS 校验的直连入口测量。不会保存中间路由地址。
use super::nic::Adapter;
use std::{net::IpAddr, sync::Arc};
use tokio_util::sync::CancellationToken;

type Count = (Option<u8>, Option<u8>);
fn confirmed(mut echo: impl FnMut(u8) -> Option<bool>) -> Count {
    let (mut low, mut high) = (0, 30);
    if echo(high) != Some(true) {
        return (None, None);
    }
    while high - low > 1 {
        let mid = (low + high) / 2;
        if echo(mid) == Some(true) {
            high = mid;
        } else {
            low = mid;
        }
    }
    let previous = if low == 0 { Some(false) } else { echo(low) };
    if previous == Some(true) || echo(high) != Some(true) {
        return (None, None);
    }
    if previous == Some(false) {
        (Some(high), None)
    } else {
        (None, Some(high))
    }
}
pub(super) async fn measure(ip: IpAddr, adapter: Option<Arc<Adapter>>) -> Count {
    if cfg!(test) || !super::dns::public(ip) || adapter.as_ref().is_some_and(|a| !a.supports(ip)) {
        return (None, None);
    }
    let cancel = CancellationToken::new();
    let _guard = cancel.clone().drop_guard();
    tokio::task::spawn_blocking(move || {
        confirmed(|ttl| {
            if cancel.is_cancelled() {
                return None;
            }
            echo(ip, adapter.as_deref(), ttl)
        })
    })
    .await
    .unwrap_or_default()
}
#[cfg(windows)]
fn echo(ip: IpAddr, adapter: Option<&Adapter>, ttl: u8) -> Option<bool> {
    use std::{
        net::{Ipv4Addr, Ipv6Addr},
        ptr::{null, null_mut},
    };
    use windows_sys::Win32::{
        Foundation::{GetLastError, INVALID_HANDLE_VALUE},
        NetworkManagement::IpHelper::*,
        Networking::WinSock::*,
    };
    let opts = IP_OPTION_INFORMATION {
        Ttl: ttl,
        ..Default::default()
    };
    let mut buffer = [0u64; 64];
    let data = rand::random::<[u8; 16]>();
    let wait = if ttl == 30 { 1000 } else { 550 };
    let addr6 = |ip: Ipv6Addr| SOCKADDR_IN6 {
        sin6_family: AF_INET6,
        sin6_addr: IN6_ADDR {
            u: IN6_ADDR_0 { Byte: ip.octets() },
        },
        ..Default::default()
    };
    // 同步 ICMP 调用，缓冲区 512 字节并按 8 字节对齐；除目的地是否回复以外不处理响应内容。
    unsafe {
        let h = if ip.is_ipv4() {
            IcmpCreateFile()
        } else {
            Icmp6CreateFile()
        };
        if h.is_null() || h == INVALID_HANDLE_VALUE {
            return None;
        }
        let count = match ip {
            IpAddr::V4(dest) => IcmpSendEcho2Ex(
                h,
                null_mut(),
                None,
                null(),
                u32::from_ne_bytes(
                    adapter
                        .and_then(|a| a.ipv4)
                        .unwrap_or(Ipv4Addr::UNSPECIFIED)
                        .octets(),
                ),
                u32::from_ne_bytes(dest.octets()),
                data.as_ptr().cast(),
                data.len() as u16,
                &opts,
                buffer.as_mut_ptr().cast(),
                512,
                wait,
            ),
            IpAddr::V6(dest) => Icmp6SendEcho2(
                h,
                null_mut(),
                None,
                null(),
                &addr6(
                    adapter
                        .and_then(|a| a.ipv6)
                        .unwrap_or(Ipv6Addr::UNSPECIFIED),
                ),
                &addr6(dest),
                data.as_ptr().cast(),
                data.len() as u16,
                &opts,
                buffer.as_mut_ptr().cast(),
                512,
                wait,
            ),
        };
        let error = GetLastError();
        IcmpCloseHandle(h);
        if count == 0 {
            return (error == IP_TTL_EXPIRED_TRANSIT).then_some(false);
        }
        let (matches, status) = match ip {
            IpAddr::V4(dest) => {
                let reply = &*buffer.as_ptr().cast::<ICMP_ECHO_REPLY>();
                (
                    reply.Address == u32::from_ne_bytes(dest.octets()),
                    reply.Status,
                )
            }
            IpAddr::V6(dest) => {
                let reply = &*buffer.as_ptr().cast::<ICMPV6_ECHO_REPLY_LH>();
                (
                    reply.Address.sin6_addr.map(u16::from_be) == dest.segments(),
                    reply.Status,
                )
            }
        };
        if matches && status == 0 {
            Some(true)
        } else if status == IP_TTL_EXPIRED_TRANSIT {
            Some(false)
        } else {
            None
        }
    }
}
#[cfg(target_os = "macos")]
fn echo(ip: IpAddr, adapter: Option<&Adapter>, ttl: u8) -> Option<bool> {
    use socket2::{Domain, Protocol, Socket, Type};
    use std::{
        io::{Read, Write},
        net::SocketAddr,
        time::Duration,
    };
    let v4 = ip.is_ipv4();
    let target = SocketAddr::new(ip, 1);
    let protocol = if v4 {
        Protocol::ICMPV4
    } else {
        Protocol::ICMPV6
    };
    let mut socket = if let Some(adapter) = adapter {
        adapter.socket(target, Type::DGRAM, protocol).ok()?.0
    } else {
        Socket::new(Domain::for_address(target), Type::DGRAM, Some(protocol)).ok()?
    };
    socket.set_nonblocking(false).ok()?;
    socket
        .set_read_timeout(Some(Duration::from_millis(if ttl == 30 {
            1000
        } else {
            550
        })))
        .ok()?;
    if v4 {
        socket.set_ttl_v4(ttl.into()).ok()?;
    } else {
        socket.set_unicast_hops_v6(ttl.into()).ok()?;
    }
    socket.connect(&target.into()).ok()?;
    let mut data = rand::random::<[u8; 24]>();
    data[0] = if v4 { 8 } else { 128 };
    data[1..4].fill(0);
    if v4 {
        let mut sum = data
            .as_chunks::<2>()
            .0
            .iter()
            .map(|v| u16::from_be_bytes(*v) as u32)
            .sum::<u32>();
        while sum > 65535 {
            sum = (sum >> 16) + (sum & 65535);
        }
        data[2..4].copy_from_slice(&(!(sum as u16)).to_be_bytes());
    }
    socket.write_all(&data).ok()?;
    let mut buf = [0u8; 512];
    let n = socket.read(&mut buf).ok()?;
    let offset = if v4 && buf[0] >> 4 == 4 {
        (buf[0] & 15) as usize * 4
    } else {
        0
    };
    let answer = buf[..n].get(offset..)?;
    if answer.first() == Some(&(if v4 { 0 } else { 129 }))
        && answer.get(8..24) == Some(&data[8..24])
    {
        Some(true)
    } else {
        None
    }
}
#[cfg(not(any(windows, target_os = "macos")))]
fn echo(_: IpAddr, _: Option<&Adapter>, _: u8) -> Option<bool> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_report_confirmed_hops_or_upper_bound() {
        assert_eq!(confirmed(|ttl| Some(ttl >= 8)), (Some(8), None));
        assert_eq!(confirmed(|ttl| (ttl >= 5).then_some(true)), (None, Some(5)));
        assert_eq!(confirmed(|_| None), (None, None));
        let mut seen = 0;
        assert_eq!(
            confirmed(|ttl| {
                seen += 1;
                (seen < 3).then_some(ttl >= 15)
            }),
            (None, None)
        );
    }
}
