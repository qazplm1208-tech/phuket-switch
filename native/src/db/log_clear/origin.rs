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

// 与原末行见证分域。只用本库文件身份核对侧记归属，不写入路径或原始代次。
const LIMIT_PREFIX: &[u8] = b"{\"_nativePendingLimit1\":\"";

#[derive(Clone, Copy)]
pub(in crate::db) enum Publication {
    Original(Evidence),
    Limit([u8; 32], [u8; 32]),
}

// 身份字段与暂存原件核验一致。创建时刻仅作文件标识的一部分，不比较先后。
fn scope(c: &Connection) -> Option<[u8; 32]> {
    // 路径只用于定位已打开的主库；不按路径、修改时间或批次日期判等。
    let path = std::path::Path::new(c.path()?);
    if !path.is_absolute() {
        return None;
    }
    let mut hash = Sha256::new().chain_update(b"pending-limit-store-v1");
    #[cfg(windows)]
    {
        use std::os::windows::{fs::OpenOptionsExt, io::AsRawHandle};
        use windows_sys::Win32::Storage::FileSystem::{
            BY_HANDLE_FILE_INFORMATION, FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_REPARSE_POINT,
            FILE_FLAG_OPEN_REPARSE_POINT, GetFileInformationByHandle,
        };
        // 仅查询已打开数据库的文件标识，不读取库页，不跟随链接。
        let file = std::fs::OpenOptions::new()
            .access_mode(0)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
            .open(path)
            .ok()?;
        let mut meta = BY_HANDLE_FILE_INFORMATION::default();
        // 文件句柄和输出结构在这次同步查询期间始终有效。
        if unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut meta) } == 0
            || meta.nNumberOfLinks != 1
            || meta.dwFileAttributes & (FILE_ATTRIBUTE_DIRECTORY | FILE_ATTRIBUTE_REPARSE_POINT)
                != 0
            || (meta.nFileIndexHigh == 0 && meta.nFileIndexLow == 0)
        {
            return None;
        }
        for part in [
            meta.dwVolumeSerialNumber,
            meta.nFileIndexHigh,
            meta.nFileIndexLow,
            meta.ftCreationTime.dwHighDateTime,
            meta.ftCreationTime.dwLowDateTime,
        ] {
            hash.update(part.to_le_bytes());
        }
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        // 不另外打开再关闭数据库描述符，避免干扰进程持有的 SQLite 文件锁。
        let meta = std::fs::symlink_metadata(path).ok()?;
        if !meta.is_file() || meta.nlink() != 1 || meta.ino() == 0 {
            return None;
        }
        hash.update(meta.dev().to_le_bytes());
        hash.update(meta.ino().to_le_bytes());
        if let Ok(time) = meta.created()
            && let Ok(age) = time.duration_since(std::time::UNIX_EPOCH)
        {
            hash.update(age.as_nanos().to_le_bytes());
        }
    }
    Some(hash.finalize().into())
}

fn epoch_hash(epoch: [u8; 16]) -> [u8; 32] {
    Sha256::new()
        .chain_update(b"pending-limit-epoch-v1")
        .chain_update(epoch)
        .finalize()
        .into()
}
fn limit_seal(db: &[u8; 32], epoch: &[u8; 32], tail: &[u8]) -> [u8; 32] {
    Sha256::new()
        .chain_update(b"pending-limit-batch-v1")
        .chain_update(db)
        .chain_update(epoch)
        .chain_update(tail)
        .finalize()
        .into()
}

impl Publication {
    pub(in crate::db) fn new(c: &Connection, evidence: Evidence, frozen: Option<[u8; 16]>) -> Self {
        // 先前的完整见证不能换成停机时的后来行；只有缺见证才使用独立失效标记。
        if !matches!(evidence, Some((_, Some(_))))
            && let Some(epoch) = evidence.map(|v| v.0).or(frozen)
            && let Some(db) = scope(c)
        {
            return Self::Limit(db, epoch_hash(epoch));
        }
        Self::Original(evidence)
    }
    pub(in crate::db) fn tag(self, data: &mut Vec<u8>) -> Result<()> {
        match self {
            Self::Original(value) => tag(value, data),
            Self::Limit(db, epoch) => {
                // 不能为了侧记多占一条或超限；放不下时仍只供人工核查。
                if data.len().saturating_add(LIMIT_PREFIX.len() - 1 + 128 + 2) > MAX_BYTES {
                    return Ok(());
                }
                let tail = data
                    .strip_prefix(LOG_HEADER)
                    .and_then(|b| b.strip_prefix(b"{"))
                    .ok_or_else(review)?;
                let seal = limit_seal(&db, &epoch, tail);
                let extra = format!("{}{}\",", hex::encode(epoch), hex::encode(seal));
                let offset = LOG_HEADER.len() + 1;
                data.splice(
                    offset..offset,
                    LIMIT_PREFIX[1..].iter().copied().chain(extra.bytes()),
                );
                Ok(())
            }
        }
    }
}

// 只允许 Unknown → Cleared；同代、校验失败、缺少库身份时一律不授予恢复权限。
fn expired(c: &Connection, raw: &[u8]) -> Option<bool> {
    let (encoded, suffix) = raw.split_at_checked(128)?;
    let tail = suffix.strip_prefix(b"\",")?;
    let mut fields = [0u8; 64];
    hex::decode_to_slice(encoded, &mut fields).ok()?;
    let (epoch, seal) = fields.split_first_chunk::<32>()?;
    if encoded.iter().any(u8::is_ascii_uppercase) || schema(c).ok()? != Some(true) {
        return None;
    }
    // 只取这次事务内的代次，不读后写行。仅在代次不同后核对文件身份和完整批次。
    let current = c
        .query_row(
            "SELECT nonce FROM main.native_log_epoch_v1 WHERE slot=1",
            [],
            |r| r.get(0),
        )
        .ok()?;
    Some(*epoch != epoch_hash(current) && seal == limit_seal(&scope(c)?, epoch, tail))
}

pub(super) fn classify(c: &Connection, bytes: &[u8]) -> Origin {
    if let Some(raw) = bytes
        .strip_prefix(LOG_HEADER)
        .and_then(|b| b.strip_prefix(LIMIT_PREFIX))
    {
        return if expired(c, raw) == Some(true) {
            Origin::Cleared
        } else {
            Origin::Unknown
        };
    }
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

#[cfg(test)]
#[path = "origin_tests.rs"]
mod tests;
