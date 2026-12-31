use super::{Markers, Paths, Plan, Secrets, array, bools, field, only, target};
use crate::{Core, Error, Result, cloud, configs, mask, now};
use regex::Regex;
use serde_json::{Value, json};
use std::{path::Path, sync::LazyLock};

pub(super) const BLOCK: Markers = Markers {
    start: configs::IMAGE_START,
    end: configs::IMAGE_END,
    label: "生图提示词",
};
const TARGETS: [&str; 2] = ["codex", "claude"];

pub(super) fn port(core: &Core) -> Result<u16> {
    core.db.get("proxySettings")?["port"]
        .as_u64()
        .and_then(|p| u16::try_from(p).ok())
        .filter(|p| *p > 0)
        .ok_or_else(|| Error::conflict("本地代理端口无效。"))
}
fn file<'a>(paths: &'a Paths, app: &str) -> &'a Path {
    if app == "claude" {
        &paths.claude_prompt
    } else {
        &paths.codex_prompt
    }
}

pub(super) fn merge(old: &str, block: &str) -> Result<String> {
    if BLOCK.read(old)?.is_some() {
        return BLOCK.edit(old, Some(block));
    }
    let nl = if old.contains("\r\n") { "\r\n" } else { "\n" };
    let block = block.replace("\r\n", "\n").replace('\n', nl);
    let prefix = if old.is_empty() {
        String::new()
    } else if old.ends_with('\n') {
        format!("{old}{nl}")
    } else {
        format!("{old}{nl}{nl}")
    };
    Ok(format!("{prefix}{block}{nl}"))
}

fn strip(raw: &str) -> Result<String> {
    if BLOCK.read(raw)?.is_none() {
        return Ok(raw.to_owned());
    }
    let nl = if raw.contains("\r\n") { "\r\n" } else { "\n" };
    let start = raw.find(BLOCK.start).unwrap();
    let end = raw.find(BLOCK.end).unwrap() + BLOCK.end.len();
    let prefix = &raw[..start];
    let after = &raw[end..];
    let tail = after.strip_prefix(nl).unwrap_or(after);
    // 只撤销添加区块时生成的一个分隔空行，不裁剪用户的前后文。
    let prefix = if tail.is_empty() && prefix.ends_with(&format!("{nl}{nl}")) {
        prefix.strip_suffix(nl).unwrap()
    } else {
        prefix
    };
    Ok(format!("{prefix}{tail}"))
}

fn valid_slug(s: &str) -> bool {
    static RE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"^[A-Za-z0-9][A-Za-z0-9._:/@-]{0,255}$").unwrap());
    RE.is_match(s)
}

fn validate(request: &Value, add: bool) -> Result<Vec<&str>> {
    if add {
        only(
            request,
            &[
                "groupId",
                "apiKey",
                "phuketKeyId",
                "autoCreatePhuketKey",
                "targets",
                "models",
                "defaultModel",
                "codexNative",
                "cleanupLegacyCodexPrompt",
                "customInstructions",
            ],
        )?;
        bools(
            request,
            &[
                "autoCreatePhuketKey",
                "codexNative",
                "cleanupLegacyCodexPrompt",
            ],
        )?;
        for key in ["groupId", "phuketKeyId"] {
            if request
                .get(key)
                .is_some_and(|v| !matches!(v.as_i64(), Some(1..=9_007_199_254_740_991)))
            {
                return Err(Error::bad("生图分组或密钥编号无效。"));
            }
        }
        if request.get("apiKey").is_some_and(|v| {
            !v.as_str().is_some_and(|s| {
                !s.is_empty()
                    && s.len() <= 16384
                    && s.bytes().all(|b| b.is_ascii_graphic())
                    && !s.contains("**")
                    && !s.contains("...")
            })
        }) {
            return Err(Error::bad("请提供有效的生图密钥，不要填写掩码。"));
        }
        if usize::from(request.get("apiKey").is_some())
            + usize::from(request.get("phuketKeyId").is_some())
            + usize::from(request["autoCreatePhuketKey"] == true)
            > 1
        {
            return Err(Error::bad("不能同时指定多个密钥来源。"));
        }
        if request.get("models").is_some_and(|v| {
            !v.as_array().is_some_and(|a| {
                a.len() <= 128 && a.iter().all(|s| s.as_str().is_some_and(valid_slug))
            })
        }) || request
            .get("defaultModel")
            .is_some_and(|v| !v.as_str().is_some_and(valid_slug))
        {
            return Err(Error::bad("生图模型名称或数量无效。"));
        }
        if request.get("customInstructions").is_some_and(|v| {
            !v.as_str().is_some_and(|s| {
                s.encode_utf16().count() <= 8192
                    && !s.contains('\0')
                    && !s.to_ascii_uppercase().contains("PHUKET_SWITCH_")
            })
        }) {
            return Err(Error::bad("补充要求过长或包含受管标记。"));
        }
    } else {
        only(request, &["targets", "removeCodexNative"])?;
        bools(request, &["removeCodexNative"])?;
    }
    let mut targets = Vec::new();
    if let Some(list) = request.get("targets") {
        for v in list
            .as_array()
            .filter(|a| a.len() <= 2)
            .ok_or_else(|| Error::bad("提示词目标无效。"))?
        {
            let t = target(v.as_str().unwrap_or_default())?;
            if !targets.contains(&t) {
                targets.push(t);
            }
        }
    }
    if targets.is_empty()
        && request[if add {
            "codexNative"
        } else {
            "removeCodexNative"
        }] != true
    {
        return Err(Error::bad(if add {
            "请至少启用 Codex 原生生图或选择一个系统提示词目标。"
        } else {
            "请选择要移除的生图适配。"
        }));
    }
    Ok(targets)
}

