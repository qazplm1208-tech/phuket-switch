use super::privacy::Secrets;
use super::*;
use crate::{cloud, mask};
use regex::Regex;
use std::sync::LazyLock;
use url::Url;

const DEEPSEEK_GROUP: i64 = 127;
const DEEPSEEK_NAME: &str = "Deepseek-1017";
const DEEPSEEK_MODEL: &str = "deepseek-v4.1-flash";
const RESPONSES: &str = "openai-responses";

pub(super) struct Target {
    pub view: Value,
    pub key: String,
    pub auto: bool,
    pub models: Vec<String>,
}

pub(super) fn url(raw: &str) -> Result<Url> {
    let fail = || Error::bad("请填写不含账号、查询参数和片段的 HTTP 或 HTTPS 服务地址。");
    let parsed = Url::parse(raw).map_err(|_| fail())?;
    if raw.len() > 4096
        || raw.contains('\\')
        || raw.chars().any(|c| c.is_control() || c.is_whitespace())
        || !matches!(parsed.scheme(), "http" | "https")
        || !parsed.has_host()
        || !parsed.username().is_empty()
        || parsed.password().is_some()
        || parsed.query().is_some()
        || parsed.fragment().is_some()
        || parsed.port() == Some(0)
    {
        return Err(fail());
    }
    Ok(parsed)
}

fn same_origin(a: &str, b: &str) -> bool {
    matches!((url(a),url(b)),(Ok(x),Ok(y)) if x.origin()==y.origin())
}

fn infer<'a>(protocol: &str, wire: &'a str, hint: &str) -> &'a str {
    static COMPLETIONS: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new("(?i)deepseek|kimi|glm|zhipu|moonshot|qwen|minimax|grok").unwrap()
    });
    if matches!(
        wire,
        "openai-completions" | "openai-responses" | "anthropic-messages" | "gemini-native"
    ) {
        return wire;
    }
    match protocol {
        "anthropic-messages" => "anthropic-messages",
        "gemini-native" => "gemini-native",
        _ if COMPLETIONS.is_match(hint) => "openai-completions",
        _ => RESPONSES,
    }
}

fn deepseek_provider(providers: &[Value]) -> Option<&Value> {
    providers
        .iter()
        .filter(|p| {
            !s(p, "apiKey").trim().is_empty()
                && (p["phuketGroupId"] == DEEPSEEK_GROUP
                    || ["phuketPlatform", "phuketGroupName", "name", "model"]
                        .iter()
                        .any(|k| s(p, k).to_ascii_lowercase().contains("deepseek")))
        })
        .max_by_key(|p| {
            (
                8 * u8::from(p["phuketGroupId"] == DEEPSEEK_GROUP)
                    + 4 * u8::from(p["isCurrent"] == true)
                    + 2 * u8::from(p["lastTestOk"] != false)
                    + u8::from(p["appType"] == "deepseek-harness"),
                s(p, "updatedAt"),
            )
        })
}

fn provider_models(p: &Value) -> Vec<String> {
    let mut models = vec![];
    for name in std::iter::once(&p["model"])
        .chain(list(&p["availableModels"]))
        .filter_map(Value::as_str)
    {
        if !name.trim().is_empty() {
            models.push(name.trim().to_owned());
        }
    }
    ordered(models)
}

fn ordered(models: Vec<String>) -> Vec<String> {
    crate::configs::sorted_models(models.iter().map(String::as_str))
        .into_iter()
        .map(str::to_owned)
        .collect()
}

