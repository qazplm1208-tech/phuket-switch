//! 新增和编辑共用同一表单。固定首尾，只让中间的字段滚动。
use super::*;

const ROW: f32 = 34.;
const LABEL: f32 = 74.;
const GAP: f32 = 9.;

fn row(ui: &mut Ui, label: &str, body: impl FnOnce(&mut Ui)) {
    ui.allocate_ui_with_layout(
        vec2(ui.available_width(), ROW),
        Layout::left_to_right(Align::Center),
        |ui| {
            if !label.is_empty() {
                let text = RichText::new(label)
                    .size(13.5)
                    .color(palette(ui).secondary());
                let r = ui.label(text);
                ui.add_space((LABEL - r.rect.width()).max(0.));
            }
            body(ui);
        },
    );
}

fn line(ui: &mut Ui) {
    let (r, _) = ui.allocate_exact_size(vec2(ui.available_width(), 1.), Sense::hover());
    ui.painter().hline(r.x_range(), r.center().y, rule(ui));
}

fn field(ui: &mut Ui, key: &str, value: &mut String, placeholder: &str, width: f32, secret: bool) {
    let response = ui.add(
        TextEdit::singleline(value)
            .id_salt(("供应商字段", key))
            .password(secret)
            .hint_text(placeholder)
            .vertical_align(Align::Center)
            .margin(Margin::symmetric(11, 6))
            .min_size(vec2(width, ROW))
            .desired_width(width - 22.),
    );
    if secret {
        groups::protect_editor(response);
    }
}

fn input_row(ui: &mut Ui, label: &str, value: &mut String, placeholder: &str) {
    row(ui, label, |ui| {
        field(ui, label, value, placeholder, ui.available_width(), false);
    });
}

fn appearance(ui: &mut Ui) {
    let p = palette(ui);
    let fill = if glass::skin(ui.ctx()).is_some() {
        p.bg
    } else {
        p.faint
    };
    ui.spacing_mut().item_spacing = vec2(GAP, GAP);
    ui.spacing_mut().interact_size.y = ROW;
    // 六个客户端可以一次看完；长目录仍由下拉菜单内部滚动。
    ui.spacing_mut().combo_height = 6. * (ROW + GAP);
    let v = ui.visuals_mut();
    v.text_edit_bg_color = Some(fill);
    v.widgets.inactive.weak_bg_fill = fill;
    v.widgets.inactive.bg_stroke = Stroke::new(0.8_f32, p.border.gamma_multiply(0.6));
    v.widgets.open.bg_stroke = Stroke::new(1_f32, p.accent);
    v.widgets.open.fg_stroke.color = p.text;
}

// 让下拉框只使用自己的列宽，超长分组、模型与密钥名称不挤占相邻控件。
fn select_field(
    ui: &mut Ui,
    label: &str,
    value: &mut String,
    options: &[(String, String)],
    placeholder: &str,
    width: f32,
) -> bool {
    ui.allocate_ui_with_layout(
        vec2(width, ROW),
        Layout::left_to_right(Align::Center),
        |ui| select_width(ui, label, value, options, placeholder, width),
    )
    .inner
}

// 截短只影响显示。若中间省略后仍有同名项，给这些项补上目录序号。
fn model_labels(ui: &Ui, models: &[String], width: f32, font: FontId) -> Vec<Arc<egui::Galley>> {
    let layout = |name: &str, w| {
        connection::Source::plain(name).layout(ui, w, font.clone(), Color32::PLACEHOLDER)
    };
    let labels: Vec<_> = models.iter().map(|name| layout(name, width)).collect();
    let mut seen = HashSet::new();
    let mut same = HashSet::new();
    for label in &labels {
        if !seen.insert(label.text()) {
            same.insert(label.text());
        }
    }
    if same.is_empty() {
        return labels;
    }
    labels
        .iter()
        .enumerate()
        .map(|(i, label)| {
            if !same.contains(label.text()) {
                return label.clone();
            }
            let suffix = format!("  #{}", i + 1);
            let reserve = layout(&suffix, width).size().x + 1.;
            let name = layout(&models[i], width - reserve);
            layout(&format!("{}{suffix}", name.text()), width)
        })
        .collect()
}

