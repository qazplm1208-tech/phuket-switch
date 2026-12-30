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
    // 初版外借会移除寿命槽，后续回合也不能把已登记池当作普通池。
    registered: bool,
    // 只用于排除这一条在途事件流，不计作已读完的空闲证据。
    streaming: Option<Link>,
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
        // 登记早于首次借用；在 new_turn 可能撤销资格前记住本代身份。
        self.registered |= self.lifetime.is_some();
        self.overlap |= self.active > 2 || self.active == 2 && self.streaming.is_none();
    }
    fn start_kind(&self) -> Outcome {
        if self.registered || self.overlap {
            Outcome::Unknown
        } else if self.streaming.is_some() {
            Outcome::Beside
        } else {
            Outcome::Solo
        }
    }
    fn stream_started(&mut self, conn: Link) {
        if !self.registered && self.active == 1 && !self.overlap {
            self.last = None;
            self.streaming = Some(conn);
        }
    }
    fn leave(&mut self, outcome: Outcome, now: Instant) {
        self.active -= 1;
        let previous = self.last.take();
        if let Some(stream) = &self.streaming {
            // 仅在原流仍在场、另一条连接独立读完或迅速中止时学习。
            // 同连接、流先退或身份不明时，整批归零之前都不再采信。
            if self.active != 0
                && !matches!(&outcome, Outcome::Complete(c) | Outcome::Aborted(c, _) if c != stream)
            {
                self.overlap = true;
            }
            if self.active == 0 || self.overlap {
                self.streaming = None;
            }
        }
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
    Solo,
    Beside,
    StreamHeaders(Link),
    Reading(Link),
    Body(Link),
    Complete(Link),
    Aborted(Link, Instant),
}

fn one_type(response: &Response, expected: &str) -> bool {
    let mut values = response
        .headers()
        .get_all(http::header::CONTENT_TYPE)
        .iter();
    // 只认单个可见 ASCII 类型；合并在同一行的多个值也不参与判断。
    let Some(v) = values.next() else {
        return false;
    };
    let raw = v.as_bytes();
    raw.len() >= expected.len()
        && values.next().is_none()
        && raw
            .iter()
            .all(|&b| matches!(b, b'\t' | b' '..=b'~') && b != b',')
        && raw
            .split(|b| *b == b';')
            .next()
            .is_some_and(|name| name.trim_ascii().eq_ignore_ascii_case(expected.as_bytes()))
}

pub(crate) struct PoolUse {
    turn: u64,
    generation: Arc<Generation>,
    end: Outcome,
}
impl PoolUse {
    pub(super) fn begin(generation: Arc<Generation>) -> Self {
        let (turn, end) = {
            let mut advice = generation.advice.lock();
            advice.feedback.enter();
            (advice.feedback.new_turn(), advice.feedback.start_kind())
        };
        Self {
            turn,
            generation,
            end,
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
            self.end = match self.end {
                // 普通定长响应不额外核对事件类型。仅首段已确认的无定长事件流可让出旁路。
                Outcome::Solo
                    if response.content_length().is_none()
                        && one_type(response, "text/event-stream") =>
                {
                    Outcome::StreamHeaders(link(info))
                }
                // 第二条流或不明类型必须维持原来的重叠保护，不因谁先读完而转成单流。
                Outcome::Beside if !one_type(response, "application/json") => Outcome::Unknown,
                _ => Outcome::Reading(link(info)),
            };
        }
    }
    pub(crate) fn chunk(&mut self, part: Option<&bytes::Bytes>) {
        match (&self.end, part) {
            (Outcome::StreamHeaders(conn), Some(bytes)) if !bytes.is_empty() => {
                // 不等待首段登记；锁竞争时维持原来的保守行为。
                if let Some(mut hint) = self.generation.advice.try_lock() {
                    hint.feedback.stream_started(*conn);
                }
                self.end = Outcome::Body(*conn);
            }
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
        let mut advice = self.generation.advice.lock();
        let state = &mut advice.feedback;
        if state.streaming.is_some()
            && let Outcome::Aborted(_, sent) = &self.end
            && state.last.as_ref().is_some_and(|(_, end)| {
                sent.saturating_duration_since(*end) >= self.generation.applied
            })
        {
            state.last = None;
        }
        state.leave(self.end, Instant::now());
    }
}

#[cfg(test)]
#[path = "idle_feedback_tests.rs"]
mod tests;
