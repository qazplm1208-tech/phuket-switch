//! 连接池和建连边界。只在尚未交付请求时报告拨号失败，从不重放请求。
use super::{
    Core, Inner,
    bridge::Bridge,
    dns::Endpoint,
    idle,
    policy::{Lane, host, origin},
    relay,
};
use parking_lot::Mutex;
use reqwest::{Client, ClientBuilder};
use serde::Serialize;
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{
    io,
    net::SocketAddr,
    sync::{Arc, OnceLock, Weak},
    task::{Context, Poll},
    time::{Duration, Instant},
};
use tokio::time::{timeout, timeout_at};
use tokio_util::sync::DropGuard;
use tower::{Layer, Service};
use url::Url;

#[derive(Clone)]
pub(super) enum Route {
    Direct,
    Proxy(Url),
    Physical(Bridge),
}
impl Route {
    pub fn lane(&self) -> Lane {
        if matches!(self, Self::Proxy(_)) {
            Lane::Proxy
        } else {
            Lane::Direct
        }
    }
    pub fn kind(&self) -> &'static str {
        match self {
            Self::Direct => "system",
            Self::Physical(_) => "physical",
            Self::Proxy(_) => "proxy",
        }
    }
    pub fn key(&self, url: &Url) -> [u8; 32] {
        let mut hash = Sha256::new();
        hash.update(origin(url));
        hash.update([0]);
        hash.update(self.kind());
        match self {
            Self::Direct => {}
            Self::Proxy(proxy) => hash.update(proxy.as_str()),
            Self::Physical(bridge) => hash.update(bridge.id),
        }
        hash.finalize().into()
    }
}

pub(super) fn builder() -> ClientBuilder {
    Client::builder()
        .user_agent(concat!("PhuketSwitch/", env!("CARGO_PKG_VERSION")))
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .retry(reqwest::retry::never())
        .tcp_nodelay(true)
        .pool_idle_timeout(idle::DEFAULT)
        // 与桌面共享客户端保持一致，容纳一轮八个并发请求；空闲连接仍受 90 秒上限约束。
        .pool_max_idle_per_host(8)
        .connect_timeout(Duration::from_secs(12))
}
async fn read(mut res: reqwest::Response, strict: bool) -> Option<Vec<u8>> {
    const LIMIT: usize = 32 * 1024;
    let mut buf = Vec::new();
    while let Some(chunk) = res.chunk().await.ok()? {
        if chunk.len() > LIMIT - buf.len() {
            if strict {
                return None;
            }
            buf.extend_from_slice(&chunk[..LIMIT - buf.len()]);
            break;
        }
        buf.extend_from_slice(&chunk);
    }
    Some(buf)
}
pub(super) async fn small_json(res: reqwest::Response) -> Option<Value> {
    if !res.status().is_success()
        || !res
            .headers()
            .get("content-type")?
            .to_str()
            .ok()?
            .to_ascii_lowercase()
            .contains("json")
    {
        return None;
    }
    serde_json::from_slice(&read(res, true).await?).ok()
}

#[derive(Default, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Measurement {
    pub ok: bool,
    pub status_code: Option<u16>,
    pub latency_ms: Option<u64>,
    pub dns_ms: Option<u64>,
    pub connect_ms: Option<u64>,
    pub tunnel_ms: Option<u64>,
    pub tls_ms: Option<u64>,
    pub wait_ms: Option<u64>,
    pub reused: bool,
    pub failed_at: Option<&'static str>,
    pub error: Option<String>,
}
impl Measurement {
    pub fn failure(phase: &'static str, message: &str) -> Self {
        Self {
            failed_at: Some(phase),
            error: Some(message.into()),
            ..Self::default()
        }
    }
}
struct Timer {
    start: Instant,
    mark: Instant,
    phase: &'static str,
    item: Measurement,
}

