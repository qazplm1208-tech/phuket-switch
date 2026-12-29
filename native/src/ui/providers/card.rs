//! 供应商以名称、模型和操作为主；地址、分组与延迟使用次一级文字。
use super::*;

fn identity(
    ui: &mut Ui,
    row: &Value,
    title: connection::Source<'_>,
    term: &str,
    activated: bool,
    official: bool,
) {
    let p = palette(ui);
    let retained = official && row["isCurrent"] == true;
    let (timing, ink) = if row["lastTestOk"] == false {
        ("测速异常".to_string(), p.bad)
    } else if row["lastLatencyMs"].is_number() {
        (format!("{} ms", display(&row["lastLatencyMs"])), p.good)
    } else {
        ("未测速".to_string(), p.muted)
    };
    let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), 22.), Sense::hover());
    let lag = ui.painter().text(
        rect.right_center(),
        Align2::RIGHT_CENTER,
        &timing,
        FontId::proportional(12.),
        ink,
    );
    let timer = lag.left_center() - vec2(11., 0.);
    draw_icon(ui, timer, 13., Icon::Timer, ink);
    let reserve = if activated || retained { 53. } else { 0. };
    let line = title.matched_layout(
        ui,
        (timer.x - rect.left() - reserve - 15.).max(24.),
        heading(15.),
        p.text,
        term,
    );
    let name = Rect::from_min_size(rect.min, vec2(line.size().x, 22.));
    centered_line(ui, rect.left_center(), line, p.text);
    ui.interact(name, ui.id().with("来源名称"), Sense::hover())
        .on_hover_text(title.full());
    if activated {
        draw_icon(
            ui,
            name.right_center() + vec2(14., 0.),
            13.,
            Icon::Check,
            accent(ui),
        );
        ui.painter().text(
            name.right_center() + vec2(23., 0.),
            Align2::LEFT_CENTER,
            "当前",
            FontId::proportional(11.5),
            p.secondary(),
        );
    } else if retained {
        ui.painter().text(
            name.right_center() + vec2(8., 0.),
            Align2::LEFT_CENTER,
            "已保留",
            FontId::proportional(11.5),
            p.muted,
        );
    }
}

fn details(app: &Studio, ui: &mut Ui, row: &Value) {
    let p = palette(ui);
    let protocol = s(row, "protocol");
    let protocol = if protocol == "openai-responses" {
        "GPT Responses"
    } else {
        protocol_name(protocol)
    };
    let model = s(row, "model");
    let group = s(row, "phuketGroupName");
    let group = if group.is_empty() {
        String::new()
    } else {
        let rate = row["rateMultiplier"]
            .as_f64()
            .map(|v| format!(" · {v}×"))
            .unwrap_or_default();
        format!("{group}{rate}")
    };
    let ultra = if app.data("fast")["ultraFastProviderId"] == row["id"] {
        "UltraFast 通道"
    } else {
        ""
    };
    let info = [protocol, model, &group, ultra]
        .into_iter()
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>();
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().interact_size.y = 17.;
        ui.spacing_mut().item_spacing = vec2(0., 2.);
        for text in info {
            let ink = if text == model || text == ultra {
                p.text
            } else {
                p.secondary()
            };
            let line = compact_label(
                ui,
                text,
                ui.available_width() - 3.,
                FontId::proportional(12.),
                ink,
            );
            let remaining = ui.available_size_before_wrap().x;
            if remaining + 1. < ui.available_width() {
                if line.size().x + 17. > remaining {
                    ui.end_row();
                } else {
                    let (spacer, _) = ui.allocate_exact_size(vec2(16., 17.), Sense::hover());
                    ui.painter()
                        .circle_filled(spacer.center(), 1.25, p.muted.gamma_multiply(0.55));
                }
            }
            let (b, r) = ui.allocate_exact_size(vec2(line.size().x, 17.), Sense::hover());
            if line.elided {
                r.on_hover_text(text);
            }
            centered_line(ui, b.left_center(), line, ink);
        }
    });
}

