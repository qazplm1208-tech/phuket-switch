//! 仅凭本代单独使用、完整读过的 HTTP/1.1 连接学习短期上限。无发送、探测或重试。
use super::{BURST, Generation};
use hyper_util::client::legacy::{Error as ClientError, connect::HttpInfo};
use reqwest::Response;
use std::{
    error::Error,
    io,
    net::SocketAddr,
    sync::Arc,
    time::{Duration, Instant},
};

// 一分钟内，两次独立成功连接之后的快速中止，最长与最短间隔之比不能超过 5:4。
// 激活后另计一分钟，既不由后到错误延长，也不压过更短的服务声明。
const WINDOW: Duration = Duration::from_secs(60);
const REQUIRED: u8 = 2;

#[path = "idle_lifetime.rs"]
pub(super) mod lifetime;

type Link = (SocketAddr, SocketAddr);
fn link(info: &HttpInfo) -> Link {
    (info.local_addr(), info.remote_addr())
}

// EOF、对端主动复位和本机中止在合成回环中可区分。只采信已核实的一类，不匹配错误文案。
fn aborted(err: &reqwest::Error) -> Option<Link> {
    if !err.is_request() || err.is_connect() || err.is_timeout() {
        return None;
    }
    let mut source = err.source();
    let mut connection = None;
    while let Some(e) = source {
        if let Some(client) = e.downcast_ref::<ClientError>() {
            let info = client.connect_info()?;
            if info.is_negotiated_h2() {
                return None;
            }
            connection = Some(info);
        } else if let Some(cause) = e.downcast_ref::<io::Error>() {
            if cause.kind() != io::ErrorKind::ConnectionAborted {
                return None;
            }
            let mut extra = http::Extensions::new();
            connection?.get_extras(&mut extra);
            return extra.get::<HttpInfo>().map(link);
        }
        source = e.source();
    }
    None
}

struct Series {
    since: Instant,
    shortest: Duration,
    longest: Duration,
    count: u8,
}
#[derive(Clone, Copy)]
struct Ceiling {
    ttl: Duration,
    until: Instant,
}
#[derive(Default)]
pub(super) struct State {
    lifetime: Option<Box<lifetime::Slot>>,
    active: usize,
    overlap: bool,
    // 仅存上一个空闲起点的两端地址，取用即清除；不入日志、报告、数据库。
    last: Option<(Link, Instant)>,
    series: Option<Series>,
    ceiling: Option<Ceiling>,
}

impl State {
    pub(super) fn constrain(&self, now: Instant, normal: Duration) -> Duration {
        // 两种上限只在取用时取较短者；被动观察不占用中止反馈的激活槽。
        let normal = self
            .ceiling
            .filter(|c| now < c.until)
            .map_or(normal, |c| normal.min(c.ttl));
        self.lifetime_cap(now).map_or(normal, |c| normal.min(c.ttl))
    }
    pub(super) fn carry(&self, now: Instant, next: &mut Self) -> bool {
        next.ceiling = self.ceiling.filter(|c| now < c.until);
        if let Some(slot) = next.lifetime.as_mut() {
            slot.ceiling = self.lifetime_cap(now);
            return next.ceiling.is_some() || slot.ceiling.is_some();
        }
        next.ceiling.is_some()
    }
    fn enter(&mut self) {
        self.active += 1;
        self.overlap |= self.active > 1;
    }
    fn leave(&mut self, outcome: Outcome, now: Instant) {
        self.active -= 1;
        let previous = self.last.take();
        if self.overlap {
            self.overlap = self.active > 0;
            self.series = None;
            return;
        }
        match outcome {
            Outcome::Complete(conn) => self.last = Some((conn, now)),
            Outcome::Aborted(conn, sent) => {
                let Some((_, ended)) = previous.filter(|(old, _)| *old == conn) else {
                    self.series = None;
                    return;
                };
                let idle = sent.saturating_duration_since(ended);
                let delay = now.saturating_duration_since(sent);
                if idle > BURST
                    && idle < super::DEFAULT
                    && delay < (idle / 2).min(Duration::from_secs(1))
                {
                    self.strike(now, idle);
                } else {
                    self.series = None;
                }
            }
            _ => self.series = None,
        }
    }
    fn strike(&mut self, now: Instant, idle: Duration) {
        if self.ceiling.is_some_and(|c| now < c.until) {
            return;
        }
        let previous = self.series.take();
        let mut sample = Series {
            since: now,
            shortest: idle,
            longest: idle,
            count: 1,
        };
        if let Some(s) = previous
            && now.saturating_duration_since(s.since) < WINDOW
            && s.longest.max(idle) <= s.shortest.min(idle) * 5 / 4
        {
            sample.since = s.since;
            sample.shortest = s.shortest.min(idle);
            sample.longest = s.longest.max(idle);
            sample.count = s.count + 1;
        }
        if sample.count < REQUIRED {
            self.series = Some(sample);
            return;
        }
        // 仅作用于后续取用，不由正常成功或重复的偏长声明续期。
        let ttl = (sample.shortest * 3 / 4).max(BURST);
        self.ceiling = Some(Ceiling {
            ttl,
            until: now + WINDOW,
        });
    }
}

#[derive(Clone, Copy, Default)]
enum Outcome {
    #[default]
    Unknown,
    Reading(Link),
    Body(Link),
    Complete(Link),
    Aborted(Link, Instant),
}

pub(crate) struct PoolUse {
    turn: u64,
    generation: Arc<Generation>,
    end: Outcome,
}
impl PoolUse {
    pub(super) fn begin(generation: Arc<Generation>) -> Self {
        let turn = {
            let mut advice = generation.advice.lock();
            advice.feedback.enter();
            advice.feedback.new_turn()
        };
        Self {
            turn,
            generation,
            end: Outcome::Unknown,
        }
    }
    pub(crate) fn failed(mut self, sent: Instant, err: &reqwest::Error) {
        if let Some(conn) = aborted(err) {
            self.end = Outcome::Aborted(conn, sent);
        }
    }
    pub(crate) fn headers(&mut self, response: &Response) {
        if response.version() == http::Version::HTTP_11
            && response.status().is_success()
            && !super::closing(response.headers())
            && let Some(info) = response.extensions().get::<HttpInfo>()
        {
            self.end = Outcome::Reading(link(info));
        }
    }
    pub(crate) fn chunk(&mut self, part: Option<&bytes::Bytes>) {
        match (&self.end, part) {
            (Outcome::Reading(conn), Some(bytes)) if !bytes.is_empty() => {
                self.end = Outcome::Body(*conn)
            }
            (Outcome::Body(conn), None) => self.end = Outcome::Complete(*conn),
            _ => {}
        }
    }
}
impl Drop for PoolUse {
    fn drop(&mut self) {
        self.generation
            .advice
            .lock()
            .feedback
            .leave(self.end, Instant::now());
    }
}

#[cfg(test)]
#[path = "idle_feedback_tests.rs"]
mod tests;
