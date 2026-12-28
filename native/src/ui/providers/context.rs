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
    let scale = ((ui.available_width() - 8.) / 296.).clamp(0.89, 1.);
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing = vec2(1., 2.);
        ui.spacing_mut().interact_size.y = 28.;
        for (key, label, width) in PRESETS {
            let on = selected == Some(key);
            let (rect, r) = ui.allocate_exact_size(vec2(width * scale, 28.), Sense::click());
            let r = r.on_hover_cursor(egui::CursorIcon::PointingHand);
            r.widget_info(|| {
                egui::WidgetInfo::selected(egui::WidgetType::RadioButton, r.enabled(), on, label)
            });
            let radius = glass::skin(ui.ctx()).map_or(7., |s| s.control_radius());
            if on || r.hovered() || r.has_focus() {
                ui.painter().rect_filled(
                    rect,
                    radius,
                    if on {
                        if glass::skin(ui.ctx()).is_some() {
                            wash(ui)
                        } else {
                            p.soft
                        }
                    } else {
                        p.faint
                    },
                );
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
                if on { p.text } else { p.secondary() },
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
            // 标签和输入框一起换行。超长数字只在输入框内部水平滚动。
            let label = ui.painter().layout_no_wrap(
                text.to_owned(),
                FontId::proportional(12.),
                p.secondary(),
            );
            let label_width = label.size().x;
            let field_width = (ui.available_width() - label_width - 25.).clamp(64., 109.);
            if ui.available_size_before_wrap().x < label_width + field_width + 24. {
                ui.end_row();
            }
            let (rect, r) = ui.allocate_exact_size(vec2(label_width, 25.), Sense::hover());
            centered_line(ui, rect.left_center(), label, p.secondary());
            r.on_hover_text("单位：tokens");
            changed |= ui
                .add(
                    TextEdit::singleline(value)
                        .id_salt(("自定义上下文", text))
                        .background_color(if glass::skin(ui.ctx()).is_some() {
                            p.faint
                        } else {
                            p.panel
                        })
                        .hint_text(hint)
                        .font(FontId::proportional(12.))
                        .margin(Margin::symmetric(8, 5))
                        .clip_text(true)
                        .desired_width(field_width),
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
            undo = action(ui, None, "撤销修改", Tone::Neutral).clicked();
        }
        if ui.available_size_before_wrap().x >= 82. {
            ui.label(RichText::new("单位：tokens").size(11.5).color(p.muted));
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
    let margin = Margin::symmetric(12, if compact(ui) { 5 } else { 7 });
    let controls = |ui: &mut Ui| {
        ui.set_min_width(ui.available_width());
        ui.spacing_mut().item_spacing = vec2(6., 5.);
        ui.spacing_mut().interact_size.y = 28.;
        let width = ui.available_width();
        let wide = width >= 642.;
        let strip_width = if width < 724. { 272. } else { 304. };
        let mut expanded = app
            .providers
            .context_expanded
            .unwrap_or_else(|| !fields.1.is_empty() || preset(&fields).is_none());
        ui.horizontal_wrapped(|ui| {
            let (title, r) = ui.allocate_exact_size(vec2(86., 30.), Sense::hover());
            let small = width < 810.;
            ui.painter().text(
                title.left_center() - vec2(0., if small { 7. } else { 0. }),
                Align2::LEFT_CENTER,
                "Codex 上下文",
                heading(13.),
                p.text,
            );
            if small {
                ui.painter().text(
                    title.left_center() + vec2(0., 8.5),
                    Align2::LEFT_CENTER,
                    if can_write {
                        "重启后生效"
                    } else {
                        "仅保存偏好"
                    },
                    FontId::proportional(10.8),
                    p.muted,
                );
            }
            r.on_hover_text(explanation);
            if wide {
                let mut strip = ui.new_child(
                    egui::UiBuilder::new()
                        .id_salt("常用上下文")
                        .max_rect(Rect::from_min_size(
                            ui.cursor().left_top(),
                            vec2(strip_width, 28.),
                        ))
                        .layout(Layout::top_down(Align::Min)),
                );
                changed = choices(&mut strip, &mut fields);
                ui.advance_cursor_after_rect(strip.min_rect());
            }
            if changed {
                // 常用档位不改变折叠和焦点布局，手动打开的编辑区也不会收起。
                app.providers.context_expanded = Some(expanded);
            }
            if disclosure(ui, "自定义", expanded).clicked() {
                expanded = !expanded;
                app.providers.context_expanded = Some(expanded);
            }
            let needed = if !expanded { 210. } else { 144. };
            if ui.available_size_before_wrap().x < needed {
                ui.end_row();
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
                                Tone::Neutral
                            } else {
                                Tone::Soft
                            },
                        )
                    })
                    .inner;
                submit = sync.on_hover_text(explanation).clicked();
                if !expanded && fields != original && ui.available_width() > 66. {
                    undo = action(ui, None, "撤销修改", Tone::Plain).clicked();
                }
                if !small && ui.available_width() > 102. {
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
            app.providers.context_expanded = Some(expanded);
        }
        if expanded {
            let dirty = fields != original;
            let (edited, revert) = custom(ui, &mut fields, dirty);
            changed |= edited;
            undo |= revert;
        }
    };
    if glass::skin(ui.ctx()).is_some() {
        group(ui, margin, controls);
    } else {
        // 经典模式把上下文当成页内工具行，不再生成第三种外框。
        Frame::new()
            .inner_margin(margin + Margin::same(1))
            .show(ui, controls);
    }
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
