//! 后台写日志与转发分别使用 SQLite 连接。Windows 上即使 WAL 读写锁互不等待，
//! 同一文件的读取仍可能等慢写。写入前先在备用连接准备短读，前台不必等预热。
use super::*;
use std::{mem, ops::Deref, sync::LazyLock};

const HOT: &[&str] = &[
    "proxySettings",
    "networkRouting",
    "directBypass",
    "proxyTakeover",
    "modelRoutes",
    "connectionAggregates",
    "fastMode",
    "phuketSession",
    "nativeCacheProfiles",
    "imagePrompt",
    "settings",
    "codexResumeProxy",
    "antigravityModelBindings",
];
// 小数据按批热页，较大冷数据仅在首次缺失时多给一次预算。超限仍按原路径查库。
const SMALL_ROWS: i64 = 64;
const SMALL_BYTES: i64 = 256 * 1024;
const MAX_ROWS: i64 = 256;
const MAX_BYTES: i64 = 1536 * 1024;

pub(super) fn open(file: &Path) -> rusqlite::Result<Connection> {
    let reader = Connection::open_with_flags(
        file,
        OpenFlags::SQLITE_OPEN_READ_ONLY
            | OpenFlags::SQLITE_OPEN_NO_MUTEX
            | OpenFlags::SQLITE_OPEN_PRIVATE_CACHE,
    )?;
    reader.execute_batch("PRAGMA trusted_schema=OFF; PRAGMA query_only=ON;")?;
    Ok(reader)
}

pub(super) fn version(conn: &Connection) -> rusqlite::Result<i64> {
    conn.prepare_cached("PRAGMA data_version")?
        .query_row([], |r| r.get(0))
}

// 只移动主连接现成的缓存。已借出的供应商仍是原 Arc，未读过的会话不另建明文缓存。
struct View {
    epoch: i64,
    valid: bool,
    cache: HashMap<String, Value>,
    providers: Option<Arc<Vec<Value>>>,
}
pub(super) struct Reader {
    conn: Connection,
    view: Option<View>,
}
impl Deref for Reader {
    type Target = Connection;
    fn deref(&self) -> &Connection {
        &self.conn
    }
}
impl Reader {
    pub(super) fn new(conn: Connection) -> Self {
        Self { conn, view: None }
    }

    fn verified(&mut self) -> Option<&mut View> {
        let view = self.view.as_mut()?;
        // SQLite 可能先释放真实写锁，再从 commit 返回。不能依赖主锁或时间窗口。
        // 只比较同一只读连接自己的版本；一旦变化或校验失败，本批次不再借用。
        if view.valid {
            view.valid =
                self.conn.is_autocommit() && version(&self.conn).is_ok_and(|now| now == view.epoch);
        }
        view.valid.then_some(view)
    }
    pub(super) fn read_state(&mut self, key: &str, defaults: &Value) -> Result<Value> {
        if !self.conn.is_autocommit() {
            return Err(Error::conflict("未能取得最新配置，请稍后重试。"));
        }
        if HOT.contains(&key)
            && let Some(v) = self.verified().and_then(|v| v.cache.get(key))
        {
            return Ok(v.clone());
        }
        Inner::load_state(&self.conn, key, defaults)
    }
    pub(super) fn snapshot(&mut self) -> Result<Arc<Vec<Value>>> {
        if !self.conn.is_autocommit() {
            return Err(Error::conflict("未能取得最新供应商，请稍后重试。"));
        }
        if let Some(p) = self.verified().and_then(|v| v.providers.as_ref()) {
            return Ok(Arc::clone(p));
        }
        let rows = Inner::load_providers(&self.conn)?;
        // 只在真实请求已读取、且读取前后仍是本批同一版本时，把同一 Arc 还给主缓存。
        if let Some(view) = self.verified() {
            view.providers = Some(Arc::clone(&rows));
        }
        Ok(rows)
    }
}

// 三项共同决定一个出口；旧版连续三次 get 可能跨过提交，拼出未获允许的直连。
const POLICY_KEYS: [&str; 3] = ["networkRouting", "directBypass", "proxySettings"];

