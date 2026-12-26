//! 每次任务独立、只出站地查询跟踪器或执行有限次 DHT get_peers；不广播、不公布本机资源。
use super::{
    Error, Hash, MAX_PEERS, Result,
    codec::{Item, decode},
    route::Route,
};
use std::{
    cmp::Reverse,
    collections::{BinaryHeap, HashSet},
    net::{IpAddr, Ipv4Addr, Ipv6Addr},
    time::Duration,
};
use tokio::{
    net::UdpSocket,
    time::{Instant, timeout, timeout_at},
};
use url::Url;

pub(super) const DEFAULT_BOOTSTRAP: [(&str, u16); 3] = [
    ("router.bittorrent.com", 6881),
    ("dht.transmissionbt.com", 6881),
    ("router.utorrent.com", 6881),
];

#[derive(Clone, Hash, Eq, PartialEq, Ord, PartialOrd, Debug)]
pub(super) struct Endpoint {
    pub host: String,
    pub port: u16,
}
impl Endpoint {
    pub fn new(host: &str, port: u16) -> Result<Self> {
        let host = host.trim_start_matches('[').trim_end_matches(']');
        if host.is_empty()
            || host.len() > 253
            || port == 0
            || host.chars().any(|v| v.is_control() || v.is_whitespace())
            || host.contains(['/', '\\', '?', '#', '@', '%', '[', ']'])
        {
            return Err(invalid());
        }
        if let Ok(ip) = host.parse::<IpAddr>() {
            let ip = ip.to_canonical();
            if ip.is_unspecified() || ip.is_multicast() || ip == IpAddr::V4(Ipv4Addr::BROADCAST) {
                return Err(invalid());
            }
            return Ok(Self {
                host: ip.to_string(),
                port,
            });
        }
        if host.contains(':') {
            return Err(invalid());
        }
        Ok(Self {
            host: host.to_owned(),
            port,
        })
    }
}
fn invalid() -> Error {
    Error::upstream("跟踪器或分布式节点返回无效数据。")
}
pub(super) fn compact(raw: &[u8], width: usize) -> Result<Vec<Endpoint>> {
    if !matches!(width, 6 | 18) || !raw.len().is_multiple_of(width) {
        return Err(invalid());
    }
    let mut result = Vec::new();
    for record in raw.chunks_exact(width).take(MAX_PEERS) {
        let port = u16::from_be_bytes([record[width - 2], record[width - 1]]);
        let ip = if width == 6 {
            IpAddr::V4(Ipv4Addr::new(record[0], record[1], record[2], record[3]))
        } else {
            let mut addr = [0u8; 16];
            addr.copy_from_slice(&record[..16]);
            IpAddr::V6(Ipv6Addr::from(addr))
        };
        if let Ok(peer) = Endpoint::new(&ip.to_string(), port) {
            result.push(peer);
        }
    }
    Ok(result)
}
pub(super) fn tracker_payload(raw: &[u8]) -> Result<Vec<Endpoint>> {
    if raw.len() > 1024 * 1024 {
        return Err(invalid());
    }
    let reply = decode(raw)?;
    if !matches!(reply, Item::Dict(_)) || reply.get(b"failure reason").is_some() {
        return Err(invalid());
    }
    let mut peers = Vec::new();
    if let Some(value) = reply.get(b"peers") {
        if let Item::List(entries) = value {
            for entry in entries.iter().take(MAX_PEERS) {
                if let (Some(ip), Some(port)) = (entry.get(b"ip"), entry.get(b"port"))
                    && let Ok(endpoint) = Endpoint::new(ip.text()?, port.number(1, 65535)? as u16)
                {
                    peers.push(endpoint);
                }
            }
        } else {
            peers = compact(value.bytes()?, 6)?;
        }
    }
    if let Some(peers6) = reply.get(b"peers6") {
        peers.extend(compact(peers6.bytes()?, 18)?);
    }
    Ok(peers)
}

