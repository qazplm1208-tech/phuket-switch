//! 常用档位直接切换，自定义数字、压缩阈值和撤销放在同一展开区。
use super::*;

const PRESETS: [(u64, &str, f32); 6] = [
    (0, "跟随默认", 69.),
    (200_000, "200K", 47.),
    (272_000, "272K", 47.),
    (500_000, "500K", 47.),
    (1_000_000, "1M", 34.),
    (1_050_000, "1.05M", 52.),
];

fn stored(fast: &Value) -> (String, String) {
    let field = |key: &str| {
        fast[key]
            .as_u64()
            .map(|n| n.to_string())
            .unwrap_or_default()
    };
    (
        field("codexContextWindow"),
        field("codexAutoCompactTokenLimit"),
    )
}
fn preset(fields: &(String, String)) -> Option<u64> {
    if fields.0.trim().is_empty() {
        return Some(0);
    }
    let window = fields.0.trim().parse::<u64>().ok()?;
    PRESETS
        .iter()
        .any(|(key, _, _)| *key != 0 && *key == window)
        .then_some(window)
}

fn choices(ui: &mut Ui, fields: &mut (String, String)) -> bool {
    let mut changed = false;
    let p = palette(ui);
    let selected = preset(fields);
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing = vec2(1., 2.);
        ui.spacing_mut().interact_size.y = 28.;
        for (key, label, width) in PRESETS {
            let on = selected == Some(key);
            let (rect, r) = ui.allocate_exact_size(vec2(width, 28.), Sense::click());
            let r = r.on_hover_cursor(egui::CursorIcon::PointingHand);
            r.widget_info(|| {
                egui::WidgetInfo::selected(egui::WidgetType::RadioButton, r.enabled(), on, label)
            });
            let radius = glass::skin(ui.ctx()).map_or(7., |s| s.control_radius());
            if on || r.hovered() || r.has_focus() {
                ui.painter()
                    .rect_filled(rect, radius, if on { wash(ui) } else { p.faint });
            }
            if r.has_focus() {
                ui.painter().rect_stroke(
                    rect,
                    radius,
                    Stroke::new(1_f32, p.accent),
                    egui::StrokeKind::Inside,
                );
            }
            ui.painter().text(
                rect.center(),
                Align2::CENTER_CENTER,
                label,
                if on {
                    heading(12.)
                } else {
                    FontId::proportional(12.)
                },
                if on { accent(ui) } else { p.secondary() },
            );
            if r.clicked() {
                fields.0 = if key == 0 {
                    String::new()
                } else {
                    key.to_string()
                };
                fields.1.clear();
                changed = true;
            }
            if !fields.1.is_empty() {
                r.on_hover_text("选择预设后，自动压缩阈值将恢复默认。");
            }
        }
    });
    changed
}

fn custom(ui: &mut Ui, fields: &mut (String, String), dirty: bool) -> (bool, bool) {
    let mut changed = false;
    let mut undo = false;
    let p = palette(ui);
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing = vec2(7., 4.);
        for (text, value, hint) in [
            ("上下文窗口", &mut fields.0, "留空跟随模型默认"),
            ("自动压缩阈值", &mut fields.1, "留空默认约 90%"),
        ] {
            ui.label(RichText::new(text).size(12.).color(p.secondary()))
                .on_hover_text("单位：tokens");
            changed |= ui
                .add(
                    TextEdit::singleline(value)
                        .hint_text(hint)
                        .font(FontId::proportional(12.))
                        .margin(Margin::symmetric(8, 5))
                        .desired_width(109.),
                )
                .changed();
        }
        if let Ok(window) = fields.0.trim().parse::<u64>()
            && action(ui, None, "设为 90%", Tone::Plain).clicked()
        {
            fields.1 = (window.saturating_mul(9) / 10).to_string();
            changed = true;
        }
        if dirty {
            undo = action(ui, None, "撤销修改", Tone::Link).clicked();
        }
    });
    (changed, undo)
}

