use super::*;
use chrono::{DateTime, Local, NaiveDateTime, SecondsFormat};

const PAGE_SIZE: usize = 12;
const COPY_WINDOW: Duration = Duration::from_secs(120);

pub(super) struct Issued {
    key: String,
    item: Value,
    at: Instant,
}

#[derive(Default)]
pub(super) struct Keys {
    page: usize,
    editor: Option<Editor>,
    pub(super) issued: Option<Issued>,
}

impl Keys {
    pub(super) fn protects_draft(&self) -> bool {
        self.editor.is_some() || self.issued.is_some()
    }

    pub(super) fn discard_issued(&mut self) {
        self.issued = None;
        self.editor = None;
        self.page = 1;
    }
}

#[derive(Default)]
struct Editor {
    id: Option<i64>,
    name: String,
    group: String,
    quota: String,
    expires: String,
    original_expiry: String,
}

pub(super) fn create(app: &mut Studio, id: i64) {
    if [KEY_CREATE, KEY_CHANGE, KEY_DELETE]
        .iter()
        .any(|k| app.busy(k))
    {
        app.warn("上一项密钥操作尚未完成，请稍后再试。");
        return;
    }
    app.groups.keys.editor = Some(Editor {
        group: id.to_string(),
        ..Default::default()
    });
    app.groups.keys.issued = None;
    clear(app, &[KEY_CREATE, KEY_CHANGE]);
    app.go_tab(Page::Groups, 1);
}

fn edit(app: &mut Studio, item: &Value) {
    let expiry = s(item, "expires_at");
    let expires = DateTime::parse_from_rfc3339(expiry)
        .map(|d| {
            d.with_timezone(&Local)
                .format("%Y-%m-%d %H:%M:%S")
                .to_string()
        })
        .unwrap_or_else(|_| expiry.to_owned());
    app.groups.keys.editor = Some(Editor {
        id: item["id"].as_i64(),
        name: s(item, "name").to_owned(),
        group: item["group_id"]
            .as_i64()
            .map(|n| n.to_string())
            .unwrap_or_default(),
        quota: number(&item["quota"])
            .map(|n| n.to_string())
            .unwrap_or_default(),
        original_expiry: expires.clone(),
        expires,
    });
    app.invalidate(KEY_CHANGE);
}

pub(super) fn consume(app: &mut Studio) {
    // 打开导入表单时也遵守同一复制时限，不能靠停留在子页延长凭据驻留。
    if app
        .groups
        .keys
        .issued
        .as_ref()
        .is_some_and(|item| item.at.elapsed() >= COPY_WINDOW)
    {
        app.groups.keys.issued = None;
    }
    if let Some(mut v) = finish(app, KEY_CREATE) {
        app.groups.keys.editor = None;
        app.groups.keys.page = 1;
        clear(app, &[KEY_PAGE, "keys", SUMMARY]);
        if let Value::String(key) = v["key"].take()
            && !key.is_empty()
        {
            app.groups.keys.issued = Some(Issued {
                key,
                item: v["item"].take(),
                at: Instant::now(),
            });
            app.go_tab(Page::Groups, 1);
            app.groups.previous_tab = 1;
            app.notice("密钥已创建，请及时复制并妥善保存。");
        }
    }
    let changed = finish(app, KEY_CHANGE).is_some();
    let removed = finish(app, KEY_DELETE).is_some();
    if changed || removed {
        app.groups.keys.editor = None;
        app.groups.keys.issued = None;
        clear(app, &[KEY_PAGE, "keys", SUMMARY]);
    }
}

fn expiry(value: &str) -> Option<String> {
    let input = value.trim();
    if let Ok(t) = DateTime::parse_from_rfc3339(input) {
        return Some(t.to_rfc3339_opts(SecondsFormat::Secs, true));
    }
    let date = ["%Y-%m-%d %H:%M", "%Y-%m-%d %H:%M:%S"]
        .iter()
        .find_map(|format| NaiveDateTime::parse_from_str(input, format).ok())?;
    let local = date.and_local_timezone(Local).single()?;
    Some(local.to_rfc3339_opts(SecondsFormat::Secs, true))
}

