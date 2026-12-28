//! 配置快照是操作前的状态。先在内存中计算还原后的目标，再以同一计划提交文件与工作台偏好。
use super::{
    LOCAL_KEY, catalog, claude, dsh,
    files::{self, Entry, Paths, Plan},
    google,
    live::{self, Observed},
    str_field, strip_beta, strip_v1, toml,
};
use crate::{
    Core, Error, Result, aggregation, canonical,
    db::{PromptSelection, RestoredProvider},
    extensions::preset_body,
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::path::Path;
use url::Url;

const UNMATCHED: &str = "这份配置未匹配到已保存的供应商，只还原文件，不切换工作台线路。";
const NO_ROUTE: &str = "这份旧接管快照无法唯一确定原线路，未修改配置。请在「供应商」核对原分组和模型，选择该线路并同步写入，不要直接套用当前线路。";
const LOST: &str =
    "原供应商已移除或配置已变化，无法同时恢复文件和工作台线路。请先核对供应商，未修改配置。";

// 地址或分组更换后，同一供应商 ID 不再代表同一条线路。校验值不使用认证字段。
fn route_stamp(p: &Value) -> String {
    let mut hash = Sha256::new();
    let _ = serde_json::to_writer(
        &mut hash,
        &(
            &p["id"],
            &p["protocol"],
            str_field(p, "baseUrl").trim_end_matches('/'),
            &p["phuketGroupId"],
            &p["model"],
        ),
    );
    hex::encode(hash.finalize())
}

fn model_list_stamp(provider: &Value) -> String {
    let mut names = super::names(provider);
    names.sort_unstable();
    let mut hash = Sha256::new();
    let _ = serde_json::to_writer(&mut hash, &names);
    hex::encode(hash.finalize())
}

// 聚合快照只存成员 ID 和路由摘要。恢复前逐个核对，不允许缺员后自动改用主线路。
fn group_stamp(ids: &[String], all: &[Value]) -> Result<String> {
    let mut hash = Sha256::new();
    for id in ids {
        let p = all.iter().find(|p| p["id"] == *id).unwrap_or(&Value::Null);
        serde_json::to_writer(
            &mut hash,
            &(
                id,
                route_stamp(p),
                model_list_stamp(p),
                &p["claudeModelMap"],
            ),
        )?;
    }
    Ok(hex::encode(hash.finalize()))
}

fn preset_files(paths: &Paths) -> [(&'static str, &Path); 2] {
    [
        ("codex", &paths.codex_prompt),
        ("claude", &paths.claude_prompt),
    ]
}

/// 原有 manifest 保持不变。附加记录只含路由标识、端口与预设编号，不含提示词、地址和凭据。
pub(super) fn snapshot(
    core: &Core,
    app: &str,
    paths: &Paths,
    saved: &[&Entry],
) -> Result<Option<Value>> {
    let app = canonical(app);
    let targets = live::paths(paths, app);
    let has_route = saved
        .iter()
        .any(|item| targets.contains(&item.file.as_path()));
    let touched: Vec<_> = preset_files(paths)
        .into_iter()
        .filter(|(_, file)| saved.iter().any(|item| item.file == *file))
        .collect();
    if !has_route && touched.is_empty() {
        return Ok(None);
    }
    let mut info = json!({"version":1,"app":app});
    if has_route {
        if let Some(p) = core.db.current(app)? {
            info["providerId"] = p["id"].clone();
            info["routeStamp"] = json!(route_stamp(&p));
            info["modelListStamp"] = json!(model_list_stamp(&p));
        }
        if core.db.get("proxyTakeover")?[app] == true {
            info["port"] = core.db.get("proxySettings")?["port"].clone();
            let groups = core.db.get("connectionAggregates")?;
            if groups[app].as_array().is_some_and(|a| !a.is_empty()) {
                let ids: Vec<_> = super::strings(&groups[app]).map(str::to_owned).collect();
                let stamp = group_stamp(&ids, &core.db.snapshot()?)?;
                info["aggregate"] = json!({"ids":ids, "stamp":stamp});
                let original = core.db.get("proxyOriginalConfigs")?;
                if let Some(defaults) = original[app].get("aggregateDefaults")
                    && super::connection::valid_defaults(app, defaults)
                {
                    info["aggregate"]["defaults"] = defaults.clone();
                }
                if app == "codex"
                    && let Some(p) = core.db.current(app)?
                {
                    let fast = catalog::fast_for(core, &p, &Value::Null)?;
                    info["aggregate"]["tier"] = json!(catalog::tier(&fast));
                }
                if app == "claude" {
                    info["aggregate"]["menu"] = original[app]["aggregateMenu"].clone();
                    if let Some(saved) = original[app]
                        .get("aggregateDiscovery")
                        .filter(|v| claude::valid_discovery(v))
                    {
                        info["aggregate"]["discovery"] = saved.clone();
                    }
                }
            }
        }
    }
    if !touched.is_empty() {
        let prompts = core.db.prompts()?;
        for (client, _) in touched {
            info["prompts"][client] = prompts
                .iter()
                .find(|v| v["appType"] == client && v["enabled"] == true)
                .map_or(Value::Null, |v| v["id"].clone());
        }
    }
    Ok(Some(info))
}

// 已修改或删除的预设不会被覆盖。旧版没有预设编号时，只接受正文唯一匹配。
fn restore_presets(
    core: &Core,
    plan: &mut Plan,
    paths: &Paths,
    saved: &Value,
) -> Result<Vec<String>> {
    let mut lines = Vec::new();
    let mut selections = Vec::new();
    for (client, path) in preset_files(paths) {
        let Some(item) = plan.targets().find(|e| e.file == path) else {
            continue;
        };
        let body = item.after_text()?.and_then(preset_body);
        let saved_id = saved["prompts"].get(client);
        let choices = core.db.prompts()?;
        let mut matches = choices.iter().filter(|row| {
            row["appType"] == client
                && saved_id.is_none_or(|id| id == &row["id"])
                && body.is_some()
                && preset_body(str_field(row, "content")) == body
        });
        let label = if client == "codex" { "Codex" } else { "Claude" };
        let id = if let Some(preset) = matches.next()
            && matches.next().is_none()
        {
            let clean = super::Secrets::collect(core, "")?;
            lines.push(format!(
                "{label} 系统提示词：将启用「{}」。",
                safe_label(&clean, preset)
            ));
            Some(str_field(preset, "id").to_owned())
        } else {
            lines.push(format!(
                "{label} 系统提示词：本地内容与预设不同或无法唯一匹配，只还原文件，不勾选预设。"
            ));
            None
        };
        selections.push(PromptSelection {
            app: client.to_owned(),
            id,
        });
    }
    plan.prompts = selections;
    Ok(lines)
}

fn json_at(plan: &mut Plan, core: &Core, file: &Path) -> Result<Value> {
    files::parse_json(plan.projected(core, file)?)
}

#[derive(Default)]
struct Target {
    clients: Vec<(&'static str, Observed)>,
    codex: Option<Value>,
}

fn projected(
    core: &Core,
    plan: &mut Plan,
    f: &Paths,
    app: &str,
    providers: &[Value],
) -> Result<Target> {
    let mut out = Target::default();
    match app {
        "codex" => {
            let doc = toml::parse(plan.projected(core, &f.codex)?.unwrap_or_default())?;
            let auth = json_at(plan, core, &f.auth)?;
            out.clients
                .push(("codex", live::codex_observed(core, &doc, &auth, None)));
            out.codex = Some(doc);
        }
        "claude" => {
            let cli = json_at(plan, core, &f.claude)?;
            let meta = json_at(plan, core, &f.meta)?;
            let desktop = claude::active(f, &meta);
            let profile = json_at(plan, core, &desktop)?;
            if cli.get("env").is_some() {
                out.clients.push(("claude", claude::observe_cli(&cli)));
            }
            if profile.get("inferenceGatewayBaseUrl").is_some() {
                out.clients
                    .push(("claude-desktop", claude::observe_desktop(&profile)));
            }
        }
        "gemini" => {
            let doc = json_at(plan, core, &f.gemini)?;
            let source = plan.projected(core, &f.env)?.unwrap_or_default();
            out.clients
                .push(("gemini", google::gemini_observed(source, &doc)?));
        }
        "antigravity" => {
            let doc = json_at(plan, core, &f.agy)?;
            let env = plan.agy.as_ref().map(|v| &v["env"]).unwrap_or(&Value::Null);
            out.clients
                .push(("antigravity", google::agy_observed(doc, env, providers)?));
        }
        "deepseek-harness" => {
            let patch = plan.projected(core, &f.patch)?.map(str::to_owned);
            let credentials = plan.projected(core, &f.credentials)?;
            out.clients.push((
                "deepseek-harness",
                dsh::observe(patch.as_deref(), credentials)?,
            ));
        }
        _ => {}
    }
    Ok(out)
}

fn matches_endpoint(app: &str, o: &Observed, p: &Value) -> bool {
    if !o.key.is_empty() && p["apiKey"] != o.key {
        return false;
    }
    let url = str_field(p, "baseUrl");
    match app {
        "deepseek-harness" => {
            let (api, base) = dsh::wire(p, None);
            o.api.as_deref().is_none_or(|v| v == api)
                && o.base.trim_end_matches('/') == base.trim_end_matches('/')
        }
        "gemini" | "antigravity" => strip_beta(&o.base) == strip_beta(url),
        _ => strip_v1(&o.base) == strip_v1(url),
    }
}

fn context(doc: &Value, cfg: &mut Value) -> Result<()> {
    for (field, key, min) in [
        ("model_context_window", "codexContextWindow", 32_000),
        (
            "model_auto_compact_token_limit",
            "codexAutoCompactTokenLimit",
            16_000,
        ),
    ] {
        if doc[field].is_null() {
            cfg.as_object_mut()
                .ok_or_else(|| Error::conflict("上下文偏好无效。"))?
                .remove(key);
        } else {
            let value = doc[field]
                .as_u64()
                .filter(|v| (min..=2_000_000).contains(v))
                .ok_or_else(|| Error::conflict("备份中的上下文窗口或自动压缩阈值超出支持范围。"))?;
            cfg[key] = json!(value);
        }
    }
    if let (Some(ctx), Some(limit)) = (
        cfg["codexContextWindow"].as_u64(),
        cfg["codexAutoCompactTokenLimit"].as_u64(),
    ) && limit >= ctx
    {
        return Err(Error::conflict(
            "备份中的自动压缩阈值不小于上下文窗口，未修改配置。",
        ));
    }
    let (mode, tier) = match str_field(doc, "service_tier") {
        "priority" | "fast" => ("fast", "priority"),
        "ultrafast" => ("ultrafast", "ultrafast"),
        "default" | "standard" => ("standard", "default"),
        _ => return Ok(()),
    };
    cfg["speedMode"] = json!(mode);
    cfg["serviceTier"] = json!(tier);
    cfg["enabled"] = json!(mode != "standard");
    Ok(())
}

fn label(cfg: &Value, key: &str) -> String {
    cfg[key]
        .as_u64()
        .map(|n| n.to_string())
        .unwrap_or_else(|| "默认".to_owned())
}

fn restore_fast(
    core: &Core,
    plan: &mut Plan,
    provider: &Value,
    doc: &Value,
    lines: &mut Vec<String>,
) -> Result<Option<Value>> {
    let mut cfg = core.db.get("fastMode")?;
    if !cfg.is_object() {
        return Err(Error::conflict("当前速度偏好无效，未还原。"));
    }
    let before = cfg.clone();
    context(doc, &mut cfg)?;
    lines.push(format!(
        "上下文 {} → {} · 自动压缩 {} → {}",
        label(&before, "codexContextWindow"),
        label(&cfg, "codexContextWindow"),
        label(&before, "codexAutoCompactTokenLimit"),
        label(&cfg, "codexAutoCompactTokenLimit")
    ));
    let speed = |cfg: &Value| match catalog::tier(cfg) {
        "fast" => "Fast",
        "ultrafast" => "UltraFast",
        _ => "标准",
    };
    lines.push(format!("速度 {} → {}", speed(&before), speed(&cfg)));
    let mut settings = core.db.get("settings")?;
    settings["defaultGptFastConfig"] = cfg.clone();
    plan.state.push(("fastMode", cfg));
    plan.state.push(("settings", settings));
    plan.state.push(("codexResumeProxy", json!(false)));
    if provider["codexFastConfig"].is_object() {
        let mut pref = provider["codexFastConfig"].clone();
        context(doc, &mut pref)?;
        return Ok(Some(pref));
    }
    Ok(None)
}

// preview.1 及更早快照只存发生差异的文件。旧快照中的受管配置可能有地址而没有
// auth.json；仅当新、旧值都能归属于本应用时才补齐，绝不覆盖交互登录或陌生值。
fn complete_codex_pair(
    core: &Core,
    plan: &mut Plan,
    f: &Paths,
    doc: &Value,
    all: &[Value],
    proxied: bool,
) -> Result<bool> {
    let custom = &doc["model_providers"]["custom"];
    let key = str_field(custom, "experimental_bearer_token");
    let base = str_field(custom, "base_url");
    if key.is_empty() {
        return Ok(false);
    }
    let auth_in_backup = plan.targets().any(|e| e.file == f.auth);
    let mut auth = json_at(plan, core, &f.auth)?;
    if super::official::interactive(&auth) {
        if auth_in_backup {
            return Err(Error::conflict(
                "备份中包含交互式登录信息，请使用官方账号功能切换。",
            ));
        }
        return Ok(false);
    }
    let current = str_field(&auth, "OPENAI_API_KEY");
    if current == key {
        return Ok(false);
    }
    let codex_keys = |p: &Value| matches!(str_field(p, "appType"), "codex" | "gpt-native");
    let owned = current.is_empty()
        || current == LOCAL_KEY
        || all.iter().any(|p| codex_keys(p) && p["apiKey"] == current);
    let known = if proxied {
        key == LOCAL_KEY
    } else {
        all.iter().any(|p| {
            codex_keys(p)
                && p["apiKey"] == key
                && strip_v1(str_field(p, "baseUrl")) == strip_v1(base)
        })
    };
    if auth_in_backup
        || !owned
        || !known
        || auth.get("auth_mode").is_some_and(|mode| mode != "apikey")
    {
        return Err(Error::conflict(
            "备份的受管线路与认证文件不匹配。请从「供应商」预览并同步原线路，未写入任何文件。",
        ));
    }
    auth["OPENAI_API_KEY"] = json!(key);
    plan.put_json(core, &f.auth, &auth)?;
    Ok(true)
}

fn is_ours(client: &str, o: &Observed, settings: &Value, saved: &Value) -> bool {
    if o.base.is_empty() {
        return false;
    }
    if o.key == LOCAL_KEY
        || live::at_proxy(client, &o.base, settings)
        || live::at_proxy(client, &o.base, saved)
    {
        return true;
    }
    // 旧版在 macOS 不写 agy 的系统凭据，只能由自有虚拟路由和端口识别。
    client == "antigravity"
        && o.key.is_empty()
        && Url::parse(&o.base).is_ok_and(|u| {
            u.host_str() == Some("127.0.0.1") && u.path().trim_end_matches('/') == "/antigravity"
        })
}

fn check_listener(client: &str, o: &Observed, status: &Value) -> Result<()> {
    let target = Url::parse(&o.base)
        .ok()
        .and_then(|u| u.port_or_known_default())
        .ok_or_else(|| Error::conflict("备份中的代理地址无效。"))?;
    let settings = &status["settings"];
    if !live::at_proxy(client, &o.base, settings) {
        return Err(Error::conflict(format!(
            "该快照依赖旧代理端口 {target}，不匹配当前设置。未还原。请选用直连快照，或先在「本地代理」核对端口。"
        )));
    }
    let actual = Url::parse(str_field(status, "baseUrl")).ok();
    if status["running"] != true || actual.and_then(|u| u.port_or_known_default()) != Some(target) {
        return Err(Error::conflict(format!(
            "快照指向本机代理 :{target}，该端口上的 Switch 代理已停止。未修改任何文件。请先在「本地代理」启动代理再还原，或选择直连快照。"
        )));
    }
    Ok(())
}

fn resolve_direct<'a>(
    core: &Core,
    app: &str,
    all: &'a [Value],
    target: &Target,
    saved: &Value,
) -> Result<Option<&'a Value>> {
    let matches = |p: &Value| {
        target
            .clients
            .iter()
            .filter(|(_, o)| !o.base.is_empty())
            .all(|(_, o)| matches_endpoint(app, o, p))
    };
    if let Some(hint) = all
        .iter()
        .find(|p| p["appType"] == app && p["id"] == saved["providerId"])
    {
        if matches(hint) {
            return Ok(Some(hint));
        }
        // 未接管时 UltraFast 的物理端点是专用通道，逻辑供应商仍是原来的普通通道。
        if app == "codex"
            && target
                .codex
                .as_ref()
                .is_some_and(|d| d["service_tier"] == "ultrafast")
        {
            let mut fast = catalog::fast_for(core, hint, &Value::Null)?;
            fast["speedMode"] = json!("ultrafast");
            if matches(catalog::Selection::new(all, hint, &fast, false, true)?.target) {
                return Ok(Some(hint));
            }
        }
    }
    let mut choices: Vec<_> = all
        .iter()
        .filter(|p| p["appType"] == app && matches(p))
        .collect();
    if choices.len() > 1
        && let Some((_, o)) = target.clients.iter().find(|(_, o)| !o.model.is_empty())
    {
        let same: Vec<_> = choices
            .iter()
            .copied()
            .filter(|p| p["model"] == o.model)
            .collect();
        if !same.is_empty() {
            choices = same;
        }
    }
    match choices.as_slice() {
        [only] => Ok(Some(*only)),
        [] => Ok(None),
        _ => Err(Error::conflict(
            "有多条供应商与此备份匹配，无法确认原线路。请先手动选择要使用的供应商并同步写入。",
        )),
    }
}

// 同一主机可能按路径接入不同团队。只显示可读的路由片段，不回显凭据、编码串或查询参数。
fn display_endpoint(secrets: &super::Secrets, p: &Value) -> Result<String> {
    let raw = str_field(p, "baseUrl");
    if !super::http_base(raw) {
        return Err(Error::conflict(
            "当前供应商地址无效，未还原。请先在「供应商」核对。",
        ));
    }
    let url = Url::parse(raw)?;
    let mut text = url.origin().ascii_serialization();
    let mut hidden = false;
    for part in url.path().trim_end_matches('/').split('/').skip(1) {
        let readable = !part.is_empty()
            && part.len() <= 32
            && part
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"._-~".contains(&b))
            && !super::secret(part)
            && !super::matches_re!(
                r"(?i)^(?:auth|bearer|session|pass|sig|access|oauth|login)$|[a-z0-9]{20,}",
                part
            )
            && secrets.clean(part) == part;
        if !readable || text.len() + part.len() > 220 {
            hidden = true;
            break;
        }
        text.push('/');
        text.push_str(part);
    }
    if hidden || secrets.clean(&text) != text {
        // 遇到疑似敏感内容就停止拼接，避免泄漏紧跟标识的下一段。
        text = format!("{}/[路径已隐藏]", secrets.clean(&text));
    }
    Ok(text)
}