// 两种文案留出同样的空间，合并后不让鼠标落在别的按钮上。
fn bulk_add(ui: &mut Ui, models: &[String], sources: &[String]) -> bool {
    let known: HashSet<_> = models.iter().map(|model| model.trim()).collect();
    let missing = sources.iter().any(|model| !known.contains(model.trim()));
    let label = "加入分组全部模型";
    let slot = ui
        .painter()
        .layout_no_wrap(label.into(), FontId::proportional(12.5), palette(ui).text)
        .size()
        .x
        + 12.;
    ui.allocate_ui_with_layout(
        vec2(slot, 28.),
        Layout::right_to_left(Align::Center),
        |ui| {
            ui.set_min_width(slot);
            if missing {
                action(ui, None, label, Tone::Plain).clicked()
            } else {
                ui.add_enabled_ui(false, |ui| {
                    action(ui, Some(Icon::Check), "已全部加入", Tone::Plain)
                })
                .inner
                .on_disabled_hover_text("此分组的可用模型都已在列表中。");
                false
            }
        },
    )
    .inner
}

fn model_menu(ui: &mut Ui, state: &mut Editor) {
    ComboBox::from_id_salt("已发现模型")
        .width(108.)
        .truncate()
        .icon(combo_indicator)
        .selected_text("选择模型")
        .show_ui(ui, |ui| {
            let font = egui::TextStyle::Button.resolve(ui.style());
            let text_width = state
                .models
                .iter()
                .map(|name| {
                    ui.painter()
                        .layout_no_wrap(name.clone(), font.clone(), Color32::PLACEHOLDER)
                        .size()
                        .x
                })
                .fold(0_f32, f32::max);
            let margin = ui.spacing().menu_margin.sum().x;
            let pad = 2. * ui.spacing().button_padding.x + 2.;
            let width = (text_width + pad + margin).clamp(155., 270.) - margin;
            ui.set_width(width);
            let labels = model_labels(ui, &state.models, width - pad, font);
            for (name, label) in state.models.iter().zip(labels) {
                if ui
                    .selectable_label(state.model.trim() == name.trim(), label.text())
                    .on_hover_text(name)
                    .clicked()
                {
                    state.model.clone_from(name);
                }
            }
        });
}

enum ModelAction {
    Select(usize),
    Remove(usize),
}

// 一项作为整体换行，但只登记两个互不重叠的控件。选中前后保留相同宽度，
// 不让勾和移除按钮改变相邻项的位置。事件使用完整 ID 和原下标，不匹配省略文字。
fn model_item(
    ui: &mut Ui,
    index: usize,
    name: &str,
    text: Arc<egui::Galley>,
    current: bool,
) -> Option<ModelAction> {
    let p = palette(ui);
    let id = ui.make_persistent_id(("可用模型", name, index));
    let (_, all) = ui.allocate_space(vec2(text.size().x + MODEL_PAD, 28.));
    let end = Rect::from_min_max(all.right_top() - vec2(MODEL_END, 0.), all.max);
    let title = Rect::from_min_max(all.min, end.left_bottom() - vec2(2., 0.));
    let select = ui
        .interact(title, id.with("选为默认"), Sense::click())
        .on_hover_cursor(egui::CursorIcon::PointingHand);
    select.widget_info(|| {
        egui::WidgetInfo::selected(
            egui::WidgetType::RadioButton,
            select.enabled(),
            current,
            name,
        )
    });
    let control = if current {
        ui.interact(end, id.with("默认标记"), Sense::hover())
    } else {
        let r = ui
            .interact(end, id.with("移除"), Sense::click())
            .on_hover_cursor(egui::CursorIcon::PointingHand);
        r.widget_info(|| {
            egui::WidgetInfo::labeled(
                egui::WidgetType::Button,
                r.enabled(),
                format!("移除 {name}"),
            )
        });
        r
    };
    let radius = glass::skin(ui.ctx()).map_or(7., |s| s.control_radius());
    if current {
        ui.painter().rect_filled(all, radius, wash(ui));
    } else if select.hovered() {
        ui.painter().rect_filled(title, radius, p.faint);
    }
    let ink = if current || select.hovered() {
        accent(ui)
    } else {
        p.text
    };
    centered_line(ui, title.left_center() + vec2(7., 0.), text, ink);
    if current {
        draw_icon(ui, end.center(), 15., Icon::Check, ink);
    } else {
        let hover = control.hovered();
        if hover {
            ui.painter()
                .rect_filled(end, radius, p.bad.gamma_multiply(0.1));
        }
        ui.painter().text(
            end.center(),
            Align2::CENTER_CENTER,
            "×",
            FontId::proportional(16.),
            if hover { p.bad } else { p.muted },
        );
    }
    for r in [&select, &control] {
        if r.gained_focus() {
            r.scroll_to_me(None);
        }
        if r.has_focus() {
            ui.painter().rect_stroke(
                r.rect,
                radius,
                Stroke::new(1_f32, p.accent),
                egui::StrokeKind::Inside,
            );
        }
    }
    if current {
        let tip = format!("{name}\n当前默认模型，请先切换默认模型再移除。");
        select.on_hover_text(&tip);
        control.on_hover_text(tip);
        return None;
    }
    let select = select.on_hover_text(format!("{name}\n设为默认模型"));
    let control = control.on_hover_text(format!("{name}\n从可用模型中移除"));
    // 排除 egui 的外围吸附点击，仍允许聚焦后的 Enter 和空格触发。
    if control.clicked()
        && (!control.clicked_by(egui::PointerButton::Primary)
            || control
                .interact_pointer_pos()
                .is_some_and(|at| end.contains(at)))
    {
        Some(ModelAction::Remove(index))
    } else if select.clicked() {
        Some(ModelAction::Select(index))
    } else {
        None
    }
}