impl Editor {
    fn body(&self, groups: &[(String, String)]) -> std::result::Result<Value, &'static str> {
        if self.name.trim().is_empty() || self.name.encode_utf16().count() > 512 {
            return Err("请输入有效的密钥名称。");
        }
        let group = self
            .group
            .parse::<i64>()
            .ok()
            .filter(|n| *n > 0)
            .filter(|_| groups.iter().any(|(id, _)| id == &self.group))
            .ok_or("请选择可用的分组。")?;
        let mut body = json!({"name":self.name.trim(),"group_id":group});
        let amount = self.quota.trim();
        if !amount.is_empty() {
            let quota = amount
                .parse::<f64>()
                .ok()
                .filter(|v| v.is_finite() && *v >= 0.)
                .ok_or("额度应为非负数，留空表示不限。")?;
            body["quota"] = json!(quota);
        } else if self.id.is_some() {
            body["quota"] = json!(0);
        }
        if self.expires != self.original_expiry {
            body["expires_at"] = if self.expires.trim().is_empty() {
                Value::Null
            } else {
                json!(
                    expiry(&self.expires)
                        .ok_or("时间无效，请使用本地时间格式：年-月-日 时:分。")?
                )
            };
        }
        Ok(body)
    }
}

fn available(g: &Value, auth: &Value) -> bool {
    (g["protocol"].is_string() || g["adapterCategory"] == "image_prompt")
        && g["status"] == "active"
        && !group_blocked(g, auth)
}

fn editor(app: &mut Studio, ui: &mut Ui, auth: &Value, groups: &[Value]) {
    let Some(mut form) = app.groups.keys.editor.take() else {
        return;
    };
    let options: Vec<_> = groups
        .iter()
        .filter(|g| available(g, auth))
        .map(|g| {
            let name = if g["id"]
                .as_i64()
                .is_some_and(crate::cloud::newapi::catalog::is_group_id)
            {
                s(g, "name").to_owned()
            } else {
                format!("{} · #{}", s(g, "name"), display(&g["id"]))
            };
            (g["id"].to_string(), name)
        })
        .collect();
    let busy = app.busy(KEY_CREATE) || app.busy(KEY_CHANGE);
    let mut save = false;
    let mut cancel = false;
    card(ui, |ui| {
        section(
            ui,
            if form.id.is_some() {
                "编辑密钥"
            } else {
                "新建分组密钥"
            },
        );
        ui.add_enabled_ui(!busy, |ui| {
            ui.set_max_width(ui.available_width().min(590.));
            ui.label("名称");
            input(ui, &mut form.name, "例如：工作电脑 · Codex");
            ui.label("绑定分组");
            select(ui, "密钥分组", &mut form.group, &options, "选择可用分组");
            if options.is_empty() {
                hint(
                    ui,
                    "当前没有可供此账号新建密钥的分组，请刷新目录或检查账号权限。",
                );
            }
            ui.add_space(4.);
            ui.columns(2, |cols| {
                cols[0].label("额度（点）");
                input(&mut cols[0], &mut form.quota, "留空或 0 表示不限");
                cols[1].label("本地到期时间（可选）");
                input(&mut cols[1], &mut form.expires, "例如 2027-01-31 23:59");
            });
            if form.id.is_some() {
                hint(
                    ui,
                    "清空到期时间可取消有效期。修改分组会影响使用此密钥的应用。",
                );
            }
            ui.add_space(7.);
            ui.horizontal_wrapped(|ui| {
                ui.add_enabled_ui(!options.is_empty(), |ui| {
                    save = primary(
                        ui,
                        if form.id.is_some() {
                            "保存更改"
                        } else {
                            "确认创建密钥"
                        },
                    )
                    .clicked();
                });
                cancel = button(ui, "取消").clicked();
            });
        });
        app.feedback(
            ui,
            if form.id.is_some() {
                KEY_CHANGE
            } else {
                KEY_CREATE
            },
        );
    });
    if cancel {
        clear(app, &[KEY_CREATE, KEY_CHANGE]);
        return;
    }
    if save && !busy {
        match form.body(&options) {
            Ok(body) => {
                if let Some(id) = form.id {
                    app.confirm(
                        "更新这把密钥？",
                        "修改会立即作用于使用此密钥的应用。",
                        KEY_CHANGE,
                        "PUT",
                        &format!("{KEYS}/{id}"),
                        body,
                        "密钥已更新。",
                        &[KEY_PAGE, "keys", SUMMARY],
                    );
                } else {
                    app.request(KEY_CREATE, "POST", KEYS, body);
                }
            }
            Err(e) => app.warn(e),
        }
    }
    app.groups.keys.editor = Some(form);
}

