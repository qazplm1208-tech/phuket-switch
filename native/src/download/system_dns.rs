//! 仅供 --skip-proxy 使用。没有显式 DNS 时沿用系统解析；指定后只询问用户选择的解析器。
use crate::{Error, Result};
use reqwest::dns::{Addrs, Name, Resolve, Resolving};
use std::{
    collections::{HashMap, HashSet},
    io,
    net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr},
    sync::Arc,
    time::{Duration, Instant},
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpStream, UdpSocket},
    time::timeout,
};

fn invalid() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "指定 DNS 未返回有效记录。")
}

fn servers(values: &[String]) -> Result<Vec<SocketAddr>> {
    if values.len() > 4 {
        return Err(Error::bad("最多指定四个 DNS 服务器。"));
    }
    values
        .iter()
        .map(|raw| {
            let ip = raw
                .parse::<IpAddr>()
                .ok()
                .filter(|ip| !ip.is_unspecified() && !ip.is_multicast())
                .ok_or_else(|| Error::bad("无效的 DNS 地址。"))?;
            Ok(SocketAddr::new(ip, 53))
        })
        .collect()
}

fn public(ip: IpAddr) -> bool {
    match ip.to_canonical() {
        IpAddr::V4(v) => {
            !(v.is_loopback() || v.is_private() || v.is_link_local() || v.is_documentation())
        }
        IpAddr::V6(v) => !(v.is_loopback() || v.is_unique_local() || v.is_unicast_link_local()),
    }
}

fn question(host: &str, server: SocketAddr, kind: u16, id: u16) -> io::Result<Vec<u8>> {
    if host.is_empty()
        || host.len() > 253
        || host == "localhost"
        || host.ends_with(".localhost")
        || (public(server.ip())
            && (!host.contains('.')
                || [
                    ".local",
                    ".internal",
                    ".home",
                    ".lan",
                    ".corp",
                    ".intranet",
                    ".arpa",
                    ".onion",
                ]
                .iter()
                .any(|suffix| host.ends_with(suffix))))
    {
        return Err(invalid());
    }
    let mut packet = Vec::with_capacity(host.len() + 18);
    for value in [id, 0x0100, 1, 0, 0, 0] {
        packet.extend(value.to_be_bytes());
    }
    for label in host.split('.') {
        if label.is_empty()
            || label.len() > 63
            || label.starts_with('-')
            || label.ends_with('-')
            || !label
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-')
        {
            return Err(invalid());
        }
        packet.push(label.len() as u8);
        packet.extend(label.as_bytes());
    }
    packet.push(0);
    packet.extend(kind.to_be_bytes());
    packet.extend(1u16.to_be_bytes());
    Ok(packet)
}

fn word(bytes: &[u8], pos: usize) -> Option<u16> {
    Some(u16::from_be_bytes(
        bytes.get(pos..pos + 2)?.try_into().ok()?,
    ))
}

fn name_at(bytes: &[u8], pos: &mut usize) -> Option<String> {
    let mut result = String::new();
    let mut cursor = *pos;
    let mut jump = false;
    for _ in 0..128 {
        let n = *bytes.get(cursor)?;
        if n & 0xc0 == 0xc0 {
            let to = (word(bytes, cursor)? & 0x3fff) as usize;
            if to >= cursor {
                return None;
            }
            if !jump {
                *pos = cursor + 2;
            }
            jump = true;
            cursor = to;
            continue;
        }
        cursor += 1;
        if n == 0 {
            if !jump {
                *pos = cursor;
            }
            return Some(result);
        }
        if n > 63 {
            return None;
        }
        let end = cursor + n as usize;
        let label = std::str::from_utf8(bytes.get(cursor..end)?).ok()?;
        if label.contains('.') || !label.is_ascii() {
            return None;
        }
        if !result.is_empty() {
            result.push('.');
        }
        result.push_str(&label.to_ascii_lowercase());
        if result.len() > 253 {
            return None;
        }
        cursor = end;
    }
    None
}

enum Reply {
    Truncated,
    Data(Vec<IpAddr>, u32),
    Alias(String, u32),
}