// 仅在有缺项时调用。用真实 SELECT 钉住读快照再核对本连接的版本，不能只看 BEGIN。
// 如果校验到查询之间发生了提交，丢弃所有旧命中，只在当前快照内补齐，且不回填旧代。
fn complete_policy(
    conn: &mut Connection,
    defaults: &Value,
    fields: &mut [Option<Value>; 3],
    first: usize,
    epoch: Option<i64>,
) -> Result<bool> {
    let tx = conn.transaction()?;
    let read = |i: usize| Inner::load_state(&tx, POLICY_KEYS[i], defaults);
    fields[first] = Some(read(first)?);
    let same = match epoch {
        Some(old) => version(&tx)? == old,
        None => false,
    };
    for (i, field) in fields.iter_mut().enumerate() {
        if i != first && (!same || field.is_none()) {
            *field = Some(read(i)?);
        }
    }
    tx.commit()?;
    Ok(same)
}

impl Db {
    // 只接收无捕获的字段解析函数。解析失败时保持旧的返回与日志开关行为，不执行出口发现。
    pub(crate) fn policy_snapshot<T>(
        &self,
        decode: fn(Value, Value) -> Result<T>,
    ) -> Result<(T, Value)> {
        let mut reader = self.0.reader.lock();
        let mut main = self.0.main.try_lock();
        let (conn, source) = if let Some(db) = main.as_deref_mut() {
            db.refresh()?;
            (&mut db.conn, Some((&db.cache, db.version)))
        } else {
            let valid = reader.verified().is_some();
            let Reader { conn, view } = &mut *reader;
            let borrowed = view.as_ref().filter(|_| valid).map(|v| (&v.cache, v.epoch));
            (conn, borrowed)
        };
        if !conn.is_autocommit() {
            return Err(Error::conflict("未能取得最新配置，请稍后重试。"));
        }
        // 全命中只用上面在同一连接上核过的缓存。只有主连接能回填，借窗不留新副本。
        let mut fields = POLICY_KEYS.map(|key| source.and_then(|(map, _)| map.get(key)).cloned());
        if let Some(first) = fields.iter().position(Option::is_none)
            && complete_policy(
                conn,
                &self.0.defaults,
                &mut fields,
                first,
                source.map(|(_, n)| n),
            )?
            && let Some(db) = main.as_deref_mut()
        {
            for (key, value) in POLICY_KEYS.into_iter().zip(&fields) {
                if !db.cache.contains_key(key)
                    && let Some(v) = value
                {
                    db.cache.insert(key.into(), v.clone());
                }
            }
        }
        drop(main);
        let [Some(routing), Some(bypass), Some(settings)] = fields else {
            return Err(Error::conflict("未能取得完整网络配置。"));
        };
        // 只有库内和内存都明确开启时，原开关发布才是空操作。照常在读许可内核对，
        // 随即释放许可，避免字段解析拖住后台写入。释放后不再发布，后来提交的禁用优先。
        if settings["logRequests"] == true && !self.1.buffer.lock().disabled {
            drop(reader);
            return Ok((decode(routing, bypass)?, settings));
        }
        // 与 get 保持相同的发布顺序：仍持读许可，不持主锁，避免覆盖后提交的禁用。
        let parsed = decode(routing, bypass)?;
        self.update_log_switch(&settings);
        Ok((parsed, settings))
    }
}

pub(super) struct Staging {
    conn: Connection,
    // 只记冷读预算，不含配置值、标识或凭据；永远不用这些标记决定授权或返回值。
    oversized: [bool; HOT.len()],
    large_table: bool,
}
impl Staging {
    pub(super) fn open(file: &Path) -> rusqlite::Result<Self> {
        let conn = open(file)?;
        conn.busy_timeout(Duration::ZERO)?;
        Ok(Self {
            conn,
            oversized: [false; HOT.len()],
            large_table: false,
        })
    }

