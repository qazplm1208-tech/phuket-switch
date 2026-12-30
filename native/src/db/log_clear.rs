//! 只保护“清空时仍有退出暂存”这一条路径；不在普通日志表插入哨兵或预先导入。
//! 普通启动也复用单槽，但只写已消费指纹，不写隔离正文。
//! 准备单独以 FULL 提交，清空、恢复分别与撤下凭据同一事务。隔离表不参与展示、计费或配置。
use super::{Db, LOG_CAPACITY, LOG_HEADER, state};
use crate::{
    Core, Error, Result,
    configs::files::{self, PendingSnapshot},
};
use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior, params};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::collections::HashMap;

pub(super) mod extra;
#[cfg(test)]
mod ordinary_tests;
pub(super) mod origin;
#[cfg(test)]
mod retry_tests;
mod review;
use origin::Origin;

// 单一槽位，沿用暂存文件的最大字节数和日志条数。不把文件原文、其他设置写入库。
// 旧内核不知道隔离表，但删掉最后一行一定会经过此触发器，即使之后重建完全相同的行。
// 空表执行 DELETE 没有逐行事件，不能拿“还没失效”作为恢复依据。
const TABLE: &str = "CREATE TABLE native_log_clear_v1(\
    slot INTEGER PRIMARY KEY CHECK(slot=1), source BLOB NOT NULL CHECK(length(source)=32), \
    witnessed INTEGER NOT NULL CHECK(witnessed IN(0,1)), batch BLOB CHECK(length(batch)<=67108864), \
    seal BLOB NOT NULL CHECK(length(seal)=32)) STRICT";
const FENCE: &str = "CREATE TRIGGER native_log_clear_fence_v1 AFTER DELETE ON proxy_logs \
    WHEN NOT EXISTS(SELECT 1 FROM proxy_logs) BEGIN UPDATE native_log_clear_v1 SET batch=NULL; END";
const MAX_BYTES: usize = 64 * 1024 * 1024;

fn review() -> Error {
    Error::conflict("暂存日志的归属、内容、余量或清空状态无法确认，已保留待核查记录。")
}

#[derive(PartialEq, Eq)]
pub(super) struct Hold {
    source: [u8; 32],
    witnessed: bool,
    batch: Option<Vec<u8>>,
    seal: [u8; 32],
}

fn seal(source: &[u8; 32], witnessed: bool, batch: &[u8]) -> [u8; 32] {
    Sha256::new()
        .chain_update(b"native-log-clear-v1")
        .chain_update(source)
        .chain_update([u8::from(witnessed)])
        .chain_update(batch)
        .finalize()
        .into()
}

fn read_slot(c: &Connection) -> Result<Option<Hold>> {
    // 不接管碰巧同名的对象。一般启动只查一次目录，不建表、不挂触发器。
    let mut schema = c.prepare_cached(
        "SELECT sql FROM sqlite_schema WHERE name IN ('native_log_clear_v1','native_log_clear_fence_v1')
         OR tbl_name='native_log_clear_v1' ORDER BY type"
    )?;
    let mut rows = schema.query([])?;
    let Some(table) = rows.next()? else {
        return Ok(None);
    };
    if table.get_ref(0)?.as_str().ok() != Some(TABLE)
        || rows.next()?.and_then(|r| r.get_ref(0).ok()?.as_str().ok()) != Some(FENCE)
        || rows.next()?.is_some()
    {
        return Err(review());
    }
    let record = c.query_row(
        "SELECT source,witnessed,batch,seal FROM native_log_clear_v1
         WHERE slot=1 AND (batch IS NULL OR length(batch)<=?)",
        [MAX_BYTES as i64],
        |r| {
            Ok(Hold {
                source: r.get(0)?,
                witnessed: r.get(1)?,
                batch: r.get(2)?,
                seal: r.get(3)?,
            })
        },
    )?;
    Ok(Some(record))
}

impl Hold {
    // 已消费与旧版已清空都是终态。凭据只绑定本代文件，不留第二份日志正文。
    fn consumed(&self) -> bool {
        self.batch.is_none() && self.seal == consumed_stamp(&self.source)
    }

