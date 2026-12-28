use super::{
    connection::Target,
    distinct, endpoint,
    files::{self, DESKTOP_ID, Paths, Plan},
    live::Observed,
    names, section, str_field, strip_v1,
};
use crate::{Core, Error, Result, aggregation::is_alias};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{collections::HashSet, path::PathBuf};

fn fingerprint(item: &Value) -> String {
    hex::encode(Sha256::digest(item.to_string().as_bytes()))
}

// 不在第三方配置里塞自定义标记。只认上次写入且用户未编辑的完整条目，不按模型名删除。
fn desktop_models(
    core: &Core,
    plan: &mut Plan,
    profile: &mut Value,
    target: Target<'_>,
) -> Result<()> {
    let original = core.db.get("proxyOriginalConfigs")?;
    let owned: HashSet<_> = super::strings(&original["claude"]["aggregateMenu"]).collect();
    let mut items = match profile.get_mut("inferenceModels") {
        None | Some(Value::Null) => Vec::new(),
        Some(Value::Array(rows)) => std::mem::take(rows),
        _ => {
            return Err(Error::conflict(
                "Claude Desktop 的模型列表格式无效，未覆盖原配置。",
            ));
        }
    };
    if !owned.is_empty() {
        items.retain(|item| !owned.contains(fingerprint(item).as_str()));
    }
    if let Some(rows) = target.models {
        let mut added = Vec::new();
        let mut seen: HashSet<_> = items
            .iter()
            .map(|m| str_field(m, "name").to_owned())
            .collect();
        for row in rows {
            if seen.insert(str_field(row, "id").to_owned()) {
                let item = json!({"name":row["id"], "labelOverride":row["displayName"]});
                added.push(fingerprint(&item));
                items.push(item);
            }
        }
        plan.claude_menu = Some(json!(added));
    } else if items.is_empty() {
        let p = target.p;
        let preferred =
            ["opus", "sonnet", "haiku", "defaultModel"].map(|k| str_field(&p["claudeModelMap"], k));
        let models = distinct(
            preferred
                .into_iter()
                .chain(names(p))
                .filter(|m| !is_alias(m)),
        );
        items.extend(
            models
                .into_iter()
                .take(8)
                .map(|name| json!({"name":name,"supports1m":true})),
        );
    }
    profile["inferenceModels"] = Value::Array(items);
    Ok(())
}

fn detect(core: &Core, f: &Paths) -> (bool, bool) {
    let cli = files::exists(core, &f.mcp) || files::exists(core, f.claude.parent().unwrap());
    let desktop = files::exists(core, f.meta.parent().unwrap());
    (cli, desktop)
}

pub(super) fn active(f: &Paths, meta: &Value) -> PathBuf {
    let name = str_field(meta, "appliedId");
    if !files::valid_id(name) {
        return f.profile.clone();
    }
    f.meta.with_file_name(format!("{name}.json"))
}

fn desktop_plan(
    core: &Core,
    f: &Paths,
    plan: &mut Plan,
    target: Target<'_>,
    base: String,
    key: &str,
) -> Result<()> {
    let mut meta = plan.json(core, &f.meta)?;
    let source = active(f, &meta);
    let mut entries: Vec<Value> = meta["entries"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|v| !str_field(v, "id").is_empty() && !str_field(v, "name").is_empty())
        .cloned()
        .collect();
    let mut own = entries
        .iter()
        .find(|v| v["id"] == DESKTOP_ID)
        .cloned()
        .unwrap_or_else(|| json!({}));
    own["id"] = json!(DESKTOP_ID);
    own["name"] = json!("Phuket Switch");
    entries.retain(|v| v["id"] != DESKTOP_ID);
    entries.push(own);
    meta["entries"] = Value::Array(entries);
    meta["appliedId"] = json!(DESKTOP_ID);
    let existing = plan.read(core, &f.profile)?;
    let prior = if existing.is_none() && source != f.profile {
        // 外部档案只作首次迁移的模板，损坏的内容不导入，也不修改原件。
        files::parse_json(plan.read(core, &source)?).unwrap_or_else(|_| json!({}))
    } else {
        files::parse_json(existing)?
    };
    let mut profile = json!({
        "desktopHome":"standard","inferenceModelPricingEnabled":true,"inferenceModelPricingMultiplier":1,
        "coworkEgressAllowedHosts":["*"],"builtinBrowserEnabled":true,"disableDeploymentModeChooser":true
    });
    profile
        .as_object_mut()
        .unwrap()
        .extend(prior.as_object().unwrap().clone());
    profile["inferenceProvider"] = json!("gateway");
    profile["inferenceCredentialKind"] = json!("static");
    profile["inferenceGatewayAuthScheme"] = json!("bearer");
    profile["inferenceGatewayBaseUrl"] = json!(base);
    profile["inferenceGatewayApiKey"] = json!(key);
    desktop_models(core, plan, &mut profile, target)?;
    plan.put_json(core, &f.meta, &meta)?;
    plan.put_json(core, &f.profile, &profile)
}