pub(super) fn status(core: &Core) -> Result<Value> {
    let cfg = core.db.get("imagePrompt")?;
    let proxy = core.proxy_status()?;
    let paths = Paths::new(core);
    let mut live = json!({});
    let native = cfg["codexNative"] == true;
    let mut active = native;
    for app in TARGETS {
        let path = file(&paths, app);
        let text = configs::managed_text(core, path)?;
        let injected = BLOCK.read(text.as_deref().unwrap_or_default())?.is_some();
        active |= injected;
        live[app] = json!({"path":path,"exists":text.is_some(),"injected":injected});
    }
    let configured = configs::inspect_codex_native_image_config(core);
    let running = proxy["running"] == true;
    let takeover = proxy["takeover"]["codex"] == true;
    let key = field(&cfg, "apiKey");
    let secrets = Secrets::collect(core, "")?;
    let safe_models = array(&cfg["models"])
        .iter()
        .filter_map(Value::as_str)
        .filter(|m| valid_slug(m) && secrets.clean(m) == *m)
        .collect::<Vec<_>>();
    let current = field(&cfg, "defaultModel");
    let default = if valid_slug(current) && secrets.clean(current) == current {
        current
    } else {
        "gpt-image-2"
    };
    let base = field(&cfg, "baseUrl");
    let mut config = json!({"enabled":active,"codexNative":native,"groupId":cfg["groupId"],"groupName":secrets.clean(field(&cfg,"groupName")),
        "baseUrl":if configs::http_base(base){secrets.clean(base)}else{String::new()},"defaultModel":default,"models":safe_models,"keyId":cfg["keyId"],
        "keyName":secrets.clean(field(&cfg,"keyName")),"maskedKey":mask(key),"targets":cfg["targets"],"updatedAt":cfg["updatedAt"]});
    if !field(&cfg, "customInstructions").is_empty() {
        config["customInstructions"] = json!(secrets.clean(field(&cfg, "customInstructions")));
    }
    let preview = secrets.clean(&configs::render_image_prompt(&config, port(core)?));
    Ok(
        json!({"config":config,"liveTargets":live,"previewMarkdown":preview,
        "codexNative":{"enabled":native,"configuredInCodex":configured,"proxyTakeover":takeover,"proxyRunning":running,
            "hasApiKey":!key.is_empty(),"ready":native && configured && takeover && running && !key.is_empty(),
            "configPath":paths.codex,"proxyBaseUrl":proxy["baseUrl"].as_str().map(|s|format!("{s}/v1"))}}),
    )
}

async fn group(core: &Core, req: &Value) -> Result<Value> {
    let id = req["groupId"].as_i64().unwrap_or(32);
    let panel = core.db.get("phuketSession")?["backend"] == "newapi";
    let listed = match cloud::handle(core, "GET", "/api/phuket/groups", json!({})).await {
        Ok(rows) => rows,
        Err(err) if panel => return Err(err),
        Err(_) => Value::Null,
    };
    let panel = panel || listed["backend"] == "newapi";
    let groups = array(&listed["groups"]);
    let fallback = json!({"id":32,"name":"生图-image","status":"active","adapterCategory":"image_prompt","models":[]});
    let item = groups
        .iter()
        .find(|g| g["id"] == id)
        .or_else(|| {
            if req["groupId"].is_null() {
                groups
                    .iter()
                    .find(|g| g["adapterCategory"] == "image_prompt")
            } else {
                None
            }
        })
        .or_else(|| (!panel && id == 32).then_some(&fallback))
        .filter(|g| {
            g["adapterCategory"] == "image_prompt"
                && g["operating_access"]["allowed"] != false
                && !matches!(field(g, "status"), "inactive" | "disabled" | "suspended")
        })
        .ok_or_else(|| Error::bad("所选分组不是可用的生图分组。"))?;
    Ok(item.clone())
}

