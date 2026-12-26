//! 进程内网卡桥。业务拨号仅由认证通过且目标已锁定的连接适配器调用。
//! 出口和 DNS 缓存随网卡或配置变化失效，旧会话不会被强制中断。
pub(super) use super::nic::Adapter;
use super::{
    Core,
    bound_dns::Resolver,
    dns::{self, Endpoint, Source},
    nic,
    platform::Identity,
    policy::{Bypass, host, loopback, origin},
    transport::Clock,
};
use parking_lot::Mutex;
use serde_json::{Value, json};
use std::{
    io,
    net::{IpAddr, SocketAddr},
    sync::Arc,
    time::{Duration, Instant},
};
use tokio::{net::TcpStream, time::timeout};
use tokio_util::sync::CancellationToken;
use url::Url;

#[derive(Clone)]
pub(super) struct Bridge {
    pub id: [u8; 32],
    pub route: Arc<Adapter>,
    pub resolver: Resolver,
    net: Identity,
    cancel: CancellationToken,
}
impl Bridge {
    pub fn new(route: Adapter, net: Identity, cancel: CancellationToken) -> Self {
        let resolver = Resolver::new(route);
        Self {
            id: rand::random(),
            route: resolver.adapter.clone(),
            resolver,
            net,
            cancel,
        }
    }
    pub fn active(&self) -> bool {
        !self.cancel.is_cancelled()
    }
    pub async fn preselect(&self, target: &Url, index: usize, start: Instant) -> Option<Source> {
        if !self.active() || origin(target) != crate::BASE_URL {
            return None;
        }
        let custom = if index == 0 {
            None
        } else {
            Some(dns::RESOLVERS.get(index)?.parse().ok()?)
        };
        let data = self.resolver.inspect(host(target), custom).await.ok()?;
        let ttl = data.until.saturating_duration_since(start).as_secs();
        Some(Source::addresses(
            index,
            data.ips.into_iter().map(|ip| (ip, ttl)).collect(),
            start,
        ))
    }
    pub async fn open(
        &self,
        target: &Url,
        pick: &Endpoint,
        clock: &Clock,
    ) -> io::Result<TcpStream> {
        if !self.active()
            || loopback(target)
            || !matches!(target.scheme(), "http" | "https")
            || !target.username().is_empty()
            || target.password().is_some()
        {
            return Err(nic::denied("当前目标不允许通过物理网卡直连。"));
        }
        let port = target
            .port_or_known_default()
            .ok_or_else(|| nic::denied("物理网卡连接端口无效。"))?;
        let name = host(target);
        let addresses = match pick {
            Endpoint::Default => {
                let domain = name.parse::<IpAddr>().is_err();
                if domain {
                    clock.next("dns");
                }
                let data = self.resolver.resolve_name(name, None).await?;
                if domain {
                    clock.next("connect");
                }
                data.ips
            }
            Endpoint::Ip(ip) if origin(target) == crate::BASE_URL && dns::public(*ip) => vec![*ip],
            _ => return Err(nic::denied("预选入口不属于已授权的官方服务。")),
        };
        if origin(target) == crate::BASE_URL && addresses.iter().any(|ip| !dns::public(*ip)) {
            return Err(nic::denied("官方服务返回非公网地址，已停止物理连接。"));
        }
        let until = Instant::now() + Duration::from_secs(10);
        let mut last = nic::denied("指定物理网卡无法到达目标。");
        for (i, &ip) in addresses.iter().take(12).enumerate() {
            let remaining = until.saturating_duration_since(Instant::now());
            if remaining.is_zero() || !self.active() {
                break;
            }
            let slice = (remaining / ((addresses.len().min(12) - i) as u32))
                .max(Duration::from_millis(150))
                .min(remaining);
            match timeout(slice, self.route.tcp(SocketAddr::new(ip, port))).await {
                Ok(Ok(stream)) => return Ok(stream),
                Ok(Err(e)) => last = e,
                Err(_) => last = io::Error::new(io::ErrorKind::TimedOut, "物理网卡建连超时。"),
            }
        }
        Err(last)
    }
}
#[derive(Default)]
struct Inventory {
    session: Option<(Bypass, Bridge)>,
    selected: Option<Adapter>,
    adapters: Vec<Adapter>,
    error: Option<String>,
    failed: Option<(Instant, Bypass)>,
}
#[derive(Default)]
pub(super) struct Manager {
    state: Mutex<Inventory>,
    gate: tokio::sync::Mutex<()>,
}
impl Manager {
    pub fn current(&self, cfg: &Bypass, net: &Identity) -> Option<Bridge> {
        self.state
            .lock()
            .session
            .as_ref()
            .filter(|(c, s)| c == cfg && s.active() && &s.net == net)
            .map(|(_, s)| s.clone())
    }
    pub fn snapshot(&self, cfg: &Bypass) -> Value {
        let state = self.state.lock();
        let session = state
            .session
            .as_ref()
            .filter(|(c, b)| c == cfg && b.active());
        let selected = session
            .map(|(_, b)| b.route.as_ref())
            .or(state.selected.as_ref());
        json!({"config":cfg,"bridgeRunning":session.is_some(),"selected":selected,"adapters":state.adapters,"error":state.error})
    }
    pub fn closed(&self) {
        *self.state.lock() = Inventory::default();
    }
    pub async fn sync(&self, core: &Core, cfg: &Bypass, changed: bool) {
        self.refresh(core, cfg, changed, false).await;
    }
    pub async fn inspect(&self, core: &Core, cfg: &Bypass) {
        self.refresh(core, cfg, false, true).await;
    }
    async fn refresh(&self, core: &Core, cfg: &Bypass, changed: bool, inspect: bool) {
        let _guard = self.gate.lock().await;
        if super::stopped(core) || Bypass::from_db(core).as_ref().ok() != Some(cfg) {
            return;
        }
        let net = if cfg.physical() && !inspect {
            core.network.0.environment.snapshot(changed).1
        } else {
            core.network.0.environment.cached().1
        };
        {
            let mut state = self.state.lock();
            if changed {
                state.selected = None;
                state.failed = None;
                state.adapters.clear();
            }
            if !cfg.physical() {
                state.session = None;
                state.error = None;
                state.failed = None;
                if !inspect {
                    return;
                }
            }
            if !inspect
                && state
                    .session
                    .as_ref()
                    .is_some_and(|(c, b)| c == cfg && b.active() && b.net == net)
            {
                return;
            }
            if !inspect
                && state
                    .failed
                    .as_ref()
                    .is_some_and(|(t, c)| c == cfg && t.elapsed() < Duration::from_secs(5))
            {
                return;
            }
            // 真正换网立即失效；只有网卡排序变化时暂存旧绑定，复核通过后才允许复用。
            if !inspect
                && state.session.as_ref().is_some_and(|(old, bridge)| {
                    old != cfg
                        || !bridge.active()
                        || bridge.net.fingerprint != net.fingerprint
                        || bridge.net.tunnel != net.tunnel
                })
            {
                state.session = None;
            }
        }
        let result = tokio::select! {
            _=core.network.0.cancel.cancelled()=>return,
            _=core.shutdown.cancelled()=>return,
            items=nic::inventory(&cfg.dns_servers)=>items,
        };
        if super::stopped(core) || Bypass::from_db(core).as_ref().ok() != Some(cfg) {
            return;
        }
        let mut state = self.state.lock();
        match result {
            Err(e) => {
                state.error = Some(e.message);
                state.selected = None;
                state.adapters.clear();
                if !inspect {
                    state.session = None;
                    state.failed = Some((Instant::now(), cfg.clone()));
                }
            }
            Ok(items) => {
                state.selected = nic::choose(&items, &cfg.interface_name);
                state.adapters = items;
                if inspect {
                    if !cfg.physical() || state.session.is_some() {
                        state.error = None;
                    }
                    return;
                }
                if let Some(route) = state.selected.clone() {
                    if let Some((old, bridge)) = &mut state.session
                        && old == cfg
                        && bridge.active()
                        && bridge.net.fingerprint == net.fingerprint
                        && bridge.net.tunnel == net.tunnel
                        && bridge.route.same_exit(&route)
                    {
                        // 使用原有连接、DNS 缓存和不可变源地址，仅刷新排序与可见状态。
                        bridge.net = net;
                        bridge.route = Arc::new(route);
                    } else {
                        state.session = Some((
                            cfg.clone(),
                            Bridge::new(route, net, core.network.0.cancel.child_token()),
                        ));
                    }
                    state.failed = None;
                    state.error = None;
                } else {
                    state.session = None;
                    state.failed = Some((Instant::now(), cfg.clone()));
                    state.error = Some(nic::NO_ROUTE.to_owned());
                }
            }
        }
    }
}