#[derive(Clone, Default)]
pub(super) struct Clock(Arc<Mutex<Option<Timer>>>, Arc<OnceLock<Observation>>);
impl Clock {
    pub fn measuring(&self) -> bool {
        self.0.lock().is_some()
    }
    pub fn discard(&self) {
        if let Some(o) = self.1.get()
            && let Some(inner) = o.inner.upgrade()
        {
            let mut state = inner.state.lock();
            let path = &mut state.paths[o.lane as usize];
            if path.ready.as_ref().is_some_and(|p| p.id == o.id) {
                path.reset("failure");
            }
        }
    }
    fn start(&self) {
        let start = Instant::now();
        *self.0.lock() = Some(Timer {
            start,
            mark: start,
            phase: "response",
            item: Measurement {
                reused: true,
                ..Default::default()
            },
        });
    }
    fn opening(&self) {
        if let Some(timer) = self.0.lock().as_mut() {
            timer.phase = "connect";
            timer.item.reused = false;
            timer.mark = Instant::now();
        }
    }
    pub fn next(&self, phase: &'static str) {
        let mut timer = self.0.lock();
        let Some(t) = timer.as_mut() else {
            return;
        };
        let elapsed = Some(t.mark.elapsed().as_millis() as u64);
        match t.phase {
            "dns" => t.item.dns_ms = elapsed,
            "connect" => t.item.connect_ms = elapsed,
            "tunnel" => t.item.tunnel_ms = elapsed,
            "tls" => t.item.tls_ms = elapsed,
            "response" => t.item.wait_ms = elapsed,
            _ => {}
        }
        t.phase = phase;
        t.mark = Instant::now();
    }
    pub fn reason(&self, msg: &'static str) {
        if let Some(t) = self.0.lock().as_mut() {
            t.item.error = Some(msg.to_owned());
        }
    }
    fn headers(&self, code: u16) {
        self.next("read");
        if let Some(t) = self.0.lock().as_mut() {
            t.item.latency_ms = Some(t.start.elapsed().as_millis() as u64);
            t.item.status_code = Some(code);
        }
    }
    fn finish(&self, ok: bool, timed_out: bool) -> Measurement {
        let Some(mut t) = self.0.lock().take() else {
            return Measurement::failure("connect", "检测已取消。");
        };
        t.item.ok = ok;
        if !ok {
            let phase = if t.phase == "read" && t.item.error.is_some() {
                "response"
            } else {
                t.phase
            };
            t.item.failed_at = Some(phase);
            let name = match phase {
                "dns" => "解析",
                "connect" => "建连",
                "tunnel" => "代理隧道",
                "tls" => "TLS 证书或握手",
                "read" => "读取响应",
                _ => "等待响应头",
            };
            if timed_out {
                t.item.error = Some(format!("{name}超时"));
            } else if t.item.error.is_none() {
                t.item.error = Some(format!("{name}失败"));
            }
        }
        t.item
            .latency_ms
            .get_or_insert(t.start.elapsed().as_millis() as u64);
        t.item
    }
}