fn models(group: &Value, cfg: &Value, req: &Value) -> (Vec<String>, String) {
    let requested = array(&req["models"]);
    let available: Vec<_> = if requested.is_empty() {
        array(&group["models"])
            .iter()
            .filter(|m| m["operating_access"]["allowed"] != false)
            .map(|m| field(m, "name"))
            .filter(|s| valid_slug(s))
            .collect()
    } else {
        requested.iter().filter_map(Value::as_str).collect()
    };
    let mut available: Vec<_> = configs::sorted_models(available)
        .into_iter()
        .map(str::to_owned)
        .collect();
    if available.is_empty() {
        available.extend(
            array(&cfg["models"])
                .iter()
                .filter_map(Value::as_str)
                .filter(|m| valid_slug(m))
                .map(str::to_owned),
        );
    }
    if available.is_empty() {
        available.push("gpt-image-2".into());
    }
    let default = req["defaultModel"]
        .as_str()
        .or_else(|| {
            [field(cfg, "defaultModel"), "gpt-image-2"]
                .into_iter()
                .find(|m| available.iter().any(|s| s == m))
        })
        .unwrap_or(&available[0])
        .to_owned();
    if !available.contains(&default) {
        available.insert(0, default.clone());
    }
    (available, default)
}

async fn acquire(core: &Core, group: &Value, cfg: &Value, req: &Value) -> Result<Value> {
    let id = group["id"]
        .as_i64()
        .filter(|id| *id > 0)
        .ok_or_else(|| Error::bad("生图分组无效。"))?;
    let manual = req["apiKey"].is_string();
    let explicit = req["phuketKeyId"].is_number() || req["autoCreatePhuketKey"] == true;
    let saved = (cfg["groupId"] == id && !field(cfg, "apiKey").is_empty()).then(|| {
        json!({
        "key":cfg["apiKey"],"item":{"group_id":id,"id":cfg["keyId"],"name":cfg["keyName"]}})
    });
    let mut source = json!({"name":"phuket-switch-image"});
    let panel = cloud::newapi::catalog::is_group_id(id);
    if panel {
        source["model"] = req["defaultModel"].clone();
        source["availableModels"] = req["models"].clone();
    }
    for key in ["apiKey", "phuketKeyId", "autoCreatePhuketKey"] {
        if let Some(v) = req.get(key) {
            source[key] = v.clone();
        }
    }
    let logged_in = !field(&core.db.get("phuketSession")?, "token").is_empty();
    if !manual && !logged_in {
        if explicit {
            return Err(Error::bad("使用账号密钥前请先登录 PhuketAI。"));
        }
        return saved.ok_or_else(|| {
            Error::bad("请先登录 PhuketAI 账号以自动获取生图分组密钥，或手动填写生图 API 密钥。")
        });
    }
    if !manual && !explicit && cfg["groupId"] == id && cfg["keyId"].is_number() {
        let mut selected = source.clone();
        selected["phuketKeyId"] = cfg["keyId"].clone();
        match cloud::group_key(core, id, &selected).await {
            Ok(found) => return Ok(found),
            Err(err) if panel => return Err(err),
            Err(_) => {}
        }
    }
    let result = cloud::group_key(core, id, &source).await;
    match result {
        Ok(value) => Ok(value),
        Err(err) if explicit || manual || panel => Err(err),
        Err(err) => {
            // 仅当云端明确表示无可用密钥时才尝试新建，不因超时、权限或网络错误重复发放。
            if err.status == 404 && group["status"] == "active" {
                source["autoCreatePhuketKey"] = json!(true);
                if let Ok(created) = cloud::group_key(core, id, &source).await {
                    return Ok(created);
                }
            }
            saved.ok_or_else(|| {
                Error::bad("无法自动获取生图分组密钥，请检查账户权限，或手动填写生图 API 密钥。")
            })
        }
    }
}