pub(super) fn resolve(core: &Core) -> Result<Target> {
    let cfg = core.db.get("aiAssistant")?;
    let signed_in = !s(&core.db.get("phuketSession")?, "token").is_empty();
    let providers = core.db.snapshot()?;
    let source = s(&cfg, "source");
    let default = format!("{}/v1", core.base_url.trim_end_matches('/'));
    let local = match source {
        "provider" => providers.iter().find(|p| p["id"] == cfg["providerId"]),
        "custom" => None,
        "phuket-group" => providers.iter().find(|p| {
            p["phuketGroupId"] == cfg["groupId"]
                && !s(p, "apiKey").is_empty()
                && same_origin(s(p, "baseUrl"), &core.base_url)
        }),
        _ => deepseek_provider(&providers),
    };
    let p = local.unwrap_or(&Value::Null);
    let mut models = provider_models(p);
    let cfg_model = s(&cfg, "model").trim();
    let auto_ds = source == "auto-deepseek";
    let chosen = if auto_ds
        && local.is_some()
        && !models.is_empty()
        && !models.iter().any(|name| name == cfg_model)
        && !cfg_model.to_ascii_lowercase().contains("deepseek")
    {
        ""
    } else {
        cfg_model
    };
    let use_provider = local.is_some() && (source == "provider" || auto_ds);
    let protocol = if use_provider {
        s(p, "protocol")
    } else {
        first(&[s(&cfg, "protocol"), s(p, "protocol"), RESPONSES])
    };
    let suggested = cloud::recommended(&models, protocol);
    let model = if source == "custom" {
        cfg_model
    } else {
        first(&[
            chosen,
            s(p, "model"),
            suggested.as_deref().unwrap_or_default(),
            DEEPSEEK_MODEL,
        ])
    };
    let base = if use_provider {
        s(p, "baseUrl")
    } else {
        first(&[s(&cfg, "baseUrl"), &default])
    };
    let key = if use_provider || source == "provider" {
        s(p, "apiKey").trim()
    } else {
        first(&[
            s(&cfg, "apiKey"),
            if same_origin(base, s(p, "baseUrl")) {
                s(p, "apiKey")
            } else {
                ""
            },
        ])
    };
    let mut group_id = if source == "provider" || use_provider {
        p["phuketGroupId"].clone()
    } else {
        cfg["groupId"].clone()
    };
    let mut group_name = if source == "provider" || use_provider {
        p["phuketGroupName"].clone()
    } else {
        cfg["groupName"].clone()
    };
    if auto_ds {
        if group_id.is_null() {
            group_id = json!(DEEPSEEK_GROUP);
        }
        if group_name.is_null() || group_name == "" {
            group_name = json!(DEEPSEEK_NAME);
        }
    } else if source == "custom" {
        group_id = Value::Null;
        group_name = Value::Null;
    }
    if source == "phuket-group" && (group_name.is_null() || group_name == "") {
        group_name = json!(first(&[
            s(p, "phuketGroupName"),
            &format!("分组 #{group_id}")
        ]));
    }
    let group = group_name.as_str().unwrap_or_default();
    let label = match source {
        "provider" if local.is_none() => "已删除的本地供应商".to_owned(),
        "provider" => format!("{}（本地供应商）", s(p, "name")),
        "custom" => "自定义接口".to_owned(),
        "phuket-group" => format!("{group}（PhuketAI 分组）"),
        _ => format!(
            "{}（默认 DeepSeek）",
            first(&[s(p, "phuketGroupName"), s(p, "name"), group, DEEPSEEK_NAME])
        ),
    };
    let hint = if source == "custom" {
        format!("{base} {model}")
    } else {
        format!(
            "{} {} {} {model}",
            s(p, "phuketPlatform"),
            group,
            s(p, "name")
        )
    };
    let wire = infer(protocol, s(&cfg, "wireApi"), &hint);
    let missing = source == "provider" && local.is_none();
    let ready = !missing && !model.is_empty() && !key.is_empty() && url(base).is_ok();
    let can_bind =
        key.is_empty() && signed_in && matches!(source, "auto-deepseek" | "phuket-group");
    let warning = if ready {
        Value::Null
    } else if missing {
        json!("所选本地供应商已不存在，请重新选择模型来源。")
    } else if source == "custom" {
        json!("请补全自定义接口地址、模型名和 API 密钥。")
    } else if url(base).is_err() {
        json!("模型接口地址无效，请重新选择。")
    } else if source == "provider" {
        json!("所选供应商缺少 API 密钥。")
    } else if can_bind {
        json!(format!("尚未绑定「{group}」密钥，发消息时可确认绑定。"))
    } else {
        json!(format!(
            "尚未绑定「{group}」密钥，请先登录 PhuketAI 或手动填写密钥。"
        ))
    };
    if !missing && !model.is_empty() {
        models.push(model.to_owned());
    }
    if auto_ds {
        models.push(DEEPSEEK_MODEL.to_owned());
    }
    let view = json!({"ready":ready,"sourceLabel":label,
        "providerId":if missing {&cfg["providerId"]}else{&p["id"]},"providerName":p["name"],
        "groupId":group_id,"groupName":group_name,"protocol":protocol,"wireApi":wire,"baseUrl":base,
        "model":model,"maskedKey":mask(key),"canAutoBindPhuketKey":can_bind,"warning":warning});
    Ok(Target {
        view,
        key: key.to_owned(),
        auto: matches!(s(&cfg, "wireApi"), "" | "auto"),
        models: ordered(models),
    })
}

