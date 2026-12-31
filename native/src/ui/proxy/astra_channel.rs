//! 专属通道跟随当前主线，账号可见的分组只用于一键配置。
use super::*;
use crate::astra;

const SETUP: &str = "/api/fast-mode/setup-astra-only";

pub(super) use crate::astra::main_provider;

pub(super) fn bound<'a>(all: &[Value], cfg: &'a Value, vip: bool) -> &'a str {
    let explicit = s(cfg, astra::binding(vip));
    let id = if vip && explicit.is_empty() {
        s(cfg, astra::binding(false))
    } else {
        explicit
    };
    if all.iter().any(|p| p["id"] == id && astra::can_bind(p, vip)) {
        id
    } else {
        ""
    }
}

pub(super) fn bind(all: &[Value], cfg: &mut Value, vip: bool, value: Value) {
    // 仅在用户改选时迁移历史绑定。切回自动识别时不能复活旧字段里的 VIP。
    let old = astra::binding(false);
    let new = astra::binding(true);
    if cfg[old].is_string()
        && all
            .iter()
            .any(|p| p["id"] == cfg[old] && astra::can_bind(p, true))
    {
        if !vip && cfg[new].is_null() {
            cfg[new] = cfg[old].clone();
        }
        cfg[old] = Value::Null;
    }
    cfg[astra::binding(vip)] = value;
}

fn groups_for(auth: &Value, catalog: &Value, vip: bool) -> Vec<(String, String)> {
    let panel = auth["backend"] == "newapi";
    if auth["authenticated"] != true
        || catalog["authenticated"] != true
        || (catalog["backend"] == "newapi") != panel
    {
        return Vec::new();
    }
    arr(&catalog["groups"])
        .iter()
        .filter(|g| {
            g["protocol"] == "openai-responses"
                && g["status"] == "active"
                && groups::group_supports(g, "codex")
                && !groups::group_blocked(g, auth)
                && astra::matches(g, vip)
        })
        .filter_map(|g| {
            let id = g["id"]
                .as_i64()
                .filter(|&id| id > 0 && crate::cloud::newapi::catalog::is_group_id(id) == panel)?;
            Some((id.to_string(), s(g, "name").to_owned()))
        })
        .collect()
}

fn key_for(item: &Value, group: i64, auth: &Value) -> bool {
    let nested = &item["group"]["id"];
    item["status"] == "active"
        && item["expires_at"].as_str().is_none_or(|date| {
            chrono::DateTime::parse_from_rfc3339(date).is_ok_and(|end| end > chrono::Utc::now())
        })
        && (item["group_id"] == group || item["group_id"].is_null() && *nested == group)
        && (nested.is_null() || *nested == group)
        && (item["user_id"].is_null() || item["user_id"] == auth["account"]["id"])
        && item["id"].as_i64().is_some_and(|id| {
            id > 0
                && crate::cloud::newapi::keys::token_id(id).is_ok() == (auth["backend"] == "newapi")
        })
}

fn scope(main: Option<&Value>, auth: &Value) -> Id {
    Id::new((
        main.map(|p| {
            (
                &p["appType"],
                &p["id"],
                &p["phuketGroupId"],
                &p["phuketGroupName"],
            )
        }),
        main.is_some_and(astra::vip),
        &auth["authenticated"],
        &auth["backend"],
        &auth["account"]["id"],
    ))
}

pub(super) struct Form {
    owner: Id,
    group: String,
    key: String,
    secret: String,
}

impl Form {
    pub(super) fn new(main: Option<&Value>, auth: &Value) -> Self {
        Self {
            owner: scope(main, auth),
            group: String::new(),
            key: String::new(),
            secret: String::new(),
        }
    }

    fn clear_key(&mut self) {
        self.key.clear();
        self.secret = String::new();
    }

    fn stale(app: &mut Studio) {
        if app.modal.as_ref().is_some_and(|m| m.query.path == SETUP) {
            app.modal = None;
        }
        app.warn("主线、账号或分组可用性已变化，请重新配置 Astra 通道。");
    }

