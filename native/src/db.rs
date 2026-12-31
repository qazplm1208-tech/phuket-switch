//! 兼容 1.x 的 SQLite 布局。状态和供应商在本进程缓存，外部写入以 data_version 失效。
use crate::{Error, Result, canonical, id, mask, now};
use log_clear::extra;
use parking_lot::Mutex;
use rusqlite::{
    Connection, OpenFlags, params, params_from_iter,
    types::{Value as Sql, ValueRef},
};
use serde_json::{Value, json};
use std::{
    collections::{HashMap, VecDeque},
    path::Path,
    sync::Arc,
    time::{Duration, Instant},
};

const FIELDS: &[&str] = &[
    "id",
    "appType",
    "name",
    "protocol",
    "baseUrl",
    "apiKey",
    "maskedKey",
    "phuketGroupId",
    "phuketGroupName",
    "phuketPlatform",
    "rateMultiplier",
    "model",
    "claudeModelMap",
    "codexFastConfig",
    "availableModels",
    "isCurrent",
    "inFailoverQueue",
    "priority",
    "notes",
    "lastLatencyMs",
    "lastTestedAt",
    "lastTestOk",
    "createdAt",
    "updatedAt",
];
const SCHEMA: &str = r#"
PRAGMA busy_timeout=5000;
PRAGMA journal_mode=WAL;
PRAGMA synchronous=FULL;
PRAGMA foreign_keys=ON;
PRAGMA trusted_schema=OFF;
CREATE TABLE IF NOT EXISTS providers (
 id TEXT PRIMARY KEY, appType TEXT NOT NULL, name TEXT NOT NULL, protocol TEXT NOT NULL,
 baseUrl TEXT NOT NULL, apiKey TEXT NOT NULL, maskedKey TEXT,
 phuketGroupId INTEGER, phuketGroupName TEXT, phuketPlatform TEXT, rateMultiplier REAL,
 model TEXT, claudeModelMap TEXT, codexFastConfig TEXT, availableModels TEXT,
 isCurrent INTEGER NOT NULL, inFailoverQueue INTEGER NOT NULL, priority INTEGER NOT NULL,
 notes TEXT, lastLatencyMs INTEGER, lastTestedAt TEXT, lastTestOk INTEGER,
 createdAt TEXT NOT NULL, updatedAt TEXT NOT NULL);