    fn warm(
        &mut self,
        cache: &HashMap<String, Value>,
        need_providers: bool,
    ) -> rusqlite::Result<i64> {
        let tx = self.conn.transaction()?;
        let epoch = version(&tx)?;
        let mut budget = MAX_BYTES;
        let mut regular = SMALL_BYTES;
        {
            // octet_length 直接作用于表列，先取元数据，避免解码或复制大字段。
            let mut query=tx.prepare_cached(
                "SELECT octet_length(value),CASE WHEN octet_length(value)<=?2 THEN value END FROM kv_state WHERE key=?1"
            )?;
            for (&key, large) in HOT.iter().zip(&mut self.oversized) {
                if cache.contains_key(key) {
                    *large = false;
                    continue;
                }
                let limit = if *large { regular } else { budget };
                let mut rows = query.query(params![key, limit])?;
                if let Some(row) = rows.next()? {
                    let len: i64 = row.get(0)?;
                    *large = len > regular;
                    if len <= limit {
                        budget -= len;
                        regular = (regular - len).max(0);
                    }
                }
            }
        }
        if !need_providers {
            self.large_table = false;
        } else if !self.large_table && budget > 0 {
            // 先利用主键索引判断行数上限。只给实际可能预热的小表统计字段大小。
            let count: i64 = tx
                .prepare_cached(
                    "SELECT count(*) FROM (SELECT id FROM providers ORDER BY id LIMIT ?1)",
                )?
                .query_row([MAX_ROWS + 1], |r| r.get(0))?;
            self.large_table = count > SMALL_ROWS;
            if count <= MAX_ROWS {
                static SIZE: LazyLock<String> = LazyLock::new(|| {
                    let fields = FIELDS
                        .iter()
                        .map(|key| format!("coalesce(octet_length({key}),0)"))
                        .collect::<Vec<_>>()
                        .join("+");
                    format!("SELECT coalesce(sum({fields}),0) FROM providers")
                });
                let bytes: i64 = tx.prepare_cached(&SIZE)?.query_row([], |r| r.get(0))?;
                self.large_table |= bytes > regular;
                if bytes <= budget {
                    static VALUES: LazyLock<String> = LazyLock::new(|| {
                        format!(
                            "SELECT {} FROM providers NOT INDEXED LIMIT ?1",
                            FIELDS.join(",")
                        )
                    });
                    let mut query = tx.prepare_cached(&VALUES)?;
                    let mut rows = query.query([MAX_ROWS])?;
                    while rows.next()?.is_some() {}
                }
            }
        }
        tx.commit()?;
        Ok(epoch)
    }
}

pub(super) struct WriteWindow<'a> {
    db: &'a Db,
    staging: &'a mut Option<Staging>,
    cache: &'a mut HashMap<String, Value>,
    providers: &'a mut Option<Arc<Vec<Value>>>,
    version: &'a mut i64,
    published: bool,
}
impl WriteWindow<'_> {
    pub(super) fn prepare(&mut self, tx: &Connection) -> Result<bool> {
        // 入队时和争取写锁时的状态都可能已经过期。取得 IMMEDIATE 后再确认主库版本和开关。
        let now = version(tx)?;
        if now != *self.version {
            self.cache.clear();
            *self.providers = None;
            *self.version = now;
        }
        if !self.cache.contains_key("proxySettings") {
            self.cache.insert(
                "proxySettings".into(),
                Inner::load_state(tx, "proxySettings", &self.db.0.defaults)?,
            );
        }
        let settings = &self.cache["proxySettings"];
        if settings["logRequests"] == false {
            let _read = self.db.0.reader.lock();
            self.db.update_log_switch(settings);
            return Ok(false);
        }
        // 预热不占前台读锁或入队锁。备用读取失败只放弃优化，不丢日志、不使用旧代。
        if let Some(spare) = self.staging.as_mut()
            && let Ok(epoch) = spare.warm(self.cache, self.providers.is_none())
            && spare.conn.is_autocommit()
        {
            let mut reader = self.db.0.reader.lock();
            mem::swap(&mut reader.conn, &mut spare.conn);
            reader.view = Some(View {
                epoch,
                valid: true,
                cache: mem::take(self.cache),
                providers: self.providers.take(),
            });
            self.published = true;
        }
        Ok(true)
    }
}
impl Drop for WriteWindow<'_> {
    fn drop(&mut self) {
        if self.published
            && let Some(view) = self.db.0.reader.lock().view.take()
        {
            // 退回原主版本，而不是沿用只读连接的校验结果。主连接下一次仍必须 refresh。
            *self.cache = view.cache;
            *self.providers = view.providers;
        }
    }
}
impl Db {
    pub(super) fn write_pending_batch(&self, db: &mut Inner, rows: &[Arc<LogRow>]) -> Result<bool> {
        let Inner {
            conn,
            staging,
            cache,
            providers,
            version,
        } = db;
        let window = WriteWindow {
            db: self,
            staging,
            cache,
            providers,
            version,
            published: false,
        };
        let before = conn.total_changes();
        let result = Self::insert_batch(conn, rows, true, Some(window));
        // 自己的提交不会改变本连接的 data_version。若日志表触发器还写了其他行，
        // 不能假定只新增日志和执行了末尾的容量裁剪。
        let changed = conn.total_changes().saturating_sub(before);
        if changed > 0 && changed != rows.len() as u64 + conn.changes() {
            cache.clear();
            *providers = None;
        }
        result
    }
}

#[cfg(test)]
#[path = "read_window_tests.rs"]
mod tests;