fn safe_label(secrets: &super::Secrets, row: &Value) -> String {
    secrets
        .clean(str_field(row, "name"))
        .chars()
        .filter(|c| !c.is_control())
        .take(60)
        .collect()
}

// 1.x 和 preview.1 的代理地址与密钥是本地占位值，只看当前接管状态会把 A 的请求交给 B。
// 仅使用快照内的名称和匹配模型，不能用当前文件的名称填空，也不能拿当前分组消除歧义。
fn legacy_proxy<'a>(
    core: &Core,
    app: &str,
    target: &Target,
    providers: &'a [Value],
    hint: Option<&str>,
) -> Result<&'a Value> {
    let old = target
        .clients
        .iter()
        .map(|(_, o)| o)
        .find(|o| !o.provider_label.is_empty() && !o.model.is_empty())
        .ok_or_else(|| Error::conflict(NO_ROUTE))?;
    let mut matched = None;
    for row in providers.iter().filter(|p| {
        p["appType"] == app
            && p["name"] == old.provider_label
            && hint.is_none_or(|id| p["id"] == id)
    }) {
        let model_matches = if let Some(doc) = target.codex.as_ref() {
            let mut pref = catalog::fast_for(core, row, &Value::Null)?;
            context(doc, &mut pref)?;
            catalog::Selection::new(providers, row, &pref, true, false)?.model(row, "") == old.model
        } else {
            super::names(row).first().copied() == Some(old.model.as_str())
        };
        if model_matches && matched.replace(row).is_some() {
            return Err(Error::conflict(NO_ROUTE));
        }
    }
    matched.ok_or_else(|| Error::conflict(NO_ROUTE))
}