CREATE UNIQUE INDEX IF NOT EXISTS one_current ON providers(appType) WHERE isCurrent=1;
CREATE TABLE IF NOT EXISTS kv_state (key TEXT PRIMARY KEY, value TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS proxy_logs (id TEXT NOT NULL UNIQUE, metadata TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS prompts (id TEXT PRIMARY KEY, name TEXT NOT NULL, appType TEXT NOT NULL, content TEXT NOT NULL, enabled INTEGER NOT NULL);
CREATE TABLE IF NOT EXISTS backups (id TEXT PRIMARY KEY, appType TEXT NOT NULL, createdAt TEXT NOT NULL, reason TEXT NOT NULL, files TEXT NOT NULL);
"#;
pub(crate) const LOG_CAPACITY: usize = 1_000;
const LOG_HEADER: &[u8] = b"{\"phuketSwitchPendingLogs\":1}\n";

pub fn fast_defaults() -> Value {
    json!({"enabled":true,"serviceTier":"priority","speedMode":"fast","ultraFastProviderId":null,
        "astraOnlyProviderId":null,"vipAstraOnlyProviderId":null,"routeAstraToOnlyAstra":false,"respectClientServiceTier":false,
        "catalogSpeedVariants":true,"strategy":"tier_only","injectCodexCatalogFast":true,
        "fastModelMap":{"gpt-6-astra":"gpt-6-astra-fast","gpt-6.1-sol":"gpt-6.1-sol-fast"}})
}
fn defaults() -> Value {
    json!({
        "networkRouting":{"mode":"inherit","allowDirect":false,"allowProxy":false,"proxyId":null},
        "modelRoutes":[], "connectionAggregates":{}, "fastMode":fast_defaults(),
        "settings":{"theme":"system","language":"zh-CN","backupBeforeSwitch":true,"autoCheckUpdates":true,"autoSilentUpdate":true,"seenTutorialVersion":"","defaultGptFastConfig":fast_defaults()},
        "directBypass":{"enabled":false,"mode":"physical-nic","interfaceName":"","dnsServers":[]},
        "directDownload":{"enabled":false,"mode":"physical-nic","interfaceName":"","dnsServers":[],"connections":4,"retries":5,"maxRate":"","resume":true,"enableTorrent":true,
            "targets":{"codex":false,"claude-code":false,"gemini-cli":false,"antigravity":false,"deepseek-harness":false,"windsurf":false,"opencode":false,"cline":false}},
        "proxySettings":{"host":"127.0.0.1","port":15722,"failoverEnabled":true,"autoRetryCount":2,
            "requestTimeoutMs":300000,"logRequests":true,"openaiWebSocket":false,"mediaBridgeEnabled":true,"mediaAllowedRoots":[],"videoBridgeMode":"client"},
        "nativeCacheProfiles":[],
        "proxyTakeover":{"claude":false,"codex":false,"gpt-native":false,"claude-desktop":false,"gemini":false,"antigravity":false,"deepseek-harness":false},
        "phuketSession":null, "proxyOriginalConfigs":{}, "antigravityModelBindings":{},
        "codexIncludeRoutedModels":false,"codexCatalogRouteSlugs":[],"codexResumeProxy":false,"codexOfficialDefaults":null,"codexThreadCopies":[],
        "imagePrompt":{"enabled":false,"codexNative":false,"groupId":32,"groupName":"生图-image","baseUrl":"https://ai.pukitcore.com/v1","defaultModel":"gpt-image-2","models":[],"keyId":null,"keyName":"","apiKey":"","maskedKey":"","targets":{"codex":true,"claude":false},"updatedAt":null},
        "aiAssistant":{"source":"auto-deepseek","providerId":null,"groupId":127,"groupName":"Deepseek-1017","protocol":"openai-responses","wireApi":"auto","baseUrl":"https://ai.pukitcore.com/v1",
            "model":"deepseek-v4.1-flash","keyId":null,"keyName":"","apiKey":"","maskedKey":"","hasKey":false,"updatedAt":null}
    })
}
pub fn ensure_dir(dir: &Path) -> Result<()> {
    if !dir.is_absolute() {
        return Err(Error::bad("需要绝对的数据目录。"));
    }
    guarded(dir)?;
    let mut dirs = std::fs::DirBuilder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        dirs.mode(0o700);
    }
    dirs.recursive(true).create(dir)?;
    guarded(dir)
}
fn guarded(dir: &Path) -> Result<()> {
    let is_forbidden = |p: &Path| {
        p.components()
            .any(|part| part.as_os_str().eq_ignore_ascii_case(".cc-switch"))
    };
    let real = dir
        .ancestors()
        .find(|p| p.exists())
        .ok_or_else(|| Error::bad("找不到数据目录。"))?
        .canonicalize()?;
    if is_forbidden(dir) || is_forbidden(&real) {
        return Err(Error::conflict("CC Switch 的数据仅可读取。"));
    }
    for suffix in ["", "-wal", "-shm", "-journal"] {
        let file = dir.join(format!("phuket-switch.db{suffix}"));
        if let Ok(m) = std::fs::symlink_metadata(file) {
            if !m.is_file() || m.is_symlink() {
                return Err(Error::conflict("数据库路径指向链接或非常规文件。"));
            }
            #[cfg(unix)]
            {
                use std::os::unix::fs::MetadataExt;
                if m.nlink() != 1 {
                    return Err(Error::conflict("数据库文件不是独立文件。"));
                }
            }
        }
    }
    Ok(())
}
fn write(c: &Connection, key: &str, val: &Value) -> Result<()> {
    c.prepare_cached("INSERT INTO kv_state(key,value) VALUES(?1,?2) ON CONFLICT(key) DO UPDATE SET value=excluded.value")?.execute(params![key,serde_json::to_string(val)?])?;
    Ok(())
}
fn state(c: &Connection, key: &str) -> Result<Value> {
    let raw: String = c
        .prepare_cached("SELECT value FROM kv_state WHERE key=?")?
        .query_row([key], |row| row.get(0))?;
    let value = serde_json::from_str(&raw)
        .map_err(|_| Error::conflict("本地配置数据格式有误，请先恢复备份。"))?;
    Ok(value)
}
fn migrate(c: &Connection, def: &Value) -> Result<()> {
    for (key, v) in def.as_object().unwrap() {
        c.prepare_cached("INSERT OR IGNORE INTO kv_state VALUES(?,?)")?
            .execute(params![key, v.to_string()])?;
    }
    if c.execute(
        "INSERT OR IGNORE INTO kv_state VALUES('proxyIdleTimeoutMigrated','true')",
        [],
    )? != 0
    {
        let mut s = state(c, "proxySettings")?;
        if s["requestTimeoutMs"] == 60_000 {
            s["requestTimeoutMs"] = json!(300_000);
            write(c, "proxySettings", &s)?;
        }
    }
    c.execute_batch("UPDATE providers SET isCurrent=0 WHERE appType='claude-desktop' AND isCurrent=1 AND EXISTS(SELECT 1 FROM providers WHERE appType='claude' AND isCurrent=1);
        UPDATE providers SET appType='claude' WHERE appType='claude-desktop';
        UPDATE prompts SET enabled=0 WHERE appType='claude-desktop' AND EXISTS(SELECT 1 FROM prompts WHERE appType='claude' AND enabled=1);
        UPDATE prompts SET appType='claude' WHERE appType='claude-desktop';")?;
    let mut t = state(c, "proxyTakeover")?;
    if t["claude-desktop"] == true {
        t["claude"] = json!(true);
        t["claude-desktop"] = json!(false);
        write(c, "proxyTakeover", &t)?;
    }
    let mut original = state(c, "proxyOriginalConfigs")?;
    if let Some(map) = original.as_object_mut()
        && let Some(old) = map.remove("claude-desktop")
    {
        map.entry("claude").or_insert(old);
        write(c, "proxyOriginalConfigs", &original)?;
    }
    let mut routes = state(c, "modelRoutes")?;
    if let Some(list) = routes.as_array_mut()
        && list.iter().any(|it| it["sourceClient"] == "claude-desktop")
    {
        let mut names: std::collections::HashSet<String> = list
            .iter()
            .filter(|v| v["sourceClient"] == "claude")
            .map(|r| r["sourceModel"].to_string())
            .collect();
        list.retain_mut(|entry| {
            if entry["sourceClient"] != "claude-desktop" {
                return true;
            }
            entry["sourceClient"] = json!("claude");
            names.insert(entry["sourceModel"].to_string())
        });
        write(c, "modelRoutes", &routes)?;
    }
    fn updated(url: &str) -> Option<String> {
        let mut parsed = url::Url::parse(url).ok()?;
        if parsed.origin().ascii_serialization() != "https://ai.phuketcore.com"
            || !parsed.username().is_empty()
            || parsed.password().is_some()
        {
            return None;
        }
        parsed.set_host(Some("ai.pukitcore.com")).ok()?;
        Some(if parsed.path() == "/" && !url.ends_with('/') {
            parsed.to_string().trim_end_matches('/').into()
        } else {
            parsed.into()
        })
    }
    let mut stmt = c.prepare("SELECT id,baseUrl FROM providers")?;
    let mut rows = stmt.query([])?;
    while let Some(row) = rows.next()? {
        if let Some(url) = updated(row.get_ref(1)?.as_str().unwrap_or_default()) {
            c.execute(
                "UPDATE providers SET baseUrl=? WHERE id=?",
                params![url, row.get::<_, String>(0)?],
            )?;
        }
    }
    for key in ["imagePrompt", "aiAssistant"] {
        let mut x = state(c, key)?;
        if let Some(url) = x["baseUrl"].as_str().and_then(updated) {
            x["baseUrl"] = json!(url);
            write(c, key, &x)?;
        }
    }
    Ok(())
}

// 先释放只读句柄，再由原来的读写连接完成最后一次 WAL 收尾。
struct Connections {
    reader: Mutex<read_window::Reader>,
    main: Mutex<Inner>,
    defaults: Value,
}
impl Connections {
    fn lock(&self) -> parking_lot::MutexGuard<'_, Inner> {
        self.main.lock()
    }
}

struct Inner {
    staging: Option<read_window::Staging>,
    conn: Connection,
    version: i64,
    cache: HashMap<String, Value>,
    providers: Option<Arc<Vec<Value>>>,
}
impl Inner {
    fn refresh(&mut self) -> Result<()> {
        let version = read_window::version(&self.conn)?;
        if version != self.version {
            self.version = version;
            self.cache.clear();
            self.providers = None;
        }
        Ok(())
    }
    fn read_state(&mut self, key: &str, defaults: &Value) -> Result<Value> {
        if let Some(v) = self.cache.get(key) {
            return Ok(v.clone());
        }
        let v = Self::load_state(&self.conn, key, defaults)?;
        self.cache.insert(key.into(), v.clone());
        Ok(v)
    }
    fn load_state(conn: &Connection, key: &str, defaults: &Value) -> Result<Value> {
        let mut v = state(conn, key)?;
        if matches!(
            key,
            "settings"
                | "proxySettings"
                | "proxyTakeover"
                | "imagePrompt"
                | "aiAssistant"
                | "directDownload"
                | "networkRouting"
        ) && let Some(default) = defaults[key].as_object()
            && let Some(o) = v.as_object_mut()
        {
            for (k, d) in default {
                if k == "targets"
                    && let Some(t) = o.get_mut(k).and_then(Value::as_object_mut)
                    && let Some(d) = d.as_object()
                {
                    for (n, v) in d {
                        t.entry(n.to_owned()).or_insert_with(|| v.clone());
                    }
                } else {
                    o.entry(k.to_owned()).or_insert_with(|| d.clone());
                }
            }
        }
        Ok(v)
    }
    fn snapshot(&mut self) -> Result<Arc<Vec<Value>>> {
        if let Some(rows) = &self.providers {
            return Ok(rows.clone());
        }
        let rows = Self::load_providers(&self.conn)?;
        self.providers = Some(rows.clone());
        Ok(rows)
    }
    fn load_providers(conn: &Connection) -> Result<Arc<Vec<Value>>> {
        let mut stmt =
            conn.prepare_cached("SELECT * FROM providers ORDER BY priority,createdAt,rowid")?;
        let mut cursor = stmt.query([])?;
        let mut data = Vec::new();
        while let Some(r) = cursor.next()? {
            data.push(decode(r)?)
        }
        Ok(Arc::new(data))
    }
}
// 两种授权不互用，只借用原有的队首分配位置，不扩大每条日志。
enum Permission {
    Retry(retry_live::Ticket),
    First(log_boundary::Observation),
}
// 终帧交给 HTTP 层时只排队，避免在 Tokio 网络线程上等 SQLite 写锁。
// 只暂存已脱敏的元数据，容量与持久化日志相同，按请求结束顺序提交。
struct LogRow {
    id: String,
    body: String,
    permit: Option<Box<Permission>>,
    gate: Option<log_boundary::Gate>,
}

#[derive(Default)]
struct LogBuffer {
    boundary: log_boundary::Boundary,
    // 只用于排除后来已清空的拒写批，不允许凭它恢复或重新背书。
    refusal_seen: Option<[u8; 16]>,
    pending: VecDeque<Arc<LogRow>>,
    // 提交被拒的行不参与公开页和计费。与待写队列共用 1,000 行上限。
    unsaved: VecDeque<Arc<LogRow>>,
    // 只缓存不可变内存行的过滤进度；库内编号和归属不能用它作背书。
    projected: usize,
    retry: bool,
    parked: bool,
    exit_evidence: Option<log_clear::origin::Evidence>,
    active: bool,
    disabled: bool,
    closing: bool,
    waiting: Option<Instant>,
    failed: usize,
    recovery_failed: bool,
}
#[derive(Default)]
struct LogQueue {
    snapshot_key: std::sync::OnceLock<[u8; 32]>,
    buffer: Mutex<LogBuffer>,
    idle: tokio::sync::Notify,
}
#[derive(Clone)]
pub struct Db(Arc<Connections>, Arc<LogQueue>);
fn decode(row: &rusqlite::Row<'_>) -> Result<Value> {
    let mut p = Value::Object(Default::default());
    for &key in FIELDS {
        p[key] = match row.get_ref(key)? {
            ValueRef::Null => continue,
            ValueRef::Integer(v)
                if matches!(key, "isCurrent" | "inFailoverQueue" | "lastTestOk") =>
            {
                Value::Bool(v != 0)
            }
            ValueRef::Integer(v) => Value::from(v),
            ValueRef::Real(v) => Value::from(v),
            ValueRef::Text(v)
                if matches!(
                    key,
                    "availableModels" | "codexFastConfig" | "claudeModelMap"
                ) =>
            {
                serde_json::from_slice(v)?
            }
            ValueRef::Text(v) => Value::String(String::from_utf8_lossy(v).into_owned()),
            ValueRef::Blob(_) => return Err(Error::conflict("供应商数据格式有误。")),
        }
    }
    Ok(p)
}
fn sql(v: &Value) -> Sql {
    match v {
        Value::Null => Sql::Null,
        Value::String(s) => Sql::Text(s.clone()),
        Value::Bool(b) => Sql::Integer(i64::from(*b)),
        Value::Number(n) => n
            .as_i64()
            .map(Sql::Integer)
            .unwrap_or_else(|| Sql::Real(n.as_f64().unwrap_or_default())),
        _ => Sql::Text(v.to_string()),
    }
}
pub fn provider_view(p: &Value) -> Value {
    let mut v = p.clone();
    if let Some(o) = v.as_object_mut()
        && let Some(key) = o.remove("apiKey")
    {
        o.insert(
            "maskedKey".into(),
            json!(mask(key.as_str().unwrap_or_default())),
        );
    }
    v
}
fn one(conn: &Connection, id: &str) -> Result<Value> {
    let mut stmt = conn.prepare_cached("SELECT * FROM providers WHERE id=?")?;
    let mut rows = stmt.query([id])?;
    let row = rows
        .next()?
        .ok_or_else(|| Error::missing("供应商不存在。"))?;
    decode(row)
}
fn update(conn: &Connection, pid: &str, patch: &Value) -> Result<Value> {
    let mut p = one(conn, pid)?;
    for &k in FIELDS {
        if matches!(k, "id" | "appType" | "createdAt" | "isCurrent") {
            continue;
        }
        if let Some(v) = patch.get(k) {
            p[k] = v.clone();
        }
    }
    if patch.get("phuketGroupId") == Some(&Value::Null) {
        for k in ["phuketGroupName", "phuketPlatform", "rateMultiplier"] {
            p[k] = Value::Null;
        }
    }
    p["maskedKey"] = json!(mask(p["apiKey"].as_str().unwrap_or_default()));
    p["updatedAt"] = json!(now());
    let keys = &FIELDS[2..];
    let fields = keys
        .iter()
        .map(|k| format!("{k}=?"))
        .collect::<Vec<_>>()
        .join(",");
    let args = keys
        .iter()
        .map(|&key| sql(&p[key]))
        .chain([Sql::Text(pid.to_owned())]);
    conn.prepare_cached(&format!("UPDATE providers SET {fields} WHERE id=?"))?
        .execute(params_from_iter(args))?;
    one(conn, pid)
}
fn select_current(tx: &Connection, app: &str, id: &str) -> Result<()> {
    if one(tx, id)?["appType"] != app {
        return Err(Error::conflict("该供应商不属于此客户端。"));
    }
    let stamp = now();
    tx.execute(
        "UPDATE providers SET isCurrent=0, updatedAt=? WHERE appType=? AND isCurrent=1",
        params![stamp, app],
    )?;
    tx.execute(
        "UPDATE providers SET isCurrent=1, updatedAt=? WHERE id=?",
        params![stamp, id],
    )?;
    Ok(())
}

/// 只连接已保存的客户端与供应商；不从快照创建、替换或返回密钥。
pub(crate) struct RestoredProvider {
    pub app: String,
    pub id: String,
    pub fast: Option<Value>,
}

/// 每个受影响客户端独立保存选择。None 表示还原的内容没有可以勾选的预设。
pub(crate) struct PromptSelection {
    pub app: String,
    pub id: Option<String>,
}

fn scrub_log_error(error: &mut Value) {
    if let Value::String(text) = error {
        crate::error::redaction::message(text);
    } else {
        crate::error::redaction::value(error, &[]);
    }
}

mod stream_flags;

// 写入时核对原始条目，读取时核对清洗前的返回副本，不能先删掉矛盾字段再认定建连失败。
fn project_connect_stage(row: &mut Value, source: Option<&Value>) {
    use crate::diagnostics::insights::{CONNECT_FAILED_LOG, GatewayFailure, Reading};
    let raw = source.unwrap_or(row);
    if raw["failureStage"] != "connect_failed" {
        return;
    }
    if matches!(
        Reading::new(raw).gateway_failure(),
        Some(GatewayFailure::ConnectFailed)
    ) {
        row["failureStage"] = json!("connect_failed");
        row["error"] = json!(CONNECT_FAILED_LOG);
    } else if let Some(fields) = row.as_object_mut() {
        fields.remove("failureStage");
        // 不回显伪造的错误，也不能把原来带错误的 HTTP 200 洗成成功。
        if let Some(error) = fields.get_mut("error")
            && !error.is_null()
            && error != ""
        {
            *error = json!("代理请求异常。");
        }
    }
}

fn read_log(raw: &str) -> Result<(Option<i64>, Value)> {
    let mut log: Value = serde_json::from_str(raw)?;
    let obj = log
        .as_object_mut()
        .ok_or_else(|| Error::bad("请求日志序列化格式有误。"))?;
    let owner = obj.remove("_billingOwner").and_then(|v| v.as_i64());
    for key in ["previousStatus", "guardRemainingMs", "guardReason"] {
        obj.remove(key);
    }
    if matches!(
        obj.get("outcome").and_then(Value::as_str),
        Some("duplicate" | "rate_limited")
    ) {
        obj.insert("outcome".into(), json!("not_sent"));
        obj.insert("attempts".into(), json!(0));
        for key in ["error", "retryBlocked", "retryAfterMs"] {
            obj.remove(key);
        }
    }
    // 旧版文件日志只有 files: 前缀。保留历史状态码，但不要将它当成模型推理。
    if !obj.contains_key("inference")
        && obj.get("model").and_then(Value::as_str).is_some_and(|m| {
            matches!(
                m,
                "files:list" | "files:get" | "files:content" | "files:upload" | "files:delete"
            )
        })
    {
        obj.insert("inference".into(), Value::Bool(false));
    }
    // 历史库和待写队列共用出口；只处理返回副本，不更改原始记录或计费归属。
    if let Some(error) = obj.get_mut("error") {
        scrub_log_error(error);
    }
    project_connect_stage(&mut log, None);
    stream_flags::sanitize(&mut log);
    Ok((owner, log))
}

// 只在一次查询期间持有合并结果。不在后端另存原文、解析树或上一次返回值。
struct LogPage {
    rows: Vec<String>,
    total: usize,
    recovery_failed: bool,
    failed: usize,
    waiting: usize,
}

impl LogPage {
    // 使用实例内随机密钥，修订标记不包含可读编号，也不能跨库或重启复用。
    fn revision(&self, key: &[u8; 32]) -> String {
        use hmac::{Hmac, Mac};
        let mut mac = Hmac::<sha2::Sha256>::new_from_slice(key).expect("快照密钥长度固定");
        mac.update(b"logs-snapshot-v1");
        for value in [
            self.total,
            self.rows.len(),
            usize::from(self.recovery_failed),
            self.failed,
            self.waiting,
        ] {
            mac.update(&(value as u64).to_le_bytes());
        }
        // 逐行带长度输入，顺序和行边界均参与比较。不依赖行数、时间或本连接的写次数。
        for raw in &self.rows {
            mac.update(&(raw.len() as u64).to_le_bytes());
            mac.update(raw.as_bytes());
        }
        hex::encode(mac.finalize().into_bytes())
    }

    fn view(self) -> Result<Value> {
        let logs = self
            .rows
            .into_iter()
            .map(|raw| read_log(&raw).map(|(_, v)| v))
            .collect::<Result<Vec<_>>>()?;
        let mut view = json!({"total":self.total});
        if self.recovery_failed {
            view["pendingRecoveryError"] = json!(true);
        }
        if self.failed > 0 {
            view["logWriteFailures"] = json!(self.failed);
        }
        if self.waiting > 0 {
            view["pendingLogWrites"] = json!(self.waiting);
        }
        view["items"] = Value::Array(logs);
        Ok(view)
    }
}

impl Db {
    pub fn open(dir: &Path) -> Result<Self> {
        ensure_dir(dir)?;
        let file = dir.join("phuket-switch.db");
        let mut conn = Connection::open(&file)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o600))?;
        }
        conn.set_prepared_statement_cache_capacity(32);
        conn.execute_batch(SCHEMA)?;
        let defaults = defaults();
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        migrate(&tx, &defaults)?;
        log_clear::origin::install(&tx)?;
        let initial = log_clear::origin::capture(&tx).ok().flatten();
        tx.commit()?;
        // 迁移提交后再打开同库只读连接。只看已提交数据，不开共享页缓存，不等写锁。
        guarded(dir)?;
        let reader = read_window::open(&file)?;
        let logs = LogQueue::default();
        logs.buffer.lock().boundary = log_boundary::Boundary::start(initial);
        logs.buffer.lock().disabled = state(&reader, "proxySettings")?["logRequests"] == false;
        reader.busy_timeout(Duration::ZERO)?;
        // 额外句柄只用于后台准备。无法取得时仍可使用原来的只读查询。
        let staging = read_window::Staging::open(&file).ok();
        Ok(Self(
            Arc::new(Connections {
                reader: Mutex::new(read_window::Reader::new(reader)),
                main: Mutex::new(Inner {
                    staging,
                    conn,
                    version: -1,
                    cache: Default::default(),
                    providers: None,
                }),
                defaults,
            }),
            Arc::new(logs),
        ))
    }
    pub fn get(&self, key: &str) -> Result<Value> {
        // 读侧只尝试主锁，绝不持有读锁等主锁。正常缓存仍由主连接自己的
        // data_version 校验；它写日志不会冲掉缓存。竞争时直接读库，不另存一份会话。
        let mut reader = self.0.reader.lock();
        let mut observed = None;
        let value = if let Some(mut db) = self.0.main.try_lock() {
            let previous = db.version;
            db.refresh()?;
            // 只复用原主连接已取得的新版本。累计变更来自同一连接内存，不执行额外 SQL。
            if previous >= 0 && db.version > previous && key == "proxySettings" {
                observed = Some((db.version, db.conn.total_changes()));
            }
            db.read_state(key, &self.0.defaults)?
        } else {
            reader.read_state(key, &self.0.defaults)?
        };
        if key == "proxySettings" {
            self.publish_log_switch(&value, observed);
        }
        Ok(value)
    }
    fn update_log_switch(&self, settings: &Value) {
        self.publish_log_switch(settings, None);
    }
    fn publish_log_switch(&self, settings: &Value, observed: Option<(i64, u64)>) {
        let mut q = self.1.buffer.lock();
        q.disabled = settings["logRequests"] == false;
        if q.disabled {
            q.pending.clear();
            q.boundary.reset();
            q.refusal_seen = None;
            q.unsaved.clear();
            q.projected = 0;
            q.retry = false;
            q.parked = false;
            q.exit_evidence = None;
            q.waiting = None;
        } else if let Some((version, changes)) = observed
            && settings["logRequests"] == true
        {
            q.observe_empty_queue(version, changes);
        }
    }
    pub fn set(&self, key: &str, v: &Value) -> Result<()> {
        self.set_many(&[(key, v)])
    }
    pub fn set_many(&self, items: &[(&str, &Value)]) -> Result<()> {
        self.commit_config(items, None, &[])
    }

    // 恢复线路、接管与偏好和其他配置同一事务提交。失败时交给文件计划整体回滚。
    pub(crate) fn commit_config(
        &self,
        items: &[(&str, &Value)],
        route: Option<&RestoredProvider>,
        prompts: &[PromptSelection],
    ) -> Result<()> {
        let mut db = self.0.lock();
        let tx = db
            .conn
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        for &(k, v) in items {
            write(&tx, k, v)?;
        }
        if let Some(r) = route {
            select_current(&tx, &r.app, &r.id)?;
            if let Some(pref) = &r.fast {
                update(&tx, &r.id, &json!({"codexFastConfig":pref}))?;
            }
        }
        for prompt in prompts {
            tx.execute(
                "UPDATE prompts SET enabled=0 WHERE appType=? AND enabled=1",
                [&prompt.app],
            )?;
            if let Some(id) = &prompt.id
                && tx.execute(
                    "UPDATE prompts SET enabled=1 WHERE appType=? AND id=?",
                    params![prompt.app, id],
                )? != 1
            {
                return Err(Error::conflict(
                    "提示词预设已移除或客户端不符，未修改配置。",
                ));
            }
        }
        tx.commit()?;
        if route.is_some() {
            db.providers = None;
        }
        for &(k, value) in items {
            db.cache.remove(k);
            if k == "proxySettings" {
                // 等已经开始的只读查询发布完旧开关，避免它把新提交的禁用状态改回去。
                let _reader = self.0.reader.lock();
                self.update_log_switch(value);
            }
        }
        Ok(())
    }
    pub fn snapshot(&self) -> Result<Arc<Vec<Value>>> {
        let mut reader = self.0.reader.lock();
        if let Some(mut db) = self.0.main.try_lock() {
            db.refresh()?;
            db.snapshot()
        } else {
            reader.snapshot()
        }
    }
    pub fn providers(&self, app: Option<&str>) -> Result<Vec<Value>> {
        let all = self.snapshot()?;
        Ok(all
            .iter()
            .filter(|p| app.is_none_or(|a| p["appType"] == canonical(a)))
            .cloned()
            .collect())
    }
    pub fn provider(&self, id: &str) -> Result<Value> {
        self.snapshot()?
            .iter()
            .find(|p| p["id"] == id)
            .cloned()
            .ok_or_else(|| Error::missing("供应商不存在。"))
    }
    pub fn current(&self, app: &str) -> Result<Option<Value>> {
        Ok(self
            .snapshot()?
            .iter()
            .find(|p| p["appType"] == canonical(app) && p["isCurrent"] == true)
            .cloned())
    }
    pub fn create_provider(&self, req: &Value) -> Result<Value> {
        let mut p = req.clone();
        if !p.is_object() {
            return Err(Error::bad("供应商格式有误。"));
        }
        let pid = id();
        p["id"] = json!(pid);
        p["appType"] = json!(canonical(p["appType"].as_str().unwrap_or_default()));
        p["isCurrent"] = json!(false);
        p["createdAt"] = json!(now());
        p["updatedAt"] = p["createdAt"].clone();
        p["priority"] = json!(p["priority"].as_i64().unwrap_or(100));
        p["inFailoverQueue"] = json!(p["inFailoverQueue"] == true);
        p["maskedKey"] = json!(mask(p["apiKey"].as_str().unwrap_or_default()));
        let mut db = self.0.lock();
        let marks = vec!["?"; FIELDS.len()].join(",");
        let insert = format!(
            "INSERT INTO providers({}) VALUES({marks})",
            FIELDS.join(",")
        );
        db.conn
            .prepare_cached(&insert)?
            .execute(params_from_iter(FIELDS.iter().map(|&k| sql(&p[k]))))?;
        db.providers = None;
        one(&db.conn, &pid)
    }
    pub fn update_provider(&self, id: &str, patch: &Value) -> Result<Value> {
        let mut db = self.0.lock();
        let tx = db
            .conn
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let p = update(&tx, id, patch)?;
        tx.commit()?;
        db.providers = None;
        Ok(p)
    }
    pub fn set_current(&self, app: &str, id: &str) -> Result<Value> {
        let app = canonical(app);
        let mut db = self.0.lock();
        let tx = db
            .conn
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        select_current(&tx, app, id)?;
        let selected = one(&tx, id)?;
        tx.commit()?;
        db.providers = None;
        Ok(selected)
    }
    pub fn delete_provider(&self, id: &str) -> Result<()> {
        let mut db = self.0.lock();
        db.refresh()?;
        let tx = db
            .conn
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        if one(&tx, id)?["isCurrent"] == true {
            return Err(Error::conflict("请先切换到其他供应商，再删除当前配置。"));
        }
        // 检查所有客户端而非只查供应商所属分组，避免跨协议成员在使用中被删除。
        let mut groups = state(&tx, "connectionAggregates")?;
        let takeover = state(&tx, "proxyTakeover")?;
        if let Some(clients) = groups.as_object_mut() {
            let mut changed = false;
            for (client, value) in clients {
                let Some(ids) = value.as_array_mut() else {
                    continue;
                };
                if !ids.iter().any(|entry| entry == id) {
                    continue;
                }
                if takeover[canonical(client)] == true {
                    return Err(Error::conflict(
                        "该供应商仍在聚合模式中使用，请先在「供应商 → 聚合」移除它或切换连接模式。",
                    ));
                }
                ids.retain(|entry| entry != id);
                changed = true;
            }
            if changed {
                write(&tx, "connectionAggregates", &groups)?;
            }
        }
        tx.execute("DELETE FROM providers WHERE id=?", [id])?;
        for (key, field) in [
            ("nativeCacheProfiles", "providerId"),
            ("modelRoutes", "targetProviderId"),
        ] {
            let mut rows = state(&tx, key)?;
            if let Some(list) = rows.as_array_mut() {
                list.retain(|r| r[field] != id);
                write(&tx, key, &rows)?;
            }
        }
        let mut assistant = state(&tx, "aiAssistant")?;
        if assistant["providerId"] == id {
            assistant["providerId"] = Value::Null;
            assistant["updatedAt"] = json!(now());
            write(&tx, "aiAssistant", &assistant)?
        }
        let unbind = |cfg: &mut Value| {
            let mut changed = false;
            for slot in [crate::astra::binding(false), crate::astra::binding(true)] {
                if cfg[slot] == id {
                    cfg[slot] = Value::Null;
                    changed = true;
                }
            }
            if changed
                && cfg["astraOnlyProviderId"].is_null()
                && cfg["vipAstraOnlyProviderId"].is_null()
            {
                cfg["routeAstraToOnlyAstra"] = json!(false);
            }
            if cfg["ultraFastProviderId"] == id {
                cfg["ultraFastProviderId"] = Value::Null;
                changed = true
            }
            changed
        };
        let mut cfg = state(&tx, "fastMode")?;
        if unbind(&mut cfg) {
            write(&tx, "fastMode", &cfg)?;
            let mut settings = state(&tx, "settings")?;
            settings["defaultGptFastConfig"] = cfg;
            write(&tx, "settings", &settings)?;
        }
        let known = tx
            .prepare("SELECT id FROM providers WHERE codexFastConfig IS NOT NULL")?
            .query_map([], |r| r.get::<_, String>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        for pid in known {
            let mut pref = one(&tx, &pid)?["codexFastConfig"].take();
            if unbind(&mut pref) {
                update(&tx, &pid, &json!({"codexFastConfig":pref}))?;
            }
        }
        tx.commit()?;
        db.cache.clear();
        db.providers = None;
        Ok(())
    }
    fn log_record(entry: &Value, owner: Option<i64>) -> Result<LogRow> {
        // 只写约定的元数据字段，正文、密钥或头不会进入持久化请求记录。
        let mut v = json!({});
        for k in [
            "id",
            "createdAt",
            "appType",
            "protocol",
            "providerId",
            "providerName",
            "phuketGroupId",
            "phuketGroupName",
            "statusCode",
            "latencyMs",
            "model",
            "effectiveModel",
            "firstTokenMs",
            "ttftMs",
            "error",
            "inputTokens",
            "outputTokens",
            "totalTokens",
            "cachedTokens",
            "cacheHitRatePct",
            "serviceTier",
            "actualServiceTier",
            "clientServiceTier",
            "transport",
            "upstreamTransport",
            "conversationTag",
            "fallbackReason",
            "inference",
            "fileAction",
            "streaming",
            "streamInterrupted",
            "outcome",
            "retryCount",
            "attempts",
            "retryEvents",
            "retryAfterMs",
            "retryBlocked",
            "nativeCache",
            "failoverCount",
            "fastFallback",
            "translatedFrom",
            "rateMultiplier",
        ] {
            if let Some(val) = entry.get(k) {
                v[k] = val.clone();
            }
        }
        // 暂存恢复也经过这里。只允许明确的传输阶段及合法 HTTP 整数，不能搬入任意对象。
        let upstream = entry["upstreamStatus"]
            .as_u64()
            .filter(|n| (100..=599).contains(n));
        if let Some(status) = upstream {
            v["upstreamStatus"] = json!(status);
        }
        let code = entry["statusCode"].as_u64();
        if let Some(stage) = entry["failureStage"].as_str()
            && matches!(code, Some(400..=498 | 500..=599))
            && match stage {
                "before_headers" => entry["upstreamStatus"].is_null(),
                "upstream_status" => upstream == code,
                "stream_interrupted" => {
                    entry["streamInterrupted"] == true
                        && (entry["upstreamStatus"].is_null()
                            || matches!(upstream, Some(200..=299)))
                }
                _ => false,
            }
        {
            v["failureStage"] = json!(stage);
        }
        project_connect_stage(&mut v, Some(entry));
        stream_flags::append(entry, &mut v);
        if let Some(owner) = owner {
            v["_billingOwner"] = owner.into()
        }
        if !v["createdAt"].is_string() {
            v["createdAt"] = now().into()
        }
        let uid = v["id"].as_str().map(str::to_string).unwrap_or_else(id);
        v["id"] = json!(uid);
        if let Some(error) = v.get_mut("error") {
            scrub_log_error(error);
            if let Value::String(text) = error
                && let Some((end, _)) = text.char_indices().nth(2000)
            {
                text.truncate(end);
            }
        }
        Ok(LogRow {
            id: uid,
            body: serde_json::to_string(&v)?,
            permit: None,
            gate: None,
        })
    }

    fn insert_logs(conn: &mut Connection, rows: &[Arc<LogRow>], background: bool) -> Result<bool> {
        Self::insert_batch(conn, rows, background, None)
    }

    fn insert_batch(
        conn: &mut Connection,
        rows: &[Arc<LogRow>],
        background: bool,
        mut window: Option<read_window::WriteWindow<'_>>,
    ) -> Result<bool> {
        // 日志事务遇到外部写锁立即让出主连接。禁止在持有共享锁时等待五秒，
        // 也不能改变用户配置与凭据写入时使用的 FULL 同步级别。
        if background {
            conn.busy_timeout(Duration::ZERO)?;
        }
        let run = (|| -> Result<bool> {
            conn.execute_batch("PRAGMA synchronous=NORMAL;")?;
            let tx = match conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
            {
                Ok(t) => t,
                Err(e)
                    if background
                        && matches!(
                            e.sqlite_error_code(),
                            Some(
                                rusqlite::ErrorCode::DatabaseBusy
                                    | rusqlite::ErrorCode::DatabaseLocked
                            )
                        ) =>
                {
                    return Ok(false);
                }
                Err(e) => return Err(e.into()),
            };
            if let Some(view) = &mut window
                && !view.prepare(&tx)?
            {
                return Ok(true);
            }
            // 与配置二次核对、插入和裁剪在同一 IMMEDIATE 内，写入前后都不信任队外旧证据。
            let retry = match rows.first().and_then(|r| r.permit.as_deref()) {
                Some(Permission::Retry(ticket)) => {
                    ticket.check(&tx, rows)?;
                    Some(ticket)
                }
                Some(Permission::First(observation)) => {
                    observation.check(&tx, rows[0].gate)?;
                    None
                }
                None => {
                    if let Some(gate) = rows.first().and_then(|r| r.gate) {
                        gate.check(&tx)?;
                    }
                    None
                }
            };
            {
                let sql = "INSERT INTO proxy_logs(id,metadata) VALUES(?,?)";
                let mut insert = tx.prepare_cached(sql)?;
                for row in rows {
                    if insert.execute(params![row.id, row.body])? != 1 {
                        return Err(Error::conflict("请求日志未能完整写入。"));
                    }
                }
            }
            tx.prepare_cached("DELETE FROM proxy_logs WHERE rowid < (SELECT rowid FROM proxy_logs ORDER BY rowid DESC LIMIT 1 OFFSET ?1)")?.execute([(LOG_CAPACITY - 1) as i64])?;
            if let Some(ticket) = retry {
                ticket.verify(&tx, rows)?;
            }
            tx.commit()?;
            Ok(true)
        })();
        drop(window);
        let sync = conn.execute_batch("PRAGMA synchronous=FULL;");
        if background {
            conn.busy_timeout(Duration::from_secs(5))?;
        }
        sync?;
        run
    }

    pub fn add_log(&self, entry: &Value, owner: Option<i64>) -> Result<()> {
        if self.get("proxySettings")?["logRequests"] == false {
            return Ok(());
        }
        let row = Arc::new(Self::log_record(entry, owner)?);
        let mut db = self.0.lock();
        Self::insert_logs(&mut db.conn, &[row], false)?;
        let current = log_clear::origin::capture(&db.conn).ok().flatten();
        let mut q = self.1.buffer.lock();
        q.observe(current, None, false);
        if q.unsaved.len() == LOG_CAPACITY {
            q.retire_cleared(current);
        }
        Ok(())
    }

    pub(crate) fn record_response(&self, entry: &Value, owner: Option<i64>) {
        let Ok(row) = Self::log_record(entry, owner) else {
            return;
        };
        let row = Arc::new(row);
        let Ok(handle) = tokio::runtime::Handle::try_current() else {
            // 无运行时时同样不能吞掉明确的写入拒绝；未核实开关时不采集。
            let mut db = self.0.lock();
            if !matches!(self.log_requests(&mut db), Ok(true)) || self.1.buffer.lock().closing {
                return;
            }
            if Self::insert_logs(&mut db.conn, std::slice::from_ref(&row), false).is_err() {
                let current = log_clear::origin::capture(&db.conn).ok().flatten();
                let evidence = retry_live::capture(&db, current);
                let mut q = self.1.buffer.lock();
                if !q.disabled {
                    q.failed = q.failed.saturating_add(1);
                    if q.unsaved.len() + q.pending.len() < LOG_CAPACITY {
                        q.refuse(row, current, evidence);
                    }
                }
            }
            return;
        };
        let mut q = self.1.buffer.lock();
        if q.disabled || q.closing {
            return;
        }
        // 新业务才唤醒已有写者。满区触发的这一条没有位置，不能把它算成已保存。
        let retry = q.wake();
        if q.pending.len() + q.unsaved.len() == LOG_CAPACITY && !q.evict_pending() {
            // 失败保留区已满，不拿一条已经承诺可重试的数据给新记录腾位置。
            q.failed = q.failed.saturating_add(1);
            if !retry {
                return;
            }
        } else {
            q.pending.push_back(row);
        }
        if q.active {
            return;
        }
        q.active = true;
        drop(q);
        let db = self.clone();
        handle.spawn_blocking(move || db.drain_logs());
    }

    // 与前台读取串行确认日志开关；读锁只覆盖配置，不跨日志事务或磁盘提交。
    fn log_requests(&self, db: &mut Inner) -> Result<bool> {
        let _reader = self.0.reader.lock();
        db.refresh()?;
        let config = db.read_state("proxySettings", &self.0.defaults)?;
        if config["logRequests"] == false {
            self.update_log_switch(&config);
            return Ok(false);
        }
        Ok(true)
    }

    fn drain_logs(&self) {
        let mut delay = Duration::from_millis(3);
        let mut prefer_new = false;
        loop {
            // 所有同时用到两把锁的路径一律先获取数据库。写盘时不占用入队锁。
            let mut db = self.0.lock();
            let (batch, retry, first, ready, tail) = {
                let mut q = self.1.buffer.lock();
                if (!prefer_new || q.pending.is_empty())
                    && let Some(batch) = q.retry_batch(&self.1)
                {
                    (batch, true, false, true, q.pending.back().cloned())
                } else if !q.pending.is_empty() {
                    let (batch, ready) = q.pending_batch();
                    (
                        batch,
                        false,
                        q.unsaved.is_empty(),
                        ready,
                        q.pending.back().cloned(),
                    )
                } else {
                    q.retry = false;
                    q.waiting = None;
                    q.active = false;
                    self.1.idle.notify_waiters();
                    return;
                }
            };
            let written = match self.log_requests(&mut db) {
                Ok(false) => Ok(true),
                Ok(true) if ready => self.write_pending_batch(&mut db, &batch),
                Ok(true) => Err(Error::conflict("无法独占本批待写记录，未自动写入。")),
                Err(e) => Err(e),
            };
            // 只在首次明确拒写时取证，且不在入队锁内读库。缺证也要固定，退出不能重新背书。
            // 争取写事务以前已固定队尾，随后到来的新行不继承本次锁忙。
            let observe = !matches!(written, Ok(true));
            let current = if observe {
                log_clear::origin::capture(&db.conn).ok().flatten()
            } else {
                None
            };
            let evidence = if first && written.is_err() {
                retry_live::capture(&db, current)
            } else {
                None
            };
            let mut q = self.1.buffer.lock();
            if observe {
                q.observe(current, tail.as_ref(), matches!(written, Ok(false)));
            }
            if matches!(written, Ok(false)) {
                // 外部写锁是暂时状态。运行中保持有界的可查询队列，解锁后自动继续；
                // 正常退出时把仍未写入的元数据留给关机收尾，不让阻塞任务卡住运行时。
                q.waiting.get_or_insert_with(Instant::now);
                if q.closing || Arc::strong_count(&self.1) == 1 || q.pending.is_empty() {
                    q.retry = false;
                    if q.pending.is_empty() {
                        q.waiting = None;
                    }
                    q.active = false;
                    self.1.idle.notify_waiters();
                    return;
                }
                drop(q);
                drop(db);
                std::thread::sleep(delay);
                delay = (delay * 2).min(Duration::from_millis(250));
                continue;
            }
            q.waiting = None;
            if retry {
                // 旧批若仍被拒，已经入队的新业务必须先得到一次写入机会，不能反复让位。
                prefer_new = written.is_err();
                q.settle(&batch, written.is_ok());
                if written.is_err() && q.unsaved.len() == LOG_CAPACITY {
                    q.retire_cleared(current);
                }
                delay = Duration::from_millis(3);
                continue;
            }
            prefer_new = false;
            if written.is_ok() && !q.unsaved.is_empty() {
                // 新行已经先落盘，旧批不能再排到末尾，也不对每次新请求重复试写。
                q.parked = true;
                q.retry = false;
            }
            for row in batch {
                if q.pending.front().is_some_and(|x| Arc::ptr_eq(x, &row)) {
                    q.pending.pop_front();
                    let uncertain = q.boundary.pop();
                    if written.is_err() {
                        q.failed = q.failed.saturating_add(1);
                        q.refuse(row, current, evidence);
                        if uncertain || !ready {
                            q.manual();
                        }
                    }
                }
            }
            delay = Duration::from_millis(3);
        }
    }

    pub(crate) async fn flush_logs(&self) {
        loop {
            let finished = self.1.idle.notified();
            if !self.1.buffer.lock().active {
                return;
            }
            finished.await;
        }
    }

    // 不读取已借出的配置缓存。只有关机收尾且内存仍属本代时才允许发布。
    fn may_publish(&self, c: &Connection) -> Result<bool> {
        let rejected = !self.1.buffer.lock().unsaved.is_empty();
        let settings = if rejected {
            // 失败保留区没有当下明确的原始许可，不能拿默认开关作为重试授权。
            state(c, "proxySettings")?
        } else {
            Inner::load_state(c, "proxySettings", &self.0.defaults)?
        };
        if settings["logRequests"] == false {
            self.update_log_switch(&settings);
            return Ok(false);
        }
        if settings["logRequests"] != true {
            return Err(Error::conflict("无法确认日志开关，未发布暂存。"));
        }
        let q = self.1.buffer.lock();
        Ok(q.closing && !q.disabled && (!q.pending.is_empty() || !q.unsaved.is_empty()))
    }

    pub(crate) fn log_close_started(&self) -> bool {
        self.1.buffer.lock().closing
    }

    pub(crate) async fn close_logs(&self, core: &crate::Core) -> Result<()> {
        if !Arc::ptr_eq(&core.db.1, &self.1) {
            return Err(Error::conflict("无法将日志保存到其他实例。"));
        }
        let retry = std::mem::replace(&mut self.1.buffer.lock().closing, true);
        self.flush_logs().await;
        // 不跨等待持锁。退出取快照与暂存发布之间，不能插入一次清空。
        let db = self.0.lock();
        // 普通待写可能在持锁中退出。不能将它们一并标记成已清空的旧批。
        let needs_boundary = {
            let q = self.1.buffer.lock();
            !q.pending.is_empty() || (!q.unsaved.is_empty() && q.exit_evidence == Some(None))
        };
        let frozen_epoch = if needs_boundary {
            let current = log_clear::origin::capture(&db.conn)?;
            let mut q = self.1.buffer.lock();
            q.closing_boundary(current);
            // 只用同一次核对的快照，避免清空恰好发生在核对和暂存取证之间。
            q.exit_evidence.get_or_insert(current);
            // 这一批此刻已经冻结；只保留代次用于以后禁止恢复，不能拿后来末行补发授权。
            current.map(|value| value.0)
        } else {
            None
        };
        let (rows, failed, prior) = {
            let q = self.1.buffer.lock();
            if q.pending.is_empty() && q.unsaved.is_empty() {
                return Ok(());
            }
            (
                q.unsaved
                    .iter()
                    .chain(&q.pending)
                    .cloned()
                    .collect::<Vec<_>>(),
                !q.unsaved.is_empty(),
                q.exit_evidence,
            )
        };
        if !self.may_publish(&db.conn)? {
            return Ok(());
        }
        let evidence = if let Some(saved) = prior {
            saved
        } else {
            let stamp = log_clear::origin::capture(&db.conn)?;
            self.1.buffer.lock().exit_evidence = Some(stamp);
            stamp
        };
        // 不能在网络响应路径执行磁盘 I/O。这里只会在服务已停止、队列已冻结时运行。
        let mut data = Vec::new();
        data.extend_from_slice(LOG_HEADER);
        for row in rows {
            if data.len().saturating_add(row.body.len()) >= 64 * 1024 * 1024 {
                return Err(Error::conflict("本批请求日志超过 64 MiB，未覆盖已有文件。"));
            }
            data.extend_from_slice(row.body.as_bytes());
            data.push(b'\n');
        }
        if !(retry || failed) || log_clear::retry_memory(&db.conn, self, evidence, &data).is_err() {
            if failed || evidence.is_none() {
                // 失败区可能因缺证首次转入人工核查。首次落盘前也走同一恢复过滤，不能只在读回时过滤。
                let safe = log_clear::project(&data[LOG_HEADER.len()..])?
                    .ok_or_else(|| Error::conflict("未能安全整理拒写记录，保留内存中的原批次。"))?;
                data.truncate(LOG_HEADER.len());
                data.extend_from_slice(&safe);
            }
            let publication = log_clear::origin::Publication::new(&db.conn, evidence, frozen_epoch);
            publication.tag(&mut data)?;
            extra::publish(&db.conn, core, data, publication)?;
        }
        // 重试直接入库成功时也已完成保存。走文件路径时：
        // 本次退出已经冻结入队。只有独占发布成功才撤掉内存中这一批，重复关闭不会再次发布。
        let mut queue = self.1.buffer.lock();
        queue.pending.clear();
        queue.boundary.reset();
        queue.refusal_seen = None;
        queue.unsaved.clear();
        queue.projected = 0;
        queue.retry = false;
        queue.parked = false;
        queue.exit_evidence = None;
        queue.waiting = None;
        Ok(())
    }

    pub(crate) fn note_log_error(&self) {
        self.1.buffer.lock().recovery_failed = true;
    }

    pub(crate) fn recover_logs(&self, core: &crate::Core) -> Result<()> {
        use crate::configs::files;
        let db = self.0.lock();
        // 标记删除后进程退出，原文件可能已经消失；先看本库是否仍有未完成的清空。
        if !self.1.buffer.lock().pending.is_empty() {
            return Err(Error::conflict("还有请求日志等待写入，已保留待核查记录。"));
        }
        // 关闭采集只撤销内存队列，不替用户放弃退出前已经持久化的任何批次。
        let disabled = self.1.buffer.lock().disabled;
        if disabled
            && (log_clear::read(&db.conn)?.is_some()
                || files::pending_snapshot(core)?.is_some()
                || extra::Inventory::scan(&db.conn, core)?.more(None))
        {
            return Err(Error::conflict("记录请求已关闭，已有暂存仍待核查。"));
        }
        let primary = (|| -> Result<()> {
            if let Some(hold) = log_clear::read(&db.conn)? {
                log_clear::recover(&db.conn, core, &hold)?;
            } else if let Some(original) = files::pending_snapshot(core)? {
                log_clear::recover_file(&db.conn, core, &original)?;
            }
            Ok(())
        })();
        let later = extra::recover_all(&db.conn, core);
        self.1.buffer.lock().recovery_failed = primary.is_err() || later.is_err();
        primary.and(later)
    }

    fn recent(&self, cursor: Option<&str>, limit: usize) -> Result<LogPage> {
        // 锁序与写入相同。待写行和提示只取一次；复制行内容、查库时不占用入队锁。
        let db = self.0.lock();
        // 写者退避中也要遮住已被另一实例清空的前缀。先取队尾再建立只读快照，
        // 与下方的持久化页共用同一事务；不持入队锁等待数据库。
        let tail = self.1.buffer.lock().pending.back().cloned();
        let _snapshot = if tail.is_some() {
            let tx = rusqlite::Transaction::new_unchecked(
                &db.conn,
                rusqlite::TransactionBehavior::Deferred,
            )?;
            let current = log_clear::origin::capture(&tx).ok().flatten();
            self.1.buffer.lock().observe(current, tail.as_ref(), false);
            Some(tx)
        } else {
            None
        };
        let (pending, recovery_failed, failed, waiting) = {
            let q = self.1.buffer.lock();
            // 清空两侧无法判定的前缀只留给核查；提示、分页和用量共用同一个可见后缀。
            let visible = q.visible_pending();
            let waiting = if q
                .waiting
                .is_some_and(|t| t.elapsed() >= Duration::from_millis(650))
            {
                visible.len()
            } else {
                0
            };
            (
                visible.rev().cloned().collect::<Vec<_>>(),
                q.recovery_failed,
                q.failed,
                waiting,
            )
        };
        let limit = limit.min(LOG_CAPACITY);
        // 全页直接从实际返回行计算总数，防止另一连接在 COUNT 与 SELECT 之间改写。
        let total = if cursor.is_none() && limit == LOG_CAPACITY {
            None
        } else {
            let count = db
                .conn
                .prepare_cached("SELECT COUNT(*) FROM proxy_logs")?
                .query_row([], |row| row.get::<_, i64>(0))? as usize;
            Some((pending.len() + count).min(LOG_CAPACITY))
        };
        let in_queue = cursor.and_then(|id| pending.iter().position(|e| e.id == id));
        let start = match (cursor, in_queue) {
            (None, _) => 0,
            (_, Some(i)) => i + 1,
            _ => pending.len(),
        };
        let mut rows = pending
            .iter()
            .skip(start)
            .take(limit)
            .map(|r| r.body.clone())
            .collect::<Vec<_>>();
        let remaining = limit.saturating_sub(rows.len());
        let persisted = LOG_CAPACITY - pending.len();
        if remaining > 0 && persisted > 0 {
            let after = cursor.filter(|_| in_queue.is_none());
            let mut stmt=db.conn.prepare_cached(
                "SELECT metadata FROM proxy_logs WHERE rowid >= COALESCE((SELECT rowid FROM proxy_logs ORDER BY rowid DESC LIMIT 1 OFFSET ?1),0)
                 AND (?2 IS NULL OR rowid < (SELECT rowid FROM proxy_logs WHERE id=?2)) ORDER BY rowid DESC LIMIT ?3")?;
            let stored = stmt.query_map(
                params![(persisted - 1) as i64, after, remaining as i64],
                |row| row.get::<_, String>(0),
            )?;
            for row in stored {
                rows.push(row?);
            }
        }
        Ok(LogPage {
            total: total.unwrap_or(rows.len()),
            rows,
            recovery_failed,
            failed,
            waiting,
        })
    }

    pub fn logs(&self, cursor: Option<&str>, limit: usize) -> Result<Value> {
        self.recent(cursor, limit)?.view()
    }

    pub(crate) fn log_snapshot(&self, prior: Option<&str>) -> Result<Value> {
        let page = self.recent(None, LOG_CAPACITY)?;
        // 数据库与入队锁均已释放。变更时就地解码刚刚判等的同一页，不发起第二次查询。
        let revision = page.revision(self.1.snapshot_key.get_or_init(rand::random));
        let unchanged = prior == Some(revision.as_str());
        let mut view = if unchanged { json!({}) } else { page.view()? };
        view["snapshotVersion"] = json!(1);
        view["revision"] = Value::String(revision);
        view["unchanged"] = Value::Bool(unchanged);
        Ok(view)
    }

    pub fn billing_logs(&self, account: i64) -> Result<Vec<Value>> {
        let rows = self.recent(None, LOG_CAPACITY)?.rows;
        let mut logs = Vec::with_capacity(rows.len());
        for raw in rows {
            let (owner, log) = read_log(&raw)?;
            if owner.is_none_or(|o| o == account) {
                logs.push(log)
            }
        }
        Ok(logs)
    }
    pub(crate) fn clear_history(&self, core: &crate::Core) -> Result<()> {
        self.clear_log_rows(Some(core))
    }

    pub fn clear_logs(&self) -> Result<()> {
        self.clear_log_rows(None)
    }

    fn clear_log_rows(&self, core: Option<&crate::Core>) -> Result<()> {
        use crate::configs::files;
        use rusqlite::{ErrorCode, Transaction, TransactionBehavior};

        let before = core.map(files::pending_snapshot).transpose()?.flatten();
        if before
            .as_ref()
            .is_some_and(|file| !file.bytes.starts_with(LOG_HEADER))
        {
            return Err(Error::conflict(
                "暂存日志格式异常，保留原文件。请先核对数据目录。",
            ));
        }

        // 沿用连接原有等待预算，争取写事务期间让出主连接。等待期间可读日志和接收响应。
        let (millis, mut hold, extras) = {
            let db = self.0.lock();
            let millis: u32 = db.conn.query_row("PRAGMA busy_timeout", [], |r| r.get(0))?;
            let extras = core
                .map(|core| extra::Inventory::scan(&db.conn, core))
                .transpose()?
                .unwrap_or_default();
            extras.validate_clear()?;
            (
                millis,
                core.map(|_| log_clear::read(&db.conn))
                    .transpose()?
                    .flatten(),
                extras,
            )
        };
        let budget = Duration::from_millis(u64::from(millis));
        let start = Instant::now();
        let mut delay = Duration::from_millis(3);
        loop {
            {
                let db = self.0.lock();
                db.conn.busy_timeout(Duration::ZERO)?;
                // 持有唯一数据库锁，借用同一连接以便在任何分支、任何写入前恢复原超时。
                let attempt = Transaction::new_unchecked(&db.conn, TransactionBehavior::Immediate);
                db.conn.busy_timeout(budget)?;
                match attempt {
                    Err(e)
                        if matches!(
                            e.sqlite_error_code(),
                            Some(ErrorCode::DatabaseBusy | ErrorCode::DatabaseLocked)
                        ) && start.elapsed() < budget => {}
                    Err(e) => return Err(e.into()),
                    Ok(tx) => {
                        if let Some(core) = core
                            && let Some(next) =
                                log_clear::advance(&tx, core, before.as_ref(), hold.as_ref())?
                        {
                            #[cfg(test)]
                            clear_tests::cut("准备待提交");
                            tx.commit()?;
                            #[cfg(test)]
                            clear_tests::cut("准备已提交");
                            hold = Some(next);
                            continue;
                        }
                        tx.execute("DELETE FROM proxy_logs", [])?;
                        // 触发器可忽略部分删除而不报错。只要还有行就让整个事务回滚。
                        if tx.query_row("SELECT EXISTS(SELECT 1 FROM proxy_logs)", [], |r| {
                            r.get::<_, bool>(0)
                        })? {
                            return Err(Error::conflict(
                                "未能清空全部请求日志，已保留原记录。请刷新后重试。",
                            ));
                        }
                        let cleared = log_clear::origin::capture(&tx).ok().flatten();
                        if let Some(core) = core {
                            #[cfg(test)]
                            clear_tests::cut("库行已删");
                            extras.clear(&tx, core)?;
                            log_clear::commit(&db.conn, tx, core, before.as_ref(), hold.as_ref())?;
                            #[cfg(test)]
                            clear_tests::cut("全部清空已提交");
                        } else {
                            tx.commit()?;
                        }
                        // 不能在入队锁内进行文件清理；清理失败时已提交的收据阻止重放。
                        let waiting = core.is_some_and(|core| extras.cleanup(&db.conn, core));
                        // 此时仍持有数据库锁，后台写入不可能把旧批次重新落盘。
                        let mut q = self.1.buffer.lock();
                        q.pending.clear();
                        q.boundary = log_boundary::Boundary::start(cleared);
                        q.refusal_seen = None;
                        q.unsaved.clear();
                        q.projected = 0;
                        q.retry = false;
                        q.parked = false;
                        q.exit_evidence = None;
                        q.waiting = None;
                        q.failed = 0;
                        if core.is_some() {
                            q.recovery_failed = waiting;
                        }
                        return Ok(());
                    }
                }
            }
            std::thread::sleep(delay.min(budget.saturating_sub(start.elapsed())));
            delay = (delay * 2).min(Duration::from_millis(50));
        }
    }
    pub fn add_backup(&self, item: &Value) -> Result<()> {
        self.0.lock().conn.execute(
            "INSERT INTO backups(id,appType,createdAt,reason,files) VALUES(?,?,?,?,?)",
            params![
                item["id"].as_str(),
                item["appType"].as_str(),
                item["createdAt"].as_str(),
                item["reason"].as_str(),
                item["files"].to_string()
            ],
        )?;
        Ok(())
    }
    pub fn backups(&self, id: Option<&str>) -> Result<Vec<Value>> {
        let db = self.0.lock();
        let mut stmt=db.conn.prepare_cached("SELECT id,appType,createdAt,reason,files FROM backups WHERE ?1 IS NULL OR id=?1 ORDER BY rowid DESC")?;
        let mut rows = stmt.query([id])?;
        let mut result = vec![];
        while let Some(r) = rows.next()? {
            let files: Value = serde_json::from_str(&r.get::<_, String>(4)?)?;
            result.push(json!({"id":r.get::<_,String>(0)?,"appType":r.get::<_,String>(1)?,"createdAt":r.get::<_,String>(2)?,"reason":r.get::<_,String>(3)?,"files":files}));
        }
        Ok(result)
    }
    pub fn prompts(&self) -> Result<Vec<Value>> {
        let db = self.0.lock();
        let mut stmt = db
            .conn
            .prepare_cached("SELECT id,name,appType,content,enabled FROM prompts ORDER BY rowid")?;
        let rows=stmt.query_map([],|r|Ok(json!({"id":r.get::<_,String>(0)?,"name":r.get::<_,String>(1)?,"appType":r.get::<_,String>(2)?,"content":r.get::<_,String>(3)?,"enabled":r.get::<_,bool>(4)?})))?;
        Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
    }
    pub fn prompt(&self, id: &str) -> Result<Value> {
        self.prompts()?
            .into_iter()
            .find(|p| p["id"] == id)
            .ok_or_else(|| Error::missing("提示词不存在。"))
    }
    pub fn create_prompt(&self, p: &Value) -> Result<Value> {
        let id = id();
        self.0.lock().conn.execute(
            "INSERT INTO prompts(id,name,appType,content,enabled) VALUES(?,?,?,?,0)",
            params![
                id,
                p["name"].as_str(),
                p["appType"].as_str(),
                p["content"].as_str()
            ],
        )?;
        self.prompt(&id)
    }
    pub fn update_prompt(&self, id: &str, p: &Value) -> Result<Value> {
        let prior = self.prompt(id)?;
        let content = p["content"].as_str().or(prior["content"].as_str());
        self.0.lock().conn.execute(
            "UPDATE prompts SET name=?,content=?,enabled=? WHERE id=?",
            params![
                p["name"].as_str().or(prior["name"].as_str()),
                content,
                content == prior["content"].as_str() && prior["enabled"] == true,
                id
            ],
        )?;
        self.prompt(id)
    }
    pub fn enable_prompt(&self, id: &str) -> Result<()> {
        let p = self.prompt(id)?;
        self.commit_config(
            &[],
            None,
            &[PromptSelection {
                app: p["appType"].as_str().unwrap_or_default().to_owned(),
                id: Some(id.to_owned()),
            }],
        )
    }
    pub fn delete_prompt(&self, id: &str) -> Result<()> {
        if self
            .0
            .lock()
            .conn
            .execute("DELETE FROM prompts WHERE id=?", [id])?
            == 0
        {
            return Err(Error::missing("提示词不存在。"));
        }
        Ok(())
    }
}

mod log_boundary;
mod log_clear;

#[cfg(test)]
pub(crate) mod clear_tests;

#[cfg(test)]
mod history_tests;

#[cfg(test)]
mod retry_write_tests;

#[cfg(test)]
mod read_tests;

#[cfg(test)]
mod log_epoch_tests;
#[cfg(test)]
mod log_observation_tests;
mod read_window;
mod retry_live;

#[cfg(test)]
mod snapshot_tests;

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn connect_failure_is_checked_before_projection_and_before_read_sanitization() {
        let event = json!({"model":"gpt-test","inference":true,"outcome":"failed","statusCode":502,
            "transport":"http","upstreamTransport":"http","attempts":1,"failureStage":"connect_failed",
            "error":"不能回显的原始信息"});
        let check = |row: &Value, valid: bool| {
            let saved = Db::log_record(row, None).unwrap();
            for raw in [saved.body.clone(), row.to_string()] {
                let (_, view) = read_log(&raw).unwrap();
                assert_eq!(view.get("failureStage").is_some(), valid);
                assert!(!view["error"].is_null() && view["error"] != "");
                assert!(!view.to_string().contains("不能回显"));
                if valid {
                    assert_eq!(view["failureStage"], "connect_failed");
                    assert_eq!(
                        view["error"],
                        crate::diagnostics::insights::CONNECT_FAILED_LOG
                    );
                }
            }
        };
        check(&event, true);
        for extra in [
            json!({"upstreamStatus":null}),
            json!({"upstreamStatus":407}),
            json!({"upstreamStatus":"502"}),
            json!({"outcome":"cancelled"}),
            json!({"statusCode":504}),
            json!({"statusCode":200,"outcome":"completed"}),
            json!({"inference":false}),
            json!({"attempts":0}),
            json!({"attempts":1.0}),
            json!({"retryBlocked":"uncertain"}),
            json!({"attempts":2,"retryBlocked":"result"}),
            json!({"streamInterrupted":true}),
            json!({"firstTokenMs":0}),
            json!({"ttftMs":1}),
            json!({"inputTokens":1}),
            json!({"transport":"websocket","upstreamTransport":"websocket"}),
            json!({"observedOutput":true}),
            json!({"observedUsage":"true"}),
            json!({"observedToolRequest":true}),
            json!({"transportInterrupted":true}),
            json!({"terminalBeforeDisconnect":true}),
        ] {
            let mut row = event.clone();
            row.as_object_mut()
                .unwrap()
                .extend(extra.as_object().unwrap().clone());
            check(&row, false);
        }
        let mut retry = event;
        retry["attempts"] = json!(2);
        retry["ttftMs"] = json!(12);
        retry["retryEvents"] = json!([{"reason":"retry","status":502}]);
        check(&retry, true);
    }

    #[test]
    fn aggregate_members_survive_reopen_and_cannot_be_deleted_while_in_use() {
        let temp =
            tempfile::tempdir_in(std::env::current_exe().unwrap().parent().unwrap()).unwrap();
        let db = Db::open(temp.path()).unwrap();
        assert_eq!(db.get("connectionAggregates").unwrap(), json!({}));
        let provider = db
            .create_provider(&json!({
                "appType":"claude", "protocol":"anthropic-messages", "name":"测试成员",
                "baseUrl":"http://127.0.0.1:9","apiKey":"fixture","model":"claude-test"
            }))
            .unwrap();
        let id = provider["id"].as_str().unwrap();
        let members = json!({"codex":[id],"claude":[id]});
        db.set_many(&[
            ("proxyTakeover", &json!({"codex":true})),
            ("connectionAggregates", &members),
        ])
        .unwrap();
        drop(db);
        let db = Db::open(temp.path()).unwrap();
        assert_eq!(db.get("connectionAggregates").unwrap(), members);
        assert_eq!(db.delete_provider(id).unwrap_err().status, 409);
        assert_eq!(db.get("connectionAggregates").unwrap(), members);
        assert!(db.provider(id).is_ok());
        db.set("proxyTakeover", &json!({})).unwrap();
        db.delete_provider(id).unwrap();
        assert!(
            db.get("connectionAggregates")
                .unwrap()
                .as_object()
                .unwrap()
                .values()
                .all(|v| v.as_array().unwrap().is_empty())
        );
        assert!(db.provider(id).is_err());
    }

    #[test]
    fn log_writes_restore_full_after_success_and_failure() {
        let temp =
            tempfile::tempdir_in(std::env::current_exe().unwrap().parent().unwrap()).unwrap();
        let db = Db::open(temp.path()).unwrap();
        let mode = || {
            db.0.lock()
                .conn
                .query_row::<i64, _, _>("PRAGMA synchronous", [], |r| r.get(0))
                .unwrap()
        };
        let row = json!({"id":"同一行","statusCode":200});
        assert_eq!(mode(), 2);
        db.add_log(&row, None).unwrap();
        assert_eq!(mode(), 2);
        assert!(db.add_log(&row, None).is_err());
        assert_eq!(mode(), 2);
    }

    #[tokio::test]
    async fn buffered_cursor_views_do_not_double_count_and_flush_before_shutdown() {
        let temp =
            tempfile::tempdir_in(std::env::current_exe().unwrap().parent().unwrap()).unwrap();
        let db = Db::open(temp.path()).unwrap();
        let row = |i| json!({"id":format!("row-{i}"),"statusCode":200,"model":"演示","requestBody":"不应在队列中","error":"token=should-never-be-persisted"});
        for i in 0..5 {
            db.add_log(&row(i), Some(i % 2)).unwrap();
        }
        let other = Connection::open(temp.path().join("phuket-switch.db")).unwrap();
        other.execute_batch("BEGIN IMMEDIATE;").unwrap();
        for i in 5..123 {
            db.record_response(&row(i), Some(i % 2));
        }
        let all = db.logs(None, 1000).unwrap();
        assert_eq!(all["total"], 123);
        assert!(!all.to_string().contains("不应在队列中"));
        assert!(!all.to_string().contains("should-never"));
        assert_eq!(db.billing_logs(0).unwrap().len(), 62);
        assert_eq!(db.billing_logs(1).unwrap().len(), 61);
        let first = db.logs(None, 80).unwrap();
        let second = db.logs(Some("row-43"), 40).unwrap();
        let last = db.logs(Some("row-3"), 40).unwrap();
        assert_eq!(first["items"][79]["id"], "row-43");
        assert_eq!(second["items"][39]["id"], "row-3");
        assert_eq!(last["items"][0]["id"], "row-2");
        assert_eq!(last["items"].as_array().unwrap().len(), 3);
        assert_eq!(db.logs(Some("missing"), 50).unwrap()["items"], json!([]));
        other.execute_batch("ROLLBACK;").unwrap();
        tokio::time::timeout(Duration::from_secs(8), db.flush_logs())
            .await
            .unwrap();
        assert_eq!(db.logs(None, 1000).unwrap()["items"], all["items"]);
        assert_eq!(
            db.logs(Some("row-43"), 40).unwrap()["items"],
            second["items"]
        );
        assert_eq!(
            other
                .query_row::<i64, _, _>("SELECT COUNT(*) FROM proxy_logs", [], |r| r.get(0))
                .unwrap(),
            123
        );
        assert_eq!(
            db.0.lock()
                .conn
                .query_row::<i64, _, _>("PRAGMA synchronous", [], |r| r.get(0))
                .unwrap(),
            2
        );
        assert_eq!(
            db.0.lock()
                .conn
                .query_row::<i64, _, _>("PRAGMA busy_timeout", [], |r| r.get(0))
                .unwrap(),
            5000
        );
    }

    #[tokio::test]
    async fn buffered_log_capacity_clear_and_disable_remain_consistent() {
        let temp =
            tempfile::tempdir_in(std::env::current_exe().unwrap().parent().unwrap()).unwrap();
        let db = Db::open(temp.path()).unwrap();
        let other = Connection::open(temp.path().join("phuket-switch.db")).unwrap();
        db.add_log(&json!({"id":"existing"}), None).unwrap();
        other.execute_batch("BEGIN IMMEDIATE;").unwrap();
        for i in 0..1017 {
            db.record_response(&json!({"id":format!("r{i}"),"inference":false,"model":"files:content","statusCode":200}),None);
        }
        let all = db.logs(None, 1200).unwrap();
        assert_eq!(all["items"].as_array().unwrap().len(), LOG_CAPACITY);
        assert_eq!(all["total"], 1000);
        assert_eq!(all["items"][0]["id"], "r1016");
        assert_eq!(all["items"][999]["id"], "r17");
        assert_eq!(db.logs(Some("r17"), 64).unwrap()["items"], json!([]));
        other.execute_batch("ROLLBACK").unwrap();
        db.flush_logs().await;
        assert_eq!(db.logs(None, 1000).unwrap()["items"], all["items"]);
        // 立即清空以后，即使有已排队的后台任务也不会把旧日志重新写回来。
        db.record_response(&json!({"id":"pre-clear"}), None);
        db.clear_logs().unwrap();
        db.flush_logs().await;
        assert_eq!(db.logs(None, 1).unwrap()["total"], 0);
        db.set("proxySettings", &json!({"logRequests":false}))
            .unwrap();
        db.record_response(&json!({"id":"in-flight-before-disable"}), None);
        assert_eq!(db.logs(None, 1).unwrap()["total"], 0);
        db.flush_logs().await;
        assert_eq!(db.logs(None, 10).unwrap()["total"], 0);
        db.set("proxySettings", &json!({"logRequests":true}))
            .unwrap();
        db.record_response(&json!({"id":"after"}), None);
        db.flush_logs().await;
        assert_eq!(db.logs(None, 1).unwrap()["items"][0]["id"], "after");
    }

    #[tokio::test]
    async fn long_write_lock_keeps_visible_rows_and_recovers_without_another_request() {
        let temp =
            tempfile::tempdir_in(std::env::current_exe().unwrap().parent().unwrap()).unwrap();
        let db = Db::open(temp.path()).unwrap();
        let other = Connection::open(temp.path().join("phuket-switch.db")).unwrap();
        other.execute_batch("BEGIN IMMEDIATE;").unwrap();
        for i in 0..8 {
            db.record_response(&json!({"id":format!("held-{i}"),"statusCode":200,"model":"files:list","inference":false}),None);
        }
        // 覆盖旧版五秒后整批丢弃的分界，不靠新流量触发落盘。
        tokio::time::sleep(Duration::from_millis(6100)).await;
        let view = db.logs(None, 20).unwrap();
        other.execute_batch("ROLLBACK;").unwrap();
        assert_eq!(view["total"], 8, "锁仍在时，不能丢弃已收集的日志");
        assert_eq!(view["items"][0]["id"], "held-7");
        assert!(view["logWriteFailures"].is_null());
        assert_eq!(view["pendingLogWrites"], 8);
        tokio::time::timeout(Duration::from_secs(4), db.flush_logs())
            .await
            .unwrap();
        let after = db.logs(None, 20).unwrap();
        assert_eq!(after["items"], view["items"]);
        assert!(after["pendingLogWrites"].is_null());
        drop(db);
        let reopened = Db::open(temp.path()).unwrap();
        assert_eq!(reopened.logs(None, 20).unwrap()["items"], view["items"]);
    }

    #[tokio::test]
    async fn clean_exit_with_busy_database_restores_only_reviewed_metadata_once() {
        let temp =
            tempfile::tempdir_in(std::env::current_exe().unwrap().parent().unwrap()).unwrap();
        let c = crate::Core::isolated(temp.path()).unwrap();
        let lock = Connection::open(c.data.join("phuket-switch.db")).unwrap();
        let file = c.data.join("native-pending-logs.jsonl");
        lock.execute_batch("BEGIN IMMEDIATE;").unwrap();
        for i in 0..9 {
            let media = i % 3 == 0;
            c.db.record_response(&json!({"id":format!("lock-{i}"),"inference":!media,"totalTokens":if media{0}else{112},
                "apiKey":"不可写入", "requestBody":"不可写入","headers":{"Authorization":"不可写入"},"error":"token=fixture-123-hidden",
                "statusCode":200,"model":if media{"files:list"}else{"lab-test"}}),Some(i%2));
        }
        tokio::time::timeout(Duration::from_secs(3), c.close())
            .await
            .expect("退出不能一直等待写锁");
        let bytes = std::fs::read_to_string(&file).unwrap();
        assert!(!bytes.contains("不可写入"));
        assert!(!bytes.contains("fixture-123-hidden"));
        assert!(!bytes.contains("Authorization"));
        assert_eq!(bytes.lines().count(), 10);
        lock.execute_batch("ROLLBACK;").unwrap();
        drop(lock);
        drop(c);
        let reopened = crate::Core::isolated(temp.path()).unwrap();
        // 初始空库中，旧版空删与没有清空在 SQLite 上不可区分，必须让用户核对一次。
        let pending = reopened.db.pending_log_review(&reopened).unwrap();
        assert_eq!(pending["state"], "ambiguous");
        assert_eq!(reopened.db.logs(None, 100).unwrap()["total"], 0);
        reopened
            .call(
                "POST",
                "/api/desktop/logs/recovery",
                json!({"action":"restore","revision":pending["revision"],"confirm":true}),
            )
            .await
            .unwrap();
        let rows = reopened.db.logs(None, 100).unwrap();
        assert_eq!(rows["total"], 9);
        assert_eq!(rows["items"][0]["id"], "lock-8");
        assert_eq!(
            rows["items"]
                .as_array()
                .unwrap()
                .iter()
                .filter_map(|r| r["totalTokens"].as_i64())
                .sum::<i64>(),
            672
        );
        assert_eq!(reopened.db.billing_logs(1).unwrap().len(), 4);
        assert_eq!(reopened.db.billing_logs(0).unwrap().len(), 5);
        assert!(!rows.to_string().contains("_billingOwner"));
        assert!(!file.exists());
        reopened.close().await;
        drop(reopened);
        // 模拟落库后暂存文件未能及时清理。再次启动不得重复入账。
        std::fs::write(&file, &bytes).unwrap();
        let again = crate::Core::isolated(temp.path()).unwrap();
        assert_eq!(again.db.logs(None, 100).unwrap(), rows);
        assert!(!file.exists());
        again.db.clear_logs().unwrap();
        again
            .db
            .set("proxySettings", &json!({"logRequests":false}))
            .unwrap();
        again.close().await;
        drop(again);
        std::fs::write(&file, &bytes).unwrap();
        let off = crate::Core::isolated(temp.path()).unwrap();
        assert_eq!(off.db.logs(None, 10).unwrap()["total"], 0);
        assert_eq!(std::fs::read_to_string(&file).unwrap(), bytes);
        // 新发出的空库批次有单向证据，已经删空后只可清理；关闭采集并不自动清理。
        let cleared = off.db.pending_log_review(&off).unwrap();
        assert_eq!(cleared["state"], "cleared");
        assert!(cleared["canRestore"] == false && cleared["canDiscard"] == true);
        assert_eq!(
            off.db
                .resolve_pending_logs(&off, "restore", cleared["revision"].as_str().unwrap())
                .unwrap_err()
                .status,
            403
        );
        assert_eq!(std::fs::read_to_string(&file).unwrap(), bytes);
        off.close().await;
        drop(off);
        // 用相同的九行白名单数据重建无侧记旧格式，保留原禁用断言。
        let old = log_clear::project(&bytes.as_bytes()[LOG_HEADER.len()..])
            .unwrap()
            .unwrap();
        let original = [LOG_HEADER, old.as_slice()].concat();
        std::fs::write(&file, &original).unwrap();
        let off = crate::Core::isolated(temp.path()).unwrap();
        assert_eq!(off.db.logs(None, 10).unwrap()["total"], 0);
        assert_eq!(std::fs::read(&file).unwrap(), original);
        assert_eq!(
            off.db.pending_log_review(&off).unwrap()["state"],
            "disabled"
        );
        off.close().await;
    }

    #[tokio::test]
    async fn malformed_pending_log_is_not_a_valid_history_file_or_a_reason_to_block_startup() {
        let temp =
            tempfile::tempdir_in(std::env::current_exe().unwrap().parent().unwrap()).unwrap();
        let root = temp.path();
        std::fs::create_dir(root.join("data")).unwrap();
        let file = root.join("data/native-pending-logs.jsonl");
        std::fs::write(&file, "不属于本软件").unwrap();
        let core = crate::Core::isolated(root).unwrap();
        assert!(core.db.logs(None, 1).unwrap()["pendingRecoveryError"] == true);
        assert!(core.db.clear_history(&core).is_err());
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "不属于本软件");
        let mut bad = LOG_HEADER.to_vec();
        bad.extend_from_slice(b"{bad}");
        std::fs::write(&file, bad).unwrap();
        core.db.clear_history(&core).unwrap();
        assert!(!file.exists());
        assert_eq!(core.db.logs(None, 10).unwrap()["total"], 0);
        assert!(core.db.logs(None, 10).unwrap()["pendingRecoveryError"].is_null());
        core.close().await;
    }
}
