//! 客户端配置只在这里读写。预览和落盘共享同一份变更计划，备份兼容旧版清单。

use crate::{Core, Error, Result, canonical};
use files::{Paths, Plan, Policy};
use parking_lot::Mutex;
use serde_json::{Value, json};
use std::{
    collections::HashSet,
    path::{Path, PathBuf},
    sync::Arc,
};
use url::Url;

macro_rules! matches_re {
    ($pattern:literal, $text:expr) => {{
        static RE: std::sync::LazyLock<regex::Regex> =
            std::sync::LazyLock::new(|| regex::Regex::new($pattern).unwrap());
        RE.is_match($text)
    }};
}
pub(super) use matches_re;

mod agy;
mod catalog;
mod claude;
mod codex;
pub(crate) mod connection;
#[cfg(test)]
mod connection_tests;
pub(crate) mod download;
mod dsh;
pub(crate) mod files;
mod google;
mod live;
mod official;
mod preview;
mod prompt;
mod recovery;
pub(crate) use recovery::restore_preview;
pub(crate) mod toml;
pub(crate) use catalog::{catalog_with_routes, refresh_menus, sorted as sorted_models};
pub(crate) use google::parse_env;
pub(crate) use preview::{Secrets, recognizable, secret};
#[cfg(test)]
mod tests;

pub use catalog::{catalog, refresh_catalog};
pub use codex::inspect_codex_native_image_config;
pub use live::live;
pub use official::{check_official, is_official, switch_official, use_official_account};
pub use preview::preview;
pub use prompt::{IMAGE_END, IMAGE_START, migrate_image_prompts, render_image_prompt};

/// 同一内核的所有副本共享写入锁，保护多文件提交、快照及关联状态。
#[derive(Default, Clone)]
pub struct Configs(Arc<Mutex<()>>);

const APPS: [&str; 6] = [
    "claude",
    "codex",
    "gpt-native",
    "gemini",
    "antigravity",
    "deepseek-harness",
];
const LOCAL_KEY: &str = "phuket-switch-local";
const VIRTUAL: &str = "GPT Native 使用本地代理虚拟路由，不写入客户端配置文件。";

fn str_field<'a>(value: &'a Value, key: &str) -> &'a str {
    value[key].as_str().unwrap_or_default()
}

fn app_name(value: &Value) -> Result<&str> {
    let app = canonical(str_field(value, "appType"));
    if !APPS.contains(&app) {
        return Err(Error::bad("不支持的客户端。"));
    }
    Ok(app)
}

fn no_change() -> Value {
    json!({"applied":false,"backupId":null,"changedPaths":[]})
}

fn strip_suffix<'a>(input: &'a str, suffix: &str) -> &'a str {
    let s = input.trim_end_matches('/');
    if s.get(s.len().saturating_sub(suffix.len())..)
        .is_some_and(|v| v.eq_ignore_ascii_case(suffix))
    {
        &s[..s.len() - suffix.len()]
    } else {
        s
    }
}
fn strip_v1(s: &str) -> &str {
    strip_suffix(s, "/v1")
}
fn strip_beta(s: &str) -> &str {
    strip_suffix(s, "/v1beta")
}

pub(crate) fn http_base(s: &str) -> bool {
    !s.contains(['\\', '?', '#'])
        && !s.chars().any(|c| c.is_whitespace() || c.is_control())
        && s.split_once("://")
            .is_some_and(|(_, rest)| !rest.split('/').next().unwrap_or("").contains('@'))
        && Url::parse(s).is_ok_and(|u| {
            matches!(u.scheme(), "http" | "https")
                && u.host().is_some()
                && u.username().is_empty()
                && u.password().is_none()
                && u.query().is_none()
                && u.fragment().is_none()
        })
}

fn proxy_root(s: &str) -> Result<&str> {
    let root = strip_v1(s);
    if http_base(root)
        && Url::parse(root).is_ok_and(|u| {
            u.scheme() == "http"
                && u.host_str() == Some("127.0.0.1")
                && u.path() == "/"
                && u.port_or_known_default() != Some(0)
        })
    {
        Ok(root)
    } else {
        Err(Error::bad("本地代理必须使用本机回环地址。"))
    }
}

fn endpoint<'a>(p: &'a Value, proxy: Option<&'a str>) -> Result<(&'a str, &'a str)> {
    if let Some(root) = proxy {
        return Ok((proxy_root(root)?, LOCAL_KEY));
    }
    let (base, key) = (str_field(p, "baseUrl"), str_field(p, "apiKey"));
    if !http_base(base) {
        return Err(Error::conflict("供应商接口地址无效，未修改配置。"));
    }
    if key.is_empty() || key.contains(['\0', '\r', '\n']) {
        return Err(Error::conflict("供应商密钥缺失或无效，未修改配置。"));
    }
    Ok((base, key))
}

