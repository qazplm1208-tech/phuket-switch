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