pub(super) fn prepare(core: &Core, uid: &str, app: &str, plan: &mut Plan) -> Result<String> {
    let app = canonical(app);
    let f = Paths::new(core);
    let touched = |file: &Path| plan.targets().any(|e| e.file == file);
    let route_files = live::paths(&f, app);
    if super::APPS
        .into_iter()
        .filter(|other| *other != app)
        .any(|other| live::paths(&f, other).iter().any(|path| touched(path)))
    {
        return Err(Error::conflict(
            "备份涉及不属于所选客户端的连接配置，未修改文件。",
        ));
    }
    let changes_route = route_files.iter().any(|p| touched(p));
    let includes_toml = touched(&f.codex);
    let includes_catalog = touched(&f.catalog);
    let contains_label = includes_toml || touched(&f.patch);
    let dir = core.data.join("backups").join(uid);
    let saved = files::parse_json(files::text(core, &dir.join("workbench.json"))?.as_deref())?;
    if !saved.as_object().is_some_and(|s| s.is_empty())
        && (saved["version"] != 1 || saved["app"] != app)
    {
        return Err(Error::conflict(
            "备份的客户端与工作台快照不符，未修改配置。",
        ));
    }
    let mut lines = restore_presets(core, plan, &f, &saved)?;
    if !changes_route {
        if includes_catalog {
            let doc = json_at(plan, core, &f.catalog)?;
            if super::connection::grouped(
                &core.db.get("proxyTakeover")?,
                &core.db.get("connectionAggregates")?,
                "codex",
            ) || doc["models"].as_array().is_some_and(|models| {
                models
                    .iter()
                    .any(|m| aggregation::is_alias(str_field(m, "slug")))
            }) {
                return Err(Error::conflict(
                    "聚合模型目录需要与对应连接模式一起还原，请选择完整的配置快照。",
                ));
            }
        }
        lines.push("本次仅还原所列文件及对应扩展设置，不切换工作台线路。".into());
        return Ok(lines.join("\n"));
    }
    let providers = core.db.snapshot()?;
    let status = core.proxy_status()?;
    let target = projected(core, plan, &f, app, &providers)?;
    let current = providers
        .iter()
        .find(|p| p["appType"] == app && p["isCurrent"] == true);
    let was = status["takeover"][app] == true;
    let mut proxied = false;
    let mut direct = false;
    for (client, o) in &target.clients {
        if o.base.is_empty() {
            continue;
        }
        if is_ours(client, o, &status["settings"], &saved) {
            check_listener(client, o, &status)?;
            proxied = true;
        } else {
            direct = true;
        }
    }
    if proxied && direct {
        return Err(Error::conflict(
            "该备份会让客户端同时使用代理和直连，未写入。请从「供应商」统一同步。",
        ));
    }
    let managed_codex = target.codex.as_ref().is_some_and(|doc| {
        doc["model_provider"] == "custom" && doc["model_catalog_json"] == files::CATALOG
    });
    let matched = if proxied {
        let p = if let Some(stamp) = saved.get("routeStamp") {
            let p = providers
                .iter()
                .find(|p| p["id"] == saved["providerId"] && p["appType"] == app)
                .ok_or_else(|| Error::conflict(LOST))?;
            if stamp != &route_stamp(p) {
                return Err(Error::conflict(
                    "备份中的供应商地址、协议、分组或默认模型已变更，未还原。请在「供应商」核对原线路并同步写入。",
                ));
            }
            p
        } else {
            // 旧格式即使带有 providerId，也没有保存当时的上游地址和模型摘要。
            // 编号只能缩小范围，不能代替文件里的线路名、模型与协议。
            if !contains_label {
                return Err(Error::conflict(NO_ROUTE));
            }
            let chosen =
                legacy_proxy(core, app, &target, &providers, saved["providerId"].as_str())?;
            lines.push(
                "旧接管快照没有原始上游地址。已核对名称与模型，请确认下方当前目标及路径。".into(),
            );
            chosen
        };
        if app == "deepseek-harness"
            && target
                .clients
                .iter()
                .any(|(_, o)| o.api.as_deref() != Some(dsh::wire(p, status["baseUrl"].as_str()).0))
        {
            return Err(Error::conflict(
                "备份所用的 DeepSeek Harness 协议已经变更。请重新同步线路。",
            ));
        }
        let port = &status["settings"]["port"];
        lines.push(format!(
            "本地代理 :{port} 正在监听，恢复后将{}接管。",
            if was { "保持" } else { "启用" }
        ));
        if !was {
            plan.toggle = Some((app.to_owned(), Some(str_field(p, "id").to_owned())));
        }
        Some(p)
    } else {
        if was {
            plan.toggle = Some((app.to_owned(), None));
        }
        if direct {
            let matched = resolve_direct(core, app, &providers, &target, &saved)?;
            // 旧版 DSH 可能只备份了地址而没有独立的凭据文件；不能把另一线路的配置沿用到旧地址。
            let dsh_mismatch = app == "deepseek-harness"
                && target.clients.iter().any(|(_, o)| {
                    !o.base.is_empty()
                        && o.api.is_some()
                        && providers
                            .iter()
                            .any(|p| p["appType"] == app && dsh::wire(p, None).1 == o.base)
                });
            if matched.is_none() && (managed_codex || dsh_mismatch) {
                return Err(Error::conflict(LOST));
            }
            lines.push(
                if was {
                    "还原后解除代理接管，使用备份中的直连配置。"
                } else {
                    "还原为直连配置，不启用代理接管。"
                }
                .into(),
            );
            matched
        } else {
            lines.push(
                if target.clients.iter().any(|(_, v)| v.official) {
                    "还原为 Codex 官方配置，不切换登录。"
                } else {
                    "快照没有已启用的服务地址，保留工作台的供应商偏好。"
                }
                .into(),
            );
            if was {
                lines.push("还原后解除当前客户端的代理接管。".into());
            }
            None
        }
    };
    let mut members = Vec::new();
    if let Some(group) = saved.get("aggregate") {
        let invalid =
            || Error::conflict("聚合成员、模型或线路与快照不一致，请核对后重新配置，未还原。");
        let p = matched.filter(|_| proxied).ok_or_else(invalid)?;
        let ids: Vec<String> =
            serde_json::from_value(group["ids"].clone()).map_err(|_| invalid())?;
        if ids.is_empty() || group["stamp"] != group_stamp(&ids, &providers)? {
            return Err(invalid());
        }
        let catalog =
            aggregation::catalog(app, &providers, p, Some(&ids)).map_err(|_| invalid())?;
        if app == "codex" {
            if !managed_codex {
                return Err(invalid());
            }
            let doc = json_at(plan, core, &f.catalog)?;
            let slugs = doc["models"].as_array().ok_or_else(invalid)?;
            if slugs.len() != catalog.models.len()
                || !slugs
                    .iter()
                    .zip(&catalog.models)
                    .all(|(row, model)| row["slug"] == model["id"])
            {
                return Err(invalid());
            }
        }
        if let Some(defaults) = group.get("defaults") {
            if !super::connection::valid_defaults(app, defaults) {
                return Err(invalid());
            }
            plan.model_defaults.insert(app.to_owned(), defaults.clone());
        }
        if app == "claude"
            && let Some(saved) = group.get("discovery")
        {
            if !claude::valid_discovery(saved) {
                return Err(invalid());
            }
            plan.claude_discovery = Some(saved.clone());
        }
        if app == "claude" && !group["menu"].is_null() {
            if !group["menu"].as_array().is_some_and(|v| {
                v.iter().all(|item| {
                    item.as_str()
                        .is_some_and(|s| s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit()))
                })
            }) {
                return Err(invalid());
            }
            plan.claude_menu = Some(group["menu"].clone());
        }
        if target.clients.iter().any(|(client, o)| {
            *client != "claude-desktop"
                && !o.model.is_empty()
                && !catalog.models.iter().any(|m| m["id"] == o.model)
        }) {
            return Err(invalid());
        }
        members = catalog.provider_ids;
        lines.push(format!(
            "恢复聚合模式：{} 个供应商，{} 个模型。",
            members.len(),
            catalog.models.len()
        ));
    } else {
        if target
            .clients
            .iter()
            .any(|(_, o)| aggregation::is_alias(&o.model))
        {
            return Err(Error::conflict(
                "该备份缺少聚合成员信息，无法验证模型别名，未还原。",
            ));
        }
        if app == "codex" && includes_catalog {
            let doc = json_at(plan, core, &f.catalog)?;
            if doc["models"].as_array().is_some_and(|rows| {
                rows.iter()
                    .any(|row| aggregation::is_alias(str_field(row, "slug")))
            }) {
                return Err(Error::conflict(
                    "备份内含不属于目标线路的聚合模型，未还原。",
                ));
            }
        } else if app == "codex" && was && core.db.get("connectionAggregates")?[app].is_array() {
            catalog::remove_aliases(core, plan)?;
        }
    }
    plan.members = Some(members);
    plan.expected = Some(providers.clone());
    if let Some(p) = matched {
        if managed_codex && includes_toml {
            let before = toml::parse(plan.read(core, &f.codex)?.unwrap_or_default())?;
            if let Some(defaults) = super::official::defaults(core, &before) {
                plan.state.push(("codexOfficialDefaults", defaults));
            }
        }
        if includes_toml
            && managed_codex
            && let Some(doc) = target.codex.as_ref()
            && complete_codex_pair(core, plan, &f, doc, &providers, proxied)?
        {
            lines.push(
                "旧快照缺少配套认证文件，将同步该线路的受管 API 配置；不会更换官方登录。".into(),
            );
        }
        let secrets = super::Secrets::collect(core, "")?;
        if saved["providerId"] == p["id"]
            && !proxied
            && managed_codex
            && saved
                .get("routeStamp")
                .is_some_and(|stamp| stamp != &route_stamp(p))
        {
            return Err(Error::conflict(
                "该供应商的地址、分组或模型有变化。请先核对后再同步，未修改配置。",
            ));
        }
        if saved["providerId"] == p["id"]
            && saved
                .get("modelListStamp")
                .is_some_and(|stamp| stamp != &model_list_stamp(p))
        {
            lines.push("注意：该供应商的可用模型列表已变更。恢复不会覆盖最新列表，后续同步会按最新列表更新。".into());
        }
        lines.push(format!(
            "工作台线路：{} → {}",
            current
                .map(|row| safe_label(&secrets, row))
                .unwrap_or_else(|| "未选择".into()),
            safe_label(&secrets, p)
        ));
        let endpoint = display_endpoint(&secrets, p)?;
        lines.push(format!("当前供应商地址：{endpoint}（不覆盖现有凭据）"));
        if let Some(model) = target
            .clients
            .iter()
            .map(|(_, o)| o.model.as_str())
            .find(|m| crate::api::model_slug(m))
        {
            let before = current
                .map(|p| str_field(p, "model"))
                .filter(|v| crate::api::model_slug(v))
                .unwrap_or("未指定");
            lines.push(format!(
                "默认模型：{} → {}",
                secrets.clean(before),
                secrets.clean(model)
            ));
            if matches!(app, "codex" | "deepseek-harness" | "gemini" | "antigravity") {
                let pref = if let Some(doc) = target.codex.as_ref()
                    && (managed_codex || proxied)
                {
                    let mut pref = catalog::fast_for(core, p, &Value::Null)?;
                    context(doc, &mut pref)?;
                    Some(pref)
                } else {
                    None
                };
                if let Some(next) =
                    live::expected_model(core, p, &providers, proxied, pref.as_ref())
                    && next != model
                {
                    let next = if crate::api::model_slug(&next) {
                        secrets.clean(&next)
                    } else {
                        "已保存模型".into()
                    };
                    lines.push(format!("快照保留的是客户端文件中的模型，与供应商已保存的默认模型不同。下次同步将改用 {next}。"));
                }
            }
        }
        let pref = if includes_toml
            && let Some(doc) = &target.codex
            && (managed_codex || proxied)
        {
            if saved["aggregate"]["tier"] == "ultrafast" && doc["service_tier"] == "default" {
                let mut original = doc.clone();
                original["service_tier"] = json!("ultrafast");
                restore_fast(core, plan, p, &original, &mut lines)?
            } else {
                restore_fast(core, plan, p, doc, &mut lines)?
            }
        } else {
            None
        };
        plan.restored_provider = Some(RestoredProvider {
            app: app.to_owned(),
            id: str_field(p, "id").to_owned(),
            fast: pref,
        });
    } else if direct {
        plan.warnings.push(UNMATCHED);
        lines.push(UNMATCHED.into());
    }
    Ok(lines.join("\n"))
}

