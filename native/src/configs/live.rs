use super::{
    APPS, catalog, claude, dsh,
    files::{self, Paths, Plan},
    google, http_base, official, str_field, strip_beta, strip_v1, toml,
};
use crate::{Core, Result, canonical, now};
use serde_json::{Value, json};
use std::path::Path;
use url::Url;

const READ_ERROR: &str = "无法读取当前客户端配置，请检查文件格式和访问权限。";

#[derive(Default)]
pub(super) struct Observed {
    pub base: String,
    pub model: String,
    pub key: String,
    pub api: Option<String>,
    pub provider_label: String,
    pub warning: Option<&'static str>,
    pub official: bool,
}

impl Observed {
    pub fn from_fields(doc: &Value, base: &str, model: &str, key: &str) -> Self {
        Self {
            base: str_field(doc, base).to_owned(),
            model: str_field(doc, model).to_owned(),
            key: str_field(doc, key).to_owned(),
            ..Self::default()
        }
    }
}

pub(super) fn at_proxy(app: &str, base: &str, settings: &Value) -> bool {
    if !http_base(base) {
        return false;
    }
    let Some(port) = settings["port"].as_u64() else {
        return false;
    };
    let host = settings["host"].as_str().unwrap_or("127.0.0.1");
    let (base, suffix) = match app {
        "gemini" | "antigravity" => (strip_beta(base), format!("/{app}")),
        "deepseek-harness" => (strip_v1(strip_beta(base)), format!("/{app}")),
        "claude-desktop" => (strip_v1(base), format!("/{app}")),
        "claude" if strip_v1(base).ends_with("/claude") => (strip_v1(base), "/claude".to_owned()),
        _ => (strip_v1(base), String::new()),
    };
    Url::parse(base).is_ok_and(|u| {
        u.scheme() == "http"
            && u.host_str() == Some(host)
            && u.port_or_known_default().map(u64::from) == Some(port)
            && u.path().trim_end_matches('/') == suffix
    })
}

fn current<'a>(providers: &'a [Value], app: &str) -> Option<&'a Value> {
    providers
        .iter()
        .find(|p| p["appType"] == app && p["isCurrent"] == true)
}

fn identify(
    client: &str,
    o: &Observed,
    providers: &[Value],
    proxy: &Value,
    warnings: &mut Vec<String>,
) -> Value {
    if !http_base(&o.base) {
        return Value::Null;
    }
    let app = canonical(client);
    let selected = current(providers, app);
    let dsh_matches = |p: &Value, root: Option<&str>| {
        let (api, base) = dsh::wire(p, root);
        o.api.as_deref().is_none_or(|v| v == api)
            && o.base.trim_end_matches('/') == base.trim_end_matches('/')
    };
    let at = at_proxy(client, &o.base, &proxy["settings"]);
    if at && proxy["takeover"][app] == true && proxy["running"] == true {
        let Some(p) = selected else {
            return Value::Null;
        };
        if app == "deepseek-harness" && !dsh_matches(p, proxy["baseUrl"].as_str()) {
            warnings.push(
                "DeepSeek Harness 的代理协议与当前供应商不一致，请点击「同步写入」更新配置。"
                    .to_owned(),
            );
            return Value::Null;
        }
        return p["id"].clone();
    }
    let normalize = if matches!(app, "gemini" | "antigravity") {
        strip_beta
    } else {
        strip_v1
    };
    let matching = providers
        .iter()
        .filter(|p| {
            p["appType"] == app
                && if app == "deepseek-harness" {
                    p["apiKey"] == o.key && dsh_matches(p, None)
                } else {
                    (o.key.is_empty() || p["apiKey"] == o.key)
                        && normalize(str_field(p, "baseUrl")) == normalize(&o.base)
                }
        })
        .min_by_key(|p| p["isCurrent"] != true);
    if let Ok(url) = Url::parse(&o.base)
        && matches!(url.host_str(), Some("127.0.0.1" | "localhost" | "[::1]"))
        && (at || o.key == super::LOCAL_KEY || (app != "codex" && matching.is_none()))
    {
        let name = match client {
            "claude-desktop" => "Claude Desktop",
            "claude" => "Claude Code CLI",
            "deepseek-harness" => "DeepSeek Harness",
            "gemini" => "Gemini CLI",
            "codex" => "Codex",
            _ => "Antigravity CLI",
        };
        let endpoint = &url[url::Position::BeforeHost..url::Position::AfterPort];
        warnings.push(format!("{name} 指向未接管或已停止的本地代理（{endpoint}）。请关闭接管后在「供应商」点击「同步写入」使用直连，或在「本地代理」启用 {name} 接管并启动代理，然后重启 {name}。"));
        if at && app == "codex" && proxy["takeover"][app] == true {
            return selected.map_or(Value::Null, |p| p["id"].clone());
        }
        return Value::Null;
    }
    matching.map_or(Value::Null, |p| p["id"].clone())
}

