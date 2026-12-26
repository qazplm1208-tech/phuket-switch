//! 物理出口只约束本进程创建的套接字，不写系统路由、代理或 DNS。
use super::{Error, Result, bound_dns::Resolver, dns, transport};
use serde::Serialize;
use serde_json::{Value, json};
use socket2::{Domain, Protocol, Socket, Type};
use std::{
    io,
    net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, SocketAddrV6},
    sync::Arc,
    time::Duration,
};
use tokio::net::{TcpSocket, TcpStream, UdpSocket};

pub(super) const NO_ROUTE: &str =
    "找不到在线且具有默认网关和可用地址的物理网卡，请检查网卡名称或索引。";

#[derive(Default, Clone)]
pub(super) struct Row {
    pub name: String,
    pub description: String,
    pub index: u32,
    pub index6: u32,
    pub addresses: Vec<IpAddr>,
    pub servers: Vec<IpAddr>,
    pub defaults: Vec<(IpAddr, u64)>,
}
#[derive(Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub(super) struct Adapter {
    pub name: String,
    pub description: String,
    pub index: u32,
    pub ipv4: Option<Ipv4Addr>,
    pub ipv6: Option<Ipv6Addr>,
    pub gateway: IpAddr,
    pub metric: u64,
    pub dns_servers: Vec<IpAddr>,
    system_route: bool,
    #[serde(skip)]
    pub index6: u32,
    #[serde(skip)]
    pub link6: Option<Ipv6Addr>,
    #[cfg(test)]
    #[serde(skip)]
    pub fixture: Option<u16>,
}
pub(super) fn denied(msg: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::PermissionDenied, msg)
}
fn unicast(ip: IpAddr) -> bool {
    !ip.is_unspecified()
        && !ip.is_multicast()
        && !ip.is_loopback()
        && ip.to_canonical() == ip
        && !matches!(ip,IpAddr::V4(v) if matches!(v.octets(),[0|127|224..=255,..]|[198,18|19,..]))
}
pub(super) fn virtual_device(name: &str, description: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    let title = format!("{lower} {}", description.to_ascii_lowercase());
    [
        "utun",
        "ipsec",
        "ppp",
        "awdl",
        "llw",
        "anpi",
        "bridge",
        "gif",
        "stf",
        "feth",
        "vmnet",
        "vmenet",
        "vnic",
        "vlan",
        "tap",
        "tun",
        "tailscale",
        "wg",
        "loopback",
        "vethernet",
    ]
    .iter()
    .any(|prefix| lower.starts_with(prefix))
        || [
            "virtual",
            "vpn",
            "tunnel",
            "bridge",
            "wireguard",
            "wintun",
            "openvpn",
            "clash",
            "mihomo",
            "sing-box",
            "tailscale",
            "虚拟",
            "隧道",
            "网桥",
        ]
        .iter()
        .any(|s| title.contains(s))
}
fn custom_dns(dns: &[String]) -> Result<Vec<IpAddr>> {
    if dns.len() > 4 {
        return Err(Error::bad("最多指定 4 个物理网卡 DNS 服务器。"));
    }
    dns.iter()
        .map(|v| {
            v.parse::<IpAddr>()
                .ok()
                .filter(|ip| unicast(*ip))
                .ok_or_else(|| Error::bad("物理网卡 DNS 须为非回环、非虚拟的单播 IP 地址。"))
        })
        .collect()
}
fn normalize(rows: Vec<Row>, custom: &[IpAddr]) -> Vec<Adapter> {
    let mut choices = Vec::new();
    for mut row in rows {
        if row.index == 0
            || row.name.is_empty()
            || row.name.chars().any(char::is_control)
            || virtual_device(&row.name, &row.description)
        {
            continue;
        }
        row.addresses.retain(|ip| unicast(*ip));
        row.addresses.sort_by_key(|ip| !dns::public(*ip));
        row.defaults.retain(|(ip, _)| unicast(*ip));
        row.defaults.sort_by_key(|(_, m)| *m);
        let default = |v4: bool| {
            row.defaults
                .iter()
                .find(|(ip, _)| ip.is_ipv4() == v4)
                .copied()
        };
        let v4 = default(true).and_then(|_| {
            row.addresses.iter().find_map(|ip| match ip {
                IpAddr::V4(v) if !v.is_link_local() => Some(*v),
                _ => None,
            })
        });
        let source6 = |link| {
            row.addresses.iter().find_map(|ip| match ip {
                IpAddr::V6(v) if v.is_unicast_link_local() == link => Some(*v),
                _ => None,
            })
        };
        let v6 = default(false).and_then(|_| source6(false));
        if v4.is_none() && v6.is_none() {
            continue;
        }
        let Some((gateway, metric)) = default(v4.is_some()) else {
            continue;
        };
        let link6 = source6(true);
        let mut servers = Vec::new();
        for &ip in if custom.is_empty() {
            row.servers.as_slice()
        } else {
            custom
        } {
            let supported = match ip {
                IpAddr::V4(_) => v4.is_some(),
                IpAddr::V6(v) if v.is_unicast_link_local() => link6.is_some(),
                _ => v6.is_some(),
            };
            if supported && unicast(ip) && !servers.contains(&ip) {
                servers.push(ip);
            }
        }
        // macOS 未公布可用的接口 DNS 时沿用旧版的候选；遇到私有名称时解析层禁止发给公网 DNS。
        #[cfg(target_os = "macos")]
        if servers.is_empty() && custom.is_empty() {
            for name in [
                "1.1.1.1",
                "8.8.8.8",
                "2606:4700:4700::1111",
                "2001:4860:4860::8888",
            ] {
                if let Ok(ip) = name.parse::<IpAddr>()
                    && (ip.is_ipv4() && v4.is_some() || ip.is_ipv6() && v6.is_some())
                {
                    servers.push(ip);
                }
            }
        }
        // 明确指定的 DNS 和网卡不匹配时不能偷偷改用其他解析器。
        if !custom.is_empty() && servers.is_empty() {
            continue;
        }
        choices.push(Adapter {
            name: row.name,
            description: row.description,
            index: row.index,
            index6: if row.index6 == 0 {
                row.index
            } else {
                row.index6
            },
            ipv4: v4,
            ipv6: v6,
            link6,
            gateway,
            metric,
            dns_servers: servers,
            system_route: false,
            #[cfg(test)]
            fixture: None,
        });
    }
    choices.sort_by_key(|a| (a.ipv4.is_none(), a.metric, a.index));
    choices
}
pub(super) fn choose(items: &[Adapter], name: &str) -> Option<Adapter> {
    let name = name.trim().to_lowercase();
    items
        .iter()
        .find(|a| name.is_empty() || a.name.to_lowercase() == name || a.index.to_string() == name)
        .cloned()
}
#[cfg(test)]
tokio::task_local! {pub(super) static FIXTURE:Vec<Adapter>;}
fn scan(custom: &[String]) -> Result<Vec<Adapter>> {
    let servers = custom_dns(custom)?;
    #[cfg(test)]
    if cfg!(test) {
        return Ok(FIXTURE.try_with(Clone::clone).unwrap_or_default());
    }
    #[cfg(windows)]
    let rows = super::native_win::enumerate()?;
    #[cfg(target_os = "macos")]
    let rows = super::native_mac::enumerate()?;
    #[cfg(not(any(windows, target_os = "macos")))]
    let rows: Vec<Row> = Vec::new();
    Ok(normalize(rows, &servers))
}
/// 枚举当前可用物理网卡。只读取本机快照，若在异步任务中请放到阻塞线程池。
pub fn adapters(dns: &[String]) -> Result<Vec<Value>> {
    Ok(scan(dns)?.iter().map(|a| json!(a)).collect())
}
pub(super) async fn inventory(dns: &[String]) -> Result<Vec<Adapter>> {
    #[cfg(test)]
    if cfg!(test) {
        return scan(dns);
    }
    let servers = dns.to_vec();
    tokio::time::timeout(
        Duration::from_secs(8),
        tokio::task::spawn_blocking(move || scan(&servers)),
    )
    .await
    .map_err(|_| Error::upstream("读取物理网卡超时。"))??
}
pub(super) async fn select(interface: &str, dns: &[String]) -> Result<Adapter> {
    if interface.chars().any(char::is_control) || interface.encode_utf16().count() > 128 {
        return Err(Error::bad("物理网卡名称或编号无效。"));
    }
    choose(&inventory(dns).await?, interface).ok_or_else(|| Error::upstream(NO_ROUTE))
}
/// 给直连下载器的只读出口信息，字段与 direct-bypass.selected 相同。
pub async fn physical_route(interface: &str, dns: &[String]) -> Result<Value> {
    Ok(json!(select(interface, dns).await?))
}
/// 仅用于用户明确选择物理出口的独立下载。不跟随重定向，不使用系统代理或服务网桥。
pub async fn physical_client(interface: &str, dns: &[String]) -> Result<reqwest::Client> {
    let adapter = select(interface, dns).await?;
    download_client(adapter)
}

