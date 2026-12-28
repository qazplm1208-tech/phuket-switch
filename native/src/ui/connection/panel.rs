use super::*;

pub(super) fn window(ctx: &egui::Context) -> egui::Modal {
    let mut frame = Frame::popup(&ctx.style()).inner_margin(Margin::symmetric(15, 13));
    if glass::skin(ctx).is_none() && ctx.style().visuals.dark_mode {
        let p = colors(true);
        frame = frame
            .fill(p.panel.lerp_to_gamma(p.text, 0.022))
            .stroke(Stroke::new(1_f32, p.strong_border()));
    }
    egui::Modal::new(Id::new("切换客户端连接")).frame(frame)
}

pub(super) fn title(ui: &mut Ui, draft: &Draft) -> bool {
    let name = app_name(draft.client());
    let action = if !draft.review {
        if draft.base["mode"] == "aggregate" {
            "编辑聚合"
        } else {
            "选择聚合成员"
        }
    } else {
        "确认连接方式"
    };
    ui.horizontal(|ui| {
        section(ui, &format!("{name} · {action}"));
        right(ui, |ui| {
            button(ui, "刷新")
                .on_hover_text("重新读取本机配置，保留仍可用的勾选和搜索条件")
                .clicked()
        })
    })
    .inner
}

// 成员与模型用目录同一份短码。短码仅作展示和搜索，实际提交仍只使用供应商 ID。
fn name_for(row: &Value) -> String {
    let name = row["name"]
        .as_str()
        .unwrap_or_else(|| s(row, "providerName"));
    let tag = s(row, "sourceTag");
    if tag.is_empty() {
        name.to_owned()
    } else {
        format!("{name} [{tag}]")
    }
}

// 长名称只省略前半部分的尾字，固定为短码留位，避免截断后两行又变成同名。
fn source_caption(ui: &Ui, at: Pos2, width: f32, row: &Value, font: FontId, color: Color32) {
    let full = name_for(row);
    let tag = s(row, "sourceTag");
    if !tag.is_empty()
        && ui
            .painter()
            .layout_no_wrap(full.clone(), font.clone(), color)
            .size()
            .x
            > width
    {
        let suffix = format!("[{tag}]");
        let badge = ui
            .painter()
            .layout_no_wrap(suffix.clone(), FontId::monospace(11.5), color);
        let room = width - badge.size().x - 4.;
        if room >= 16. {
            caption(
                ui,
                at,
                room,
                full.trim_end_matches(&suffix).trim_end(),
                font,
                color,
            );
        }
        ui.painter().galley(
            at + vec2((room + 4.).max(0.), -badge.size().y / 2.),
            badge,
            color,
        );
    } else {
        caption(ui, at, width, &full, font, color);
    }
}
fn caption(ui: &Ui, at: Pos2, width: f32, text: &str, font: FontId, color: Color32) {
    let mut job = egui::text::LayoutJob::simple_singleline(text.into(), font, color);
    job.wrap.max_width = width.max(10.);
    job.wrap.max_rows = 1;
    job.wrap.break_anywhere = true;
    let galley = ui.painter().layout_job(job);
    ui.painter()
        .galley(at - vec2(0., galley.size().y / 2.), galley, color);
}

const ROW: f32 = 45.;

fn lock(ui: &Ui, center: Pos2, ink: Color32) {
    let shackle = Rect::from_center_size(center - vec2(0., 3.), vec2(8., 8.));
    ui.painter().rect_stroke(
        shackle,
        4.,
        Stroke::new(1.55_f32, ink),
        egui::StrokeKind::Middle,
    );
    let body = Rect::from_center_size(center + vec2(0., 2.8), vec2(13., 10.));
    ui.painter().rect_filled(body, 2.5, ink);
    ui.painter()
        .circle_filled(body.center(), 1.3, palette(ui).panel);
}

