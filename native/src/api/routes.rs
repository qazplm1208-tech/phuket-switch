use super::*;
use crate::{canonical, id};

pub(super) async fn handle(core: &Core, method: &str, path: &str, params: Value) -> Result<Value> {
    if method == "GET" {
        return core.db.get("modelRoutes");
    }
    let _guard = core.changes.lock().await;
    let providers = core.db.snapshot()?;
    match (method, path) {
        ("PUT", "/api/routes") => {
            only(&params, &["rules"])?;
            let mut rules = params["rules"]
                .as_array()
                .cloned()
                .filter(|r| r.len() <= 10000)
                .ok_or_else(|| Error::bad("路由列表无效。"))?;
            let mut ids = HashSet::new();
            for rule in &mut rules {
                only(
                    rule,
                    &[
                        "id",
                        "sourceClient",
                        "sourceModel",
                        "targetProviderId",
                        "targetModel",
                        "enabled",
                        "note",
                    ],
                )?;
                let client = canonical(field(rule, "sourceClient")).to_string();
                let source = field(rule, "sourceModel");
                let target = field(rule, "targetModel");
                if !matches!(client.as_str(), "codex" | "claude" | "deepseek-harness")
                    || (source != "*" && !model_slug(source))
                    || !rule["enabled"].is_boolean()
                    || !text(&rule["targetModel"], 256)
                    || rule
                        .get("note")
                        .is_some_and(|n| n.as_str().is_none_or(|s| s.len() > 8192))
                {
                    return Err(Error::bad("请选择有效的客户端和模型。"));
                }
                let provider = providers
                    .iter()
                    .find(|p| p["id"] == rule["targetProviderId"])
                    .ok_or_else(|| Error::bad("找不到目标供应商。"))?;
                if provider["protocol"] == "gemini-native"
                    && (client != "deepseek-harness" || !model_slug(target))
                {
                    return Err(Error::bad(
                        "Gemini 原生协议不能用于此路由，请选择兼容目标或原生客户端。",
                    ));
                }
                rule["sourceClient"] = client.into();
                if rule.get("id").is_none() {
                    rule["id"] = json!(id())
                }
                if !text(&rule["id"], 512) || !ids.insert(field(rule, "id").to_owned()) {
                    return Err(Error::bad("路由编号无效或重复。"));
                }
            }
            let catalog = rules
                .iter()
                .any(|r| r["enabled"] == true && r["sourceClient"] == "codex");
            let saved = Value::Array(rules);
            if !catalog {
                core.db.set_many(&[
                    ("modelRoutes", &saved),
                    ("codexIncludeRoutedModels", &Value::Bool(false)),
                ])?
            } else {
                core.db.set("modelRoutes", &saved)?
            }
            Ok(saved)
        }
        ("POST", "/api/routes/auto-populate") => {
            only(&params, &["sourceClient", "syncCodexCatalog"])?;
            let source = params["sourceClient"].as_str().unwrap_or("all");
            if !matches!(source, "all" | "codex" | "claude") {
                return Err(Error::bad("此客户端不支持自动填充。"));
            }
            let sync = params["syncCodexCatalog"] == true;
            if sync && core.proxy_root("codex").is_none() {
                return Err(Error::conflict("请先开启 Codex 代理接管，再同步模型目录。"));
            }
            let mut rules = core
                .db
                .get("modelRoutes")?
                .as_array()
                .cloned()
                .unwrap_or_default();
            let initial = rules.len();
            let mut known: HashSet<_> = rules
                .iter()
                .map(|r| {
                    (
                        field(r, "sourceClient").to_string(),
                        field(r, "sourceModel").to_string(),
                    )
                })
                .collect();
            for p in providers.iter() {
                let client = match field(p, "protocol") {
                    "openai-responses" => "claude",
                    "anthropic-messages" => "codex",
                    _ => continue,
                };
                if source != "all" && source != client {
                    continue;
                }
                for s in model_names(p) {
                    if model_slug(&s) && known.insert((client.to_owned(), s.clone())) {
                        rules.push(json!({"id":id(),"enabled":true,"sourceClient":client,"sourceModel":s,"targetProviderId":p["id"],"targetModel":s}));
                    }
                }
            }
            let added = rules.len() - initial;
            let list = Value::Array(rules);
            core.db.set("modelRoutes", &list)?;
            let mut result = json!({"rules":list,"addedCount":added});
            if sync && core.db.current("codex")?.is_some() {
                result["system"] = configs::catalog(core, true)?;
            }
            Ok(result)
        }
        _ => Err(Error::missing("没有此路由操作。")),
    }
}