fn issued(app: &mut Studio, ui: &mut Ui, groups: &[Value]) {
    let Some(issued) = app.groups.keys.issued.take() else {
        return;
    };
    let remaining = COPY_WINDOW.saturating_sub(issued.at.elapsed());
    if remaining.is_zero() {
        return;
    }
    ui.ctx()
        .request_repaint_after(remaining.min(Duration::from_secs(1)));
    let mut hide = false;
    card(ui, |ui| {
        ui.horizontal_wrapped(|ui| {
            chip(ui, "刚刚创建", palette(ui).good);
            ui.label(RichText::new(s(&issued.item, "name")).strong());
            ui.monospace(s(&issued.item, "key_display"));
        });
        hint(
            ui,
            &format!(
                "只在本次创建后提供完整密钥复制。{} 秒后或离开此页时隐藏，请先保存。",
                remaining.as_secs() + 1
            ),
        );
        ui.horizontal_wrapped(|ui| {
            if primary(ui, "复制新密钥").clicked() {
                ui.ctx().copy_text(issued.key.clone());
                app.notice("密钥已复制，请保管好剪贴板内容。");
            }
            if let Some(group) = groups.iter().find(|g| g["id"] == issued.item["group_id"]) {
                if group["adapterCategory"] == "image_prompt" {
                    if button(ui, "配置原生生图").clicked() {
                        catalog::image_settings(app);
                        hide = true;
                    }
                } else if group["protocol"].is_string() && button(ui, "导入到供应商").clicked()
                {
                    catalog::bind(app, group, Some(&issued.item));
                }
            }
            if button(ui, "已保存，隐藏").clicked() {
                hide = true;
            }
        });
    });
    if !hide {
        app.groups.keys.issued = Some(issued);
    }
}

fn state(status: &str) -> &'static str {
    match status {
        "active" => "已启用",
        "inactive" => "已停用",
        "expired" => "已过期",
        "quota_exhausted" => "额度耗尽",
        _ => "状态未知",
    }
}