fn member(ui: &mut Ui, base: &Value, row: &Value, checked: bool) -> bool {
    let id = s(row, "id");
    let name = name_for(row);
    let p = palette(ui);
    let skin = glass::skin(ui.ctx());
    let main = base["currentProviderId"] == id;
    let (rect, resp) = ui.allocate_exact_size(
        vec2(ui.available_width(), ROW),
        if main { Sense::hover() } else { Sense::click() },
    );
    resp.widget_info(|| {
        egui::WidgetInfo::selected(egui::WidgetType::Checkbox, !main, checked, &name)
    });
    let bg = if checked {
        skin.map_or_else(
            || {
                if ui.visuals().dark_mode {
                    p.panel.lerp_to_gamma(p.text, 0.105)
                } else {
                    p.panel.lerp_to_gamma(p.text, 0.067)
                }
            },
            |s| s.active_fill(),
        )
    } else if resp.hovered() {
        p.faint
    } else {
        Color32::TRANSPARENT
    };
    ui.painter().rect(
        rect,
        skin.map_or(8., |s| s.control_radius()),
        bg,
        if resp.has_focus() {
            Stroke::new(1.2_f32, p.accent)
        } else if checked && skin.is_none() {
            Stroke::new(1_f32, p.strong_border())
        } else {
            Stroke::NONE
        },
        egui::StrokeKind::Inside,
    );
    let mark = Rect::from_center_size(rect.left_center() + vec2(17., 0.), Vec2::splat(15.));
    if main {
        lock(ui, mark.center(), p.accent);
    } else if checked {
        ui.painter().rect_filled(mark, 4., p.primary);
        draw_icon(ui, mark.center(), 12., Icon::Check, p.contrast());
    } else {
        ui.painter().rect_stroke(
            mark,
            4.,
            Stroke::new(1_f32, p.muted),
            egui::StrokeKind::Inside,
        );
    }
    let detail = format!(
        "{} · {}",
        app_name(s(row, "appType")),
        protocol_name(s(row, "protocol"))
    );
    let count = format!("{} 个", display(&row["modelCount"]));
    let tag = if main {
        format!("主线路固定 · {count}")
    } else {
        count
    };
    let badge = ui.painter().text(
        rect.right_top() + vec2(-9., 13.),
        Align2::RIGHT_CENTER,
        &tag,
        FontId::proportional(11.8),
        if main { p.accent } else { p.muted },
    );
    source_caption(
        ui,
        rect.min + vec2(33., 13.),
        badge.left() - rect.left() - 40.,
        row,
        heading(13.),
        p.text,
    );
    caption(
        ui,
        rect.min + vec2(33., 31.),
        rect.width() - 42.,
        &detail,
        FontId::proportional(11.8),
        p.muted,
    );
    let resp = resp.on_hover_text(format!(
        "{name}\n{detail} · {tag}\n供应商编号：{id}{}",
        if main {
            "\n保留当前供应商作为主线路。"
        } else {
            ""
        }
    ));
    !main
        && resp
            .on_hover_cursor(egui::CursorIcon::PointingHand)
            .clicked()
}

fn search(ui: &mut Ui, value: &mut String, hint: &str) {
    if ui.visuals().dark_mode && glass::skin(ui.ctx()).is_none() {
        let p = palette(ui);
        ui.visuals_mut().widgets.inactive.bg_stroke = Stroke::new(1_f32, p.strong_border());
        ui.visuals_mut().text_edit_bg_color = Some(p.rail);
    }
    ui.add(
        TextEdit::singleline(value)
            .hint_text(hint)
            .margin(Margin::symmetric(9, 6))
            .desired_width((ui.available_width() - 18.).max(80.)),
    );
}

