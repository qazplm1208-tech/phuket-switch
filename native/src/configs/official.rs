use super::{
    LOCAL_KEY,
    files::{self, CATALOG, Paths, Plan, Policy},
    str_field, toml,
};
use crate::{Core, Error, Result};
use serde_json::{Value, json};
use url::Url;

const FIELDS: [&str; 6] = [
    "model_provider",
    "model",
    "service_tier",
    "model_catalog_json",
    "model_context_window",
    "model_auto_compact_token_limit",
];

pub(super) fn interactive(auth: &Value) -> bool {
    matches!(
        str_field(auth, "auth_mode"),
        "chatgpt" | "personal_access_token"
    ) || auth["tokens"].is_object()
        || auth["access_token"].is_string()
}

fn endpoint(value: Option<&Value>, host: &str, path: &str) -> bool {
    let Some(value) = value else {
        return true;
    };
    let Some(raw) = value.as_str() else {
        return false;
    };
    super::http_base(raw)
        && Url::parse(raw).is_ok_and(|u| {
            u.scheme() == "https"
                && u.host_str() == Some(host)
                && u.port().is_none()
                && u.path().trim_end_matches('/') == path
        })
}

pub(super) fn check(core: &Core, doc: &Value) -> Result<()> {
    if files::native_home(core)
        && let Some(home) = std::env::var_os("CODEX_HOME").filter(|s| !s.is_empty())
        && std::path::Path::new(&home) != core.home.join(".codex")
    {
        return Err(Error::conflict(
            "检测到独立的 CODEX_HOME。此处只管理默认 Codex 目录，未修改任何登录。",
        ));
    }
    let profile = &doc["profiles"][str_field(doc, "profile")];
    if profile.get("model_provider").is_some_and(|p| p != "openai") {
        return Err(Error::conflict(
            "当前 Codex 配置档指定了独立供应商，请先在 Codex 取消该配置档。",
        ));
    }
    for cfg in [doc, profile] {
        if cfg
            .get("cli_auth_credentials_store")
            .is_some_and(|s| s != "file")
        {
            return Err(Error::conflict(
                "Codex 使用非文件凭据存储，请在 Codex 内管理账号。不会更改系统凭据策略。",
            ));
        }
        if cfg
            .get("forced_login_method")
            .is_some_and(|s| s != "chatgpt")
        {
            return Err(Error::conflict("当前 Codex 登录策略不允许切换到 ChatGPT。"));
        }
        if cfg["features"]["chatgpt_account_switching"] == true {
            return Err(Error::conflict(
                "已启用 Codex 原生多账号存储，请在 Codex 内切换账号，避免覆盖原生会话。",
            ));
        }
        if cfg["model_providers"].get("openai").is_some()
            || !endpoint(cfg.get("openai_base_url"), "api.openai.com", "/v1")
            || !endpoint(cfg.get("chatgpt_base_url"), "chatgpt.com", "/backend-api")
        {
            return Err(Error::conflict(
                "检测到自定义 OpenAI 或 ChatGPT 地址，已暂停官方账号操作，防止向非官方端点发送登录信息。",
            ));
        }
    }
    Ok(())
}

pub(super) fn official(core: &Core, doc: &Value) -> bool {
    doc.get("model_provider")
        .is_none_or(|v| v == "openai" || v == "")
        && check(core, doc).is_ok()
}

/// 账号模块在读取登录、启动登录流程前校验活动配置档和官方接口地址。
pub fn check_official(core: &Core) -> Result<()> {
    let _lock = core.configs.0.lock();
    let path = Paths::new(core).codex;
    let raw = files::text(core, &path)?.unwrap_or_default();
    check(core, &toml::parse(&raw)?)
}

/// 供全局 Fast 和代理设置同步调用，识别已使用官方订阅的路由。
pub fn is_official(core: &Core) -> bool {
    let _lock = core.configs.0.lock();
    let read = || -> Result<bool> {
        let paths = Paths::new(core);
        let doc = toml::parse(&files::text(core, &paths.codex)?.unwrap_or_default())?;
        let auth = files::parse_json(files::text(core, &paths.auth)?.as_deref())?;
        Ok(official(core, &doc) && auth["auth_mode"] == "chatgpt")
    };
    read().unwrap_or(false)
}

// 不把用户的其他登录、MCP、环境变量或任意配置复制进状态库。
pub(super) fn defaults(core: &Core, doc: &Value) -> Option<Value> {
    if !official(core, doc) || doc["model_catalog_json"] == CATALOG {
        return None;
    }
    let mut saved = json!({});
    for key in FIELDS {
        let value = &doc[key];
        saved[key] = if value.is_string() || value.is_number() {
            value.clone()
        } else {
            Value::Null
        };
    }
    Some(saved)
}

