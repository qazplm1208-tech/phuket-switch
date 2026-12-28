//! 连接模式只描述客户端接管和聚合成员；路由表、速度偏好与官方登录独立保存。
use super::{
    Paths, Plan, Policy, live, names, official, plan_provider, restore_locked, str_field, toml,
};
use crate::{
    Core, Error, Result,
    aggregation::{self, Catalog, is_alias},
    proxy,
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::sync::{Arc, LazyLock};

/// 写入目标始终是原来的供应商；别名只用于客户端模型选择，不能参与协议、地址和凭据推断。
#[derive(Clone, Copy)]
pub(super) struct Target<'a> {
    pub p: &'a Value,
    pub proxy: Option<&'a str>,
    pub models: Option<&'a [Value]>,
}

impl<'a> Target<'a> {
    pub fn new(p: &'a Value, proxy: Option<&'a str>, catalog: Option<&'a Catalog>) -> Result<Self> {
        let models = catalog.map(|c| c.models.as_slice());
        if let Some(rows) = models
            && (proxy.is_none()
                || rows
                    .first()
                    .is_none_or(|m| m["providerId"] != p["id"] || str_field(m, "id").is_empty()))
        {
            return Err(Error::conflict(
                "聚合目录缺少当前主线路的模型，未修改配置。",
            ));
        }
        if is_alias(str_field(p, "model")) {
            return Err(Error::conflict(
                "供应商默认模型不能是聚合别名，请重新选择原始模型。",
            ));
        }
        Ok(Self { p, proxy, models })
    }

    pub fn default_model(self) -> &'a str {
        self.models.map_or_else(
            || str_field(self.p, "model"),
            |rows| str_field(&rows[0], "id"),
        )
    }

    pub fn ids(self) -> Vec<&'a str> {
        match self.models {
            Some(rows) => rows.iter().map(|m| str_field(m, "id")).collect(),
            None => names(self.p).into_iter().filter(|s| !is_alias(s)).collect(),
        }
    }

    pub fn mapped(self, name: &'a str) -> Option<&'a str> {
        if name.is_empty() || is_alias(name) {
            return None;
        }
        match self.models {
            Some(rows) => rows
                .iter()
                .find(|row| row["providerId"] == self.p["id"] && row["model"] == name)
                .map(|row| str_field(row, "id")),
            None => Some(name),
        }
    }
}

// 只接受客户端的模型字段，不能把任意环境变量或凭据夹带进状态库、快照或还原计划。
pub(super) fn valid_defaults(app: &str, saved: &Value) -> bool {
    let allowed = |key: &str| match app {
        "claude" => matches!(
            key,
            "ANTHROPIC_MODEL"
                | "ANTHROPIC_DEFAULT_OPUS_MODEL"
                | "ANTHROPIC_DEFAULT_SONNET_MODEL"
                | "ANTHROPIC_DEFAULT_HAIKU_MODEL"
                | "ANTHROPIC_CUSTOM_MODEL_OPTION"
        ),
        "gemini" => key == "GEMINI_MODEL",
        "antigravity" | "codex" => key == "model",
        _ => false,
    };
    saved.as_object().is_some_and(|fields| {
        fields.iter().all(|(key, entry)| {
            allowed(key)
                && entry
                    .as_object()
                    .is_some_and(|o| o.keys().all(|k| matches!(k.as_str(), "before" | "written")))
                && entry["written"]
                    .as_str()
                    .is_some_and(crate::api::model_slug)
                && (entry["before"].is_null()
                    || entry["before"].as_str().is_some_and(|s| {
                        !is_alias(s)
                            && (s.is_empty()
                                || crate::api::model_slug(s.strip_suffix("[1m]").unwrap_or(s)))
                            && !s.contains("://")
                            && super::recognizable(s) == s
                    }))
        })
    })
}