#[derive(Clone, Copy)]
pub(super) struct Identity {
    pub digest: Hash,
    pub peer: Hash,
}
impl Identity {
    pub fn new(digest: Hash) -> Self {
        let mut peer = rand::random::<Hash>();
        peer[..8].copy_from_slice(b"-PS1100-");
        Self { digest, peer }
    }
}
fn encode(raw: &[u8]) -> String {
    percent_encoding::percent_encode(raw, percent_encoding::NON_ALPHANUMERIC).to_string()
}
async fn http(
    route: &Route,
    mut url: Url,
    id: Identity,
    left: u64,
    limit: Duration,
) -> Result<Vec<Endpoint>> {
    let mut query = url.query().unwrap_or_default().to_owned();
    if !query.is_empty() {
        query.push('&');
    }
    query.push_str(&format!("info_hash={}&peer_id={}&port=6881&uploaded=0&downloaded=0&left={left}&compact=1&numwant=64&event=started",
        encode(&id.digest),encode(&id.peer)));
    url.set_query(Some(&query));
    url.set_fragment(None);
    let raw = route.http(url, limit).await?;
    tracker_payload(&raw)
}
async fn exchange(
    socket: &UdpSocket,
    connection: u64,
    action: u32,
    payload: &[u8],
    limit: Duration,
) -> Result<Vec<u8>> {
    let transaction = rand::random::<u32>();
    let mut request = Vec::with_capacity(16 + payload.len());
    request.extend_from_slice(&connection.to_be_bytes());
    request.extend_from_slice(&action.to_be_bytes());
    request.extend_from_slice(&transaction.to_be_bytes());
    request.extend_from_slice(payload);
    let response = datagram(socket, &request, limit).await?;
    if response.len() < 8
        || response[..4] != action.to_be_bytes()
        || response[4..8] != transaction.to_be_bytes()
    {
        return Err(invalid());
    }
    Ok(response[8..].to_vec())
}
async fn datagram(socket: &UdpSocket, request: &[u8], limit: Duration) -> Result<Vec<u8>> {
    timeout(limit, async {
        if socket.send(request).await? != request.len() {
            return Err(invalid());
        }
        let mut response = vec![0u8; 65535];
        let n = socket.recv(&mut response).await?;
        response.truncate(n);
        Ok(response)
    })
    .await
    .map_err(|_| Error::upstream("等待 UDP 节点回复超时。"))?
}
async fn udp(
    route: &Route,
    url: &Url,
    id: Identity,
    left: u64,
    limit: Duration,
) -> Result<Vec<Endpoint>> {
    let endpoint = Endpoint::new(
        url.host_str().ok_or_else(invalid)?,
        url.port().ok_or_else(invalid)?,
    )?;
    let socket = route.udp(&endpoint, limit).await?;
    let connection = exchange(&socket, 0x41727101980, 0, &[], limit).await?;
    let connection = u64::from_be_bytes(connection.try_into().map_err(|_| invalid())?);
    let mut payload = Vec::with_capacity(82);
    payload.extend_from_slice(&id.digest);
    payload.extend_from_slice(&id.peer);
    for v in [0u64, left, 0] {
        payload.extend_from_slice(&v.to_be_bytes());
    }
    for v in [2u32, 0, rand::random::<u32>(), 64] {
        payload.extend_from_slice(&v.to_be_bytes());
    }
    payload.extend_from_slice(&6881u16.to_be_bytes());
    let announced = exchange(&socket, connection, 1, &payload, limit).await?;
    let width = if socket.peer_addr()?.is_ipv4() { 6 } else { 18 };
    compact(announced.get(12..).ok_or_else(invalid)?, width)
}