fn parse(bytes: &[u8], host: &str, kind: u16, id: u16) -> Option<Reply> {
    let flags = word(bytes, 2)?;
    if word(bytes, 0)? != id || flags & 0xf800 != 0x8000 || word(bytes, 4)? != 1 {
        return None;
    }
    let mut pos = 12;
    if name_at(bytes, &mut pos)? != host || word(bytes, pos)? != kind || word(bytes, pos + 2)? != 1
    {
        return None;
    }
    if flags & 0x0200 != 0 {
        return Some(Reply::Truncated);
    }
    if flags & 15 != 0 {
        return None;
    }
    pos += 4;
    let count = word(bytes, 6)?;
    if count > 256 {
        return None;
    }
    let mut records = Vec::new();
    let mut aliases = HashMap::new();
    for _ in 0..count {
        let owner = name_at(bytes, &mut pos)?;
        let typ = word(bytes, pos)?;
        if word(bytes, pos + 2)? != 1 {
            return None;
        }
        let ttl = u32::from_be_bytes(bytes.get(pos + 4..pos + 8)?.try_into().ok()?);
        let len = word(bytes, pos + 8)? as usize;
        pos += 10;
        let raw = bytes.get(pos..pos + len)?;
        match typ {
            5 => {
                let mut p = pos;
                let alias = name_at(bytes, &mut p)?;
                if p != pos + len {
                    return None;
                }
                aliases.insert(owner, (alias, ttl));
            }
            1 if typ == kind => records.push((
                owner,
                IpAddr::V4(Ipv4Addr::from(<[u8; 4]>::try_from(raw).ok()?)),
                ttl,
            )),
            28 if typ == kind => records.push((
                owner,
                IpAddr::V6(Ipv6Addr::from(<[u8; 16]>::try_from(raw).ok()?)),
                ttl,
            )),
            _ => {}
        }
        pos += len;
    }
    let mut canonical = host;
    let mut ttl = 120;
    for _ in 0..12 {
        if let Some((next, t)) = aliases.get(canonical) {
            canonical = next;
            ttl = ttl.min(*t);
        } else {
            let ips = records
                .into_iter()
                .filter(|(owner, _, _)| owner == canonical)
                .map(|(_, ip, t)| {
                    ttl = ttl.min(t);
                    ip
                })
                .collect::<Vec<_>>();
            return Some(if ips.is_empty() && canonical != host {
                Reply::Alias(canonical.to_owned(), ttl)
            } else {
                Reply::Data(ips, ttl)
            });
        }
    }
    None
}

async fn query(server: SocketAddr, host: &str, kind: u16) -> io::Result<Reply> {
    let id = rand::random();
    let packet = question(host, server, kind, id)?;
    let socket = UdpSocket::bind(if server.is_ipv4() {
        "0.0.0.0:0"
    } else {
        "[::]:0"
    })
    .await?;
    socket.connect(server).await?;
    socket.send(&packet).await?;
    let mut reply = vec![0u8; 65535];
    let n = socket.recv(&mut reply).await?;
    let result = parse(&reply[..n], host, kind, id).ok_or_else(invalid)?;
    if !matches!(result, Reply::Truncated) {
        return Ok(result);
    }
    let mut tcp = TcpStream::connect(server).await?;
    tcp.write_u16(packet.len() as u16).await?;
    tcp.write_all(&packet).await?;
    let n = tcp.read_u16().await? as usize;
    tcp.read_exact(&mut reply[..n]).await?;
    parse(&reply[..n], host, kind, id).ok_or_else(invalid)
}

async fn lookup(
    servers: &[SocketAddr],
    host: &str,
    kind: u16,
    limit: Duration,
) -> (Vec<IpAddr>, u32) {
    for &server in servers {
        let mut name = host.to_owned();
        let mut seen = HashSet::new();
        let mut ttl = 120;
        while seen.len() < 12 && seen.insert(name.clone()) {
            match timeout(
                limit.min(Duration::from_secs(3)),
                query(server, &name, kind),
            )
            .await
            {
                Ok(Ok(Reply::Data(ips, t))) => return (ips, ttl.min(t)),
                Ok(Ok(Reply::Alias(next, t))) => {
                    name = next;
                    ttl = ttl.min(t);
                }
                _ => break,
            }
        }
    }
    (Vec::new(), 120)
}

async fn resolve(
    servers: &[SocketAddr],
    host: &str,
    limit: Duration,
) -> io::Result<(Vec<IpAddr>, u32)> {
    let host = host.trim_end_matches('.').to_ascii_lowercase();
    let ((mut ips, a), (v6, b)) = tokio::join!(
        lookup(servers, &host, 1, limit),
        lookup(servers, &host, 28, limit)
    );
    ips.extend(v6);
    if ips.is_empty() {
        return Err(invalid());
    }
    Ok((ips, a.min(b)))
}

type Cache = HashMap<String, (Instant, Vec<IpAddr>)>;
struct Resolver {
    servers: Vec<SocketAddr>,
    limit: Duration,
    cache: Arc<tokio::sync::Mutex<Cache>>,
}