    fn valid(&self) -> bool {
        self.batch.as_ref().is_none_or(|data| {
            !data.is_empty()
                && data.len() <= MAX_BYTES
                && self.seal == seal(&self.source, self.witnessed, data)
        })
    }
}

pub(super) fn read(c: &Connection) -> Result<Option<Hold>> {
    let record = read_slot(c)?;
    if record.as_ref().is_some_and(|h| !h.valid()) {
        return Err(review());
    }
    Ok(record)
}

fn remove(tx: &Transaction<'_>) -> Result<()> {
    tx.execute_batch("DROP TRIGGER native_log_clear_fence_v1; DROP TABLE native_log_clear_v1;")?;
    Ok(())
}

fn scalar(v: &Value) -> bool {
    !v.is_object() && !v.is_array()
}

// 现行日志先经 log_record 的顶层白名单。这里另收紧复合字段，避免伪造的同名对象夹带请求、配置或头。
fn nested(row: &mut Value) {
    if let Some(items) = row.as_object_mut() {
        items.retain(|key, value| match key.as_str() {
            "retryEvents" => value.as_array_mut().is_some_and(|events| {
                events.truncate(32);
                events.retain_mut(|event| {
                    event.as_object_mut().is_some_and(|fields| {
                        fields
                            .retain(|k, v| matches!(k.as_str(), "reason" | "status") && scalar(v));
                        !fields.is_empty()
                    })
                });
                true
            }),
            "nativeCache" => value.as_object_mut().is_some_and(|cache| {
                cache.retain(|k, v| match k.as_str() {
                    "signals" => v.as_array_mut().is_some_and(|a| {
                        a.retain(Value::is_string);
                        true
                    }),
                    "result" => v.as_object_mut().is_some_and(|result| {
                        result.retain(|k, v| {
                            matches!(
                                k.as_str(),
                                "type" | "reason" | "missedTokens" | "reusableTokens"
                            ) && scalar(v)
                        });
                        true
                    }),
                    "continuity" | "sessionKey" | "diagnostic" | "breakpoint" | "writeTokens"
                    | "previousTier" | "previousTransport" | "previousInput" | "previousCached" => {
                        scalar(v)
                    }
                    _ => false,
                });
                true
            }),
            _ => scalar(value),
        });
    }
    crate::error::redaction::value(row, &[]);
}

pub(super) fn project(bytes: &[u8]) -> Result<Option<Vec<u8>>> {
    let mut batch = Vec::new();
    for (pos, line) in bytes
        .split(|&b| b == b'\n')
        .filter(|l| !l.is_empty())
        .enumerate()
    {
        // 有本程序标头但正文损坏，仍允许用户显式清除，损坏正文不能成为恢复来源。
        let Ok(v) = serde_json::from_slice::<Value>(line) else {
            return Ok(None);
        };
        if pos >= LOG_CAPACITY
            || !v["id"]
                .as_str()
                .is_some_and(|id| !id.is_empty() && id.len() <= 256)
            || !v["createdAt"].is_string()
        {
            return Ok(None);
        }
        if !v["_billingOwner"].is_null() && !v["_billingOwner"].is_i64() {
            return Err(review());
        }
        let row = Db::log_record(&v, v["_billingOwner"].as_i64())?;
        let mut filtered: Value = serde_json::from_str(&row.body)?;
        nested(&mut filtered);
        if filtered["id"] != v["id"] {
            return Err(review());
        }
        serde_json::to_writer(&mut batch, &filtered)?;
        batch.push(b'\n');
        if batch.len() > MAX_BYTES {
            return Err(review());
        }
    }
    Ok((!batch.is_empty()).then_some(batch))
}

fn any_rows(tx: &Transaction<'_>) -> Result<bool> {
    Ok(tx.query_row("SELECT EXISTS(SELECT 1 FROM proxy_logs)", [], |r| r.get(0))?)
}

