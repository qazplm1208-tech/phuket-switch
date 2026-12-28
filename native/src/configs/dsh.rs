use super::{
    connection::Target,
    domestic, endpoint,
    files::{self, Paths, Plan},
    http_base,
    live::Observed,
    preview, str_field, strip_beta, strip_v1,
};
use crate::{Core, Error, Result};
use serde_json::{Value, json};
use serde_yaml::{Mapping, Value as Yaml};

const PROVIDER: &str = "phuket-switch";
const KEY: &str = "PHUKET_SWITCH_API_KEY";
const LLM: &str = "llm-pi-ai";
const AGENT: &str = "agent-default-model";
const LIMIT: usize = 16 * 1024 * 1024;
const JS: &str = "!phuket-switch-cordis-js";

fn invalid() -> Error {
    Error::conflict("DeepSeek Harness YAML 配置结构无效或过于复杂，未修改。")
}

fn validate(value: &Yaml, depth: usize, nodes: &mut usize, bytes: &mut usize) -> Result<()> {
    *nodes += 1;
    if *nodes > 250_000 || depth > 100 || *bytes > LIMIT {
        return Err(invalid());
    }
    match value {
        Yaml::Sequence(items) => {
            for v in items {
                validate(v, depth + 1, nodes, bytes)?;
            }
        }
        Yaml::Mapping(map) => {
            for (k, v) in map {
                *bytes += k.as_str().ok_or_else(invalid)?.len();
                validate(v, depth + 1, nodes, bytes)?;
            }
        }
        Yaml::String(text) => *bytes += text.len(),
        Yaml::Tagged(tagged) => {
            if tagged.tag != JS
                || !matches!(
                    tagged.value,
                    Yaml::String(_) | Yaml::Number(_) | Yaml::Bool(_) | Yaml::Null
                )
            {
                return Err(invalid());
            }
            validate(&tagged.value, depth + 1, nodes, bytes)?;
        }
        _ => {}
    }
    if *bytes > LIMIT {
        return Err(invalid());
    }
    Ok(())
}

fn load(raw: Option<&str>, credentials: bool) -> Result<Yaml> {
    let src = raw.unwrap_or_default().trim_start_matches('\u{feff}');
    if src
        .lines()
        .all(|s| s.trim().is_empty() || s.trim_start().starts_with('#'))
    {
        return Ok(if credentials {
            Yaml::Mapping(Mapping::new())
        } else {
            Yaml::Sequence(Vec::new())
        });
    }
    // serde_yaml 会忽略未知全局标签。把 Cordis 的表达式标为本地标量标签，只往返原文，不执行。
    if src.len() > LIMIT || src.contains(JS) || src.contains("%TAG") {
        return Err(invalid());
    }
    let yaml = src.replace("!!js", JS);
    if super::matches_re!(r"(?m)(?:^|[\s\[\{,])(?:!!|!<)", &yaml) {
        return Err(invalid());
    }
    let mut value: Yaml = serde_yaml::from_str(&yaml).map_err(|_| invalid())?;
    validate(&value, 0, &mut 0, &mut 0)?;
    value.apply_merge().map_err(|_| invalid())?;
    if !(credentials && value.is_mapping() || !credentials && value.is_sequence()) {
        return Err(invalid());
    }
    Ok(value)
}

fn dump(value: &Yaml) -> Result<String> {
    let text = serde_yaml::to_string(value)
        .map_err(|_| invalid())?
        .replace(JS, "!!js");
    if text.len() > LIMIT {
        return Err(invalid());
    }
    Ok(text)
}

fn mask(value: &mut Yaml, credentials: bool, private: bool) {
    match value {
        Yaml::Sequence(items) => {
            for v in items {
                mask(v, credentials, private);
            }
        }
        Yaml::Mapping(map) => {
            for (key, v) in map.iter_mut() {
                let key = key.as_str().unwrap_or_default();
                if private || credentials && matches!(key, "records" | "refs") {
                    mask(v, credentials, true);
                } else if preview::secret(key) {
                    *v = Yaml::from("[REDACTED]");
                } else {
                    mask(v, credentials, false);
                }
            }
        }
        _ if private => *value = Yaml::from("[REDACTED]"),
        Yaml::Tagged(v) => v.value = Yaml::from("[REDACTED]"),
        _ => {}
    }
}

pub(super) fn redact(text: &str, credentials: bool) -> Result<String> {
    let mut doc = load(Some(text), credentials)?;
    mask(&mut doc, credentials, false);
    dump(&doc)
}

pub(super) fn wire(p: &Value, proxy: Option<&str>) -> (&'static str, String) {
    let local = proxy.map(|root| format!("{}/deepseek-harness", strip_v1(root)));
    let base = local.as_deref().unwrap_or_else(|| str_field(p, "baseUrl"));
    match str_field(p, "protocol") {
        "anthropic-messages" => ("anthropic-messages", strip_v1(base).to_owned()),
        "gemini-native" => (
            "google-generative-ai",
            format!("{}/v1beta", strip_beta(base)),
        ),
        _ => (
            if domestic(p) {
                "openai-completions"
            } else {
                "openai-responses"
            },
            format!("{}/v1", strip_v1(base)),
        ),
    }
}

fn map<'a>(parent: &'a mut Yaml, key: &str) -> Result<&'a mut Yaml> {
    let value = parent
        .as_mapping_mut()
        .ok_or_else(invalid)?
        .entry(Yaml::from(key))
        .or_insert_with(|| Yaml::Mapping(Mapping::new()));
    if !value.is_mapping() {
        return Err(invalid());
    }
    Ok(value)
}

