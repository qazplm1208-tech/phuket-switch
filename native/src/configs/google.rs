use super::{
    agy,
    connection::{Target, model_preference},
    endpoint,
    files::{self, Paths, Plan},
    http_base,
    live::Observed,
    preview, section, str_field, strip_beta, strip_v1,
};
use crate::{Core, Error, Result};
use percent_encoding::{AsciiSet, NON_ALPHANUMERIC, utf8_percent_encode};
use serde_json::{Value, json};
use std::{
    collections::{HashMap, HashSet},
    ops::Range,
    sync::LazyLock,
};

const URI_CHARS: &AsciiSet = &NON_ALPHANUMERIC
    .remove(b'-')
    .remove(b'_')
    .remove(b'.')
    .remove(b'!')
    .remove(b'~')
    .remove(b'*')
    .remove(b'\'')
    .remove(b'(')
    .remove(b')');
const BASE: &str = "GOOGLE_GEMINI_BASE_URL";
const KEY: &str = "GEMINI_API_KEY";
const MODEL: &str = "GEMINI_MODEL";

struct Field<'a> {
    key: &'a str,
    span: Range<usize>,
    value: String,
}

fn env_error() -> Error {
    Error::conflict("无法安全解析或更新 Gemini .env，请检查引号及换行。")
}

// 整条读取被引号包围的多行值；不把字符串里的伪赋值当作下一条变量。
fn fields(text: &str) -> Result<Vec<Field<'_>>> {
    static ASSIGN: LazyLock<regex::Regex> = LazyLock::new(|| {
        regex::Regex::new(r"(?m)^[\t \u{feff}]*(?:export[\t ]+)?([A-Za-z0-9_.-]+)[\t ]*=[\t ]*")
            .unwrap()
    });
    let bytes = text.as_bytes();
    let mut at = 0;
    let mut fields = Vec::new();
    while let Some(caps) = ASSIGN.captures_at(text, at) {
        let key = caps.get(1).unwrap().as_str();
        let start = caps.get(0).unwrap().end();
        let end;
        let value;
        if let Some(&quote @ (b'\'' | b'"' | b'\x60')) = bytes.get(start) {
            let mut pos = start + 1;
            while pos < bytes.len() && bytes[pos] != quote {
                if bytes[pos] == b'\\' && quote == b'"' {
                    pos += 1;
                }
                pos += 1;
            }
            if pos >= bytes.len() {
                return Err(env_error());
            }
            end = pos + 1;
            let rest = text[end..]
                .split(['\r', '\n'])
                .next()
                .unwrap_or_default()
                .trim_start();
            if !rest.is_empty() && !rest.starts_with('#') {
                return Err(env_error());
            }
            let raw = &text[start + 1..pos];
            value = if quote == b'"' {
                raw.replace("\\n", "\n").replace("\\r", "\r")
            } else {
                raw.to_owned()
            };
        } else {
            let bare = text[start..]
                .split(['#', '\r', '\n'])
                .next()
                .unwrap_or_default()
                .trim_end_matches([' ', '\t']);
            end = start + bare.len();
            value = bare.to_owned();
        }
        fields.push(Field {
            key,
            span: start..end,
            value,
        });
        let Some(nl) = text[end..].find('\n') else {
            break;
        };
        at = end + nl + 1;
    }
    Ok(fields)
}

pub(crate) fn parse_env(text: &str) -> Result<Value> {
    let mut env = json!({});
    for field in fields(text)? {
        env[field.key] = json!(field.value);
    }
    Ok(env)
}

fn literal(value: &str) -> Result<String> {
    if value.contains(['\r', '\n', '\0']) {
        return Err(env_error());
    }
    if !value.contains(['#', '\'', '"', '\x60']) && !value.chars().any(char::is_whitespace) {
        return Ok(value.to_owned());
    }
    if !value.contains('\'') {
        return Ok(format!("'{value}'"));
    }
    if !value.contains(['"', '\\']) {
        return Ok(format!("\"{value}\""));
    }
    Err(env_error())
}

fn update(text: &str, vars: &[(&str, &str)]) -> Result<String> {
    let eol = if text.contains("\r\n") { "\r\n" } else { "\n" };
    let mut result = String::with_capacity(text.len());
    let mut seen = HashSet::new();
    let mut at = 0;
    for field in fields(text)? {
        let Some((_, value)) = vars.iter().find(|(name, _)| *name == field.key) else {
            continue;
        };
        seen.insert(field.key);
        result.push_str(&text[at..field.span.start]);
        result.push_str(&literal(value)?);
        at = field.span.end;
    }
    result.push_str(&text[at..]);
    for &(key, value) in vars {
        if seen.contains(key) {
            continue;
        }
        if !result.is_empty() && !result.ends_with('\n') {
            result.push_str(eol);
        }
        result.push_str(&format!("{key}={}{eol}", literal(value)?));
    }
    Ok(result)
}