// 返回新凭据时只提交准备；下一次进入仍用操作开始时的同一份文件快照，不能把新文件当作原件。
pub(super) fn advance(
    tx: &Transaction<'_>,
    core: &Core,
    file: Option<&PendingSnapshot>,
    expected: Option<&Hold>,
) -> Result<Option<Hold>> {
    if read(tx)?.as_ref() != expected {
        return Err(review());
    }
    if let Some(hold) = expected {
        // 空批次是旧版已经清空的决定，不是空槽。不同代先核查，不能用后来文件替换这个决定。
        if file.is_some_and(|f| f.stamp != hold.source) {
            return Err(review());
        }
        // 同一原件只在最终事务撤标：删除或提交失败时原决定随事务回滚，不能再提交一批可恢复内容。
        remove(tx)?;
        #[cfg(test)]
        super::clear_tests::cut("隔离已撤待删库行");
        return Ok(None);
    }
    let Some(file) = file else { return Ok(None) };
    if state(tx, "proxySettings")?["logRequests"] == false {
        return Ok(None);
    }
    let Some(batch) = project(file.bytes.strip_prefix(LOG_HEADER).ok_or_else(review)?)? else {
        return Ok(None);
    };
    if files::pending_snapshot(core)?.is_none_or(|current| current.stamp != file.stamp) {
        return Err(review());
    }
    let witnessed = match origin::classify(tx, &file.bytes) {
        Origin::Known => true,
        Origin::Unknown => false,
        // 文件来自已结束的历史，不能通过一次失败的清空把它重新变成待恢复日志。
        Origin::Cleared => return Ok(None),
    };
    let stamp = seal(&file.stamp, witnessed, &batch);
    tx.execute_batch(TABLE)?;
    tx.execute_batch(FENCE)?;
    tx.execute(
        "INSERT INTO native_log_clear_v1 VALUES(1,?,?,?,?)",
        params![file.stamp, witnessed, batch, stamp],
    )?;
    let prepared = read(tx)?.ok_or_else(review)?;
    if prepared.seal != stamp || prepared.batch.is_none() {
        return Err(review());
    }
    Ok(Some(prepared))
}

// 仅非原位撤销需要重绑。新身份取自刚刚独占发布的描述符，不能根据同名路径认领一个后来者。
fn rebind(c: &Connection, hold: Option<&Hold>, stamp: [u8; 32]) -> Result<()> {
    let Some(hold) = hold else { return Ok(()) };
    let tx = Transaction::new_unchecked(c, TransactionBehavior::Immediate)?;
    if read(&tx)?.as_ref() != Some(hold) {
        return Err(review());
    }
    // 非原位撤销会换文件身份。已清空时只重绑身份，保留原标记，不从文件重新生成批次。
    let checksum = if hold.consumed() {
        consumed_stamp(&stamp)
    } else {
        hold.batch
            .as_deref()
            .map_or(hold.seal, |data| seal(&stamp, hold.witnessed, data))
    };
    if tx.execute(
        "UPDATE native_log_clear_v1 SET source=?,seal=? WHERE slot=1",
        params![stamp, checksum],
    )? != 1
        || read(&tx)?.is_none_or(|row| {
            row.source != stamp
                || row.seal != checksum
                || row.witnessed != hold.witnessed
                || row.batch != hold.batch
        })
    {
        return Err(review());
    }
    tx.commit()?;
    Ok(())
}

pub(super) fn commit(
    c: &Connection,
    tx: Transaction<'_>,
    core: &Core,
    file: Option<&PendingSnapshot>,
    hold: Option<&Hold>,
) -> Result<()> {
    files::clear_pending_snapshot(core, file, || tx.commit(), |stamp| rebind(c, hold, stamp))
}

// 按原次序核对编号、完整归属和正文；不为核对再复制整张历史表。
fn signature(rowid: i64, id: &[u8], body: &[u8]) -> [u8; 32] {
    Sha256::new()
        .chain_update(rowid.to_le_bytes())
        .chain_update((id.len() as u64).to_le_bytes())
        .chain_update(id)
        .chain_update(body)
        .finalize()
        .into()
}