const MODEL_END: f32 = 26.;
const MODEL_PAD: f32 = MODEL_END + 16.;

fn model_list(ui: &mut Ui, state: &mut Editor) {
    ui.horizontal(|ui| {
        ui.add_space(LABEL + GAP - 7.);
        let width = ui.available_width() - MODEL_PAD;
        let labels = model_labels(ui, &state.models, width, FontId::proportional(12.5));
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing = vec2(5., 3.);
            ui.spacing_mut().interact_size.y = 28.;
            let mut change = None;
            for (index, (name, text)) in state.models.iter().zip(labels).enumerate() {
                let current = state.model.trim() == name.trim();
                if let Some(action) = model_item(ui, index, name, text, current) {
                    change = Some(action);
                }
            }
            match change {
                Some(ModelAction::Select(i)) => state.model.clone_from(&state.models[i]),
                Some(ModelAction::Remove(i)) => {
                    state.models.remove(i);
                }
                None => {}
            }
        });
    });
}

fn choose_group(app: &mut Studio, ui: &mut Ui, state: &mut Editor, groups: &Value, auth: &Value) {
    let new = state.id.is_empty();
    let mut options = vec![("".to_string(), "自定义供应商".into())];
    let mut entries = arr(&groups["groups"])
        .iter()
        .filter(|g| {
            g["protocol"].is_string()
                && !arr(&g["supportedAppTypes"]).is_empty()
                && !groups::group_blocked(g, auth)
                && (new || groups::group_supports(g, &state.app))
        })
        .collect::<Vec<_>>();
    entries.sort_by_key(|g| !groups::group_supports(g, &state.app));
    for g in &entries {
        let Some(id) = g["id"].as_i64() else { continue };
        let cost = groups::catalog::sale_rate(g)
            .or_else(|| g["rate_multiplier"].as_f64())
            .map(|r| format!(" · {r}×"))
            .unwrap_or_default();
        let suffix = if groups::group_supports(g, &state.app) {
            String::new()
        } else {
            format!(" · {}", app_name(supported(g)))
        };
        options.push((id.to_string(), format!("{}{cost}{suffix}", s(g, "name"))));
    }
    fn supported(g: &Value) -> &str {
        g["supportedAppTypes"][0].as_str().unwrap_or_default()
    }
    let mut group_id = state.group.map(|i| i.to_string()).unwrap_or_default();
    if !group_id.is_empty() && !options.iter().any(|(k, _)| k == &group_id) {
        options.insert(
            1,
            (
                group_id.clone(),
                format!(
                    "{} · #{group_id}",
                    if state.last_label.is_empty() {
                        "已保留的分组"
                    } else {
                        &state.last_label
                    }
                ),
            ),
        );
    }
    row(ui, "配置来源", |ui| {
        let width = ui.available_width() - 34. - GAP;
        // 给最长的客户端名留足位置，分组使用剩余宽度。
        let client_width = 174.;
        let group_width = if new {
            width - client_width - 44. - 2. * GAP
        } else {
            width
        };
        if select_field(
            ui,
            "供应商分组",
            &mut group_id,
            &options,
            "选择分组",
            group_width,
        ) {
            let group = group_id
                .parse::<i64>()
                .ok()
                .and_then(|id| entries.iter().find(|g| g["id"] == id).copied());
            state.pick_source(group, auth["authenticated"] == true);
        }
        if new {
            let group = entries
                .iter()
                .find(|g| state.group.is_some_and(|id| g["id"] == id))
                .copied();
            let clients = APPS
                .iter()
                .filter(|client| group.is_none_or(|g| groups::group_supports(g, client)))
                .map(|client| ((*client).to_owned(), app_name(client).to_owned()))
                .collect::<Vec<_>>();
            let client = ui.label(RichText::new("客户端").color(palette(ui).secondary()));
            ui.add_space((44. - client.rect.width()).max(0.));
            if select_field(
                ui,
                "目标客户端",
                &mut state.app,
                &clients,
                "选择客户端",
                ui.available_width() - 34. - GAP,
            ) {
                if let Some(g) = group {
                    state.group = None;
                    state.pick_source(Some(g), auth["authenticated"] == true);
                } else {
                    state.protocol = protocol_for(&state.app).into();
                    state.fast = None;
                    state.key.clear();
                }
            }
        }
        if grouped_icon(ui, Icon::Refresh, "重新获取分组和可用密钥").clicked() {
            app.invalidate("groups");
            app.invalidate("keys");
        }
    });
    if app.error("groups").is_some() {
        hint(ui, "未能读取分组目录，可以继续使用自定义服务。");
    }
    if state.group_changed() && !new {
        ui.colored_label(
            palette(ui).warn,
            "将更新这条供应商的分组、模型及密钥，保留已有路由引用。请确认目标模型仍然可用。",
        );
    }
}