fn show_list(
    ui: &mut Ui,
    key: &str,
    rows: &[&Value],
    visible_rows: usize,
    empty_text: &str,
    mut paint: impl FnMut(&mut Ui, &Value),
) {
    let height = visible_rows as f32 * (ROW + 3.) - 3.;
    if rows.is_empty() {
        let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), height), Sense::hover());
        caption(
            ui,
            rect.left_top() + vec2(4., ROW * 0.5),
            rect.width() - 8.,
            empty_text,
            FontId::proportional(12.5),
            palette(ui).muted,
        );
        return;
    }
    ui.spacing_mut().item_spacing.y = 3.;
    let overflow = rows.len() > visible_rows;
    let bar = if overflow {
        // 仅在有溢出时保留可见的滚动轨道和滑块，不靠悬停来发现后续模型。
        let p = palette(ui);
        ui.spacing_mut().scroll = egui::style::ScrollStyle::solid();
        ui.spacing_mut().scroll.foreground_color = true;
        ui.visuals_mut().widgets.inactive.fg_stroke.color = p.muted;
        ui.visuals_mut().extreme_bg_color = p.soft;
        egui::scroll_area::ScrollBarVisibility::AlwaysVisible
    } else {
        egui::scroll_area::ScrollBarVisibility::AlwaysHidden
    };
    ScrollArea::vertical()
        .id_salt(key)
        .max_height(height)
        .min_scrolled_height(height)
        .scroll_bar_visibility(bar)
        .auto_shrink([false, false])
        .show_rows(ui, ROW, rows.len(), |ui, visible| {
            for row in &rows[visible] {
                ui.push_id(s(row, "id"), |ui| paint(ui, row));
            }
        });
}

pub(super) fn editor(
    ui: &mut Ui,
    draft: &mut Draft,
    catalog: &Value,
    waiting: bool,
    warning: Option<&str>,
) -> bool {
    let p = palette(ui);
    let base = &draft.base;
    let providers = arr(&base["providers"]);
    let current = s(base, "currentProviderId");
    let usable =
        providers.iter().any(|r| r["id"] == current) && draft.ids.iter().any(|id| id == current);
    let (message, ink) = if let Some(text) = warning {
        (text.to_owned(), p.warn)
    } else if !usable {
        (
            "当前主线路没有可聚合的模型。请先在供应商页更新模型或切换主线路。".to_owned(),
            p.warn,
        )
    } else if draft.removed > 0 {
        (
            format!("{} 家原成员已不可用，确认后将移出聚合。", draft.removed),
            p.warn,
        )
    } else if let Some(message) = &draft.refreshed {
        (message.clone(), p.muted)
    } else if providers.len() == 1 {
        (
            "目前只有主线路可用。可先在供应商页添加其他兼容来源。".to_owned(),
            p.muted,
        )
    } else if base["mode"] == "aggregate" {
        (
            "已勾选当前成员。主线路固定，取消勾选会移除该来源的模型。".to_owned(),
            p.muted,
        )
    } else {
        (
            "已推荐同一客户端的可用线路。可再勾选其他兼容来源，不用重填密钥。".to_owned(),
            p.muted,
        )
    };
    ui.add(Label::new(RichText::new(&message).size(13.).color(ink)).truncate())
        .on_hover_text(&message);
    let mut changed = false;
    // 以完整行计算视口，避免最后一个来源只露半行；筛选时不挪动确认按钮。
    let capacity = ((ui.ctx().content_rect().height() - 310.) / (ROW + 3.))
        .floor()
        .clamp(2., 7.);
    let visible = draft.rows.min(capacity as usize);
    let models = arr(&catalog["models"]);
    let line = ui.available_rect_before_wrap().center_top();
    ui.spacing_mut().item_spacing.x = 24.;
    ui.columns(2, |cols| {
        let left = &mut cols[0];
        left.strong(format!(
            "已选 {} / {} 家{}",
            draft.ids.len(),
            providers.len(),
            if providers.len() > visible {
                " · 可滚动"
            } else {
                ""
            }
        ));
        search(left, &mut draft.provider_filter, "搜索供应商或客户端");
        let term = draft.provider_filter.trim().to_lowercase();
        let rows = providers
            .iter()
            .filter(|r| {
                term.is_empty()
                    || [
                        s(r, "name"),
                        s(r, "sourceTag"),
                        app_name(s(r, "appType")),
                        protocol_name(s(r, "protocol")),
                    ]
                    .iter()
                    .any(|value| value.to_lowercase().contains(&term))
            })
            .collect::<Vec<_>>();
        show_list(
            left,
            "聚合来源",
            &rows,
            visible,
            "没有匹配项",
            |ui, row| {
                let id = s(row, "id");
                let checked = draft.ids.iter().any(|v| v == id);
                if member(ui, base, row, checked) && usable {
                    if checked {
                        draft.ids.retain(|v| v != id);
                    } else {
                        draft.ids.push(id.to_owned());
                    }
                    changed = true;
                }
            },
        );
        let right = &mut cols[1];
        if changed || waiting {
            right.strong("正在更新模型目录…");
        } else {
            right.strong(format!(
                "模型预览 · {} 个{}",
                models.len(),
                if models.len() > visible {
                    " · 可滚动"
                } else {
                    ""
                }
            ));
        }
        search(right, &mut draft.model_filter, "搜索模型或来源");
        let models = if changed || waiting { &[][..] } else { models };
        let query = draft.model_filter.trim().to_lowercase();
        let rows = models
            .iter()
            .filter(|r| {
                query.is_empty()
                    || ["displayName", "id", "model", "providerName", "sourceTag"]
                        .iter()
                        .any(|k| s(r, k).to_lowercase().contains(&query))
            })
            .collect::<Vec<_>>();
        let empty = if changed || waiting {
            "正在读取模型…"
        } else if models.is_empty() {
            "暂时没有可用模型，请调整成员或刷新。"
        } else {
            "没有匹配项"
        };
        show_list(right, "聚合模型", &rows, visible, empty, |ui, row| {
            let (rect, response) =
                ui.allocate_exact_size(vec2(ui.available_width(), ROW), Sense::hover());
            let provider = s(row, "providerId");
            let main = provider == current;
            let color = if main { p.accent } else { p.muted };
            ui.painter()
                .circle_filled(rect.left_center() + vec2(10., 0.), 2.7, color);
            if main {
                ui.painter().text(
                    rect.right_top() + vec2(-7., 13.),
                    Align2::RIGHT_CENTER,
                    "主线路",
                    FontId::proportional(11.5),
                    p.accent,
                );
            }
            caption(
                ui,
                rect.min + vec2(22., 13.),
                rect.width() - if main { 76. } else { 30. },
                s(row, "model"),
                FontId::monospace(13.),
                p.text,
            );
            source_caption(
                ui,
                rect.min + vec2(22., 31.),
                rect.width() - 30.,
                row,
                FontId::proportional(12.),
                p.muted,
            );
            response.on_hover_text(format!(
                "{}\n客户端模型 ID：{}",
                s(row, "displayName"),
                s(row, "id")
            ));
        });
    });
    ui.painter().vline(
        line.x,
        line.y + 3. ..=ui.min_rect().bottom() - 2.,
        Stroke::new(
            1_f32,
            if ui.visuals().dark_mode {
                p.strong_border()
            } else {
                p.border
            },
        ),
    );
    changed
}

