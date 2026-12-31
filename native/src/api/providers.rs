//! 本地供应商、专属通道和速度偏好。配置切换串行，模型探活和远端请求不占用数据库锁。
use super::*;
use crate::{aggregation::is_alias, canonical, db::provider_view, protocol_for};
use url::Url;

fn check_app(app: &str) -> Result<&str> {
    let app = canonical(app);
    if !APPS.contains(&app) {
        return Err(Error::bad("不支持此客户端。"));
    }
    Ok(app)
}
fn endpoint(raw: &str) -> Result<Url> {
    let parsed = Url::parse(raw)?;
    if raw.len() > 4096
        || raw.contains(['\\', '\r', '\n', '\t', ' '])
        || !matches!(parsed.scheme(), "http" | "https")
        || !parsed.has_host()
        || !parsed.username().is_empty()
        || parsed.password().is_some()
        || parsed.query().is_some()
        || parsed.fragment().is_some()
    {
        return Err(Error::bad(
            "请输入不含账号、查询参数和片段的 HTTP(S) 服务地址。",
        ));
    }
    Ok(parsed)
}
fn bools(p: &Value, names: &[&str]) -> Result<()> {
    for &k in names {
        if p.get(k).is_some_and(|v| !v.is_boolean()) {
            return Err(Error::bad("开关参数格式有误。"));
        }
    }
    Ok(())
}
fn validate_map(map: &Value, claude: bool) -> Result<()> {
    if claude {
        only(map, &["opus", "sonnet", "haiku", "defaultModel"])?;
    }
    let map = map
        .as_object()
        .ok_or_else(|| Error::bad("请填写有效的模型映射。"))?;
    if map.iter().any(|(k, v)| {
        k.is_empty()
            || k.len() > 256
            || is_alias(k)
            || v.as_str().is_some_and(is_alias)
            || k.chars().any(char::is_control)
            || matches!(k.as_str(), "__proto__" | "constructor" | "prototype")
            || !text(v, 256)
    }) {
        return Err(Error::bad("模型映射中有无效的模型名称。"));
    }
    Ok(())
}
fn merged(mut base: Value, patch: &Value) -> Result<Value> {
    let fields = patch
        .as_object()
        .ok_or_else(|| Error::bad("请提供有效的配置。"))?;
    base.as_object_mut()
        .ok_or_else(|| Error::bad("本地配置格式有误。"))?
        .extend(fields.clone());
    Ok(base)
}
pub(crate) fn normalize_fast(core: &Core, input: &Value) -> Result<Value> {
    only(
        input,
        &[
            "enabled",
            "serviceTier",
            "speedMode",
            "ultraFastProviderId",
            "astraOnlyProviderId",
            "routeAstraToOnlyAstra",
            "respectClientServiceTier",
            "catalogSpeedVariants",
            "strategy",
            "injectCodexCatalogFast",
            "fastModelMap",
            "codexContextWindow",
            "codexAutoCompactTokenLimit",
            "reasoningEffort",
        ],
    )?;
    bools(
        input,
        &[
            "enabled",
            "routeAstraToOnlyAstra",
            "respectClientServiceTier",
            "catalogSpeedVariants",
            "injectCodexCatalogFast",
        ],
    )?;
    let mut config = merged(crate::db::fast_defaults(), input)?;
    if !matches!(
        field(&config, "strategy"),
        "tier_only" | "fast_suffix" | "hybrid"
    ) {
        return Err(Error::bad("不支持此加速策略。"));
    }
    validate_map(&config["fastModelMap"], false)?;
    for k in ["ultraFastProviderId", "astraOnlyProviderId"] {
        if !config[k].is_null() {
            let p = core.db.provider(field(&config, k)).ok();
            if !p.is_some_and(|v| v["protocol"] == "openai-responses") {
                return Err(Error::bad("专属通道需要绑定有效的 Responses 供应商。"));
            }
        }
    }
    let number = |k: &str, min: u64| -> Result<Option<u64>> {
        if config[k].is_null() {
            return Ok(None);
        }
        Ok(Some(
            config[k]
                .as_u64()
                .filter(|val| (min..=2_000_000).contains(val))
                .ok_or_else(|| Error::bad(format!("上下文数值需在 {min} 至 2000000 范围内。")))?,
        ))
    };
    if let (Some(window), Some(compact)) = (
        number("codexContextWindow", 32_000)?,
        number("codexAutoCompactTokenLimit", 16_000)?,
    ) && compact >= window
    {
        return Err(Error::bad("自动压缩阈值必须小于上下文窗口。"));
    }
    let mode = match input.get("speedMode") {
        Some(v) => v.as_str().unwrap_or_default(),
        None if input["enabled"] == false => "standard",
        None if input["serviceTier"] == "ultrafast" => "ultrafast",
        _ => "fast",
    };
    let tier = match mode {
        "standard" => "default",
        "fast" => "priority",
        "ultrafast" => "ultrafast",
        _ => return Err(Error::bad("无效的速度档位。")),
    };
    config["speedMode"] = json!(mode);
    config["enabled"] = json!(mode != "standard");
    config["serviceTier"] = json!(tier);
    Ok(config)
}
fn key_inputs(fields: &Value) -> Result<usize> {
    bools(fields, &["autoCreatePhuketKey"])?;
    let count = usize::from(fields.get("apiKey").is_some())
        + usize::from(fields.get("phuketKeyId").is_some())
        + usize::from(fields["autoCreatePhuketKey"] == true);
    if count > 1 {
        return Err(Error::bad("不能同时指定多个密钥来源。"));
    }
    if let Some(v) = fields.get("apiKey")
        && !v.as_str().is_some_and(|s| {
            !s.is_empty()
                && s.len() <= 16384
                && s.bytes().all(|c| c.is_ascii_graphic())
                && !s.contains("...")
                && !s.contains("**")
        })
    {
        return Err(Error::bad("请输入未遮盖的 API 密钥。"));
    }
    Ok(count)
}
async fn validate_provider(
    core: &Core,
    mut patch: Value,
    existing: Option<&Value>,
) -> Result<Value> {
    only(
        &patch,
        &[
            "name",
            "appType",
            "protocol",
            "baseUrl",
            "apiKey",
            "phuketKeyId",
            "autoCreatePhuketKey",
            "phuketGroupId",
            "phuketGroupName",
            "phuketPlatform",
            "rateMultiplier",
            "model",
            "claudeModelMap",
            "codexFastConfig",
            "availableModels",
            "inFailoverQueue",
            "priority",
            "notes",
        ],
    )?;
    bools(&patch, &["inFailoverQueue"])?;
    if existing.is_some() && patch.get("appType").is_some() {
        return Err(Error::bad("已保存的配置不能更换客户端类型。"));
    }
    let combined = merged(existing.cloned().unwrap_or_else(|| json!({})), &patch)?;
    let app = check_app(field(&combined, "appType"))?;
    let protocol = field(&combined, "protocol");
    if !(matches!(
        protocol,
        "openai-responses" | "anthropic-messages" | "gemini-native"
    ) && (app == "deepseek-harness" || protocol == protocol_for(app)))
    {
        return Err(Error::bad("该协议与所选客户端不兼容。"));
    }
    if !text(&combined["name"], 512)
        || patch["model"].as_str().is_some_and(is_alias)
        || patch
            .get("model")
            .is_some_and(|x| !x.is_null() && !text(x, 256))
        || ["phuketGroupName", "phuketPlatform"]
            .iter()
            .any(|&k| patch.get(k).is_some_and(|x| !text(x, 512)))
        || patch
            .get("notes")
            .is_some_and(|s| s.as_str().is_none_or(|s| s.len() > 8192))
        || patch.get("priority").is_some_and(|n| !n.is_i64())
        || patch
            .get("rateMultiplier")
            .is_some_and(|n| n.as_f64().is_none_or(|v| v < 0.))
        || (!combined["phuketGroupId"].is_null()
            && combined["phuketGroupId"].as_i64().is_none_or(|n| n < 1))
    {
        return Err(Error::bad("请检查供应商名称、模型、分组或优先级。"));
    }
    if let Some(models) = patch.get("availableModels")
        && !models.as_array().is_some_and(|a| {
            a.len() <= 4096
                && a.iter()
                    .all(|m| text(m, 256) && !m.as_str().is_some_and(is_alias))
        })
    {
        return Err(Error::bad("模型列表格式不合法。"));
    }
    if let Some(map) = patch.get("claudeModelMap") {
        validate_map(map, true)?
    }
    if !patch["codexFastConfig"].is_null() {
        patch["codexFastConfig"] = normalize_fast(core, &patch["codexFastConfig"])?
    }
    let url = endpoint(field(&combined, "baseUrl"))?;
    let sources = key_inputs(&patch)?;
    if sources == 0 {
        let old = existing.ok_or_else(|| Error::bad("请选择密钥来源。"))?;
        if endpoint(field(old, "baseUrl"))?.origin() != url.origin() {
            return Err(Error::bad("切换服务地址时需要提供对应的新密钥。"));
        }
        if patch.get("phuketGroupId").is_some()
            && !patch["phuketGroupId"].is_null()
            && patch["phuketGroupId"] != old["phuketGroupId"]
        {
            return Err(Error::bad("切换分组时请选择该分组对应的密钥。"));
        }
    } else if !patch["apiKey"].is_string() {
        if patch.get("phuketGroupId") == Some(&Value::Null) {
            return Err(Error::bad("自定义通道不支持分组密钥。"));
        }
        let service = endpoint(&core.base_url)?;
        if url.origin() != service.origin()
            || !matches!(
                url.path().trim_end_matches('/'),
                "" | "/v1" | "/v1beta" | "/antigravity" | "/antigravity/v1beta"
            )
        {
            return Err(Error::bad("分组密钥只能绑定到 PhuketAI 官方服务地址。"));
        }
        let mut bound = combined["phuketGroupId"].as_i64();
        if bound.is_none()
            && let Some(id) = patch["phuketKeyId"].as_i64()
            && cloud::newapi::keys::token_id(id).is_ok()
        {
            // 只传令牌编号时，先解析它的实际分组，再统一走分组、模型和协议授权。
            let session = cloud::Session::required(core)?;
            let info = cloud::newapi::keys::inspect(&session, id).await?;
            let group = info["group_id"]
                .as_i64()
                .ok_or_else(|| Error::bad("未能确认令牌分组。"))?;
            patch["phuketGroupId"] = json!(group);
            bound = Some(group);
        }
        let mut selection = patch.clone();
        if bound.is_some_and(cloud::newapi::catalog::is_group_id) {
            for name in [
                "model",
                "availableModels",
                "claudeModelMap",
                "phuketGroupName",
            ] {
                if !combined[name].is_null() {
                    selection[name] = combined[name].clone();
                }
            }
        }
        selection["appType"] = json!(app);
        selection["protocol"] = json!(protocol);
        selection["baseUrl"] = combined["baseUrl"].clone();
        let key = if let Some(g) = bound {
            cloud::group_key(core, g, &selection).await?
        } else if let Some(k) = patch["phuketKeyId"].as_i64() {
            let key = cloud::raw_key(core, k).await?;
            if key["item"]["status"] != "active" {
                return Err(Error::bad("该密钥已停用。"));
            }
            patch["phuketGroupId"] = key["item"]["group_id"].clone();
            key
        } else {
            return Err(Error::bad("自动创建密钥需要先选择分组。"));
        };
        patch["apiKey"] = key["key"].clone();
    }
    if let Some(o) = patch.as_object_mut() {
        o.remove("phuketKeyId");
        o.remove("autoCreatePhuketKey");
    }
    Ok(patch)
}
fn save_fast(core: &Core, cfg: &Value, sync_menu: bool) -> Result<()> {
    let mut settings = core.db.get("settings")?;
    settings["defaultGptFastConfig"] = cfg.clone();
    if let Some(current) = core.db.current("codex")?
        && let Some(mut pref) = current["codexFastConfig"].as_object().cloned()
    {
        for key in [
            "catalogSpeedVariants",
            "ultraFastProviderId",
            "astraOnlyProviderId",
            "routeAstraToOnlyAstra",
            "codexContextWindow",
            "codexAutoCompactTokenLimit",
        ] {
            if !sync_menu && matches!(key, "catalogSpeedVariants" | "ultraFastProviderId") {
                continue;
            }
            if let Some(v) = cfg.get(key) {
                pref.insert(key.into(), v.clone());
            }
        }
        core.db
            .update_provider(field(&current, "id"), &json!({"codexFastConfig":pref}))?;
    }
    core.db
        .set_many(&[("settings", &settings), ("fastMode", cfg)])
}
fn update_settings(core: &Core, params: &Value) -> Result<Value> {
    only(
        params,
        &[
            "theme",
            "language",
            "backupBeforeSwitch",
            "autoCheckUpdates",
            "autoSilentUpdate",
            "autoInstallSignedUpdates",
            "seenTutorialVersion",
            "defaultGptFastConfig",
        ],
    )?;
    bools(
        params,
        &[
            "backupBeforeSwitch",
            "autoCheckUpdates",
            "autoSilentUpdate",
            "autoInstallSignedUpdates",
        ],
    )?;
    let mut next = merged(core.db.get("settings")?, params)?;
    if !matches!(field(&next, "theme"), "system" | "light" | "dark")
        || !matches!(field(&next, "language"), "zh-CN" | "en")
        || next
            .get("seenTutorialVersion")
            .is_some_and(|v| v.as_str().is_none_or(|s| s.len() > 64))
    {
        return Err(Error::bad("无效的显示或更新偏好。"));
    }
    if params.get("defaultGptFastConfig").is_some() {
        let fast = normalize_fast(core, &next["defaultGptFastConfig"])?;
        next["defaultGptFastConfig"] = fast.clone();
        core.db
            .set_many(&[("settings", &next), ("fastMode", &fast)])?;
    } else {
        core.db.set("settings", &next)?;
    }
    // 只在落库成功后唤醒更新任务，不依赖设置页是否仍在渲染。
    if [
        "autoCheckUpdates",
        "autoSilentUpdate",
        "autoInstallSignedUpdates",
    ]
    .iter()
    .any(|name| params.get(*name).is_some())
    {
        core.updates.preferences_changed();
    }
    Ok(next)
}
fn dedicated_match(v: &Value, astra: bool) -> bool {
    let id = v["id"].as_i64().or_else(|| v["phuketGroupId"].as_i64());
    let name = format!("{}{}", field(v, "name"), field(v, "phuketGroupName"))
        .to_lowercase()
        .replace([' ', '_', '-'], "");
    if astra {
        id == Some(155) || name.contains("onlyastra") || name.contains("仅astra")
    } else {
        matches!(id, Some(153 | 154)) || name.contains("ultrafast")
    }
}
async fn setup(core: &Core, params: &Value, astra: bool) -> Result<Value> {
    only(
        params,
        &[
            "groupId",
            "apiKey",
            "phuketKeyId",
            "autoCreatePhuketKey",
            "enableProxyTakeover",
            "enableCodexMenu",
            "applyToCodex",
        ],
    )?;
    bools(
        params,
        &["enableProxyTakeover", "enableCodexMenu", "applyToCodex"],
    )?;
    let default = if astra { 155 } else { 153 };
    let binding = if astra {
        "astraOnlyProviderId"
    } else {
        "ultraFastProviderId"
    };
    let mut cfg = core.db.get("fastMode")?;
    let gid = match params.get("groupId") {
        None => None,
        Some(g) => Some(
            g.as_i64()
                .filter(|&v| v > 0)
                .ok_or_else(|| Error::bad("分组编号不正确。"))?,
        ),
    };
    let current = core.db.current("codex")?;
    let do_takeover = if astra {
        params["enableProxyTakeover"] != false
    } else {
        params["enableCodexMenu"] == true
    };
    if do_takeover && configs::is_official(core) {
        return Err(Error::conflict(
            "正在使用 Codex 官方订阅，请先切换到供应商再启用代理接管。",
        ));
    }
    if !astra
        && params["applyToCodex"] == true
        && params["enableCodexMenu"] != true
        && current.is_none()
    {
        return Err(Error::conflict("请先选择 Codex 供应商。"));
    }
    let list = core.db.providers(Some("codex"))?;
    let mut prior = None;
    if key_inputs(params)? == 0 {
        prior = list
            .iter()
            .filter(|p| {
                p["protocol"] == "openai-responses"
                    && dedicated_match(p, astra)
                    && gid.is_none_or(|g| p["phuketGroupId"] == g)
            })
            .min_by_key(|p| (p["id"] != cfg[binding], p["phuketGroupId"] != default))
            .cloned();
    }
    let provider = if let Some(p) = prior {
        p
    } else {
        let response = cloud::handle(core, "GET", "/api/phuket/groups", json!({})).await?;
        let group = response["groups"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|g| {
                g["protocol"] == "openai-responses"
                    && dedicated_match(g, astra)
                    && gid.is_none_or(|id| g["id"] == id)
            })
            .min_by_key(|g| g["id"] != default)
            .ok_or_else(|| Error::bad("未找到可用的专属分组。"))?;
        let g = group["id"]
            .as_i64()
            .ok_or_else(|| Error::bad("分组信息不完整。"))?;
        let models = cloud::allowed_models(group);
        let key = cloud::group_key(core, g, params).await?;
        let mut p = json!({"protocol":"openai-responses","baseUrl":format!("{}/v1",core.base_url.trim_end_matches('/')),"apiKey":key["key"],
            "phuketGroupId":g,"phuketGroupName":group["name"],"phuketPlatform":group["platform"],"rateMultiplier":group["rate_multiplier"],
            "availableModels":models,"model":cloud::recommended(&models,"openai-responses")});
        if let Some(old) = list.iter().find(|p| {
            p["phuketGroupId"] == g
                && p["protocol"] == "openai-responses"
                && p["baseUrl"] == p_url(core)
        }) {
            core.db.update_provider(field(old, "id"), &p)?
        } else {
            p["appType"] = json!("codex");
            p["name"] = group["name"].clone();
            core.db.create_provider(&p)?
        }
    };
    cfg[binding] = provider["id"].clone();
    if astra {
        cfg["routeAstraToOnlyAstra"] = json!(true);
    } else if do_takeover {
        cfg["catalogSpeedVariants"] = json!(true);
    }
    let cfg = normalize_fast(core, &cfg)?;
    let mut result = json!({"fastMode":cfg,"system":not_applied()});
    if do_takeover {
        // 先找到承载目录的供应商；只有接管实际成功，才改变当前项。
        let menu = current.as_ref().unwrap_or_else(|| {
            if astra {
                return &provider;
            }
            list.iter()
                .find(|p| {
                    p["id"] != cfg["ultraFastProviderId"]
                        && p["id"] != cfg["astraOnlyProviderId"]
                        && !dedicated_match(p, false)
                        && !dedicated_match(p, true)
                })
                .or_else(|| list.first())
                .unwrap_or(&provider)
        });
        let pid = field(menu, "id");
        let v = configs::takeover(core, "codex", true, Some(&cfg), Some(pid)).await?;
        if current.is_none() {
            core.db.set_current("codex", pid)?;
        }
        result["system"] = v["system"].clone();
        result["proxy"] = v["proxy"].clone();
    } else if astra && current.is_none() {
        core.db.set_current("codex", field(&provider, "id"))?;
    } else if !astra
        && params["applyToCodex"] == true
        && let Some(p) = current
        && !configs::is_official(core)
    {
        result["system"] = configs::apply(
            core,
            &p,
            &json!({"fast":cfg,"proxyRoot":core.proxy_root("codex")}),
        )?;
    }
    save_fast(core, &cfg, !astra && do_takeover)?;
    result["provider"] = provider_view(&core.db.provider(field(&provider, "id"))?);
    Ok(result)
}
fn p_url(core: &Core) -> String {
    format!("{}/v1", core.base_url.trim_end_matches('/'))
}