impl Studio {
    fn credentials(&mut self, ui: &mut Ui, state: &mut Editor, logged: bool, changed: bool) {
        let new = state.id.is_empty();
        let before = state.binding.clone();
        if let Some(group) = state.group.filter(|_| logged) {
            self.load_with("keys", "/api/phuket/keys", json!({"page":1,"pageSize":50}));
            let keys = self.data("keys");
            let mut options = vec![(
                "".to_string(),
                if !new && !changed {
                    "保留原密钥 / 手动填写".to_owned()
                } else {
                    "手动填写密钥".to_owned()
                },
            )];
            for v in arr(&keys["items"])
                .iter()
                .filter(|k| k["group_id"] == group && k["status"] == "active")
            {
                options.push((
                    display(&v["id"]),
                    format!("{} · {}", s(v, "name"), s(v, "key_display")),
                ));
            }
            if state.binding == "auto" && (!keys.is_null() || self.error("keys").is_some()) {
                state.binding = options.get(1).map(|(id, _)| id.clone()).unwrap_or_default();
            }
            options.push(("new".into(), "新建同组密钥".into()));
            if state.binding == "auto" {
                hint(ui, "正在读取此分组已有的密钥…");
            } else {
                row(ui, "密钥来源", |ui| {
                    if select_field(
                        ui,
                        "供应商密钥",
                        &mut state.binding,
                        &options,
                        "选择密钥",
                        ui.available_width(),
                    ) {
                        state.key.clear();
                    }
                });
            }
            if state.binding == "new" {
                hint(ui, "保存时将在当前账号下新建一把同名密钥。");
            }
            if self.error("keys").is_some() {
                self.feedback(ui, "keys");
            }
            if state.binding != before
                && crate::cloud::newapi::catalog::is_group_id(group)
                && let Some(g) = arr(&self.data("groups")["groups"])
                    .iter()
                    .find(|g| g["id"] == group)
            {
                let id = state.binding.parse::<i64>().ok();
                let limits = arr(&keys["items"])
                    .iter()
                    .find(|k| id.is_some_and(|n| k["id"] == n) && k["group_id"] == group)
                    .and_then(groups::catalog::key_limits);
                let choices = groups::catalog::scoped_models(g, limits.as_deref());
                if limits.is_some() {
                    state.models.retain(|m| choices.contains(m));
                    if state.models.is_empty() {
                        state.models.clone_from(&choices);
                    }
                    if !choices.contains(&state.model) {
                        state.model = crate::cloud::recommended(&state.models, &state.protocol)
                            .unwrap_or_default();
                    }
                    if state.app == "claude" {
                        state.claude = crate::cloud::claude_map(&state.models);
                    }
                }
            }
        } else {
            state.binding.clear();
        }

        if state.binding.is_empty() {
            let placeholder = if changed || new {
                "请输入与服务地址匹配的密钥".to_owned()
            } else {
                format!("留空保留已保存的密钥  {}", state.masked)
            };
            row(ui, "API 密钥", |ui| {
                field(
                    ui,
                    "API 密钥",
                    &mut state.key,
                    &placeholder,
                    ui.available_width(),
                    true,
                );
            });
            if !new && changed {
                ui.colored_label(
                    palette(ui).warn,
                    "服务地址或分组已变化，请选择或填写对应的新密钥。",
                );
            }
        }
    }

