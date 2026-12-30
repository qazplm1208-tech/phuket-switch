//! 合成连接身份与单调时钟，测试不拨号，不按真实分钟等待。
use super::super::{Clients, DEFAULT};
use super::*;

fn socket(n: u16) -> Link {
    let ip = std::net::Ipv4Addr::LOCALHOST;
    ((ip, 10_000 + n).into(), (ip, 20_000).into())
}

fn one(state: &mut State, outcome: Outcome, now: Instant) {
    state.enter();
    state.leave(outcome, now);
}

fn miss(state: &mut State, n: u16, now: Instant, idle: Duration) {
    one(state, Outcome::Complete(socket(n)), now - idle);
    one(
        state,
        Outcome::Aborted(socket(n), now),
        now + Duration::from_millis(1),
    );
}

fn pools() -> Clients {
    // 测试只选择代次，不执行惰性工厂。
    Clients::new(|_| None, false).unwrap()
}

#[test]
fn a_hit_requires_the_same_fully_read_idle_link_without_overlap() {
    let mut state = State::default();
    let now = Instant::now();
    for n in 0..6 {
        let conn = socket(n);
        let t = now + Duration::from_secs(u64::from(n) + 1);
        let sent = t + Duration::from_millis(200);
        // 首次即失败、换了连接、读半截及迟到错误均不足。
        one(&mut state, Outcome::Aborted(conn, sent), sent);
        one(&mut state, Outcome::Complete(conn), t);
        one(&mut state, Outcome::Aborted(socket(n + 1), sent), sent);
        one(&mut state, Outcome::Body(conn), t);
        one(&mut state, Outcome::Aborted(conn, sent), sent);
        one(&mut state, Outcome::Complete(conn), t);
        one(
            &mut state,
            Outcome::Aborted(conn, sent),
            sent + Duration::from_millis(120),
        );
        assert!(state.series.is_none());
        // 即使最后一个请求在另一条流结束后才失败，期间有过重叠就不采信。
        one(&mut state, Outcome::Complete(conn), t);
        state.enter();
        state.enter();
        state.leave(Outcome::Complete(socket(n + 1)), sent);
        state.leave(Outcome::Aborted(conn, sent), sent);
        assert!(state.series.is_none() && state.last.is_none());
    }
    assert_eq!(state.active, 0);
    assert_eq!(state.constrain(now, DEFAULT), DEFAULT);
}

#[test]
fn partial_reads_cancellation_and_a_missing_socket_never_arm_the_next_request() {
    let generation = Arc::new(Generation::new(DEFAULT, Instant::now(), None));
    for read_body in [false, true] {
        let mut track = PoolUse::begin(generation.clone());
        track.end = Outcome::Reading(socket(1));
        if read_body {
            track.chunk(Some(&bytes::Bytes::from_static(b"part")));
        } else {
            track.chunk(None);
        }
        drop(track);
        assert!(generation.advice.lock().feedback.last.is_none());
    }
    let mut track = PoolUse::begin(generation.clone());
    track.end = Outcome::Reading(socket(1));
    track.chunk(Some(&bytes::Bytes::from_static(b"done")));
    track.chunk(None);
    drop(track);
    assert_eq!(generation.advice.lock().feedback.last.unwrap().0, socket(1));
    drop(PoolUse::begin(generation.clone()));
    assert!(generation.advice.lock().feedback.last.is_none());
}

#[test]
fn isolated_or_widely_spaced_failures_do_not_shorten_the_pool() {
    let mut state = State::default();
    let mut t = Instant::now() + Duration::from_secs(1);
    for (i, gap) in [180, 380, 65, 190, 80, 300].into_iter().enumerate() {
        t += Duration::from_secs(1);
        miss(&mut state, i as u16, t, Duration::from_millis(gap));
        assert_eq!(state.constrain(t, DEFAULT), DEFAULT);
    }
    for n in 0..=REQUIRED {
        t += WINDOW + Duration::from_secs(1);
        miss(&mut state, u16::from(n), t, Duration::from_millis(300));
        assert_eq!(state.constrain(t, DEFAULT), DEFAULT);
    }
}