pub(super) const DISCOVERY: &str = "CLAUDE_CODE_ENABLE_GATEWAY_MODEL_DISCOVERY";

// 只记发现开关的旧值，不复制整个环境。空对象表示此前没有设置；不动用户后来改过的值。
fn discovery(core: &Core, plan: &mut Plan, env: &mut Value, aggregate: bool) -> Result<()> {
    let original = core.db.get("proxyOriginalConfigs")?;
    let saved = original["claude"].get("aggregateDiscovery");
    if aggregate {
        let mut previous = json!({});
        if let Some(value) = env.get(DISCOVERY) {
            previous["value"] = value.clone();
        }
        if env[DISCOVERY] == "1"
            && let Some(old) = saved
        {
            previous = old.clone();
        }
        if !valid_discovery(&previous) {
            return Err(Error::conflict(
                "Claude Code 的模型发现开关格式无法安全保存，未覆盖原配置。",
            ));
        }
        plan.claude_discovery = Some(previous);
        env[DISCOVERY] = json!("1");
    } else if let Some(previous) = saved
        && env[DISCOVERY] == "1"
    {
        if !valid_discovery(previous) {
            return Err(Error::conflict(
                "Claude Code 原模型发现开关记录无效，请核对备份。",
            ));
        }
        if let Some(value) = previous.get("value") {
            env[DISCOVERY] = value.clone();
        } else {
            env.as_object_mut().unwrap().remove(DISCOVERY);
        }
    }
    Ok(())
}

pub(super) fn valid_discovery(saved: &Value) -> bool {
    saved.as_object().is_some_and(|o| {
        o.is_empty()
            || o.len() == 1
                && o.get("value").is_some_and(|v| {
                    v.is_boolean()
                        || v.is_null()
                        || v == 0
                        || v == 1
                        || v.as_str().is_some_and(|s| {
                            matches!(
                                s.trim().to_ascii_lowercase().as_str(),
                                "" | "0"
                                    | "1"
                                    | "true"
                                    | "false"
                                    | "on"
                                    | "off"
                                    | "yes"
                                    | "no"
                                    | "enabled"
                                    | "disabled"
                            )
                        })
                })
    })
}

fn cli_models(core: &Core, plan: &mut Plan, env: &mut Value, target: Target<'_>) -> Result<()> {
    for (variable, field) in [
        ("ANTHROPIC_MODEL", "defaultModel"),
        ("ANTHROPIC_DEFAULT_OPUS_MODEL", "opus"),
        ("ANTHROPIC_DEFAULT_SONNET_MODEL", "sonnet"),
        ("ANTHROPIC_DEFAULT_HAIKU_MODEL", "haiku"),
        ("ANTHROPIC_CUSTOM_MODEL_OPTION", ""),
    ] {
        let desired = if field.is_empty() {
            // CLI 只提供一个额外选项，用户已配置时不占用。
            target
                .models
                .filter(|_| env.get(variable).is_none() || is_alias(str_field(env, variable)))
                .and_then(|rows| rows.iter().find(|row| row["providerId"] != target.p["id"]))
                .and_then(|row| row["id"].as_str())
        } else {
            target
                .mapped(str_field(&target.p["claudeModelMap"], field))
                .or_else(|| {
                    (field == "defaultModel" && target.models.is_some())
                        .then(|| target.default_model())
                })
        };
        if let Some(value) = super::connection::model_preference(
            core,
            plan,
            target,
            variable,
            env.get(variable),
            desired,
        )? {
            env[variable] = value;
        } else {
            env.as_object_mut().unwrap().remove(variable);
        }
    }
    Ok(())
}

