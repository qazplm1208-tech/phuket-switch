//! 主文件只留给原来的协议。两个附加位置各自发布、核查、消费，永不拼接或升格为主文件。
use super::*;
use files::PendingSlot;
use hmac::{Hmac, Mac};

#[cfg(test)]
mod tests;

const SLOTS: [PendingSlot; 2] = [PendingSlot::Second, PendingSlot::Third];
const HEADERS: [&[u8]; 2] = [
    b"{\"phuketSwitchPendingLogs\":2}\n",
    b"{\"phuketSwitchPendingLogs\":3}\n",
];
const LEDGER: &str = "CREATE TABLE native_log_extra_v1(\
    slot INTEGER PRIMARY KEY CHECK(slot IN (1,2)), source BLOB NOT NULL CHECK(length(source)=32)) STRICT";
type Stamp = [u8; 32];

fn schema(c: &Connection) -> Result<bool> {
    let mut stmt=c.prepare("SELECT sql FROM sqlite_schema WHERE name COLLATE NOCASE='native_log_extra_v1' OR tbl_name COLLATE NOCASE='native_log_extra_v1'")?;
    let mut cursor = stmt.query([])?;
    let Some(row) = cursor.next()? else {
        return Ok(false);
    };
    if row.get_ref(0)?.as_str().ok() != Some(LEDGER) || cursor.next()?.is_some() {
        return Err(review());
    }
    Ok(true)
}

fn receipt(c: &Connection, i: usize) -> Result<Option<Stamp>> {
    if !schema(c)? {
        return Ok(None);
    }
    Ok(c.query_row(
        "SELECT source FROM native_log_extra_v1 WHERE slot=?",
        [(i + 1) as i64],
        |r| r.get(0),
    )
    .optional()?)
}

fn consume(tx: &Transaction<'_>, i: usize, stamp: Stamp) -> Result<()> {
    if !schema(tx)? {
        tx.execute_batch(LEDGER)?;
    }
    if tx.execute(
        "INSERT INTO native_log_extra_v1 VALUES(?,?)",
        params![(i + 1) as i64, stamp],
    )? != 1
        || receipt(tx, i)? != Some(stamp)
    {
        return Err(review());
    }
    Ok(())
}

fn forget(tx: &Transaction<'_>, i: usize, stamp: Stamp) -> Result<()> {
    if tx.execute(
        "DELETE FROM native_log_extra_v1 WHERE slot=? AND source=?",
        params![(i + 1) as i64, stamp],
    )? != 1
        || receipt(tx, i)?.is_some()
    {
        return Err(review());
    }
    Ok(())
}

// 主文件沿用原来的空位发布，旧收据只能匹配原身份，不能认领后来文件。
// 附加槽避免抢占正在收尾的旧位置。占用、异物或无读取权限时，只尝试另一个独立空位。
pub(in crate::db) fn publish(
    c: &Connection,
    core: &Core,
    mut data: Vec<u8>,
    evidence: origin::Evidence,
) -> Result<()> {
    if data.len() > MAX_BYTES {
        return Err(Error::conflict("本批请求日志超过 64 MiB，已保留在内存中。"));
    }
    let mut blocked = false;
    for (index, slot) in [PendingSlot::Main, PendingSlot::Second, PendingSlot::Third]
        .into_iter()
        .enumerate()
    {
        if !core.db.may_publish(c)? {
            return Ok(());
        }
        if index == 1 {
            // 附加路径只接收已审查的元数据，扩展字段和见证不从原文件照抄。
            let batch = project(&data[LOG_HEADER.len()..])?.ok_or_else(review)?;
            data.truncate(LOG_HEADER.len());
            data.extend_from_slice(&batch);
            if data.len() > MAX_BYTES {
                return Err(review());
            }
            origin::tag(evidence, &mut data)?;
        }
        if index > 0 {
            match receipt(c, index - 1) {
                Ok(Some(_)) => continue,
                Err(_) => {
                    blocked = true;
                    continue;
                }
                Ok(None) => {}
            }
        }
        if index > 0 {
            data[..LOG_HEADER.len()].copy_from_slice(HEADERS[index - 1]);
        }
        match files::publish_pending(core, slot, &data, || core.db.may_publish(c)) {
            Ok(true) => return Ok(()),
            Ok(false) => {}
            Err(_) => blocked = true,
        }
    }
    if !core.db.may_publish(c)? {
        return Ok(());
    }
    Err(Error::conflict(if blocked {
        "请求日志暂存位置不可用，已保留在内存中。请检查目录权限、磁盘空间和文件占用后重试。"
    } else {
        "三批请求日志暂存已满，未覆盖原件。请解除数据库占用后重试，直接退出将丢失本次未保存的记录。"
    }))
}

