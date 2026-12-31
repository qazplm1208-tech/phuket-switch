use super::{Session, newapi::catalog, views};
use crate::{Core, Result};
use serde_json::{Value, json};
use std::collections::HashMap;

pub(crate) fn classify(mut group: Value) -> Value {
    let identity = format!(
        "{} {}",
        group["platform"].as_str().unwrap_or_default(),
        group["name"].as_str().unwrap_or_default()
    )
    .to_ascii_lowercase();
    let has = |names: &[&str]| names.iter().any(|n| identity.contains(n));
    let (category, protocol, apps) = if group["id"] == 32 || has(&["生图", "image"]) {
        ("image_prompt", Value::Null, json!([]))
    } else if group["id"] == 129 || has(&["视频", "video"]) {
        ("media_coming_soon", Value::Null, json!([]))
    } else if has(&["antigravity", "反重力"]) {
        (
            "antigravity",
            json!("gemini-native"),
            json!([
                "antigravity",
                "gemini",
                "claude",
                "codex",
                "deepseek-harness"
            ]),
        )
    } else if has(&["gemini"]) {
        (
            "gemini",
            json!("gemini-native"),
            json!([
                "gemini",
                "antigravity",
                "claude",
                "codex",
                "deepseek-harness"
            ]),
        )
    } else if has(&["anthropic", "claude"]) {
        (
            "claude",
            json!("anthropic-messages"),
            json!(["claude", "deepseek-harness"]),
        )
    } else {
        let category = if has(&["deepseek", "kimi", "glm", "zhipu", "moonshot"]) {
            "domestic"
        } else if has(&["grok", "xai"]) {
            "grok"
        } else if has(&["openai", "gpt"]) {
            "gpt"
        } else {
            "domestic"
        };
        let apps = if has(&["deepseek"]) {
            json!(["deepseek-harness", "codex", "gpt-native"])
        } else {
            json!(["codex", "deepseek-harness", "gpt-native"])
        };
        (category, json!("openai-responses"), apps)
    };
    group["adapterCategory"] = json!(category);
    group["protocol"] = protocol;
    group["supportedAppTypes"] = apps;
    group
}

/// 断网时仅供展示，不赋予账号权限、不填入可用模型。
fn reference() -> Vec<Value> {
    [
        (49, "Pro 500", "openai", 0.18),
        (142, "VIP专属分组 Pro 500", "openai", 0.16),
        (153, "Pro500 ultrafast", "openai", 0.5),
        (154, "Pro500 ultrafast 下游", "openai", 1.0),
        (155, "Only astra", "openai", 0.08),
        (136, "下游Pro500分组", "openai", 1.0),
        (65, "0.50 官方GPT", "openai", 0.5),
        (107, "1.2 Claude CC MAX 不含Fable", "anthropic", 1.1),
        (138, "1.6 CCMax 0注入 含Fable5-2", "anthropic", 1.6),
        (25, "0.15 Claude-kiro渠道", "anthropic", 0.15),
        (127, "Deepseek-1017", "deepseek", 0.6),
        (32, "生图-image", "openai", 1.0),
        (132, "0.6 gemini", "gemini", 0.6),
        (124, "0.35 Gemini", "gemini", 0.35),
    ]
    .into_iter()
    .map(|(id, name, platform, rate)| {
        classify(
            json!({"id":id,"name":name,"platform":platform,"rate_multiplier":rate,
            "standard_rate_multiplier":rate,"is_exclusive":id==142,"status":"unknown",
            "description":"","models":[]}),
        )
    })
    .collect()
}

