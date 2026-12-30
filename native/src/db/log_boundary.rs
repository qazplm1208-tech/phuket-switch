//! 本实例普通待写的代次边界。请求入队只维护两个有界前缀，不查库、不等事务。
use super::*;
use log_clear::origin::{self, Evidence};

#[derive(Default)]
pub(super) struct Boundary {
    epoch: Option<[u8; 16]>,
    // 读到上一代时，确定已经入队且尚未落盘的前缀。
    witnessed: usize,
    // 只有争取写事务前已经在队、且该次确实锁忙的行，才属于延迟写。
    delayed: usize,
    // 清空前后都可能入队，不能直接写入，也不能当成确已清空。
    uncertain: usize,
}

#[derive(Clone, Copy)]
pub(super) struct Gate {
    expected: Option<[u8; 16]>,
    delayed: bool,
    uncertain: bool,
}
impl Gate {
    pub(super) fn check(self, tx: &Connection) -> Result<()> {
        // 仍在原 IMMEDIATE 内。已等待过的行还要核实旧版删除触发器没有丢失。
        let same = if self.uncertain {
            false
        } else if self.delayed {
            self.expected.is_some()
                && state(tx, "proxySettings")?["logRequests"] == true
                && origin::capture(tx)?.map(|v| v.0) == self.expected
        } else if let Some(nonce) = self.expected {
            let current: [u8; 16] = tx
                .prepare_cached("SELECT nonce FROM native_log_epoch_v1 WHERE slot=1")?
                .query_row([], |r| r.get(0))?;
            current == nonce
        } else {
            // 旧库缺少结构时不扩大权限，仅保留原来首次即时写新行的路径。
            true
        };
        if !same {
            return Err(Error::conflict("待写日志的清空边界已变，未自动写入。"));
        }
        Ok(())
    }
}

impl Boundary {
    pub(super) fn start(evidence: Evidence) -> Self {
        Self {
            epoch: evidence.map(|v| v.0),
            ..Self::default()
        }
    }
    pub(super) fn pop(&mut self) -> bool {
        self.remove(0)
    }
    fn remove(&mut self, index: usize) -> bool {
        let disputed = index < self.uncertain;
        self.uncertain -= usize::from(disputed);
        self.witnessed -= usize::from(index < self.witnessed);
        self.delayed -= usize::from(index < self.delayed);
        disputed
    }
    pub(super) fn reset(&mut self) {
        self.uncertain = 0;
        self.witnessed = 0;
        self.delayed = 0;
    }
}

impl LogBuffer {
    pub(super) fn visible_pending(
        &self,
    ) -> impl DoubleEndedIterator<Item = &Arc<LogRow>> + ExactSizeIterator {
        self.pending.iter().skip(self.boundary.uncertain)
    }

    pub(super) fn evict_pending(&mut self) -> bool {
        // 待核前缀仍占实际容量。满区只淘汰最早的可见待写，全是待核行就拒收并计数。
        let index = self.boundary.uncertain;
        if self.pending.remove(index).is_none() {
            return false;
        }
        self.boundary.remove(index);
        true
    }

    pub(super) fn pending_batch(&mut self) -> (Vec<Arc<LogRow>>, bool) {
        let gate = Gate {
            expected: self.boundary.epoch,
            delayed: self.boundary.delayed > 0,
            uncertain: self.boundary.uncertain > 0,
        };
        let ready = if let Some(front) = self.pending.front_mut().and_then(Arc::get_mut) {
            front.gate = Some(gate);
            true
        } else {
            false
        };
        let n = if gate.uncertain {
            self.boundary.uncertain.min(32)
        } else if gate.delayed {
            self.boundary.delayed.min(32)
        } else {
            32
        };
        (self.pending.iter().take(n).cloned().collect(), ready)
    }

    // 换代只撤去实际观察过的旧前缀。其后的行可能在清空提交后才来，单独保留待确认。
    // 前缀锚点在查询前取得，回读后按同一 Arc 核对，不把查询期间的新到行算作已见。
    pub(super) fn observe(&mut self, current: Evidence, tail: Option<&Arc<LogRow>>, held: bool) {
        let position = |rows: &VecDeque<Arc<LogRow>>| {
            tail.and_then(|node| rows.iter().rposition(|r| Arc::ptr_eq(r, node)))
                .map(|n| n + 1)
        };
        let Some((epoch, _)) = current else {
            if held && let Some(n) = position(&self.pending) {
                self.boundary.delayed = self.boundary.delayed.max(n);
            }
            self.boundary.uncertain = self.boundary.uncertain.max(self.boundary.delayed);
            return;
        };
        let boundary = &mut self.boundary;
        if boundary.epoch.is_some_and(|old| old != epoch) {
            self.pending.drain(..boundary.witnessed);
            boundary.witnessed = 0;
            boundary.delayed = 0;
            boundary.uncertain = self.pending.len();
        }
        boundary.epoch = Some(epoch);
        if let Some(n) = position(&self.pending) {
            boundary.witnessed = boundary.witnessed.max(n);
            if held {
                boundary.delayed = boundary.delayed.max(n);
            }
        }
    }
    pub(super) fn manual(&mut self) {
        self.parked = true;
        self.retry = false;
        self.exit_evidence = Some(None);
    }
    pub(super) fn closing_boundary(&mut self, current: Evidence) {
        self.observe(current, None, true);
        if self.pending.is_empty() {
            // 缺少恢复授权不等于从未观测到存在；再次确认换代后，不能允许恢复这些旧行。
            if self.exit_evidence == Some(None) {
                self.retire_cleared(current);
            }
        } else {
            let separate = self.retire_cleared(current);
            if separate || current.is_none() || self.boundary.uncertain != 0 {
                self.manual();
            }
        }
    }
}