fn switch_locked(
    core: &Core,
    expected: Option<(Option<&str>, &str, Option<&str>)>,
) -> Result<Value> {
    let paths = Paths::new(core);
    let mut plan = Plan::default();
    let config = plan.read(core, &paths.codex)?.map(str::to_owned);
    let doc = toml::parse(config.as_deref().unwrap_or_default())?;
    check(core, &doc)?;
    let current = plan.read(core, &paths.auth)?;
    let mut replace_auth = None;
    let target = if let Some((previous, auth, expected_config)) = expected {
        if current != previous || config.as_deref() != expected_config {
            return Err(Error::conflict("Codex 配置刚刚发生变化，请刷新后重试。"));
        }
        if current != Some(auth) {
            replace_auth = Some(auth);
        }
        auth
    } else {
        current.ok_or_else(|| Error::conflict("请先登录 Codex 官方账号。"))?
    };
    let next = files::parse_json(Some(target))?;
    if next["auth_mode"] != "chatgpt"
        || str_field(&next["tokens"], "access_token").trim().is_empty()
    {
        return Err(Error::conflict("目标账号需要重新登录。"));
    }
    for cfg in [&doc, &doc["profiles"][str_field(&doc, "profile")]] {
        if let Some(workspace) = cfg.get("forced_chatgpt_workspace_id")
            && workspace != &next["tokens"]["account_id"]
        {
            return Err(Error::conflict("目标账号不符合 Codex 的工作区限制。"));
        }
    }
    if let Some(auth) = replace_auth {
        let old = files::parse_json(current)?;
        if old["auth_mode"] != "chatgpt" && old.as_object().is_some_and(|v| !v.is_empty()) {
            let key = str_field(&old, "OPENAI_API_KEY");
            let owned = key == LOCAL_KEY
                || (!key.is_empty()
                    && core
                        .db
                        .providers(Some("codex"))?
                        .iter()
                        .any(|p| p["apiKey"] == key));
            if !owned
                || old.get("tokens").is_some()
                || old.get("access_token").is_some()
                || old.get("auth_mode").is_some_and(|v| v != "apikey")
            {
                return Err(Error::conflict(
                    "检测到其他登录方式，请先在 Codex 中处理原登录，避免覆盖现有凭据。",
                ));
            }
        }
        plan.put(core, &paths.auth, auth.to_owned())?;
    }
    let managed = doc["model_catalog_json"] == CATALOG;
    if !official(core, &doc) || managed {
        let mut fields = json!({"model_provider":null,"model":null});
        if managed {
            let saved = core.db.get("codexOfficialDefaults")?;
            for key in FIELDS {
                fields[key] = saved[key].clone();
            }
        }
        let restored = toml::update(config.as_deref().unwrap_or_default(), &[], &fields)?;
        if !official(core, &toml::parse(&restored)?) {
            return Err(Error::conflict("无法安全恢复官方路由，请检查 Codex 配置。"));
        }
        plan.put(core, &paths.codex, restored)?;
    }
    if core.db.get("proxyTakeover")?["codex"] == true {
        if core.db.get("connectionAggregates")?["codex"]
            .as_array()
            .is_some_and(|v| !v.is_empty())
        {
            super::catalog::remove_aliases(core, &mut plan)?;
            plan.snapshot_together = true;
        }
        plan.toggle = Some(("codex".to_owned(), None));
        plan.state.push(("codexResumeProxy", json!(true)));
    }
    plan.state.push(("codexOfficialDefaults", Value::Null));
    let skip_backup = core.db.get("settings")?["backupBeforeSwitch"] == false;
    plan.commit(
        core,
        "codex",
        "切换到 Codex 官方账号",
        Policy {
            skip_auth: true,
            skip_backup,
            force: false,
        },
    )
}

/// 已有交互登录时仅切换路由，不更换登录文件。
pub fn switch_official(core: &Core) -> Result<Value> {
    let _lock = core.configs.0.lock();
    switch_locked(core, None)
}

/// 账号模块可传入登录前读取的原文；同时复核两个文件，避免覆盖并发令牌刷新。
pub fn use_official_account(
    core: &Core,
    previous: Option<&str>,
    auth: &str,
    config: Option<&str>,
) -> Result<Value> {
    let _lock = core.configs.0.lock();
    switch_locked(core, Some((previous, auth, config)))
}