    fn model_fields(&mut self, ui: &mut Ui, state: &mut Editor, groups: &Value, changed: bool) {
        let new = state.id.is_empty();
        let panel = state
            .group
            .is_some_and(crate::cloud::newapi::catalog::is_group_id);
        let selected = state.binding.parse::<i64>().ok();
        let limits = arr(&self.data("keys")["items"])
            .iter()
            .find(|k| {
                selected.is_some_and(|i| k["id"] == i)
                    && state.group.is_some_and(|g| k["group_id"] == g)
            })
            .and_then(groups::catalog::key_limits);
        let saved = !new && !changed;
        let source_models = arr(&groups["groups"])
            .iter()
            .find(|g| state.group.is_some_and(|id| g["id"] == id))
            .filter(|_| !panel || !saved || !state.binding.is_empty())
            .map(|g| groups::catalog::scoped_models(g, limits.as_deref()))
            .unwrap_or_default();
        let fetch = "编辑器.刷新模型";
        if let Some(Ok(reply)) = self.take_result(fetch) {
            let updated = arr(&reply["providers"])
                .iter()
                .find(|p| p["id"] == state.id);
            if let Some(updated) = updated
                && saved
            {
                let before = state.models.len();
                if panel {
                    let listed = arr(&updated["availableModels"])
                        .iter()
                        .filter_map(Value::as_str)
                        .filter(|name| {
                            limits
                                .as_ref()
                                .is_none_or(|list| list.iter().any(|n| n == name))
                        })
                        .map(str::to_owned);
                    state.merge_models(listed);
                } else {
                    state.merge_models(
                        crate::api::model_names(updated)
                            .into_iter()
                            .chain(source_models.iter().cloned()),
                    );
                }
                self.notice(format!(
                    "当前有 {} 个模型，新增 {} 个。",
                    state.models.len(),
                    state.models.len() - before
                ));
                if !arr(&reply["errors"]).is_empty() {
                    self.warn("部分模型目录未能刷新，已保留本地列表。");
                }
            }
        }
        if let Some(Ok(reply)) = self.take_result("编辑器.刷新分组") {
            if let Some(g) = arr(&reply["groups"])
                .iter()
                .find(|g| state.group.is_some_and(|id| g["id"] == id))
            {
                state.merge_models(groups::catalog::scoped_models(g, limits.as_deref()));
            }
            self.put("groups", reply);
        }

        row(ui, "默认模型", |ui| {
            let has_choices = !state.models.is_empty();
            let w = ui.available_width() - GAP - 72. - if has_choices { 108. + GAP } else { 0. };
            field(
                ui,
                "默认模型",
                &mut state.model,
                "输入模型 ID 或留空跟随客户端",
                w,
                false,
            );
            // 两种输入方式共用同一个默认模型，不再将同一 ID 连续显示两遍。
            if has_choices {
                model_menu(ui, state);
            }
            right(ui, |ui| {
                let model = state.model.trim();
                let can_add =
                    !model.is_empty() && !state.models.iter().any(|name| name.trim() == model);
                let add = ui
                    .add_enabled_ui(can_add, |ui| action(ui, None, "加入列表", Tone::Neutral))
                    .inner;
                if add
                    .on_disabled_hover_text(if model.is_empty() {
                        "请先输入模型 ID"
                    } else {
                        "模型已在列表中"
                    })
                    .clicked()
                {
                    state.models.push(model.to_owned());
                }
            });
        });
        if !state.models.is_empty() || saved || state.group.is_some() {
            ui.horizontal(|ui| {
                ui.add_space(LABEL + GAP - 6.);
                if !state.models.is_empty()
                    && disclosure(
                        ui,
                        &format!("可用模型 · {}", state.models.len()),
                        state.models_open,
                    )
                    .clicked()
                {
                    state.models_open = !state.models_open;
                }
                if saved || state.group.is_some() {
                    right(ui, |ui| {
                        if !source_models.is_empty() && bulk_add(ui, &state.models, &source_models)
                        {
                            state.merge_models(source_models);
                        }
                        if ui
                            .add_enabled_ui(
                                !self.busy(fetch) && !self.busy("编辑器.刷新分组"),
                                |ui| action(ui, Some(Icon::Refresh), "刷新模型", Tone::Plain),
                            )
                            .inner
                            .clicked()
                        {
                            if saved {
                                self.action(
                                    fetch,
                                    "POST",
                                    "/api/providers/refresh-models",
                                    json!({"providerId":state.id}),
                                    "",
                                    &["providers", "overview"],
                                );
                            } else {
                                self.request(
                                    "编辑器.刷新分组",
                                    "GET",
                                    "/api/phuket/groups",
                                    json!({}),
                                );
                            }
                        }
                    });
                }
            });
            if state.models_open && !state.models.is_empty() {
                model_list(ui, state);
            }
        }
        self.feedback(ui, fetch);
        self.feedback(ui, "编辑器.刷新分组");
    }