pub(super) async fn merged(session: &Session<'_>) -> Result<Vec<Value>> {
    let newapi = if session.signed_in {
        session.is_newapi()
    } else {
        session.public_newapi().await?
    };
    if newapi {
        return catalog::merged(session).await;
    }
    let plaza = session.get("model-plaza", &Value::Null);
    let (public, available, rates) = if session.signed_in {
        let (public, available, rates) = tokio::join!(
            plaza,
            session.get("groups/available", &Value::Null),
            session.get("groups/rates", &Value::Null)
        );
        (
            public.unwrap_or_default(),
            available?,
            rates.unwrap_or_default(),
        )
    } else {
        let Ok(public) = plaza.await else {
            session.check()?;
            return Ok(reference());
        };
        (public, Value::Null, Value::Null)
    };
    session.check()?;
    // 数字和字符串编号共用索引；保留目录顺序和在账号列表里省略的模型、资费。
    let mut index = HashMap::new();
    let mut merged: Vec<Value> = Vec::new();
    for row in views::rows(&public, "groups")
        .into_iter()
        .chain(views::rows(&available, "groups"))
    {
        let Some(id) =
            views::integer(&row["id"]).filter(|id| *id > 0 && !catalog::is_group_id(*id))
        else {
            continue;
        };
        let pos = *index.entry(id).or_insert_with(|| {
            merged.push(json!({"id":id,"models":[]}));
            merged.len() - 1
        });
        let group = &mut merged[pos];
        for (k, value) in row.as_object().into_iter().flatten() {
            if k == "id" || (k == "models" && value.as_array().is_none_or(Vec::is_empty)) {
                continue;
            }
            group[k] = value.clone();
        }
    }
    let by_id = rates.get("rates").unwrap_or(&rates);
    let mut overrides = HashMap::new();
    for row in views::rows(by_id, "groups") {
        if let Some(id) = views::integer(&row["group_id"]).or_else(|| views::integer(&row["id"])) {
            overrides.insert(id, row);
        }
    }
    Ok(merged
        .into_iter()
        .map(|row| {
            let mut group = views::metadata(&row);
            let id = row["id"].as_i64().unwrap_or_default();
            let rate = by_id
                .get(id.to_string())
                .or_else(|| overrides.get(&id).copied());
            if let Some(value) = rate.and_then(|v| {
                views::numeric(v)
                    .or_else(|| views::numeric(&v["rate_multiplier"]))
                    .or_else(|| views::numeric(&v["user_rate_multiplier"]))
            }) {
                group["rate_multiplier"] = value;
            }
            group["models"] = Value::Array(
                views::rows(&row["models"], "")
                    .into_iter()
                    .map(views::group_model)
                    .collect(),
            );
            classify(group)
        })
        .collect())
}

pub(super) fn can_create(group: &Value, account: &Value) -> bool {
    let available = group["protocol"].is_string() || group["adapterCategory"] == "image_prompt";
    let exclusive = group["is_exclusive"] == true;
    let authorized = account["allowed_groups"].as_array().is_none_or(|ids| {
        ids.iter()
            .any(|id| views::integer(id) == group["id"].as_i64())
    });
    available
        && group["status"] == "active"
        && group["operating_access"]["allowed"] != false
        && (!exclusive || authorized)
}

pub(super) fn supports(group: &Value, app: &str) -> bool {
    group["supportedAppTypes"]
        .as_array()
        .is_some_and(|apps| apps.iter().any(|a| a == app))
}

pub(super) fn endpoint(core: &Core, group: &Value, protocol: &str) -> String {
    let base = core.base_url.trim_end_matches('/');
    match protocol {
        "openai-responses" => format!("{base}/v1"),
        _ if group["adapterCategory"] == "antigravity" => format!("{base}/antigravity"),
        _ => base.to_owned(),
    }
}

pub(super) fn allowed_models(group: &Value) -> Vec<String> {
    let access = &group["operating_access"];
    if access["allowed"] == false {
        return Vec::new();
    }
    let restricted = access["model_restrictions"] == true;
    group["models"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|row| row["operating_access"]["allowed"] != false)
        .filter_map(|row| row["name"].as_str())
        .map(str::trim)
        .filter(|name| valid_model(name))
        .filter(|name| {
            !restricted
                || (access["allowed_models"]
                    .as_array()
                    .is_none_or(|a| a.iter().any(|v| v == *name))
                    && !access["denied_models"]
                        .as_array()
                        .is_some_and(|a| a.iter().any(|v| v == *name)))
        })
        .map(str::to_owned)
        .collect()
}

pub(super) fn valid_model(name: &str) -> bool {
    !name.is_empty() && name.encode_utf16().count() <= 256 && !name.chars().any(char::is_control)
}
