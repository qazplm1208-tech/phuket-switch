use super::*;

const MODES: [(Mode, Icon, &str); 3] = [
    (
        Mode::Direct,
        Icon::Plug,
        "客户端直接连接当前供应商，请求不经过本地代理。",
    ),
    (
        Mode::Route,
        Icon::Routes,
        "本地代理接管请求，支持切换供应商、故障转移和格式转换。",
    ),
    (
        Mode::Aggregate,
        Icon::Stack,
        "同一个客户端列出多家供应商的模型。选模型时，也选定了它的来源。",
    ),
];

fn explanation(ui: &mut Ui) {
    ui.set_width(289.);
    section(ui, "连接模式有什么区别？");
    for (mode, icon, body) in MODES {
        ui.horizontal_top(|ui| {
            let (r, _) = ui.allocate_exact_size(vec2(18., 19.), Sense::hover());
            draw_icon(ui, r.center(), 16., icon, palette(ui).accent);
            ui.label(RichText::new(mode.label()).font(heading(13.)));
            ui.add(Label::new(body).wrap());
        });
    }
}

fn help(ui: &mut Ui) {
    let p = palette(ui);
    let (rect, r) = ui.allocate_exact_size(vec2(29., 34.), Sense::click());
    let r = r.on_hover_cursor(egui::CursorIcon::PointingHand);
    r.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, true, "连接模式说明"));
    let popup = egui::Popup::from_toggle_button_response(&r)
        .align(egui::RectAlign::BOTTOM_END)
        .align_alternatives(&[])
        .width(305.)
        .gap(7.);
    if !ui.clip_rect().intersects(rect) {
        egui::Popup::close_id(ui.ctx(), popup.get_id());
        return;
    }
    let on = popup.is_open() || r.hovered() || r.has_focus();
    let ink = if on { p.accent } else { p.muted };
    if on || glass::skin(ui.ctx()).is_some() {
        ui.painter()
            .circle_filled(rect.center(), 13., if on { p.soft } else { p.panel });
    }
    ui.painter()
        .circle_stroke(rect.center(), 8., Stroke::new(1.2_f32, ink));
    ui.painter()
        .text(rect.center(), Align2::CENTER_CENTER, "?", heading(12.), ink);
    if popup.show(explanation).is_none() && !r.clicked() {
        let mut tip = egui::Tooltip::for_enabled(&r);
        tip.popup = tip
            .popup
            .align(egui::RectAlign::BOTTOM_END)
            .align_alternatives(&[])
            .width(305.)
            .gap(7.);
        tip.show(explanation);
    }
}