fn distinct<'a>(names: impl IntoIterator<Item = &'a str>) -> Vec<&'a str> {
    let mut seen = HashSet::new();
    names
        .into_iter()
        .map(str::trim)
        .filter(|m| !m.is_empty() && seen.insert(*m))
        .collect()
}

fn strings(v: &Value) -> impl Iterator<Item = &str> {
    v.as_array().into_iter().flatten().filter_map(Value::as_str)
}

fn names(p: &Value) -> Vec<&str> {
    distinct(std::iter::once(str_field(p, "model")).chain(strings(&p["availableModels"])))
}

pub(crate) fn domestic(p: &Value) -> bool {
    ["phuketPlatform", "phuketGroupName", "model"]
        .iter()
        .any(|k| {
            matches_re!(
                r"(?i)deepseek|kimi|glm|zhipu|moonshot|qwen|minimax|grok",
                str_field(p, k)
            )
        })
}

fn section<'a>(doc: &'a mut Value, name: &str) -> Result<&'a mut Value> {
    if doc.get(name).is_none() {
        doc[name] = json!({});
    }
    if !doc[name].is_object() {
        return Err(Error::conflict(format!("配置节 {name} 不是对象，未修改。")));
    }
    Ok(&mut doc[name])
}

fn provider_plan(core: &Core, p: &Value, options: &Value) -> Result<Plan> {
    let proxy = options["proxyRoot"].as_str().map(proxy_root).transpose()?;
    let mut plan = Plan::default();
    let app = app_name(p)?;
    let active = if proxy.is_some() && app != "gpt-native" {
        let all = core.db.snapshot()?;
        let active = crate::aggregation::active(core, app, &all, p)?;
        if active.is_some() {
            plan.expected = Some(all);
        }
        active
    } else {
        None
    };
    plan_provider(core, &mut plan, p, proxy, &options["fast"], active.as_ref())?;
    Ok(plan)
}

fn plan_provider(
    core: &Core,
    plan: &mut Plan,
    p: &Value,
    proxy: Option<&str>,
    fast: &Value,
    aggregate: Option<&crate::aggregation::Catalog>,
) -> Result<()> {
    let paths = Paths::new(core);
    let target = connection::Target::new(p, proxy, aggregate)?;
    match app_name(p)? {
        "claude" => claude::plan(core, &paths, plan, target)?,
        "codex" => codex::plan(core, &paths, plan, target, fast, None)?,
        "gemini" | "antigravity" => google::plan(core, &paths, plan, target)?,
        "deepseek-harness" => dsh::plan(core, &paths, plan, target)?,
        "gpt-native" => {}
        _ => unreachable!(),
    }
    Ok(())
}

pub(crate) fn backup_reason(raw: &str) -> &str {
    match raw {
        "Apply provider configuration" => "写入供应商配置",
        "Enable proxy takeover" => "启用代理接管",
        "Disable proxy takeover" => "解除代理接管",
        "Apply direct downloader" => "应用直连下载器",
        "Remove direct downloader" => "移除直连下载器",
        "Apply prompt preset" => "应用系统提示词预设",
        "Apply image generation prompt" => "应用生图提示词",
        "Remove image generation prompt" => "移除生图提示词",
        "Save MCP server" => "保存 MCP 服务器",
        "Remove MCP server" => "移除 MCP 服务器",
        "Sync routed models to Codex catalog" => "同步路由模型到 Codex",
        "Remove routed models from Codex catalog" => "从 Codex 目录移除路由模型",
        s if s.starts_with("Restore ") || s.starts_with("还原备份 ") => "恢复配置",
        "" => "更改配置",
        _ => raw,
    }
}

pub fn apply(core: &Core, provider: &Value, options: &Value) -> Result<Value> {
    let _lock = core.configs.0.lock();
    apply_locked(core, provider, options, false)
}

