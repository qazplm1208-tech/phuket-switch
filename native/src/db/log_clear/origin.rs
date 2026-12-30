//! 退出时只读同库的一行见证，不等写锁，也不另存日志、配置或路径。
//! 旧版逐行删除日志时即使随后重建同号同文，最后一行消失的事实也不能被抹掉。
use super::*;
const TABLE: &str = "CREATE TABLE native_log_epoch_v1(\
    slot INTEGER PRIMARY KEY CHECK(slot=1), nonce BLOB NOT NULL CHECK(length(nonce)=16)) STRICT";
const ROTATE: &str = "CREATE TRIGGER native_log_epoch_rotate_v1 AFTER DELETE ON proxy_logs \
    WHEN NOT EXISTS(SELECT 1 FROM proxy_logs) BEGIN UPDATE native_log_epoch_v1 SET nonce=randomblob(16) WHERE slot=1; END";
const PREFIX: &[u8] = b"{\"_nativePendingWitness1\":\"";

#[derive(PartialEq, Eq)]
pub(super) enum Origin {
    Known,
    Unknown,
    Cleared,
}

// 仅在原迁移事务初始化一次。残缺或同名异物不接管，后续恢复按证据不足处理。
fn schema(c: &Connection) -> Result<Option<bool>> {
    let mut stmt=c.prepare(
        "SELECT sql FROM sqlite_schema WHERE name COLLATE NOCASE IN ('native_log_epoch_v1','native_log_epoch_rotate_v1') ORDER BY type"
    )?;
    let mut rows = stmt.query([])?;
    let Some(table) = rows.next()? else {
        return Ok(None);
    };
    Ok(Some(
        table.get_ref(0)?.as_str().ok() == Some(TABLE)
            && rows.next()?.and_then(|r| r.get_ref(0).ok()?.as_str().ok()) == Some(ROTATE)
            && rows.next()?.is_none(),
    ))
}

pub(in crate::db) fn install(tx: &Transaction<'_>) -> Result<()> {
    if schema(tx)?.is_none() {
        tx.execute_batch(TABLE)?;
        tx.execute(
            "INSERT INTO native_log_epoch_v1 VALUES(1,randomblob(16))",
            [],
        )?;
        tx.execute_batch(ROTATE)?;
    }
    Ok(())
}

// 代次与最新一行来自同一条语句。没有原库行时无法区分旧版对空表清空与什么都没做。
fn witness(c: &Connection) -> Result<([u8; 16], Option<[u8; 32]>)> {
    if schema(c)? != Some(true) {
        return Err(review());
    }
    Ok(c.query_row(
        "SELECT e.nonce,p.rowid,p.id,p.metadata FROM native_log_epoch_v1 e
        LEFT JOIN proxy_logs p ON p.rowid=(SELECT MAX(rowid) FROM proxy_logs) WHERE e.slot=1",
        [],
        |r| {
            let rowid: Option<i64> = r.get(1)?;
            let anchor = match rowid {
                None => None,
                Some(id) => Some(signature(
                    id,
                    r.get_ref(2)?.as_bytes()?,
                    r.get_ref(3)?.as_bytes()?,
                )),
            };
            Ok((r.get(0)?, anchor))
        },
    )?)
}

fn digest(nonce: &[u8; 16], row: &[u8; 32], tail: &[u8]) -> [u8; 32] {
    Sha256::new()
        .chain_update(b"native-pending-witness-v1")
        .chain_update(nonce)
        .chain_update(row)
        .chain_update(tail)
        .finalize()
        .into()
}

// 首次退出时固定库代次和末行，不在重试时用更新的历史为旧队列重新背书。
pub(in crate::db) type Evidence = Option<([u8; 16], Option<[u8; 32]>)>;

pub(in crate::db) fn capture(c: &Connection) -> Result<Evidence> {
    let timeout: u32 = c.query_row("PRAGMA busy_timeout", [], |r| r.get(0))?;
    c.busy_timeout(std::time::Duration::ZERO)?;
    let evidence = witness(c);
    c.busy_timeout(std::time::Duration::from_millis(timeout.into()))?;
    Ok(evidence.ok())
}

pub(super) fn unchanged(c: &Connection, original: Evidence) -> bool {
    original.is_some() && witness(c).ok() == original
}

#[cfg(test)]
pub(in crate::db) fn attach(c: &Connection, data: &mut Vec<u8>) -> Result<()> {
    tag(capture(c)?, data)
}

// 保留原标头、行数和每行合法 JSON。旧内核按白名单忽略首行的扩展字段。
pub(in crate::db) fn tag(evidence: Evidence, data: &mut Vec<u8>) -> Result<()> {
    let Some(tail) = data
        .strip_prefix(LOG_HEADER)
        .and_then(|b| b.strip_prefix(b"{"))
    else {
        return Err(review());
    };
    // 无法取证仍须保住已经过滤的退出队列，不能误判为肯定未导入。
    let Some((nonce, Some(row))) = evidence else {
        return Ok(());
    };
    let hash = digest(&nonce, &row, tail);
    let tag = format!(
        "{}{}{}\",",
        hex::encode(nonce),
        hex::encode(row),
        hex::encode(hash)
    );
    if data.len() + PREFIX.len() - 1 + tag.len() <= MAX_BYTES {
        let offset = LOG_HEADER.len() + 1;
        data.splice(
            offset..offset,
            PREFIX[1..].iter().copied().chain(tag.bytes()),
        );
    }
    Ok(())
}

pub(super) fn classify(c: &Connection, bytes: &[u8]) -> Origin {
    let Some(raw) = bytes
        .strip_prefix(LOG_HEADER)
        .and_then(|b| b.strip_prefix(PREFIX))
    else {
        return Origin::Unknown;
    };
    let Some((encoded, suffix)) = raw.split_at_checked(160) else {
        return Origin::Unknown;
    };
    let Some(tail) = suffix.strip_prefix(b"\",") else {
        return Origin::Unknown;
    };
    let mut fields = [0u8; 80];
    if hex::decode_to_slice(encoded, &mut fields).is_err() {
        return Origin::Unknown;
    }
    let (nonce, rest) = fields.split_first_chunk::<16>().expect("代次为固定长度");
    let (row, checksum) = rest.split_first_chunk::<32>().expect("行摘要为固定长度");
    if checksum != digest(nonce, row, tail) {
        return Origin::Unknown;
    }
    match witness(c) {
        Ok((current, _)) if current != *nonce => Origin::Cleared,
        Ok((_, Some(last))) if last == *row => Origin::Known,
        _ => Origin::Unknown,
    }
}