impl Resolve for Resolver {
    fn resolve(&self, name: Name) -> Resolving {
        let host = name.as_str().to_owned();
        let servers = self.servers.clone();
        let cache = self.cache.clone();
        let limit = self.limit;
        Box::pin(async move {
            let saved = cache
                .lock()
                .await
                .get(&host)
                .filter(|v| v.0 > Instant::now())
                .map(|v| v.1.clone());
            let addresses = if let Some(addrs) = saved {
                addrs
            } else {
                let (ips, ttl) = timeout(limit, resolve(&servers, &host, limit)).await??;
                let mut map = cache.lock().await;
                if map.len() >= 256 {
                    map.retain(|_, v| v.0 > Instant::now());
                }
                if ttl > 0 && map.len() < 256 {
                    map.insert(
                        host,
                        (
                            Instant::now() + Duration::from_secs(ttl as u64),
                            ips.clone(),
                        ),
                    );
                }
                ips
            };
            Ok(Box::new(addresses.into_iter().map(|ip| SocketAddr::new(ip, 0))) as Addrs)
        })
    }
}

/// 系统出口解析。仅处理当前下载地址，用于 HTTP、种子跟踪器和明确的对端。
pub async fn system_resolve(
    dns: &[String],
    host: &str,
    port: u16,
    timeout_limit: Duration,
) -> Result<Vec<SocketAddr>> {
    let host = host.trim_matches(['[', ']']);
    if let Ok(ip) = host.parse::<IpAddr>() {
        return Ok(vec![SocketAddr::new(ip, port)]);
    }
    let resolver = servers(dns)?;
    let failed = || Error::upstream("无法在所选线路解析下载地址。");
    let addresses = timeout(timeout_limit, async {
        if resolver.is_empty() {
            Ok::<Vec<SocketAddr>, io::Error>(tokio::net::lookup_host((host, port)).await?.collect())
        } else {
            let (ips, _) = resolve(&resolver, host, timeout_limit).await?;
            Ok(ips
                .into_iter()
                .map(|ip| SocketAddr::new(ip, port))
                .collect())
        }
    })
    .await
    .map_err(|_| failed())?
    .map_err(|_| failed())?;
    if addresses.is_empty() {
        return Err(failed());
    }
    Ok(addresses)
}

pub fn system_client(dns: &[String], limit: Duration) -> Result<reqwest::Client> {
    let mut builder = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .no_gzip()
        .no_brotli()
        .no_deflate()
        .no_zstd()
        .connect_timeout(limit)
        .pool_max_idle_per_host(16);
    if !dns.is_empty() {
        builder = builder.dns_resolver(Arc::new(Resolver {
            servers: servers(dns)?,
            limit,
            cache: Arc::default(),
        }));
    }
    builder
        .build()
        .map_err(|_| Error::upstream("无法建立系统路由下载客户端。"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validate_response_id_qname_alias_and_dns_policy() {
        let private = "192.0.2.53:53".parse().unwrap();
        let public = "1.1.1.1:53".parse().unwrap();
        assert!(question("office.internal", public, 1, 42).is_err());
        assert!(question("broken..name", private, 1, 42).is_err());
        let mut packet = question("file.example", private, 1, 42).unwrap();
        packet[2..4].copy_from_slice(&0x8180u16.to_be_bytes());
        packet[6..8].copy_from_slice(&2u16.to_be_bytes());
        packet.extend([
            0xc0, 12, 0, 5, 0, 1, 0, 0, 0, 40, 0, 6, 3, b'c', b'd', b'n', 0xc0, 17,
        ]);
        packet.extend([
            3, b'c', b'd', b'n', 0xc0, 17, 0, 1, 0, 1, 0, 0, 0, 20, 0, 4, 192, 0, 2, 9,
        ]);
        let Some(Reply::Data(ips, ttl)) = parse(&packet, "file.example", 1, 42) else {
            panic!("无法解析本地 DNS 样本")
        };
        assert_eq!(ips, ["192.0.2.9".parse::<IpAddr>().unwrap()]);
        assert_eq!(ttl, 20);
        assert!(parse(&packet, "file.example", 28, 42).is_none());
        assert!(parse(&packet, "other.example", 1, 42).is_none());
        assert!(parse(&packet, "file.example", 1, 43).is_none());
        packet[2] = 0x83;
        assert!(matches!(
            parse(&packet, "file.example", 1, 42),
            Some(Reply::Truncated)
        ));
        assert!(name_at(&[0xc0, 0], &mut 0).is_none());
    }

    #[tokio::test]
    async fn literal_addresses_never_require_dns() {
        let out = system_resolve(
            &["192.0.2.53".into()],
            "[::1]",
            80,
            Duration::from_millis(20),
        )
        .await
        .unwrap();
        assert_eq!(out, ["[::1]:80".parse::<SocketAddr>().unwrap()]);
        assert!(system_client(&["bad".into()], Duration::from_secs(1)).is_err());
    }
}