pub(super) fn status(core: &Core) -> Result<Value> {
    let stored = core.db.get("aiAssistant")?;
    let mut cfg = pick(
        &stored,
        &[
            "source",
            "providerId",
            "groupId",
            "groupName",
            "protocol",
            "wireApi",
            "baseUrl",
            "model",
            "keyId",
            "keyName",
            "updatedAt",
        ],
    );
    let key = s(&stored, "apiKey");
    cfg["hasKey"] = json!(!key.is_empty());
    let target = resolve(core)?;
    let mut status = Secrets::collect(core)?
        .clean(json!({"config":cfg,"resolved":target.view,"availableModels":target.models}));
    status["config"]["maskedKey"] = json!(mask(key));
    status["resolved"]["maskedKey"] = json!(mask(&target.key));
    Ok(status)
}

fn validate(p: &Value) -> Result<()> {
    only(
        p,
        &[
            "source",
            "providerId",
            "groupId",
            "protocol",
            "wireApi",
            "baseUrl",
            "model",
            "apiKey",
            "phuketKeyId",
            "autoCreatePhuketKey",
        ],
    )?;
    let valid_id = |v: &Value| {
        v.as_i64()
            .is_some_and(|n| (1..=9_007_199_254_740_991).contains(&n))
    };
    if p.get("providerId")
        .is_some_and(|v| !v.is_null() && !valid_text(v, 512))
        || p.get("groupId")
            .is_some_and(|v| !v.is_null() && !valid_id(v))
        || p.get("protocol").is_some_and(|_| {
            !matches!(
                s(p, "protocol"),
                "openai-responses" | "anthropic-messages" | "gemini-native"
            )
        })
        || p.get("wireApi").is_some_and(|_| {
            !matches!(
                s(p, "wireApi"),
                "auto"
                    | "openai-responses"
                    | "openai-completions"
                    | "anthropic-messages"
                    | "gemini-native"
            )
        })
        || p.get("model").is_some_and(|v| !valid_text(v, 256))
        || p.get("phuketKeyId").is_some_and(|v| !valid_id(v))
        || p.get("autoCreatePhuketKey")
            .is_some_and(|v| !v.is_boolean())
    {
        return Err(Error::bad("助手模型、协议或分组参数无效。"));
    }
    if p.get("baseUrl").is_some() {
        url(s(p, "baseUrl"))?;
    }
    if p.get("apiKey").is_some() {
        let key = s(p, "apiKey");
        if key.is_empty()
            || key.len() > 16384
            || !key.bytes().all(|c| c.is_ascii_graphic())
            || key.contains("...")
            || key.contains("**")
        {
            return Err(Error::bad("请填写有效且未经遮盖的 API 密钥。"));
        }
    }
    if usize::from(p.get("apiKey").is_some())
        + usize::from(p.get("phuketKeyId").is_some())
        + usize::from(p["autoCreatePhuketKey"] == true)
        > 1
    {
        return Err(Error::bad("请只指定一个密钥来源。"));
    }
    match s(p, "source") {
        "provider" if !p["providerId"].is_string() => {
            Err(Error::bad("请选择一个已保存的本地供应商。"))
        }
        "phuket-group" if !valid_id(&p["groupId"]) => Err(Error::bad("请选择一个 PhuketAI 分组。")),
        "custom" if !p["baseUrl"].is_string() => Err(Error::bad("自定义模式需要填写端点地址。")),
        "provider" | "phuket-group" | "custom" | "auto-deepseek" => Ok(()),
        _ => Err(Error::bad("无法识别助手模型来源。")),
    }
}

pub(super) async fn catalog(core: &Core) -> Result<(bool, Vec<Value>)> {
    let result = call(core, "GET", "/api/phuket/groups", json!({})).await;
    let panel = core.db.get("phuketSession")?["backend"] == "newapi";
    match result {
        Ok(mut data) => {
            let panel = panel || data["backend"] == "newapi";
            if let Value::Array(groups) = data["groups"].take()
                && (panel || !groups.is_empty())
            {
                let live = panel || groups.iter().any(|g| g["status"] != "unknown");
                return Ok((live, groups));
            }
            if panel {
                return Err(Error::upstream("新站未返回有效的账号分组目录。"));
            }
        }
        Err(err) if panel => return Err(err),
        Err(_) => {}
    }
    // 断网时只展示本地已知分组，不据此推断账号权限。
    let mut groups = vec![
        json!({"id":DEEPSEEK_GROUP,"name":DEEPSEEK_NAME,"protocol":RESPONSES,
        "platform":"deepseek","status":"unknown","adapterCategory":"domestic",
        "supportedAppTypes":["deepseek-harness","codex","gpt-native"],"models":[]}),
    ];
    for p in core
        .db
        .snapshot()?
        .iter()
        .filter(|p| p["phuketGroupId"].is_i64())
    {
        if !groups.iter().any(|g| g["id"] == p["phuketGroupId"])
            && !matches!(p["phuketGroupId"].as_i64(), Some(32 | 129))
        {
            groups.push(json!({"id":p["phuketGroupId"],"name":first(&[s(p,"phuketGroupName"),s(p,"name")]),
                "platform":p["phuketPlatform"],"status":"unknown","protocol":p["protocol"],"supportedAppTypes":[p["appType"]],
                "models":provider_models(p).into_iter().map(|m|json!({"name":m})).collect::<Vec<_>>() }));
        }
    }
    Ok((false, groups))
}

