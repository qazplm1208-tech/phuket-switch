//! 按上游和既有出口收紧 HTTP/1.1 空闲期限，不改变发送、读超时或重试。
#[path = "idle_feedback.rs"]
mod feedback;
pub(super) use feedback::lifetime::Watch;
pub(crate) use feedback::{PoolUse, lifetime::Approval};
use parking_lot::Mutex;
use reqwest::Client;
use std::{
    sync::Arc,
    time::{Duration, Instant},
};
use tokio::sync::OnceCell;

pub(super) const DEFAULT: Duration = Duration::from_secs(90);
const BURST: Duration = Duration::from_millis(32);

fn closing(headers: &http::HeaderMap) -> bool {
    headers.get_all("connection").iter().any(|v| {
        v.to_str().is_ok_and(|v| {
            v.split(',')
                .any(|name| name.trim().eq_ignore_ascii_case("close"))
        })
    })
}

fn peer_limit(headers: &http::HeaderMap) -> Option<Duration> {
    if !headers.contains_key("keep-alive") || closing(headers) {
        return None;
    }
    headers
        .get_all("keep-alive")
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|s| s.split(','))
        .filter_map(|s| {
            let (key, value) = s.split_once('=')?;
            let value = value.trim();
            if !key.trim().eq_ignore_ascii_case("timeout")
                || !value.bytes().all(|b| b.is_ascii_digit())
            {
                return None;
            }
            let seconds = value.parse::<u64>().ok()?;
            if seconds == 0 {
                // 秒级声明可能是向下取整的亚秒窗口。只保留连续突发内的复用。
                return Some(BURST);
            }
            let ttl = Duration::from_secs(seconds);
            // 给对端回收留出四分之一的余量，最多一秒；不延长现有空闲上限。
            Some((ttl - (ttl / 4).min(Duration::from_secs(1))).min(DEFAULT))
        })
        .min()
}

struct Advice {
    target: Duration,
    last: Instant,
    longer: Option<(Duration, u8)>,
    feedback: feedback::State,
}
impl Advice {
    fn observe(&mut self, limit: Duration, now: Instant) {
        self.last = now;
        if limit <= self.target {
            self.target = limit;
            self.longer = None;
            return;
        }
        // 缩短可立即采信；连续三次相同的更长声明才放宽，避免交替响应反复建池。
        let count = self
            .longer
            .filter(|(previous, _)| *previous == limit)
            .map_or(1, |(_, n)| n + 1);
        if count >= 3 {
            self.target = limit;
            self.longer = None;
        } else {
            self.longer = Some((limit, count));
        }
    }
}

struct Generation {
    applied: Duration,
    created: Instant,
    advice: Mutex<Advice>,
    client: OnceCell<Client>,
}
impl Generation {
    fn new(applied: Duration, now: Instant, seed: Option<Client>) -> Self {
        Self {
            applied,
            created: now,
            advice: Mutex::new(Advice {
                target: applied,
                last: now,
                longer: None,
                feedback: feedback::State::default(),
            }),
            client: OnceCell::new_with(seed),
        }
    }
    fn next(&self, now: Instant) -> Duration {
        let hint = self.advice.lock();
        if now.saturating_duration_since(hint.last) >= DEFAULT {
            return hint.feedback.constrain(now, DEFAULT);
        }
        let age = now.saturating_duration_since(self.created);
        // 池本身尚年轻时，所有连接都在期限内，不为刚预热的连接多做一次握手。
        let normal = if (hint.target < self.applied && age >= hint.target)
            || (hint.target > self.applied && age >= Duration::from_secs(2))
        {
            hint.target
        } else {
            self.applied
        };
        hint.feedback.constrain(now, normal)
    }
}

pub(crate) struct Lease {
    pub(crate) client: Client,
    generation: Option<Arc<Generation>>,
    pub(crate) feedback: Option<PoolUse>,
}
impl Lease {
    // 原始客户端交出去后可能跨请求存活，不能再用这代的租约计数证明空闲。
    pub(super) fn into_client(self) -> Client {
        if self.feedback.as_ref().is_some_and(PoolUse::observed)
            && let Some(generation) = &self.generation
        {
            generation.advice.lock().feedback.escaped();
        }
        self.client
    }

