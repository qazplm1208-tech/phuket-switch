//! Phuket Switch 网络出口与启动诊断。同步转发只读连接池，不等待测速或预热。
mod bound_dns;
mod bridge;
mod hops;
mod idle;
pub(crate) use idle::{Approval, PoolUse};
#[cfg(target_os = "macos")]
mod native_mac;
#[cfg(windows)]
mod native_win;
mod nic;
pub use nic::{adapters, physical_client, physical_route, physical_tcp, physical_udp};
mod diagnostic;
mod dns;
mod paths;
mod platform;
mod policy;
mod relay;
#[cfg(test)]
mod tests;
mod transport;

use crate::{Core, Error, Result, now};
use diagnostic::{Check, Outcome};
use dns::Endpoint;
use futures_util::{StreamExt, stream};
use parking_lot::Mutex;
use paths::{Selection, View};
use policy::{Bypass, BypassMode, Config, History, Lane, Mode, Policy, loopback, origin, web_url};
use reqwest::Client;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::VecDeque,
    sync::{
        Arc, Weak,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};
use tokio::time::timeout;
use tokio_util::{sync::CancellationToken, task::TaskTracker};
use transport::{Pool, Route};
use url::Url;

pub(super) const DEFAULT_IDLE: Duration = idle::DEFAULT;
type InheritedFactory = fn(Duration) -> reqwest::Result<Client>;

#[derive(Clone, Default)]
pub struct Network(Arc<Inner>, Option<InheritedFactory>);

impl Network {
    pub(crate) fn bind_inherited(&mut self, factory: InheritedFactory) {
        self.1 = Some(factory);
    }
}