fn read_codex(core: &Core, f: &Paths, selected: Option<&Value>) -> Result<Observed> {
    let doc = toml::parse(&files::text(core, &f.codex)?.unwrap_or_default())?;
    let auth = files::parse_json(files::text(core, &f.auth)?.as_deref())?;
    Ok(codex_observed(core, &doc, &auth, selected))
}

pub(super) fn codex_observed(
    core: &Core,
    doc: &Value,
    auth: &Value,
    selected: Option<&Value>,
) -> Observed {
    let mut observed = Observed {
        model: str_field(doc, "model").to_owned(),
        ..Observed::default()
    };
    if official::official(core, doc)
        && auth["auth_mode"] == "chatgpt"
        && !str_field(&auth["tokens"], "access_token").is_empty()
    {
        observed.official = true;
        return observed;
    }
    let provider = doc["model_provider"].as_str().unwrap_or("openai");
    let custom = &doc["model_providers"][provider];
    observed.provider_label = str_field(custom, "name").to_owned();
    observed.base = str_field(custom, "base_url").to_owned();
    observed.key = str_field(custom, "experimental_bearer_token").to_owned();
    if observed.key.is_empty() {
        observed.key = str_field(auth, "OPENAI_API_KEY").to_owned();
    }
    if let Some(config) = selected
        .map(|p| &p["codexFastConfig"])
        .filter(|v| v.is_object())
        && doc["service_tier"] != catalog::tier(config)
        && !(doc["service_tier"] == "default"
            && catalog::tier(config) == "ultrafast"
            && core.proxy_root("codex").is_some()
            && core
                .db
                .get("connectionAggregates")
                .is_ok_and(|v| v["codex"].as_array().is_some_and(|ids| !ids.is_empty())))
    {
        observed.warning = Some("当前配置的服务档位与供应商偏好不同。");
    }
    observed
}

pub(super) fn paths<'a>(f: &'a Paths, app: &str) -> Vec<&'a Path> {
    match app {
        "claude" => vec![&f.claude, &f.meta, &f.profile],
        "codex" => vec![&f.codex, &f.auth],
        "gemini" => vec![&f.env, &f.gemini],
        "antigravity" => vec![&f.agy],
        "deepseek-harness" => vec![&f.credentials, &f.patch],
        _ => vec![],
    }
}

fn expose(state: &mut Value, o: &Observed) {
    let public = |s: &str| {
        if !o.key.is_empty() && (s == o.key || o.key.len() >= 6 && s.contains(&o.key)) {
            crate::error::redaction::configuration(&s.replace(&o.key, "[REDACTED]"))
        } else {
            crate::error::redaction::configuration(s)
        }
    };
    if !o.base.is_empty() && http_base(&o.base) {
        state["baseUrl"] = json!(public(&o.base));
    }
    if !o.model.is_empty() {
        state["model"] = json!(public(&o.model));
    }
    if o.official {
        state["codexOfficial"] = json!(true);
    }
}

// 判断同步动作会写入的默认模型，不将 Fast 模型映射、官方订阅或虚拟入口误报为“未同步”。
pub(super) fn expected_model(
    core: &Core,
    p: &Value,
    providers: &[Value],
    proxied: bool,
    fast: Option<&Value>,
) -> Option<String> {
    let app = str_field(p, "appType");
    if proxied && let Ok(Some(group)) = crate::aggregation::active(core, app, providers, p) {
        let default = str_field(&p["claudeModelMap"], "defaultModel");
        if app == "claude"
            && let Some(m) = group
                .models
                .iter()
                .find(|row| row["providerId"] == p["id"] && row["model"] == default)
        {
            return Some(str_field(m, "id").to_owned());
        }
        return group.models.first()?.get("id")?.as_str().map(str::to_owned);
    }
    let name = match app {
        "codex" => {
            if str_field(p, "model").is_empty() {
                return None;
            }
            let pref = catalog::fast_for(core, p, fast.unwrap_or(&Value::Null)).ok()?;
            catalog::Selection::new(providers, p, &pref, proxied, false)
                .ok()?
                .model(p, "")
        }
        "deepseek-harness" => super::names(p).first()?.to_string(),
        "gemini" | "antigravity" => str_field(p, "model").to_owned(),
        "claude" => str_field(&p["claudeModelMap"], "defaultModel").to_owned(),
        _ => return None,
    };
    (!name.is_empty()).then_some(name)
}

