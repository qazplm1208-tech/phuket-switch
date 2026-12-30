//! 仅处理本实例已经明确被拒的队首。普通锁忙不进入这里，不发送请求、不启动第二个写者。
use super::*;
use log_clear::origin::{self, Evidence};
use std::sync::{OnceLock, Weak};

fn unavailable() -> Error {
    Error::conflict("无法核对原日志批次、记录开关或写入结果，保留待核查。")
}

// 显式拒写后立即固定原库，而不是拿后来写入的记录追认旧批。失败回滚到取证之间
// 若外部版本已经变化，不能把新的末行当作旧批的来源。旧内核对空表清空无可见事件。
pub(super) fn capture(db: &Inner, observed: Evidence) -> Evidence {
    let c = &db.conn;
    if !c.is_autocommit() || state(c, "proxySettings").ok()?["logRequests"] != true {
        return None;
    }
    let proof = observed?;
    proof.1?;
    (read_window::version(c).ok()? == db.version).then_some(proof)
}

impl LogBuffer {
    // 旧批有非空原库见证，且最后一行消失触发的代次已确实改变，旧批才能退出保留区。
    // 只在需要让出位置、分开保存两代时处理；不抹去本次运行已经发生的失败计数。
    pub(super) fn retire_cleared(&mut self, current: Evidence) -> bool {
        // 没有恢复资格的批次也可能有单向失效证据，不能把它当作自动补写授权。
        let Some(previous) = self
            .exit_evidence
            .flatten()
            .map(|p| p.0)
            .or(self.refusal_seen)
        else {
            return false;
        };
        if self.unsaved.is_empty() || !current.is_some_and(|(epoch, _)| epoch != previous) {
            return false;
        }
        self.unsaved.clear();
        self.refusal_seen = None;
        self.projected = 0;
        self.parked = false;
        self.retry = false;
        self.exit_evidence = None;
        true
    }

    pub(super) fn refuse(&mut self, row: Arc<LogRow>, current: Evidence, eligible: Evidence) {
        // 首次看到换代时，这条记录可能在提交前后任一侧入队，不能用新末行追认。
        let split = self.retire_cleared(current);
        if self.unsaved.is_empty() {
            self.exit_evidence = Some(if split { None } else { eligible });
        } else if current.is_none() {
            self.exit_evidence = Some(None);
            self.parked = true;
        }
        // 记录该批已存在的代次，只能在之后证明它已经失效，不能反向授予补写资格。
        self.refusal_seen = current.map(|p| p.0);
        self.unsaved.push_back(row);
    }

    pub(super) fn wake(&mut self) -> bool {
        self.retry = !self.parked
            && !self.unsaved.is_empty()
            && matches!(self.exit_evidence, Some(Some((_, Some(_)))));
        self.retry
    }

    pub(super) fn retry_batch(&mut self, owner: &Arc<LogQueue>) -> Option<Vec<Arc<LogRow>>> {
        if !self.retry || self.disabled || self.closing {
            return None;
        }
        let evidence = self.exit_evidence.flatten()?;
        evidence.1?;
        // 保留区从不交给公开页；无法独占队首则不复制正文、不做推断。
        let row = Arc::get_mut(self.unsaved.front_mut()?)?;
        row.permit = Some(Box::new(Permission::Retry(Ticket {
            queue: Arc::downgrade(owner),
            evidence: Some(evidence),
            after: OnceLock::new(),
        })));
        Some(self.unsaved.iter().take(32).cloned().collect())
    }

    pub(super) fn settle(&mut self, batch: &[Arc<LogRow>], committed: bool) {
        self.retry = false;
        if !committed || !self.matches(batch) {
            return;
        }
        let Some(Permission::Retry(ticket)) = batch[0].permit.as_deref() else {
            return;
        };
        let Some(proof) = ticket.after.get() else {
            return;
        };
        self.unsaved.drain(..batch.len());
        if self.unsaved.is_empty() {
            self.refusal_seen = None;
        }
        self.projected = self.projected.saturating_sub(batch.len());
        self.failed = self.failed.saturating_sub(batch.len());
        self.exit_evidence = (!self.unsaved.is_empty()).then_some(*proof);
        self.wake();
    }