#[derive(Default)]
struct Inner {
    state: Mutex<State>,
    environment: platform::Environment,
    bridge: bridge::Manager,
    gate: tokio::sync::Mutex<()>,
    cancel: CancellationToken,
    tasks: TaskTracker,
    background: AtomicBool,
    counter: AtomicU64,
}
#[derive(PartialEq, Eq)]
enum PoolKey {
    Routed([u8; 32]),
    Inherited([u8; 32]),
}
struct Cached {
    id: u64,
    key: PoolKey,
    clients: idle::Clients,
}
#[derive(Default)]
struct PathSlot {
    view: Option<View>,
    ready: Option<Cached>,
    expires: Option<Instant>,
    refresh: Option<Instant>,
    hops: CancellationToken,
}
impl PathSlot {
    fn reset(&mut self, reason: &'static str) {
        self.hops.cancel();
        self.ready = None;
        self.expires = None;
        self.refresh = if reason == "failure" {
            Some(Instant::now() + Duration::from_secs(5))
        } else {
            None
        };
        if let Some(view) = &mut self.view {
            *view = View::new(view.route, "expired", Some(reason));
        }
    }
    fn expire(&mut self) {
        if self.expires.is_some_and(|t| t <= Instant::now()) {
            self.reset("changed");
        }
    }
    fn due(&self) -> bool {
        self.refresh.is_none_or(|time| time <= Instant::now())
    }
}
#[derive(PartialEq, Eq)]
struct Scope {
    target: String,
    config: Config,
    bypass: Bypass,
    proxy: Option<[u8; 32]>,
    required: bool,
    excluded: bool,
    net: platform::Identity,
}
impl Scope {
    fn new(policy: &Policy) -> Self {
        Self {
            target: origin(&policy.target),
            config: policy.config.clone(),
            bypass: policy.bypass.clone(),
            proxy: policy
                .exit
                .proxy
                .clone()
                .map(|p| Route::Proxy(p).key(&policy.target)),
            required: policy.exit.required,
            excluded: policy.exit.excluded,
            net: platform::Identity {
                // 物理出口的连接池键已包含绑定标识。若最终网卡未变，度量波动不影响连接。
                ranking: if policy.bypass.physical() {
                    None
                } else {
                    policy.net.ranking
                },
                ..policy.net.clone()
            },
        }
    }
}
#[derive(Default)]
struct State {
    scope: Option<Scope>,
    history: History,
    pool: VecDeque<Cached>,
    inherited_scope: Option<Arc<[u8; 32]>>,
    paths: [PathSlot; 2],
    check: Check,
}
impl State {
    fn sync(&mut self, scope: Scope) {
        if self.scope.as_ref() != Some(&scope) {
            self.history = History::default();
            self.pool.clear();
            self.inherited_scope = None;
            for path in &mut self.paths {
                path.reset("changed");
            }
            if self
                .scope
                .as_ref()
                .is_some_and(|s| s.target != scope.target)
            {
                self.check = Check::default();
            }
            self.scope = Some(scope);
        }
        for path in &mut self.paths {
            path.expire();
        }
    }
    fn invalidate(&mut self) {
        self.scope = None;
        self.pool.clear();
        self.inherited_scope = None;
        self.history = History::default();
        for path in &mut self.paths {
            path.reset("changed");
            *path = PathSlot::default();
        }
    }
    fn json(&self, policy: &Policy) -> Value {
        self.check.json(
            policy,
            policy.view(&self.history),
            [self.paths[0].view.as_ref(), self.paths[1].view.as_ref()],
        )
    }
    fn cached(&mut self, key: &PoolKey) -> Option<idle::Clients> {
        let i = self.pool.iter().position(|item| &item.key == key)?;
        let cached = self.pool.remove(i)?;
        let clients = cached.clients.clone();
        self.pool.push_back(cached);
        Some(clients)
    }
    fn remember(&mut self, cached: Cached) -> idle::Clients {
        let clients = cached.clients.clone();
        if self.pool.len() >= 32 {
            self.pool.pop_front();
        }
        self.pool.push_back(cached);
        clients
    }
    fn inherited(&mut self, core: &Core, url: &Url) -> Result<ClientSource> {
        let Some(factory) = core.network.1 else {
            return Ok(ClientSource::Fixed);
        };
        // 继承与显式选路分池；只保留源的指纹，不含路径、查询串或账号。
        let key = PoolKey::Inherited(Sha256::digest(origin(url)).into());
        let scope = Arc::downgrade(self.inherited_scope.as_ref().ok_or_else(unavailable)?);
        let clients = if let Some(c) = self.cached(&key) {
            c
        } else {
            let id = core.network.0.counter.fetch_add(1, Ordering::Relaxed);
            // 仅登记工厂，首用和换代都在选路锁外构造。
            let clients =
                idle::Clients::new(move |ttl| factory(ttl).ok(), false).ok_or_else(unavailable)?;
            self.remember(Cached { id, key, clients })
        };
        Ok(ClientSource::Inherited(clients, scope))
    }
}
impl Inner {
    fn unavailable(&self, lane: Lane, id: u64) {
        let mut state = self.state.lock();
        let slot = &mut state.paths[lane as usize];
        if slot.ready.as_ref().is_some_and(|p| p.id == id) {
            slot.reset("failure");
        } else if !state.pool.iter().any(|p| p.id == id) {
            return;
        }
        state.history.unavailable(lane);
    }
    fn cache(&self, core: &Core, pool: Pool, key: [u8; 32], lane: Lane, observe: bool) -> Cached {
        let id = self.counter.fetch_add(1, Ordering::Relaxed);
        if observe {
            pool.observe(core, lane, id);
        }
        Cached {
            id,
            key: PoolKey::Routed(key),
            clients: pool.clients,
        }
    }
    fn snapshot(&self, core: &Core) -> Result<Value> {
        let policy = Policy::cached(core, &policy::target(core)?)?;
        let mut state = self.state.lock();
        state.sync(Scope::new(&policy));
        Ok(state.json(&policy))
    }
}

fn direct(core: &Core, policy: &Policy) -> Option<Route> {
    let cfg = &policy.bypass;
    if cfg.physical() {
        core.network
            .0
            .bridge
            .current(cfg, &policy.net)
            .map(Route::Physical)
    } else {
        Some(Route::Direct)
    }
}
fn stopped(core: &Core) -> bool {
    core.network.0.cancel.is_cancelled() || core.shutdown.is_cancelled()
}
fn unavailable() -> Error {
    Error::new(
        503,
        "NETWORK_POLICY",
        "当前出口不可用，未尝试未授权的线路。",
    )
}