pub(super) fn redact(text: &str) -> Result<String> {
    let mut masked = text.to_owned();
    let mut hidden = Vec::new();
    for field in fields(text)?.into_iter().rev() {
        if preview::secret(field.key) {
            masked.replace_range(field.span, "[REDACTED]");
            if !field.value.is_empty() {
                hidden.push(field.value);
            }
        }
    }
    for value in hidden {
        masked = masked.replace(&value, "[REDACTED]");
    }
    Ok(masked)
}

fn host_path(base: &str) -> &str {
    base.split_once("://").map_or(base, |(_, s)| s)
}

// 仅删除聚合时新增的赋值，不按文本全局替换，避免删除多行引号里的同名内容。
fn remove_model(text: &str) -> Result<String> {
    let mut out = text.to_owned();
    for field in fields(text)?
        .into_iter()
        .rev()
        .filter(|field| field.key == MODEL)
    {
        let start = text[..field.span.start].rfind('\n').map_or(0, |i| i + 1);
        let tail = &text[field.span.end..];
        let end = field.span.end
            + if tail.starts_with("\r\n") {
                2
            } else {
                usize::from(tail.starts_with('\n'))
            };
        out.replace_range(start..end, "");
    }
    Ok(out)
}

fn gemini_model(core: &Core, plan: &mut Plan, target: Target<'_>, raw: &str) -> Result<String> {
    let env = parse_env(raw)?;
    let current = env.get(MODEL);
    let desired = target.default_model();
    let next = model_preference(
        core,
        plan,
        target,
        MODEL,
        current,
        (!desired.is_empty()).then_some(desired),
    )?;
    if next.as_ref() == current {
        return Ok(raw.to_owned());
    }
    match next.as_ref().and_then(Value::as_str) {
        Some(s) => update(raw, &[(MODEL, s)]),
        None => remove_model(raw),
    }
}

pub(super) fn plan(core: &Core, f: &Paths, plan: &mut Plan, target: Target<'_>) -> Result<()> {
    let Target { p, proxy, .. } = target;
    let (url, key) = endpoint(p, proxy)?;
    let app = str_field(p, "appType");
    let base = if proxy.is_some() {
        format!("{}/{app}", strip_v1(url))
    } else {
        strip_beta(url).to_owned()
    };
    if app == "gemini" {
        // Gemini CLI 只有默认模型设置，其他选择走原生 models 发现，不写入 agy 的自定义模型表。
        let raw = plan.read(core, &f.env)?.unwrap_or_default();
        let env = update(raw, &[(BASE, base.as_str()), (KEY, key)])?;
        let env = gemini_model(core, plan, target, &env)?;
        let mut doc = plan.json(core, &f.gemini)?;
        let auth = section(section(&mut doc, "security")?, "auth")?;
        auth["selectedType"] = json!("gemini-api-key");
        plan.put(core, &f.env, env)?;
        return plan.put_json(core, &f.gemini, &doc);
    }
    agy_models(core, f, plan, target, &base, Some(key))
}

pub(super) fn refresh(core: &Core, f: &Paths, plan: &mut Plan, target: Target<'_>) -> Result<()> {
    let app = str_field(target.p, "appType");
    let base = format!("{}/{app}", target.proxy.unwrap_or_default());
    if app == "gemini" {
        let raw = plan.read(core, &f.env)?.unwrap_or_default().to_owned();
        let env = parse_env(&raw)?;
        if env[BASE] == base && !target.ids().contains(&str_field(&env, MODEL)) {
            let changed = gemini_model(core, plan, target, &raw)?;
            plan.put(core, &f.env, changed)?;
        }
        return Ok(());
    }
    agy_models(core, f, plan, target, &base, None)
}