// 发现与测试会更新供应商模型。同步失败时仅回退本轮改动，不能用旧快照覆盖并发编辑。
fn refresh_after_change(
    core: &Core,
    before: &[Value],
    fields: &[&str],
    aggregates_only: bool,
) -> Result<()> {
    let after = core.db.snapshot()?;
    let groups = core.db.get("connectionAggregates")?;
    let flags = core.db.get("proxyTakeover")?;
    let mut changes = Vec::new();
    for row in after.iter() {
        let id = field(row, "id");
        let Some(prev) = before.iter().find(|p| p["id"] == id) else {
            continue;
        };
        if aggregates_only
            && !APPS.iter().any(|&app| {
                flags[app] == true
                    && groups[app]
                        .as_array()
                        .is_some_and(|ids| ids.iter().any(|v| v == id))
            })
        {
            continue;
        }
        let mut old = json!({});
        for &k in fields {
            if prev[k] != row[k] {
                old[k] = prev[k].clone();
            }
        }
        if !old.as_object().unwrap().is_empty() {
            changes.push((id.to_owned(), row, old));
        }
    }
    let ids = changes
        .iter()
        .map(|(id, _, _)| id.clone())
        .collect::<Vec<_>>();
    if let Err(e) = configs::refresh_menus(core, &ids, aggregates_only) {
        let mut failed = false;
        for (id, expected, old) in changes {
            failed |= !core.db.provider(&id).is_ok_and(|v| &v == expected)
                || core.db.update_provider(&id, &old).is_err();
        }
        if failed {
            return Err(Error::conflict(
                "聚合目录刷新失败，供应商已在其他操作中变化，请核对后重新同步。",
            ));
        }
        return Err(e);
    }
    Ok(())
}

