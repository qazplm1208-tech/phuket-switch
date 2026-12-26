//! 地址仅存内存。外部解析器只接收内置官方域名，不接收用户地址、路径或凭据。
use super::{
    policy::{Policy, host, local_name, origin},
    transport::{self, Route},
};
use serde::Serialize;
use serde_json::Value;
use std::{
    collections::HashSet,
    net::{IpAddr, Ipv4Addr, Ipv6Addr},
    time::{Duration, Instant},
};
use tokio::{
    net::{UdpSocket, lookup_host},
    time::timeout,
};
use url::Url;

pub(super) const RESOLVERS: [&str; 5] = ["", "223.5.5.5", "119.29.29.29", "1.1.1.1", "8.8.8.8"];
pub(super) const TTL: u64 = 120;
pub(super) fn public(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(addr) => !matches!(
            addr.octets(),
            [0 | 10 | 127, ..]
                | [100, 64..=127, ..]
                | [169, 254, ..]
                | [172, 16..=31, ..]
                | [192, 0, 0 | 2, _]
                | [192, 168, ..]
                | [192, 88, 99, _]
                | [198, 18 | 19, ..]
                | [198, 51, 100, _]
                | [203, 0, 113, _]
                | [224..=255, ..]
        ),
        IpAddr::V6(addr) => {
            let [a, b, ..] = addr.segments();
            (0x2000..=0x3fff).contains(&a)
                && a != 0x2002
                && !(a == 0x2001 && (b == 0 || b == 0xdb8 || b == 2 || (0x10..=0x2f).contains(&b)))
                && !(a == 0x3fff && b < 0x1000)
        }
    }
}
fn virtual_ip(ip: IpAddr) -> bool {
    matches!(ip.to_canonical(),IpAddr::V4(v) if matches!(v.octets(),[198,18|19,..]))
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Evidence {
    pub kind: &'static str,
    pub detail: &'static str,
    pub address_count: usize,
    pub ipv4: usize,
    pub ipv6: usize,
    pub duration_ms: Option<u64>,
    pub tunnel_hint: bool,
    #[serde(skip)]
    pub records: Vec<IpAddr>,
    #[serde(skip)]
    pub received: Instant,
}
impl Evidence {
    fn empty(kind: &'static str, detail: &'static str, tunnel: bool) -> Self {
        Self {
            kind,
            detail,
            tunnel_hint: tunnel,
            ipv4: 0,
            ipv6: 0,
            address_count: 0,
            records: vec![],
            duration_ms: None,
            received: Instant::now(),
        }
    }
    pub fn classify(mut records: Vec<IpAddr>, tunnel: bool) -> Self {
        let mut unique = HashSet::new();
        records.retain(|ip| unique.insert(*ip));
        let count = records.len();
        let ipv4 = records.iter().filter(|ip| ip.is_ipv4()).count();
        let globals = records.iter().filter(|ip| public(**ip)).count();
        let (kind, detail) = if count == 0 {
            ("no-record", "系统解析器没有返回地址记录。")
        } else if records.iter().copied().any(virtual_ip) {
            (
                "virtual",
                "命中常见 Fake-IP 地址段，可能由代理或 TUN 分配，不能据此判定污染。",
            )
        } else if globals == count {
            (
                "public",
                if count == 1 {
                    "系统解析返回公网地址。"
                } else {
                    "返回多个公网地址，CDN 分流常见此现象。"
                },
            )
        } else if globals > 0 {
            (
                "mixed",
                "同时返回公网和非公网地址，可能存在分流或内部解析。",
            )
        } else {
            (
                "nonpublic",
                "仅返回本地、保留或虚拟地址，需结合网络策略判断。",
            )
        };
        Self {
            ipv4,
            ipv6: count - ipv4,
            address_count: count,
            records,
            ..Self::empty(kind, detail, tunnel)
        }
    }
}
pub(super) async fn inspect(policy: &Policy, physical: Option<&super::bridge::Bridge>) -> Evidence {
    let name = host(&policy.target);
    let tunnel = policy.net.tunnel;
    if !policy.direct_allowed() {
        return Evidence::empty("skipped", "未测，当前策略禁止本机直连解析。", tunnel);
    }
    if name.parse::<IpAddr>().is_ok() || local_name(name) {
        return Evidence::empty("skipped", "未测，目标为地址字面量或本地名称。", tunnel);
    }
    if policy.bypass.physical() {
        if let Some(bridge) = physical {
            let start = Instant::now();
            let mut result =
                match timeout(Duration::from_secs(3), bridge.resolver.inspect(name, None)).await {
                    Ok(Ok(answer)) => {
                        let mut e = Evidence::classify(answer.ips, tunnel);
                        if e.kind == "public" && e.address_count == 1 {
                            e.detail = "所选物理网卡解析返回公网地址。";
                        }
                        e
                    }
                    Ok(Err(e)) if e.kind() == std::io::ErrorKind::NotFound => {
                        Evidence::empty("no-record", "所选网卡解析未找到记录。", tunnel)
                    }
                    Ok(Err(e)) if e.kind() != std::io::ErrorKind::TimedOut => {
                        Evidence::empty("failed", "所选网卡的 DNS 暂不可用。", tunnel)
                    }
                    _ => Evidence::empty("timeout", "所选网卡解析超时。", tunnel),
                };
            result.duration_ms = Some(start.elapsed().as_millis() as u64);
            return result;
        }
        return Evidence::empty("skipped", "物理网卡尚未就绪，未改用默认系统 DNS。", tunnel);
    }
    #[cfg(test)]
    if cfg!(test) {
        return Evidence::empty("skipped", "模拟环境未查询系统 DNS。", tunnel);
    }
    let start = Instant::now();
    let mut result = match timeout(Duration::from_secs(3), lookup_host((name, 0))).await {
        Ok(Ok(ips)) => Evidence::classify(ips.map(|s| s.ip()).collect(), tunnel),
        Ok(Err(e))
            if matches!(e.raw_os_error(), Some(11001 | 11004 | -2 | -5))
                || e.kind() == std::io::ErrorKind::NotFound =>
        {
            Evidence::empty("no-record", "系统解析未找到记录。", tunnel)
        }
        Ok(Err(e)) if e.kind() != std::io::ErrorKind::TimedOut => {
            Evidence::empty("failed", "系统解析暂时失败，建议复测。", tunnel)
        }
        _ => Evidence::empty("timeout", "系统解析超时。", tunnel),
    };
    result.duration_ms = Some(start.elapsed().as_millis() as u64);
    result
}
#[derive(Clone, PartialEq, Eq)]
pub(super) enum Endpoint {
    Default,
    Ip(IpAddr),
}
#[derive(Clone)]
pub(super) struct Answer {
    pub endpoint: Endpoint,
    pub family: Option<u8>,
    pub until: Instant,
}
#[derive(Serialize, Clone)]
#[serde(rename_all = "camelCase")]
pub(super) struct Source {
    pub resolver: usize,
    pub dns_ms: Option<u64>,
    pub result: &'static str,
    pub entries: Vec<usize>,
    #[serde(skip)]
    pub answers: Vec<Answer>,
}
impl Source {
    pub fn empty(index: usize, result: &'static str) -> Self {
        Self {
            resolver: index,
            dns_ms: None,
            result,
            entries: vec![],
            answers: vec![],
        }
    }
    pub fn addresses(index: usize, records: Vec<(IpAddr, u64)>, received: Instant) -> Self {
        if records.iter().any(|(ip, _)| !public(*ip)) {
            return Self::empty(index, "unsafe");
        }
        let mut source = Self::empty(index, "unavailable");
        for (ip, ttl) in records.into_iter().filter(|(_, ttl)| *ttl > 0).take(12) {
            source.answers.push(Answer {
                endpoint: Endpoint::Ip(ip),
                family: Some(if ip.is_ipv4() { 4 } else { 6 }),
                until: received + Duration::from_secs(ttl.min(TTL)),
            });
        }
        if !source.answers.is_empty() {
            source.result = "ok";
        }
        source
    }
    pub fn system(e: &Evidence) -> Self {
        let mut source = Self::addresses(
            0,
            e.records.iter().map(|ip| (*ip, TTL)).collect(),
            e.received,
        );
        if e.kind == "timeout" {
            source.result = "timeout";
        }
        source.dns_ms = e.duration_ms;
        source
    }
    pub fn proxy() -> Self {
        Self {
            answers: vec![Answer {
                endpoint: Endpoint::Default,
                family: None,
                until: Instant::now() + Duration::from_secs(TTL),
            }],
            ..Self::empty(0, "ok")
        }
    }
}

// UDP 和代理加密解析共用相同的 CNAME 链检查与最短 TTL 规则。
#[derive(Clone)]
struct Record {
    owner: String,
    kind: u16,
    ttl: u64,
    data: String,
}
fn clean(s: &str) -> String {
    s.trim_end_matches('.').to_ascii_lowercase()
}
pub(super) enum Reply {
    Truncated,
    Missing,
    Alias(String, u64),
    Data(Vec<(IpAddr, u64)>),
}
fn resolve_chain(records: &[Record], name: &str, kind: u16) -> Option<Reply> {
    let mut target = clean(name);
    let mut visited = HashSet::new();
    let mut ttl = TTL;
    for _ in 0..=10 {
        if target.is_empty() || !visited.insert(target.clone()) {
            return None;
        }
        let mut aliases = records.iter().filter(|r| r.kind == 5 && r.owner == target);
        if let Some(alias) = aliases.next() {
            if aliases.any(|other| clean(&other.data) != clean(&alias.data)) {
                return None;
            }
            ttl = ttl.min(alias.ttl);
            target = clean(&alias.data);
            continue;
        }
        let rows: Vec<_> = records
            .iter()
            .filter(|r| r.owner == target && r.kind == kind)
            .filter_map(|r| {
                r.data
                    .parse::<IpAddr>()
                    .ok()
                    .filter(|ip| ip.is_ipv4() == (kind == 1))
                    .map(|ip| (ip, ttl.min(r.ttl)))
            })
            .collect();
        if rows.is_empty() && target != clean(name) {
            return Some(Reply::Alias(target, ttl));
        }
        return Some(Reply::Data(rows));
    }
    None
}
pub(super) fn json_answers(value: &Value, name: &str, kind: u16) -> Vec<(IpAddr, u64)> {
    let q = &value["Question"];
    if value["Status"] != 0
        || value["TC"] == true
        || q.as_array().is_none_or(|a| a.len() != 1)
        || q[0]["type"] != kind
        || clean(q[0]["name"].as_str().unwrap_or("")) != clean(name)
    {
        return vec![];
    }
    let records: Vec<_> = value["Answer"]
        .as_array()
        .into_iter()
        .flatten()
        .take(256)
        .filter_map(|v| {
            Some(Record {
                owner: clean(v["name"].as_str()?),
                kind: v["type"].as_u64()?.try_into().ok()?,
                ttl: v["TTL"].as_u64()?,
                data: v["data"].as_str()?.into(),
            })
        })
        .collect();
    match resolve_chain(&records, name, kind) {
        Some(Reply::Data(rows)) => rows,
        _ => vec![],
    }
}
pub(super) fn question(id: u16, name: &str, kind: u16) -> Vec<u8> {
    let mut data = Vec::with_capacity(64);
    for word in [id, 0x0100, 1, 0, 0, 0] {
        data.extend(word.to_be_bytes());
    }
    for label in name.trim_end_matches('.').split('.') {
        data.push(label.len() as u8);
        data.extend(label.as_bytes());
    }
    data.push(0);
    data.extend(kind.to_be_bytes());
    data.extend(1u16.to_be_bytes());
    data
}
fn word(bytes: &[u8], pos: usize) -> Option<u16> {
    Some(u16::from_be_bytes(
        bytes.get(pos..pos + 2)?.try_into().ok()?,
    ))
}
fn read_name(packet: &[u8], pos: &mut usize) -> Option<String> {
    let mut text = String::new();
    let mut i = *pos;
    let mut jumped = false;
    // 仅接受向前引用，限制链长和名字长度，拒绝循环、截断和乱序标签。
    for _ in 0..128 {
        let n = *packet.get(i)? as usize;
        if n == 0 {
            if !jumped {
                *pos = i + 1;
            }
            return Some(text);
        }
        if n >= 192 {
            let offset = (word(packet, i)? & 0x3fff) as usize;
            if offset >= i || offset < 12 {
                return None;
            }
            if !jumped {
                *pos = i + 2;
                jumped = true;
            }
            i = offset;
            continue;
        }
        if n > 63 || text.len() + n + 1 > 254 {
            return None;
        }
        let label = packet.get(i + 1..i + 1 + n)?;
        if !label
            .iter()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
        {
            return None;
        }
        if !text.is_empty() {
            text.push('.');
        }
        text.push_str(&std::str::from_utf8(label).ok()?.to_ascii_lowercase());
        i += n + 1;
    }
    None
}
pub(super) fn packet_answers(
    packet: &[u8],
    id: u16,
    name: &str,
    kind: u16,
) -> Option<Vec<(IpAddr, u64)>> {
    match parse_reply(packet, id, name, kind)? {
        Reply::Data(rows) => Some(rows),
        _ => None,
    }
}
pub(super) fn parse_reply(packet: &[u8], id: u16, name: &str, kind: u16) -> Option<Reply> {
    let flags = word(packet, 2)?;
    if word(packet, 0)? != id || flags & 0xf800 != 0x8000 || word(packet, 4)? != 1 {
        return None;
    }
    let count = word(packet, 6)?;
    if count > 256 {
        return None;
    }
    let mut pos = 12;
    if read_name(packet, &mut pos)? != clean(name)
        || word(packet, pos)? != kind
        || word(packet, pos + 2)? != 1
    {
        return None;
    }
    if flags & 0x0200 != 0 {
        return Some(Reply::Truncated);
    }
    match flags & 15 {
        0 => {}
        3 => return Some(Reply::Missing),
        _ => return None,
    }
    pos += 4;
    let mut records = Vec::new();
    for _ in 0..count {
        let owner = read_name(packet, &mut pos)?;
        let kind = word(packet, pos)?;
        if word(packet, pos + 2)? != 1 {
            return None;
        }
        let ttl = u32::from_be_bytes(packet.get(pos + 4..pos + 8)?.try_into().ok()?) as u64;
        let len = word(packet, pos + 8)? as usize;
        pos += 10;
        let bytes = packet.get(pos..pos + len)?;
        let data = match kind {
            1 => Ipv4Addr::from(<[u8; 4]>::try_from(bytes).ok()?).to_string(),
            28 => Ipv6Addr::from(<[u8; 16]>::try_from(bytes).ok()?).to_string(),
            5 => {
                let mut p = pos;
                let value = read_name(packet, &mut p)?;
                if p != pos + len {
                    return None;
                }
                value
            }
            _ => {
                pos += len;
                continue;
            }
        };
        records.push(Record {
            owner,
            kind,
            ttl,
            data,
        });
        pos += len;
    }
    resolve_chain(&records, name, kind)
}
async fn udp(server: &str, name: &str, kind: u16) -> Option<Vec<(IpAddr, u64)>> {
    let socket = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)).await.ok()?;
    socket
        .connect((server.parse::<Ipv4Addr>().ok()?, 53))
        .await
        .ok()?;
    let id = rand::random();
    socket.send(&question(id, name, kind)).await.ok()?;
    let mut packet = [0u8; 4096];
    let len = socket.recv(&mut packet).await.ok()?;
    packet_answers(&packet[..len], id, name, kind)
}
async fn encrypted(
    client: &reqwest::Client,
    endpoint: &Url,
    name: &str,
    kind: u16,
) -> Option<Vec<(IpAddr, u64)>> {
    let response = client
        .get(endpoint.clone())
        .header("accept", "application/dns-json")
        .query(&[
            ("name", name),
            ("type", if kind == 1 { "A" } else { "AAAA" }),
        ])
        .send()
        .await
        .ok()?;
    Some(json_answers(
        &transport::small_json(response).await?,
        name,
        kind,
    ))
}
async fn records(policy: &Policy, route: &Route, index: usize, start: Instant) -> Option<Source> {
    let name = host(&policy.target);
    let (a, b) = match route {
        Route::Direct => {
            if index == 0 || policy.net.tunnel || !policy.direct_allowed() {
                return None;
            }
            let server = RESOLVERS.get(index)?;
            tokio::join!(udp(server, name, 1), udp(server, name, 28))
        }
        Route::Proxy(proxy) => {
            if !policy.compare_doh() {
                return None;
            }
            let url = Url::parse(match index {
                3 => "https://cloudflare-dns.com/dns-query",
                4 => "https://dns.google/resolve",
                _ => return None,
            })
            .ok()?;
            let allowed = policy.settings.discover(&url, policy.local_port);
            if allowed.excluded || allowed.proxy.as_ref() != Some(proxy) {
                return None;
            }
            let client = transport::builder()
                .proxy(reqwest::Proxy::all(proxy.clone()).ok()?)
                .build()
                .ok()?;
            tokio::join!(
                encrypted(&client, &url, name, 1),
                encrypted(&client, &url, name, 28)
            )
        }
        Route::Physical(bridge) => {
            if !policy.direct_allowed() {
                return None;
            }
            return bridge.preselect(&policy.target, index, start).await;
        }
    };
    Some(Source::addresses(
        index,
        a.into_iter().chain(b).flatten().collect(),
        start,
    ))
}
pub(super) async fn query(policy: &Policy, route: &Route, index: usize) -> Source {
    let start = Instant::now();
    if origin(&policy.target) != crate::BASE_URL
        || index >= RESOLVERS.len()
        || !policy.can_preselect(route.lane())
    {
        return Source::empty(index, "unavailable");
    }
    #[cfg(test)]
    if cfg!(test) && !matches!(route, Route::Physical(_)) {
        return Source::empty(index, "unavailable");
    }
    let mut result = match timeout(
        Duration::from_millis(if matches!(route, Route::Direct) {
            1050
        } else {
            2000
        }),
        records(policy, route, index, start),
    )
    .await
    {
        Ok(Some(s)) => s,
        Ok(None) => Source::empty(index, "unavailable"),
        Err(_) => Source::empty(index, "timeout"),
    };
    result.dns_ms = Some(start.elapsed().as_millis() as u64);
    result
}