fn raw(core: &Core, i: usize) -> Result<Option<PendingSnapshot>> {
    let file = files::pending_at(core, SLOTS[i])?;
    if file
        .as_ref()
        .is_some_and(|f| !f.bytes.starts_with(HEADERS[i]))
    {
        return Err(review());
    }
    Ok(file)
}

// 只在内存的只读投影中复用主文件解码器，身份仍取自实际文件，删除前必须重读原字节。
fn projected(core: &Core, i: usize) -> Result<Option<PendingSnapshot>> {
    let mut file = raw(core, i)?;
    if let Some(f) = &mut file {
        f.bytes[..LOG_HEADER.len()].copy_from_slice(LOG_HEADER);
    }
    Ok(file)
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
struct Entry {
    file: Option<Stamp>,
    spent: Option<Stamp>,
    unavailable: bool,
}
impl Entry {
    fn current(c: &Connection, core: &Core, i: usize) -> Result<Self> {
        let spent = receipt(c, i)?;
        Ok(match raw(core, i) {
            Ok(v) => Self {
                file: v.map(|f| f.stamp),
                spent,
                unavailable: false,
            },
            Err(_) => Self {
                file: None,
                spent,
                unavailable: true,
            },
        })
    }
    fn active(self) -> bool {
        self.unavailable || self.file.is_some() || self.spent.is_some()
    }
    fn changed(self) -> bool {
        self.file.is_some() && self.spent.is_some() && self.file != self.spent
    }
}

#[derive(Default, PartialEq, Eq)]
pub(in crate::db) struct Inventory([Entry; 2]);

impl Inventory {
    pub(in crate::db) fn scan(c: &Connection, core: &Core) -> Result<Self> {
        Ok(Self([
            Entry::current(c, core, 0)?,
            Entry::current(c, core, 1)?,
        ]))
    }
    pub(super) fn candidates(&self) -> impl Iterator<Item = usize> + '_ {
        self.0
            .iter()
            .enumerate()
            .filter_map(|(i, entry)| (entry.active() && !entry.unavailable).then_some(i))
    }
    // 计的是待核查项，不是可恢复批数。无法核对的位置只计一个问题；
    // 仅在凭据和后来原件能明确区分时，才将同一位置计成两项。
    pub(super) fn review_items(&self) -> usize {
        self.0
            .iter()
            .map(|entry| usize::from(entry.active()) + usize::from(entry.changed()))
            .sum()
    }

    pub(in crate::db) fn more(&self, except: Option<usize>) -> bool {
        self.0
            .iter()
            .enumerate()
            .any(|(i, x)| Some(i) != except && x.active())
    }
    pub(super) fn token(&self, mac: &mut Hmac<Sha256>) {
        for e in self.0 {
            mac.update(&[
                u8::from(e.unavailable),
                u8::from(e.file.is_some()),
                u8::from(e.spent.is_some()),
            ]);
            if let Some(id) = e.file {
                mac.update(&id)
            }
            if let Some(id) = e.spent {
                mac.update(&id)
            }
        }
    }
    pub(super) fn selected(
        &self,
        core: &Core,
        i: usize,
    ) -> Result<(Option<Hold>, Option<PendingSnapshot>)> {
        let entry = self.0[i];
        let file = projected(core, i)?;
        if file.as_ref().map(|f| f.stamp) != entry.file {
            return Err(review());
        }
        let slot = entry.spent.map(|source| Hold {
            source,
            witnessed: false,
            batch: None,
            seal: consumed_stamp(&source),
        });
        Ok((slot, file))
    }
    pub(in crate::db) fn validate_clear(&self) -> Result<()> {
        if self.0.iter().any(|x| x.unavailable || x.changed()) {
            return Err(review());
        }
        Ok(())
    }
    // 收据随全部清空事务提交。提交之前不删附加文件，因此拒绝、崩溃均无需重建它们。
    pub(in crate::db) fn clear(&self, tx: &Transaction<'_>, core: &Core) -> Result<()> {
        self.validate_clear()?;
        if *self != Self::scan(tx, core)? {
            return Err(review());
        }
        for (i, entry) in self.0.iter().enumerate() {
            if let Some(stamp) = entry.file
                && entry.spent.is_none()
            {
                consume(tx, i, stamp)?;
            }
        }
        Ok(())
    }
    pub(in crate::db) fn cleanup(&self, c: &Connection, core: &Core) -> bool {
        let mut waiting = false;
        for (i, entry) in self.0.iter().enumerate() {
            if let Some(stamp) = entry.spent.or(entry.file) {
                waiting |= settle(c, core, i, stamp).is_err();
            }
        }
        waiting
    }

    pub(super) fn decide(
        &self,
        c: &Connection,
        tx: Transaction<'_>,
        core: &Core,
        i: usize,
    ) -> Result<bool> {
        let entry = self.0[i];
        if entry.changed() {
            // 放弃一张旧收据，不等于授权删除同名后来文件。
            forget(&tx, i, entry.spent.ok_or_else(review)?)?;
            tx.commit()?;
            return Ok(true);
        }
        let stamp = entry.spent.or(entry.file).ok_or_else(review)?;
        if entry.spent.is_none() {
            consume(&tx, i, stamp)?;
        }
        #[cfg(test)]
        super::super::clear_tests::cut("附加确认待提交");
        tx.commit()?;
        #[cfg(test)]
        super::super::clear_tests::cut("附加确认已提交");
        // 首次决定已经提交时，清理失败只表示仍有收尾。若本来就在清理旧收据，
        // 本次没有新的决定落库，未能收尾不能报告为成功。
        match settle(c, core, i, stamp) {
            Ok(()) => Ok(false),
            Err(e) if entry.spent.is_some() => Err(e),
            Err(_) => Ok(true),
        }
    }
}