pub(super) async fn handle(core: &Core, method: &str, path: &str, params: Value) -> Result<Value> {
    match (method, path) {
        ("GET", "/api/providers") => {
            only(&params, &["appType"])?;
            let app = params["appType"].as_str().map(check_app).transpose()?;
            let providers = core.db.snapshot()?;
            return Ok(Value::Array(
                providers
                    .iter()
                    .filter(|p| app.is_none_or(|a| p["appType"] == a))
                    .map(provider_view)
                    .collect(),
            ));
        }
        ("GET", "/api/fast-mode") => return core.db.get("fastMode"),
        ("GET", "/api/settings") => return core.db.get("settings"),
        ("POST", "/api/providers/refresh-models") => {
            let _guard = core.changes.lock().await;
            let before = core.db.snapshot()?;
            let v = cloud::refresh_models(core, &params).await?;
            if v["updatedCount"].as_u64().unwrap_or(0) > 0 {
                refresh_after_change(core, &before, &["availableModels", "model"], false)?;
            }
            return Ok(v);
        }
        _ => {}
    }
    let parts = path.split('/').collect::<Vec<_>>();
    if let ("POST", ["", "api", "providers", pid, "test"]) = (method, parts.as_slice()) {
        let _guard = core.changes.lock().await;
        let before = core.db.provider(pid)?;
        let result = cloud::test_provider(core, &before).await?;
        refresh_after_change(core, &[before], &["availableModels"], true)?;
        return Ok(result);
    }
    let _guard = core.changes.lock().await;
    match (method, parts.as_slice()) {
        ("PUT", ["", "api", "settings"]) => update_settings(core, &params),
        ("PUT", ["", "api", "fast-mode"]) => {
            only(&params, &["config", "applyToCodex"])?;
            bools(&params, &["applyToCodex"])?;
            let cfg = normalize_fast(core, &params["config"])?;
            let mut system = not_applied();
            if params["applyToCodex"] == true {
                let current = core
                    .db
                    .current("codex")?
                    .ok_or_else(|| Error::conflict("请先选择 Codex 供应商。"))?;
                if !configs::is_official(core) {
                    system = configs::apply(
                        core,
                        &current,
                        &json!({"fast":cfg,"proxyRoot":core.proxy_root("codex")}),
                    )?
                }
            }
            save_fast(
                core,
                &cfg,
                params["applyToCodex"] == true && core.proxy_root("codex").is_some(),
            )?;
            Ok(json!({"config":cfg,"system":system}))
        }
        ("POST", ["", "api", "fast-mode", "setup-astra-only"]) => setup(core, &params, true).await,
        ("POST", ["", "api", "fast-mode", "setup-ultrafast"]) => setup(core, &params, false).await,
        ("POST", ["", "api", "providers"]) => {
            let clean = validate_provider(core, params, None).await?;
            Ok(provider_view(&core.db.create_provider(&clean)?))
        }
        ("PUT", ["", "api", "providers", pid]) => {
            let p = core.db.provider(pid)?;
            let clean = validate_provider(core, params, Some(&p)).await?;
            let updated = core.db.update_provider(pid, &clean)?;
            let mut keys: Vec<&str> = clean
                .as_object()
                .unwrap()
                .keys()
                .map(String::as_str)
                .collect();
            if clean.get("phuketGroupId") == Some(&Value::Null) {
                keys.extend(["phuketGroupName", "phuketPlatform", "rateMultiplier"]);
            }
            refresh_after_change(core, &[p], &keys, true)?;
            Ok(provider_view(&updated))
        }
        ("DELETE", ["", "api", "providers", pid]) => {
            core.db.delete_provider(pid)?;
            Ok(Value::Null)
        }
        ("GET", ["", "api", "providers", pid, "preview-diff"]) => {
            configs::preview(core, &core.db.provider(pid)?)
        }
        ("POST", ["", "api", "providers", pid, "activate"]) => {
            only(&params, &["applyToSystem"])?;
            bools(&params, &["applyToSystem"])?;
            let p = core.db.provider(pid)?;
            let app = field(&p, "appType");
            if configs::connection::grouped(
                &core.db.get("proxyTakeover")?,
                &core.db.get("connectionAggregates")?,
                app,
            ) {
                let system = if params["applyToSystem"] == false {
                    if p["isCurrent"] != true {
                        return Err(Error::conflict("切换聚合主线路必须同时同步客户端配置。"));
                    }
                    not_applied()
                } else {
                    configs::connection::activate(core, app, pid).await?
                };
                return Ok(
                    json!({"provider":provider_view(&core.db.provider(pid)?),"system":system}),
                );
            }
            let system = if params["applyToSystem"] == false {
                not_applied()
            } else if app == "codex"
                && core.db.get("codexResumeProxy")? == true
                && core.proxy_root(app).is_none()
            {
                configs::takeover(core, app, true, None, Some(pid)).await?["system"].take()
            } else {
                configs::apply(core, &p, &json!({"proxyRoot":core.proxy_root(app)}))?
            };
            Ok(json!({"provider":provider_view(&core.db.set_current(app,pid)?),"system":system}))
        }
        _ => Err(Error::missing("没有此供应商操作。")),
    }
}