fn actions(
    app: &mut Studio,
    ui: &mut Ui,
    item: &Value,
    group: Option<&Value>,
    auth: &Value,
    compact: bool,
) {
    let Some(id) = item["id"].as_i64().filter(|n| *n > 0) else {
        return;
    };
    let status = s(item, "status");
    let active = status == "active";
    let name = short(s(item, "name"), 42);
    let busy = [KEY_DELETE, KEY_CHANGE, PROVIDER]
        .iter()
        .any(|key| app.busy(key));
    ui.add_enabled_ui(!busy,|ui|{
        ui.horizontal_wrapped(|ui|{
            if compact {
                ui.spacing_mut().button_padding.x=6.;
                ui.spacing_mut().item_spacing.x=5.;
            }
            if let Some(group)=group.filter(|g|active&&!group_blocked(g,auth)) {
                if group["adapterCategory"]=="image_prompt" {
                    let label=if compact{"生图"}else{"配置原生生图"};
                    if button(ui,label).clicked(){catalog::image_settings(app);}
                }else if group["protocol"].is_string() {
                    let label=if compact{"导入"}else{"导入到供应商"};
                    if button(ui,label).clicked(){catalog::bind(app,group,Some(item));}
                }
            }else if group.is_none() && active && item["group_id"].is_number()
                && item["group"]["id"]==item["group_id"] {
                let label=if compact{"导入"}else{"按密钥分组导入"};
                if button(ui,label).clicked(){
                    let note="目录未列出此分组，将由服务端复核密钥及分组，再按默认客户端导入。不会启用供应商。";
                    app.confirm("导入为本地供应商？",note,PROVIDER,"POST",
                        &format!("{KEYS}/{id}/import-provider"),json!({}),"",&[]);
                }
            }
            if button(ui,"编辑").clicked(){edit(app,item);}
            if matches!(status,"active"|"inactive") {
                let label=if active{"停用"}else{"启用"};
                if button(ui,label).clicked() {
                    let note=format!("将{label}「{name}」的调用权限。");
                    let request=json!({"status":if active{"inactive"}else{"active"}});
                    app.confirm(&format!("{label}密钥？"),&note,KEY_CHANGE,"PUT",
                        &format!("{KEYS}/{id}"),request,"已更新密钥状态。",&[KEY_PAGE,"keys",SUMMARY]);
                }
            }
            if danger(ui,"删除").clicked() {
                let note=format!("「{name}」删除后无法恢复，使用它的客户端将不能继续调用。");
                app.confirm("永久删除密钥？",&note,KEY_DELETE,"DELETE",&format!("{KEYS}/{id}"),
                    json!({}),"已删除密钥。",&[KEY_PAGE,"keys",SUMMARY]);
            }
        });
    });
}

// 卡片和宽表共用同一份读数；只在两项都可核实且有正上限时显示进度。
fn quota_display(item: &Value) -> (String, Option<f32>) {
    use crate::ui::usage::web::{account_number, compact_amount};
    let used = account_number(&item["quota_used"]).filter(|n| *n >= 0.);
    let limit = account_number(&item["quota"]).filter(|n| *n >= 0.);
    let text = |n: Option<f64>| n.map_or_else(|| "—".to_owned(), compact_amount);
    let upper = match limit {
        Some(0.) => "不限".to_owned(),
        other => text(other),
    };
    let share = used
        .zip(limit.filter(|n| *n > 0.))
        .map(|(n, max)| (n / max).min(1.) as f32);
    (format!("{} / {upper}", text(used)), share)
}

