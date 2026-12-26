//! 绑定网卡的并发 DNS 解析。端口与解析器固定；不调用系统 DNS 兜底。
use super::{
    dns::{self, Reply},
    nic::{Adapter, denied},
    policy::local_name,
};
use parking_lot::Mutex;
use reqwest::dns::{Addrs, Name, Resolve, Resolving};
use std::{
    collections::{HashMap, HashSet},
    io,
    net::{IpAddr, SocketAddr},
    sync::Arc,
    time::{Duration, Instant},
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    time::timeout,
};

#[derive(Clone)]
pub(super) struct Answer {
    pub ips: Vec<IpAddr>,
    pub until: Instant,
}
type Cell = Arc<tokio::sync::Mutex<Option<Answer>>>;
type DnsCache = Arc<Mutex<HashMap<(String, Option<IpAddr>), Cell>>>;
#[derive(Clone)]
pub(super) struct Resolver {
    pub adapter: Arc<Adapter>,
    cache: DnsCache,
}
fn valid(host: &str) -> bool {
    !host.is_empty()
        && host.len() <= 253
        && host.split('.').all(|s| {
            !s.is_empty()
                && s.len() <= 63
                && !s.starts_with('-')
                && !s.ends_with('-')
                && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
        })
}
fn private(name: &str) -> bool {
    local_name(name)
        || name.ends_with(".arpa")
        || name.ends_with(".onion")
        || name.ends_with(".corp")
        || name.ends_with(".intranet")
        || name.ends_with(".invalid")
        || name.ends_with(".test")
        || name.ends_with(".example")
}
fn can_ask(name: &str, server: IpAddr) -> bool {
    valid(name)
        && !(private(name) && dns::public(server))
        && name != "localhost"
        && !name.ends_with(".localhost")
}
fn invalid() -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        "网卡 DNS 未返回匹配的有效应答。",
    )
}