pub(super) fn state(
    core: &Core,
    f: &Paths,
    app: &str,
    providers: &[Value],
    proxy: &Value,
) -> Value {
    let files = paths(f, app);
    let detected = files.iter().any(|p| files::exists(core, p))
        || (app == "deepseek-harness" && files::exists(core, f.credentials.parent().unwrap()));
    let selected = current(providers, app);
    let mut state = json!({"appType":app,"detected":detected,"configPaths":files,"providerId":null,
        "baseUrl":null,"model":null,"checkedAt":now(),"warnings":[]});
    let mut warnings = Vec::new();
    let mut compare_model = true;
    match app {
        "gpt-native" => {
            let active = proxy["running"] == true;
            state["detected"] = json!(selected.is_some());
            state["routeReady"] = json!(active && selected.is_some());
            state["proxyRunning"] = json!(active);
            let mut o = Observed::default();
            if let Some(p) = selected {
                state["providerId"] = p["id"].clone();
                o.model = str_field(p, "model").to_owned();
                o.base = str_field(p, "baseUrl").to_owned();
                o.key = str_field(p, "apiKey").to_owned();
            }
            if active {
                o.base = format!("{}/v1", str_field(proxy, "baseUrl"));
            }
            expose(&mut state, &o);
        }
        "claude" => {
            let configs = claude::read(core, f);
            let first = &configs[0].observed;
            // 桌面端的第一个可选模型不等于 CLI 默认模型。
            compare_model = configs[0].client == "claude";
            state["detected"] = json!(configs.iter().any(|c| c.detected));
            state["configPaths"] = json!(configs.iter().flat_map(|c| &c.files).collect::<Vec<_>>());
            expose(&mut state, first);
            let ids: Vec<_> = configs
                .iter()
                .map(|c| {
                    if c.failed {
                        warnings.push(READ_ERROR.into());
                    }
                    identify(c.client, &c.observed, providers, proxy, &mut warnings)
                })
                .collect();
            let both = configs
                .iter()
                .all(|c| at_proxy(c.client, &c.observed.base, &proxy["settings"]));
            if let Some(second) = configs.get(1).map(|c| &c.observed)
                && (configs.iter().any(|c| c.failed)
                    || first.key != second.key
                    || ids[0] != ids[1]
                    || !both && strip_v1(&first.base) != strip_v1(&second.base))
            {
                warnings.push("Claude Code CLI 与 Claude Desktop 当前配置不一致，请点击「同步写入」统一两者。".to_owned());
            } else {
                state["providerId"] = ids[0].clone();
            }
        }
        _ => {
            let result = match app {
                "gemini" | "antigravity" => google::read(core, f, app, providers),
                "deepseek-harness" => dsh::read(core, f),
                _ => read_codex(core, f, selected),
            };
            match result {
                Ok(o) => {
                    expose(&mut state, &o);
                    if let Some(warning) = o.warning {
                        warnings.push(warning.to_owned());
                    }
                    state["providerId"] = identify(app, &o, providers, proxy, &mut warnings);
                }
                Err(_) => warnings.push(READ_ERROR.into()),
            }
        }
    }
    if compare_model
        && let Some(provider) = selected
        && state["providerId"] == provider["id"]
        && !str_field(&state, "model").is_empty()
        && let Some(next) = expected_model(
            core,
            provider,
            providers,
            proxy["takeover"][app] == true,
            None,
        )
        && state["model"] != next
    {
        state["modelPending"] = json!(true);
        if crate::api::model_slug(&next) && !next.contains(str_field(provider, "apiKey")) {
            state["modelOnSync"] = json!(super::recognizable(&next));
        }
    }
    state["warnings"] = json!(warnings);
    state
}

pub fn live(core: &Core) -> Result<Value> {
    let _lock = core.configs.0.lock();
    let f = Paths::new(core);
    let providers = core.db.snapshot()?;
    let proxy = core.proxy_status()?;
    Ok(Value::Array(
        APPS.iter()
            .map(|app| state(core, &f, app, &providers, &proxy))
            .collect(),
    ))
}

// 显式还原可能只触及一个客户端，不能清除其他接管或把还原后的直连误认为仍在代理。
pub(super) fn reconcile(
    core: &Core,
    plan: &Plan,
    uid: &str,
    flags: &mut Value,
    originals: &mut Value,
) -> Result<()> {
    let f = Paths::new(core);
    let settings = core.db.get("proxySettings")?;
    for app in APPS.into_iter().filter(|app| *app != "gpt-native") {
        if flags[app] != true {
            continue;
        }
        if originals[app]["backupId"] != uid {
            let files = paths(&f, app);
            if !plan.targets().any(|e| files.contains(&e.file.as_path())) {
                continue;
            }
            let still = if app == "claude" {
                claude::read(core, &f)
                    .iter()
                    .all(|c| at_proxy(c.client, &c.observed.base, &settings))
            } else {
                let providers = core.db.snapshot()?;
                let status = state(core, &f, app, &providers, &Value::Null);
                at_proxy(app, str_field(&status, "baseUrl"), &settings)
            };
            if still {
                continue;
            }
        }
        flags[app] = json!(false);
        originals.as_object_mut().unwrap().remove(app);
    }
    Ok(())
}