fn review_row(ui: &mut Ui, status: &str, row: &Value) {
    let name = name_for(row);
    let client = app_name(s(row, "appType"));
    let count = display(&row["modelCount"]);
    let p = palette(ui);
    let (r, response) = ui.allocate_exact_size(vec2(ui.available_width(), 24.), Sense::hover());
    let ink = match status {
        "主线路" => p.accent,
        "移出" => p.warn,
        _ => p.muted,
    };
    let badge = Rect::from_min_size(r.min + vec2(0., 1.), vec2(52., 22.));
    ui.painter().rect_filled(badge, 6., p.soft);
    ui.painter().text(
        badge.center(),
        Align2::CENTER_CENTER,
        status,
        heading(11.8),
        ink,
    );
    let count_text = format!("{count} 个模型");
    let width = (r.width() - 64.).max(0.);
    let provider_width = width * 0.44;
    let client_width = width * 0.34;
    let start = r.left_center() + vec2(64., 0.);
    source_caption(ui, start, provider_width - 6., row, heading(13.), p.text);
    caption(
        ui,
        start + vec2(provider_width, 0.),
        client_width - 3.,
        client,
        FontId::proportional(12.5),
        p.muted,
    );
    ui.painter().text(
        r.right_center() - vec2(3., 0.),
        Align2::RIGHT_CENTER,
        &count_text,
        FontId::proportional(12.),
        p.muted,
    );
    response.on_hover_text(format!("{status} · {name} · {client} · {count_text}"));
}