fn segments(ui: &mut Ui, width: f32, current: Option<Mode>, enabled: bool) -> Option<Mode> {
    let p = palette(ui);
    let skin = glass::skin(ui.ctx());
    let radius = skin.map_or(10., |s| s.control_radius());
    let (track, _) = ui.allocate_exact_size(vec2(width, 38.), Sense::hover());
    if let Some(skin) = skin {
        ui.painter().add(skin.quiet(track));
    } else {
        let base = if ui.visuals().dark_mode {
            p.faint
        } else {
            p.soft
        };
        ui.painter().rect_filled(track, radius, base);
    }
    let w = (width - 6.) / 3.;
    let mut picked = None;
    for (i, (mode, icon, _)) in MODES.into_iter().enumerate() {
        let rect =
            Rect::from_min_size(track.left_top() + vec2(3. + w * i as f32, 3.), vec2(w, 32.));
        let selected = current == Some(mode);
        let r = ui.interact(
            rect,
            ui.id().with(mode.key()),
            if enabled {
                Sense::click()
            } else {
                Sense::hover()
            },
        );
        r.widget_info(|| {
            egui::WidgetInfo::selected(
                egui::WidgetType::RadioButton,
                enabled,
                selected,
                mode.label(),
            )
        });
        let hover = enabled && (r.hovered() || r.has_focus());
        let surface = rect.shrink2(vec2(0.5, 0.));
        let active = skin.map_or(p.accent, |s| s.active_ink());
        let ink = if selected && skin.is_none() && ui.visuals().dark_mode {
            p.text
        } else if selected || hover {
            active
        } else {
            p.muted
        };
        if selected || hover {
            let fill = if selected {
                skin.map_or_else(
                    || {
                        if ui.visuals().dark_mode {
                            p.panel.lerp_to_gamma(p.accent, 0.24)
                        } else {
                            p.panel
                        }
                    },
                    |s| s.active_fill(),
                )
            } else {
                p.panel.gamma_multiply(0.65)
            };
            let stroke = if r.has_focus() {
                Stroke::new(1.2_f32, p.accent)
            } else {
                Stroke::NONE
            };
            if selected && skin.is_none() {
                ui.painter()
                    .add(elevated(ui).as_shape(surface, CornerRadius::same(8)));
            }
            ui.painter().rect(
                surface,
                (radius - 2.).max(0.),
                fill,
                stroke,
                egui::StrokeKind::Inside,
            );
        }
        let center = rect.center() - vec2(if selected { 4. } else { 0. }, 0.);
        draw_icon(ui, center - vec2(15., 0.), 16., icon, ink);
        ui.painter().text(
            center + vec2(10., 0.),
            Align2::CENTER_CENTER,
            mode.label(),
            if selected {
                heading(13.5)
            } else {
                FontId::proportional(13.5)
            },
            ink,
        );
        if selected {
            ui.painter().circle_filled(
                center + vec2(30., 0.),
                2.8,
                skin.map_or(p.accent, |s| s.indicator()),
            );
        }
        if enabled {
            let r = r.on_hover_cursor(egui::CursorIcon::PointingHand);
            if r.clicked() {
                picked = Some(mode);
            }
            if selected && mode == Mode::Aggregate {
                r.on_hover_text("编辑聚合成员和模型目录");
            }
        }
    }
    picked
}

fn go_providers(app: &mut Studio, client: &str) {
    app.client = client.to_owned();
    app.providers.select_client();
    app.connection.reveal = true;
    app.goto(Page::Providers);
}