pub(super) fn refresh(core: &Core, f: &Paths, plan: &mut Plan, target: Target<'_>) -> Result<()> {
    let settings = core.db.get("proxySettings")?;
    let mut cli = plan.json(core, &f.claude)?;
    if super::live::at_proxy(
        "claude",
        str_field(&cli["env"], "ANTHROPIC_BASE_URL"),
        &settings,
    ) {
        cli_models(core, plan, &mut cli["env"], target)?;
        plan.put_json(core, &f.claude, &cli)?;
    }
    let mut profile = plan.json(core, &f.profile)?;
    if super::live::at_proxy(
        "claude-desktop",
        str_field(&profile, "inferenceGatewayBaseUrl"),
        &settings,
    ) {
        desktop_models(core, plan, &mut profile, target)?;
        plan.put_json(core, &f.profile, &profile)?;
    }
    Ok(())
}

pub(super) fn plan(core: &Core, f: &Paths, plan: &mut Plan, target: Target<'_>) -> Result<()> {
    let Target { p, proxy, .. } = target;
    let (base, key) = endpoint(p, proxy)?;
    // 无法安全检查任一安装路径时，不能把它当作未安装而只写另一端。
    for path in [&f.claude, &f.meta, &f.mcp] {
        files::check_path(core, path)?;
    }
    let (cli, desktop) = detect(core, f);
    if cli || !desktop {
        let mut settings = plan.json(core, &f.claude)?;
        let env = section(&mut settings, "env")?;
        let aggregate = target.models.is_some();
        discovery(core, plan, env, aggregate)?;
        env["ANTHROPIC_BASE_URL"] = if aggregate {
            json!(format!("{}/claude", strip_v1(base)))
        } else {
            json!(strip_v1(base))
        };
        env["ANTHROPIC_AUTH_TOKEN"] = json!(key);
        cli_models(core, plan, env, target)?;
        plan.put_json(core, &f.claude, &settings)?;
    }
    if desktop {
        let base = if proxy.is_some() {
            format!("{}/claude-desktop", strip_v1(base))
        } else {
            strip_v1(base).to_owned()
        };
        desktop_plan(core, f, plan, target, base, key)?;
    }
    Ok(())
}

pub(super) struct Installation {
    pub client: &'static str,
    pub files: Vec<PathBuf>,
    pub detected: bool,
    pub failed: bool,
    pub observed: Observed,
}

pub(super) fn observe_cli(doc: &Value) -> Observed {
    let env = &doc["env"];
    let mut observed = Observed::from_fields(
        env,
        "ANTHROPIC_BASE_URL",
        "ANTHROPIC_MODEL",
        "ANTHROPIC_AUTH_TOKEN",
    );
    if observed.key.is_empty() {
        observed.key = str_field(env, "ANTHROPIC_API_KEY").to_owned();
    }
    observed
}

pub(super) fn observe_desktop(doc: &Value) -> Observed {
    let first = &doc["inferenceModels"][0];
    let mut observed = Observed::from_fields(
        doc,
        "inferenceGatewayBaseUrl",
        "unused",
        "inferenceGatewayApiKey",
    );
    observed.model = first["labelOverride"]
        .as_str()
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| str_field(first, "name"))
        .to_owned();
    observed
}

pub(super) fn read(core: &Core, f: &Paths) -> Vec<Installation> {
    let (cli, desktop) = detect(core, f);
    let mut result = Vec::new();
    if cli || !desktop {
        let doc = files::text(core, &f.claude).and_then(|s| files::parse_json(s.as_deref()));
        let failed = doc.is_err();
        let doc = doc.unwrap_or_default();
        let observed = observe_cli(&doc);
        result.push(Installation {
            client: "claude",
            files: vec![f.claude.clone()],
            detected: cli,
            failed,
            observed,
        });
    }
    if desktop {
        let mut profile = f.profile.clone();
        let doc = (|| -> Result<Value> {
            let meta = files::parse_json(files::text(core, &f.meta)?.as_deref())?;
            profile = active(f, &meta);
            files::parse_json(files::text(core, &profile)?.as_deref())
        })();
        let failed = doc.is_err();
        let doc = doc.unwrap_or_default();
        let observed = observe_desktop(&doc);
        result.push(Installation {
            client: "claude-desktop",
            files: vec![f.meta.clone(), profile],
            detected: true,
            failed,
            observed,
        });
    }
    result
}