    fn params(&mut self, vip: bool) -> Value {
        let mut payload = json!({"vip":vip,"enableProxyTakeover":true});
        if let Ok(id) = self.group.parse::<i64>() {
            payload["groupId"] = json!(id);
            if self.key == "manual" {
                payload["apiKey"] = Value::String(std::mem::take(&mut self.secret));
            } else if let Ok(key) = self.key.parse::<i64>() {
                payload["phuketKeyId"] = json!(key);
            }
        }
        payload
    }

    pub(super) fn show(
        mut self,
        app: &mut Studio,
        ui: &mut Ui,
        providers: &[Value],
        main: Option<&Value>,
        label: &str,
        blocked: bool,
    ) {
        let auth = app.data("auth");
        if blocked || self.owner != scope(main, &auth) {
            return Self::stale(app);
        }
        let vip = main.is_some_and(astra::vip);
        let local = providers
            .iter()
            .any(|p| astra::can_bind(p, vip) && astra::matches(p, vip));
        let logged = auth["authenticated"] == true;
        if logged {
            app.load("groups", "/api/phuket/groups");
        }
        let mut options = groups_for(&auth, &app.data("groups"), vip);
        if local {
            options.insert(0, (String::new(), "复用本机供应商".into()));
        }
        if !self.group.is_empty() && !options.iter().any(|(id, _)| id == &self.group) {
            return Self::stale(app);
        }
        if self.group.is_empty() && !local && options.len() == 1 {
            self.group = options[0].0.clone();
        }
        ui.separator();
        ui.horizontal_wrapped(|ui| {
            ui.strong(format!("配置 {label}"));
            if !options.is_empty()
                && select(
                    ui,
                    ("专属分组", self.owner),
                    &mut self.group,
                    &options,
                    "选择分组",
                )
            {
                self.clear_key();
            }
            if logged && button(ui, "刷新分组").clicked() {
                self.clear_key();
                app.invalidate("keys");
                app.reload("groups", "/api/phuket/groups");
            }
        });
        if logged {
            app.feedback(ui, "groups");
        }
        if let Ok(group) = self.group.parse::<i64>() {
            app.load_with("keys", "/api/phuket/keys", json!({"page":1,"pageSize":50}));
            let mut keys = vec![
                ("".into(), "优先复用现有密钥".into()),
                ("manual".into(), "手动填写".into()),
            ];
            keys.extend(
                arr(&app.data("keys")["items"])
                    .iter()
                    .filter(|k| key_for(k, group, &auth))
                    .map(|k| (display(&k["id"]), s(k, "name").to_owned())),
            );
            if !keys.iter().any(|(id, _)| id == &self.key) {
                return Self::stale(app);
            }
            if select(
                ui,
                ("专属密钥", self.owner, group),
                &mut self.key,
                &keys,
                "密钥来源",
            ) {
                self.secret = String::new();
            }
            if self.key == "manual" {
                secret(ui, &mut self.secret, "仅输入该分组的密钥");
            }
            app.feedback(ui, "keys");
        } else if !local && options.is_empty() && !app.busy("groups") {
            if logged {
                hint(
                    ui,
                    &format!("当前账号没有可用的 {label} 分组，请检查权限或刷新分组。"),
                );
            } else {
                hint(ui, "请先登录以选择网站分组，或绑定本机已有供应商。");
                if button(ui, "登录账号").clicked() {
                    groups::open_account(app);
                    return;
                }
            }
        }
        let ready = (if self.group.is_empty() {
            local
        } else {
            !app.busy("groups") && app.error("groups").is_none()
        }) && (self.key != "manual" || !self.secret.trim().is_empty())
            && !app.busy("专属绑定");
        let cancel = ui
            .horizontal_wrapped(|ui| {
                if ui
                    .add_enabled_ui(ready, |ui| primary(ui, "确认配置"))
                    .inner
                    .clicked()
                {
                    let mut params = self.params(vip);
                    let native_only = main.is_some_and(|p| p["appType"] == "gpt-native");
                    if native_only {
                        params["enableProxyTakeover"] = json!(false);
                    }
                    app.confirm(
                        &format!("配置 {label}"),
                        if native_only {
                            "只保存当前 GPT Native 主线的 Astra 分流，不接管 Codex。"
                        } else {
                            "将绑定对应通道并同步 Codex 代理配置，不新建密钥。"
                        },
                        "专属绑定",
                        "POST",
                        SETUP,
                        params,
                        "专属通道已配置。",
                        FAST_REFRESH,
                    );
                }
                button(ui, "取消").clicked()
            })
            .inner;
        app.feedback(ui, "专属绑定");
        if !cancel {
            app.proxy.bind_astra = Some(self);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn main_and_legacy_binding_stay_in_their_lane() {
        let all = [
            json!({"appType":"gpt-native","isCurrent":true,"phuketGroupName":"VIP Pro"}),
            json!({"appType":"codex","isCurrent":true,"phuketGroupName":"普通"}),
            json!({"id":"v","appType":"codex","protocol":"openai-responses","phuketGroupName":"VIP Only Astra"}),
            json!({"id":"n","appType":"codex","protocol":"openai-responses","phuketGroupName":"Only Astra"}),
        ];
        assert_eq!(main_provider(&all), Some(&all[1]));
        assert_eq!(main_provider(&all[..1]), Some(&all[0]));
        let mut cfg = json!({"astraOnlyProviderId":"v"});
        assert_eq!(bound(&all, &cfg, true), "v");
        assert_eq!(bound(&all, &cfg, false), "");
        bind(&all, &mut cfg, false, json!("n"));
        assert_eq!(cfg["vipAstraOnlyProviderId"], "v");
        assert_eq!(cfg["astraOnlyProviderId"], "n");
        bind(&all, &mut cfg, true, Value::Null);
        assert_eq!(bound(&all, &cfg, true), "");
        assert_eq!(bound(&all, &cfg, false), "n");
    }

    #[test]
    fn setup_filters_both_catalogs_and_clears_stale_input() {
        for panel in [false, true] {
            let name = "VIP Only Astra";
            let (gid, kid) = if panel {
                (
                    crate::cloud::newapi::catalog::group_id(name).unwrap(),
                    crate::cloud::newapi::keys::key_id(7).unwrap(),
                )
            } else {
                (8341, 7)
            };
            let mut auth = json!({"authenticated":true,"account":{"id":9}});
            let mut catalog = json!({"authenticated":true,"groups":[{
                "id":gid,"name":name,"protocol":"openai-responses",
                "supportedAppTypes":["codex"],"status":"active"
            }]});
            if panel {
                auth["backend"] = json!("newapi");
                catalog["backend"] = json!("newapi");
            }
            assert!(groups_for(&auth, &catalog, false).is_empty());
            assert_eq!(groups_for(&auth, &catalog, true)[0].0, gid.to_string());
            catalog["authenticated"] = json!(false);
            assert!(groups_for(&auth, &catalog, true).is_empty());
            let mut item = json!({"id":kid,"status":"active","group_id":gid,"user_id":9});
            assert!(key_for(&item, gid, &auth));
            item["group"] = json!({"id":gid + 1});
            assert!(!key_for(&item, gid, &auth));

            let main = json!({"id":"main","phuketGroupName":"VIP Pro"});
            let ordinary = json!({"id":"main","phuketGroupName":"普通"});
            let mut form = Form::new(Some(&main), &auth);
            assert_ne!(form.owner, scope(Some(&ordinary), &auth));
            assert_eq!(
                form.params(true),
                json!({"vip":true,"enableProxyTakeover":true})
            );
            form.group = gid.to_string();
            form.key = kid.to_string();
            assert_eq!(
                form.params(true),
                json!({"vip":true,"groupId":gid,"phuketKeyId":kid,"enableProxyTakeover":true})
            );
            form.key = "manual".into();
            form.secret = "合成占位".into();
            form.clear_key();
            assert!(form.key.is_empty() && form.secret.is_empty());
            assert_eq!(
                form.params(true),
                json!({"vip":true,"groupId":gid,"enableProxyTakeover":true})
            );
        }
    }
}
