//! 使用现有池和模拟单调时刻验证证据隔离，仅绑定隔离回环随机端口，不向外发送请求。
use super::*;

use super::super::super::DEFAULT;
fn verified(g: &Arc<Generation>) -> bool {
    let hint = g.advice.lock();
    hint.feedback
        .lifetime
        .as_ref()
        .is_some_and(|v| v.verified.is_some())
}

fn sample_link(v: u16) -> Link {
    let ip = std::net::Ipv4Addr::LOCALHOST;
    ((ip, 20000 + v).into(), (ip, 40000).into())
}
fn model() -> (Clients, Watch) {
    let mut c = Clients::new(
        |_| reqwest::Client::builder().no_proxy().build().ok(),
        false,
    )
    .unwrap();
    let observer = Watch::default();
    observer.bind(&mut c);
    (c, observer)
}
fn complete(g: &Arc<Generation>, v: u16) -> Approval {
    let mut a = PoolUse::begin(g.clone());
    a.end = Outcome::Complete(sample_link(v));
    a.approval().unwrap()
}
fn accept(state: &mut State, opened: Instant, id: u16, span: u64) {
    let link = sample_link(id);
    let end = opened + Duration::from_millis(10);
    state.last = Some((link, end));
    state.lifetime.as_mut().unwrap().verified = Some(end + Duration::from_millis(1));
    let peer = end + Duration::from_millis(span);
    state.retired(
        link,
        opened,
        peer,
        peer + Duration::from_millis(1),
        peer + Duration::from_millis(2),
        DEFAULT,
    );
}
#[test]
fn 迟到成功和原始客户端外借都不能确认新租约() {
    let (c, _) = model();
    let g = c.select(Instant::now());
    let old = complete(&g, 0);
    let last = complete(&g, 0);
    old.success();
    assert!(!verified(&g));
    last.success();
    assert!(verified(&g));
    let stale = complete(&g, 0);
    g.advice.lock().feedback.escaped();
    stale.success();
    assert!(g.advice.lock().feedback.lifetime.as_ref().unwrap().detached);
}
#[tokio::test]
async fn 裸客户端确实撤销该代资格() {
    let (c, _) = model();
    let g = c.select(Instant::now());
    let raw = c.checkout().await.unwrap().into_client();
    assert!(g.advice.lock().feedback.lifetime.as_ref().unwrap().detached);
    drop(raw);
    assert!(g.advice.lock().feedback.lifetime.as_ref().unwrap().detached);
    let now = Instant::now();
    g.advice.lock().observe(BURST, now);
    let next = c.select(now + Duration::from_secs(1));
    assert!(!Arc::ptr_eq(&next, &g));
    let advice = next.advice.lock();
    let slot = advice.feedback.lifetime.as_ref().unwrap();
    assert!(slot.first.is_none() && slot.verified.is_none());
}
#[test]
fn 不同连接未确认时序反转旧代和在途均跳过() {
    let (c, w) = model();
    let g = c.select(Instant::now());
    let open = Instant::now();
    let proof = complete(&g, 0);
    let peer = open + Duration::from_millis(120);
    let next = peer + Duration::from_millis(1);
    {
        let mut hint = g.advice.lock();
        let st = &mut hint.feedback;
        st.retired(sample_link(0), open, peer, next, next, DEFAULT);
        assert!(st.lifetime.as_ref().unwrap().first.is_none());
    }
    proof.success();
    {
        let mut hint = g.advice.lock();
        let st = &mut hint.feedback;
        st.retired(sample_link(1), open, peer, next, next, DEFAULT);
        assert!(st.lifetime.as_ref().unwrap().first.is_none());
        let slot = st.lifetime.as_mut().unwrap();
        slot.verified = Some(open + Duration::from_millis(12));
        st.retired(sample_link(0), open, peer, peer, next, DEFAULT);
        assert!(st.lifetime.as_ref().unwrap().first.is_none());
    }
    let x = PoolUse::begin(g.clone());
    let y = complete(&g, 0);
    y.success();
    assert!(!verified(&g));
    drop(x);
    let stamp = || Witness {
        generation: Arc::downgrade(&g),
        link: sample_link(0),
        opened: open,
    };
    {
        let _hold = c.0.active.lock();
        w.retired(stamp(), peer, next);
    }
    {
        let _hold = g.advice.lock();
        w.retired(stamp(), peer, next);
    }
    g.advice.lock().observe(BURST, open);
    let after = c.select(open + Duration::from_secs(1));
    assert!(!Arc::ptr_eq(&g, &after));
    w.retired(stamp(), peer, next);
    assert!(
        after
            .advice
            .lock()
            .feedback
            .lifetime
            .as_ref()
            .unwrap()
            .first
            .is_none()
    );
}
#[test]
fn 超时替换和非重叠样本不与失败混算() {
    let (c, _) = model();
    let (other, _) = model();
    let now = Instant::now();
    let g = c.select(now);
    let other_first = other.select(now);
    let t = now + WINDOW + Duration::from_secs(8);
    {
        let mut hint = g.advice.lock();
        let st = &mut hint.feedback;
        st.strike(now, Duration::from_millis(100));
        accept(st, now, 0, 100);
        assert!(st.ceiling.is_none() && st.lifetime.as_ref().unwrap().ceiling.is_none());
        accept(st, now + Duration::from_millis(40), 1, 100);
        assert!(st.ceiling.is_none() && st.lifetime.as_ref().unwrap().ceiling.is_none());
        accept(st, now + Duration::from_secs(1), 2, 340);
        assert!(st.ceiling.is_none() && st.lifetime.as_ref().unwrap().ceiling.is_none());
        accept(st, t, 3, 350);
        assert!(st.ceiling.is_none() && st.lifetime.as_ref().unwrap().ceiling.is_none());
        accept(st, t + Duration::from_secs(1), 4, 330);
        assert_eq!(
            st.constrain(t + Duration::from_secs(2), DEFAULT),
            Duration::from_micros(247500)
        );
    }
    let protected = c.select(t + Duration::from_secs(2));
    assert!(!Arc::ptr_eq(&protected, &g));
    assert_eq!(protected.applied, Duration::from_micros(247500));
    assert!(Arc::ptr_eq(
        &other.select(t + Duration::from_secs(2)),
        &other_first
    ));
    assert!(
        protected
            .advice
            .lock()
            .feedback
            .lifetime
            .as_ref()
            .unwrap()
            .first
            .is_none()
    );
    assert_eq!(
        c.select(t + WINDOW + Duration::from_secs(3)).applied,
        DEFAULT
    );
}
#[test]
fn 更短明示有效且记忆不因重复信号续期() {
    let (c, _) = model();
    let now = Instant::now();
    let g = c.select(now);
    {
        let mut hint = g.advice.lock();
        let st = &mut hint.feedback;
        accept(st, now, 0, 100);
        accept(st, now + Duration::from_secs(1), 1, 105);
        assert!(st.ceiling.is_none() && st.lifetime.as_ref().unwrap().ceiling.is_some());
    }
    let g = c.select(now + Duration::from_secs(2));
    let until = g
        .advice
        .lock()
        .feedback
        .lifetime
        .as_ref()
        .unwrap()
        .ceiling
        .unwrap()
        .until;
    {
        let mut h = g.advice.lock();
        accept(&mut h.feedback, now + Duration::from_secs(10), 2, 90);
        assert_eq!(
            h.feedback.lifetime.as_ref().unwrap().ceiling.unwrap().until,
            until
        );
        h.observe(BURST, now + Duration::from_secs(10));
    }
    assert_eq!(c.select(now + Duration::from_secs(11)).applied, BURST);
    assert_eq!(c.select(until + Duration::from_millis(10)).applied, BURST);
}

