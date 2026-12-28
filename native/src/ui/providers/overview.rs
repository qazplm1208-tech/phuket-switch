//! 一个选择器内展示所有客户端，摘要跟随同一选中项，点击不改变接管或供应商。
use super::*;

pub(super) fn client_cards(
    app: &mut Studio,
    ui: &mut Ui,
    providers: &Value,
    overview: &Value,
    status: &Value,
) {
    let p = palette(ui);
    let material = glass::skin(ui.ctx());
    let cell_h = if compact(ui) { 63. } else { 69. };
    let width = ui.available_width();
    let cols = if width < 372. {
        1
    } else if width < 593. {
        2
    } else if width >= 1192. {
        6
    } else {
        3
    };
    let rows = APPS.len().div_ceil(cols);
    let size = vec2(
        (width - CLIENT_GAP * (cols - 1) as f32) / cols as f32,
        cell_h,
    );
    let (plate, _) = ui.allocate_exact_size(
        vec2(width, cell_h * rows as f32 + (rows - 1) as f32 * CLIENT_GAP),
        Sense::hover(),
    );
    let chosen = app.client.clone();
    for (index, &client) in APPS.iter().enumerate() {
        let col = index % cols;
        let row = index / cols;
        let top = plate.min
            + vec2(
                (size.x + CLIENT_GAP) * col as f32,
                (size.y + CLIENT_GAP) * row as f32,
            );
        let rect = Rect::from_min_size(top, size);
        let selected = chosen == client;
        let current = arr(providers)
            .iter()
            .find(|r| r["appType"] == client && r["isCurrent"] == true);
        let live = arr(&overview["liveCliStates"])
            .iter()
            .find(|r| r["appType"] == client);
        let official = live.is_some_and(|r| r["codexOfficial"] == true);
        let managed = !official && status["takeover"][client] == true;
        let model = model_for(live, current, official);
        let route = if official {
            "官方"
        } else if status.is_null() {
            "状态未知"
        } else if client == "gpt-native" {
            if current.is_none() {
                "未配置"
            } else if status["running"] == true {
                "虚拟路由"
            } else {
                "代理已停"
            }
        } else if managed && connection::aggregate(app, client).is_some() {
            "已聚合"
        } else if managed {
            "代理接管"
        } else {
            "未接管"
        };
        let (state, color) = local_state(client, live, status["running"] == true, p);
        let response = ui.interact(rect, ui.id().with(("客户端", client)), Sense::click());
        response.widget_info(|| {
            egui::WidgetInfo::selected(
                egui::WidgetType::RadioButton,
                true,
                selected,
                app_name(client),
            )
        });
        let response = response.on_hover_cursor(egui::CursorIcon::PointingHand);
        if response.clicked() && !selected {
            app.client = client.into();
            app.providers.select_client();
        }
        let provider = if official {
            connection::Source::plain("ChatGPT 官方订阅")
        } else if let Some(pr) = current {
            connection::Source::provider(app, client, pr)
        } else if providers.is_null() {
            connection::Source::plain("正在读取…")
        } else {
            connection::Source::plain("未启用供应商")
        };
        let painter = ui.painter();

        let radius = material.map_or(10., |s| s.control_radius());
        if selected || response.hovered() || response.has_focus() {
            painter.rect_filled(
                rect,
                radius,
                if selected {
                    wash(ui)
                } else {
                    p.faint.gamma_multiply(0.75)
                },
            );
        }
        if response.has_focus() {
            painter.rect_stroke(
                rect,
                radius,
                Stroke::new(1_f32, p.accent),
                egui::StrokeKind::Inside,
            );
        }
        let icon = match client {
            "claude" => Icon::Claude,
            "gemini" => Icon::Star,
            "codex" => Icon::Terminal,
            "antigravity" => Icon::Orbit,
            "deepseek-harness" => Icon::Nodes,
            _ => Icon::Boxes,
        };
        if client_hint(
            ui,
            &response,
            ClientHint {
                title: app_name(client),
                state,
                route,
                provider: &provider.full(),
                model,
                selected,
                icon,
            },
        ) {
            continue;
        }

        let left = 44.;
        let room = size.x - left - 11.;
        let label = compact_label(
            ui,
            app_name(client),
            room - if selected { 19. } else { 0. },
            heading(13.5),
            p.text,
        );
        let title_y = if compact(ui) { 15. } else { 17. };
        let optical_y = title_y + label.mesh_bounds.center().y - label.size().y * 0.5;
        client_mark(ui, top + vec2(23., optical_y), 23., client);
        centered_line(ui, top + vec2(left, title_y), label, p.text);
        if selected {
            let center = rect.right_top() + vec2(-16.5, optical_y);
            painter.circle_filled(center, 7.2, p.primary);
            draw_icon(ui, center, 10., Icon::Check, p.contrast());
        }
        let alert = color == p.warn;
        let known = current.is_some() || official;
        let virtual_route = client == "gpt-native" && current.is_some();
        if !known && !managed {
            let note = if alert {
                state
            } else if providers.is_null() {
                "正在读取…"
            } else if live.is_some_and(|r| r["detected"] == true) {
                "本机已有配置"
            } else {
                "尚未配置"
            };
            let ink = if alert { p.warn } else { p.muted };
            centered_line(
                ui,
                top + vec2(left, title_y + 19.),
                compact_label(ui, note, room, FontId::proportional(12.3), ink),
                ink,
            );
            continue;
        }
        let source = provider.layout(ui, room, FontId::proportional(12.3), p.secondary());
        centered_line(ui, top + vec2(left, title_y + 19.), source, p.secondary());
        let mut model_room = room;
        if managed || virtual_route || alert {
            let label = if alert && !managed && !virtual_route {
                state
            } else {
                route
            };
            let ink = if alert || status["running"] != true {
                p.warn
            } else {
                accent(ui)
            };
            let badge = painter.text(
                rect.right_top() + vec2(-11., title_y + 36.),
                Align2::RIGHT_CENTER,
                label,
                FontId::proportional(11.2),
                ink,
            );
            model_room -= badge.width() + 8.;
        }
        if model_room > 28. {
            let label = compact_label(ui, model, model_room, FontId::monospace(11.3), p.muted);
            centered_line(ui, top + vec2(left, title_y + 36.), label, p.muted);
        }
    }
}