    fn behavior(&self, ui: &mut Ui, state: &mut Editor) {
        line(ui);
        if state.app == "claude" {
            ui.horizontal(|ui| {
                ui.label(RichText::new("Claude 模型映射").font(heading(13.5)));
                if action(ui, Some(Icon::Wand), "自动匹配全部", Tone::Plain).clicked() {
                    state.claude = crate::cloud::claude_map(&state.models);
                }
            });
            let mut options = vec![("".into(), "不改动".into())];
            options.extend(state.models.iter().map(|name| (name.clone(), name.clone())));
            for pair in [
                [("defaultModel", "默认"), ("opus", "Opus")],
                [("sonnet", "Sonnet"), ("haiku", "Haiku")],
            ] {
                row(ui, "", |ui| {
                    let w = (ui.available_width() - GAP * 3. - LABEL * 2.) * 0.5;
                    for (key, label) in pair {
                        let r = ui.label(RichText::new(label).color(palette(ui).secondary()));
                        ui.add_space((LABEL - r.rect.width()).max(0.));
                        let mut selected = s(&state.claude, key).to_owned();
                        if select_field(ui, key, &mut selected, &options, "不改动", w) {
                            if selected.is_empty() {
                                if let Some(o) = state.claude.as_object_mut() {
                                    o.remove(key);
                                }
                            } else {
                                state.claude[key] = selected.into();
                            }
                        }
                    }
                });
            }
        }
        if state.app == "codex" {
            row(ui, "请求速度", |ui| {
                let mut local = state.fast.is_some();
                if toggle(ui, &mut local, "单独设置该供应商速度") {
                    state.fast = local.then(|| (*self.data("fast")).clone());
                }
                if let Some(f) = state.fast.as_mut() {
                    let mut mode = s(f, "speedMode").to_owned();
                    for (k, label) in [
                        ("standard", "标准速度"),
                        ("fast", "Fast"),
                        ("ultrafast", "UltraFast"),
                    ] {
                        if ui.radio_value(&mut mode, k.to_owned(), label).changed() {
                            f["speedMode"] = json!(mode);
                        }
                    }
                }
            });
        }
        row(ui, "备用线路", |ui| {
            toggle(ui, &mut state.backup, "参与故障转移");
            ui.add_space(16.);
            ui.label("优先级");
            ui.add(egui::DragValue::new(&mut state.priority).range(-10000..=10000));
            hint(ui, "数值越小越优先");
        });
    }

    fn editor_fields(&mut self, ui: &mut Ui, state: &mut Editor, groups: &Value, auth: &Value) {
        appearance(ui);
        choose_group(self, ui, state, groups, auth);
        input_row(ui, "显示名称", &mut state.name, "例如：日常开发");
        if state.app == "deepseek-harness" && state.group.is_none() {
            let items = ["openai-responses", "anthropic-messages", "gemini-native"]
                .into_iter()
                .map(|v| (v.into(), protocol_name(v).into()))
                .collect::<Vec<_>>();
            row(ui, "协议类型", |ui| {
                select_field(
                    ui,
                    "协议类型",
                    &mut state.protocol,
                    &items,
                    "选择协议",
                    ui.available_width(),
                );
            });
        }
        let placeholder = if state.protocol == "openai-responses" {
            "https://example.com/v1"
        } else {
            "https://example.com"
        };
        row(ui, "服务地址", |ui| {
            ui.add_enabled_ui(state.group.is_none(), |ui| {
                field(
                    ui,
                    "服务地址",
                    &mut state.base,
                    placeholder,
                    ui.available_width(),
                    false,
                );
            });
        });
        let changed = state.address_changed() || state.group_changed();
        self.credentials(ui, state, auth["authenticated"] == true, changed);
        self.model_fields(ui, state, groups, changed);
        input_row(ui, "备注", &mut state.notes, "可选");
        self.behavior(ui, state);
    }