fn apply_locked(core: &Core, p: &Value, options: &Value, set_toggle: bool) -> Result<Value> {
    let app = app_name(p)?;
    if !options["proxyRoot"].is_null() && !options["proxyRoot"].is_string() {
        return Err(Error::bad("本地代理地址无效。"));
    }
    let mut plan = provider_plan(core, p, options)?;
    // 接管时切换两条同名、同模型线路，落盘内容可能完全一样，但代理的实际目标已改变。
    let different_route = options["proxyRoot"].is_string()
        && core
            .db
            .current(app)?
            .is_some_and(|cur| cur["id"] != p["id"]);
    plan.snapshot_together = true;
    let (reason, force) = match options["takeover"].as_str() {
        Some("enable") if options["proxyRoot"].is_string() => ("启用代理接管", true),
        Some("disable") if options["proxyRoot"].is_null() => ("解除代理接管", true),
        None if options["takeover"].is_null() => ("写入供应商配置", false),
        _ => return Err(Error::bad("接管操作和代理地址不一致。")),
    };
    if set_toggle {
        let provider = (options["takeover"] == "enable").then(|| str_field(p, "id").to_owned());
        plan.toggle = Some((app.to_owned(), provider));
    }
    let skip_backup = core.db.get("settings")?["backupBeforeSwitch"] == false;
    let mut result = plan.commit(
        core,
        app,
        reason,
        Policy {
            force: force || (different_route && !skip_backup),
            skip_backup,
            ..Policy::default()
        },
    )?;
    if app == "gpt-native" {
        result["warnings"] = json!([VIRTUAL]);
    }
    Ok(result)
}

fn restore_locked(
    core: &Core,
    uid: &str,
    disable: Option<&str>,
    review: Option<&str>,
) -> Result<Value> {
    let (app, mut plan) = files::backup_plan(core, uid)?;
    let summary = recovery::prepare(core, uid, &app, &mut plan)?;
    if let Some(expected) = review
        && expected != recovery::review_id(core, uid, &plan, &summary)?
    {
        return Err(Error::conflict(
            "预览后线路、模型或恢复内容已变化。未写入，请重新查看备份并确认。",
        ));
    }
    if let Some(name) = disable {
        if canonical(&app) != name {
            return Err(Error::conflict("接管备份所属客户端不一致。"));
        }
        plan.toggle = Some((name.to_owned(), None));
    }
    plan.commit(
        core,
        &app,
        &format!("还原备份 {uid}"),
        Policy {
            force: true,
            ..Policy::default()
        },
    )
}

pub fn restore(core: &Core, uid: &str) -> Result<Value> {
    let _lock = core.configs.0.lock();
    restore_locked(core, uid, None, None)
}

/// 首次接管、菜单强制刷新、从官方切回第三方使用同一个入口。启动代理时不持有文件锁。
pub async fn takeover(
    core: &Core,
    app: &str,
    enable: bool,
    fast: Option<&Value>,
    resume_provider_id: Option<&str>,
) -> Result<Value> {
    let app = canonical(app);
    if !APPS.contains(&app) {
        return Err(Error::bad("不支持的客户端。"));
    }
    let refresh = app == "codex" && enable && fast.is_some();
    let provider = || -> Result<Value> {
        let selected = match resume_provider_id {
            Some(id) => Some(core.db.provider(id)?),
            None => core.db.current(app)?,
        };
        selected
            .filter(|p| p["appType"] == app)
            .ok_or_else(|| Error::conflict("请先选择对应客户端的供应商。"))
    };
    let start = enable && (core.db.get("proxyTakeover")?[app] != true || refresh);
    if start {
        provider()?;
        if app == "codex" && resume_provider_id.is_none() && is_official(core) {
            return Err(Error::conflict(
                "当前使用 Codex 官方登录，请先在桌面确认切换到 API 供应商。",
            ));
        }
    }
    crate::proxy::with_listener(core, start, |status| {
        let _lock = core.configs.0.lock();
        let already = status["takeover"][app] == true;
        let system = if already == enable && !refresh {
            no_change()
        } else if enable {
            let current = provider()?;
            let base = status["baseUrl"]
                .as_str()
                .filter(|_| status["running"] == true)
                .ok_or_else(|| Error::conflict("本地代理未启动，未写入接管配置。"))?;
            let mut options = json!({"proxyRoot":base,"fast":fast});
            if !already {
                options["takeover"] = json!("enable");
            }
            apply_locked(core, &current, &options, !already)?
        } else if let Some(p) = core.db.current(app)? {
            apply_locked(core, &p, &json!({"takeover":"disable"}), true)?
        } else if let Some(uid) = core.db.get("proxyOriginalConfigs")?[app]["backupId"].as_str() {
            restore_locked(core, uid, Some(app), None)?
        } else {
            let plan = Plan {
                toggle: Some((app.to_owned(), None)),
                ..Plan::default()
            };
            plan.commit(core, app, "解除代理接管", Policy::default())?
        };
        Ok(json!({"proxy":core.proxy_status()?,"system":system}))
    })
    .await
}

/// 供同一内核的提示词、扩展模块复用；这里只接受列入白名单的客户端文件。
pub fn commit_files(
    core: &Core,
    app: &str,
    reason: &str,
    files: Vec<(PathBuf, Option<Vec<u8>>)>,
) -> Result<Value> {
    let _lock = core.configs.0.lock();
    let mut plan = Plan::default();
    for (file, content) in files {
        plan.stage(core, &file, content)?;
    }
    plan.commit(core, app, reason, Policy::default())
}