pub(super) fn summary(
    app: &mut Studio,
    ui: &mut Ui,
    active: Option<&Value>,
    current: Option<&Value>,
    official: bool,
) {
    let p = palette(ui);
    let codex = app.client == "codex";
    let (state, color) = local_state(
        &app.client,
        active,
        app.data("status")["running"] == true,
        p,
    );
    let source = if official {
        connection::Source::plain("ChatGPT 官方订阅")
    } else if let Some(row) = current {
        connection::Source::provider(app, &app.client, row)
    } else {
        connection::Source::plain("未启用供应商")
    };
    let name = source.full();
    let model = model_for(active, current, official);

    let wide = ui.available_width() >= 545.;
    let pad = if wide { 12. } else { 6. };
    let account = if codex && wide { 125. } else { 0. };
    let aggregate = !official && connection::aggregate(app, &app.client).is_some();
    let pending = active.is_some_and(|v| v["modelPending"] == true);
    // 常规线路已经在选择器内列出模型。摘要只补充目录和本机状态；
    // 聚合、官方及未同步的配置需要保留详细的文件与来源对照。
    let single = wide && !aggregate && !pending && !official && current.is_some();
    let height = if single {
        if compact(ui) { 31. } else { 36. }
    } else {
        53.
    };
    let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), height), Sense::hover());
    let painter = ui.painter();
    painter.hline(
        (rect.left() + pad)..=(rect.right() - pad),
        rect.top(),
        rule(ui),
    );
    let width = rect.width() - account;
    if let Some(row) = current.filter(|_| single) {
        let y = rect.center().y + 1.;
        let title = painter.text(
            pos2(rect.left() + pad, y),
            Align2::LEFT_CENTER,
            "当前供应商",
            FontId::proportional(12.),
            p.muted,
        );
        let x = title.right() + 9.;
        let status = painter.text(
            pos2(rect.left() + width - pad, y),
            Align2::RIGHT_CENTER,
            state,
            FontId::proportional(12.3),
            p.secondary(),
        );
        painter.circle_filled(status.left_center() - vec2(9., 0.), 3., color);
        let count = arr(&row["availableModels"]).len();
        let detail = if count == 0 {
            protocol_name(s(row, "protocol")).to_owned()
        } else {
            format!("已收录 {count} 个模型")
        };
        let caption = painter.layout_no_wrap(detail, FontId::proportional(12.), p.muted);
        let room = status.left() - x - 30.;
        let extra = caption.size().x + 24.;
        let show = room >= extra + 171.;
        let line = source.layout(
            ui,
            if show { room - extra } else { room },
            heading(13.),
            p.text,
        );
        let end = x + line.size().x;
        if line.text() != name {
            ui.interact(
                Rect::from_min_size(pos2(x, y - 11.), vec2(line.size().x, 22.)),
                ui.id().with("当前来源全名"),
                Sense::hover(),
            )
            .on_hover_text(&name);
        }
        centered_line(ui, pos2(x, y), line, p.text);
        if show {
            painter.circle_filled(pos2(end + 12., y), 1.35, p.muted.gamma_multiply(0.55));
            centered_line(ui, pos2(end + 24., y), caption, p.muted);
        }
    } else {
        let role = if aggregate {
            "聚合主线路"
        } else {
            "当前供应商"
        };
        let title = format!("{} · {role}", app_name(&app.client));
        for (i, (label, value, start, ratio)) in [
            (title.as_str(), name.as_str(), 0., 0.39),
            (
                if pending {
                    "客户端文件"
                } else {
                    "默认模型"
                },
                model,
                0.39,
                0.31,
            ),
            ("本地状态", state, 0.70, 0.30),
        ]
        .into_iter()
        .enumerate()
        {
            let origin = rect.min + vec2(start * width + pad, 0.);
            let space = (ratio * width - pad - 5.).max(16.);
            let label = compact_label(ui, label, space, FontId::proportional(11.5), p.muted);
            centered_line(ui, origin + vec2(0., 15.), label, p.muted);
            let indent = if i == 2 { 12. } else { 0. };
            if i == 2 {
                painter.circle_filled(origin + vec2(3., 38.), 3., color);
            }
            let room = (space - indent).max(12.);
            let line = match i {
                0 => source.layout(ui, room, heading(13.), p.text),
                1 => compact_label(ui, value, room, FontId::monospace(12.), p.text),
                _ => compact_label(ui, value, room, FontId::proportional(12.5), p.text),
            };
            let bounds = Rect::from_min_size(origin + vec2(indent, 27.), vec2(room, 22.));
            if line.text() != value || line.elided {
                ui.interact(bounds, ui.id().with(("摘要全名", i)), Sense::hover())
                    .on_hover_text(value);
            }
            centered_line(ui, origin + vec2(indent, 38.), line, p.text);
        }
    }
    if codex {
        let clicked = if wide {
            let area = Rect::from_center_size(
                rect.right_center() - vec2(account * 0.5, 0.),
                vec2(account - 8., 32.),
            );
            let mut row = ui.new_child(
                egui::UiBuilder::new()
                    .id_salt("账号与对话入口")
                    .max_rect(area)
                    .layout(Layout::right_to_left(Align::Center)),
            );
            action(&mut row, Some(Icon::Users), "账号与对话", Tone::Neutral).clicked()
        } else {
            action(ui, Some(Icon::Users), "账号与对话", Tone::Neutral).clicked()
        };
        if clicked {
            app.go_tab(Page::Usage, 1);
        }
    }
}