enum ClientSource {
    Fixed,
    Routed(idle::Clients),
    Inherited(idle::Clients, Weak<[u8; 32]>),
}
struct Dispatch {
    clients: ClientSource,
    bypass: bool,
    route: Option<bridge::Adapter>,
}
impl Dispatch {
    async fn checkout(&self, core: &Core) -> Option<idle::Lease> {
        match &self.clients {
            ClientSource::Routed(clients) => clients.checkout().await,
            // 默认客户端可能继承系统或调用方的特定策略，不能用直连构造器替代。
            ClientSource::Fixed => Some(idle::Lease::fixed(core.client.clone())),
            ClientSource::Inherited(clients, scope) => {
                let lease = clients.checkout().await?;
                // 选路后可能异步建池。只有当前出口持有强引用；换网、策略失效或关闭时拒绝旧租约。
                (scope.strong_count() != 0 && !stopped(core)).then_some(lease)
            }
        }
    }
}
fn dispatch(core: &Core, url: &Url) -> Result<Dispatch> {
    if stopped(core) {
        return Err(unavailable());
    }
    let inner = &core.network.0;
    let target = policy::target(core)?;
    let same = target.origin() == url.origin() && !loopback(url);
    let policy = Policy::read(core, &target, false)?;
    let scope = Scope::new(&policy);
    let inherited_scope = core
        .network
        .1
        .map(|_| policy.settings.inherited_scope(policy.local_port));
    let mut refresh = None;
    let mut state = inner.state.lock();
    state.sync(scope);
    if state.inherited_scope.as_deref() != inherited_scope.as_ref() {
        state
            .pool
            .retain(|item| matches!(item.key, PoolKey::Routed(_)));
        state.inherited_scope = inherited_scope.map(Arc::new);
    }
    let mut bypass = false;
    let mut observe = false;
    let lane = if loopback(url) {
        Some(Lane::Direct)
    } else if same {
        let decision = policy.route(&state.history);
        if decision.active == "blocked" {
            return Err(unavailable());
        }
        observe = policy.config.mode == Mode::Auto && policy.approved() && policy.direct_allowed();
        if policy.config.mode == Mode::Auto
            && state
                .history
                .last_check
                .is_none_or(|t| t.elapsed() >= Duration::from_secs(600))
        {
            refresh = Some(Job::Check);
        }
        let lane = decision
            .lane
            .or_else(|| policy.can_preselect(Lane::Direct).then_some(Lane::Direct));
        if let Some(lane) = lane
            && policy.can_preselect(lane)
            && state.paths[lane as usize].due()
            && state.check.finished.is_some()
            && refresh.is_none()
        {
            refresh = Some(Job::Refresh(lane));
        }
        bypass = lane == Some(Lane::Direct)
            && (policy.bypass.enabled || matches!(policy.config.mode, Mode::Direct | Mode::Auto));
        lane
    } else {
        // 服务专属选路不夺取第三方或私网地址；仅原有全局直连开关在此生效。
        let exit = policy.settings.discover(url, policy.local_port);
        if exit.required {
            if exit.proxy.is_none() {
                return Err(unavailable());
            }
            Some(Lane::Proxy)
        } else if policy.bypass.enabled {
            bypass = true;
            Some(Lane::Direct)
        } else if exit.excluded {
            Some(Lane::Direct)
        } else if exit.unsafe_route {
            return Err(unavailable());
        } else {
            None
        }
    };
    let route = match lane {
        Some(Lane::Direct) if bypass && policy.bypass.physical() => match direct(core, &policy) {
            Some(route) => route,
            None => {
                // 尚未构造 HTTP 请求，交给调用方等待当前物理出口就绪，不向其他出口降级。
                return Err(Error::new(
                    503,
                    "PHYSICAL_REFRESH",
                    "正在核对物理网卡，请稍后再试。",
                ));
            }
        },
        Some(Lane::Direct) => Route::Direct,
        Some(Lane::Proxy) => {
            let proxy = if same {
                policy.exit.proxy.clone()
            } else {
                policy.settings.discover(url, policy.local_port).proxy
            };
            Route::Proxy(proxy.ok_or_else(unavailable)?)
        }
        None => {
            return Ok(Dispatch {
                clients: state.inherited(core, url)?,
                bypass: false,
                route: None,
            });
        }
    };
    let key = route.key(url);
    let lane = route.lane();
    let path = &state.paths[lane as usize];
    let preferred = if same && policy.can_preselect(lane) {
        path.ready
            .as_ref()
            .filter(|p| p.key == PoolKey::Routed(key))
            .map(|p| p.clients.clone())
    } else {
        None
    };
    let fallback = same
        && !bypass
        && lane == Lane::Direct
        && !policy.exit.excluded
        && policy.config.mode == Mode::Inherit;
    let clients = if let Some(c) = preferred {
        bypass |= lane == Lane::Direct;
        ClientSource::Routed(c)
    } else if fallback {
        state.inherited(core, url)?
    } else if let Some(c) = state.cached(&PoolKey::Routed(key)) {
        ClientSource::Routed(c)
    } else {
        let pool =
            Pool::build(core, url, &route, &Endpoint::Default, false).ok_or_else(unavailable)?;
        let cached = inner.cache(core, pool, key, lane, observe);
        ClientSource::Routed(state.remember(cached))
    };
    drop(state);
    if let Some(job) = refresh {
        schedule(core, job);
    }
    let route = if let Route::Physical(b) = route {
        Some((*b.route).clone())
    } else {
        None
    };
    Ok(Dispatch {
        clients,
        bypass,
        route,
    })
}
// 换网后原网卡绑定与新快照不匹配，先等待同一网卡策略重新就绪。
// 检查在发出任何请求之前完成，不执行外网测速，更不会重发已提交的请求。
async fn prepare(core: &Core, url: &Url) -> Result<Dispatch> {
    let result = dispatch(core, url);
    if !matches!(&result,Err(error) if error.code=="PHYSICAL_REFRESH") {
        return result;
    }
    let inner = &core.network.0;
    let cfg = Bypass::from_db(core)?;
    if !cfg.physical() || stopped(core) {
        return Err(unavailable());
    }
    inner.bridge.sync(core, &cfg, false).await;
    if Bypass::from_db(core)? != cfg || stopped(core) {
        return Err(unavailable());
    }
    // 重新核对强制代理、目标和网络身份。网卡仍然不可用时关闭本次出口。
    dispatch(core, url).map_err(|e| {
        if e.code == "PHYSICAL_REFRESH" {
            unavailable()
        } else {
            e
        }
    })
}
/// 无接管时继承内核默认客户端，受限策略失败时禁止发起直连。
pub async fn client(core: &Core, url: &str) -> Client {
    // 调用方有时给出尚未百分号编码的路径；仍按规范化后的源应用策略。
    let Ok(url) = Url::parse(url) else {
        return core.client.clone();
    };
    forwarding_client(core, &url).await.into_client()
}