    pub(super) fn fixed(client: Client) -> Self {
        Self {
            client,
            generation: None,
            feedback: None,
        }
    }
    pub(crate) fn observe(&self, response: &reqwest::Response) {
        if let Some(generation) = &self.generation
            && response.version() == http::Version::HTTP_11
            && let Some(limit) = peer_limit(response.headers())
        {
            // 迟到的响应只影响发起请求时的那代，既不触碰新池，也不等全局选路锁。
            generation.advice.lock().observe(limit, Instant::now());
        }
    }
}

struct Shared {
    watched: bool,
    factory: Box<dyn Fn(Duration) -> Option<Client> + Send + Sync>,
    active: Mutex<Arc<Generation>>,
}
#[derive(Clone)]
pub(super) struct Clients(Arc<Shared>);
impl Clients {
    pub(super) fn new(
        factory: impl Fn(Duration) -> Option<Client> + Send + Sync + 'static,
        preheat: bool,
    ) -> Option<Self> {
        let seed = if preheat {
            Some(factory(DEFAULT)?)
        } else {
            None
        };
        Some(Self(Arc::new(Shared {
            watched: false,
            factory: Box::new(factory),
            active: Mutex::new(Arc::new(Generation::new(DEFAULT, Instant::now(), seed))),
        })))
    }
    #[cfg(test)]
    fn select(&self, now: Instant) -> Arc<Generation> {
        self.select_with(now, |generation| generation)
    }