async fn exchange(adapter: &Adapter, server: IpAddr, name: &str, kind: u16) -> io::Result<Reply> {
    if !can_ask(name, server) {
        return Err(denied("不向公网 DNS 发送私有名称。"));
    }
    let port = 53;
    #[cfg(test)]
    let port = adapter.fixture.unwrap_or(port);
    let address = SocketAddr::new(server, port);
    let id = rand::random();
    let query = dns::question(id, name, kind);
    let socket = adapter.udp(address).await?;
    socket.send(&query).await?;
    let mut packet = vec![0; 65535];
    let len = socket.recv(&mut packet).await?;
    match dns::parse_reply(&packet[..len], id, name, kind).ok_or_else(invalid)? {
        Reply::Truncated => {}
        reply => return Ok(reply),
    }
    // UDP 置位 TC 时只允许使用同一张网卡和同一个服务器重查 TCP。
    let mut stream = adapter.tcp(address).await?;
    stream.write_u16(query.len() as u16).await?;
    stream.write_all(&query).await?;
    let len = stream.read_u16().await? as usize;
    stream.read_exact(&mut packet[..len]).await?;
    match dns::parse_reply(&packet[..len], id, name, kind).ok_or_else(invalid)? {
        Reply::Truncated => Err(invalid()),
        reply => Ok(reply),
    }
}
async fn lookup(
    adapter: &Adapter,
    server: IpAddr,
    name: &str,
    kind: u16,
) -> io::Result<Vec<(IpAddr, u64)>> {
    let mut ttl = dns::TTL;
    let mut next = name.to_owned();
    let mut seen = HashSet::new();
    for _ in 0..12 {
        if !seen.insert(next.clone()) {
            break;
        }
        match exchange(adapter, server, &next, kind).await? {
            Reply::Alias(alias, seconds) => {
                next = alias;
                ttl = ttl.min(seconds);
            }
            Reply::Data(mut entries) => {
                for (_, seconds) in &mut entries {
                    *seconds = (*seconds).min(ttl);
                }
                return Ok(entries);
            }
            Reply::Missing => {
                return Err(io::Error::new(
                    io::ErrorKind::NotFound,
                    "物理网卡 DNS 未找到该名称。",
                ));
            }
            Reply::Truncated => break,
        }
    }
    Err(invalid())
}
async fn records(
    adapter: &Adapter,
    servers: &[IpAddr],
    host: &str,
    kind: u16,
) -> io::Result<Vec<(IpAddr, u64)>> {
    if (kind == 1 && adapter.ipv4.is_none()) || (kind == 28 && adapter.ipv6.is_none()) {
        return Ok(vec![]);
    }
    let mut last = invalid();
    for &server in servers.iter().take(4) {
        if !adapter.checked_target(server) || !can_ask(host, server) {
            continue;
        }
        match timeout(
            Duration::from_millis(1450),
            lookup(adapter, server, host, kind),
        )
        .await
        {
            Ok(Ok(entries)) => return Ok(entries),
            Ok(Err(e)) if e.kind() == io::ErrorKind::NotFound => return Err(e),
            Ok(Err(e)) => last = e,
            Err(_) => last = io::Error::new(io::ErrorKind::TimedOut, "网卡 DNS 响应超时。"),
        }
    }
    Err(last)
}
impl Resolver {
    pub fn new(adapter: Adapter) -> Self {
        Self {
            adapter: Arc::new(adapter),
            cache: Default::default(),
        }
    }
    pub async fn resolve_name(&self, name: &str, specific: Option<IpAddr>) -> io::Result<Answer> {
        let answer = self.inspect(name, specific).await?;
        if answer
            .ips
            .iter()
            .any(|&ip| !self.adapter.checked_target(ip))
        {
            return Err(denied("网卡 DNS 返回不允许连接的地址。"));
        }
        Ok(answer)
    }
    // 原始应答仅用于汇总类型、数量和时限；实际拨号必须经上面的整组地址验证。
    pub async fn inspect(&self, name: &str, specific: Option<IpAddr>) -> io::Result<Answer> {
        let host = name
            .trim_matches(['[', ']'])
            .trim_end_matches('.')
            .to_ascii_lowercase();
        if let Ok(ip) = host.parse::<IpAddr>() {
            if !self.adapter.checked_target(ip) {
                return Err(denied("物理网卡不可连接该地址。"));
            }
            return Ok(Answer {
                ips: vec![ip],
                until: Instant::now() + Duration::from_secs(dns::TTL),
            });
        }
        if !valid(&host) {
            return Err(invalid());
        }
        let cell = {
            let mut cache = self.cache.lock();
            let key = (host.clone(), specific);
            if cache.len() >= 128 && !cache.contains_key(&key) {
                cache.retain(|_, v| {
                    Arc::strong_count(v) > 1
                        || v.try_lock().is_ok_and(|entry| {
                            entry.as_ref().is_some_and(|r| r.until > Instant::now())
                        })
                });
                if cache.len() >= 128
                    && let Some(old) = cache.keys().next().cloned()
                {
                    cache.remove(&old);
                }
            }
            cache.entry(key).or_default().clone()
        };
        // 同域名并行切片共用一次解析；不同域名和不同 DNS 服务器不互相等待。
        let mut saved = cell.lock().await;
        if let Some(data) = saved.as_ref().filter(|row| row.until > Instant::now()) {
            return Ok(data.clone());
        }
        #[cfg(test)]
        if self.adapter.fixture == Some(0) && host == "service.native.invalid" {
            return Ok(Answer {
                ips: vec![std::net::Ipv4Addr::LOCALHOST.into()],
                until: Instant::now() + Duration::from_secs(30),
            });
        }
        let servers = if let Some(ref server) = specific {
            std::slice::from_ref(server)
        } else {
            &self.adapter.dns_servers
        };
        if servers.is_empty() {
            return Err(denied("选定网卡没有可用 DNS 服务器。"));
        }
        let start = Instant::now();
        let (v4, v6) = tokio::join!(
            records(&self.adapter, servers, &host, 1),
            records(&self.adapter, servers, &host, 28)
        );
        if [&v4, &v6].iter().any(|v| {
            v.as_ref()
                .err()
                .is_some_and(|e| e.kind() == io::ErrorKind::NotFound)
        }) {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                "物理网卡 DNS 未找到该名称。",
            ));
        }
        let mut ips = Vec::new();
        let mut ttl = dns::TTL;
        let mut err = None;
        for family in [v4, v6] {
            match family {
                Ok(rows) => {
                    for (ip, seconds) in rows {
                        if !ips.contains(&ip) {
                            ips.push(ip);
                        }
                        ttl = ttl.min(seconds);
                    }
                }
                Err(e) => err = Some(e),
            }
        }
        if ips.is_empty() {
            return Err(err.unwrap_or_else(|| {
                io::Error::new(io::ErrorKind::NotFound, "物理网卡 DNS 没有返回地址记录。")
            }));
        }
        let answer = Answer {
            ips,
            until: start + Duration::from_secs(ttl),
        };
        *saved = Some(answer.clone());
        Ok(answer)
    }
}
impl Resolve for Resolver {
    fn resolve(&self, name: Name) -> Resolving {
        let resolver = self.clone();
        Box::pin(async move {
            let data = resolver.resolve_name(name.as_str(), None).await?;
            let addrs: Addrs = Box::new(data.ips.into_iter().map(|ip| SocketAddr::new(ip, 0)));
            Ok(addrs)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn no_private_names_or_invalid_labels_to_public_servers() {
        let public = "1.1.1.1".parse().unwrap();
        let private = "192.0.2.53".parse().unwrap();
        for name in [
            "printer",
            "private.lan",
            "host.internal",
            "secret.local",
            "app.localhost",
            "home.arpa",
            "bad..example",
            "-name.invalid",
        ] {
            assert!(!can_ask(name, public));
        }
        assert!(can_ask("files.lan", private));
        assert!(!can_ask("a.localhost", private));
    }
}
