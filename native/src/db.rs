//! 兼容 1.x 的 SQLite 布局。状态和供应商在本进程缓存，外部写入以 data_version 失效。
use crate::{Error, Result, canonical, id, mask, now};
use parking_lot::Mutex;
use rusqlite::{
    Connection, params, params_from_iter,
    types::{Value as Sql, ValueRef},
};
use serde_json::{Value, json};
use std::{collections::HashMap, path::Path, sync::Arc};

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
pub fn fast_defaults() -> Value {
    json!({"enabled":true,"serviceTier":"priority","speedMode":"fast","ultraFastProviderId":null,
        "astraOnlyProviderId":null,"routeAstraToOnlyAstra":false,"respectClientServiceTier":false,
        "catalogSpeedVariants":true,"strategy":"tier_only","injectCodexCatalogFast":true,
        "fastModelMap":{"gpt-6-astra":"gpt-6-astra-fast","gpt-6.1-sol":"gpt-6.1-sol-fast"}})
}
fn defaults() -> Value {
    json!({
        "networkRouting":{"mode":"inherit","allowDirect":false,"allowProxy":false,"proxyId":null},
        "modelRoutes":[], "fastMode":fast_defaults(),
        "settings":{"theme":"system","language":"zh-CN","backupBeforeSwitch":true,"autoCheckUpdates":true,"autoSilentUpdate":true,"seenTutorialVersion":"","defaultGptFastConfig":fast_defaults()},
        "directBypass":{"enabled":false,"mode":"physical-nic","interfaceName":"","dnsServers":[]},
        "directDownload":{"enabled":false,"mode":"physical-nic","interfaceName":"","dnsServers":[],"connections":4,"retries":5,"maxRate":"","resume":true,"enableTorrent":true,
            "targets":{"codex":false,"claude-code":false,"gemini-cli":false,"antigravity":false,"deepseek-harness":false,"windsurf":false,"opencode":false,"cline":false}},
        "proxySettings":{"host":"127.0.0.1","port":15722,"failoverEnabled":true,"autoRetryCount":2,
            "requestTimeoutMs":300000,"logRequests":true,"openaiWebSocket":false,"mediaBridgeEnabled":true,"mediaAllowedRoots":[],"videoBridgeMode":"client"},
        "nativeCacheProfiles":[],
        "proxyTakeover":{"claude":false,"codex":false,"gpt-native":false,"claude-desktop":false,"gemini":false,"antigravity":false,"deepseek-harness":false},
        "phuketSession":null, "proxyOriginalConfigs":{}, "antigravityModelBindings":{},
        "codexIncludeRoutedModels":false,"codexCatalogRouteSlugs":[],"codexResumeProxy":false,"codexOfficialDefaults":null,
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

struct Inner {
    conn: Connection,
    defaults: Value,
    version: i64,
    cache: HashMap<String, Value>,
    providers: Option<Arc<Vec<Value>>>,
}
impl Inner {
    fn refresh(&mut self) -> Result<()> {
        let version: i64 = self
            .conn
            .prepare_cached("PRAGMA data_version")?
            .query_row([], |row| row.get(0))?;
        if version != self.version {
            self.version = version;
            self.cache.clear();
            self.providers = None;
        }
        Ok(())
    }
    fn read_state(&mut self, key: &str) -> Result<Value> {
        if let Some(v) = self.cache.get(key) {
            return Ok(v.clone());
        }
        let mut v = state(&self.conn, key)?;
        if matches!(
            key,
            "settings"
                | "proxySettings"
                | "proxyTakeover"
                | "imagePrompt"
                | "aiAssistant"
                | "directDownload"
                | "networkRouting"
        ) && let Some(default) = self.defaults[key].as_object()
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
        self.cache.insert(key.into(), v.clone());
        Ok(v)
    }
    fn snapshot(&mut self) -> Result<Arc<Vec<Value>>> {
        if let Some(rows) = &self.providers {
            return Ok(rows.clone());
        }
        let mut stmt = self
            .conn
            .prepare_cached("SELECT * FROM providers ORDER BY priority,createdAt,rowid")?;
        let mut cursor = stmt.query([])?;
        let mut data = Vec::new();
        while let Some(r) = cursor.next()? {
            data.push(decode(r)?)
        }
        let rows = Arc::new(data);
        self.providers = Some(rows.clone());
        Ok(rows)
    }
}
#[derive(Clone)]
pub struct Db(Arc<Mutex<Inner>>);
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
    Ok((owner, log))
}

impl Db {
    pub fn open(dir: &Path) -> Result<Self> {
        ensure_dir(dir)?;
        let file = dir.join("phuket-switch.db");
        let mut conn = Connection::open(&file)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(file, std::fs::Permissions::from_mode(0o600))?;
        }
        conn.set_prepared_statement_cache_capacity(32);
        conn.execute_batch(SCHEMA)?;
        let defaults = defaults();
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        migrate(&tx, &defaults)?;
        tx.commit()?;
        Ok(Self(Arc::new(Mutex::new(Inner {
            conn,
            defaults,
            version: -1,
            cache: Default::default(),
            providers: None,
        }))))
    }
    pub fn get(&self, key: &str) -> Result<Value> {
        let mut db = self.0.lock();
        db.refresh()?;
        db.read_state(key)
    }
    pub fn set(&self, key: &str, v: &Value) -> Result<()> {
        self.set_many(&[(key, v)])
    }
    pub fn set_many(&self, items: &[(&str, &Value)]) -> Result<()> {
        let mut db = self.0.lock();
        let tx = db
            .conn
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        for &(k, v) in items {
            write(&tx, k, v)?;
        }
        tx.commit()?;
        for &(k, _) in items {
            db.cache.remove(k);
        }
        Ok(())
    }
    pub fn snapshot(&self) -> Result<Arc<Vec<Value>>> {
        let mut db = self.0.lock();
        db.refresh()?;
        db.snapshot()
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
        if one(&tx, id)?["appType"] != app {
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
            if cfg["astraOnlyProviderId"] == id {
                cfg["astraOnlyProviderId"] = Value::Null;
                cfg["routeAstraToOnlyAstra"] = json!(false);
                changed = true;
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
    pub fn add_log(&self, entry: &Value, owner: Option<i64>) -> Result<()> {
        if self.get("proxySettings")?["logRequests"] == false {
            return Ok(());
        }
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
        if let Some(owner) = owner {
            v["_billingOwner"] = owner.into()
        }
        if !v["createdAt"].is_string() {
            v["createdAt"] = now().into()
        }
        let uid = v["id"].as_str().map(str::to_string).unwrap_or_else(id);
        v["id"] = json!(uid);
        if let Some(e) = v["error"].as_str() {
            v["error"] = crate::redact(e)
                .chars()
                .take(2000)
                .collect::<String>()
                .into()
        }
        let data = serde_json::to_string(&v)?;
        let mut db = self.0.lock();
        // 凭据、接管快照、设置与备份维持旧版 FULL；只有可重建的最近请求记录使用 WAL NORMAL。
        // 在同一互斥范围内完成写入和还原，失败时也必须恢复持久化策略。
        db.conn.execute_batch("PRAGMA synchronous=NORMAL;")?;
        let result = (|| -> Result<()> {
            let tx = db
                .conn
                .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
            tx.prepare_cached("INSERT INTO proxy_logs(id,metadata) VALUES(?,?)")?
                .execute(params![uid, data])?;
            tx.prepare_cached("DELETE FROM proxy_logs WHERE rowid < (SELECT rowid FROM proxy_logs ORDER BY rowid DESC LIMIT 1 OFFSET 999)")?.execute([])?;
            tx.commit()?;
            Ok(())
        })();
        db.conn.execute_batch("PRAGMA synchronous=FULL;")?;
        result
    }
    fn recent(&self, cursor: Option<&str>, limit: usize) -> Result<(Vec<String>, i64)> {
        // 日志读取与反序列化分开，统计页面打开时不长时间持有供应商快照的锁。
        let db = self.0.lock();
        let mut stmt=db.conn.prepare_cached("SELECT metadata FROM proxy_logs WHERE (?1 IS NULL OR rowid < (SELECT rowid FROM proxy_logs WHERE id=?1)) ORDER BY rowid DESC LIMIT ?2")?;
        let rows = stmt
            .query_map(params![cursor, limit.min(1000) as i64], |row| {
                row.get::<_, String>(0)
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        let total = db
            .conn
            .prepare_cached("SELECT COUNT(*) FROM proxy_logs")?
            .query_row([], |r| r.get(0))?;
        Ok((rows, total))
    }
    pub fn logs(&self, cursor: Option<&str>, limit: usize) -> Result<Value> {
        let (rows, total) = self.recent(cursor, limit)?;
        let logs = rows
            .into_iter()
            .map(|raw| read_log(&raw).map(|(_, v)| v))
            .collect::<Result<Vec<_>>>()?;
        let mut view = json!({"total":total});
        view["items"] = Value::Array(logs);
        Ok(view)
    }
    pub fn billing_logs(&self, account: i64) -> Result<Vec<Value>> {
        let (rows, _) = self.recent(None, 1000)?;
        let mut logs = Vec::with_capacity(rows.len());
        for raw in rows {
            let (owner, log) = read_log(&raw)?;
            if owner.is_none_or(|o| o == account) {
                logs.push(log)
            }
        }
        Ok(logs)
    }
    pub fn clear_logs(&self) -> Result<()> {
        self.0.lock().conn.execute("DELETE FROM proxy_logs", [])?;
        Ok(())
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
        self.0.lock().conn.execute(
            "UPDATE prompts SET enabled=(id=?) WHERE appType=?",
            params![id, p["appType"].as_str()],
        )?;
        Ok(())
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

#[cfg(test)]
mod tests {
    use super::*;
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
}