pub(crate) async fn forwarding_client(core: &Core, url: &Url) -> idle::Lease {
    if !matches!(url.scheme(), "http" | "https") {
        return idle::Lease::fixed(core.client.clone());
    }
    if url.username().is_empty()
        && url.password().is_none()
        && let Ok(dispatch) = prepare(core, url).await
        && let Some(lease) = dispatch.checkout(core).await
    {
        return lease;
    }
    idle::Lease::fixed(transport::denied())
}
enum Job {
    Check,
    Refresh(Lane),
}
fn schedule(core: &Core, job: Job) {
    let inner = &core.network.0;
    if stopped(core)
        || tokio::runtime::Handle::try_current().is_err()
        || inner.background.swap(true, Ordering::AcqRel)
    {
        return;
    }
    let core = core.clone();
    inner.tasks.spawn(async move {
        let inner = &core.network.0;
        let run = async {
            let _gate = inner.gate.lock().await;
            if stopped(&core) {
                return;
            }
            let Ok(target) = policy::target(&core) else {
                return;
            };
            let Ok(policy) = Policy::read(&core, &target, true) else {
                return;
            };
            if policy.bypass.physical() {
                inner.bridge.sync(&core, &policy.bypass, false).await;
            }
            match job {
                Job::Check => {
                    let due = inner
                        .state
                        .lock()
                        .history
                        .last_check
                        .is_none_or(|t| t.elapsed() >= Duration::from_secs(600));
                    if policy.config.mode == Mode::Auto && due {
                        let _ = run_locked(&core).await;
                    }
                }
                Job::Refresh(lane) => {
                    let _ = timeout(Duration::from_secs(10), refresh(&core, &policy, lane)).await;
                }
            }
        };
        tokio::select! {_=inner.cancel.cancelled()=>{},_=core.shutdown.cancelled()=>{},_=run=>{}}
        inner.background.store(false, Ordering::Release);
    });
}