pub fn managed_text(core: &Core, file: &Path) -> Result<Option<String>> {
    files::managed_text(core, file)
}

/// 扩展模块先生成只读计划，提交时再复核原文，避免覆盖预览期间的用户编辑。
pub(crate) fn commit_plan(core: &Core, app: &str, reason: &str, plan: Plan) -> Result<Value> {
    let _lock = core.configs.0.lock();
    plan.commit(core, app, reason, Policy::default())
}

/// 生图设置、提示词、原生接入和首次接管作为一次变更提交，写入失败时保持旧状态。
pub(crate) fn commit_image(
    core: &Core,
    plan: Plan,
    old: &Value,
    new: &Value,
    resync: bool,
    reason: &str,
) -> Result<Value> {
    let _lock = core.configs.0.lock();
    let proxy = resync.then(|| core.proxy_status()).transpose()?;
    commit_image_locked(core, plan, old, new, proxy.as_ref(), reason)
}

fn commit_image_locked(
    core: &Core,
    mut plan: Plan,
    old: &Value,
    new: &Value,
    proxy: Option<&Value>,
    reason: &str,
) -> Result<Value> {
    if core.db.get("imagePrompt")? != *old {
        return Err(Error::conflict("生图设置刚刚发生变化，请刷新后重试。"));
    }
    let paths = Paths::new(core);
    let mut force = false;
    if let Some(proxy) = proxy {
        let p = core
            .db
            .current("codex")?
            .ok_or_else(|| Error::conflict("Codex 供应商刚刚发生变化，请刷新后重试。"))?;
        let enabled = new["codexNative"] == true;
        let active = proxy["takeover"]["codex"] == true;
        let root = if enabled {
            let root = proxy["baseUrl"]
                .as_str()
                .filter(|_| proxy["running"] == true)
                .ok_or_else(|| Error::conflict("本地代理未启动，未写入原生生图配置。"))?;
            if !active {
                plan.toggle = Some(("codex".to_owned(), Some(str_field(&p, "id").to_owned())));
                force = true;
            }
            Some(root.to_owned())
        } else {
            core.proxy_root("codex")
        };
        let all = core.db.snapshot()?;
        let aggregate = crate::aggregation::active(core, "codex", &all, &p)?;
        if aggregate.is_some() {
            plan.expected = Some(all);
        }
        codex::plan(
            core,
            &paths,
            &mut plan,
            connection::Target::new(&p, root.as_deref(), aggregate.as_ref())?,
            &Value::Null,
            Some(new),
        )?;
    }
    let app = if plan
        .targets()
        .any(|e| e.file == paths.codex || e.file == paths.codex_prompt)
    {
        "codex"
    } else {
        "claude"
    };
    plan.state.push(("imagePrompt", new.clone()));
    plan.commit(
        core,
        app,
        reason,
        Policy {
            force,
            ..Policy::default()
        },
    )
}

pub async fn handle(core: &Core, method: &str, path: &str, params: Value) -> Result<Value> {
    let _guard = if method == "POST" {
        Some(core.changes.lock().await)
    } else {
        None
    };
    match (method, path) {
        ("POST", "/api/proxy/takeover") => {
            if !params.as_object().is_some_and(|o| o.len() == 2) || !params["enable"].is_boolean() {
                return Err(Error::bad("请指定客户端和是否启用接管。"));
            }
            takeover(
                core,
                app_name(&params)?,
                params["enable"] == true,
                None,
                None,
            )
            .await
        }
        ("GET", "/api/backups") => Ok(Value::Array(core.db.backups(None)?)),
        ("POST", "/api/desktop/backups/restore") => {
            let uid = str_field(&params, "backupId");
            let review = str_field(&params, "review");
            if !files::valid_id(uid) || review.is_empty() {
                return Err(Error::bad("未取得有效的恢复预览。请重新选择备份。"));
            }
            let _gate = crate::proxy::lifecycle(core).await;
            let _lock = core.configs.0.lock();
            restore_locked(core, uid, None, Some(review))
        }
        ("POST", "/api/routes/sync-codex-catalog") => catalog(core, true),
        ("POST", "/api/routes/clear-codex-catalog") => catalog(core, false),
        ("POST", path) if path.starts_with("/api/backups/") && path.ends_with("/restore") => {
            let uid = path
                .strip_prefix("/api/backups/")
                .and_then(|p| p.strip_suffix("/restore"))
                .filter(|id| files::valid_id(id))
                .ok_or_else(|| Error::bad("无效的备份编号。"))?;
            let _gate = crate::proxy::lifecycle(core).await;
            restore(core, uid)
        }
        _ => Err(Error::missing("没有这个客户端配置接口。")),
    }
}