#[test]
fn only_future_checkouts_change_and_long_declarations_do_not_override_or_extend_the_limit() {
    let a = pools();
    let b = pools();
    let mut now = Instant::now();
    let old = a.select(now);
    let unrelated = b.select(now);
    for i in 0..REQUIRED {
        now += Duration::from_secs(1);
        miss(
            &mut old.advice.lock().feedback,
            u16::from(i),
            now,
            Duration::from_millis(160 + i as u64),
        );
        assert_eq!(old.applied, DEFAULT);
        if i + 1 < REQUIRED {
            assert!(Arc::ptr_eq(&a.select(now + Duration::from_millis(2)), &old));
        }
    }
    let next = a.select(now + Duration::from_millis(2));
    assert_ne!(next.applied, DEFAULT);
    assert!(next.applied >= BURST && next.applied < Duration::from_millis(160));
    assert!(Arc::ptr_eq(&b.select(now), &unrelated));
    // 旧连接的迟到回执和偏长声明均不得取消保护；到期后恢复当前明示期限。
    old.advice.lock().observe(BURST, now);
    for i in [1, 2, 3, 4, 10, 20, 50, 59] {
        let t = now + Duration::from_secs(i);
        next.advice.lock().observe(Duration::from_secs(4), t);
        assert!(Arc::ptr_eq(&a.select(t), &next));
    }
    assert_eq!(
        a.select(now + WINDOW + Duration::from_secs(1)).applied,
        Duration::from_secs(4)
    );
    assert_eq!(b.select(now + WINDOW).applied, DEFAULT);
}

#[test]
fn shorter_explicit_hint_stays_authoritative_and_missing_advice_recovers() {
    for shorter in [false, true] {
        let pool = pools();
        let mut now = Instant::now();
        let g = pool.select(now);
        for i in 0..REQUIRED {
            now += Duration::from_secs(1);
            miss(
                &mut g.advice.lock().feedback,
                u16::from(i),
                now,
                Duration::from_millis(120),
            );
        }
        let current = pool.select(now + Duration::from_millis(5));
        assert!(current.applied < Duration::from_millis(120));
        if shorter {
            current
                .advice
                .lock()
                .observe(BURST, now + Duration::from_millis(20));
            assert_eq!(pool.select(now + Duration::from_secs(1)).applied, BURST);
        }
        let restored = pool.select(now + WINDOW + Duration::from_secs(1));
        assert_eq!(restored.applied, if shorter { BURST } else { DEFAULT });
    }
}

#[test]
fn bursts_and_requests_without_completion_are_not_evidence() {
    let mut state = State::default();
    let mut now = Instant::now() + Duration::from_secs(1);
    for i in 0..=REQUIRED {
        now += Duration::from_secs(1);
        miss(&mut state, u16::from(i), now, BURST);
        assert!(state.series.is_none());
        one(&mut state, Outcome::Aborted(socket(0), now), now);
        assert!(state.series.is_none());
    }
    assert_eq!(state.constrain(now, DEFAULT), DEFAULT);
}

fn beside(state: &mut State, conn: Link) {
    state.enter();
    assert!(matches!(state.start_kind(), Outcome::Solo));
    state.stream_started(conn);
    assert_eq!(state.streaming, Some(conn));
}

#[test]
fn 普通池只认首段之后读完的另一连接且仍需两次() {
    let now = Instant::now() + Duration::from_secs(1);
    let gap = Duration::from_millis(160);
    let mut state = State::default();
    beside(&mut state, socket(0));
    for n in 0..REQUIRED {
        let t = now + Duration::from_secs(n.into());
        miss(&mut state, u16::from(n) + 1, t, gap);
        assert_eq!(state.active, 1);
        assert!(state.last.is_none());
        assert_eq!(
            state.constrain(t, DEFAULT),
            if n + 1 == REQUIRED {
                gap * 3 / 4
            } else {
                DEFAULT
            }
        );
    }
    state.leave(Outcome::Body(socket(0)), now + Duration::from_secs(3));
    assert_eq!(state.active, 0);
    assert!(state.streaming.is_none() && state.last.is_none());
    assert_eq!(
        state.constrain(now + WINDOW + Duration::from_secs(3), DEFAULT),
        DEFAULT
    );
}

#[test]
fn 无首段或身份不明以及两流任一顺序退出均不采信() {
    let now = Instant::now();
    let sent = now + Duration::from_millis(100);
    for first in [
        Outcome::Complete(socket(0)),
        Outcome::Aborted(socket(0), sent),
        Outcome::Unknown,
        Outcome::Body(socket(1)),
        Outcome::Reading(socket(1)),
    ] {
        let mut state = State::default();
        beside(&mut state, socket(0));
        one(&mut state, Outcome::Complete(socket(1)), now);
        state.enter();
        assert!(matches!(state.start_kind(), Outcome::Beside));
        state.leave(first, sent);
        assert!(state.overlap && state.streaming.is_none() && state.last.is_none());
        state.stream_started(socket(1));
        state.leave(Outcome::Aborted(socket(1), sent), sent);
        assert!(state.streaming.is_none() && !state.overlap && state.series.is_none());
    }
    for (known, count) in [(false, 2), (true, 3), (true, 8)] {
        let mut state = State::default();
        state.enter();
        if known {
            state.stream_started(socket(0));
        }
        for _ in 1..count {
            state.enter();
        }
        for _ in 1..count {
            assert!(matches!(state.start_kind(), Outcome::Unknown));
            state.leave(Outcome::Complete(socket(1)), sent);
        }
        state.stream_started(socket(0));
        assert!(state.streaming.is_none());
        state.leave(Outcome::Complete(socket(0)), sent);
        assert!(state.last.is_none() && !state.overlap && state.active == 0);
    }
}