fn key_card(
    app: &mut Studio,
    ui: &mut Ui,
    item: &Value,
    groups: &[Value],
    auth: &Value,
    compact: bool,
) {
    let Some(id) = item["id"].as_i64().filter(|n| *n > 0) else {
        return;
    };
    let group = groups.iter().find(|g| g["id"] == item["group_id"]);
    let group_name = group
        .map(|g| s(g, "name"))
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| value_or(s(&item["group"], "name"), "未绑定分组"));
    let active = item["status"] == "active";
    let status = s(item, "status");
    let p = palette(ui);
    let shown_id = crate::cloud::newapi::keys::token_id(id).unwrap_or(id);
    let (quota, share) = quota_display(item);
    let summary = app.data(SUMMARY);
    let backup = arr(&summary["dashboard"]["keyUsageFallback"])
        .iter()
        .find(|row| row["api_key_id"] == id);
    let cost = |name: &str| {
        use crate::ui::usage::web;
        web::credits(
            web::price(&item[name]).or_else(|| backup.and_then(|row| web::price(&row[name]))),
        )
    };
    let name = s(item, "name");
    if compact {
        let title = short(value_or(name, "未命名密钥"), 11);
        let mask = value_or(s(item, "key_display"), "****");
        let mut detail = format!(
            "{}  ·  #{shown_id}\n到期：{}\n最近使用：{}\n当前并发：{}",
            name,
            time_label(s(item, "expires_at")),
            time_label(s(item, "last_used_at")),
            display(&item["current_concurrency"])
        );
        for (range, label) in [("5h", "5 小时"), ("1d", "1 天"), ("7d", "7 天")] {
            if let Some(limit) = number(&item[format!("rate_limit_{range}")]).filter(|n| *n > 0.) {
                let used = display(&item[format!("usage_{range}")]);
                detail.push_str(&format!("\n{label}：{used} / {}", decimal(limit, 4)));
            }
        }
        ui.label(
            RichText::new(format!("{title}\n{mask}"))
                .size(12.5)
                .monospace(),
        )
        .on_hover_text(detail);
        ui.label(short(group_name, 11)).on_hover_text(group_name);
        ui.add(egui::Label::new(&quota).truncate())
            .on_hover_text(format!("已用 / 上限（点）\n{quota}"));
        ui.label(format!(
            "{}\n{}",
            cost("today_actual_cost"),
            cost("total_actual_cost")
        ));
        chip(ui, state(status), if active { p.good } else { p.warn });
        ui.push_id(("密钥操作", id), |ui| {
            actions(app, ui, item, group, auth, true)
        });
        ui.end_row();
        return;
    }
    ui.push_id(("密钥", id), |ui| {
        card(ui, |ui| {
            ui.horizontal_wrapped(|ui| {
                ui.label(
                    RichText::new(short(value_or(name, "未命名密钥"), 32))
                        .strong()
                        .size(16.),
                )
                .on_hover_text(name);
                chip(ui, state(status), if active { p.good } else { p.warn });
                ui.monospace(value_or(s(item, "key_display"), "****"));
                hint(ui, &format!("#{shown_id}  ·  {group_name}"));
            });
            ui.horizontal_wrapped(|ui| {
                hint(ui, &format!("额度（已用 / 上限，点）  {quota}"));
                if let Some(share) = share {
                    ui.add(
                        egui::ProgressBar::new(share)
                            .fill(if share == 0. {
                                Color32::TRANSPARENT
                            } else {
                                p.accent
                            })
                            .desired_width(80.)
                            .desired_height(7.),
                    );
                }
                hint(
                    ui,
                    &format!(
                        "今日  {}    累计  {}",
                        cost("today_actual_cost"),
                        cost("total_actual_cost")
                    ),
                );
                if !s(item, "expires_at").is_empty() {
                    hint(ui, &format!("到期  {}", time_label(s(item, "expires_at"))));
                }
            });
            egui::CollapsingHeader::new("使用情况与限制")
                .id_salt(("用量", id))
                .show(ui, |ui| {
                    hint(
                        ui,
                        &format!(
                            "创建  {}     最近使用  {}     当前并发  {}",
                            time_label(s(item, "created_at")),
                            time_label(s(item, "last_used_at")),
                            display(&item["current_concurrency"])
                        ),
                    );
                    for (range, title) in [("5h", "5 小时"), ("1d", "1 天"), ("7d", "7 天")] {
                        let limit =
                            number(&item[format!("rate_limit_{range}")]).unwrap_or_default();
                        if limit > 0. {
                            let usage = display(&item[format!("usage_{range}")]);
                            hint(
                                ui,
                                &format!(
                                    "{title}：{usage} / {}   重置于 {}",
                                    decimal(limit, 4),
                                    time_label(s(item, &format!("reset_{range}_at")))
                                ),
                            );
                        }
                    }
                });
            actions(app, ui, item, group, auth, false);
        });
    });
}

