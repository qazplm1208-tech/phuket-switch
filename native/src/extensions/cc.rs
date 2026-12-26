use super::{confined, field, only, text};
use crate::{
    Core, Error, Result, canonical,
    configs::{self, files::parse_json, toml},
    db::provider_view,
    protocol_for,
};
use rusqlite::{Connection, OpenFlags, types::ValueRef};
use serde_json::{Value, json};
use std::{
    collections::{HashMap, HashSet},
    fs,
    io::Write,
    path::{Path, PathBuf},
    time::SystemTime,
};

fn source(core: &Core) -> PathBuf {
    core.home.join(".cc-switch").join("cc-switch.db")
}
fn invalid() -> Error {
    Error::conflict("无法读取 CC Switch 供应商数据库，请确认来源格式及文件权限。")
}

struct Entry {
    id: String,
    app: String,
    name: String,
    values: Value,
}

fn signature(core: &Core, path: &Path) -> Result<Option<(u64, SystemTime)>> {
    if !confined(&core.home, path)? {
        return Ok(None);
    }
    let info = fs::symlink_metadata(path)?;
    if !info.is_file() {
        return Err(invalid());
    }
    Ok(Some((info.len(), info.modified()?)))
}

fn private_copy(original: &Path, copy: &Path) -> Result<()> {
    let mut from = fs::File::open(original)?;
    let mut opts = fs::OpenOptions::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let mut out = opts.create_new(true).write(true).open(copy)?;
    std::io::copy(&mut from, &mut out)?;
    out.flush()?;
    Ok(())
}

// 只打开私有副本，连接源 WAL 时 SQLite 即使只读也可能创建共享内存文件。
fn read(core: &Core, with_config: bool) -> Result<Vec<Entry>> {
    let original = source(core);
    let wal = original.with_file_name("cc-switch.db-wal");
    let stat = || -> Result<_> { Ok((signature(core, &original)?, signature(core, &wal)?)) };
    let before = stat()?;
    if before.0.is_none() || !confined(&core.data, &core.data)? {
        return Err(invalid());
    }
    let tmp = tempfile::Builder::new()
        .prefix("cc-import-")
        .tempdir_in(&core.data)?;
    let copy = tmp.path().join("snapshot.db");
    private_copy(&original, &copy)?;
    if before.1.is_some() {
        private_copy(&wal, &tmp.path().join("snapshot.db-wal"))?;
    }
    if stat()? != before {
        return Err(Error::conflict(
            "导入期间 CC Switch 数据发生变化，请在空闲时重试。",
        ));
    }
    let db = Connection::open_with_flags(
        &copy,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .map_err(|_| invalid())?;
    db.execute_batch("PRAGMA query_only=ON; PRAGMA trusted_schema=OFF; PRAGMA temp_store=MEMORY;")
        .map_err(|_| invalid())?;
    selection(&db, with_config).map_err(|_| invalid())
}

fn selection(db: &Connection, with_config: bool) -> Result<Vec<Entry>> {
    let schema: String = db.query_row(
        "SELECT sql FROM sqlite_schema WHERE type='table' AND name='providers'",
        [],
        |row| row.get(0),
    )?;
    if !schema
        .trim_start()
        .to_ascii_uppercase()
        .starts_with("CREATE TABLE ")
    {
        return Err(invalid());
    }
    let columns = db
        .prepare("PRAGMA table_info(providers)")?
        .query_map([], |row| row.get::<_, String>(1))?
        .collect::<rusqlite::Result<HashSet<_>>>()?;
    let app = ["app_type", "appType"]
        .into_iter()
        .find(|name| columns.contains(*name))
        .ok_or_else(invalid)?;
    if !columns.contains("id") || !columns.contains("name") {
        return Err(invalid());
    }
    let extra: Vec<_> = [
        "settings_config",
        "settingsConfig",
        "config",
        "base_url",
        "baseUrl",
        "api_key",
        "apiKey",
        "model",
    ]
    .into_iter()
    .filter(|key| with_config && columns.contains(*key))
    .collect();
    let fields = extra
        .iter()
        .map(|key| format!(",{key}"))
        .collect::<String>();
    // 字段名称全部来自上面的固定清单，不把库中任意元数据作为 SQL 执行。
    let sql = format!("SELECT CAST(id AS TEXT),name,{app}{fields} FROM providers WHERE {app} IN
        ('claude','codex','grokbuild','claude-desktop','gpt-native','gemini') ORDER BY {app},name,id");
    let mut stmt = db.prepare(&sql)?;
    let mut rows = stmt.query([])?;
    let mut entries = Vec::new();
    let mut counts = HashMap::new();
    while let Some(row) = rows.next()? {
        let id: String = row.get(0)?;
        let name: String = row.get(1)?;
        let app: String = row.get(2)?;
        let mut values = json!({});
        for (i, key) in extra.iter().enumerate() {
            if let ValueRef::Text(bytes) = row.get_ref(i + 3)? {
                if bytes.len() > 16 * 1024 * 1024 {
                    return Err(invalid());
                }
                values[*key] = Value::String(
                    std::str::from_utf8(bytes)
                        .map_err(|_| invalid())?
                        .to_owned(),
                );
            }
        }
        *counts.entry(id.clone()).or_insert(0usize) += 1;
        entries.push(Entry {
            id,
            app,
            name,
            values,
        });
    }
    for item in &mut entries {
        if counts[&item.id] != 1 {
            item.id = format!("{}:{}", item.app, item.id);
        }
        item.app = if item.app == "grokbuild" {
            "gpt-native".to_owned()
        } else {
            canonical(&item.app).to_owned()
        };
    }
    Ok(entries)
}

pub(super) fn detect(core: &Core) -> Result<Value> {
    let path = source(core);
    if matches!(confined(&core.home, &path), Ok(false)) {
        return Ok(json!({"detected":false,"sourcePath":null,"providers":[],"warnings":[]}));
    }
    match read(core, false) {
        Ok(entries) => Ok(json!({"detected":true,"sourcePath":path,"warnings":[],
            "providers":entries.into_iter().map(|e|json!({"name":configs::recognizable(&e.name),"appType":e.app,"sourceId":e.id})).collect::<Vec<_>>()})),
        Err(_) => Ok(
            json!({"detected":true,"sourcePath":path,"providers":[],"warnings":["无法读取此 CC Switch 供应商数据库。"]}),
        ),
    }
}

fn first<'a>(items: &[&'a Value]) -> &'a str {
    items
        .iter()
        .find_map(|v| v.as_str().filter(|s| !s.is_empty()))
        .unwrap_or_default()
}