async fn refresh(core: &Core, policy: &Policy, lane: Lane) {
    if !policy.can_preselect(lane) {
        return;
    }
    let inner = &core.network.0;
    {
        let mut state = inner.state.lock();
        state.sync(Scope::new(policy));
        let path = &mut state.paths[lane as usize];
        if !path.due() {
            return;
        }
        path.refresh = Some(Instant::now() + Duration::from_secs(30));
    }
    let route = match lane {
        Lane::Direct => direct(core, policy),
        Lane::Proxy => policy.exit.proxy.clone().map(Route::Proxy),
    };
    let Some(route) = route else {
        return;
    };
    let deadline = Instant::now() + Duration::from_secs(9);
    let evidence = if matches!(route, Route::Direct) {
        Some(dns::inspect(policy, None).await)
    } else {
        None
    };
    let result = paths::preselect(core, policy, &route, evidence.as_ref(), deadline).await;
    if !stopped(core)
        && Policy::read(core, &policy.target, true)
            .is_ok_and(|p| Scope::new(&p) == Scope::new(policy))
    {
        store(core, policy, &route, result);
    }
}
fn store(core: &Core, policy: &Policy, route: &Route, result: Selection) {
    let inner = &core.network.0;
    let mut state = inner.state.lock();
    if state.scope.as_ref() != Some(&Scope::new(policy)) {
        return;
    }
    let lane = route.lane();
    let slot = &mut state.paths[lane as usize];
    slot.reset("changed");
    slot.view = result.view;
    slot.refresh = Some(Instant::now() + Duration::from_secs(30));
    let Some((pool, expires)) = result.ready else {
        return;
    };
    if expires <= Instant::now() {
        slot.reset("changed");
        return;
    }
    let pool = inner.cache(core, pool, route.key(&policy.target), lane, true);
    let id = pool.id;
    slot.ready = Some(pool);
    slot.expires = Some(expires);
    slot.refresh = Some(
        expires
            - Duration::from_secs(15).min(expires.saturating_duration_since(Instant::now()) / 5),
    );
    if result.hops.is_empty() {
        return;
    }
    slot.hops = inner.cancel.child_token();
    let cancel = slot.hops.clone();
    let weak = Arc::downgrade(inner);
    let route = route.clone();
    let target = policy.target.clone();
    let shutdown = core.shutdown.clone();
    inner.tasks.spawn(async move {
        let update=|item:Option<(usize,Option<u8>,Option<u8>)>|{
            let Some(inner)=weak.upgrade()else{return;};
            let mut state=inner.state.lock();
            let path=&mut state.paths[lane as usize];
            if path.ready.as_ref().is_none_or(|entry|entry.id!=id){return;}
            if let Some(view)=&mut path.view{
                if let Some((idx,exact,upper))=item{
                    if let Some(entry)=view.endpoints.iter_mut().find(|e|e.id==idx){entry.hops=exact;entry.upper_bound=upper;}
                }else{view.measuring_hops=false;}
            }
        };
        let probe=async{
            let jobs=stream::iter(result.hops).map(|(idx,ep)| {
                let route=&route;let target=&target;
                async move{let (h,b)=paths::hops(route,ep,target).await;(idx,h,b)}
            }).buffer_unordered(2);
            tokio::pin!(jobs);
            while let Some(item)=jobs.next().await{update(Some(item));}
        };
        tokio::select!{_=cancel.cancelled()=>{},_=shutdown.cancelled()=>{},_=tokio::time::sleep_until(expires.into())=>{},_=probe=>{}}
        update(None);
    });
}