pub(super) fn provider_card(
    app: &mut Studio,
    ui: &mut Ui,
    row: &Value,
    official: bool,
    hit: Option<&find::Hit>,
) {
    let p = palette(ui);
    let id = s(row, "id");
    let activated = row["isCurrent"] == true && !official;
    let root = format!("/api/providers/{id}");
    let mut queuing = row["inFailoverQueue"] == true;
    let writable = app.client != "gpt-native";
    let located = hit.is_some_and(|h| app.providers.pinned.as_ref().is_some_and(|p| h.same(p)));
    let mut frame = sheet(ui, Margin::symmetric(14, if compact(ui) { 8 } else { 11 }));
    if located {
        frame = frame.stroke(Stroke::new(1.5_f32, accent(ui)));
    }
    let card = frame.show(ui, |ui| {
        ui.set_min_width(ui.available_width());
        ui.spacing_mut().item_spacing = vec2(6., 4.);
        ui.spacing_mut().interact_size.y = 22.;
        let title = hit.map_or_else(
            || connection::Source::provider(app, &app.client, row),
            find::Hit::title,
        );
        let term = app.providers.search.trim().to_lowercase();
        identity(ui, row, title, &term, activated, official);
        if let Some(hit) = hit {
            let line = connection::Source::plain(&hit.detail).matched_layout(
                ui,
                ui.available_width(),
                FontId::proportional(12.5),
                p.text,
                &term,
            );
            let (rect, r) = ui.allocate_exact_size(vec2(ui.available_width(), 20.), Sense::hover());
            centered_line(ui, rect.left_center(), line, p.text);
            r.on_hover_text(&hit.detail);
        } else {
            ui.add(
                Label::new(RichText::new(s(row, "baseUrl")).size(11.8).color(p.muted)).truncate(),
            );
            details(app, ui, row);
        }
        if hit.is_none()
            && let Some(map) = row["claudeModelMap"].as_object()
        {
            ui.horizontal_wrapped(|ui| {
                for (key, value) in map {
                    if value.as_str().is_some_and(|s| !s.is_empty()) {
                        hint(
                            ui,
                            &format!(
                                "{}：{}",
                                if key == "defaultModel" { "默认" } else { key },
                                display(value)
                            ),
                        );
                    }
                }
            });
        }
        if hit.is_none()
            && let Some(t) = app.providers.tests.get(id)
        {
            if t["ok"] == true {
                ui.colored_label(
                    p.good,
                    format!(
                        "已连接 · {} ms · {} 个模型",
                        display(&t["latencyMs"]),
                        display(&t["modelsCount"])
                    ),
                );
            } else {
                ui.colored_label(p.bad, short(s(t, "error"), 160));
            }
        }
        let summary = s(row, "notes");
        if hit.is_none() && !summary.is_empty() {
            hint(ui, &short(summary, 144));
        }
        ui.horizontal(|ui| {
            if located {
                if action(ui, None, "退出定位", Tone::Soft)
                    .on_hover_text("清空筛选，返回全部供应商")
                    .clicked()
                {
                    app.providers.clear_filter();
                    app.connection.reveal = true;
                }
            } else if hit.is_some() {
                hint(ui, protocol_name(s(row, "protocol")));
            } else {
                let key = s(row, "maskedKey");
                let (icon, _) = ui.allocate_exact_size(Vec2::splat(13.), Sense::hover());
                draw_icon(ui, icon.center(), 13., Icon::Key, p.muted);
                ui.label(
                    RichText::new(if key.is_empty() {
                        "••••••••".to_owned()
                    } else {
                        short(key, 19)
                    })
                    .monospace()
                    .size(11.8)
                    .color(p.muted),
                );
            }
            right(ui, |ui| {
                if toggle(ui, &mut queuing, "") {
                    app.action(
                        "调整备用",
                        "PUT",
                        &root,
                        json!({"inFailoverQueue":queuing}),
                        "已保存备用设置。",
                        &["providers"],
                    );
                }
                hint(ui, "故障转移");
            });
        });

        let start = ui.cursor().left_top();
        ui.painter().hline(
            start.x..=ui.max_rect().right(),
            start.y,
            Stroke::new(1_f32, p.border.gamma_multiply(0.50)),
        );
        ui.add_space(3.);
        let mut activate = None;
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing = vec2(2., 4.);
            if !activated || writable {
                let label = if official {
                    "切到供应商"
                } else if activated {
                    "同步写入"
                } else {
                    "切换启用"
                };
                if action(ui, None, label, Tone::Neutral).clicked() {
                    activate = Some(writable);
                }
                let active = app.providers.options.as_deref() == Some(id);
                if writable
                    && disclosure(ui, "", active)
                        .on_hover_text("切换选项与默认模型")
                        .clicked()
                {
                    app.providers.options = if active { None } else { Some(id.to_owned()) };
                }
            }
            let remaining = ui.available_size_before_wrap().x;
            let gap = if remaining >= 186. { 8. } else { 4. };
            ui.spacing_mut().item_spacing.x = gap;
            let needed = ["测速", "预览", "编辑", "删除"]
                .iter()
                .map(|label| {
                    ui.painter()
                        .layout_no_wrap((*label).to_owned(), FontId::proportional(12.5), p.text)
                        .size()
                        .x
                        + 12.
                })
                .sum::<f32>()
                + gap * 3.
                + 2.;
            if remaining >= needed {
                ui.add_space(remaining - needed);
            } else {
                ui.end_row();
            }
            if action(ui, None, "测速", Tone::Plain).clicked() {
                app.action(
                    "探测供应商",
                    "POST",
                    &format!("{root}/test"),
                    json!({}),
                    "",
                    &[],
                );
            }
            if action(ui, None, "预览", Tone::Plain)
                .on_hover_text("配置差异预览")
                .clicked()
            {
                app.preview_provider(row);
            }
            if action(ui, None, "编辑", Tone::Plain).clicked() {
                app.edit_provider(Some(row))
            }
            if ui
                .add_enabled_ui(row["isCurrent"] != true, |ui| {
                    action(ui, None, "删除", Tone::Remove)
                })
                .inner
                .on_disabled_hover_text("请先切换供应商再删除")
                .clicked()
            {
                app.confirm(
                    "删除供应商",
                    &format!(
                        "从本地移除「{}」，相关模型路由将一并清理。不会删除网站密钥。",
                        s(row, "name")
                    ),
                    "删除供应商",
                    "DELETE",
                    &root,
                    json!({}),
                    "供应商已移除。",
                    &["providers", "overview", "fast", "settings", "routes"],
                );
            }
        });

        if app.providers.options.as_deref() == Some(id) {
            ui.horizontal_wrapped(|ui| {
                let mut model = s(row, "model").to_owned();
                let names = crate::api::model_names(row)
                    .into_iter()
                    .map(|s| (s.clone(), s))
                    .collect::<Vec<_>>();
                if !names.is_empty() && select(ui, "主模型", &mut model, &names, "选择默认模型")
                {
                    app.action(
                        "切换默认模型",
                        "PUT",
                        &root,
                        json!({"model":model}),
                        "已保存默认模型，点击同步写入客户端。",
                        &["providers", "overview"],
                    );
                }
                if !activated
                    && connection::aggregate(app, &app.client).is_none()
                    && button(ui, "仅启用，不写入客户端").clicked()
                {
                    activate = Some(false)
                }
            });
        }
        if let Some(apply) = activate {
            confirm_switch(app, row, activated, apply);
        }
    });
    if located && std::mem::take(&mut app.providers.reveal_match) {
        ui.scroll_to_rect_animation(
            card.response.rect,
            Some(Align::Center),
            egui::style::ScrollAnimation::none(),
        );
    }
}