pub(super) async fn group(core: &Core, gid: i64) -> Result<Value> {
    let (_, groups) = catalog(core).await?;
    groups
        .into_iter()
        .find(|g| {
            g["id"] == gid
                && g["protocol"].is_string()
                && !matches!(gid, 32 | 129)
                && g["operating_access"]["allowed"] != false
        })
        .ok_or_else(|| Error::bad("未找到可用于对话的 PhuketAI 分组。"))
}

pub(super) fn endpoint(core: &Core, protocol: &str, group: &Value) -> String {
    let base = core.base_url.trim_end_matches('/');
    match protocol {
        "openai-responses" => format!("{base}/v1"),
        "gemini-native" if group["adapterCategory"] == "antigravity" => {
            format!("{base}/antigravity")
        }
        _ => base.to_owned(),
    }
}

pub(super) async fn acquire(
    core: &Core,
    gid: i64,
    p: &Value,
    create_if_absent: bool,
) -> Result<Value> {
    let mut request = pick(p, &["apiKey", "phuketKeyId", "autoCreatePhuketKey"]);
    if cloud::newapi::catalog::is_group_id(gid) && !s(p, "model").is_empty() {
        request["model"] = p["model"].clone();
    }
    let explicit = request.get("apiKey").is_some()
        || request.get("phuketKeyId").is_some()
        || request["autoCreatePhuketKey"] == true;
    if !explicit {
        let providers = core.db.snapshot()?;
        if let Some(provider) = providers.iter().find(|v| {
            v["phuketGroupId"] == gid
                && !s(v, "apiKey").is_empty()
                && same_origin(&core.base_url, s(v, "baseUrl"))
        }) {
            return Ok(
                json!({"key":provider["apiKey"],"item":{"group_id":gid,"name":format!("复用本地供应商「{}」",s(provider,"name"))}}),
            );
        }
    }
    request["name"] = json!(format!("phuket-switch-assistant-{gid}"));
    let got = match cloud::group_key(core, gid, &request).await {
        Err(e) if e.status == 404 && !explicit && create_if_absent => {
            request["autoCreatePhuketKey"] = json!(true);
            cloud::group_key(core, gid, &request).await?
        }
        result => result?,
    };
    if s(&got, "key").is_empty()
        || got["item"]["group_id"] != gid
        || (!got["item"]["status"].is_null() && got["item"]["status"] != "active")
    {
        return Err(Error::conflict("分组密钥不可用或与目标分组不匹配。"));
    }
    Ok(got)
}

fn bind(cfg: &mut Value, got: &Value) {
    cfg["apiKey"] = got["key"].clone();
    cfg["keyId"] = got["item"]["id"].clone();
    cfg["keyName"] = json!(first(&[s(&got["item"], "name"), "手动填写"]));
}

fn save(core: &Core, mut next: Value) -> Result<()> {
    next["updatedAt"] = json!(now());
    next["maskedKey"] = json!(mask(s(&next, "apiKey")));
    next["hasKey"] = json!(!s(&next, "apiKey").is_empty());
    core.db.set("aiAssistant", &next)
}

pub(super) async fn bind_after_approval(core: &Core, gid: i64) -> Result<()> {
    let expected = core.db.get("aiAssistant")?;
    let group = group(core, gid).await?;
    let _writer = core.assistant.0.config_write.lock().await;
    let mut cfg = core.db.get("aiAssistant")?;
    if cfg != expected
        || !matches!(s(&cfg, "source"), "auto-deepseek" | "phuket-group")
        || cfg["groupId"] != gid
        || !s(&cfg, "apiKey").is_empty()
    {
        return Err(Error::conflict("助手配置已经改变，请重新确认。"));
    }
    let got = acquire(core, gid, &json!({}), true).await?;
    cfg["groupId"] = json!(gid);
    cfg["groupName"] = group["name"].clone();
    let protocol = first(&[s(&group, "protocol"), RESPONSES]);
    cfg["protocol"] = json!(protocol);
    cfg["baseUrl"] = json!(endpoint(core, protocol, &group));
    bind(&mut cfg, &got);
    save(core, cfg)
}