async fn perform(core: &Core, policy: &Policy) -> (EvidenceResult, EvidenceResult, dns::Evidence) {
    let deadline = Instant::now() + Duration::from_secs(10);
    let check_direct = async {
        let route = direct(core, policy);
        let physical = match &route {
            Some(Route::Physical(bridge)) => Some(bridge),
            _ => None,
        };
        let evidence = dns::inspect(policy, physical).await;
        let label = policy.bypass.label();
        let out = if !policy.direct_allowed() {
            (
                Outcome::skipped(label, "遵守强制代理策略，未尝试直连。", false),
                None,
            )
        } else if let Some(route) = route {
            let (probe, selection) =
                diagnostic::check_path(core, policy, &route, Some(&evidence), deadline).await;
            (probe, Some((route, selection)))
        } else {
            (
                Outcome::skipped(label, "所选物理网卡不可用，未尝试其他直连方式。", true),
                None,
            )
        };
        (out, evidence)
    };
    let check_proxy = async {
        if policy.approved()
            && let Some(proxy) = &policy.exit.proxy
        {
            let route = Route::Proxy(proxy.clone());
            let (probe, selection) =
                diagnostic::check_path(core, policy, &route, None, deadline).await;
            (probe, Some((route, selection)))
        } else {
            (
                Outcome::skipped(
                    policy.exit.label.as_deref().unwrap_or("已有代理"),
                    policy.exit.unavailable,
                    policy.exit.proxy.is_some(),
                ),
                None,
            )
        }
    };
    let ((direct, ev), proxy) = tokio::join!(check_direct, check_proxy);
    (direct, proxy, ev)
}
type EvidenceResult = (Outcome, Option<(Route, Selection)>);
async fn run_locked(core: &Core) -> Result<Value> {
    let inner = &core.network.0;
    if stopped(core) {
        return Err(unavailable());
    }
    let target = policy::target(core)?;
    let policy = Policy::read(core, &target, true)?;
    {
        let mut state = inner.state.lock();
        state.sync(Scope::new(&policy));
        state.check = Check {
            started: Some(now()),
            ..Default::default()
        };
        for (lane, route) in [
            (
                Lane::Direct,
                if policy.bypass.physical() {
                    "physical"
                } else {
                    "system"
                },
            ),
            (Lane::Proxy, "proxy"),
        ] {
            let path = &mut state.paths[lane as usize];
            if policy.can_preselect(lane) {
                path.view = Some(View::new(route, "checking", None));
            } else if policy.preselection_enabled() && lane == Lane::Direct {
                path.view = Some(View::skipped(route, "policy"));
            } else {
                path.view = None;
            }
        }
    }
    // HTTP 调用方取消复测时也结束 running 状态；下次复测可以重新进入。
    struct Finish<'a>(&'a Inner);
    impl Drop for Finish<'_> {
        fn drop(&mut self) {
            let mut state = self.0.state.lock();
            if state.check.running() {
                state.check.finished = Some(now());
                state.check.interrupted = true;
                for path in &mut state.paths {
                    if path.view.as_ref().is_some_and(|v| v.state == "checking") {
                        path.reset("failure");
                    }
                }
            }
        }
    }
    let _finish = Finish(inner);
    let task = async {
        inner.bridge.sync(core, &policy.bypass, false).await;
        perform(core, &policy).await
    };
    let result = tokio::select! {
        _=inner.cancel.cancelled()=>None,
        _=core.shutdown.cancelled()=>None,
        res=timeout(Duration::from_millis(12500),task)=>res.ok(),
    };
    let current = if stopped(core) {
        None
    } else {
        Policy::read(core, &target, true).ok()
    };
    if let Some(((d, ds), (p, ps), dns)) = result
        && current
            .as_ref()
            .is_some_and(|p| Scope::new(p) == Scope::new(&policy))
    {
        for (lane, data) in [(Lane::Direct, ds), (Lane::Proxy, ps)] {
            if let Some((route, selection)) = data {
                store(core, &policy, &route, selection);
            } else {
                let mut state = inner.state.lock();
                let path = &mut state.paths[lane as usize];
                if let Some(view) = &mut path.view
                    && view.state == "checking"
                {
                    *view = View::skipped(view.route, "policy");
                }
            }
        }
        let mut state = inner.state.lock();
        state.history.record(&policy, d.score(), p.score());
        state.check.direct = Some(d);
        state.check.proxy = Some(p);
        state.check.dns = Some(dns);
    } else {
        let mut state = inner.state.lock();
        state.check.interrupted = !stopped(core);
        for path in &mut state.paths {
            if path.view.as_ref().is_some_and(|v| v.state == "checking") {
                path.reset("failure");
            }
        }
    }
    let mut state = inner.state.lock();
    let current = current.as_ref().unwrap_or(&policy);
    state.sync(Scope::new(current));
    state.check.finished = Some(now());
    Ok(state.json(current))
}
async fn run(core: &Core, startup: bool, change: Option<Config>) -> Result<Value> {
    let inner = &core.network.0;
    let wait = {
        let state = inner.state.lock();
        state.check.running()
    };
    let _guard = inner.gate.lock().await;
    if stopped(core) {
        return Err(unavailable());
    }
    if let Some(change) = change {
        let p = Policy::read(core, &policy::target(core)?, true)?;
        let config = change.checked(&p.config, &p.exit)?;
        core.db.set("networkRouting", &json!(config))?;
        inner.state.lock().invalidate();
    } else if (startup || wait) && inner.state.lock().check.finished.is_some() {
        return inner.snapshot(core);
    }
    run_locked(core).await
}
/// 由内核的后台任务持有；同一实例只执行一次首次诊断。
pub async fn startup(core: &Core) {
    let _ = run(core, true, None).await;
}
pub async fn close(core: &Core) {
    let inner = &core.network.0;
    inner.cancel.cancel();
    let _guard = inner.gate.lock().await;
    inner.state.lock().invalidate();
    inner.bridge.closed();
    inner.tasks.close();
    let _ = timeout(Duration::from_secs(2), inner.tasks.wait()).await;
}