// 只保留弱引用，连接池不能阻止内核退出。旧池的迟到失败不得影响新出口。
#[derive(Clone)]
struct Observation {
    inner: Weak<Inner>,
    lane: Lane,
    id: u64,
}
#[derive(Clone, Default)]
struct Monitor {
    clock: Clock,
    denied: bool,
    _lease: Option<Arc<DropGuard>>,
    _bridge: Option<Bridge>,
}
#[derive(Clone)]
struct Watched<S> {
    inner: S,
    monitor: Monitor,
}
impl<S> Layer<S> for Monitor {
    type Service = Watched<S>;
    fn layer(&self, inner: S) -> Self::Service {
        Watched {
            inner,
            monitor: self.clone(),
        }
    }
}
type BoxError = Box<dyn std::error::Error + Send + Sync>;
impl<T, S> Service<T> for Watched<S>
where
    S: Service<T, Error = BoxError> + Send + 'static,
    S::Future: Send + 'static,
    S::Response: Send + 'static,
{
    type Response = S::Response;
    type Error = BoxError;
    type Future =
        futures_util::future::BoxFuture<'static, std::result::Result<S::Response, BoxError>>;
    fn poll_ready(&mut self, cx: &mut Context<'_>) -> Poll<std::result::Result<(), BoxError>> {
        self.inner.poll_ready(cx)
    }
    fn call(&mut self, request: T) -> Self::Future {
        let watch = self.monitor.clone();
        if watch.denied || watch._bridge.as_ref().is_some_and(|b| !b.active()) {
            return Box::pin(async {
                Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    "当前网络策略不允许使用此出口。",
                )
                .into())
            });
        }
        watch.clock.opening();
        let future = self.inner.call(request);
        Box::pin(async move {
            let result = match timeout(Duration::from_millis(11900), future).await {
                Ok(v) => v,
                Err(_) => Err(io::Error::new(io::ErrorKind::TimedOut, "建立上游连接超时。").into()),
            };
            if result.is_ok() {
                watch.clock.next("response");
            } else if let Some(o) = watch.clock.1.get()
                && let Some(inner) = o.inner.upgrade()
            {
                inner.unavailable(o.lane, o.id);
            }
            result
        })
    }
}
pub(super) fn denied() -> Client {
    static CLIENT: OnceLock<Client> = OnceLock::new();
    // 接口必须返回 Client，策略阻断不能回退到默认客户端、保留端口或可解析的占位域名。
    CLIENT
        .get_or_init(|| {
            builder()
                .connector_layer(Monitor {
                    denied: true,
                    ..Monitor::default()
                })
                .build()
                .expect("无法初始化受限网络客户端。")
        })
        .clone()
}
#[derive(Clone)]
pub(super) struct Pool {
    pub clients: idle::Clients,
    monitor: Monitor,
}
impl Pool {
    pub fn observe(&self, core: &Core, lane: Lane, id: u64) {
        let _ = self.monitor.clock.1.set(Observation {
            inner: Arc::downgrade(&core.network.0),
            lane,
            id,
        });
    }
    pub fn build(
        core: &Core,
        url: &Url,
        route: &Route,
        endpoint: &Endpoint,
        probe: bool,
    ) -> Option<Self> {
        let mut monitor = Monitor::default();
        let mut resolved = None;
        let mut via = None;
        #[cfg(test)]
        if host(url) == "service.native.invalid" {
            resolved = Some((
                host(url).to_owned(),
                SocketAddr::new(std::net::Ipv4Addr::LOCALHOST.into(), 0),
            ));
        }
        let https = url.scheme() == "https";
        if let Route::Physical(bridge) = route {
            monitor._bridge = Some(bridge.clone());
        }
        // 物理网卡、分段检测、非 TLS 的 CONNECT 及代理指定 IP 需要适配拨号。
        // 普通请求由 reqwest 原生直连或直接使用系统已配置的 HTTP(S) 代理。
        let adapt = matches!(route, Route::Physical(_))
            || (probe
                && (https
                    || !matches!(route, Route::Direct)
                    || (host(url).parse::<std::net::IpAddr>().is_err()
                        && matches!(endpoint, Endpoint::Default))))
            || (!https && !matches!(route, Route::Direct))
            || matches!((route, endpoint), (Route::Proxy(_), Endpoint::Ip(_)));
        // 仅普通的明文固定 CONNECT。预选、探测、指定解析、物理网卡和 TLS 均不参与。
        let lifetime = (!probe
            && url.scheme() == "http"
            && matches!(endpoint, Endpoint::Default)
            && matches!(route, Route::Proxy(proxy) if proxy.scheme() == "http"))
        .then(idle::Watch::default);
        if adapt {
            let (proxy, lease) = relay::start(
                core,
                url,
                route,
                endpoint,
                monitor.clock.clone(),
                lifetime.clone(),
            )?;
            monitor._lease = Some(lease);
            via = Some(proxy);
        } else {
            match (route, endpoint) {
                (Route::Direct, Endpoint::Ip(ip)) => {
                    let address = *ip;
                    // 预选测试用保留测试域名与模拟解析值，拨号必须落在本地夹具。
                    #[cfg(test)]
                    let address = if host(url) == "service.native.invalid" {
                        std::net::Ipv4Addr::LOCALHOST.into()
                    } else if address.is_loopback() {
                        address
                    } else {
                        return None;
                    };
                    resolved = Some((host(url).to_owned(), SocketAddr::new(address, 0)))
                }
                (Route::Direct, Endpoint::Default) => {}
                (Route::Proxy(proxy), Endpoint::Default) => {
                    via = Some(reqwest::Proxy::all(proxy.clone()).ok()?)
                }
                _ => return None,
            }
        }
        // 换代只调整空闲时间，不重新解析预选地址，也不新选出口或重建转发器。
        let observed = monitor.clone();
        let mut clients = idle::Clients::new(
            move |ttl| {
                let mut client = builder().pool_idle_timeout(ttl);
                if let Some((name, addr)) = &resolved {
                    client = client.resolve(name, *addr);
                }
                if let Some(proxy) = &via {
                    client = client.proxy(proxy.clone());
                }
                client.connector_layer(observed.clone()).build().ok()
            },
            probe,
        )?;
        if let Some(watch) = lifetime {
            watch.bind(&mut clients);
        }
        Some(Self { clients, monitor })
    }
    // 单个探测池在入选业务池前只做串行的两次无凭据请求。
    pub async fn measure(
        &self,
        target: &Url,
        api: bool,
        strict: bool,
        until: Instant,
    ) -> Measurement {
        let mut url = target.clone();
        url.set_path(if api { "/v1/models" } else { "/" });
        url.set_query(None);
        url.set_fragment(None);
        let clock = &self.monitor.clock;
        clock.start();
        if until <= Instant::now() {
            clock.opening();
            return clock.finish(false, true);
        }
        let task = async {
            let Some(lease) = self.clients.checkout().await else {
                return (false, false);
            };
            let req = if api {
                lease.client.get(url)
            } else {
                lease.client.head(url)
            };
            let response = match req.header("accept-encoding", "identity").send().await {
                Ok(r) => r,
                Err(e) => return (false, e.is_timeout()),
            };
            let status = response.status();
            clock.headers(status.as_u16());
            lease.observe(&response);
            let mime = response
                .headers()
                .get("content-type")
                .and_then(|v| v.to_str().ok())
                .unwrap_or_default()
                .to_ascii_lowercase();
            let Some(body) = read(response, false).await else {
                return (false, false);
            };
            let prefix = String::from_utf8_lossy(&body[..body.len().min(128)])
                .trim_start()
                .to_ascii_lowercase();
            let html = mime.contains("text/html")
                || prefix.starts_with("<!doctype html")
                || prefix.starts_with("<html");
            let json = mime.contains("json") || prefix.starts_with(['{', '[']);
            let ok = if api {
                !html && (status == 401 || status.is_success() && (!strict || json))
            } else {
                status.is_success()
            };
            if !ok {
                if api && html {
                    clock.reason("API 返回网页，未确认接口可用");
                } else if status.is_redirection() {
                    clock.reason("重定向，未跟随");
                } else if status == 429 {
                    clock.reason("已限流");
                } else if status == 407 {
                    clock.reason("代理要求认证");
                } else if let Some(t) = clock.0.lock().as_mut() {
                    t.item.error = Some(format!("HTTP {}", status.as_u16()));
                }
            }
            (ok, false)
        };
        let (ok, timeout) = timeout_at(until.into(), task)
            .await
            .unwrap_or((false, true));
        clock.finish(ok, timeout)
    }
}
