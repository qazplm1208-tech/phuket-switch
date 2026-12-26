//! HTTP、UDP、TCP 及解析共用下载器选择的同一条出口，物理模式没有系统路由回退。
use super::{Error, Result, TorrentRequest, discovery::Endpoint};
use crate::{download, network};
use std::{
    net::{IpAddr, SocketAddr},
    time::Duration,
};
use tokio::{
    net::{TcpStream, UdpSocket},
    time::{Instant, timeout},
};
use url::Url;

const MAX_REPLY: usize = 1024 * 1024;
pub(super) struct Route {
    interface: Option<String>,
    dns: Vec<String>,
    http: reqwest::Client,
}

fn timed_out() -> Error {
    Error::new(504, "BT_TIMEOUT", "下载出口解析或连接超时。")
}
fn invalid() -> Error {
    Error::bad("跟踪器地址无效，不能带有账号、密码或不受支持的协议。")
}

fn valid_target(ip: IpAddr) -> bool {
    let ip = ip.to_canonical();
    !ip.is_unspecified() && !ip.is_multicast() && ip != IpAddr::V4(std::net::Ipv4Addr::BROADCAST)
}
fn check_host(host: &str) -> Result<()> {
    let name = host.trim_matches(['[', ']']);
    if name.is_empty() || name.parse::<IpAddr>().is_ok_and(|v| !valid_target(v)) {
        return Err(invalid());
    }
    // 测试构建只接受数字回环地址，错误的夹具也不会查询公网 DNS 或连接外部节点。
    #[cfg(test)]
    if !name
        .parse::<IpAddr>()
        .is_ok_and(|ip| ip.to_canonical().is_loopback())
    {
        return Err(Error::bad("本地模拟测试只允许访问回环节点。"));
    }
    Ok(())
}
impl Route {
    pub async fn new(req: &TorrentRequest) -> Result<Self> {
        let dns = req.dns.clone();
        let (interface, http) = match req.mode.as_str() {
            "physical-nic" => {
                let selection = network::physical_route(&req.interface, &dns).await?;
                let index = selection["index"]
                    .as_u64()
                    .filter(|n| *n > 0)
                    .ok_or_else(|| Error::upstream("未选中有效的物理网卡，下载已停止。"))?
                    .to_string();
                let client = network::physical_client(&index, &dns).await?;
                (Some(index), client)
            }
            "skip-proxy" => (None, download::system_client(&dns, req.timeout)?),
            _ => return Err(Error::bad("种子下载出口模式无效。")),
        };
        Ok(Self {
            interface,
            dns,
            http,
        })
    }
    async fn addresses(&self, endpoint: &Endpoint, limit: Duration) -> Result<Vec<SocketAddr>> {
        let mut addresses =
            download::system_resolve(&self.dns, &endpoint.host, endpoint.port, limit).await?;
        addresses.retain(|addr| valid_target(addr.ip()) && addr.port() == endpoint.port);
        addresses.truncate(12);
        if addresses.is_empty() {
            return Err(Error::upstream("下载目标没有可用地址。"));
        }
        Ok(addresses)
    }
    pub async fn tcp(&self, endpoint: &Endpoint, limit: Duration) -> Result<TcpStream> {
        check_host(&endpoint.host)?;
        if let Some(index) = self.interface.as_deref() {
            return network::physical_tcp(index, &self.dns, &endpoint.host, endpoint.port, limit)
                .await;
        }
        timeout(limit, async {
            let deadline = Instant::now() + limit;
            let addresses = self.addresses(endpoint, limit).await?;
            for (i, addr) in addresses.iter().enumerate() {
                let left = deadline.saturating_duration_since(Instant::now());
                let budget = left / (addresses.len() - i) as u32;
                if let Ok(Ok(stream)) = timeout(budget, TcpStream::connect(addr)).await {
                    return Ok(stream);
                }
            }
            Err(Error::upstream("无法连接指定的对等节点。"))
        })
        .await
        .map_err(|_| timed_out())?
    }
    pub async fn udp(&self, endpoint: &Endpoint, limit: Duration) -> Result<UdpSocket> {
        check_host(&endpoint.host)?;
        if let Some(index) = self.interface.as_deref() {
            return network::physical_udp(index, &self.dns, &endpoint.host, endpoint.port, limit)
                .await;
        }
        timeout(limit, async {
            for addr in self.addresses(endpoint, limit).await? {
                let source = if addr.ip().is_loopback() {
                    SocketAddr::new(addr.ip(), 0)
                } else if addr.is_ipv4() {
                    SocketAddr::from(([0u8; 4], 0))
                } else {
                    SocketAddr::from(([0u16; 8], 0))
                };
                if let Ok(socket) = UdpSocket::bind(source).await
                    && socket.connect(addr).await.is_ok()
                {
                    return Ok(socket);
                }
            }
            Err(Error::upstream("无法连接指定的 UDP 节点。"))
        })
        .await
        .map_err(|_| timed_out())?
    }
    pub async fn http(&self, mut url: Url, limit: Duration) -> Result<Vec<u8>> {
        timeout(limit, async {
            for hop in 0..=10 {
                if !matches!(url.scheme(), "http" | "https")
                    || !url.username().is_empty()
                    || url.password().is_some()
                {
                    return Err(invalid());
                }
                check_host(url.host_str().ok_or_else(invalid)?)?;
                let mut reply = self
                    .http
                    .get(url.clone())
                    .header(reqwest::header::ACCEPT_ENCODING, "identity")
                    .send()
                    .await
                    .map_err(|_| Error::upstream("无法连接指定的跟踪器。"))?;
                if reply.url() != &url {
                    return Err(Error::upstream("跟踪器发生未验证的跳转。"));
                }
                if matches!(reply.status().as_u16(), 301 | 302 | 303 | 307 | 308) {
                    if hop == 10 {
                        break;
                    }
                    let location = reply
                        .headers()
                        .get(reqwest::header::LOCATION)
                        .and_then(|v| v.to_str().ok())
                        .filter(|v| {
                            !v.is_empty()
                                && !v.contains('\\')
                                && !v.chars().any(char::is_whitespace)
                        })
                        .ok_or_else(invalid)?;
                    let mut next = url.join(location).map_err(|_| invalid())?;
                    if url.scheme() == "https" && next.scheme() != "https" {
                        return Err(invalid());
                    }
                    next.set_fragment(None);
                    url = next;
                    continue;
                }
                if reply.status() != reqwest::StatusCode::OK {
                    return Err(Error::upstream("跟踪器拒绝了本次查询。"));
                }
                if reply.content_length().is_some_and(|n| n > MAX_REPLY as u64) {
                    return Err(Error::upstream("跟踪器返回数据超过 1 MiB。"));
                }
                let mut raw = Vec::new();
                while let Some(chunk) = reply.chunk().await? {
                    if raw.len().saturating_add(chunk.len()) > MAX_REPLY {
                        return Err(Error::upstream("跟踪器返回数据超过 1 MiB。"));
                    }
                    raw.extend_from_slice(&chunk);
                }
                return Ok(raw);
            }
            Err(Error::upstream("跟踪器跳转次数超过限制。"))
        })
        .await
        .map_err(|_| timed_out())?
    }
}