// 预览后即使旧快照没有历史地址，确认也只能应用刚才展示的那条线路。
// 版本只在内存中跟随确认框或助手提案传递；不把地址、凭据或提示词正文写入新字段。
pub(super) fn review_id(core: &Core, uid: &str, plan: &Plan, summary: &str) -> Result<String> {
    let mut hash = Sha256::new();
    let route = plan
        .restored_provider
        .as_ref()
        .map(|r| core.db.provider(&r.id).map(|p| route_stamp(&p)))
        .transpose()?;
    serde_json::to_writer(
        &mut hash,
        &(
            uid,
            route,
            summary,
            plan.targets().count(),
            &plan.members,
            &plan.claude_menu,
            &plan.claude_discovery,
            &plan.model_defaults,
        ),
    )?;
    for selection in &plan.prompts {
        serde_json::to_writer(&mut hash, &(&selection.app, &selection.id))?;
    }
    Ok(hex::encode(hash.finalize()))
}

pub(crate) fn restore_preview(core: &Core, uid: &str) -> Result<Value> {
    let _lock = core.configs.0.lock();
    let (app, mut plan) = files::backup_plan(core, uid)?;
    let summary = prepare(core, uid, &app, &mut plan)?;
    let review = review_id(core, uid, &plan, &summary)?;
    Ok(
        json!({"id":uid,"appType":app,"fileCount":plan.targets().count(),"summary":summary,"review":review}),
    )
}