pub(super) async fn trackers(
    route: &Route,
    tiers: &[Vec<String>],
    id: Identity,
    left: u64,
    limit: Duration,
) -> Vec<Endpoint> {
    let mut tried = HashSet::new();
    let mut peers = Vec::new();
    let mut known = HashSet::new();
    for tier in tiers {
        for raw in tier {
            if tried.len() >= 32 || peers.len() >= MAX_PEERS {
                return peers;
            }
            if !tried.insert(raw) {
                continue;
            }
            let Ok(url) = Url::parse(raw) else {
                continue;
            };
            if !url.username().is_empty() || url.password().is_some() || url.host_str().is_none() {
                continue;
            }
            let result = match url.scheme() {
                "http" | "https" => http(route, url, id, left, limit).await,
                "udp" => udp(route, &url, id, left, limit).await,
                _ => continue,
            };
            if let Ok(found) = result
                && !found.is_empty()
            {
                for peer in found {
                    if known.insert(peer.clone()) {
                        peers.push(peer);
                    }
                    if peers.len() >= MAX_PEERS {
                        break;
                    }
                }
                break;
            }
        }
    }
    peers
}

async fn query(
    route: &Route,
    node: &Endpoint,
    digest: &Hash,
    local_id: &Hash,
    limit: Duration,
) -> Result<(Vec<Endpoint>, Vec<(Hash, Endpoint)>)> {
    use Item::Bytes;
    let tx = rand::random::<[u8; 4]>();
    let request = Item::dict([
        (b"t", Bytes(&tx)),
        (b"y", Bytes(b"q")),
        (b"q", Bytes(b"get_peers")),
        (
            b"a",
            Item::dict([(b"id", Bytes(local_id)), (b"info_hash", Bytes(digest))]),
        ),
    ])
    .encode();
    let socket = route.udp(node, limit).await?;
    let raw = datagram(&socket, &request, limit).await?;
    let reply = decode(&raw)?;
    if reply.field(b"t")?.bytes()? != tx || reply.field(b"y")?.bytes()? != b"r" {
        return Err(invalid());
    }
    let response = reply.field(b"r")?;
    if !matches!(response, Item::Dict(_)) {
        return Err(invalid());
    }
    let mut nodes = Vec::new();
    let mut peers = Vec::new();
    if let Some(Item::List(values)) = response.get(b"values") {
        for v in values.iter().take(MAX_PEERS) {
            if let Item::Bytes(address) = v
                && matches!(address.len(), 6 | 18)
            {
                peers.extend(compact(address, address.len())?);
            }
        }
    }
    for (name, width) in [(&b"nodes"[..], 26usize), (&b"nodes6"[..], 38usize)] {
        let Some(Item::Bytes(nodes_raw)) = response.get(name) else {
            continue;
        };
        if nodes_raw.len() % width != 0 {
            continue;
        }
        for record in nodes_raw.chunks_exact(width).take(16) {
            let distance = std::array::from_fn(|i| record[i] ^ digest[i]);
            if let Some(node) = compact(&record[20..], width - 20)?.pop() {
                nodes.push((distance, node));
            }
        }
    }
    Ok((peers, nodes))
}

pub(super) async fn dht(
    route: &Route,
    bootstrap: &[Endpoint],
    digest: &Hash,
    limit: Duration,
    desired: usize,
) -> Vec<Endpoint> {
    let mut pending = BinaryHeap::new();
    for node in bootstrap.iter().take(32) {
        pending.push(Reverse(([255u8; 20], node.clone())));
    }
    let mut visited = HashSet::new();
    let mut result = HashSet::new();
    let local_id = rand::random::<Hash>();
    let deadline = Instant::now() + limit.saturating_mul(4).min(Duration::from_secs(12));
    let limit = limit.min(Duration::from_secs(2));
    while visited.len() < 32 && result.len() < desired.min(MAX_PEERS) && Instant::now() < deadline {
        let Some(Reverse((_, node))) = pending.pop() else {
            break;
        };
        if !visited.insert(node.clone()) {
            continue;
        }
        if let Ok(Ok((found, nodes))) =
            timeout_at(deadline, query(route, &node, digest, &local_id, limit)).await
        {
            result.extend(found);
            for entry in nodes {
                if !visited.contains(&entry.1) {
                    pending.push(Reverse(entry));
                }
            }
        }
    }
    let mut result = result.into_iter().collect::<Vec<_>>();
    result.sort();
    result.truncate(MAX_PEERS);
    result
}