fn convert(entry: &Entry) -> Result<Value> {
    let raw = &entry.values;
    let settings = parse_json(
        ["settings_config", "settingsConfig", "config"]
            .iter()
            .find_map(|k| raw[*k].as_str()),
    )?;
    let mut p = json!({"name":entry.name,"appType":entry.app,"protocol":protocol_for(&entry.app)});
    if entry.app == "gemini" {
        let env = if let Some(text) = settings["env"].as_str() {
            configs::parse_env(text)?
        } else {
            settings["env"].clone()
        };
        p["apiKey"] = json!(first(&[
            &env["GEMINI_API_KEY"],
            &settings["GEMINI_API_KEY"],
            &settings["apiKey"],
            &raw["api_key"],
            &raw["apiKey"]
        ]));
        p["baseUrl"] = json!(first(&[
            &env["GOOGLE_GEMINI_BASE_URL"],
            &settings["GOOGLE_GEMINI_BASE_URL"],
            &settings["baseUrl"],
            &raw["base_url"],
            &raw["baseUrl"]
        ]));
        p["model"] = json!(first(&[
            &env["GEMINI_MODEL"],
            &settings["GEMINI_MODEL"],
            &settings["model"],
            &raw["model"]
        ]));
    } else {
        let env = &settings["env"];
        let auth = if let Some(text) = settings["auth"].as_str() {
            parse_json(Some(text))?
        } else {
            settings["auth"].clone()
        };
        let cfg = if let Some(text) = settings["config"].as_str() {
            toml::parse(text)?
        } else {
            settings["config"].clone()
        };
        let providers = &cfg["model_providers"];
        let selected = cfg["model_provider"].as_str().unwrap_or("custom");
        let custom = providers
            .get(selected)
            .or_else(|| providers.as_object()?.values().next())
            .unwrap_or(&Value::Null);
        p["apiKey"] = json!(first(&[
            &env["ANTHROPIC_AUTH_TOKEN"],
            &env["ANTHROPIC_API_KEY"],
            &auth["OPENAI_API_KEY"],
            &custom["experimental_bearer_token"],
            &settings["apiKey"],
            &settings["api_key"],
            &env["XAI_API_KEY"],
            &env["OPENAI_API_KEY"],
            &raw["api_key"],
            &raw["apiKey"]
        ]));
        p["baseUrl"] = json!(first(&[
            &env["ANTHROPIC_BASE_URL"],
            &custom["base_url"],
            &settings["baseURL"],
            &settings["baseUrl"],
            &settings["base_url"],
            &env["OPENAI_BASE_URL"],
            &env["XAI_BASE_URL"],
            &raw["base_url"],
            &raw["baseUrl"]
        ]));
        p["model"] = json!(first(&[
            &env["ANTHROPIC_MODEL"],
            &cfg["model"],
            &settings["model"],
            &raw["model"]
        ]));
        if entry.app == "claude" {
            p["claudeModelMap"] = json!({});
            for (name, key) in [
                ("opus", "ANTHROPIC_DEFAULT_OPUS_MODEL"),
                ("sonnet", "ANTHROPIC_DEFAULT_SONNET_MODEL"),
                ("haiku", "ANTHROPIC_DEFAULT_HAIKU_MODEL"),
                ("defaultModel", "ANTHROPIC_MODEL"),
            ] {
                if env[key].is_string() {
                    p["claudeModelMap"][name] = json!(text(&env[key], 256)?);
                }
            }
        }
    }
    let key = field(&p, "apiKey");
    if !configs::http_base(field(&p, "baseUrl"))
        || field(&p, "baseUrl").len() > 4096
        || key.is_empty()
        || key.len() > 16384
        || key.contains(['\r', '\n', '\0'])
        || key == "[REDACTED]"
        || key == "****"
    {
        return Err(invalid());
    }
    text(&p["name"], 512)?;
    if p["model"] == "" {
        p.as_object_mut().unwrap().remove("model");
    } else {
        text(&p["model"], 256)?;
    }
    Ok(p)
}