#[test]
fn 未获业务确认和未读尽均不产生空闲样本() {
    let (c, _) = model();
    let generation = c.select(Instant::now());
    let open = Instant::now();
    let mut lease = PoolUse::begin(generation.clone());
    lease.end = Outcome::Body(sample_link(1));
    assert!(lease.approval().is_none());
    drop(lease);
    for v in 1..=3 {
        drop(complete(&generation, v));
        let close = open + Duration::from_secs(1);
        let end = close + Duration::from_millis(1);
        let mut advice = generation.advice.lock();
        let st = &mut advice.feedback;
        st.retired(sample_link(v), open, close, end, end, DEFAULT);
        assert!(
            st.lifetime.as_ref().unwrap().first.is_none()
                && st.lifetime.as_ref().unwrap().ceiling.is_none()
                && st.ceiling.is_none()
        );
    }
}

#[test]
fn 弱回执不延长池或旧代的生命期() {
    let (c, w) = model();
    let generation = c.select(Instant::now());
    let stamp = Witness {
        generation: Arc::downgrade(&generation),
        link: sample_link(1),
        opened: Instant::now(),
    };
    let proof = complete(&generation, 1);
    drop(generation);
    drop(c);
    assert!(stamp.generation.upgrade().is_none() && w.0.get().unwrap().upgrade().is_none());
    proof.success();
    w.retired(stamp, Instant::now(), Instant::now());
}