    fn confirm_leave(&mut self, ctx: &egui::Context, mut state: Editor, reason: Leave) {
        let (title, body, discard) = match reason {
            Leave::Browse => (
                "要离开这份配置吗？",
                "前往分组广场会丢弃尚未保存的内容。只想更换分组，可以返回表单，在「配置来源」中选择。",
                "放弃并前往",
            ),
            Leave::Dismiss => (
                "要放弃未保存的修改吗？",
                "继续填写会保留当前输入。放弃后无法恢复本次修改。",
                "放弃并关闭",
            ),
        };
        let mut leave = false;
        let mut stay = false;
        // 只移动原编辑状态。确认页不绘制表单、字段值或密钥，也不创建可提交的副本。
        let modal = egui::Modal::new(Id::new(title)).show(ctx, |ui| {
            ui.set_width((ctx.content_rect().width() - 80.).clamp(230., 355.));
            ui.label(RichText::new(title).font(heading(16.)));
            hint(ui, body);
            ui.add_space(6.);
            right(ui, |ui| {
                stay = primary(ui, "继续填写").clicked();
                leave = danger(ui, discard).clicked();
            });
        });
        if stay || modal.should_close() {
            state.leaving = None;
        } else if leave {
            if reason == Leave::Browse {
                self.goto(Page::Groups);
            }
            return;
        }
        self.providers.editor = Some(state);
    }

