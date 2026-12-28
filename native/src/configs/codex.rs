use super::{
    catalog,
    connection::Target,
    domestic, endpoint,
    files::{self, CATALOG, Paths, Plan},
    live, official, str_field, strip_v1, toml,
};
use crate::{Core, Result};
use serde_json::{Value, json};

const ACTOR: &str = "x-openai-actor-authorization";
const IMAGE_MARKER: &str = "phuket-switch-image";

pub(super) fn plan(
    core: &Core,
    paths: &Paths,
    plan: &mut Plan,
    target: Target<'_>,
    overrides: &Value,
    image_config: Option<&Value>,
) -> Result<()> {
    let Target {
        p: provider,
        proxy,
        models,
    } = target;
    let fast = catalog::fast_for(core, provider, overrides)?;
    let all = core.db.snapshot()?;
    let selection = catalog::Selection::new(&all, provider, &fast, proxy.is_some(), true)?;
    let p = selection.target;
    let (url, key) = endpoint(p, proxy)?;
    let doc = toml::parse(plan.read(core, &paths.codex)?.unwrap_or_default())?;
    let previous = official::defaults(core, &doc);
    let model = if str_field(provider, "model").is_empty() {
        // 没有显式默认模型时，聚合首项只是临时选择；切回原线路继续按原来的模型偏好计算。
        let preferred = super::connection::model_preference(
            core,
            plan,
            target,
            "model",
            doc.get("model"),
            models.map(|_| target.default_model()),
        )?;
        let name = preferred
            .as_ref()
            .and_then(Value::as_str)
            .unwrap_or_default();
        if let Some(rows) = models {
            if rows.iter().any(|m| m["id"] == name) {
                name.to_owned()
            } else {
                target.default_model().to_owned()
            }
        } else {
            selection.model(provider, name)
        }
    } else if models.is_some() {
        target.default_model().to_owned()
    } else {
        selection.model(provider, str_field(&doc, "model"))
    };
    // 聚合中极速由已选成员决定，不能把其他组的默认请求隐式改到专属线路。
    let tier = match (models.is_some(), catalog::tier(&fast)) {
        (true, "ultrafast") => "default",
        (_, tier) => tier,
    };
    let mut edited = toml::update(
        plan.read(core, &paths.codex)?.unwrap_or_default(),
        &[],
        &json!({
            "service_tier":tier,"model_provider":"custom","model":model,"model_catalog_json":CATALOG,
            "model_context_window":fast["codexContextWindow"],"model_auto_compact_token_limit":fast["codexAutoCompactTokenLimit"]
        }),
    )?;
    let mut custom = json!({"name":p["name"],"base_url":format!("{}/v1",strip_v1(url)),
        "wire_api":"responses","requires_openai_auth":false,"experimental_bearer_token":key});
    let ws = core.db.get("proxySettings")?["openaiWebSocket"] == true;
    if ws && (proxy.is_some() || (p["protocol"] == "openai-responses" && !domestic(p))) {
        custom["supports_websockets"] = json!(true);
    }
    let mut headers = json!({});
    let old = &doc["model_providers"]["custom"];
    let same_origin = url::Url::parse(str_field(old, "base_url"))
        .ok()
        .zip(url::Url::parse(url).ok())
        .is_some_and(|(a, b)| a.origin() == b.origin());
    let mut skipped = false;
    if let Some(prev) = old["http_headers"].as_object() {
        for (name, val) in prev {
            let Some(value) = val.as_str() else { continue };
            if name.eq_ignore_ascii_case(ACTOR) {
                continue;
            }
            // 原服务的认证头不能复制到新来源；自定义客户端标识等普通字段仍然保留。
            if !same_origin
                && (super::preview::secret(name)
                    || super::preview::recognizable(value) != value
                    || (!value.is_empty() && old["experimental_bearer_token"] == value))
            {
                skipped = true;
                continue;
            }
            headers[name] = val.clone();
        }
    }
    if skipped {
        plan.warnings
            .push("接口来源已更改，未将旧服务的敏感请求头复制到新地址。");
    }
    if proxy.is_some() {
        let image = match image_config {
            Some(cfg) => cfg.clone(),
            None => core.db.get("imagePrompt")?,
        };
        if image["codexNative"] == true && !str_field(&image, "apiKey").is_empty() {
            edited = toml::update(&edited, &["features"], &json!({"image_generation":true}))?;
            headers[ACTOR] = json!(IMAGE_MARKER);
        }
    }
    if headers.as_object().is_some_and(|h| !h.is_empty()) {
        custom["http_headers"] = headers;
    }
    let updated = toml::subtree(&edited, &["model_providers", "custom"], Some(&custom))?;
    plan.put(core, &paths.codex, updated)?;
    if let Some(rows) = models {
        catalog::build_aggregate(core, plan, rows, &fast)?;
    } else {
        let routed = proxy.is_some() && core.db.get("codexIncludeRoutedModels")? == true;
        catalog::build(core, plan, &selection, routed, true, None)?;
    }
    let mut auth = plan.json(core, &paths.auth)?;
    // 供应商认证只依赖自定义路由，绝不覆盖桌面登录及个人访问令牌。
    if !official::interactive(&auth) {
        auth["OPENAI_API_KEY"] = json!(key);
        plan.put_json(core, &paths.auth, &auth)?;
    }
    if let Some(saved) = previous {
        plan.state.push(("codexOfficialDefaults", saved));
    }
    plan.state.push(("codexResumeProxy", json!(false)));
    Ok(())
}

pub fn inspect_codex_native_image_config(core: &Core) -> bool {
    let _lock = core.configs.0.lock();
    let check = || -> Result<bool> {
        let raw = files::text(core, &Paths::new(core).codex)?.unwrap_or_default();
        let doc = toml::parse(&raw)?;
        let custom = &doc["model_providers"]["custom"];
        let settings = core.db.get("proxySettings")?;
        Ok(doc["model_provider"] == "custom"
            && live::at_proxy("codex", str_field(custom, "base_url"), &settings)
            && custom["requires_openai_auth"] == false
            && doc["features"]["image_generation"] != false
            && custom["http_headers"].as_object().is_some_and(|map| {
                map.iter().any(|(k, v)| {
                    k.eq_ignore_ascii_case(ACTOR)
                        && v.as_str().is_some_and(|v| !v.trim().is_empty())
                })
            }))
    };
    check().unwrap_or(false)
}