fn upsert<'a>(patch: &'a mut Vec<Yaml>, id: &str) -> Result<&'a mut Yaml> {
    let pos = patch
        .iter()
        .position(|item| item["id"].as_str() == Some(id))
        .unwrap_or_else(|| {
            patch.push(Yaml::Mapping(Mapping::new()));
            patch.len() - 1
        });
    let item = &mut patch[pos];
    item["id"] = Yaml::from(id);
    item["name"] = Yaml::from(format!("@deepseek-ai/dsh-{id}"));
    map(item, "config")
}

fn menu(target: Target<'_>) -> Value {
    Value::Array(target.ids().into_iter().enumerate().map(|(index,id)| {
        let name = target.models.map_or(id, |rows| str_field(&rows[index], "displayName"));
        json!({"id":id,"name":name,"input":["text","image"],
            "reasoningEfforts":{"off":null,"low":"low","medium":"medium","high":"high","xhigh":"xhigh","max":"max"}})
    }).collect())
}

pub(super) fn refresh(core: &Core, f: &Paths, plan: &mut Plan, target: Target<'_>) -> Result<()> {
    let mut patch = load(plan.read(core, &f.patch)?, false)?;
    let items = patch.as_sequence_mut().ok_or_else(invalid)?;
    let providers = map(upsert(items, LLM)?, "providers")?;
    let entry = providers.get_mut(PROVIDER).ok_or_else(invalid)?;
    let (api, base) = wire(target.p, target.proxy);
    if entry["baseURL"] != base || entry["api"] != api {
        return Err(Error::conflict(
            "DeepSeek Harness 线路已变化，请重新同步连接模式。",
        ));
    }
    entry["models"] = serde_yaml::to_value(menu(target)).map_err(|_| invalid())?;
    entry["displayName"] = Yaml::from(str_field(target.p, "name"));
    let agent = upsert(items, AGENT)?;
    if agent["provider"] == PROVIDER
        && !target
            .ids()
            .contains(&agent["model"].as_str().unwrap_or_default())
    {
        agent["model"] = Yaml::from(target.default_model());
    }
    plan.put(core, &f.patch, dump(&patch)?)
}

pub(super) fn plan(core: &Core, f: &Paths, plan: &mut Plan, target: Target<'_>) -> Result<()> {
    let Target { p, proxy, .. } = target;
    let (_, key) = endpoint(p, proxy)?;
    let mut credentials = load(plan.read(core, &f.credentials)?, true)?;
    let mut patch = load(plan.read(core, &f.patch)?, false)?;
    let models = target.ids();
    let first = models
        .first()
        .ok_or_else(|| Error::conflict("请先为 DeepSeek Harness 供应商选择模型。"))?;
    if credentials.get("version").is_none() {
        credentials["version"] = Yaml::from(1);
    }
    if credentials.get("records").is_none() {
        credentials["records"] = Yaml::Mapping(Mapping::new());
    }
    map(&mut credentials, "refs")?[KEY] = Yaml::from(key);
    let (api, base) = wire(p, proxy);
    let provider = json!({"displayName":p["name"],"apiKeyEnv":KEY,"api":api,"baseURL":base,
        "models":menu(target)});
    let patch_items = patch.as_sequence_mut().ok_or_else(invalid)?;
    map(upsert(patch_items, LLM)?, "providers")?[PROVIDER] =
        serde_yaml::to_value(provider).map_err(|_| invalid())?;
    let agent = upsert(patch_items, AGENT)?;
    agent["provider"] = Yaml::from(PROVIDER);
    agent["model"] = Yaml::from(*first);
    if agent.get("reasoningEffort").is_none() {
        agent["reasoningEffort"] = Yaml::from("max");
    }
    plan.put(core, &f.credentials, dump(&credentials)?)?;
    plan.put(core, &f.patch, dump(&patch)?)
}

fn object<'a>(parent: &'a Yaml, key: &str) -> Result<&'a Yaml> {
    match parent.get(key) {
        Some(v) if v.is_mapping() => Ok(v),
        None => Ok(&Yaml::Null),
        _ => Err(invalid()),
    }
}

pub(super) fn read(core: &Core, f: &Paths) -> Result<Observed> {
    observe(
        files::text(core, &f.patch)?.as_deref(),
        files::text(core, &f.credentials)?.as_deref(),
    )
}

pub(super) fn observe(patch: Option<&str>, credentials: Option<&str>) -> Result<Observed> {
    let patch = load(patch, false)?;
    let credentials = load(credentials, true)?;
    let items = patch.as_sequence().ok_or_else(invalid)?;
    let plugin = |name: &str| {
        items
            .iter()
            .find(|i| i["id"].as_str() == Some(name))
            .unwrap_or(&Yaml::Null)
    };
    let selection = object(plugin(AGENT), "config")?;
    let providers = object(object(plugin(LLM), "config")?, "providers")?;
    let provider = object(
        providers,
        selection["provider"].as_str().unwrap_or_default(),
    )?;
    let refs = object(&credentials, "refs")?;
    let key = provider["apiKeyEnv"]
        .as_str()
        .and_then(|k| refs.get(k))
        .and_then(Yaml::as_str)
        .unwrap_or_default();
    let base = provider["baseURL"]
        .as_str()
        .filter(|s| http_base(s))
        .unwrap_or_default();
    Ok(Observed {
        base: base.to_owned(),
        key: key.to_owned(),
        provider_label: provider["displayName"]
            .as_str()
            .unwrap_or_default()
            .to_owned(),
        model: selection["model"].as_str().unwrap_or_default().to_owned(),
        api: provider["api"].as_str().map(str::to_owned),
        ..Observed::default()
    })
}