pub(super) fn review(ui: &mut Ui, draft: &mut Draft, catalog: &Value, all: &Value) {
    let base = &draft.base;
    let current = s(base, "currentProviderId");
    let official = base["official"] == true;
    let from = if official {
        "官方订阅"
    } else {
        Mode::parse(base).map_or("未确定", Mode::label)
    };
    let to = draft.target.label();
    ui.strong(if from == to {
        format!("更新{to}配置")
    } else {
        format!("{from}  →  {to}")
    });
    if draft.target == Mode::Aggregate {
        ui.label(format!(
            "{} 家供应商 · {} 个模型",
            draft.ids.len(),
            arr(&catalog["models"]).len()
        ));
        ScrollArea::vertical()
            .id_salt("聚合确认清单")
            .max_height((ui.ctx().content_rect().height() - 400.).clamp(68., 154.))
            .show(ui, |ui| {
                ui.spacing_mut().item_spacing.y = 5.;
                for row in arr(&base["providers"]) {
                    let id = s(row, "id");
                    let selected = draft.ids.iter().any(|v| v == id);
                    let saved = base["mode"] == "aggregate" && ids_of(base).any(|v| v == id);
                    if !saved && !selected {
                        continue;
                    }
                    let status = if current == id {
                        "主线路"
                    } else if !selected {
                        "移出"
                    } else if !saved {
                        "加入"
                    } else {
                        "保留"
                    };
                    review_row(ui, status, row);
                }
            });
        if draft.removed > 0 {
            ui.colored_label(
                palette(ui).warn,
                format!("另有 {} 家原成员已失效，将一并移出。", draft.removed),
            );
        }
    } else if !current.is_empty() {
        if let Some(row) = arr(&base["providers"])
            .iter()
            .chain(arr(all))
            .find(|r| r["id"] == current && r["appType"] == draft.client())
        {
            let (rect, response) =
                ui.allocate_exact_size(vec2(ui.available_width(), 23.), Sense::hover());
            let start = ui.painter().text(
                rect.left_center(),
                Align2::LEFT_CENTER,
                "当前供应商：",
                FontId::proportional(13.5),
                palette(ui).muted,
            );
            source_caption(
                ui,
                start.right_center(),
                rect.right() - start.right(),
                row,
                heading(13.),
                palette(ui).text,
            );
            response.on_hover_text(name_for(row));
        }
        if base["mode"] == "aggregate" {
            ui.label("将移除聚合专用模型。供应商配置和已有路由规则保留。");
        }
    }
    if draft.target == Mode::Direct {
        ui.label(if current.is_empty() {
            "将解除接管，并尝试从备份恢复原配置。"
        } else {
            "客户端将直接连接当前供应商，不再经过本地代理。"
        });
    } else {
        let proxy = if base["running"] == true {
            "复用"
        } else {
            "启动"
        };
        let effect = if draft.target == Mode::Aggregate {
            "按所选模型的来源转发，不会自动换到其他供应商。"
        } else {
            "可使用故障转移和格式转换。"
        };
        ui.label(format!("将{proxy}本地代理，{effect}"));
    }
    if official {
        ui.colored_label(
            palette(ui).warn,
            "切换后使用供应商 API 计费，不再使用官方订阅额度。",
        );
        ui.checkbox(&mut draft.approved, "我确认从官方订阅切到 API");
    }
    if draft.client() == "gemini" && draft.target == Mode::Aggregate {
        hint(
            ui,
            "Gemini CLI 只写入默认模型。其余模型由客户端从本地代理发现。",
        );
    }
    if draft.client() == "codex" && draft.target == Mode::Aggregate {
        hint(ui, "请等当前任务结束后再应用。");
        ui.label(RichText::new(CODEX_PICK).font(heading(13.5)));
        ui.add(
            Label::new(
                RichText::new(CODEX_RELOAD)
                    .font(heading(13.))
                    .color(palette(ui).accent),
            )
            .wrap(),
        );
        return;
    }
    hint(
        ui,
        if draft.client() == "claude" {
            "将同步 Claude Code 与桌面端。请等当前任务结束，应用后重载客户端。"
        } else {
            "请等当前任务结束再应用。应用后重载客户端，必要时新开会话。"
        },
    );
}