/// 聚合期间的默认值可能只是普通模型名。只在当前值仍等于最后一次写入时恢复，
/// 不把重复同步或切换主线路当作新的起点；原来没有该字段和原来值为 null 必须区分。
pub(super) fn model_preference(
    core: &Core,
    plan: &mut Plan,
    target: Target<'_>,
    key: &str,
    current: Option<&Value>,
    desired: Option<&str>,
) -> Result<Option<Value>> {
    let app = super::app_name(target.p)?;
    let original = core.db.get("proxyOriginalConfigs")?;
    let saved = original[app].get("aggregateDefaults");
    if saved.is_some_and(|v| !valid_defaults(app, v)) {
        return Err(Error::conflict("原模型偏好记录无效，请核对配置备份。"));
    }
    let prior = saved.and_then(|v| v.get(key));
    let alias = current.and_then(Value::as_str).is_some_and(is_alias);
    let editing = prior.is_some_and(|v| current != v.get("written"));
    let aggregate = target.models.is_some();
    // 用户自己选择的普通模型或手动删除的键优先。保留别名只能继续用于当前有效的组。
    if editing
        && (!alias
            || target
                .models
                .is_some_and(|rows| rows.iter().any(|m| Some(&m["id"]) == current)))
    {
        if aggregate {
            plan.model_defaults
                .entry(app.to_owned())
                .or_insert_with(|| json!({}))[key] = prior.unwrap().clone();
        }
        return Ok(current.cloned());
    }
    if let Some(next) = desired {
        if aggregate {
            let mut record = json!({"written":next});
            let before = match prior {
                Some(v) => v.get("before"),
                None => current.filter(|_| !alias),
            };
            if let Some(old) = before {
                if let Some(s) = old.as_str()
                    && super::Secrets::collect(core, "")?.clean(s) != s
                {
                    return Err(Error::conflict("现有模型偏好包含敏感内容，未修改。"));
                }
                record["before"] = old.clone();
            }
            let entries = plan
                .model_defaults
                .entry(app.to_owned())
                .or_insert_with(|| json!({}));
            entries[key] = record;
            if !valid_defaults(app, entries) {
                return Err(Error::conflict(
                    "现有默认模型格式无法安全保存，未覆盖原偏好。",
                ));
            }
        }
        return Ok(Some(json!(next)));
    }
    Ok(match prior {
        Some(v) => v.get("before").cloned(),
        None => current.filter(|_| !alias).cloned(),
    })
}

pub(super) fn selected<'a>(all: &'a [Value], app: &str) -> Option<&'a Value> {
    all.iter()
        .find(|p| p["appType"] == app && p["isCurrent"] == true)
}

pub(crate) fn grouped(takeover: &Value, groups: &Value, app: &str) -> bool {
    takeover[app] == true && groups[app].as_array().is_some_and(|v| !v.is_empty())
}

struct Source {
    all: Arc<Vec<Value>>,
    status: Value,
    groups: Value,
    official: bool,
    version: String,
}

impl Source {
    // 预览勾选不改变版本。仅把进程内加盐的校验值传回界面，不返回任何原始配置或凭据。
    fn read(core: &Core, app: &str, plan: &mut Plan) -> Result<Self> {
        static NONCE: LazyLock<String> = LazyLock::new(crate::id);
        let all = core.db.snapshot()?;
        let status = core.proxy_status()?;
        let groups = core.db.get("connectionAggregates")?;
        let paths = Paths::new(core);
        let mut hash = Sha256::new();
        hash.update(NONCE.as_bytes());
        serde_json::to_writer(
            &mut hash,
            &(
                app,
                &*all,
                &status["takeover"][app],
                &status["settings"],
                &groups[app],
            ),
        )?;
        let mut files = live::paths(&paths, app);
        serde_json::to_writer(
            &mut hash,
            &core.db.get("proxyOriginalConfigs")?[app]["aggregateDefaults"],
        )?;
        if app == "codex" {
            files.push(&paths.catalog);
            for key in [
                "fastMode",
                "codexIncludeRoutedModels",
                "modelRoutes",
                "codexResumeProxy",
            ] {
                serde_json::to_writer(&mut hash, &core.db.get(key)?)?;
            }
        }
        for path in files {
            let raw = plan.read(core, path)?;
            hash.update(raw.map_or(u64::MAX, |s| s.len() as u64).to_le_bytes());
            if let Some(raw) = raw {
                hash.update(raw.as_bytes());
            }
        }
        let official = if app == "codex" {
            let doc = toml::parse(plan.read(core, &paths.codex)?.unwrap_or_default())?;
            let auth = plan.json(core, &paths.auth)?;
            doc.get("model_provider")
                .is_none_or(|p| p == "openai" || p == "")
                && official::interactive(&auth)
        } else {
            false
        };
        Ok(Self {
            all,
            status,
            groups,
            official,
            version: hex::encode(hash.finalize()),
        })
    }