    fn select_with<T>(&self, now: Instant, use_now: impl FnOnce(Arc<Generation>) -> T) -> T {
        let mut active = self.0.active.lock();
        let limit = active.next(now);
        if limit != active.applied {
            let mut next = Generation::new(limit, now, None);
            {
                // 临时上限不能替代服务本身的有效声明，也不能因重复收到偏长声明就被冲掉。
                let current = active.advice.lock();
                let hint = next.advice.get_mut();
                // 外借、单次样本与成功回执仅属旧代；新代只继承池的登记资格。
                if self.0.watched {
                    hint.feedback.watch();
                }
                if current.feedback.carry(now, &mut hint.feedback) {
                    hint.target = current.target;
                    hint.last = current.last;
                }
            }
            *active = Arc::new(next);
        }
        use_now(active.clone())
    }
    pub(super) async fn checkout(&self) -> Option<Lease> {
        // 只在已登记的单目标池中，选代与标记在途之间不能插入连接回收通知。
        let (generation, reserved) = self.select_with(Instant::now(), |generation| {
            let reserved = self.0.watched.then(|| PoolUse::begin(generation.clone()));
            (generation, reserved)
        });
        let applied = generation.applied;
        // reqwest 构建后不能修改空闲期限。每代只构建一次，构建期间不持有任何选路锁。
        // 由底层在取用时逐连接检查空闲年龄，即使定时清理任务被延后也会排除过期连接。
        let client = generation
            .client
            .get_or_try_init(|| async {
                let shared = self.0.clone();
                tokio::task::spawn_blocking(move || (shared.factory)(applied))
                    .await
                    .ok()
                    .flatten()
                    .ok_or(())
            })
            .await
            .ok()?
            .clone();
        Some(Lease {
            client,
            feedback: Some(reserved.unwrap_or_else(|| PoolUse::begin(generation.clone()))),
            generation: Some(generation),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn sample(value: &str) -> reqwest::Response {
        http::Response::builder()
            .header("keep-alive", value)
            .body("")
            .unwrap()
            .into()
    }
    #[test]
    fn only_valid_peer_timeouts_shorten_the_idle_lifetime() {
        for (raw, millis) in [
            ("timeout=0", Some(32)),
            ("Timeout = 1", Some(750)),
            ("max=100, TIMEOUT=5", Some(4_000)),
            ("timeout=2,timeout=1", Some(750)),
            ("timeout=18446744073709551615", Some(90_000)),
            ("max=0", None),
            ("timeout=", None),
            ("timeout=-1", None),
            ("timeout=1.5", None),
            ("timeout=0x10", None),
            ("not_timeout=1", None),
        ] {
            assert_eq!(
                peer_limit(sample(raw).headers()),
                millis.map(Duration::from_millis)
            );
        }
        let mut close = sample("timeout=0");
        close
            .headers_mut()
            .insert(http::header::CONNECTION, "upgrade, Close".parse().unwrap());
        assert_eq!(peer_limit(close.headers()), None);
        assert_eq!(peer_limit(&http::HeaderMap::new()), None);
    }

    #[tokio::test]
    async fn only_the_current_generation_learns_and_repeated_corrections_expire() {
        let pools = Clients::new(
            |ttl| {
                crate::network::transport::builder()
                    .pool_idle_timeout(ttl)
                    .build()
                    .ok()
            },
            true,
        )
        .unwrap();
        let first = pools.checkout().await.unwrap();
        let active = first.generation.as_ref().unwrap();
        let h2: reqwest::Response = http::Response::builder()
            .version(http::Version::HTTP_2)
            .header("keep-alive", "timeout=0")
            .body("")
            .unwrap()
            .into();
        first.observe(&h2);
        assert_eq!(
            active.next(active.created + Duration::from_secs(2)),
            DEFAULT
        );
        first.observe(&sample("timeout=0"));
        // 初代的暖连接仍在短窗口内时，可原样用于第一次业务请求。
        assert_eq!(
            active.next(active.created + Duration::from_millis(1)),
            DEFAULT
        );
        let changed = active.created + Duration::from_millis(100);
        let short = pools.select(changed);
        assert_eq!(short.applied, BURST);
        first.observe(&sample("timeout=9"));
        assert_eq!(short.next(changed + Duration::from_secs(3)), BURST);
        let mut advice = short.advice.lock();
        for _ in 0..2 {
            advice.observe(Duration::from_secs(4), changed);
        }
        drop(advice);
        assert_eq!(short.next(changed + Duration::from_secs(3)), BURST);
        short.advice.lock().observe(Duration::from_secs(4), changed);
        assert_eq!(short.next(changed + Duration::from_secs(1)), BURST);
        let longer = pools.select(changed + Duration::from_secs(3));
        assert_eq!(longer.applied, Duration::from_secs(4));
        first.observe(&sample("timeout=0"));
        assert_eq!(
            longer.next(longer.created + Duration::from_secs(2)),
            Duration::from_secs(4)
        );
        assert_eq!(longer.next(longer.created + DEFAULT), DEFAULT);
    }

    #[tokio::test]
    async fn concurrent_checkouts_build_once_per_generation_without_holding_the_selector() {
        let calls = Arc::new(AtomicUsize::new(0));
        let sender = calls.clone();
        let (begun, ready) = tokio::sync::oneshot::channel();
        let begun = Mutex::new(Some(begun));
        let (release, gate) = std::sync::mpsc::channel();
        let gate = Mutex::new(gate);
        let clients = Clients::new(
            move |ttl| {
                if sender.fetch_add(1, Ordering::Relaxed) == 0 {
                    begun.lock().take().unwrap().send(()).ok()?;
                    gate.lock().recv_timeout(Duration::from_secs(3)).ok()?;
                }
                crate::network::transport::builder()
                    .pool_idle_timeout(ttl)
                    .build()
                    .ok()
            },
            false,
        )
        .unwrap();
        let worker = clients.clone();
        let wait = tokio::spawn(async move {
            let (a, b, c) = tokio::join!(worker.checkout(), worker.checkout(), worker.checkout());
            (a.unwrap(), b.unwrap(), c.unwrap())
        });
        ready.await.unwrap();
        assert!(clients.0.active.try_lock().is_some());
        release.send(()).unwrap();
        let (a, b, c) = wait.await.unwrap();
        assert_eq!(calls.load(Ordering::Relaxed), 1);
        assert!(Arc::ptr_eq(
            a.generation.as_ref().unwrap(),
            b.generation.as_ref().unwrap()
        ));
        c.observe(&sample("timeout=0"));
        clients.select(Instant::now() + Duration::from_secs(1));
        let (a, b) = tokio::join!(clients.checkout(), clients.checkout());
        assert!(a.is_some() && b.is_some());
        assert_eq!(calls.load(Ordering::Relaxed), 2);
    }
}
