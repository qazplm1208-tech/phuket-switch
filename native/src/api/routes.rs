use super::*;
use crate::{canonical, id};
use sha2::{Digest, Sha256};
use std::collections::HashMap;

pub(crate) struct Mapping {
    pub client: &'static str,
    pub model: String,
    pub targets: Vec<usize>,
}

pub(crate) struct FillPlan {
    pub items: Vec<Mapping>,
    pub version: String,
}

// 预览和提交共享筛选与排序。条目按首次出现的顺序排列，后续同名模型只追加候选。
// 编号只在当前快照有效；界面和内核以稳定的供应商 ID 校验选择。
pub(crate) fn fill_plan(providers: &[Value], rules: &[Value], source: &str) -> Result<FillPlan> {
    let known: HashSet<_> = rules
        .iter()
        .map(|r| (canonical(field(r, "sourceClient")), field(r, "sourceModel")))
        .collect();
    let mut targets: Vec<_> = (0..providers.len()).collect();
    targets.sort_by_key(|&i| route_preference(&providers[i]));
    let mut slots = HashMap::<(&str, String), usize>::new();
    let mut items = Vec::<Mapping>::new();
    let mut hash = Sha256::new();
    // 桌面端拿到的供应商不含密钥，按同一套公开字段检测过期预览。
    serde_json::to_writer(&mut hash, &(rules, source))?;
    for i in targets {
        let p = &providers[i];
        let client = match field(p, "protocol") {
            "openai-responses" => "claude",
            "anthropic-messages" => "codex",
            _ => continue,
        };
        if source != "all" && source != client {
            continue;
        }
        let names = model_names(p);
        serde_json::to_writer(
            &mut hash,
            &(
                &p["id"],
                &p["appType"],
                &p["name"],
                &p["baseUrl"],
                &p["protocol"],
                &p["phuketGroupId"],
                &p["isCurrent"],
                &p["priority"],
                &names,
            ),
        )?;
        for model in names {
            if !model_slug(&model)
                || crate::aggregation::is_alias(&model)
                || known.contains(&(client, model.as_str()))
            {
                continue;
            }
            let index = *slots.entry((client, model.clone())).or_insert_with(|| {
                let index = items.len();
                items.push(Mapping {
                    client,
                    model,
                    targets: Vec::new(),
                });
                index
            });
            items[index].targets.push(i);
        }
    }
    if items.len() + rules.len() > 10000 {
        return Err(Error::bad("填充后会超过 10,000 条路由，请先精简模型列表。"));
    }
    Ok(FillPlan {
        items,
        version: hex::encode(hash.finalize()),
    })
}

impl FillPlan {
    fn append(
        &self,
        providers: &[Value],
        rules: &mut Vec<Value>,
        review: Option<&Value>,
    ) -> Result<()> {
        let stale =
            || Error::conflict("候选线路、模型或现有路由发生了变化。未写入，请刷新后重新确认。");
        let choices = if let Some(data) = review {
            let rows = data["choices"].as_array().ok_or_else(stale)?;
            if data["version"] != self.version || rows.len() != self.items.len() {
                return Err(stale());
            }
            Some(rows)
        } else {
            None
        };
        for (index, row) in self.items.iter().enumerate() {
            let target = if let Some(list) = choices {
                let value = list[index].as_str().ok_or_else(stale)?;
                if value.is_empty() {
                    continue;
                }
                row.targets
                    .iter()
                    .copied()
                    .find(|&i| providers[i]["id"] == value)
                    .ok_or_else(stale)?
            } else {
                row.targets[0]
            };
            rules.push(json!({"id":id(),"enabled":true,"sourceClient":row.client,"sourceModel":row.model,"targetProviderId":providers[target]["id"],"targetModel":row.model}));
        }
        Ok(())
    }
}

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
                    || crate::aggregation::is_alias(source)
                    || crate::aggregation::is_alias(target)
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
        ("POST", "/api/routes/auto-populate" | "/api/desktop/routes/apply") => {
            let review = if path == "/api/desktop/routes/apply" {
                only(
                    &params,
                    &["sourceClient", "syncCodexCatalog", "version", "choices"],
                )?;
                Some(&params)
            } else {
                only(&params, &["sourceClient", "syncCodexCatalog"])?;
                None
            };
            let source = params["sourceClient"].as_str().unwrap_or("all");
            if !matches!(source, "all" | "codex" | "claude") {
                return Err(Error::bad("此客户端不支持自动填充。"));
            }
            let sync = params["syncCodexCatalog"] == true;
            if review.is_some()
                && params.get("syncCodexCatalog").is_some()
                && sync != core.proxy_root("codex").is_some()
            {
                return Err(Error::conflict(
                    "Codex 接管状态已变化，未写入。请刷新后重新确认。",
                ));
            }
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
            let plan = fill_plan(&providers, &rules, source)?;
            plan.append(&providers, &mut rules, review)?;
            let added = rules.len() - initial;
            let list = Value::Array(rules);
            let mut result = json!({"addedCount":added});
            if sync && core.db.current("codex")?.is_some() {
                result["system"] = configs::catalog_with_routes(core, true, Some(&list))?;
            } else if added > 0 {
                core.db.set("modelRoutes", &list)?;
            }
            result["rules"] = list;
            Ok(result)
        }
        _ => Err(Error::missing("没有此路由操作。")),
    }
}