    fn mode(&self, app: &str) -> &'static str {
        if grouped(&self.status["takeover"], &self.groups, app) {
            "aggregate"
        } else if self.status["takeover"][app] == true {
            "route"
        } else {
            "direct"
        }
    }
}

pub(crate) fn view(core: &Core, app: &str, ids: Option<&[String]>) -> Result<Value> {
    let _lock = core.configs.0.lock();
    let source = Source::read(core, app, &mut Plan::default())?;
    let current = selected(&source.all, app).unwrap_or(&Value::Null);
    let mode = source.mode(app);
    let mut catalog = match ids {
        Some(ids) => aggregation::catalog(app, &source.all, current, Some(ids))?,
        None if mode == "aggregate" => {
            // 旧数据库有已删除、已失效成员时不能重选其他线路冒充原组，也不能阻断解除接管。
            match aggregation::active(core, app, &source.all, current) {
                Ok(Some(c)) => c,
                Err(e) if e.status >= 500 => return Err(e),
                _ => {
                    let mut choices = aggregation::catalog(app, &source.all, current, None)?;
                    choices.provider_ids = super::strings(&source.groups[app])
                        .map(str::to_owned)
                        .collect();
                    choices.models.clear();
                    choices
                }
            }
        }
        None => aggregation::catalog(app, &source.all, current, None)?,
    };
    // 只清理展示文字，不篡改传给原生客户端和代理的模型 ID。
    let secrets = super::Secrets::collect(core, "")?;
    for p in &mut catalog.providers {
        p["name"] = json!(secrets.clean(str_field(p, "name")));
    }
    for row in &mut catalog.models {
        for key in ["providerName", "displayName"] {
            row[key] = json!(secrets.clean(str_field(row, key)));
        }
    }
    Ok(
        json!({"appType":app, "mode":mode, "currentProviderId":current["id"],
        "official":source.official,"running":source.status["running"] == true,
        "providerIds":catalog.provider_ids,"providers":catalog.providers,"models":catalog.models,
        "version":source.version}),
    )
}

fn stale() -> Error {
    Error::conflict("供应商、原线路或客户端配置已变化，未写入。请刷新后重新确认。")
}