pub(super) async fn update(core: &Core, p: &Value) -> Result<Value> {
    validate(p)?;
    // 目录经管理路由获取，不能持写锁递归调用其他模块。
    let gid = p["groupId"].as_i64().unwrap_or(DEEPSEEK_GROUP);
    let selected = if matches!(s(p, "source"), "phuket-group" | "auto-deepseek") {
        Some(group(core, gid).await?)
    } else {
        None
    };
    let _writer = core.assistant.0.config_write.lock().await;
    let old = core.db.get("aiAssistant")?;
    let source = s(p, "source");
    let mut next = json!({"source":source,"providerId":null,"groupId":null,"groupName":"","protocol":RESPONSES,
        "wireApi":first(&[s(p,"wireApi"),"auto"]),"model":"","baseUrl":"","apiKey":"","keyId":null,"keyName":""});
    match source {
        "provider" => {
            let local = core.db.provider(s(p, "providerId").trim())?;
            let models = provider_models(&local);
            let suggested = cloud::recommended(&models, s(&local, "protocol"));
            next["providerId"] = local["id"].clone();
            next["groupId"] = local["phuketGroupId"].clone();
            next["groupName"] = json!(first(&[s(&local, "phuketGroupName"), s(&local, "name")]));
            next["protocol"] = local["protocol"].clone();
            next["baseUrl"] = local["baseUrl"].clone();
            next["model"] = json!(first(&[
                s(p, "model"),
                s(&local, "model"),
                suggested.as_deref().unwrap_or_default(),
                DEEPSEEK_MODEL
            ]));
            next["keyName"] = json!(format!("本地供应商「{}」", s(&local, "name")));
        }
        "custom" => {
            let base = s(p, "baseUrl");
            let key = p["apiKey"]
                .as_str()
                .or_else(|| {
                    (old["source"] == "custom" && same_origin(base, s(&old, "baseUrl")))
                        .then(|| s(&old, "apiKey"))
                })
                .filter(|s| !s.is_empty())
                .ok_or_else(|| Error::bad("自定义接口需要填写 API 密钥；仅在同源修改时可留空。"))?;
            next["baseUrl"] = json!(base);
            next["apiKey"] = json!(key);
            next["groupName"] = json!("自定义接口");
            next["protocol"] = json!(first(&[s(p, "protocol"), s(&old, "protocol"), RESPONSES]));
            next["model"] = json!(first(&[s(p, "model"), s(&old, "model"), DEEPSEEK_MODEL]));
            next["keyName"] = json!("手动填写");
        }
        _ => {
            let group = selected.ok_or_else(|| Error::bad("请选择对话分组。"))?;
            let protocol = s(&group, "protocol");
            let models = cloud::allowed_models(&group);
            let default = if source == "auto-deepseek" {
                models
                    .iter()
                    .find(|name| name.to_ascii_lowercase().contains("deepseek"))
                    .cloned()
            } else {
                cloud::recommended(&models, protocol)
            };
            next["groupId"] = json!(gid);
            next["groupName"] = group["name"].clone();
            next["baseUrl"] = json!(endpoint(core, protocol, &group));
            next["protocol"] = json!(protocol);
            next["model"] = json!(first(&[
                s(p, "model"),
                default.as_deref().unwrap_or_default(),
                DEEPSEEK_MODEL
            ]));
            if matches!(s(&old, "source"), "phuket-group" | "auto-deepseek")
                && old["groupId"] == gid
                && same_origin(s(&old, "baseUrl"), &core.base_url)
            {
                for k in ["apiKey", "keyId", "keyName"] {
                    next[k] = old[k].clone();
                }
            }
            let explicit = p.get("apiKey").is_some()
                || p.get("phuketKeyId").is_some()
                || p["autoCreatePhuketKey"] == true;
            if explicit || (source == "phuket-group" && s(&next, "apiKey").is_empty()) {
                let got = acquire(core, gid, p, false).await?;
                bind(&mut next, &got);
            }
        }
    }
    save(core, next)?;
    status(core)
}