fn finish(
    core: &Core,
    mut saved: Value,
    old: &Value,
    targets: &[&str],
    remove: bool,
    cleanup: bool,
    resync: bool,
) -> Result<Value> {
    let f = Paths::new(core);
    let mut plan = Plan::default();
    let mut flags = json!({});
    let mut active = saved["codexNative"] == true;
    let secrets = Secrets::collect(core, field(&saved, "apiKey"))?;
    let block = secrets.clean(&configs::render_image_prompt(&saved, port(core)?));
    if BLOCK.read(&block)? != Some(block.as_str()) {
        return Err(Error::bad("生成的生图提示词标记无效。"));
    }
    for app in TARGETS {
        let path = file(&f, app);
        let src = plan.read(core, path)?.unwrap_or_default();
        let injected = BLOCK.read(src)?.is_some();
        let selected = targets.contains(&app);
        let next = if !remove && selected {
            Some(merge(src, &block)?)
        } else if injected && (remove && selected || cleanup && app == "codex") {
            Some(strip(src)?)
        } else {
            None
        };
        let flag = if let Some(body) = next {
            let flag = BLOCK.read(&body)?.is_some();
            plan.put(core, path, body)?;
            flag
        } else {
            injected
        };
        flags[app] = json!(flag);
        active |= flag;
    }
    saved["targets"] = flags;
    saved["enabled"] = json!(active);
    let system = configs::commit_image(
        core,
        plan,
        old,
        &saved,
        resync,
        if remove {
            "移除生图适配"
        } else {
            "应用生图适配"
        },
    )?;
    Ok(json!({"status":status(core)?,"proxy":core.proxy_status()?,"system":system}))
}

pub(super) async fn apply(core: &Core, req: &Value) -> Result<Value> {
    let targets = validate(req, true)?;
    let old = core.db.get("imagePrompt")?;
    let native = req["codexNative"]
        .as_bool()
        .unwrap_or(old["codexNative"] == true);
    let provider = core.db.current("codex")?;
    if native && provider.is_none() {
        return Err(Error::conflict(
            "请先在「客户端切换 → Codex」选择并激活一个 Codex 对话供应商，再开启 Codex 原生生图接入。",
        ));
    }
    let owner = crate::cloud::session_owner(&core.db.get("phuketSession")?);
    let group = group(core, req).await?;
    let (models, default) = models(&group, &old, req);
    let credentials = if group["id"]
        .as_i64()
        .is_some_and(cloud::newapi::catalog::is_group_id)
    {
        let allowed = cloud::allowed_models(&group);
        if models.iter().any(|name| !allowed.contains(name)) {
            return Err(Error::bad(
                "所选生图模型不在新站分组的可用列表内，请刷新后选择。",
            ));
        }
        let mut effective = req.clone();
        effective["models"] = json!(models);
        effective["defaultModel"] = json!(default);
        acquire(core, &group, &old, &effective).await?
    } else {
        acquire(core, &group, &old, req).await?
    };
    let key = field(&credentials, "key");
    if key.is_empty() || credentials["item"]["group_id"] != group["id"] {
        return Err(Error::bad("所选密钥不属于当前生图分组。"));
    }
    let secrets = Secrets::collect(core, key)?;
    if models.iter().any(|m| secrets.clean(m) != *m) {
        return Err(Error::bad("模型名称疑似包含凭据，请核对生图模型。"));
    }
    let mut cfg = json!({"enabled":true,"codexNative":native,"groupId":group["id"],"groupName":secrets.clean(field(&group,"name")),
        "baseUrl":format!("{}/v1",core.base_url.trim_end_matches('/')),"defaultModel":default,"models":models,
        "keyId":credentials["item"]["id"],"keyName":if req["apiKey"].is_string(){"手动填写"}else{field(&credentials["item"],"name")},
        "apiKey":key,"maskedKey":mask(key),"updatedAt":now(),"targets":old["targets"]});
    let note = field(req, "customInstructions").trim();
    if !note.is_empty() {
        cfg["customInstructions"] = json!(secrets.clean(note));
    }
    let _guard = core.changes.lock().await;
    if !req["apiKey"].is_string()
        && crate::cloud::session_owner(&core.db.get("phuketSession")?) != owner
    {
        return Err(Error::conflict(
            "获取生图分组期间账号已切换，请刷新后重试。",
        ));
    }
    if native && (core.db.current("codex")? != provider || core.db.get("imagePrompt")? != old) {
        return Err(Error::conflict(
            "供应商或生图配置刚刚发生变化，请刷新后重试。",
        ));
    }
    if native && core.proxy_status()?["running"] != true {
        crate::proxy::start(core).await?;
    }
    let resync = native
        || req["codexNative"] == false
            && provider.is_some()
            && configs::inspect_codex_native_image_config(core);
    let cleanup = native && req["cleanupLegacyCodexPrompt"] != false && !targets.contains(&"codex");
    finish(core, cfg, &old, &targets, false, cleanup, resync)
}

pub(super) fn remove(core: &Core, req: &Value) -> Result<Value> {
    let targets = validate(req, false)?;
    let old = core.db.get("imagePrompt")?;
    let mut cfg = old.clone();
    if req["removeCodexNative"] == true {
        cfg["codexNative"] = json!(false);
    }
    cfg["updatedAt"] = json!(now());
    let resync = req["removeCodexNative"] == true
        && !configs::is_official(core)
        && core.db.current("codex")?.is_some();
    finish(core, cfg, &old, &targets, true, false, resync)
}