    pub(super) fn show_editor(&mut self, ctx: &egui::Context) {
        let Some(mut state) = self.providers.editor.take() else {
            return;
        };
        if let Some(reason) = state.leaving {
            self.confirm_leave(ctx, state, reason);
            return;
        }
        let mut keep = true;
        let mut close_requested = false;
        let new = state.id.is_empty();
        let auth = self.data("auth");
        let logged = auth["authenticated"] == true;
        self.load("groups", "/api/phuket/groups");
        let groups = self.data("groups");
        let frame = Frame::popup(&ctx.style()).inner_margin(Margin::symmetric(20, 16));
        let modal = egui::Modal::new(Id::new("供应商编辑器"))
            .frame(frame)
            .show(ctx, |ui| {
                let p = palette(ui);
                ui.set_width((ctx.content_rect().width() - 80.).min(584.));
                ui.spacing_mut().item_spacing = vec2(9., 12.);
                ui.horizontal(|ui| {
                    let (mark, _) = ui.allocate_exact_size(vec2(22., 22.), Sense::hover());
                    client_mark(ui, mark.center(), 22., &state.app);
                    ui.label(
                        RichText::new(if new {
                            "添加配置"
                        } else {
                            "编辑供应商"
                        })
                        .font(heading(17.))
                        .color(p.text),
                    );
                    if new {
                        hint(ui, protocol_name(&state.protocol));
                    } else {
                        hint(
                            ui,
                            &format!(
                                "{}  ·  {}",
                                app_name(&state.app),
                                protocol_name(&state.protocol)
                            ),
                        );
                    }
                    right(ui, |ui| {
                        close_requested = action(ui, None, "关闭", Tone::Plain)
                            .on_hover_text("关闭表单，有修改时先确认")
                            .clicked();
                        if new
                            && ui
                                .add_enabled_ui(!self.busy("保存供应商"), |ui| {
                                    action(ui, Some(Icon::Folder), "浏览分组广场", Tone::Neutral)
                                })
                                .inner
                                .on_hover_text(
                                    "查看全部价格和模型。要直接在此填写，请选下方的配置来源。",
                                )
                                .clicked()
                        {
                            if state.has_draft() {
                                state.leaving = Some(Leave::Browse);
                                state.search_hint = None;
                            } else {
                                keep = false;
                                self.goto(Page::Groups);
                            }
                        }
                    });
                });
                line(ui);
                // 额外模型和映射只占用正文。首开回到第一行，编辑过程中保留当前滚动位置。
                let cap = (ctx.content_rect().height() - 174.).clamp(140., 570.);
                let mut scroll = ScrollArea::vertical()
                    .max_height(cap)
                    .min_scrolled_height(120.)
                    .auto_shrink([false, true])
                    .id_salt("供应商字段");
                if state.newly_opened {
                    scroll = scroll.vertical_scroll_offset(0.);
                    state.newly_opened = false;
                }
                ui.spacing_mut().scroll = egui::style::ScrollStyle::solid();
                ui.spacing_mut().scroll.bar_width = 5.;
                ui.spacing_mut().scroll.bar_inner_margin = 8.;
                ui.spacing_mut().scroll.foreground_color = true;
                let body = scroll.show(ui, |ui| {
                    ui.set_min_width(ui.available_width());
                    self.editor_fields(ui, &mut state, &groups, &auth);
                });
                line(ui);
                ui.horizontal(|ui| {
                    let more =
                        body.state.offset.y + body.inner_rect.height() + 2. < body.content_size.y;
                    let group = arr(&groups["groups"])
                        .iter()
                        .find(|g| state.group.is_some_and(|id| g["id"] == id));
                    let issue = if self.busy("编辑器.刷新模型") || self.busy("编辑器.刷新分组")
                    {
                        Some("正在刷新模型…")
                    } else {
                        state.save_issue(group, logged)
                    };
                    let search_tip = state
                        .search_hint
                        .and_then(|when| Duration::from_secs(3).checked_sub(when.elapsed()));
                    if let Some(remaining) = search_tip {
                        ui.ctx().request_repaint_after(remaining);
                    }
                    if self.busy("保存供应商") {
                        self.feedback(ui, "保存供应商");
                    } else if let Some(err) = self.error("保存供应商") {
                        ui.add_sized(
                            vec2((ui.available_width() - 215.).max(32.), 32.),
                            Label::new(RichText::new(&err).color(p.bad)).truncate(),
                        )
                        .on_hover_text(err);
                    } else if search_tip.is_some() || more || issue.is_some() {
                        let message = match (search_tip, more, issue) {
                            (Some(_), _, _) => "请先保存或关闭表单，再使用快速查找".into(),
                            (_, true, Some(reason)) => format!("{reason}  ·  下方还有选项"),
                            (_, true, None) => "向下滚动查看更多选项".into(),
                            (_, _, Some(reason)) => reason.to_owned(),
                            _ => String::new(),
                        };
                        let room = (ui.available_width() - 215.).max(32.);
                        ui.allocate_ui_with_layout(
                            vec2(room, 32.),
                            Layout::left_to_right(Align::Center),
                            |ui| {
                                ui.set_width(room);
                                ui.add(
                                    Label::new(RichText::new(&message).color(p.muted).size(12.))
                                        .truncate(),
                                )
                                .on_hover_text(&message);
                            },
                        );
                    }
                    right(ui, |ui| {
                        let valid = issue.is_none();
                        let label = if state.binding == "new" {
                            "新建密钥并保存"
                        } else {
                            "保存配置"
                        };
                        if ui
                            .add_enabled_ui(valid && !self.busy("保存供应商"), |ui| {
                                primary(ui, label)
                            })
                            .inner
                            .clicked()
                        {
                            let params = state.form(group);
                            let path = if new {
                                "/api/providers".into()
                            } else {
                                format!("/api/providers/{}", state.id)
                            };
                            self.action(
                                "保存供应商",
                                if new { "POST" } else { "PUT" },
                                &path,
                                params,
                                "已保存供应商配置。",
                                &["overview", "providers", "keys", "usage", "routes"],
                            );
                            state.key.clear();
                        }

                        let cancel = if state.has_draft() {
                            "放弃修改"
                        } else {
                            "取消"
                        };
                        if action(ui, None, cancel, Tone::Neutral).clicked() {
                            keep = false;
                        }
                    });
                });
            });
        if !keep {
            return;
        }
        // 顶部关闭、Esc、遮罩走同一保留确认。只有底部的明确放弃按钮直接退出。
        if state.leaving.is_none()
            && (close_requested || !modal.any_popup_open && modal.should_close())
        {
            if !state.has_draft() {
                return;
            }
            state.leaving = Some(Leave::Dismiss);
            state.search_hint = None;
        }
        self.providers.editor = Some(state);
    }
}