pub(super) fn context_bar(app: &mut Studio, ui: &mut Ui, can_write: bool) {
    let fast = app.data("fast");
    let original = stored(&fast);
    let mut fields = app
        .providers
        .context
        .clone()
        .unwrap_or_else(|| original.clone());
    let p = palette(ui);
    let busy = app.busy("保存上下文");
    let mut submit = false;
    let mut changed = false;
    let mut undo = false;
    let explanation = if can_write {
        "同步写入 ~/.codex/config.toml（model_context_window / model_auto_compact_token_limit）与模型目录，重启 Codex 生效。"
    } else {
        "保存为本地偏好，启用并同步 Codex 供应商后生效。"
    };
    sheet(ui, Margin::symmetric(12, if compact(ui) { 5 } else { 7 })).show(ui, |ui| {
        ui.set_min_width(ui.available_width());
        ui.spacing_mut().item_spacing = vec2(6., 5.);
        ui.spacing_mut().interact_size.y = 28.;
        let wide = ui.available_width() >= 626.;
        let mut expanded = app.providers.context_expanded.unwrap_or_else(|| {
            app.providers.context.is_some() || !fields.1.is_empty() || preset(&fields).is_none()
        });
        ui.horizontal_wrapped(|ui| {
            ui.label(
                RichText::new("Codex 上下文")
                    .font(heading(13.))
                    .color(p.text),
            )
            .on_hover_text(explanation);
            if wide {
                let mut strip = ui.new_child(
                    egui::UiBuilder::new()
                        .id_salt("常用上下文")
                        .max_rect(Rect::from_min_size(ui.cursor().left_top(), vec2(304., 28.)))
                        .layout(Layout::top_down(Align::Min)),
                );
                changed = choices(&mut strip, &mut fields);
                ui.advance_cursor_after_rect(strip.min_rect());
            }
            if changed {
                expanded = fields != original;
                app.providers.context_expanded = None;
            }
            let custom = if expanded {
                "自定义  ∧"
            } else {
                "自定义  ∨"
            };
            if action(
                ui,
                None,
                custom,
                if expanded { Tone::Link } else { Tone::Plain },
            )
            .clicked()
            {
                expanded = !expanded;
                app.providers.context_expanded = Some(expanded);
            }
            right(ui, |ui| {
                let label = if can_write {
                    "保存并同步到 Codex"
                } else {
                    "保存偏好"
                };
                let sync = ui
                    .add_enabled_ui(!busy, |ui| {
                        action(
                            ui,
                            None,
                            label,
                            if fields == original {
                                Tone::Link
                            } else {
                                Tone::Soft
                            },
                        )
                    })
                    .inner;
                submit = sync.on_hover_text(explanation).clicked();
                if !expanded && fields != original && ui.available_width() > 66. {
                    undo = action(ui, None, "撤销修改", Tone::Plain).clicked();
                } else if ui.available_width() > 102. && !expanded {
                    ui.label(
                        RichText::new(if can_write {
                            "重启 Codex 生效"
                        } else {
                            "仅保存偏好"
                        })
                        .size(11.5)
                        .color(p.muted),
                    );
                }
            });
        });
        if !wide && choices(ui, &mut fields) {
            changed = true;
            expanded = fields != original;
            app.providers.context_expanded = None;
        }
        if expanded {
            let dirty = fields != original;
            let (edited, revert) = custom(ui, &mut fields, dirty);
            changed |= edited;
            undo |= revert;
        }
    });
    if undo {
        app.providers.reset_context();
        fields = original;
        submit = false;
    } else if changed {
        app.providers.context = (fields != original).then(|| fields.clone());
    }
    if submit {
        let parsed = |x: &str| {
            if x.trim().is_empty() {
                Some(Value::Null)
            } else {
                x.trim().parse::<u64>().ok().map(Value::from)
            }
        };
        if !fast.is_object() || app.busy("fast") {
            app.warn("请等上下文偏好加载完成再保存。");
            return;
        }
        if let Some((window, compact)) = parsed(&fields.0).zip(parsed(&fields.1)) {
            let mut config = (*fast).clone();
            config["codexContextWindow"] = window;
            config["codexAutoCompactTokenLimit"] = compact;
            let payload = json!({"config":config,"applyToCodex":can_write});
            let refresh = &["fast", "settings", "providers", "overview"];
            if can_write && app.data("settings")["backupBeforeSwitch"] != true {
                app.confirm(
                    "同步到 Codex？",
                    "切换前备份已关闭。同步将直接写入 Codex 配置文件和模型目录。",
                    "保存上下文",
                    "PUT",
                    "/api/fast-mode",
                    payload,
                    "已保存上下文设置。",
                    refresh,
                );
            } else {
                app.action(
                    "保存上下文",
                    "PUT",
                    "/api/fast-mode",
                    payload,
                    "已保存上下文设置。",
                    refresh,
                );
            }
        } else {
            app.warn("上下文窗口和自动压缩阈值请填整数，或留空使用默认值。");
        }
    }
    if app.error("保存上下文").is_some() {
        app.feedback(ui, "保存上下文");
    }
}