    fn matches(&self, rows: &[Arc<LogRow>]) -> bool {
        self.unsaved.len() >= rows.len()
            && self
                .unsaved
                .iter()
                .zip(rows)
                .all(|(a, b)| Arc::ptr_eq(a, b))
    }
}

// 只给正在补写的队首分配一次事务凭据。复用现有写窗口，不在普通写入时扫描日志表。
pub(super) struct Ticket {
    queue: Weak<LogQueue>,
    evidence: Evidence,
    after: OnceLock<Evidence>,
}
impl Ticket {
    pub(super) fn check(&self, tx: &Connection, batch: &[Arc<LogRow>]) -> Result<()> {
        let owner = self.queue.upgrade().ok_or_else(unavailable)?;
        let (all, projected) = {
            let q = owner.buffer.lock();
            if q.disabled
                || q.closing
                || !q.matches(batch)
                || q.exit_evidence != Some(self.evidence)
            {
                return Err(unavailable());
            }
            (q.unsaved.iter().cloned().collect::<Vec<_>>(), q.projected)
        };
        if state(tx, "proxySettings")?["logRequests"] != true
            || origin::capture(tx)? != self.evidence
        {
            let mut q = owner.buffer.lock();
            if q.matches(batch) {
                q.parked = true;
            }
            return Err(unavailable());
        }
        // 第一组就可能裁掉后组的同号证据。每个写事务先核对整段尚未提交的身份，
        // 不论同号是否同文，都不自动追加或合并；交给原有核查按完整归属判定。
        let mut ids = std::collections::HashSet::with_capacity(all.len());
        let mut existing = tx.prepare_cached("SELECT 1 FROM proxy_logs WHERE id=?1")?;
        for row in &all {
            if row.id.is_empty()
                || row.id.len() > 256
                || !ids.insert(row.id.as_str())
                || existing.exists([&row.id])?
            {
                let mut q = owner.buffer.lock();
                if q.matches(batch) {
                    q.parked = true;
                }
                return Err(unavailable());
            }
        }
        // 不让补写成为绕开退出恢复过滤的路径。字段或归属若会改变，交由原核查路径处理。
        for row in all.iter().skip(projected) {
            if row.body.len() >= 64 * 1024 * 1024 {
                return Err(unavailable());
            }
            let filtered = log_clear::project(row.body.as_bytes())?.ok_or_else(unavailable)?;
            if serde_json::from_slice::<Value>(&filtered)?
                != serde_json::from_str::<Value>(&row.body)?
            {
                return Err(unavailable());
            }
        }
        if projected != all.len() {
            let mut q = owner.buffer.lock();
            if !q.matches(batch) || q.unsaved.len() != all.len() {
                return Err(unavailable());
            }
            q.projected = all.len();
        }
        Ok(())
    }

    pub(super) fn verify(&self, tx: &Connection, batch: &[Arc<LogRow>]) -> Result<()> {
        let proof = origin::capture(tx)?;
        if !matches!(proof, Some((_, Some(_))))
            || proof.map(|p| p.0) != self.evidence.map(|p| p.0)
            || state(tx, "proxySettings")?["logRequests"] != true
        {
            return Err(unavailable());
        }
        // 旧库可能有静默忽略删除的触发器，不能在补写时突破同一千条上限。
        if tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM proxy_logs LIMIT 1 OFFSET ?1)",
            [LOG_CAPACITY as i64],
            |r| r.get::<_, bool>(0),
        )? {
            return Err(unavailable());
        }
        let mut stmt =
            tx.prepare("SELECT id,metadata FROM proxy_logs ORDER BY rowid DESC LIMIT ?")?;
        let mut rows = stmt.query([batch.len() as i64])?;
        for expected in batch.iter().rev() {
            let actual = rows.next()?.ok_or_else(unavailable)?;
            if actual.get_ref(0)?.as_str().ok() != Some(expected.id.as_str())
                || actual.get_ref(1)?.as_str().ok() != Some(expected.body.as_str())
            {
                return Err(unavailable());
            }
        }
        self.after.set(proof).map_err(|_| unavailable())
    }
}

#[cfg(test)]
#[path = "retry_live_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "retry_cohort_tests.rs"]
mod cohort_tests;