fn fields(params: &Value, allowed: &[&str]) -> Result<()> {
    if params
        .as_object()
        .is_none_or(|o| o.keys().any(|k| !allowed.contains(&k.as_str())))
    {
        return Err(Error::bad("网络请求必须是对象且不能包含未知字段。"));
    }
    Ok(())
}
fn probe_url(core: &Core, params: &Value, startup: bool) -> Result<Url> {
    fields(params, &["url"])?;
    let target = policy::target(core)?;
    let Some(raw) = params.get("url") else {
        return Ok(target);
    };
    let url = raw
        .as_str()
        .filter(|s| s.encode_utf16().count() <= if startup { 2048 } else { 4096 })
        .and_then(web_url)
        .ok_or_else(|| Error::bad("测试地址必须是无用户名和密码的 HTTP 或 HTTPS 网址。"))?;
    if startup
        && (url.origin() != target.origin()
            || url.query().is_some()
            || url.fragment().is_some()
            || loopback(&url))
    {
        return Err(Error::bad(
            "仅可诊断当前服务地址，不能包含凭据、查询串或片段。",
        ));
    }
    Ok(url)
}
async fn probe(core: &Core, url: Url) -> Result<Value> {
    let cfg = Bypass::from_db(core)?;
    let local_port = core.db.get("proxySettings")?["port"]
        .as_u64()
        .unwrap_or(15722);
    if loopback(&url)
        && url
            .port_or_known_default()
            .is_some_and(|port| matches!(port, 15720 | 15722) || port as u64 == local_port)
    {
        return Err(Error::bad("不能对本程序监听端口发起直连探测。"));
    }
    let start = Instant::now();
    // 仅在本次页面回执中标明实际目标来源，不保存路径、查询串或地址中的凭据。
    let mut result = json!({"testedAt":now(),"targetOrigin":url.origin().ascii_serialization(),"mode":cfg.mode,"bypassUsed":false,"route":null,
        "ok":false,"statusCode":null,"error":null,"latencyMs":0});
    let work = async {
        let Ok(dispatch) = prepare(core, &url).await else {
            return Err("指定出口不可用，未尝试其他出口。");
        };
        let Some(lease) = dispatch.checkout(core).await else {
            return Err("指定出口不可用，未尝试其他出口。");
        };
        result["bypassUsed"] = json!(dispatch.bypass);
        if dispatch.bypass {
            result["mode"] = json!(if dispatch.route.is_some() {
                BypassMode::PhysicalNic
            } else {
                BypassMode::SkipProxy
            });
            result["route"] = json!(dispatch.route);
        }
        let res = lease.client.get(url).send().await.map_err(|e| {
            if e.is_timeout() {
                "连接检测超时。"
            } else {
                "连接检测失败。"
            }
        })?;
        let status = res.status().as_u16();
        result["statusCode"] = json!(status);
        result["ok"] = json!(status < 500);
        if status >= 500 {
            result["error"] = json!(format!("上游返回 HTTP {status}。"));
        }
        Ok::<(), &str>(())
    };
    let outcome = tokio::select! {
        _=core.shutdown.cancelled()=>Err("检测已取消。"),
        _=core.network.0.cancel.cancelled()=>Err("检测已取消。"),
        r=timeout(Duration::from_secs(10),work)=>r.unwrap_or(Err("检测超时。")),
    };
    if let Err(e) = outcome {
        result["error"] = json!(e);
    }
    result["latencyMs"] = json!(start.elapsed().as_millis() as u64);
    Ok(result)
}
pub async fn handle(core: &Core, method: &str, path: &str, params: Value) -> Result<Value> {
    let inner = &core.network.0;
    match (method, path) {
        ("GET", "/api/network/startup-check") => {
            fields(&params, &[])?;
            inner.snapshot(core)
        }
        ("POST", "/api/network/startup-check") => {
            probe_url(core, &params, true)?;
            run(core, false, None).await
        }
        ("PUT", "/api/network/routing") => run(core, false, Some(Config::parse(params)?)).await,
        ("GET", "/api/network/direct-bypass") => {
            fields(&params, &["refreshAdapters"])?;
            let refresh = match params.get("refreshAdapters") {
                None => true,
                Some(Value::Bool(b)) => *b,
                Some(Value::String(s)) if s == "true" || s == "false" => s == "true",
                _ => return Err(Error::bad("刷新网卡参数必须是布尔值。")),
            };
            let cfg = Bypass::from_db(core)?;
            if refresh {
                inner.bridge.inspect(core, &cfg).await;
            }
            Ok(inner.bridge.snapshot(&cfg))
        }
        ("PUT", "/api/network/direct-bypass") => {
            let _guard = inner.gate.lock().await;
            if stopped(core) {
                return Err(unavailable());
            }
            let cfg = Bypass::from_db(core)?.patch(params)?;
            core.db.set("directBypass", &json!(cfg))?;
            inner.state.lock().invalidate();
            inner.bridge.sync(core, &cfg, true).await;
            let state = inner.bridge.snapshot(&cfg);
            if inner.state.lock().check.finished.is_some() && state["error"].is_null() {
                schedule(core, Job::Refresh(Lane::Direct));
            }
            Ok(state)
        }
        ("POST", "/api/network/direct-bypass/probe") => {
            probe(core, probe_url(core, &params, false)?).await
        }
        _ => Err(Error::missing("未找到此网络接口。")),
    }
}