#[test]
fn 仅单一事件类型且首段登记不等待锁() {
    let response = |ct: &str| -> Response {
        http::Response::builder()
            .header(
                "content-type",
                http::HeaderValue::from_bytes(ct.as_bytes()).unwrap(),
            )
            .body("test")
            .unwrap()
            .into()
    };
    let mut res = response("Text/Event-Stream; charset=utf-8");
    assert!(one_type(&res, "text/event-stream"));
    assert!(!one_type(
        &response("text/event-streaming"),
        "text/event-stream"
    ));
    assert!(one_type(
        &response(" Application/JSON\t; charset=UTF-8"),
        "application/json"
    ));
    for value in [
        "text/event-stream; charset=utf-8, application/json",
        "text/event-stream, application/json",
        "text/event-stream; x=非标准",
    ] {
        assert!(!one_type(&response(value), "text/event-stream"));
    }
    res.headers_mut().append(
        http::header::CONTENT_TYPE,
        http::HeaderValue::from_static("application/json"),
    );
    assert!(!one_type(&res, "text/event-stream"));
    let g = Arc::new(Generation::new(DEFAULT, Instant::now(), None));
    let mut a = PoolUse::begin(g.clone());
    a.end = Outcome::StreamHeaders(socket(1));
    a.chunk(Some(&bytes::Bytes::new()));
    let guard = g.advice.lock();
    a.chunk(Some(&bytes::Bytes::from_static(b"data")));
    assert!(guard.feedback.streaming.is_none());
    drop(guard);
    let other = PoolUse::begin(g.clone());
    assert!(g.advice.lock().feedback.overlap);
    drop(other);
    drop(a);
}

#[test]
fn 旁路已过期的空闲记录和先发送后归还均不贡献() {
    let now = Instant::now();
    let gap = Duration::from_millis(150);
    let g = Arc::new(Generation::new(gap, now, None));
    let mut live = PoolUse::begin(g.clone());
    live.end = Outcome::StreamHeaders(socket(0));
    live.chunk(Some(&bytes::Bytes::from_static(b"data")));
    for end in [now - gap, now + gap] {
        let mut other = PoolUse::begin(g.clone());
        assert!(matches!(other.end, Outcome::Beside));
        g.advice.lock().feedback.last = Some((socket(1), end));
        other.end = Outcome::Aborted(socket(1), now);
        drop(other);
        let check = g.advice.lock();
        assert!(check.feedback.series.is_none() && check.feedback.last.is_none());
    }
    drop(live);
}

#[tokio::test]
async fn 登记桥外借前后均保留原重叠屏障且换代重新登记() {
    let mut c = Clients::new(
        |_| reqwest::Client::builder().no_proxy().build().ok(),
        false,
    )
    .unwrap();
    let watch = lifetime::Watch::default();
    watch.bind(&mut c);
    let now = Instant::now();
    let g = c.select(now);
    for detached in [false, true] {
        let mut a = PoolUse::begin(g.clone());
        assert_eq!(a.observed(), !detached);
        assert!(matches!(a.end, Outcome::Unknown));
        {
            let mut hint = g.advice.lock();
            hint.feedback.stream_started(socket(0));
            assert!(hint.feedback.streaming.is_none());
        }
        a.end = Outcome::Body(socket(0));
        let mut b = PoolUse::begin(g.clone());
        assert_eq!(b.observed(), !detached);
        b.end = Outcome::Complete(socket(1));
        let proof = b.approval();
        assert_eq!(proof.is_some(), !detached);
        drop(b);
        if let Some(p) = proof {
            p.success();
        }
        {
            let h = g.advice.lock();
            assert_eq!(h.feedback.active, 1);
            assert!(h.feedback.overlap && h.feedback.last.is_none() && h.feedback.series.is_none());
        }
        drop(a);
        assert_eq!(g.advice.lock().feedback.active, 0);
        if !detached {
            drop(c.checkout().await.unwrap().into_client());
        }
    }
    g.advice.lock().observe(BURST, now);
    let next = c.select(now + Duration::from_secs(1));
    assert!(!Arc::ptr_eq(&g, &next));
    let fresh = PoolUse::begin(next.clone());
    assert!(fresh.observed() && matches!(fresh.end, Outcome::Unknown));
}
