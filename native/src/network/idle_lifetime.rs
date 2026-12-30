//! 只观察单目标明文桥上一笔成功业务之后的完整空闲寿命。与失败样本分开计数。
use super::super::{BURST, Clients, Generation, Shared};
use super::{Ceiling, Link, Outcome, PoolUse, State, WINDOW};
use std::{
    sync::{Arc, OnceLock, Weak},
    time::{Duration, Instant},
};
use tokio::net::TcpStream;

// 桥的生命期不能反过来延长连接池、旧代或请求的生命期。
#[derive(Clone, Default)]
pub(in crate::network) struct Watch(Arc<OnceLock<Weak<Shared>>>);

pub(in crate::network) struct Witness {
    generation: Weak<Generation>,
    link: Link,
    opened: Instant,
}

impl Watch {
    pub(in crate::network) fn bind(&self, clients: &mut Clients) {
        // 只在刚构造、尚未共享的池上安装。
        if let Some(pool) = Arc::get_mut(&mut clients.0) {
            pool.watched = true;
            pool.active.get_mut().advice.lock().feedback.watch();
            let _ = self.0.set(Arc::downgrade(&clients.0));
        }
    }

    pub(in crate::network) fn begin(&self, socket: &TcpStream) -> Option<Witness> {
        let link = (socket.peer_addr().ok()?, socket.local_addr().ok()?);
        let pool = self.0.get()?.upgrade()?;
        let generation = pool.active.try_lock()?;
        Some(Witness {
            generation: Arc::downgrade(&generation),
            link,
            opened: Instant::now(),
        })
    }

    // 两个方向均已读完和关闭。只尝试接收当代的样本，不等待池、业务或在途连接。
    pub(in crate::network) fn retired(&self, stamp: Witness, peer: Instant, local: Instant) {
        let Some(pool) = self.0.get().and_then(Weak::upgrade) else {
            return;
        };
        let Some(generation) = pool.active.try_lock() else {
            return;
        };
        if !Weak::ptr_eq(&stamp.generation, &Arc::downgrade(&generation)) {
            return;
        }
        if let Some(mut hint) = generation.advice.try_lock() {
            let limit = generation.applied.min(hint.target);
            hint.feedback
                .retired(stamp.link, stamp.opened, peer, local, Instant::now(), limit);
        }
    }
}

// 每个已登记的代仅一个槽，不保存响应内容。转交裸客户端后不再能证明独占。
#[derive(Default)]
pub(super) struct Slot {
    serial: u64,
    detached: bool,
    pub(super) ceiling: Option<Ceiling>,
    verified: Option<Instant>,
    first: Option<(Instant, Duration)>,
}

pub(crate) struct Approval {
    generation: Weak<Generation>,
    turn: u64,
}

impl PoolUse {
    pub(in crate::network) fn observed(&self) -> bool {
        self.turn != 0
    }

    pub(crate) fn approval(&self) -> Option<Approval> {
        (self.observed() && matches!(self.end, Outcome::Complete(_))).then(|| Approval {
            generation: Arc::downgrade(&self.generation),
            turn: self.turn,
        })
    }
}

impl Approval {
    // HTTP 读尽先归还租约。业务确认迟到、发生重叠或下一笔已取用均不追补。
    pub(crate) fn success(self) {
        let Some(generation) = self.generation.upgrade() else {
            return;
        };
        let Some(mut advice) = generation.advice.try_lock() else {
            return;
        };
        let state = &mut advice.feedback;
        if state.active == 0
            && !state.overlap
            && state.last.is_some()
            && let Some(slot) = state.lifetime.as_mut()
            && !slot.detached
            && slot.serial == self.turn
        {
            slot.verified = Some(Instant::now());
        }
    }
}

impl State {
    pub(in crate::network::idle) fn watch(&mut self) {
        self.lifetime = Some(Box::default());
    }

    pub(in crate::network::idle) fn escaped(&mut self) {
        if let Some(slot) = &mut self.lifetime {
            // 外借撤销本代的新采样资格，不延长或清除已生效的时限。
            slot.detached = true;
            slot.verified = None;
            slot.first = None;
        }
    }

    pub(super) fn lifetime_cap(&self, now: Instant) -> Option<Ceiling> {
        self.lifetime.as_ref()?.ceiling.filter(|c| now < c.until)
    }

    pub(super) fn new_turn(&mut self) -> u64 {
        let Some(slot) = self.lifetime.as_mut() else {
            return 0;
        };
        if slot.detached {
            return 0;
        }
        let Some(turn) = slot.serial.checked_add(1) else {
            slot.detached = true;
            slot.verified = None;
            return 0;
        };
        slot.serial = turn;
        slot.verified = None;
        turn
    }

    fn retired(
        &mut self,
        link: Link,
        opened: Instant,
        peer: Instant,
        local: Instant,
        now: Instant,
        limit: Duration,
    ) {
        if self.active != 0 || self.overlap || self.ceiling.is_some_and(|c| now < c.until) {
            return;
        }
        let Some((_, end)) = self.last.filter(|(c, e)| *c == link && opened <= *e) else {
            return;
        };
        let Some(slot) = self.lifetime.as_mut() else {
            return;
        };
        if slot.detached || slot.ceiling.is_some_and(|c| now < c.until) {
            return;
        }
        let Some(confirmed) = slot.verified.take() else {
            return;
        };
        let idle = peer.saturating_duration_since(end);
        // 排除本地先关、回收时业务尚未结束、接近池自身超时或排空过慢的连接。
        if confirmed < end
            || confirmed >= peer
            || peer >= local
            || local > now
            || idle <= BURST
            || idle >= limit * 3 / 4
            || now.saturating_duration_since(peer) >= (idle / 2).min(Duration::from_secs(1))
        {
            return;
        }
        // 先后两条独立的完整寿命，沿用原时间窗、相近程度和安全余量。
        if let Some((first, span)) = slot.first.take()
            && opened > first
            && now.saturating_duration_since(first) < WINDOW
            && span.max(idle) <= span.min(idle) * 5 / 4
        {
            let ttl = (span.min(idle) * 3 / 4).max(BURST);
            slot.ceiling = Some(Ceiling {
                ttl,
                until: now + WINDOW,
            });
        } else {
            slot.first = Some((now, idle));
        }
    }
}

#[cfg(test)]
#[path = "idle_lifetime_tests.rs"]
mod tests;