pub(super) fn show(app: &mut Studio, ui: &mut Ui, auth: &Value) {
    let catalog = app.data("groups");
    let groups = arr(&catalog["groups"]);
    feedback(app, ui, "groups");
    if app.groups.keys.editor.is_some() {
        editor(app, ui, auth, groups);
        return;
    }
    issued(app, ui, groups);
    let page = app.groups.keys.page.max(1);
    app.groups.keys.page = page;
    app.load_with(KEY_PAGE, KEYS, json!({"page":page,"pageSize":PAGE_SIZE}));
    let data = app.data(KEY_PAGE);
    let total = data["total"].as_u64().unwrap_or_default() as usize;
    let pages = total.div_ceil(PAGE_SIZE).max(1);
    if !data.is_null() && page > pages && !app.busy(KEY_PAGE) {
        app.groups.keys.page = pages;
        app.invalidate(KEY_PAGE);
        return;
    }
    ui.horizontal_wrapped(|ui| {
        section(ui, "分组密钥");
        if !data.is_null() {
            chip(ui, &format!("{total} 把"), palette(ui).accent);
        }
        if primary(ui, "新建密钥").clicked() {
            let group = groups
                .iter()
                .find(|g| available(g, auth))
                .and_then(|g| g["id"].as_i64())
                .unwrap_or_default();
            create(app, group);
        }
        if button(ui, "刷新").clicked() {
            clear(app, &[KEY_PAGE, "keys", "groups", SUMMARY]);
        }
    });
    feedback(app, ui, KEY_PAGE);
    app.feedback(ui, KEY_CHANGE);
    app.feedback(ui, KEY_DELETE);
    if data.is_null() {
        return;
    }
    let items = arr(&data["items"]);
    if items
        .iter()
        .any(|v| v["today_actual_cost"].is_null() || v["total_actual_cost"].is_null())
    {
        overview::load(app);
    }
    if items.is_empty() {
        empty(
            ui,
            "暂无密钥",
            "选择可用分组创建一把密钥，或从分组广场添加供应商。",
        );
    }
    if ui.available_width() >= 920. && !items.is_empty() {
        card(ui, |ui| {
            Grid::new("分组.密钥表")
                .num_columns(6)
                .striped(true)
                .min_col_width(54.)
                .spacing(vec2(15., 12.))
                .show(ui, |ui| {
                    for col in [
                        "名称 / 密钥",
                        "分组",
                        "已用 / 上限（点）",
                        "今日 / 累计消耗",
                        "状态",
                        "操作",
                    ] {
                        hint(ui, col);
                    }
                    ui.end_row();
                    for item in items {
                        key_card(app, ui, item, groups, auth, true);
                    }
                });
        });
    } else {
        for item in items {
            key_card(app, ui, item, groups, auth, false);
        }
    }
    let busy = app.busy(KEY_PAGE);
    if pager(ui, &mut app.groups.keys.page, pages, busy) {
        app.invalidate(KEY_PAGE);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_confirmed_usage_and_positive_limits_have_a_progress_bar() {
        for (item, expected, fraction) in [
            (json!({"quota":2.5}), "— / 2.5", None),
            (json!({"quota":2.5,"quota_used":"0"}), "0 / 2.5", Some(0.)),
            (
                json!({"quota":"2.50","quota_used":"4e-5"}),
                "0.00004 / 2.5",
                Some(0.000016),
            ),
            (
                json!({"quota":"4e-5","quota_used":"8e-5"}),
                "0.00008 / 0.00004",
                Some(1.),
            ),
            (json!({"quota":0,"quota_used":0}), "0 / 不限", None),
            (json!({"quota":"0e0"}), "— / 不限", None),
            (json!({"quota_used":0.5}), "0.5 / —", None),
            (json!({"quota":-2,"quota_used":-1}), "— / —", None),
            (
                json!({"quota":"1e-800","quota_used":"1e-900"}),
                "— / —",
                None,
            ),
        ] {
            assert_eq!(quota_display(&item), (expected.into(), fraction));
        }
    }

    #[test]
    fn editor_does_not_rewrite_an_unchanged_expiry_and_can_clear_it() {
        let options = vec![("65".to_owned(), "模拟分组".to_owned())];
        let mut form = Editor {
            id: Some(7),
            name: "  示例 ".into(),
            group: "65".into(),
            quota: "5.25".into(),
            expires: "2027-01-01 12:30".into(),
            original_expiry: "2027-01-01 12:30".into(),
        };
        let edit = form.body(&options).unwrap();
        assert_eq!(edit, json!({"name":"示例","group_id":65,"quota":5.25}));
        form.expires.clear();
        assert_eq!(
            form.body(&options).unwrap().get("expires_at"),
            Some(&Value::Null)
        );
        form.expires = "无效日期".into();
        assert!(form.body(&options).is_err());
        form.expires = "2027-01-01T12:30:00+08:00".into();
        assert!(form.body(&options).is_ok());
        form.quota = "NaN".into();
        assert!(form.body(&options).is_err());
        form.quota.clear();
        assert!(form.body(&[]).is_err());
    }
}
