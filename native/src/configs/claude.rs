use super::{
    distinct, endpoint,
    files::{self, DESKTOP_ID, Paths, Plan},
    live::Observed,
    names, section, str_field, strip_v1,
};
use crate::{Core, Result};
use serde_json::{Value, json};
use std::path::PathBuf;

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
    p: &Value,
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
    if !profile["inferenceModels"].as_array().is_some_and(|arr| {
        !arr.is_empty() && arr.iter().all(|m| !str_field(m, "name").trim().is_empty())
    }) {
        let preferred =
            ["opus", "sonnet", "haiku", "defaultModel"].map(|k| str_field(&p["claudeModelMap"], k));
        let models = distinct(preferred.into_iter().chain(names(p)));
        profile["inferenceModels"] = Value::Array(
            models
                .into_iter()
                .take(8)
                .map(|name| json!({"name":name,"supports1m":true}))
                .collect(),
        );
    }
    plan.put_json(core, &f.meta, &meta)?;
    plan.put_json(core, &f.profile, &profile)
}

pub(super) fn plan(
    core: &Core,
    f: &Paths,
    plan: &mut Plan,
    p: &Value,
    proxy: Option<&str>,
) -> Result<()> {
    let (base, key) = endpoint(p, proxy)?;
    // 无法安全检查任一安装路径时，不能把它当作未安装而只写另一端。
    for path in [&f.claude, &f.meta, &f.mcp] {
        files::check_path(core, path)?;
    }
    let (cli, desktop) = detect(core, f);
    if cli || !desktop {
        let mut settings = plan.json(core, &f.claude)?;
        let env = section(&mut settings, "env")?;
        env["ANTHROPIC_BASE_URL"] = json!(strip_v1(base));
        env["ANTHROPIC_AUTH_TOKEN"] = json!(key);
        for (variable, field) in [
            ("ANTHROPIC_MODEL", "defaultModel"),
            ("ANTHROPIC_DEFAULT_OPUS_MODEL", "opus"),
            ("ANTHROPIC_DEFAULT_SONNET_MODEL", "sonnet"),
            ("ANTHROPIC_DEFAULT_HAIKU_MODEL", "haiku"),
        ] {
            let value = str_field(&p["claudeModelMap"], field);
            if !value.is_empty() {
                env[variable] = json!(value);
            }
        }
        plan.put_json(core, &f.claude, &settings)?;
    }
    if desktop {
        let base = if proxy.is_some() {
            format!("{}/claude-desktop", strip_v1(base))
        } else {
            strip_v1(base).to_owned()
        };
        desktop_plan(core, f, plan, p, base, key)?;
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