// 多个下载连接共享绑定后的短期网卡快照。每秒复查硬件，DNS 缓存随接口变化一起退役。
async fn peer_resolver(interface: &str, dns: &[String]) -> Result<Resolver> {
    #[cfg(test)]
    if cfg!(test) {
        return Ok(Resolver::new(select(interface, dns).await?));
    }
    struct Cached {
        interface: String,
        dns: Vec<String>,
        at: std::time::Instant,
        resolver: Resolver,
    }
    static CACHE: tokio::sync::Mutex<Option<Cached>> = tokio::sync::Mutex::const_new(None);
    let mut slot = CACHE.lock().await;
    if let Some(old) = slot.as_ref()
        && old.interface == interface
        && old.dns == dns
        && old.at.elapsed() < Duration::from_secs(1)
    {
        return Ok(old.resolver.clone());
    }
    let adapter = select(interface, dns).await?;
    let resolver = slot
        .as_ref()
        .filter(|old| old.resolver.adapter.as_ref() == &adapter)
        .map(|old| old.resolver.clone())
        .unwrap_or_else(|| Resolver::new(adapter));
    *slot = Some(Cached {
        interface: interface.to_owned(),
        dns: dns.to_vec(),
        at: std::time::Instant::now(),
        resolver: resolver.clone(),
    });
    Ok(resolver)
}
fn numeric_scope(host: &str, adapter: &Adapter) -> Result<String> {
    let name = host
        .strip_prefix('[')
        .and_then(|s| s.strip_suffix(']'))
        .unwrap_or(host);
    if let Some((address, zone)) = name.rsplit_once('%') {
        if address.parse::<Ipv6Addr>().is_err()
            || !(zone == adapter.name || zone == adapter.index6.to_string())
        {
            return Err(Error::bad("IPv6 区域不属于选定的物理网卡。"));
        }
        return Ok(address.into());
    }
    if !name.is_ascii() {
        return match url::Host::parse(name) {
            Ok(url::Host::Domain(domain)) => Ok(domain),
            _ => Err(Error::bad("下载连接主机名无效。")),
        };
    }
    Ok(name.to_owned())
}
enum Connected {
    Tcp(TcpStream),
    Udp(UdpSocket),
}
async fn connect_peer(
    interface: &str,
    dns: &[String],
    host: &str,
    port: u16,
    limit: Duration,
    udp: bool,
) -> Result<Connected> {
    if port == 0
        || host.is_empty()
        || host.len() > 1024
        || host.chars().any(|c| c.is_whitespace() || c.is_control())
        || limit.is_zero()
    {
        return Err(Error::bad("物理连接的主机、端口或超时无效。"));
    }
    let deadline = tokio::time::Instant::now()
        .checked_add(limit)
        .ok_or_else(|| Error::bad("连接超时范围无效。"))?;
    let elapsed = || Error::new(504, "PHYSICAL_TIMEOUT", "物理网卡解析或连接超时。");
    tokio::time::timeout_at(deadline, async {
        let resolver = peer_resolver(interface, dns).await?;
        let name = numeric_scope(host, &resolver.adapter)?;
        let answer = resolver.resolve_name(&name, None).await.map_err(|e| {
            if e.kind() == io::ErrorKind::TimedOut {
                elapsed()
            } else {
                Error::upstream("所选物理网卡无法解析此目标。")
            }
        })?;
        let mut addresses = answer.ips;
        addresses.truncate(12);
        let mut timed_out = false;
        for (i, &ip) in addresses.iter().enumerate() {
            let target = SocketAddr::new(ip, port);
            let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
            if remaining.is_zero() {
                return Err(elapsed());
            }
            let budget = (remaining / (addresses.len() - i) as u32)
                .max(Duration::from_millis(100))
                .min(remaining);
            let connect = async {
                if udp {
                    resolver.adapter.udp(target).await.map(Connected::Udp)
                } else {
                    resolver.adapter.tcp(target).await.map(Connected::Tcp)
                }
            };
            match tokio::time::timeout(budget, connect).await {
                Ok(Ok(s)) => return Ok(s),
                Ok(Err(_)) => {}
                Err(_) => timed_out = true,
            }
        }
        if timed_out {
            Err(elapsed())
        } else {
            Err(Error::upstream(
                "所选物理网卡无法连接目标，未改走系统出口。",
            ))
        }
    })
    .await
    .map_err(|_| elapsed())?
}
/// 解析和 TCP 建连共用总时限，成功后不限制调用方的流式读取。
pub async fn physical_tcp(
    interface: &str,
    dns: &[String],
    host: &str,
    port: u16,
    timeout: Duration,
) -> Result<TcpStream> {
    match connect_peer(interface, dns, host, port, timeout, false).await? {
        Connected::Tcp(stream) => Ok(stream),
        Connected::Udp(_) => Err(Error::internal("物理连接类型不匹配。")),
    }
}
/// 返回已连接的 UDP 套接字，仅接收本次指定对端的报文。
pub async fn physical_udp(
    interface: &str,
    dns: &[String],
    host: &str,
    port: u16,
    timeout: Duration,
) -> Result<UdpSocket> {
    match connect_peer(interface, dns, host, port, timeout, true).await? {
        Connected::Udp(socket) => Ok(socket),
        Connected::Tcp(_) => Err(Error::internal("物理连接类型不匹配。")),
    }
}
pub(super) fn download_client(adapter: Adapter) -> Result<reqwest::Client> {
    if adapter.dns_servers.is_empty() {
        return Err(Error::upstream("物理网卡没有可用 DNS，请指定解析服务器。"));
    }
    let builder = transport::builder()
        .no_proxy()
        .no_gzip()
        .pool_max_idle_per_host(16)
        .connect_timeout(Duration::from_secs(20))
        .read_timeout(Duration::from_secs(60));
    #[cfg(target_os = "macos")]
    let builder = if cfg!(test) {
        builder.local_address(std::net::IpAddr::V4(Ipv4Addr::LOCALHOST))
    } else {
        builder.interface(&adapter.name)
    };
    // reqwest 在 Windows 只提供单源地址绑定；与所选源地址族不匹配的目标会被过滤，
    // 而不是由系统再选一个出口。物理 DNS 和网桥本身同时绑定接口索引和源地址。
    #[cfg(not(target_os = "macos"))]
    let builder = builder.local_address(
        adapter
            .ipv4
            .map(IpAddr::V4)
            .or_else(|| adapter.ipv6.map(IpAddr::V6))
            .ok_or_else(|| Error::upstream(NO_ROUTE))?,
    );
    let resolver = Resolver::new(adapter);
    builder
        .dns_resolver(Arc::new(resolver))
        .build()
        .map_err(|_| Error::upstream("无法创建绑定物理网卡的下载客户端。"))
}
impl Adapter {
    pub(super) fn same_exit(&self, other: &Self) -> bool {
        // 只免除度量变化。源地址、网关、索引、DNS 和接口身份都必须相同。
        let mut old = self.clone();
        old.metric = other.metric;
        old == *other
    }
    pub fn supports(&self, ip: IpAddr) -> bool {
        match ip {
            IpAddr::V4(_) => self.ipv4.is_some(),
            IpAddr::V6(addr) if addr.is_unicast_link_local() => self.link6.is_some(),
            IpAddr::V6(_) => self.ipv6.is_some(),
        }
    }
    pub fn checked_target(&self, ip: IpAddr) -> bool {
        #[cfg(test)]
        if self.fixture.is_some() {
            return ip.is_loopback();
        }
        unicast(ip) && self.supports(ip)
    }
    pub fn endpoints(&self, destination: SocketAddr) -> io::Result<(u32, SocketAddr, SocketAddr)> {
        if destination.port() == 0 || !self.checked_target(destination.ip()) {
            return Err(denied("目标或地址族不适用于选定的物理网卡。"));
        }
        let missing = || denied("选定网卡缺少此地址族的源地址。");
        match destination {
            SocketAddr::V4(_) => Ok((
                self.index,
                SocketAddr::new(self.ipv4.ok_or_else(missing)?.into(), 0),
                destination,
            )),
            SocketAddr::V6(mut to) => {
                if to.scope_id() != 0 && to.scope_id() != self.index6 {
                    return Err(denied("IPv6 区域与所选网卡不一致。"));
                }
                let (source, scope) = if to.ip().is_unicast_link_local() {
                    to.set_scope_id(self.index6);
                    (self.link6.ok_or_else(missing)?, self.index6)
                } else {
                    (self.ipv6.ok_or_else(missing)?, 0)
                };
                Ok((
                    self.index6,
                    SocketAddrV6::new(source, 0, 0, scope).into(),
                    to.into(),
                ))
            }
        }
    }
    pub fn socket(
        &self,
        dest: SocketAddr,
        kind: Type,
        proto: Protocol,
    ) -> io::Result<(Socket, SocketAddr)> {
        let (index, source, target) = self.endpoints(dest)?;
        let socket = Socket::new(Domain::for_address(target), kind, Some(proto))?;
        #[cfg(test)]
        let fake = self.fixture.is_some();
        #[cfg(not(test))]
        let fake = false;
        if !fake {
            bind_index(&socket, index, target.is_ipv4())?;
        }
        socket.bind(&source.into())?;
        socket.set_nonblocking(true)?;
        Ok((socket, target))
    }
    pub async fn tcp(&self, destination: SocketAddr) -> io::Result<TcpStream> {
        let (socket, target) = self.socket(destination, Type::STREAM, Protocol::TCP)?;
        let stream = TcpSocket::from_std_stream(socket.into())
            .connect(target)
            .await?;
        stream.set_nodelay(true)?;
        Ok(stream)
    }
    pub async fn udp(&self, server: SocketAddr) -> io::Result<UdpSocket> {
        let (sock, target) = self.socket(server, Type::DGRAM, Protocol::UDP)?;
        let udp = UdpSocket::from_std(sock.into())?;
        udp.connect(target).await?;
        Ok(udp)
    }
    #[cfg(test)]
    pub fn mock(port: u16) -> Self {
        Self {
            name: "模拟网卡".into(),
            description: "离线测试".into(),
            index: 99,
            index6: 99,
            ipv4: Some(Ipv4Addr::LOCALHOST),
            ipv6: None,
            link6: None,
            dns_servers: vec![Ipv4Addr::LOCALHOST.into()],
            system_route: false,
            metric: 1,
            gateway: Ipv4Addr::LOCALHOST.into(),
            fixture: Some(port),
        }
    }
}
fn bind_index(socket: &Socket, index: u32, v4: bool) -> io::Result<()> {
    let index = std::num::NonZeroU32::new(index).ok_or_else(|| denied("物理网卡索引无效。"))?;
    #[cfg(windows)]
    {
        use std::os::windows::io::AsRawSocket;
        use windows_sys::Win32::Networking::WinSock::{
            IP_UNICAST_IF, IPPROTO_IP, IPPROTO_IPV6, IPV6_UNICAST_IF, SOCKET, setsockopt,
        };
        // Winsock 的 IPv4 索引是网络字节序，IPv6 为主机字节序。
        let (level, option, index) = if v4 {
            (IPPROTO_IP, IP_UNICAST_IF, index.get().to_be())
        } else {
            (IPPROTO_IPV6, IPV6_UNICAST_IF, index.get())
        };
        let bytes = index.to_ne_bytes();
        if unsafe {
            setsockopt(
                socket.as_raw_socket() as SOCKET,
                level,
                option,
                bytes.as_ptr(),
                4,
            )
        } != 0
        {
            return Err(denied("绑定物理网卡索引失败。"));
        }
        Ok(())
    }
    #[cfg(target_os = "macos")]
    {
        if v4 {
            socket.bind_device_by_index_v4(Some(index))
        } else {
            socket.bind_device_by_index_v6(Some(index))
        }
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        let _ = (v4, index, socket);
        Err(denied("物理网卡绑定仅支持 Windows 和 macOS。"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn row(index: u32, name: &str, metric: u64) -> Row {
        Row {
            name: name.to_owned(),
            description: "以太网".into(),
            index,
            index6: index,
            addresses: [
                "198.18.0.6",
                "192.0.2.20",
                "fe80::2",
                "fd00::12",
                "2001:4860::1",
            ]
            .into_iter()
            .map(|v| v.parse().unwrap())
            .collect(),
            servers: [
                "127.0.0.1",
                "192.0.2.53",
                "198.19.1.1",
                "fe80::1",
                "192.0.2.53",
            ]
            .into_iter()
            .map(|v| v.parse().unwrap())
            .collect(),
            defaults: vec![
                ("192.0.2.1".parse().unwrap(), metric),
                ("fe80::1".parse().unwrap(), 6),
            ],
        }
    }
    #[test]
    fn physical_ranking_available_families_and_custom_dns() {
        let mut ipv6 = row(2, "en2", 3);
        ipv6.defaults.retain(|(ip, _)| ip.is_ipv6());
        let mut unrouted = row(9, "en9", 0);
        unrouted.defaults.clear();
        let mut link = row(6, "en6", 0);
        link.addresses = vec!["169.254.0.5".parse().unwrap()];
        let rows = vec![
            row(1, "utun4", 0),
            row(3, "WireGuard", 1),
            row(4, "en4", 55),
            row(5, "Wi-Fi", 20),
            ipv6,
            unrouted,
            link,
            row(7, "vEthernet (WSL)", 0),
            row(0, "错误接口", 0),
        ];
        let items = normalize(rows.clone(), &[]);
        assert_eq!(items.iter().map(|v| v.index).collect::<Vec<_>>(), [5, 4, 2]);
        let default = choose(&items, "").unwrap();
        assert_eq!(default.name, "Wi-Fi");
        assert_eq!(choose(&items, " wi-FI ").unwrap().index, 5);
        assert_eq!(choose(&items, "4").unwrap().index, 4);
        assert!(choose(&items, "en6").is_none());
        assert_eq!(default.ipv4.unwrap().to_string(), "192.0.2.20");
        assert_eq!(default.ipv6.unwrap().to_string(), "2001:4860::1");
        assert_eq!(default.dns_servers.len(), 2);
        assert!(!json!(default).to_string().contains("link6"));
        assert!(json!(default)["systemRoute"] == false);
        let custom = normalize(rows, &["192.0.2.88".parse().unwrap()]);
        assert_eq!(custom.len(), 2);
        assert_eq!(custom[0].dns_servers[0].to_string(), "192.0.2.88");
        for input in [
            "::",
            "::1",
            "127.0.0.1",
            "dns.invalid",
            "224.0.0.2",
            "198.18.0.1",
            "::ffff:127.0.0.1",
        ] {
            assert!(custom_dns(&[input.into()]).is_err());
        }
    }
    #[test]
    fn physical_source_selection_never_leaves_the_selected_zone() {
        let mut rows = normalize(vec![row(7, "en7", 4)], &[]);
        let adapter = rows.pop().unwrap();
        let (idx, src, dst) = adapter.endpoints("[fe80::1]:53".parse().unwrap()).unwrap();
        assert_eq!(idx, 7);
        assert_eq!(src.to_string(), "[fe80::2%7]:0");
        assert_eq!(dst.to_string(), "[fe80::1%7]:53");
        for target in [
            "[fe80::1%4]:53",
            "127.0.0.1:443",
            "198.18.3.1:443",
            "0.0.0.0:80",
            "192.0.2.52:0",
        ] {
            assert!(adapter.endpoints(target.parse().unwrap()).is_err());
        }
    }
}