pub(in crate::ui) fn header(app: &mut Studio, ui: &mut Ui, rect: Rect) {
    // 复用标题右侧留白。最窄时才单独换行，不移动原有卡片和快捷操作。
    let client = app.client.clone();
    let area = if rect.width() >= 480. {
        Rect::from_min_max(rect.min + vec2(134., 0.), rect.max)
    } else {
        ui.allocate_exact_size(vec2(ui.available_width(), 40.), Sense::hover())
            .0
    };
    let ui = &mut ui.new_child(
        egui::UiBuilder::new()
            .id_salt(("连接模式", &client))
            .max_rect(area)
            .layout(Layout::right_to_left(Align::Center)),
    );
    ui.spacing_mut().item_spacing.x = 6.;
    if client == "gpt-native" {
        if button(ui, "前往 Codex 聚合").clicked() {
            app.connection.open_codex = true;
            go_providers(app, "codex");
        }
        ui.add(Label::new("GPT Native 是虚拟路由，可作为 Codex 的模型来源。").wrap());
        return;
    }
    let data = read(app, &client, None);
    let ok = valid(&data, &client);
    let loading = app.busy(&key(&client));
    let official = data["official"] == true;
    let has_provider = !s(&data, "currentProviderId").is_empty();
    let current = Mode::parse(&data)
        .filter(|mode| !official && ok && (has_provider || *mode != Mode::Direct));
    help(ui);
    let w = (ui.available_width() - 80.).clamp(239., 294.);
    let mut picked = segments(ui, w, current, ok && !loading && !app.busy(SAVE));
    if app.connection.open_codex && !loading {
        app.connection.open_codex = false;
        if client == "codex" && ok {
            picked = Some(Mode::Aggregate);
        }
    }
    if let Some(mode) = picked {
        if !has_provider && !(mode == Mode::Direct && current.is_some_and(|m| m != Mode::Direct)) {
            app.notice("请先在下方选择并启用一家供应商。");
        } else if current == Some(mode)
            && mode != Mode::Aggregate
            && (mode == Mode::Direct || data["running"] == true)
        {
            app.notice(format!(
                "{} 已在使用{}模式。",
                app_name(&client),
                mode.label()
            ));
        } else {
            open(app, data.clone(), mode);
        }
    }
    if !ok && !loading {
        if button(ui, "重新读取")
            .on_hover_text("连接模式读取失败，点击重试")
            .clicked()
        {
            app.invalidate(&key(&client));
        }
    } else if loading {
        ui.add(egui::Spinner::new().size(16.));
    } else {
        let name = app_name(&client);
        let info = if official {
            "官方订阅".to_owned()
        } else if current.is_some_and(|mode| mode != Mode::Direct) && data["running"] != true {
            "代理已停".to_owned()
        } else if !has_provider {
            "未启用供应商".to_owned()
        } else if current == Some(Mode::Aggregate) {
            let n = arr(&data["models"]).len();
            if n == 0 {
                "检查成员".to_owned()
            } else {
                format!("{} 家 · {n} 个模型", arr(&data["providerIds"]).len())
            }
        } else {
            "连接模式".to_owned()
        };
        let title = if ui.available_width() >= 143. {
            format!("{name}  ·  {info}")
        } else {
            name.to_owned()
        };
        let p = palette(ui);
        let label = RichText::new(title)
            .font(FontId::proportional(12.6))
            .color(p.secondary());
        let response = if let Some(skin) = glass::skin(ui.ctx()) {
            // 随主题取色，独立衬底避免标题压在壁纸亮部；不改变分段控件位置。
            let font = ui.painter().layout_no_wrap(
                label.text().to_owned(),
                FontId::proportional(12.6),
                p.secondary(),
            );
            let width = (font.size().x + 20.).min(ui.available_width().max(1.));
            let (rect, resp) = ui.allocate_exact_size(vec2(width, 30.), Sense::hover());
            ui.painter().add(skin.quiet(rect));
            if font.size().x + 4. <= width {
                ui.painter()
                    .galley(rect.center() - font.size() * 0.5, font, p.text);
            } else {
                ui.put(rect.shrink2(vec2(6., 0.)), Label::new(label).truncate());
            }
            resp
        } else {
            ui.add(Label::new(label).truncate())
        };
        response.on_hover_text(format!("{name} · {info}"));
    }
}

// 原接管开关不再单独写布尔值。聚合也属于已接管，关闭走相同的解除确认。
pub(in crate::ui) fn proxy_control(app: &mut Studio, ui: &mut Ui, client: &str) {
    let data = read(app, client, None);
    if !valid(&data, client) {
        if app.busy(&key(client)) {
            ui.add(egui::Spinner::new().size(14.));
        } else if button(ui, "重试").clicked() {
            app.invalidate(&key(client));
        }
        return;
    }
    let mode = Mode::parse(&data).unwrap_or(Mode::Direct);
    let official = data["official"] == true;
    let mut enabled = mode != Mode::Direct && !official;
    if !enabled && s(&data, "currentProviderId").is_empty() {
        if button(ui, "选择供应商").clicked() {
            go_providers(app, client);
        }
    } else if ui
        .add_enabled_ui(!app.busy(SAVE), |ui| toggle(ui, &mut enabled, ""))
        .inner
    {
        open(
            app,
            data.clone(),
            if enabled { Mode::Route } else { Mode::Direct },
        );
    }
    if mode == Mode::Aggregate && !official {
        if button(ui, "编辑聚合").clicked() {
            open(app, data, Mode::Aggregate);
        }
    } else if !official && !s(&data, "currentProviderId").is_empty() {
        hint(ui, mode.label());
    }
}