fn contents(tx: &Transaction<'_>) -> Result<Vec<[u8; 32]>> {
    let mut stmt = tx.prepare("SELECT rowid,id,metadata FROM proxy_logs ORDER BY rowid LIMIT ?")?;
    let rows = stmt.query_map([(LOG_CAPACITY + 1) as i64], |r| {
        Ok(signature(
            r.get(0)?,
            r.get_ref(1)?.as_bytes()?,
            r.get_ref(2)?.as_bytes()?,
        ))
    })?;
    let result = rows.collect::<rusqlite::Result<Vec<_>>>()?;
    if result.len() > LOG_CAPACITY {
        return Err(review());
    }
    Ok(result)
}

// 核查和导入共用一次只读判据。新旧记录按完整元数据比较，包括不对外展示的归属。
#[derive(Default)]
struct Plan<'a> {
    count: usize,
    conflict: bool,
    full: bool,
    missing: Vec<(String, &'a str)>,
}

fn plan<'a>(tx: &Transaction<'_>, batch: &'a [u8]) -> Result<Plan<'a>> {
    if project(batch)?.as_deref() != Some(batch) {
        return Err(review());
    }
    let mut result = Plan::default();
    let mut seen = HashMap::new();
    let mut existing = tx.prepare("SELECT metadata FROM proxy_logs WHERE id=?")?;
    for line in batch.split(|&b| b == b'\n').filter(|l| !l.is_empty()) {
        let row: Value = serde_json::from_slice(line)?;
        let key = row["id"].as_str().ok_or_else(review)?;
        let body = std::str::from_utf8(line).map_err(|_| review())?;
        if let Some(previous) = seen.insert(key.to_owned(), body) {
            result.conflict |= previous != body;
            continue;
        }
        if let Some(current) = existing
            .query_row([key], |r| r.get::<_, String>(0))
            .optional()?
        {
            result.conflict |= current != body
                && serde_json::from_str::<Value>(&current).ok().as_ref() != Some(&row);
        } else {
            result.missing.push((key.to_owned(), body));
        }
    }
    result.count = seen.len();
    let n: i64 = tx.query_row("SELECT COUNT(*) FROM proxy_logs", [], |r| r.get(0))?;
    result.full = n + result.missing.len() as i64 > LOG_CAPACITY as i64;
    Ok(result)
}

// 和常规队列不同，隔离恢复宁可暂缓也不裁剪一条原记录。
fn import(tx: &Transaction<'_>, plan: &Plan<'_>) -> Result<()> {
    if plan.conflict || plan.full {
        return Err(review());
    }
    let mut expected = contents(tx)?;
    let mut insert = tx.prepare("INSERT INTO proxy_logs(id,metadata) VALUES(?,?)")?;
    for (key, body) in &plan.missing {
        if insert.execute(params![key, body])? != 1 {
            return Err(review());
        }
        expected.push(signature(
            tx.last_insert_rowid(),
            key.as_bytes(),
            body.as_bytes(),
        ));
        #[cfg(test)]
        super::clear_tests::cut("恢复已插入");
    }
    if contents(tx)? != expected {
        return Err(review());
    }
    Ok(())
}

fn consumed_stamp(source: &[u8; 32]) -> [u8; 32] {
    Sha256::new()
        .chain_update(b"native-log-consumed-v1")
        .chain_update(source)
        .finalize()
        .into()
}

fn consume(tx: &Transaction<'_>, source: [u8; 32]) -> Result<Hold> {
    let seal = consumed_stamp(&source);
    tx.execute_batch(TABLE)?;
    tx.execute_batch(FENCE)?;
    tx.execute(
        "INSERT INTO native_log_clear_v1 VALUES(1,?,0,NULL,?)",
        params![source, seal],
    )?;
    let row = read(tx)?.ok_or_else(review)?;
    if row.source != source || !row.consumed() {
        return Err(review());
    }
    Ok(row)
}