// 收尾只消耗匹配的原件。文件已删、最后撤收据的提交却失败时，下一次按“无原件”完成收尾。
fn settle(c: &Connection, core: &Core, i: usize, stamp: Stamp) -> Result<()> {
    let tx = Transaction::new_unchecked(c, TransactionBehavior::Immediate)?;
    if receipt(&tx, i)? != Some(stamp) {
        return Err(review());
    }
    if let Some(file) = raw(core, i)? {
        if file.stamp != stamp {
            return Err(review());
        }
        files::clear_pending_snapshot(core, Some(&file), || Ok::<(), Error>(()), |_| Ok(()))?;
        #[cfg(test)]
        super::super::clear_tests::cut("附加原件已收尾");
    }
    forget(&tx, i, stamp)?;
    tx.commit()?;
    Ok(())
}

fn restore(c: &Connection, core: &Core, i: usize, entry: Entry) -> Result<()> {
    if entry.unavailable || entry.changed() {
        return Err(review());
    }
    if let Some(stamp) = entry.spent {
        return settle(c, core, i, stamp);
    }
    let Some(stamp) = entry.file else {
        return Ok(());
    };
    let tx = Transaction::new_unchecked(c, TransactionBehavior::Immediate)?;
    if receipt(&tx, i)?.is_some() || state(&tx, "proxySettings")?["logRequests"] == false {
        return Err(review());
    }
    let Some(file) = projected(core, i)? else {
        return Err(review());
    };
    if file.stamp != stamp {
        return Err(review());
    }
    let batch = project(&file.bytes[LOG_HEADER.len()..])?.ok_or_else(review)?;
    let checked = plan(&tx, &batch)?;
    if !checked.missing.is_empty() && origin::classify(&tx, &file.bytes) != Origin::Known {
        return Err(review());
    }
    import(&tx, &checked)?;
    consume(&tx, i, stamp)?;
    if raw(core, i)?.is_none_or(|f| f.stamp != stamp) {
        return Err(review());
    }
    #[cfg(test)]
    super::super::clear_tests::cut("附加导入待提交");
    tx.commit()?;
    #[cfg(test)]
    super::super::clear_tests::cut("附加导入已提交");
    settle(c, core, i, stamp)
}

pub(in crate::db) fn recover_all(c: &Connection, core: &Core) -> Result<()> {
    let slots = Inventory::scan(c, core)?;
    let mut warning = false;
    for (i, entry) in slots.0.into_iter().enumerate() {
        if entry.active() {
            // 一批失败不得使另一批跳过独立核对。各自提交，绝不共用行内容或授权。
            warning |= restore(c, core, i, entry).is_err();
        }
    }
    if warning { Err(review()) } else { Ok(()) }
}
