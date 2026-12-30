//! reqwest 不提供分段握手事件，且代理 CONNECT 不能用 resolve 覆盖目标。
//! 在需要这些能力时用仅回环、临时鉴权的单目标拨号器；TLS 仍由 reqwest 验证原域名。
//! 不接受任意目的地，不解析业务请求、响应或流正文。
use super::{
    Core,
    dns::Endpoint,
    policy::{authority, host},
    transport::{Clock, Route},
};
use base64::{Engine, engine::general_purpose::STANDARD};
use percent_encoding::percent_decode_str;
use std::{
    io,
    net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr},
    sync::Arc,
    time::Duration,
};
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt},
    net::{TcpListener, TcpStream},
    time::timeout,
};
use tokio_util::sync::{CancellationToken, DropGuard};
use url::Url;

trait Stream: AsyncRead + AsyncWrite + Unpin + Send {}
impl<T: AsyncRead + AsyncWrite + Unpin + Send> Stream for T {}
type Socket = Box<dyn Stream>;
struct Binding {
    lifetime: Option<super::idle::Watch>,
    target: Url,
    route: Route,
    endpoint: Endpoint,
    key: String,
    clock: Clock,
}
fn invalid() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "单目标连接参数错误。")
}
impl Binding {
    async fn authenticate(&self, s: &mut TcpStream) -> io::Result<()> {
        let mut hello = [0; 3];
        s.read_exact(&mut hello).await?;
        if hello != [5, 1, 2] {
            return Err(invalid());
        }
        s.write_all(&[5, 2]).await?;
        let mut auth = [0u8; 8];
        s.read_exact(&mut auth).await?;
        if &auth != b"\x01\x05route\x40" {
            return Err(invalid());
        }
        let mut key = [0; 64];
        s.read_exact(&mut key).await?;
        if key.as_slice() != self.key.as_bytes() {
            return Err(invalid());
        }
        s.write_all(&[1, 0]).await?;
        let mut command = [0; 4];
        s.read_exact(&mut command).await?;
        if command[..3] != [5, 1, 0] {
            return Err(invalid());
        }
        let name = match command[3] {
            1 => Ipv4Addr::from(s.read_u32().await?).to_string(),
            4 => Ipv6Addr::from(s.read_u128().await?).to_string(),
            3 => {
                let mut bytes = vec![0; s.read_u8().await? as usize];
                s.read_exact(&mut bytes).await?;
                String::from_utf8(bytes).map_err(|_| invalid())?
            }
            _ => return Err(invalid()),
        };
        let port = s.read_u16().await?;
        if !name
            .trim_matches(['[', ']'])
            .trim_end_matches('.')
            .eq_ignore_ascii_case(host(&self.target))
            || Some(port) != self.target.port_or_known_default()
        {
            return Err(invalid());
        }
        Ok(())
    }
    async fn connect(&self, name: &str, port: u16) -> io::Result<TcpStream> {
        #[cfg(test)]
        let name = if name == "service.native.invalid" {
            "127.0.0.1"
        } else {
            name
        };
        let addresses = if let Ok(ip) = name.parse::<IpAddr>() {
            vec![SocketAddr::new(ip, port)]
        } else {
            self.clock.next("dns");
            #[cfg(test)]
            if cfg!(test) {
                return Err(invalid());
            }
            let v = tokio::net::lookup_host((name, port))
                .await?
                .collect::<Vec<_>>();
            self.clock.next("connect");
            v
        };
        #[cfg(test)]
        if addresses
            .iter()
            .any(|a| !a.ip().to_canonical().is_loopback())
        {
            return Err(invalid());
        }
        let stream = TcpStream::connect(addresses.as_slice()).await?;
        stream.set_nodelay(true)?;
        Ok(stream)
    }
    async fn open(&self, endpoint: &Endpoint) -> io::Result<Socket> {
        let port = self.target.port_or_known_default().ok_or_else(invalid)?;
        let destination = if let Endpoint::Ip(ip) = *endpoint {
            SocketAddr::new(ip, port).to_string()
        } else {
            authority(&self.target)
        };
        let (mut upstream, extra): (Socket, String) = match &self.route {
            Route::Direct => {
                let name = if let Endpoint::Ip(ip) = *endpoint {
                    ip.to_string()
                } else {
                    host(&self.target).to_owned()
                };
                return Ok(Box::new(self.connect(&name, port).await?));
            }
            Route::Physical(bridge) => {
                // 目标已在 authenticate 精确比对；业务和 DNS 均由所选物理网卡拨号。
                return Ok(Box::new(
                    bridge.open(&self.target, endpoint, &self.clock).await?,
                ));
            }
            Route::Proxy(proxy) => {
                let name = host(proxy);
                let stream = self
                    .connect(name, proxy.port_or_known_default().ok_or_else(invalid)?)
                    .await?;
                self.clock.next("tunnel");
                let socket: Socket = if proxy.scheme() == "https" {
                    let tls = native_tls::TlsConnector::new().map_err(|_| invalid())?;
                    Box::new(
                        tokio_native_tls::TlsConnector::from(tls)
                            .connect(name, stream)
                            .await
                            .map_err(|_| {
                                self.clock.reason("代理 TLS 证书或握手失败");
                                invalid()
                            })?,
                    )
                } else {
                    Box::new(stream)
                };
                let mut auth = String::new();
                if !proxy.username().is_empty() || proxy.password().is_some() {
                    let mut raw: Vec<u8> = percent_decode_str(proxy.username()).collect();
                    raw.push(b':');
                    raw.extend(percent_decode_str(proxy.password().unwrap_or_default()));
                    auth = format!("Proxy-Authorization: Basic {}\r\n", STANDARD.encode(raw));
                }
                (socket, auth)
            }
        };
        let message =
            format!("CONNECT {destination} HTTP/1.1\r\nHost: {destination}\r\n{extra}\r\n");
        upstream.write_all(message.as_bytes()).await?;
        let mut header = Vec::with_capacity(256);
        let mut buf = [0; 1024];
        while !header.ends_with(b"\r\n\r\n") {
            let n = upstream.read(&mut buf).await?;
            if n == 0 || header.len() + n > 16384 {
                return Err(invalid());
            }
            header.extend_from_slice(&buf[..n]);
        }
        let status = header
            .split(|&b| b == b'\n')
            .next()
            .and_then(|line| std::str::from_utf8(line).ok())
            .and_then(|line| {
                let mut it = line.split_ascii_whitespace();
                matches!(it.next(), Some("HTTP/1.0" | "HTTP/1.1")).then(|| it.next())?
            });
        if status != Some("200") {
            self.clock.reason(if status == Some("407") {
                "代理要求认证"
            } else {
                "代理拒绝建立隧道"
            });
            if matches!(status, Some("403" | "407")) {
                return Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    "代理策略拒绝连接。",
                ));
            }
            return Err(invalid());
        }
        Ok(upstream)
    }
    async fn serve(&self, mut local: TcpStream, retire: CancellationToken) {
        let _ = local.set_nodelay(true);
        if !matches!(
            timeout(Duration::from_secs(2), self.authenticate(&mut local)).await,
            Ok(Ok(()))
        ) {
            return;
        }
        let dial = timeout(Duration::from_millis(11700), async {
            // 只在尚未交给 reqwest、未发送业务字节时回到同出口的原域名。
            if !matches!(self.endpoint, Endpoint::Default) && !self.clock.measuring() {
                match timeout(Duration::from_secs(4), self.open(&self.endpoint)).await {
                    Ok(Ok(stream)) => return Ok(stream),
                    Ok(Err(e)) if e.kind() == io::ErrorKind::PermissionDenied => return Err(e),
                    _ => self.clock.discard(),
                }
                self.open(&Endpoint::Default).await
            } else {
                self.open(&self.endpoint).await
            }
        });
        // 落选路径仍在握手时立即撤销，不能让它继续占用认证网桥或物理接口。
        let result = tokio::select! {_=retire.cancelled()=>return,v=dial=>v};
        let mut upstream = match result {
            Ok(Ok(upstream)) => upstream,
            other => {
                if other.is_err() {
                    self.clock.reason("建立上游连接超时");
                }
                let _ = local.write_all(&[5, 1, 0, 1, 0, 0, 0, 0, 0, 0]).await;
                return;
            }
        };
        if self.target.scheme() == "https" {
            self.clock.next("tls");
        }
        let witness = self
            .lifetime
            .as_ref()
            .and_then(|watch| watch.begin(&local).map(|stamp| (watch, stamp)));
        let timed = witness.is_some();
        if local
            .write_all(&[5, 0, 0, 1, 127, 0, 0, 1, 0, 0])
            .await
            .is_err()
        {
            return;
        }
        // 不给正常流式响应设总时限。任一端已经半关闭时，另一端最多再排空 15 秒。
        let (mut lr, mut lw) = local.split();
        let (mut ur, mut uw) = tokio::io::split(&mut upstream);
        let send = async {
            tokio::io::copy(&mut lr, &mut uw).await?;
            let ended = timed.then(std::time::Instant::now);
            uw.shutdown().await.map(|()| ended)
        };
        let receive = async {
            tokio::io::copy(&mut ur, &mut lw).await?;
            let ended = timed.then(std::time::Instant::now);
            lw.shutdown().await.map(|()| ended)
        };
        tokio::pin!(send, receive);
        let drain = Duration::from_secs(15);
        tokio::select! {
            res=&mut send=>if res.is_ok(){let _=timeout(drain,receive).await;},
            res=&mut receive=>if let Ok(peer)=res {
                // 排空仍按原方向和时限进行；半关、错误、超时本身均不是可采信的样本。
                let sent = timeout(drain, send).await;
                if let (Some((watch, stamp)), Some(peer), Ok(Ok(Some(local)))) = (witness, peer, sent) {
                    watch.retired(stamp, peer, local);
                }
            },
        }
    }
}
pub(super) fn start(
    core: &Core,
    url: &Url,
    route: &Route,
    endpoint: &Endpoint,
    clock: Clock,
    lifetime: Option<super::idle::Watch>,
) -> Option<(reqwest::Proxy, Arc<DropGuard>)> {
    tokio::runtime::Handle::try_current().ok()?;
    let server = std::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).ok()?;
    server.set_nonblocking(true).ok()?;
    let port = server.local_addr().ok()?.port();
    let server = TcpListener::from_std(server).ok()?;
    let key = hex::encode(rand::random::<[u8; 32]>());
    let proxy = reqwest::Proxy::all(format!("socks5h://route:{key}@127.0.0.1:{port}")).ok()?;
    let mut target = url.clone();
    target.set_path("/");
    target.set_query(None);
    target.set_fragment(None);
    let binding = Arc::new(Binding {
        lifetime,
        target,
        route: route.clone(),
        endpoint: endpoint.clone(),
        key,
        clock,
    });
    let end = CancellationToken::new();
    let lease = Arc::new(end.clone().drop_guard());
    let cancel = core.network.0.cancel.clone();
    let shutdown = core.shutdown.clone();
    let tasks = core.network.0.tasks.clone();
    let permits = Arc::new(tokio::sync::Semaphore::new(64));
    core.network.0.tasks.spawn(async move {
        loop {
            let socket = tokio::select! {
                biased;
                _=end.cancelled()=>break,
                _=cancel.cancelled()=>break,
                _=shutdown.cancelled()=>break,
                v=server.accept()=>v,
            };
            let Ok((stream, peer)) = socket else {
                break;
            };
            if !peer.ip().is_loopback() {
                continue;
            }
            let Ok(permit) = permits.clone().try_acquire_owned() else {
                continue;
            };
            let bind = binding.clone();
            let stop = cancel.clone();
            let close = shutdown.clone();
            let retire = end.clone();
            tasks.spawn(async move {
                // 淘汰仅阻止新连接，已建立的 SSE 流等双方关闭或内核退出。
                let _permit = permit;
                tokio::select! {
                    _=stop.cancelled()=>{},
                    _=close.cancelled()=>{},
                    _=bind.serve(stream,retire)=>{},
                }
            });
        }
    });
    Some((proxy, lease))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn only_an_authenticated_connection_to_the_bound_authority_is_accepted() {
        for (key, requested, expected) in
            [(b'a', 8443, true), (b'b', 8443, false), (b'a', 8444, false)]
        {
            let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
            let target = Url::parse("https://service.native.invalid:8443").unwrap();
            let service = Binding {
                lifetime: None,
                target,
                route: Route::Direct,
                key: "a".repeat(64),
                endpoint: Endpoint::Default,
                clock: Clock::default(),
            };
            let mut peer = TcpStream::connect(listener.local_addr().unwrap())
                .await
                .unwrap();
            let (mut local, _) = listener.accept().await.unwrap();
            let mut bytes = b"\x05\x01\x02\x01\x05route\x40".to_vec();
            bytes.extend([key; 64]);
            let name = b"service.native.invalid";
            bytes.extend([5, 1, 0, 3, name.len() as u8]);
            bytes.extend(name);
            bytes.extend((requested as u16).to_be_bytes());
            peer.write_all(&bytes).await.unwrap();
            let result = timeout(Duration::from_secs(1), service.authenticate(&mut local))
                .await
                .unwrap();
            assert_eq!(result.is_ok(), expected);
        }
    }
}