fn agy_models(
    core: &Core,
    f: &Paths,
    plan: &mut Plan,
    target: Target<'_>,
    base: &str,
    key: Option<&str>,
) -> Result<()> {
    let model = target.default_model();
    let bindings = core.db.get("antigravityModelBindings")?;
    let mut doc = plan.json(core, &f.agy)?;
    if key.is_none() && doc["modelProvider"] != "gemini" {
        return Err(Error::conflict(
            "Antigravity 线路已在外部更改，请先确认连接模式。",
        ));
    }
    let previous = section(section(&mut doc, "customModelsConfig")?, "customModels")?;
    let models: Vec<_> = target
        .ids()
        .into_iter()
        .filter(|model| !super::matches_re!(r"(?i)image", model))
        .take(if target.models.is_some() {
            usize::MAX
        } else {
            24
        })
        .map(|label| {
            (
                label,
                format!(
                    "gemini-api://{}/v1beta/models/{}",
                    host_path(base),
                    utf8_percent_encode(label, URI_CHARS)
                ),
            )
        })
        .collect();
    let kept: Vec<_> = previous
        .as_object()
        .unwrap()
        .iter()
        .filter(|(id, v)| !v.is_object() || bindings.get(*id).is_none_or(|s| s != &v["modelName"]))
        .collect();
    let mut custom = json!({});
    let mut managed = json!({});
    for (label, uri) in models {
        let mut id = label.to_owned();
        while kept.iter().any(|(key, _)| *key == &id) || managed.get(&id).is_some() {
            id = format!("phuket-switch:{id}");
        }
        custom[&id] = json!({"label":label,"modelName":uri});
        managed[id] = json!(uri);
    }
    for (k, v) in kept {
        custom[k] = v.clone();
    }
    *previous = custom;
    doc["modelProvider"] = json!("gemini");
    if key.is_some() || !target.ids().contains(&str_field(&doc, "model")) {
        let next = model_preference(
            core,
            plan,
            target,
            "model",
            doc.get("model"),
            (!model.is_empty()).then_some(model),
        )?;
        if let Some(value) = next {
            doc["model"] = value;
        } else {
            doc.as_object_mut().unwrap().remove("model");
        }
    }
    if let Some(key) = key {
        let env = json!({(BASE):base,(KEY):key});
        if !agy::valid(&env) {
            return Err(Error::conflict("Antigravity 用户环境变量无效。"));
        }
        plan.agy = Some(json!({"bindings":managed,"env":env}));
    } else {
        plan.state.push(("antigravityModelBindings", managed));
    }
    plan.put_json(core, &f.agy, &doc)
}

pub(super) fn read(core: &Core, f: &Paths, app: &str, providers: &[Value]) -> Result<Observed> {
    if app == "gemini" {
        let source = files::text(core, &f.env)?.unwrap_or_default();
        let doc = files::parse_json(files::text(core, &f.gemini)?.as_deref())?;
        return gemini_observed(&source, &doc);
    }
    let doc = files::parse_json(files::text(core, &f.agy)?.as_deref())?;
    agy_observed(doc, &agy::read(core)?.unwrap_or_default(), providers)
}

pub(super) fn gemini_observed(source: &str, doc: &Value) -> Result<Observed> {
    let mut env: HashMap<_, _> = fields(source)?
        .into_iter()
        .map(|f| (f.key, f.value))
        .collect();
    let mode = str_field(&doc["security"]["auth"], "selectedType");
    let warning = (!mode.is_empty() && mode != "gemini-api-key")
        .then_some("Gemini CLI 未选择 API 密钥认证，请同步写入配置。");
    Ok(Observed {
        base: env.remove(BASE).unwrap_or_default(),
        model: env.remove(MODEL).unwrap_or_default(),
        key: env.remove(KEY).unwrap_or_default(),
        warning,
        ..Observed::default()
    })
}

pub(super) fn agy_observed(mut doc: Value, env: &Value, providers: &[Value]) -> Result<Observed> {
    let app = "antigravity";
    if doc["modelProvider"] != "gemini" {
        return Ok(Observed::default());
    }
    let model = str_field(&doc, "model").to_owned();
    let custom = section(section(&mut doc, "customModelsConfig")?, "customModels")?;
    let mut valid = custom
        .as_object()
        .unwrap()
        .values()
        .filter(|m| str_field(m, "modelName").starts_with("gemini-api://"));
    let chosen = valid
        .clone()
        .find(|m| m["label"] == model)
        .or_else(|| valid.next())
        .unwrap_or(&Value::Null);
    let host = str_field(chosen, "modelName")
        .strip_prefix("gemini-api://")
        .and_then(|uri| uri.rsplit_once("/v1beta/models/"))
        .filter(|(h, m)| !h.is_empty() && !m.is_empty() && !m.contains('/'))
        .map(|(h, _)| h);
    let mut base = str_field(env, BASE).to_owned();
    if base.is_empty()
        && let Some(host) = host
    {
        let saved = providers.iter().find(|p| {
            p["appType"] == app && host_path(strip_beta(str_field(p, "baseUrl"))) == host
        });
        base = if let Some(saved) = saved {
            strip_beta(str_field(saved, "baseUrl")).to_owned()
        } else if super::matches_re!(r"(?i)^(?:localhost|127\.0\.0\.1|\[::1\])(?:[:/]|$)", host) {
            format!("http://{host}")
        } else {
            format!("https://{host}")
        };
    }
    Ok(Observed {
        model: if model.is_empty() {
            str_field(chosen, "label").to_owned()
        } else {
            model
        },
        base: if http_base(&base) {
            strip_beta(&base).to_owned()
        } else {
            String::new()
        },
        key: str_field(env, KEY).to_owned(),
        ..Observed::default()
    })
}