pub(super) fn import(core: &Core, params: &Value) -> Result<Value> {
    only(params, &["sourceIds"])?;
    let wanted = params
        .get("sourceIds")
        .map(|v| {
            let ids = v
                .as_array()
                .filter(|v| v.len() <= 10_000)
                .ok_or_else(|| Error::bad("导入所选编号无效。"))?;
            ids.iter()
                .map(|id| text(id, 512))
                .collect::<Result<Vec<_>>>()
        })
        .transpose()?;
    if !confined(&core.home, &source(core))? {
        return Ok(json!({"imported":[],"skipped":[],"warnings":["未检测到 CC Switch。"]}));
    }
    let entries = read(core, true)?;
    let mut remaining = wanted
        .as_ref()
        .map(|ids| ids.iter().copied().collect::<HashSet<_>>());
    let mut existing = core.db.providers(None)?;
    let mut pending = Vec::new();
    let mut skipped = Vec::new();
    for e in entries {
        if remaining
            .as_mut()
            .is_some_and(|set| !set.remove(e.id.as_str()))
        {
            continue;
        }
        let Ok(request) = convert(&e) else {
            skipped.push(json!({"sourceId":e.id,"reason":"不支持或缺少必要的供应商配置。"}));
            continue;
        };
        if existing.iter().any(|p| {
            ["appType", "name", "baseUrl", "apiKey"]
                .iter()
                .all(|k| p[*k] == request[*k])
        }) {
            skipped.push(json!({"sourceId":e.id,"reason":"已经导入。"}));
            continue;
        }
        existing.push(request.clone());
        pending.push(request);
    }
    if let (Some(wanted), Some(mut remaining)) = (&wanted, remaining) {
        for &id in wanted {
            if remaining.remove(id) {
                skipped.push(json!({"sourceId":id,"reason":"未找到。"}));
            }
        }
    }
    let mut imported = Vec::new();
    for request in pending {
        match core.db.create_provider(&request) {
            Ok(row) => imported.push(provider_view(&row)),
            Err(error) => {
                // 仅回收本次新建且尚未启用的条目，不改动原来的供应商。
                for item in imported.iter().rev() {
                    core.db.delete_provider(field(item, "id"))?;
                }
                return Err(error);
            }
        }
    }
    Ok(json!({"imported":imported,"skipped":skipped,"warnings":[]}))
}