#[tokio::test]
async fn 只有非探测的明文默认解析代理池可登记且能关闭() {
    use crate::network::{Pool, Route, dns::Endpoint};
    use std::net::{Ipv4Addr, TcpListener};
    use url::Url;
    let base = tempfile::tempdir().unwrap();
    let core = crate::Core::isolated(base.path()).unwrap();
    let origin = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let hop = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let url = |scheme: &str| {
        Url::parse(&format!(
            "{scheme}://0.0.0.0:{}/v1",
            origin.local_addr().unwrap().port()
        ))
        .unwrap()
    };
    let via = |scheme: &str| {
        Route::Proxy(Url::parse(&format!("{scheme}://{}", hop.local_addr().unwrap())).unwrap())
    };
    let direct = Route::Direct;
    let plain = via("http");
    let tls = via("https");
    let fixed = Endpoint::Ip(Ipv4Addr::LOCALHOST.into());
    let auto = Endpoint::Default;
    for (scheme, route, endpoint, probe, expected) in [
        ("http", &plain, &auto, false, true),
        ("http", &plain, &auto, true, false),
        ("http", &plain, &fixed, false, false),
        ("http", &tls, &auto, false, false),
        ("https", &plain, &auto, false, false),
        ("http", &direct, &auto, false, false),
    ] {
        let pool = Pool::build(&core, &url(scheme), route, endpoint, probe).unwrap();
        assert_eq!(pool.clients.0.watched, expected);
        let lease = pool.clients.checkout().await.unwrap();
        assert_eq!(lease.feedback.as_ref().unwrap().observed(), expected);
    }
    tokio::time::timeout(Duration::from_secs(5), core.close())
        .await
        .expect("单目标桥未随内核正常关停");
}

#[test]
fn 被动保护期间真实中止仍能独立收紧并分别到期() {
    let (c, _) = model();
    let now = Instant::now();
    let g = c.select(now);
    {
        let mut hint = g.advice.lock();
        accept(&mut hint.feedback, now, 0, 100);
        accept(&mut hint.feedback, now + Duration::from_secs(1), 1, 100);
    }
    let first = c.select(now + Duration::from_secs(2));
    assert_eq!(first.applied, Duration::from_millis(75));
    let passive_end;
    let failure_end;
    {
        let mut hint = first.advice.lock();
        let st = &mut hint.feedback;
        passive_end = st.lifetime.as_ref().unwrap().ceiling.unwrap().until;
        for n in [3, 4] {
            let link = sample_link(n);
            let ended = now + Duration::from_secs(u64::from(n));
            let sent = ended + Duration::from_millis(50);
            st.enter();
            st.leave(Outcome::Complete(link), ended);
            st.enter();
            st.leave(
                Outcome::Aborted(link, sent),
                sent + Duration::from_millis(1),
            );
            assert_eq!(st.ceiling.is_some(), n == 4);
        }
        failure_end = st.ceiling.unwrap().until;
        assert!(failure_end > passive_end);
        assert_eq!(
            st.lifetime.as_ref().unwrap().ceiling.unwrap().until,
            passive_end
        );
    }
    let next = c.select(now + Duration::from_secs(5));
    assert_eq!(next.applied, Duration::from_micros(37500));
    {
        let mut h = next.advice.lock();
        let st = &mut h.feedback;
        st.escaped();
        assert!(st.lifetime_cap(now + Duration::from_secs(6)).is_some());
        assert!(st.lifetime_cap(passive_end).is_none());
        assert_eq!(
            st.constrain(passive_end, DEFAULT),
            Duration::from_micros(37500)
        );
    }
    assert_eq!(c.select(failure_end).applied, DEFAULT);
}

#[test]
fn 已有中止上限不被空闲观察改写或续期() {
    let (c, _) = model();
    let now = Instant::now();
    let g = c.select(now);
    let mut hint = g.advice.lock();
    let st = &mut hint.feedback;
    st.strike(now, Duration::from_millis(200));
    st.strike(now + Duration::from_secs(1), Duration::from_millis(200));
    let until = st.ceiling.unwrap().until;
    accept(st, now + Duration::from_secs(2), 1, 60);
    accept(st, now + Duration::from_secs(3), 2, 60);
    assert_eq!(st.ceiling.unwrap().until, until);
    assert_eq!(st.ceiling.unwrap().ttl, Duration::from_millis(150));
    assert!(st.lifetime.as_ref().unwrap().ceiling.is_none());
}