// 仅重试本次尚未成功发布的内存队列。争取写锁时不等待，原库已变则退回原见证的独立暂存。
pub(super) fn retry_memory(
    c: &Connection,
    db: &Db,
    evidence: origin::Evidence,
    bytes: &[u8],
) -> Result<()> {
    let timeout: u32 = c.query_row("PRAGMA busy_timeout", [], |r| r.get(0))?;
    c.busy_timeout(std::time::Duration::ZERO)?;
    let start = Transaction::new_unchecked(c, TransactionBehavior::Immediate);
    c.busy_timeout(std::time::Duration::from_millis(timeout.into()))?;
    let tx = start?;
    if !origin::unchanged(&tx, evidence) || !db.may_publish(&tx)? {
        return Err(review());
    }
    let data = project(bytes.strip_prefix(LOG_HEADER).ok_or_else(review)?)?.ok_or_else(review)?;
    import(&tx, &plan(&tx, &data)?)?;
    tx.commit()?;
    Ok(())
}

pub(super) fn recover_file(c: &Connection, core: &Core, file: &PendingSnapshot) -> Result<()> {
    let bad = || Error::bad("上次退出时暂存的日志格式无效，未覆盖原记录。");
    let data = file.bytes.strip_prefix(LOG_HEADER).ok_or_else(bad)?;
    let tx = Transaction::new_unchecked(c, TransactionBehavior::Immediate)?;
    // 启动读取后可能等过写锁。另一实例已清空或替换暂存时，不把旧副本重新写回。
    if read(&tx)?.is_some() || files::pending_snapshot(core)?.is_none_or(|v| v.stamp != file.stamp)
    {
        return Err(review());
    }
    if state(&tx, "proxySettings")?["logRequests"] == false {
        return Err(review());
    }
    if data.iter().any(|x| *x != b'\n') {
        let batch = project(data)?.ok_or_else(bad)?;
        let checked = plan(&tx, &batch)?;
        if !checked.missing.is_empty() && origin::classify(&tx, &file.bytes) != Origin::Known {
            return Err(review());
        }
        import(&tx, &checked)?;
    }
    // 按编号去重，若提交后意外退出，下次读取也不会重复计算用量。
    // 身份凭据与导入同一事务提交。旧版清空或自然轮转后，主表可能已没有这些编号。
    let hold = consume(&tx, file.stamp)?;
    // 核对和插入可能耗时，提交前最后一次核对原件；提交后的后来文件由收尾阶段独立识别。
    if files::pending_snapshot(core)?.is_none_or(|v| v.stamp != file.stamp) {
        return Err(review());
    }
    #[cfg(test)]
    super::clear_tests::cut("普通导入待提交");
    tx.commit()?;
    #[cfg(test)]
    super::clear_tests::cut("普通导入已提交");
    recover(c, core, &hold)
}

pub(super) fn recover(c: &Connection, core: &Core, hold: &Hold) -> Result<()> {
    let tx = Transaction::new_unchecked(c, TransactionBehavior::Immediate)?;
    if read(&tx)?.as_ref() != Some(hold) {
        return Err(review());
    }
    let file = files::pending_snapshot(core)?;
    if file.as_ref().is_some_and(|f| f.stamp != hold.source) {
        return Err(review());
    }
    if let Some(batch) = &hold.batch {
        if !hold.witnessed || !any_rows(&tx)? {
            return Err(review());
        }
        if state(&tx, "proxySettings")?["logRequests"] == false {
            return Err(review());
        }
        import(&tx, &plan(&tx, batch)?)?;
    } else if file.is_some() && !hold.consumed() {
        // 旧版确认过清空，但原路径还有文件，不能用普通启动导入绕过这条证据。
        return Err(review());
    }
    if read(&tx)?.as_ref() != Some(hold) {
        return Err(review());
    }
    #[cfg(test)]
    super::clear_tests::cut("恢复已核对");
    remove(&tx)?;
    #[cfg(test)]
    super::clear_tests::cut("恢复待提交");
    commit(c, tx, core, file.as_ref(), Some(hold))?;
    #[cfg(test)]
    super::clear_tests::cut("恢复已提交");
    Ok(())
}
