use super::*;
use crate::{cloud, protocol_for};

type Output = Result<(Value, String)>;

const PROVIDERS: &[&str] = &["providers", "overview"];
const PROXY: &[&str] = &["proxy", "overview"];
const FAST: &[&str] = &["fast", "overview", "providers", "proxy"];
const ROUTES: &[&str] = &["routes", "proxy", "overview"];

/// 所有变更复用现有管理操作；每个子步骤一完成就记下已变更，后续失败不能误报全部未执行。
async fn write(
    core: &Core,
    progress: &mut Progress,
    method: &str,
    path: &str,
    p: Value,
    topics: &[&'static str],
) -> Result<Value> {
    let result = call(core, method, path, p).await?;
    progress.mutated(topics);
    Ok(result)
}

async fn activate(core: &Core, progress: &mut Progress, id: &str) -> Result<Value> {
    write(
        core,
        progress,
        "POST",
        &format!("/api/providers/{}/activate", component(id)?),
        json!({"applyToSystem":true}),
        PROVIDERS,
    )
    .await
}

fn applied(system: &Value) -> Value {
    json!({"applied":system["applied"],"changedCount":list(&system["changedPaths"]).len(),"backupId":system["backupId"]})
}

async fn provider(core: &Core, args: &Value, progress: &mut Progress) -> Output {
    let app = s(args, "appType");
    let mut patch = pick(args, &["name", "model", "inFailoverQueue"]);
    let existing = if let Some(id) = args["providerId"].as_str() {
        let item = core.db.provider(component(id)?)?;
        if item["appType"] != app {
            return Err(Error::conflict("所选供应商不属于目标客户端。"));
        }
        Some(item)
    } else if let Some(gid) = args["phuketGroupId"].as_i64() {
        let group = config::group(core, gid).await?;
        if !list(&group["supportedAppTypes"]).iter().any(|v| v == app)
            || group["operating_access"]["allowed"] == false
        {
            return Err(Error::bad("此分组不可用或不支持当前客户端。"));
        }
        let prior = core
            .db
            .snapshot()?
            .iter()
            .find(|p| {
                p["appType"] == app
                    && p["phuketGroupId"] == gid
                    && config::url(s(p, "baseUrl"))
                        .ok()
                        .zip(config::url(&core.base_url).ok())
                        .is_some_and(|(a, b)| a.origin() == b.origin())
            })
            .cloned();
        let protocol = if app == "deepseek-harness" {
            s(&group, "protocol")
        } else {
            protocol_for(app)
        };
        let models = cloud::allowed_models(&group);
        if !models.is_empty() {
            patch["availableModels"] = json!(models);
        }
        if prior.as_ref().is_none_or(|p| s(p, "apiKey").is_empty()) || args.get("apiKey").is_some()
        {
            let key = config::acquire(core, gid, args, true).await?;
            patch["apiKey"] = key["key"].clone();
            patch["name"] = json!(first(&[s(args, "name"), s(&group, "name")]));
            patch["baseUrl"] = json!(config::endpoint(core, protocol, &group));
            patch["phuketGroupId"] = json!(gid);
            patch["phuketGroupName"] = group["name"].clone();
            patch["protocol"] = json!(protocol);
            if !s(&group, "platform").is_empty() {
                patch["phuketPlatform"] = group["platform"].clone();
            }
            if group["rate_multiplier"].is_number() {
                patch["rateMultiplier"] = group["rate_multiplier"].clone();
            }
            if patch.get("model").is_none()
                && let Some(default) = cloud::recommended(&models, protocol)
            {
                patch["model"] = json!(default);
            }
            if protocol == "anthropic-messages" {
                patch["claudeModelMap"] = cloud::claude_map(&models);
            }
            progress.topics(&["keys"]);
        }
        prior
    } else {
        config::url(s(args, "baseUrl"))?;
        patch["name"] = json!(first(&[s(args, "name"), &format!("{app} 自定义供应商")]));
        patch["baseUrl"] = args["baseUrl"].clone();
        patch["apiKey"] = args["apiKey"].clone();
        patch["protocol"] = json!(protocol_for(app));
        None
    };
    let new = existing.is_none();
    let mut saved = if let Some(item) = existing {
        if patch.as_object().is_some_and(|o| o.is_empty()) {
            item
        } else {
            write(
                core,
                progress,
                "PUT",
                &format!("/api/providers/{}", component(s(&item, "id"))?),
                patch,
                PROVIDERS,
            )
            .await?
        }
    } else {
        patch["appType"] = json!(app);
        write(core, progress, "POST", "/api/providers", patch, PROVIDERS).await?
    };
    let enable = args["activate"] != false;
    let mut system = Value::Null;
    if enable {
        let result = activate(core, progress, s(&saved, "id")).await?;
        system = applied(&result["system"]);
        if result["provider"].is_object() {
            saved = result["provider"].clone();
        }
    }
    let note = format!(
        "{}供应商「{}」{}",
        if new { "已新建" } else { "已选择" },
        s(&saved, "name"),
        if enable {
            "，已激活并同步客户端配置"
        } else {
            ""
        }
    );
    Ok((
        json!({"provider":pick(&saved,&["id","name","appType","protocol","baseUrl","model","isCurrent"]),"activated":enable,"system":system}),
        note,
    ))
}

async fn takeover(core: &Core, progress: &mut Progress, app: &str, enabled: bool) -> Result<()> {
    if !APPS.contains(&app) {
        return Err(Error::bad("不支持该客户端的接管。"));
    }
    write(
        core,
        progress,
        "POST",
        "/api/proxy/takeover",
        json!({"appType":app,"enable":enabled}),
        PROXY,
    )
    .await?;
    Ok(())
}

async fn dedicated(core: &Core, progress: &mut Progress, astra: bool) -> Result<Value> {
    let (route, mut params) = if astra {
        (
            "/api/fast-mode/setup-astra-only",
            json!({"enableProxyTakeover":true}),
        )
    } else {
        (
            "/api/fast-mode/setup-ultrafast",
            json!({"enableCodexMenu":true}),
        )
    };
    let result = match call(core, "POST", route, params.clone()).await {
        Err(e) if !astra && e.status == 404 && e.message.contains("没有可复用的有效密钥") =>
        {
            params["autoCreatePhuketKey"] = json!(true);
            call(core, "POST", route, params).await?
        }
        other => other?,
    };
    progress.mutated(FAST);
    progress.topics(&["keys"]);
    if !astra && core.db.current("codex")?.is_none() {
        activate(core, progress, s(&result["provider"], "id")).await?;
        takeover(core, progress, "codex", true).await?;
    }
    Ok(result)
}

fn check_windows(cfg: &Value) -> Result<()> {
    if let (Some(window), Some(compact)) = (
        cfg["codexContextWindow"].as_i64(),
        cfg["codexAutoCompactTokenLimit"].as_i64(),
    ) && compact >= window
    {
        return Err(Error::bad("自动压缩阈值必须小于上下文窗口。"));
    }
    Ok(())
}

async fn codex(core: &Core, args: &Value, progress: &mut Progress) -> Output {
    let mut notes = vec![];
    let fields = [
        "speedMode",
        "catalogSpeedVariants",
        "routeAstraToOnlyAstra",
        "respectClientServiceTier",
        "codexContextWindow",
        "codexAutoCompactTokenLimit",
    ];
    let patch = pick(args, &fields);
    let merge = |mut cfg: Value| {
        for k in fields {
            if let Some(v) = patch.get(k) {
                cfg[k] = v.clone();
            }
        }
        if let Some(mode) = patch["speedMode"].as_str() {
            cfg["enabled"] = json!(mode != "standard");
            cfg["serviceTier"] = json!(match mode {
                "fast" => "priority",
                "ultrafast" => "ultrafast",
                _ => "default",
            });
        }
        cfg
    };
    check_windows(&merge(core.db.get("fastMode")?))?;
    if let Some(cur) = core.db.current("codex")?
        && cur["codexFastConfig"].is_object()
    {
        check_windows(&merge(cur["codexFastConfig"].clone()))?;
    }
    for (key, astra, label) in [
        ("setupOnlyAstra", true, "仅 Astra"),
        ("setupUltraFast", false, "UltraFast"),
    ] {
        if args[key] == true {
            let result = dedicated(core, progress, astra).await?;
            if astra && crate::astra::vip(&result["provider"]) {
                notes.push("已绑定 VIP Only Astra".into());
            } else {
                notes.push(format!("已绑定 {label}"));
            }
        }
    }
    let cfg = merge(core.db.get("fastMode")?);
    let current = core.db.current("codex")?;
    let apply =
        args["applyToCodex"] != false && current.is_some() && !crate::configs::is_official(core);
    let result = write(
        core,
        progress,
        "PUT",
        "/api/fast-mode",
        json!({"config":cfg,"applyToCodex":apply}),
        FAST,
    )
    .await?;
    // 已单独设置速度的供应商仍使用自己的配置；只同步本轮明确要求更改的字段。
    if let Some(cur) = core.db.current("codex")?
        && cur["codexFastConfig"].is_object()
    {
        let next = merge(cur["codexFastConfig"].clone());
        if next != cur["codexFastConfig"] {
            write(
                core,
                progress,
                "PUT",
                &format!("/api/providers/{}", component(s(&cur, "id"))?),
                json!({"codexFastConfig":next}),
                FAST,
            )
            .await?;
        }
    }
    if let Some(mode) = args["speedMode"].as_str() {
        notes.push(format!("速度模式={mode}"));
    }
    for (field, label) in [
        ("codexContextWindow", "上下文"),
        ("codexAutoCompactTokenLimit", "自动压缩"),
    ] {
        if let Some(v) = args.get(field) {
            notes.push(format!(
                "{label}={}",
                v.as_i64()
                    .map(|n| format!("{}K", (n + 500) / 1000))
                    .unwrap_or_else(|| "默认".into())
            ));
        }
    }
    let note = if notes.is_empty() {
        "已更新 Codex 全局速度与上下文设置".to_owned()
    } else {
        format!("已更新 Codex 设置（{}）", notes.join("，"))
    };
    Ok((
        json!({"fastMode":result["config"],"appliedToCodex":apply,"system":applied(&result["system"])}),
        note,
    ))
}

pub(super) async fn restart(core: &Core, progress: &mut Progress) -> Result<Value> {
    write(core, progress, "POST", "/api/proxy/stop", json!({}), PROXY).await?;
    write(core, progress, "POST", "/api/proxy/start", json!({}), PROXY).await
}

async fn proxy(core: &Core, args: &Value, progress: &mut Progress) -> Output {
    let mut notes = vec![];
    let mut settings = core.db.get("proxySettings")?;
    let mut diff = false;
    for k in [
        "failoverEnabled",
        "autoRetryCount",
        "requestTimeoutMs",
        "openaiWebSocket",
        "mediaBridgeEnabled",
        "videoBridgeMode",
    ] {
        if let Some(v) = args.get(k)
            && settings[k] != *v
        {
            settings[k] = v.clone();
            diff = true;
        }
    }
    if diff {
        write(
            core,
            progress,
            "PUT",
            "/api/proxy/settings",
            settings,
            PROXY,
        )
        .await?;
        notes.push("已更新代理参数".to_string());
    }
    match s(args, "lifecycle") {
        "restart" => {
            restart(core, progress).await?;
            notes.push("已重启本地代理".into());
        }
        "start" | "stop" => {
            let start = args["lifecycle"] == "start";
            let path = if start {
                "/api/proxy/start"
            } else {
                "/api/proxy/stop"
            };
            write(core, progress, "POST", path, json!({}), PROXY).await?;
            notes.push(
                if start {
                    "已启动本地代理"
                } else {
                    "已停止本地代理"
                }
                .into(),
            );
        }
        _ => {}
    }
    for (k, val) in args["takeover"].as_object().into_iter().flatten() {
        takeover(core, progress, k, val == true).await?;
        notes.push(format!(
            "{} {k} 接管",
            if val == true { "开启" } else { "关闭" }
        ));
    }
    let status = inspect::proxy_view(&core.proxy_status()?);
    let note = if notes.is_empty() {
        "代理设置无变化".to_owned()
    } else {
        notes.join("，")
    };
    Ok((json!({"status":status}), note))
}

// 让助手的审批卡也显示同名模型实际去向，不把模型或代理提供的任意 ID 当成已批准的计划。
pub(super) fn review_routes(core: &Core, source: &str) -> Result<(Option<Value>, String)> {
    let rows = core.db.snapshot()?;
    let plan = crate::api::fill_plan(&rows, list(&core.db.get("modelRoutes")?), source)?;
    let mut conflicts = 0;
    let mut summary = Vec::new();
    let mut choices = Vec::new();
    for item in &plan.items {
        let target = &rows[item.targets[0]];
        choices.push(&target["id"]);
        if item.targets.len() > 1 {
            conflicts += 1;
            if conflicts <= 10 {
                let name = s(target, "name")
                    .chars()
                    .filter(|c| !c.is_control())
                    .take(36)
                    .collect::<String>();
                let model = item.model.chars().take(52).collect::<String>();
                summary.push(format!(
                    "{} / {model} → {name}（{} 条候选）",
                    item.client,
                    item.targets.len()
                ));
            }
        }
    }
    if conflicts == 0 {
        return Ok((
            Some(json!({"sourceClient":source,"version":plan.version,"choices":choices})),
            String::new(),
        ));
    }
    let remaining = if conflicts > summary.len() {
        format!("，仅列出前 {} 条", summary.len())
    } else {
        String::new()
    };
    let note = format!(
        "共 {conflicts} 个同名模型{remaining}。优先使用目标客户端当前线路，其次按其他当前线路和优先级选择。可取消并在「跨协议路由」逐项选择。\n{}",
        summary.join("\n")
    );
    Ok((
        Some(json!({"sourceClient":source,"version":plan.version,"choices":choices})),
        note,
    ))
}

pub(super) async fn routes(
    core: &Core,
    args: &Value,
    progress: &mut Progress,
    review: Option<&Value>,
) -> Output {
    let mut notes = vec![];
    let mut added = 0;
    if let Some(source) = args.get("autoPopulate") {
        let (path, params) = match review {
            Some(v) => ("/api/desktop/routes/apply", v.clone()),
            None => (
                "/api/routes/auto-populate",
                json!({"sourceClient":source,"syncCodexCatalog":false}),
            ),
        };
        let result = write(core, progress, "POST", path, params, ROUTES).await?;
        added = result["addedCount"].as_u64().unwrap_or_default();
        notes.push(format!("自动补充 {added} 条跨协议路由"));
    }
    if let Some(rule) = args.get("upsertRule") {
        let provider = core.db.provider(component(s(rule, "targetProviderId"))?)?;
        if provider["protocol"] == "gemini-native" && rule["sourceClient"] != "deepseek-harness" {
            return Err(Error::bad("Gemini 原生供应商不支持跨协议翻译。"));
        }
        let mut rows = list(&core.db.get("modelRoutes")?).to_vec();
        let mut next = rule.clone();
        next["enabled"] = json!(rule["enabled"] != false);
        if let Some(existing) = rows.iter_mut().find(|row| {
            row["sourceClient"] == next["sourceClient"] && row["sourceModel"] == next["sourceModel"]
        }) {
            next["id"] = existing["id"].clone();
            *existing = next;
        } else {
            rows.push(next);
        }
        write(
            core,
            progress,
            "PUT",
            "/api/routes",
            json!({"rules":rows}),
            ROUTES,
        )
        .await?;
        notes.push(format!(
            "已保存路由 {}:{} → {}/{}",
            s(rule, "sourceClient"),
            s(rule, "sourceModel"),
            s(&provider, "name"),
            s(rule, "targetModel")
        ));
    }
    let mut synced = false;
    if args["syncCodexCatalog"] == true && core.db.current("codex")?.is_some() {
        if core.db.get("proxyTakeover")?["codex"] != true {
            takeover(core, progress, "codex", true).await?;
            notes.push("已开启 Codex 代理接管".into());
        }
        write(
            core,
            progress,
            "POST",
            "/api/routes/sync-codex-catalog",
            json!({}),
            ROUTES,
        )
        .await?;
        synced = true;
        notes.push("已同步跨协议模型到 Codex 目录".into());
    }
    let total = list(&core.db.get("modelRoutes")?).len();
    if notes.is_empty() {
        notes.push(format!("当前共有 {total} 条跨协议路由"));
    }
    Ok((
        json!({"totalRules":total,"addedCount":added,"catalogSynced":synced}),
        notes.join("，"),
    ))
}

pub(super) async fn disable(
    core: &Core,
    app: Option<&str>,
    progress: &mut Progress,
) -> Result<Vec<String>> {
    let targets = if let Some(app) = app {
        vec![canonical(app).to_owned()]
    } else {
        inspect::takeovers(&core.proxy_status()?)
    };
    for app in &targets {
        takeover(core, progress, app, false).await?;
    }
    Ok(targets)
}

pub(super) async fn restore(
    core: &Core,
    backup_id: Option<&str>,
    app: Option<&str>,
    review: Option<&str>,
    progress: &mut Progress,
) -> Result<Option<(Value, usize)>> {
    let backups = core.db.backups(backup_id)?;
    let Some(chosen) = backups
        .into_iter()
        .find(|b| app.is_none_or(|a| canonical(s(b, "appType")) == canonical(a)))
    else {
        return Ok(None);
    };
    let id = component(s(&chosen, "id"))?;
    let (path, body) = match review {
        Some(stamp) => (
            "/api/desktop/backups/restore".to_owned(),
            json!({"backupId":id,"review":stamp}),
        ),
        None => (format!("/api/backups/{id}/restore"), json!({})),
    };
    let result = write(
        core,
        progress,
        "POST",
        &path,
        body,
        &["backups", "overview", "providers", "fast", "proxy"],
    )
    .await?;
    Ok(Some((
        pick(&chosen, &["id", "appType", "reason"]),
        list(&result["changedPaths"]).len(),
    )))
}

async fn failover(core: &Core, args: &Value, progress: &mut Progress) -> Output {
    let mut rows = core.db.providers(Some(s(args, "appType")))?;
    if rows.is_empty() {
        return Err(Error::conflict("此客户端尚未配置任何供应商。"));
    }
    rows.sort_by_key(|p| {
        (
            args["preferDifferentFromCurrent"] != false && p["isCurrent"] == true,
            p["inFailoverQueue"] != true,
            p["priority"].as_i64().unwrap_or(100),
        )
    });
    let mut tested = vec![];
    for item in rows.into_iter().take(6) {
        let result = inspect::test(core, &item).await;
        let ok = result["ok"] == true;
        let latency = result["latencyMs"].clone();
        tested.push(result);
        if ok {
            let current = core.db.provider(s(&item, "id"))?;
            if ["apiKey", "baseUrl", "protocol"]
                .iter()
                .any(|&k| item[k] != current[k])
            {
                return Err(Error::conflict("检测期间供应商已变化，请重新检测。"));
            }
            let res = activate(core, progress, s(&item, "id")).await?;
            return Ok((
                json!({"switchedTo":{"id":item["id"],"name":item["name"],"latencyMs":latency},"tested":tested,"system":applied(&res["system"])}),
                format!(
                    "已切换到模型列表可达的供应商「{}」（{latency} 毫秒）",
                    s(&item, "name")
                ),
            ));
        }
    }
    Ok((
        json!({"switchedTo":null,"tested":tested}),
        format!("已测试 {} 个供应商，目前均不可达", tested.len()),
    ))
}

pub(super) async fn execute(
    core: &Core,
    name: &str,
    args: &Value,
    review: Option<&Value>,
    progress: &mut Progress,
) -> Output {
    let spec = catalog::tool(name).ok_or_else(|| Error::bad("未知的工作台工具。"))?;
    spec.validate(args)?;
    if spec.read_only {
        return inspect::read(core, name, args, progress).await;
    }
    match name {
        "configure_client_provider" => provider(core, args, progress).await,
        "configure_codex_options" => codex(core, args, progress).await,
        "configure_proxy" => proxy(core, args, progress).await,
        "configure_direct_bypass" => {
            let value = write(
                core,
                progress,
                "PUT",
                "/api/network/direct-bypass",
                args.clone(),
                &["directBypass", "overview"],
            )
            .await?;
            let note = if value["config"]["enabled"] == true {
                if value["config"]["mode"] == "physical-nic" {
                    "已开启物理网卡直连"
                } else {
                    "已开启跳过代理直连"
                }
            } else {
                "已关闭网络直连"
            };
            Ok((inspect::direct_view(&value), note.to_owned()))
        }
        "configure_cross_protocol_routes" => routes(core, args, progress, review).await,
        "configure_codex_image_gen" => {
            let mut input = pick(args, &["defaultModel"]);
            input["codexNative"] = json!(args["codexNative"] != false);
            input["targets"] = json!(list(&args["targets"]));
            let res = write(
                core,
                progress,
                "POST",
                "/api/image-prompt/apply",
                input,
                &["imagePrompt", "proxy", "overview"],
            )
            .await?;
            let model = &res["status"]["config"]["defaultModel"];
            let ready = res["status"]["codexNative"]["ready"] == true;
            Ok((
                json!({"codexNativeReady":ready,"defaultModel":model,"changedCount":list(&res["system"]["changedPaths"]).len()}),
                format!(
                    "已配置生图接入（默认模型 {}{}）",
                    model.as_str().unwrap_or("未指定"),
                    if ready {
                        "，Codex 原生生图就绪"
                    } else {
                        ""
                    }
                ),
            ))
        }
        "refresh_provider_models" => {
            let res = call(core, "POST", "/api/providers/refresh-models", args.clone()).await?;
            let updated = res["updatedCount"].as_u64().unwrap_or_default();
            if updated > 0 {
                progress.mutated(PROVIDERS);
            } else {
                progress.topics(PROVIDERS);
            }
            Ok((
                pick(&res, &["updatedCount", "addedModels", "errors"]),
                format!(
                    "更新 {updated} 个供应商，新增 {} 个模型",
                    list(&res["addedModels"]).len()
                ),
            ))
        }
        "repair_proxy_or_takeover" => {
            if args["strategy"] == "restart_proxy" {
                let status = restart(core, progress).await?;
                if status["running"] != true {
                    return Err(Error::conflict("本地代理未能恢复运行。"));
                }
                Ok((
                    json!({"strategy":"restart_proxy","status":inspect::proxy_view(&status)}),
                    "已重启本地代理".into(),
                ))
            } else {
                let disabled = disable(core, args["appType"].as_str(), progress).await?;
                let note = if disabled.is_empty() {
                    "当前没有开启中的代理接管".to_owned()
                } else {
                    format!("已解除 {} 的代理接管", disabled.join("、"))
                };
                Ok((
                    json!({"strategy":"disable_takeover","disabled":disabled,"status":inspect::proxy_view(&core.proxy_status()?)}),
                    note,
                ))
            }
        }
        "failover_to_healthy_provider" => failover(core, args, progress).await,
        "restore_config_backup" => {
            let (backup, count) = restore(
                core,
                args["backupId"].as_str(),
                args["latestForApp"].as_str(),
                review.map(|v| v.as_str().unwrap_or_default()),
                progress,
            )
            .await?
            .ok_or_else(|| Error::conflict("没有找到可恢复的配置备份。"))?;
            Ok((
                json!({"backupId":backup["id"],"changedCount":count}),
                format!("已恢复配置备份（写入 {count} 个文件）"),
            ))
        }
        _ => Err(Error::bad("未知的配置操作。")),
    }
}