fn apply_mode(
    core: &Core,
    app: &str,
    mode: &str,
    ids: Option<&[String]>,
    version: &str,
) -> Result<Value> {
    let _lock = core.configs.0.lock();
    let mut plan = Plan::default();
    let source = Source::read(core, app, &mut plan)?;
    if source.version != version {
        return Err(stale());
    }
    let was = source.status["takeover"][app] == true;
    let enable = mode != "direct";
    let Some(p) = selected(&source.all, app) else {
        if !enable
            && was
            && let Some(uid) = core.db.get("proxyOriginalConfigs")?[app]["backupId"].as_str()
        {
            return restore_locked(core, uid, Some(app), None);
        }
        return Err(Error::conflict("请先在供应商中选择当前客户端的主线路。"));
    };
    let proxy = if enable {
        Some(
            source.status["baseUrl"]
                .as_str()
                .filter(|_| source.status["running"] == true)
                .ok_or_else(|| Error::conflict("本地代理未启动，未写入接管配置。"))?,
        )
    } else {
        None
    };
    let catalog = ids
        .map(|list| aggregation::catalog(app, &source.all, p, Some(list)))
        .transpose()?;
    let members = catalog
        .as_ref()
        .map(|c| c.provider_ids.clone())
        .unwrap_or_default();
    let changed =
        source.mode(app) != mode || (mode == "aggregate" && source.groups[app] != json!(members));
    plan_provider(core, &mut plan, p, proxy, &Value::Null, catalog.as_ref())?;
    plan.snapshot_together = true;
    if enable != was {
        plan.toggle = Some((
            app.to_owned(),
            enable.then(|| str_field(p, "id").to_owned()),
        ));
    }
    plan.members = Some(members);
    plan.expected = Some(source.all);
    let reason = match mode {
        "aggregate" => "应用聚合模式",
        "route" => "应用路由模式",
        _ => "应用直连模式",
    };
    plan.commit(
        core,
        app,
        reason,
        Policy {
            force: changed,
            skip_backup: core.db.get("settings")?["backupBeforeSwitch"] == false,
            ..Policy::default()
        },
    )
}

pub(crate) async fn change(
    core: &Core,
    app: &str,
    mode: &str,
    ids: Option<&[String]>,
    version: &str,
) -> Result<Value> {
    let start = mode != "direct" && core.proxy_status()?["running"] != true;
    if start {
        // 在占用端口前先拒绝陈旧确认、无主线路和不受支持的组合。
        {
            let _lock = core.configs.0.lock();
            let source = Source::read(core, app, &mut Plan::default())?;
            if source.version != version {
                return Err(stale());
            }
            let p =
                selected(&source.all, app).ok_or_else(|| Error::conflict("请先选择主线路。"))?;
            if let Some(ids) = ids {
                aggregation::catalog(app, &source.all, p, Some(ids))?;
            }
        }
    }
    proxy::with_listener(core, mode != "direct", |_| {
        let system = apply_mode(core, app, mode, ids, version)?;
        Ok(json!({"system":system, "proxy":core.proxy_status()?}))
    })
    .await
}

/// 先用新主线路投影出完整目录，再把主线路选择和全部文件作为一个计划提交。
pub(crate) async fn activate(core: &Core, app: &str, pid: &str) -> Result<Value> {
    proxy::with_listener(core, true, |status| {
        let _lock = core.configs.0.lock();
        let all = core.db.snapshot()?;
        let p = all
            .iter()
            .find(|p| p["appType"] == app && p["id"] == pid)
            .ok_or_else(stale)?;
        if !super::strings(&core.db.get("connectionAggregates")?[app]).any(|id| id == pid) {
            return Err(Error::conflict(
                "新主线路不在当前聚合组，请先把它加入聚合成员或退出聚合模式。",
            ));
        }
        let catalog = aggregation::active(core, app, &all, p)?.ok_or_else(stale)?;
        let mut plan = Plan::default();
        plan_provider(
            core,
            &mut plan,
            p,
            status["baseUrl"].as_str(),
            &Value::Null,
            Some(&catalog),
        )?;
        let changing = p["isCurrent"] != true;
        if changing {
            plan.restored_provider = Some(crate::db::RestoredProvider {
                app: app.to_owned(),
                id: pid.to_owned(),
                fast: None,
            });
        }
        plan.members = Some(catalog.provider_ids);
        plan.snapshot_together = true;
        plan.expected = Some(all);
        plan.commit(
            core,
            app,
            "同步聚合主线路",
            Policy {
                force: changing,
                skip_backup: core.db.get("settings")?["backupBeforeSwitch"] == false,
                ..Policy::default()
            },
        )
    })
    .await
}
