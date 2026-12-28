use super::*;

#[derive(Default)]
pub(super) struct State {
    editor: Option<Editor>,
    search: String,
    page: usize,
    preview: Option<String>,
    tests: HashMap<String, Value>,
    context: Option<(String, String)>,
    options: Option<String>,
    saved_id: Option<String>,
    reveal_saved: bool,
}
impl State {
    pub(super) fn select_client(&mut self) {
        self.clear_sensitive();
        self.search.clear();
        self.page = 0;
        self.options = None;
        self.saved_id = None;
        self.reveal_saved = false;
    }
    pub(super) fn saved(&mut self, provider: &Value) {
        self.saved_id = provider["id"]
            .as_str()
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        self.reveal_saved = true;
        self.search.clear();
        self.page = 0;
        self.options = None;
    }
    pub(super) fn reset_context(&mut self) {
        self.context = None;
    }
    pub(super) fn clear_sensitive(&mut self) {
        self.editor = None;
        self.preview = None;
    }
}
#[derive(Default)]
struct Editor {
    id: String,
    app: String,
    name: String,
    protocol: String,
    base: String,
    original: String,
    masked: String,
    key: String,
    model: String,
    models: Vec<String>,
    notes: String,
    backup: bool,
    priority: i64,
    group: Option<i64>,
    binding: String,
    old_group: Option<i64>,
    last_label: String,
    claude: Value,
    fast: Option<Value>,
    previous_fast: bool,
}
fn local_state(
    client: &str,
    live: Option<&Value>,
    running: bool,
    p: Palette,
) -> (&'static str, Color32) {
    let Some(row) = live else {
        return ("状态未知", p.idle());
    };
    if row["codexOfficial"] == true {
        return ("官方订阅", p.live());
    }
    if !arr(&row["warnings"]).is_empty() {
        return ("配置待检查", p.warn);
    }
    if row["modelPending"] == true {
        return ("模型待同步", p.warn);
    }
    if client == "gpt-native" {
        if !row["providerId"].is_string() {
            return ("未配置路由", p.idle());
        }
        return if running {
            ("本地路由可用", p.live())
        } else {
            ("已配置 · 代理已停", p.warn)
        };
    }
    if row["detected"] == true {
        ("已检测本地配置", p.live())
    } else {
        ("未检测到配置", p.idle())
    }
}
fn model_for<'a>(live: Option<&'a Value>, current: Option<&'a Value>, official: bool) -> &'a str {
    if let Some(model) = live.map(|r| s(r, "model")).filter(|s| !s.is_empty()) {
        return model;
    }
    if official {
        return "官方默认";
    }
    current
        .map(|r| s(r, "model"))
        .filter(|s| !s.is_empty())
        .unwrap_or("未指定模型")
}
fn compact_label(ui: &Ui, text: &str, max: f32, font: FontId, c: Color32) -> Arc<egui::Galley> {
    let mut job = egui::text::LayoutJob::simple_singleline(text.into(), font, c);
    job.wrap.max_width = max.max(10.);
    job.wrap.max_rows = 1;
    job.wrap.break_anywhere = true;
    ui.painter().layout_job(job)
}
const CLIENT_GAP: f32 = 9.;
const CLIENT_TITLE_Y: f32 = 23.;
const CLIENT_LINE_Y: f32 = 48.;

struct ClientHint<'a> {
    title: &'a str,
    state: &'a str,
    route: &'a str,
    provider: &'a str,
    model: &'a str,
    selected: bool,
    icon: Icon,
}

// 在来源卡自己的内容区显示详情，不借用邻卡，也不改变卡片或滚动区的布局。
// 保留原生 Tooltip 层和等待时长。浮层不参与命中，点击仍然交给原卡片。
fn client_hint(parent: &Ui, response: &Response, item: ClientHint<'_>) -> bool {
    if !response.hovered()
        || response.is_pointer_button_down_on()
        || !egui::Tooltip::should_show_tooltip(response, false)
    {
        return false;
    }
    let ctx = &response.ctx;
    let original = response.rect;
    let rect = original.shrink(2.5);
    let clip = parent.clip_rect().intersect(rect);
    if !clip.is_positive() {
        return false;
    }
    let p = palette(parent);
    let radius = glass::skin(ctx).map_or(9., |s| s.radius());
    let id = egui::Tooltip::tooltip_id(response.id, 0);
    // 只登记绘制层，不创建会参与 egui 命中测试的额外窗口或控件。
    let layer = egui::LayerId::new(egui::Order::Tooltip, id);
    ctx.move_to_top(layer);
    let painter = ctx.layer_painter(layer).with_clip_rect(clip);
    painter.rect_filled(rect, (radius - 2.5).max(0.), p.panel);
    let pad = (radius * 0.5).clamp(11., 15.);
    let body = rect.shrink2(vec2(pad, 8.));
    let mut heading_job = egui::text::LayoutJob::default();
    heading_job.wrap.max_width = body.width() - if item.selected { 20. } else { 0. };
    heading_job.append(
        item.title,
        22.,
        egui::TextFormat::simple(heading(13.2), p.text),
    );
    heading_job.append(
        &format!("\n{}  ·  {}", item.state, item.route),
        0.,
        egui::TextFormat::simple(FontId::proportional(12.2), p.text),
    );
    let header = painter.layout_job(heading_job);
    let top = body.left_top();
    let mid = top + vec2(8., header.rows[0].rect().center().y);
    paint_icon(
        &painter,
        mid,
        16.,
        item.icon,
        if item.selected {
            p.accent
        } else {
            p.secondary()
        },
    );
    if item.selected {
        let mark = pos2(body.right() - 8., mid.y);
        painter.circle_filled(mark, 7.5, p.primary);
        paint_icon(&painter, mark, 11., Icon::Check, p.contrast());
    }
    let below = top.y + header.size().y + 4.;
    painter.galley(top, header, p.text);
    let details = format!("{} / {}", item.provider, item.model);
    let mut job = egui::text::LayoutJob::simple(
        details,
        FontId::proportional(12.2),
        p.secondary(),
        body.width() - 5.,
    );
    job.wrap.break_anywhere = true;
    let lines = painter.layout_job(job);
    if lines.rows.is_empty() {
        return true;
    }
    let line_h = lines.rows[0].rect().height().max(1.);
    let fit = (((body.bottom() - below) / line_h).floor() as usize)
        .max(1)
        .min(lines.rows.len());
    let extra = lines.rows.len() - fit;
    let mut first = 0;
    if extra > 0 {
        // 特长名称只在指针向卡片下端移动时逐行查看；标题和接管状态始终固定。
        let y = response.hover_pos().map_or(rect.center().y, |q| q.y);
        let fraction = egui::remap_clamp(y, rect.center().y..=rect.bottom() - 5., 0.0..=1.0);
        first = (fraction * extra as f32).round() as usize;
        let rail = Rect::from_min_max(pos2(body.right() - 1.5, below), body.right_bottom());
        let length = (rail.height() * fit as f32 / lines.rows.len() as f32).max(4.);
        let offset = (rail.height() - length) * first as f32 / extra as f32;
        painter.rect_filled(rail, 1., p.border);
        painter.rect_filled(
            Rect::from_min_size(rail.min + vec2(0., offset), vec2(1.5, length)),
            1.,
            p.accent,
        );
    }
    let start = lines.rows[first].rect().top();
    let end = lines.rows[first + fit - 1].rect().bottom();
    let visible = Rect::from_min_max(
        pos2(body.left(), below),
        pos2(body.right(), (below + end - start).min(body.bottom())),
    );
    painter.with_clip_rect(visible.expand(0.5)).galley(
        pos2(body.left(), below - start),
        lines,
        p.secondary(),
    );
    true
}

fn client_cards(
    app: &mut Studio,
    ui: &mut Ui,
    providers: &Value,
    overview: &Value,
    status: &Value,
) {
    let p = palette(ui);
    let width = ui.available_width();
    let material = glass::skin(ui.ctx());
    let cols = if width < 415. {
        1
    } else if width < 640. {
        2
    } else if width >= 1192. {
        6
    } else {
        3
    };
    let size = vec2((width - CLIENT_GAP * (cols as f32 - 1.)) / cols as f32, 97.);
    for group in APPS.chunks(cols) {
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = CLIENT_GAP;
            for &client in group {
                let selected = app.client == client;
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
                let (rect, response) = ui.allocate_exact_size(size, Sense::click());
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
                let line = if selected {
                    p.accent
                } else if response.hovered() || response.has_focus() {
                    p.muted
                } else {
                    p.border
                };
                if material.is_none() {
                    painter.rect_filled(
                        rect.translate(vec2(0., if selected { 2. } else { 1. })),
                        9.,
                        Color32::from_black_alpha(if selected { 11 } else { 6 }),
                    );
                }
                painter.rect(
                    rect,
                    material.map_or(9., |s| s.radius()),
                    p.panel,
                    Stroke::new(if selected { 1.6_f32 } else { 1. }, line),
                    egui::StrokeKind::Inside,
                );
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
                if selected {
                    let marker = rect.right_top() + vec2(-36., 23.);
                    painter.circle_filled(marker, 8., p.primary);
                    draw_icon(ui, marker, 11., Icon::Check, p.contrast());
                }
                let left = rect.left_top();
                let icon_at = left + vec2(if material.is_some() { 25. } else { 22. }, 23.);
                let indent = if material.is_some() { 43. } else { 38. };
                draw_icon(
                    ui,
                    icon_at,
                    17.,
                    icon,
                    if material.is_some() && selected {
                        p.accent
                    } else {
                        p.secondary()
                    },
                );
                let label = compact_label(
                    ui,
                    app_name(client),
                    size.x - indent - if selected { 50. } else { 27. },
                    heading(13.2),
                    p.text,
                );
                painter.galley(
                    left + vec2(indent, CLIENT_TITLE_Y - label.size().y * 0.5),
                    label,
                    p.text,
                );
                painter.circle_filled(rect.right_top() + vec2(-17., 23.), 3., color);
                let label =
                    provider.layout(ui, size.x - 28., FontId::proportional(12.3), p.secondary());
                painter.galley(
                    left + vec2(14., CLIENT_LINE_Y - label.size().y * 0.5),
                    label,
                    p.secondary(),
                );
                let c = if managed { p.good } else { p.secondary() };
                let badge = painter.layout_no_wrap(route.to_owned(), FontId::proportional(11.4), c);
                let chip = Rect::from_min_size(
                    rect.right_bottom() - vec2(26. + badge.size().x, 33.),
                    vec2(badge.size().x + 12., 20.),
                );
                if material.is_none() {
                    painter.rect(
                        chip,
                        4.,
                        p.bg,
                        Stroke::new(1_f32, p.border),
                        egui::StrokeKind::Inside,
                    );
                }
                let badge_at = chip.center() - badge.size() * 0.5;
                painter.galley(
                    if material.is_some() {
                        badge_at + vec2(6., 0.)
                    } else {
                        badge_at
                    },
                    badge,
                    c,
                );
                let code = compact_label(
                    ui,
                    model,
                    chip.left() - left.x - 32.,
                    FontId::monospace(11.4),
                    p.secondary(),
                );
                let rect =
                    Rect::from_min_size(left + vec2(14., 64.), vec2(code.size().x + 12., 20.));
                if material.is_none() {
                    painter.rect(
                        rect,
                        4.,
                        p.faint,
                        Stroke::new(1_f32, p.border),
                        egui::StrokeKind::Inside,
                    );
                }
                let code_at = rect.center() - code.size() * 0.5;
                painter.galley(
                    if material.is_some() {
                        code_at - vec2(6., 0.)
                    } else {
                        code_at
                    },
                    code,
                    p.secondary(),
                );
            }
        });
    }
}
fn summary(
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
    let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), 69.), Sense::hover());
    let painter = ui.painter();
    if let Some(skin) = glass::skin(ui.ctx()) {
        painter.add(skin.card(rect));
    } else {
        painter.rect(
            rect,
            9.,
            p.faint,
            Stroke::new(1_f32, p.border),
            egui::StrokeKind::Inside,
        );
    }
    let base = rect.left_top();
    let available = rect.width() - if codex { 155. } else { 0. };
    let role = if !official && connection::aggregate(app, &app.client).is_some() {
        "聚合主线路"
    } else {
        "当前供应商"
    };
    let title = format!("{} · {role}", app_name(&app.client));
    for (i, (label, value, weight)) in [
        (title.as_str(), name.as_str(), 0.),
        (
            if active.is_some_and(|v| v["modelPending"] == true) {
                "客户端文件"
            } else {
                "默认模型"
            },
            model,
            0.365,
        ),
        ("本地状态", state, 0.68),
    ]
    .into_iter()
    .enumerate()
    {
        let from = base + vec2(weight * available, 0.);
        if i != 0 {
            painter.vline(
                from.x,
                (from.y + 14.)..=(from.y + 55.),
                Stroke::new(1_f32, p.strong_border()),
            );
        }
        painter.text(
            from + vec2(15., 22.),
            Align2::LEFT_CENTER,
            label,
            FontId::proportional(11.5),
            p.muted,
        );
        let indent = if i == 2 { 29. } else { 15. };
        if i == 2 {
            painter.circle_filled(from + vec2(17., 45.), 3., color);
        }
        let font = if i == 1 {
            FontId::monospace(12.)
        } else {
            heading(13.2)
        };
        let room = available * (if i == 0 { 0.365 } else { 0.315 }) - indent - 12.;
        let galley = if i == 0 {
            let line = source.layout(ui, room, font, p.text);
            if line.text() != value {
                let bounds = Rect::from_min_size(from + vec2(indent, 33.), vec2(room.max(0.), 23.));
                ui.interact(bounds, ui.id().with("当前来源全名"), Sense::hover())
                    .on_hover_text(value);
            }
            line
        } else {
            compact_label(ui, value, room, font, p.text)
        };
        painter.galley(
            from + vec2(indent, 45. - galley.size().y * 0.5),
            galley,
            p.text,
        );
    }
    if codex {
        let b = Rect::from_center_size(rect.right_center() - vec2(79., 0.), vec2(128., 32.));
        let r = ui
            .interact(b, ui.id().with("官方账户入口"), Sense::click())
            .on_hover_cursor(egui::CursorIcon::PointingHand);
        painter.rect(
            b,
            6.,
            p.panel,
            Stroke::new(
                1_f32,
                if r.hovered() {
                    p.muted
                } else if glass::skin(ui.ctx()).is_some() {
                    p.border
                } else {
                    p.strong_border()
                },
            ),
            egui::StrokeKind::Inside,
        );
        draw_icon(
            ui,
            b.left_center() + vec2(18., 0.),
            14.,
            Icon::Users,
            p.text,
        );
        painter.text(
            b.left_center() + vec2(31., 0.),
            Align2::LEFT_CENTER,
            "账号与对话",
            heading(12.),
            p.text,
        );
        if r.clicked() {
            app.go_tab(Page::Usage, 1)
        }
    }
}
fn toolbar(ui: &mut Ui, icon: Icon, label: &str) -> bool {
    let p = palette(ui);
    let resp = button(ui, format!("       {label}"));
    draw_icon(
        ui,
        resp.rect.left_center() + vec2(18., 0.),
        14.,
        icon,
        p.text,
    );
    resp.clicked()
}
pub(super) fn show(app: &mut Studio, ui: &mut Ui) {
    let providers = app.data("providers");
    let overview = app.data("overview");
    let status = app.data("status");
    let p = palette(ui);
    if let Some(Ok(saved)) = app.take_result("保存供应商") {
        if !s(&saved, "appType").is_empty() {
            app.client = s(&saved, "appType").into();
        }
        app.providers.clear_sensitive();
        app.providers.saved(&saved);
    }
    if let Some(Ok(_)) = app.take_result("启用服务") {
        app.providers.saved_id = None;
    }
    if let Some(Ok(reason)) = app.take_result("刷新模型") {
        let err = arr(&reason["errors"]).len();
        app.notice(format!(
            "已刷新 {} 条配置，新增 {} 个模型，{} 条未刷新。",
            display(&reason["updatedCount"]),
            arr(&reason["addedModels"]).len(),
            err
        ));
    }
    if let Some(Ok(result)) = app.take_result("探测供应商")
        && let Some(id) = result["providerId"].as_str()
    {
        app.providers.tests.insert(id.to_owned(), result);
        // 旧卡片保留到刷新结果到达，避免测速结束后列表高度瞬间归零、滚动回顶部。
        app.reload("providers", "/api/providers");
    }
    if let Some(Ok(_)) = app.take_result("保存上下文") {
        app.providers.context = None;
    }
    let actions = |app: &mut Studio, ui: &mut Ui| {
        if toolbar(ui, Icon::Routes, "跨协议路由") {
            app.go_tab(Page::Proxy, 2)
        }
        if toolbar(ui, Icon::Users, "接续 Codex 对话") {
            app.go_tab(Page::Usage, 1)
        }
    };
    if ui.available_width() < 405. {
        section(ui, "客户端总览");
        ui.horizontal_wrapped(|ui| actions(app, ui));
    } else {
        ui.horizontal(|ui| {
            section(ui, "客户端总览");
            right(ui, |ui| actions(app, ui));
        });
    }
    client_cards(app, ui, &providers, &overview, &status);
    let active = arr(&overview["liveCliStates"])
        .iter()
        .find(|v| v["appType"] == app.client);
    let official = active.is_some_and(|v| v["codexOfficial"] == true);
    let count = arr(&providers)
        .iter()
        .filter(|v| v["appType"] == app.client)
        .count();
    let current = arr(&providers)
        .iter()
        .find(|v| v["appType"] == app.client && v["isCurrent"] == true);
    if app.error("overview").is_some() {
        app.feedback(ui, "overview");
    }
    ui.add_space(10.);
    let name = app_name(&app.client);
    let empty_start =
        count == 0 && !official && !providers.is_null() && app.error("providers").is_none();
    if !empty_start {
        summary(app, ui, active, current, official);
        ui.add_space(10.);
    }
    if let (Some(live), Some(row)) = (active, current)
        && live["modelPending"] == true
        && live["providerId"] == row["id"]
        && !official
    {
        ui.horizontal_wrapped(|ui| {
            ui.colored_label(p.warn, "模型待同步");
            ui.label(format!(
                "客户端文件：{}　同步后：{}",
                short(s(live, "model"), 44),
                short(live["modelOnSync"].as_str().unwrap_or("请预览配置"), 44)
            ));
            if app.providers.saved_id.as_deref() == row["id"].as_str() {
                return;
            }
            if button(ui, "预览同步").clicked() {
                app.preview_provider(row);
            }
            if button(ui, "同步到客户端").clicked() {
                confirm_switch(app, row, true, true);
            }
        });
        ui.add_space(6.);
    }
    let saved = app.providers.saved_id.as_deref().and_then(|pid| {
        arr(&providers)
            .iter()
            .find(|r| r["id"] == pid && r["appType"] == app.client)
    });
    if let Some(row) = saved {
        saved_actions(app, ui, row, official);
        ui.add_space(8.);
    } else if !providers.is_null() {
        app.providers.saved_id = None;
    }
    if app.client == "gpt-native" && current.is_some() && status["running"] != true {
        ui.horizontal_wrapped(|ui| {
            hint(ui, "虚拟路由已保存。启动本地代理后才能转发请求。");
            if button(ui, "查看本地代理").clicked() {
                app.goto(Page::Proxy);
            }
        });
    }
    if app.client == "codex" && !official && current.is_some() {
        context_bar(app, ui, true);
        ui.add_space(10.);
    }
    if !empty_start {
        ui.horizontal_wrapped(|ui| {
            section(ui, &format!("{name} 供应商"));
            chip(ui, &count.to_string(), p.muted);
            right(ui, |ui| {
                if primary(ui, "＋  添加配置").clicked() {
                    app.edit_provider(None)
                }
                if toolbar(ui, Icon::Folder, "从分组添加") {
                    app.goto(Page::Groups)
                }
                if count > 0
                    && app.providers.search.is_empty()
                    && ui
                        .add_enabled_ui(!app.busy("刷新模型"), |ui| {
                            icon_button(ui, Icon::Refresh, "刷新全部供应商模型")
                        })
                        .inner
                        .clicked()
                {
                    app.action(
                        "刷新模型",
                        "POST",
                        "/api/providers/refresh-models",
                        json!({}),
                        "",
                        &["providers", "overview"],
                    );
                }
            });
        });
    }
    if let Some(live) = active {
        if !arr(&live["warnings"]).is_empty() {
            for item in arr(&live["warnings"]) {
                ui.colored_label(p.warn, display(item));
            }
        } else if count > 0
            && live["detected"] == true
            && live["providerId"].is_null()
            && !official
            && app.client != "gpt-native"
        {
            hint(ui, "检测到客户端已有其他配置。切换前可预览差异并创建备份。");
        }
    }
    app.feedback(ui, "providers");
    app.feedback(ui, "刷新模型");
    app.feedback(ui, "探测供应商");
    if count > 4 && filter(ui, &mut app.providers.search, "筛选名称或模型").changed() {
        app.providers.page = 0;
    }
    let keyword = app.providers.search.to_lowercase();
    let mut list = arr(&providers)
        .iter()
        .filter(|r| r["appType"] == app.client)
        .filter(|r| {
            keyword.is_empty()
                || count <= 4
                || [s(r, "name"), s(r, "model"), s(r, "phuketGroupName")]
                    .iter()
                    .any(|t| t.to_lowercase().contains(&keyword))
        })
        .collect::<Vec<_>>();
    list.sort_by_key(|v| v["isCurrent"] != true);
    if list.is_empty() && !app.busy("providers") && app.error("providers").is_none() {
        if count == 0 {
            card(ui, |ui| {
                ui.vertical_centered(|ui| {
                    ui.add_space(6.);
                    let (r, _) = ui.allocate_exact_size(Vec2::splat(54.), Sense::hover());
                    ui.painter().circle_filled(r.center(), 26., p.soft);
                    draw_icon(ui, r.center(), 24., Icon::Stack, p.accent);
                    section(ui, &format!("为 {name} 添加第一条线路"));
                    hint(ui, "登录后可以直接选分组和已有密钥，或手动添加兼容服务。");
                    ui.add_space(5.);
                    let w = ui.available_width();
                    ui.horizontal(|ui| {
                        ui.add_space((w / 2. - 129.).max(0.));
                        if primary(ui, "选择分组").clicked() {
                            app.goto(Page::Groups)
                        }
                        if button(ui, "自定义服务地址").clicked() {
                            app.edit_provider(None)
                        }
                    });
                    if app.client == "codex" {
                        let text = RichText::new("使用 Codex 官方账号");
                        let link = if glass::skin(ui.ctx()).is_some() {
                            text.underline()
                        } else {
                            text
                        };
                        if ui.link(link).clicked() {
                            app.go_tab(Page::Usage, 1)
                        }
                    }
                    ui.add_space(8.);
                });
            });
        } else {
            empty(ui, "未匹配到配置", "请更换关键词或清除筛选。");
        }
    }
    let cols = if ui.available_width() < 655. { 1 } else { 2 };
    let per_page = cols * 6;
    let pages = list.len().div_ceil(per_page).max(1);
    app.providers.page = app.providers.page.min(pages - 1);
    if pages > 1 {
        ui.horizontal(|ui| {
            hint(
                ui,
                &format!(
                    "共 {} 项 · 第 {} / {} 页",
                    list.len(),
                    app.providers.page + 1,
                    pages
                ),
            );
            right(ui, |ui| {
                if ui
                    .add_enabled_ui(app.providers.page + 1 < pages, |ui| button(ui, "下一页"))
                    .inner
                    .clicked()
                {
                    app.providers.page += 1;
                }
                if ui
                    .add_enabled_ui(app.providers.page > 0, |ui| button(ui, "上一页"))
                    .inner
                    .clicked()
                {
                    app.providers.page -= 1;
                }
            });
        });
    }
    let start = app.providers.page * per_page;
    for pair in list[start..(start + per_page).min(list.len())].chunks(cols) {
        ui.scope(|ui| {
            ui.spacing_mut().item_spacing.x = 12.;
            ui.columns(cols, |columns| {
                for (column, row) in columns.iter_mut().zip(pair) {
                    column.push_id(s(row, "id"), |ui| provider_card(app, ui, row, official));
                }
            });
        });
    }
    if app.client == "codex" && current.is_none() && !official && !providers.is_null() {
        ui.add_space(10.);
        ui.collapsing("高级设置 · Codex 上下文", |ui| {
            context_bar(app, ui, false)
        });
    }
    app.provider_overlay(ui.ctx());
}
fn provider_card(app: &mut Studio, ui: &mut Ui, row: &Value, official: bool) {
    let p = palette(ui);
    let material = glass::skin(ui.ctx());
    let id = s(row, "id");
    let activated = row["isCurrent"] == true && !official;
    let root = format!("/api/providers/{id}");
    let mut queuing = row["inFailoverQueue"] == true;
    let writable = app.client != "gpt-native";
    Frame::new()
        .fill(p.panel)
        .shadow(elevated(ui))
        .stroke(Stroke::new(
            1_f32,
            if activated {
                p.strong_border()
            } else {
                p.border
            },
        ))
        .corner_radius(9.)
        .inner_margin(14.)
        .show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            ui.spacing_mut().item_spacing = vec2(6., 7.);
            let w = ui.available_width();
            ui.horizontal(|ui| {
                ui.spacing_mut().interact_size.y = 21.;
                let title = connection::Source::provider(app, &app.client, row);
                let room = w - if activated || (official && row["isCurrent"] == true) {
                    156.
                } else {
                    96.
                };
                let galley = title.layout(ui, room, heading(14.), p.text);
                let (label, resp) =
                    ui.allocate_exact_size(vec2(galley.size().x, 21.), Sense::hover());
                ui.painter().galley(
                    label.left_center() - vec2(0., galley.size().y / 2.),
                    galley,
                    p.text,
                );
                resp.on_hover_text(title.full());
                if activated {
                    let (b, _) = ui.allocate_exact_size(vec2(55., 21.), Sense::hover());
                    if material.is_none() {
                        ui.painter().rect(
                            b,
                            12.,
                            p.faint,
                            Stroke::new(1_f32, p.strong_border()),
                            egui::StrokeKind::Inside,
                        );
                    }
                    draw_icon(
                        ui,
                        b.left_center() + vec2(13., 0.),
                        11.,
                        Icon::Check,
                        if material.is_some() { p.accent } else { p.text },
                    );
                    ui.painter().text(
                        b.left_center() + vec2(23., 0.),
                        Align2::LEFT_CENTER,
                        "当前",
                        heading(11.5),
                        if material.is_some() { p.accent } else { p.text },
                    );
                } else if official && row["isCurrent"] == true {
                    chip(ui, "已保留", p.muted);
                }
                right(ui, |ui| {
                    let (text, c) = if row["lastTestOk"] == false {
                        ("测速异常".to_owned(), p.bad)
                    } else if row["lastLatencyMs"].is_number() {
                        (format!("{} ms", display(&row["lastLatencyMs"])), p.good)
                    } else {
                        ("未测速".to_owned(), p.muted)
                    };
                    let (rect, _) = ui.allocate_exact_size(
                        vec2(45. + text.chars().count() as f32 * 6.5, 21.),
                        Sense::hover(),
                    );
                    if material.is_none() {
                        ui.painter().rect(
                            rect,
                            11.,
                            p.faint,
                            Stroke::new(1_f32, p.border),
                            egui::StrokeKind::Inside,
                        );
                    }
                    draw_icon(ui, rect.left_center() + vec2(13., 0.), 12., Icon::Timer, c);
                    ui.painter().text(
                        rect.left_center() + vec2(23., 0.),
                        Align2::LEFT_CENTER,
                        text,
                        FontId::proportional(11.5),
                        c,
                    );
                });
            });
            ui.add(
                Label::new(
                    RichText::new(s(row, "baseUrl"))
                        .monospace()
                        .size(11.6)
                        .color(p.muted),
                )
                .truncate(),
            );
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().interact_size.y = 21.;
                let protocol = s(row, "protocol");
                chip(
                    ui,
                    if protocol == "openai-responses" {
                        "GPT Responses"
                    } else {
                        protocol_name(protocol)
                    },
                    p.muted,
                );
                let model = s(row, "model");
                if !model.is_empty() {
                    chip(ui, &short(model, 30), p.muted);
                }
                let group = s(row, "phuketGroupName");
                if !group.is_empty() {
                    let rate = row["rateMultiplier"]
                        .as_f64()
                        .map(|v| format!(" · {v}×"))
                        .unwrap_or_default();
                    chip(ui, &format!("{}{rate}", short(group, 22)), p.muted);
                }
                if app.data("fast")["ultraFastProviderId"] == id {
                    chip(ui, "UltraFast 通道", p.text);
                }
            });
            if let Some(map) = row["claudeModelMap"].as_object() {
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
            if let Some(t) = app.providers.tests.get(id) {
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
            if !summary.is_empty() {
                hint(ui, &short(summary, 144));
            }
            ui.horizontal(|ui| {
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
            ui.separator();
            let mut activate = None;
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing.x = 4.;
                ui.spacing_mut().button_padding.x = 7.;
                if !activated || writable {
                    let label = if official {
                        "切到供应商"
                    } else if activated {
                        "同步写入"
                    } else {
                        "切换启用"
                    };
                    if (if activated {
                        button(ui, label)
                    } else {
                        primary(ui, label)
                    })
                    .clicked()
                    {
                        activate = Some(writable)
                    }
                    if writable
                        && button(ui, "∨")
                            .on_hover_text("切换选项与默认模型")
                            .clicked()
                    {
                        let active = app.providers.options.as_deref() == Some(id);
                        app.providers.options = if active { None } else { Some(id.to_owned()) };
                    }
                }
                if button(ui, "测速").clicked() {
                    app.action(
                        "探测供应商",
                        "POST",
                        &format!("{root}/test"),
                        json!({}),
                        "",
                        &[],
                    );
                }
                if button(ui, "预览").on_hover_text("配置差异预览").clicked() {
                    app.preview_provider(row);
                }
                if button(ui, "编辑").clicked() {
                    app.edit_provider(Some(row))
                }
                if ui
                    .add_enabled_ui(row["isCurrent"] != true, |ui| danger(ui, "删除"))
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
}
fn confirm_switch(app: &mut Studio, row: &Value, activated: bool, apply: bool) {
    let root = format!("/api/providers/{}", s(row, "id"));
    let official = apply
        && app.client == "codex"
        && arr(&app.data("overview")["liveCliStates"])
            .iter()
            .any(|v| v["appType"] == "codex" && v["codexOfficial"] == true);
    let aggregate = connection::aggregate(app, &app.client);
    if let Some(data) = &aggregate
        && !activated
        && (!apply || !arr(&data["providerIds"]).contains(&row["id"]))
    {
        app.warn("请先在「聚合」中勾选这家供应商并应用，或退出聚合再切换。");
        return;
    }
    let title = if activated {
        "同步写入客户端"
    } else {
        "切换供应商"
    };
    let action = if official {
        "将从官方订阅切到供应商 API，按供应商计费。请在应用后重载 Codex。"
    } else if aggregate.is_some() && !activated {
        "将改用此主线路并同步聚合目录。原名模型会切到新主线路，旧模型别名可能失效。请重载客户端后重新选模型。"
    } else if apply {
        "将按偏好备份并更新客户端配置，重启对应客户端后生效。"
    } else {
        "仅修改工作台的当前供应商，不写入客户端文件。"
    };
    app.confirm(
        title,
        &format!("{}  →  {}\n{action}", app_name(&app.client), s(row, "name")),
        "启用服务",
        "POST",
        &format!("{root}/activate"),
        json!({"applyToSystem":apply}),
        if apply {
            "客户端配置已同步。"
        } else {
            "已切换供应商，未写入客户端。"
        },
        &["providers", "overview", "status", "accounts", "fast"],
    );
    if official && let Some(confirm) = &mut app.modal {
        confirm.api_consent = Some(false);
    }
}
fn saved_actions(app: &mut Studio, ui: &mut Ui, row: &Value, official: bool) {
    let active = row["isCurrent"] == true && !official;
    let writable = app.client != "gpt-native";
    let p = palette(ui);
    let frame = Frame::new()
        .fill(p.panel)
        .stroke(Stroke::new(1_f32, p.strong_border()))
        .corner_radius(9.)
        .inner_margin(12.)
        .show(ui, |ui| {
            ui.set_min_width(ui.available_width().max(0.));
            ui.horizontal_wrapped(|ui| {
                chip(
                    ui,
                    if active {
                        "已保存"
                    } else {
                        "已保存 · 未启用"
                    },
                    p.accent,
                );
                let title = connection::Source::provider(app, &app.client, row);
                let room =
                    (ui.available_size_before_wrap().x - if active { 4. } else { 140. }).max(130.);
                let galley = title.layout(ui, room, heading(13.5), p.text);
                let (rect, response) = ui.allocate_exact_size(galley.size(), Sense::hover());
                ui.painter().galley(rect.min, galley, p.text);
                response.on_hover_text(title.full());
                if !active {
                    hint(ui, "当前线路未改变。");
                }
            });
            ui.horizontal_wrapped(|ui| {
                if button(ui, "预览配置").clicked() {
                    app.preview_provider(row);
                }
                if (!active || writable)
                    && ui
                        .add_enabled_ui(!app.busy("启用服务"), |ui| {
                            primary(
                                ui,
                                if active {
                                    "同步写入"
                                } else {
                                    "切换启用"
                                },
                            )
                        })
                        .inner
                        .clicked()
                {
                    confirm_switch(app, row, active, writable);
                }
                if button(ui, "稍后处理")
                    .on_hover_text("收起操作栏，不更改客户端文件。")
                    .clicked()
                {
                    app.providers.saved_id = None;
                }
            });
        });
    if std::mem::take(&mut app.providers.reveal_saved) {
        frame.response.scroll_to_me(Some(Align::Center));
    }
}
fn ctx_label(v: &Value) -> String {
    match v.as_u64() {
        Some(n) if n % 1_000_000 == 0 => format!("{}M", n / 1_000_000),
        Some(n) if n % 1_000 == 0 => format!("{}K", n / 1_000),
        Some(n) => n.to_string(),
        None => "跟随模型默认".into(),
    }
}
fn context_bar(app: &mut Studio, ui: &mut Ui, can_write: bool) {
    let fast = app.data("fast");
    let p = palette(ui);
    let mut fields = app.providers.context.clone().unwrap_or_else(|| {
        (
            fast["codexContextWindow"]
                .as_u64()
                .map(|n| n.to_string())
                .unwrap_or_default(),
            fast["codexAutoCompactTokenLimit"]
                .as_u64()
                .map(|n| n.to_string())
                .unwrap_or_default(),
        )
    });
    let mut changed = false;
    let mut submit = false;
    Frame::new().fill(p.panel).shadow(elevated(ui)).stroke(Stroke::new(1_f32,p.border)).corner_radius(9.).inner_margin(Margin::symmetric(12,8)).show(ui,|ui|{
        let width=ui.available_width();ui.set_min_width(width);
        ui.spacing_mut().item_spacing=vec2(8.,6.);
        ui.spacing_mut().interact_size.y=28.;
        ui.horizontal_wrapped(|ui|{
            let (i,_)=ui.allocate_exact_size(vec2(14.,15.),Sense::hover());
            draw_icon(ui,i.center(),14.,Icon::Settings,p.secondary());
            ui.label(RichText::new("Codex 上下文").font(heading(13.)));
            let selected=if fields.0.is_empty(){0}else{fields.0.parse::<u64>().unwrap_or(u64::MAX)};
            ui.scope(|ui|{
                ui.spacing_mut().interact_size.y=24.;
                ui.spacing_mut().item_spacing.x=1.;
                let segment_stroke = if glass::skin(ui.ctx()).is_some() { Color32::TRANSPARENT } else { p.border };
                Frame::new().fill(p.faint).corner_radius(8.).stroke(Stroke::new(1_f32,segment_stroke)).inner_margin(3.).show(ui,|ui|{
                    ui.horizontal(|ui|{
                        for (key,name) in [(0,"跟随默认"),(200000,"200K"),(272000,"272K"),(500000,"500K"),(1000000,"1M"),(1050000,"1.05M")]{
                            let on=key==selected;
                            let label=RichText::new(name).font(if on{heading(11.9)}else{FontId::proportional(12.)}).color(if on{p.text}else{p.secondary()});
                            let b=Button::new(label).min_size(vec2(0.,24.)).corner_radius(6.).fill(if on{p.panel}else{Color32::TRANSPARENT}).stroke(if on{Stroke::new(1_f32,p.strong_border())}else{Stroke::NONE});
                            if ui.add(b).on_hover_cursor(egui::CursorIcon::PointingHand).clicked(){
                                fields=(if key==0{String::new()}else{key.to_string()},String::new());changed=true;
                            }
                        }
                    });
                });
            });
            if width>735.{chip(ui,&ctx_label(&fast["codexContextWindow"]),p.muted);}
            right(ui,|ui|{
                let label=if can_write{"保存并同步到 Codex"}else{"保存偏好"};
                let b=Button::new(RichText::new(label).font(heading(12.)).color(p.contrast())).fill(p.primary).min_size(vec2(0.,28.)).corner_radius(6.);
                submit=ui.add_enabled(!app.busy("保存上下文"),b).on_hover_cursor(egui::CursorIcon::PointingHand).clicked();
            });
        });
        let left=ui.cursor().left();let y=ui.cursor().top();
        ui.painter().hline(left..=(left+width),y,Stroke::new(1_f32,p.border));
        ui.add_space(3.);
        ui.horizontal_wrapped(|ui|{
            let text=|s:&str|RichText::new(s).size(12.).color(p.secondary());
            ui.label(text("上下文窗口 (tokens)"));
            changed|=ui.add(TextEdit::singleline(&mut fields.0).hint_text("留空跟随模型默认").font(FontId::proportional(12.)).margin(Margin::symmetric(8,5)).desired_width(132.)).changed();
            ui.label(text("自动压缩阈值 (tokens)"));
            changed|=ui.add(TextEdit::singleline(&mut fields.1).hint_text("留空默认约 90%").font(FontId::proportional(12.)).margin(Margin::symmetric(8,5)).desired_width(132.)).changed();
            if let Ok(window)=fields.0.parse::<u64>()&&ui.small_button("设为 90%").clicked(){fields.1=(window.saturating_mul(9)/10).to_string();changed=true;}
            if app.providers.context.is_some()&&ui.small_button("撤销修改").clicked(){app.providers.context=None;changed=false;}
        });
        ui.label(RichText::new(if can_write{"同步写入 ~/.codex/config.toml（model_context_window / model_auto_compact_token_limit）与模型目录，重启 Codex 生效。"}else{"保存为本地偏好，启用并同步 Codex 供应商后生效。"}).size(12.).color(p.secondary()));
    });
    if changed {
        app.providers.context = Some(fields.clone());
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

impl Editor {
    fn merge_models(&mut self, extra: impl IntoIterator<Item = String>) {
        let mut known: HashSet<_> = self.models.iter().cloned().collect();
        for name in extra {
            if !name.is_empty() && known.insert(name.clone()) {
                self.models.push(name);
            }
        }
        if self.model.is_empty() {
            self.model =
                crate::cloud::recommended(&self.models, &self.protocol).unwrap_or_default();
        }
    }
    fn group_changed(&self) -> bool {
        self.group != self.old_group
    }
    fn address_changed(&self) -> bool {
        self.base.trim().trim_end_matches('/') != self.original.trim_end_matches('/')
    }
    fn pick_source(&mut self, group: Option<&Value>, logged: bool) {
        let next_group = group.and_then(|g| g["id"].as_i64());
        if self.group == next_group {
            return;
        }
        self.group = next_group;
        self.key.clear();
        self.binding.clear();
        self.fast = None;
        self.claude = json!({});
        self.models.clear();
        self.model.clear();
        let Some(g) = group else {
            self.base.clear();
            self.protocol = protocol_for(&self.app).into();
            return;
        };
        if !groups::group_supports(g, &self.app)
            && self.id.is_empty()
            && let Some(client) = arr(&g["supportedAppTypes"]).iter().find_map(Value::as_str)
        {
            self.app = client.to_string()
        }
        self.protocol = groups::catalog::protocol(g, &self.app).into();
        self.base = groups::catalog::endpoint(g, &self.protocol);
        self.models = crate::cloud::allowed_models(g);
        self.model = crate::cloud::recommended(&self.models, &self.protocol).unwrap_or_default();
        if self.app == "claude" {
            self.claude = crate::cloud::claude_map(&self.models);
        }
        if self.name.is_empty() || self.id.is_empty() && self.name == self.last_label {
            self.name = s(g, "name").to_owned();
        }
        self.last_label = s(g, "name").into();
        if logged && (self.group_changed() || self.address_changed()) {
            self.binding = "auto".into();
        }
    }
    fn form(&self, group: Option<&Value>) -> Value {
        let mut params = json!({"name":self.name.trim(),"baseUrl":self.base.trim(),"protocol":self.protocol,"inFailoverQueue":self.backup,"priority":self.priority,
                                "notes":self.notes,"availableModels":self.models});
        if !self.model.trim().is_empty() {
            params["model"] = json!(self.model.trim())
        } else if self.group_changed() && !self.id.is_empty() {
            params["model"] = Value::Null;
        }
        if self.app == "claude" {
            params["claudeModelMap"] = self.claude.clone();
        }
        if self.id.is_empty() {
            params["appType"] = json!(self.app);
        }
        if let Some(g) = group {
            params["phuketGroupId"] = g["id"].clone();
            for (source, dest) in [("name", "phuketGroupName"), ("platform", "phuketPlatform")] {
                if !s(g, source).is_empty() {
                    params[dest] = g[source].clone();
                }
            }
            if let Some(rate) =
                groups::catalog::sale_rate(g).or_else(|| g["rate_multiplier"].as_f64())
            {
                params["rateMultiplier"] = json!(rate);
            }
        } else if self.old_group.is_some() && (self.group.is_none() || self.address_changed()) {
            params["phuketGroupId"] = Value::Null;
        }
        if let Some(f) = self.fast.as_ref() {
            params["codexFastConfig"] = f.clone()
        } else if self.previous_fast {
            params["codexFastConfig"] = Value::Null;
        }
        if let Ok(key_id) = self.binding.parse::<i64>() {
            params["phuketKeyId"] = json!(key_id);
        } else if self.binding == "new" {
            params["autoCreatePhuketKey"] = json!(true);
        } else if self.binding.is_empty() && !self.key.trim().is_empty() {
            params["apiKey"] = json!(self.key.trim());
        }
        params
    }
    fn save_enabled(&self, group: Option<&Value>, logged: bool) -> bool {
        let same = !self.id.is_empty() && !self.address_changed() && !self.group_changed();
        let has_source =
            (!self.binding.is_empty() && logged && group.is_some()) || !self.key.trim().is_empty();
        !self.name.trim().is_empty()
            && !self.base.trim().is_empty()
            && (same || has_source)
            && (!self.group_changed() || self.group.is_none() || group.is_some())
    }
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
    ui.horizontal_wrapped(|ui| {
        ui.label("配置来源");
        if select_width(
            ui,
            "供应商分组",
            &mut group_id,
            &options,
            "选择分组",
            if new { 245. } else { 342. },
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
            ui.label("客户端");
            if select_width(
                ui,
                "目标客户端",
                &mut state.app,
                &clients,
                "选择客户端",
                168.,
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
        if icon_button(ui, Icon::Refresh, "重新获取分组和可用密钥").clicked() {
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
    fn preview_provider(&mut self, row: &Value) {
        let id = s(row, "id");
        self.invalidate("预览差异");
        self.providers.preview = Some(id.to_owned());
        self.request(
            "预览差异",
            "GET",
            &format!("/api/providers/{id}/preview-diff"),
            json!({}),
        );
    }
    pub(super) fn edit_provider(&mut self, old: Option<&Value>) {
        let app = self.client.clone();
        let row = old.unwrap_or(&Value::Null);
        let endpoint = if old.is_some() {
            s(row, "baseUrl").to_owned()
        } else {
            String::new()
        };
        self.providers.editor = Some(Editor {
            app: app.clone(),
            id: s(row, "id").into(),
            name: s(row, "name").into(),
            base: endpoint.clone(),
            original: endpoint,
            masked: s(row, "maskedKey").into(),
            protocol: if old.is_none() {
                protocol_for(&app)
            } else {
                s(row, "protocol")
            }
            .into(),
            model: s(row, "model").into(),
            models: crate::api::model_names(row),
            notes: s(row, "notes").into(),
            priority: row["priority"].as_i64().unwrap_or(100),
            backup: row["inFailoverQueue"] == true,
            group: row["phuketGroupId"].as_i64(),
            old_group: row["phuketGroupId"].as_i64(),
            last_label: s(row, "phuketGroupName").to_owned(),
            claude: row
                .get("claudeModelMap")
                .filter(|v| v.is_object())
                .cloned()
                .unwrap_or_else(|| json!({})),
            fast: row
                .get("codexFastConfig")
                .filter(|v| v.is_object())
                .cloned(),
            previous_fast: row["codexFastConfig"].is_object(),
            ..Default::default()
        });
        self.invalidate("保存供应商");
        self.invalidate("编辑器.刷新模型");
        self.invalidate("编辑器.刷新分组");
    }
    fn provider_overlay(&mut self, ctx: &egui::Context) {
        if let Some(mut state) = self.providers.editor.take() {
            let mut keep = true;
            let auth = self.data("auth");
            let logged = auth["authenticated"] == true;
            self.load("groups", "/api/phuket/groups");
            let groups = self.data("groups");
            let modal = egui::Modal::new(Id::new("供应商编辑器")).show(ctx, |ui| {
                let p = palette(ui);
                ui.set_width((ctx.content_rect().width() - 80.).min(610.));
                ui.spacing_mut().item_spacing.y = 8.;
                let new = state.id.is_empty();
                ui.horizontal(|ui| {
                    section(
                        ui,
                        if new {
                            "添加配置"
                        } else {
                            "编辑供应商"
                        },
                    );
                    chip(ui, app_name(&state.app), p.accent);
                    right(ui, |ui| {
                        if button(ui, "关闭").clicked() {
                            keep = false;
                        }
                        if new && button(ui, "从分组选择").clicked() {
                            keep = false;
                            self.goto(Page::Groups)
                        }
                    });
                });
                ui.separator();
                ScrollArea::vertical()
                    .max_height((ctx.content_rect().height() - 185.).max(320.))
                    .id_salt("供应商字段")
                    .show(ui, |ui| {
                        ui.set_min_width(ui.available_width());
                        choose_group(self, ui, &mut state, &groups, &auth);
                        ui.label("显示名称");
                        input(ui, &mut state.name, "例如：日常开发");
                        if state.app == "deepseek-harness" && state.group.is_none() {
                            let items = ["openai-responses", "anthropic-messages", "gemini-native"]
                                .into_iter()
                                .map(|v| (v.into(), protocol_name(v).into()))
                                .collect::<Vec<_>>();
                            select(ui, "协议类型", &mut state.protocol, &items, "选择协议");
                        } else {
                            hint(ui, protocol_name(&state.protocol));
                        }
                        ui.label("服务地址");
                        ui.add_enabled_ui(state.group.is_none(), |ui| {
                            input(
                                ui,
                                &mut state.base,
                                if state.protocol == "openai-responses" {
                                    "https://example.com/v1"
                                } else {
                                    "https://example.com"
                                },
                            );
                        });
                        let changed = state.address_changed() || state.group_changed();
                        if let Some(group) = state.group.filter(|_| logged) {
                            self.load_with(
                                "keys",
                                "/api/phuket/keys",
                                json!({"page":1,"pageSize":50}),
                            );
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
                            if state.binding == "auto"
                                && (!keys.is_null() || self.error("keys").is_some())
                            {
                                state.binding =
                                    options.get(1).map(|(id, _)| id.clone()).unwrap_or_default();
                            }
                            options.push(("new".into(), "新建同组密钥".into()));
                            if state.binding == "auto" {
                                hint(ui, "正在读取此分组已有的密钥…");
                            } else if select(
                                ui,
                                "供应商密钥",
                                &mut state.binding,
                                &options,
                                "选择密钥",
                            ) {
                                state.key.clear();
                            }
                            if state.binding == "new" {
                                hint(ui, "保存时将在当前账号下新建一把同名密钥。");
                            }
                            if self.error("keys").is_some() {
                                self.feedback(ui, "keys");
                            }
                        } else {
                            state.binding.clear();
                        }
                        if state.binding.is_empty() {
                            ui.label("API 密钥");
                            let placeholder = if changed || new {
                                "请输入与服务地址匹配的密钥".to_owned()
                            } else {
                                format!("留空保留已保存的密钥  {}", state.masked)
                            };
                            secret(ui, &mut state.key, &placeholder);
                            if !new && changed {
                                ui.colored_label(
                                    p.warn,
                                    "服务地址或分组已变化，请选择或填写对应的新密钥。",
                                );
                            }
                        }
                        let source_models = arr(&groups["groups"])
                            .iter()
                            .find(|g| state.group.is_some_and(|id| g["id"] == id))
                            .map(crate::cloud::allowed_models)
                            .unwrap_or_default();
                        let saved = !new && !changed;
                        let fetch = "编辑器.刷新模型";
                        if let Some(Ok(reply)) = self.take_result(fetch) {
                            let updated = arr(&reply["providers"])
                                .iter()
                                .find(|p| p["id"] == state.id);
                            if let Some(updated) = updated
                                && saved
                            {
                                let before = state.models.len();
                                state.merge_models(
                                    crate::api::model_names(updated)
                                        .into_iter()
                                        .chain(source_models.iter().cloned()),
                                );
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
                                state.merge_models(crate::cloud::allowed_models(g));
                            }
                            self.put("groups", reply);
                        }
                        ui.horizontal_wrapped(|ui| {
                            ui.label("默认模型");
                            if saved || state.group.is_some() {
                                if ui
                                    .add_enabled_ui(
                                        !self.busy(fetch) && !self.busy("编辑器.刷新分组"),
                                        |ui| button(ui, "刷新模型"),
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
                                if !source_models.is_empty()
                                    && button(ui, "全选分组全部模型").clicked()
                                {
                                    state.merge_models(source_models);
                                }
                            }
                        });
                        self.feedback(ui, fetch);
                        self.feedback(ui, "编辑器.刷新分组");
                        if !state.models.is_empty() {
                            let options = state
                                .models
                                .iter()
                                .map(|v| (v.clone(), v.clone()))
                                .collect::<Vec<_>>();
                            select(
                                ui,
                                "已发现模型",
                                &mut state.model,
                                &options,
                                "选择已发现的模型",
                            );
                        }
                        ui.horizontal(|ui| {
                            ui.add(
                                TextEdit::singleline(&mut state.model)
                                    .desired_width(325.)
                                    .hint_text("输入模型 ID 或留空跟随客户端"),
                            );
                            if button(ui, "加入列表").clicked()
                                && !state.model.trim().is_empty()
                                && !state.models.contains(&state.model)
                            {
                                state.models.push(state.model.trim().into());
                            }
                        });
                        if !state.models.is_empty() {
                            ui.collapsing(format!("可用模型 · {}", state.models.len()), |ui| {
                                ui.horizontal_wrapped(|ui| {
                                    state.models.retain(|name| {
                                        !button(ui, format!("{}  ×", short(name, 38)))
                                            .on_hover_text("从列表移除")
                                            .clicked()
                                    });
                                });
                            });
                        }
                        if state.app == "claude" {
                            ui.horizontal(|ui| {
                                ui.strong("Claude 模型映射");
                                if button(ui, "自动匹配全部").clicked() {
                                    state.claude = crate::cloud::claude_map(&state.models);
                                }
                            });
                            Grid::new("系列映射").num_columns(2).show(ui, |ui| {
                                for (key, label) in [
                                    ("defaultModel", "默认"),
                                    ("opus", "Opus"),
                                    ("sonnet", "Sonnet"),
                                    ("haiku", "Haiku"),
                                ] {
                                    ui.label(label);
                                    let mut opt = vec![("".into(), "不改动".into())];
                                    let mut selected = s(&state.claude, key).to_owned();
                                    for name in &state.models {
                                        opt.push((name.clone(), name.clone()))
                                    }
                                    if select(ui, key, &mut selected, &opt, "不改动") {
                                        if selected.is_empty() {
                                            if let Some(o) = state.claude.as_object_mut() {
                                                o.remove(key);
                                            }
                                        } else {
                                            state.claude[key] = selected.into()
                                        }
                                    }
                                    ui.end_row();
                                }
                            });
                        }
                        if state.app == "codex" {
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
                        }
                        ui.horizontal_wrapped(|ui| {
                            toggle(ui, &mut state.backup, "参与故障转移");
                            ui.label("优先级");
                            ui.add(egui::DragValue::new(&mut state.priority).range(-10000..=10000));
                            hint(ui, "数值越小越优先");
                        });
                        input(ui, &mut state.notes, "备注（可选）");
                        self.feedback(ui, "保存供应商");
                    });
                ui.separator();
                ui.horizontal(|ui| {
                    right(ui, |ui| {
                        let group = arr(&groups["groups"])
                            .iter()
                            .find(|g| state.group.is_some_and(|id| g["id"] == id));
                        let valid = !self.busy("编辑器.刷新模型")
                            && !self.busy("编辑器.刷新分组")
                            && state.binding != "auto"
                            && state.save_enabled(group, logged);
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
                        if button(ui, "取消").clicked() {
                            keep = false;
                        }
                    })
                });
            });
            if keep && !modal.should_close() {
                self.providers.editor = Some(state);
            }
        }
        if self.providers.preview.is_some() {
            let mut close = false;
            let modal = egui::Modal::new(Id::new("文件预览")).show(ctx, |ui| {
                ui.set_width((ctx.content_rect().width() - 130.).min(790.));
                section(ui, "客户端配置预览");
                hint(ui, "仅预览待写入内容，密钥已隐藏。此处不会修改文件。");
                self.feedback(ui, "预览差异");
                let data = self.data("预览差异");
                ScrollArea::vertical()
                    .max_height(ctx.content_rect().height() - 220.)
                    .show(ui, |ui| {
                        for w in arr(&data["warnings"]) {
                            hint(ui, &display(w))
                        }
                        if arr(&data["files"]).is_empty()
                            && !self.busy("预览差异")
                            && self.error("预览差异").is_none()
                        {
                            hint(ui, "没有需要写入的文件。");
                        }
                        for f in arr(&data["files"]) {
                            ui.separator();
                            ui.strong(display(&f["path"]));
                            ui.columns(2, |cols| {
                                for (i, (field, title)) in
                                    [("before", "当前"), ("after", "应用后")].iter().enumerate()
                                {
                                    let ui = &mut cols[i];
                                    // columns 默认两端对齐，长配置键会被拉开。用独立的靠左文本流。
                                    ui.with_layout(Layout::top_down(Align::Min), |ui| {
                                        hint(ui, title);
                                        let text = if f[*field].is_null() {
                                            "文件不存在".into()
                                        } else {
                                            display(&f[*field])
                                        };
                                        ui.add(
                                            Label::new(RichText::new(text).monospace().size(13.))
                                                .wrap()
                                                .halign(Align::Min)
                                                .selectable(true),
                                        );
                                    });
                                }
                            });
                        }
                    });
                if button(ui, "关闭预览").clicked() {
                    close = true;
                }
            });
            if close || modal.should_close() {
                self.providers.preview = None;
                self.invalidate("预览差异");
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn client_hint_stays_in_source_for_short_and_wrapped_text_and_clicks_through() {
        // 从左右侧的来源卡真正悬停，检查短内容和换行内容均不再占用相邻卡。
        for (w, h) in [(920., 620.), (1280., 820.)] {
            for from_left in [false, true] {
                for model in [
                    "示例",
                    "这一条是需要换行的服务模型说明，用来检查较长标题与相邻卡片的边缘是否对齐。",
                ] {
                    let ctx = egui::Context::default();
                    load_fonts(&ctx);
                    set_style(&ctx, false);
                    let card_w = (w - 244. - CLIENT_GAP * 2.) / 3.;
                    let x = if from_left {
                        192.
                    } else {
                        192. + (card_w + CLIENT_GAP) * 2.
                    };
                    let card = Rect::from_min_size(pos2(x, h * 0.4), vec2(card_w, 97.));
                    let neighbor = card.translate(vec2(
                        (card_w + CLIENT_GAP) * if from_left { 1. } else { -1. },
                        0.,
                    ));
                    let mut clicked = 0;
                    let mut plate = None;
                    for step in 0..50 {
                        let raw = egui::RawInput {
                            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(w, h))),
                            time: Some(step as f64 / 60.),
                            events: if step == 2 {
                                vec![egui::Event::PointerMoved(card.center())]
                            } else if (47..=48).contains(&step) {
                                vec![egui::Event::PointerButton {
                                    pos: card.center(),
                                    button: egui::PointerButton::Primary,
                                    pressed: step == 47,
                                    modifiers: egui::Modifiers::NONE,
                                }]
                            } else {
                                vec![]
                            },
                            focused: true,
                            ..Default::default()
                        };
                        let _ = ctx.run(raw, |ctx| {
                            egui::CentralPanel::default().show(ctx, |ui| {
                                let r = ui.interact(card, Id::new("相邻行悬停"), Sense::click());
                                if r.clicked() {
                                    clicked += 1;
                                }
                                let visible = client_hint(
                                    ui,
                                    &r,
                                    ClientHint {
                                        title: "测试客户端",
                                        state: "未启用",
                                        route: "未接管",
                                        provider: "参考服务",
                                        model,
                                        selected: false,
                                        icon: Icon::Terminal,
                                    },
                                );
                                if step == 46 {
                                    assert!(visible, "点击之前提示应已稳定显示");
                                    let id = egui::LayerId::new(
                                        egui::Order::Tooltip,
                                        egui::Tooltip::tooltip_id(r.id, 0),
                                    );
                                    plate = ctx.graphics(|layers| {
                                        layers.get(id).and_then(|list| {
                                            list.all_entries().find_map(|entry| {
                                                if let egui::Shape::Rect(bg) = &entry.shape {
                                                    Some(bg.rect)
                                                } else {
                                                    None
                                                }
                                            })
                                        })
                                    });
                                }
                            });
                            glass::finish_frame(ctx);
                        });
                    }
                    let panel = plate.expect("没有出现悬停提示");
                    assert_eq!(clicked, 1, "悬停层拦截了来源卡点击");
                    assert!(
                        card.contains_rect(panel) && !panel.intersects(neighbor),
                        "提示不应超出来源卡：{panel:?} / {card:?}"
                    );
                    assert!(panel.contains(card.center()));
                    println!(
                        "窗口 {w}，从左侧悬停={from_left}，模型字数={}，来源={card:?}，邻卡={neighbor:?}，提示={panel:?}，点击通过={clicked}",
                        model.chars().count()
                    );
                }
            }
        }
    }

    #[test]
    fn moving_group_keeps_identity_and_replaces_caps_model_and_key_together() {
        let mut state = Editor {
            id: "keep".into(),
            app: "codex".into(),
            name: "自定义别名".into(),
            group: Some(10),
            old_group: Some(10),
            key: "测试值".into(),
            model: "old".into(),
            models: vec!["old".into()],
            binding: "23".into(),
            ..Default::default()
        };
        let g = json!({"id":88,"name":"普通线路","platform":"openai","protocol":"openai-responses","rate_multiplier":0.2,
            "models":[{"name":"new-a"},{"name":"old","operating_access":{"allowed":false}}],"supportedAppTypes":["codex"]});
        state.pick_source(Some(&g), true);
        assert!(state.key.is_empty() && state.binding == "auto");
        assert_eq!(state.name, "自定义别名");
        assert_eq!(state.models, vec!["new-a"]);
        assert_eq!(state.id, "keep");
        state.binding.clear();
        assert!(!state.save_enabled(Some(&g), true));
        state.binding = "102".into();
        assert!(state.save_enabled(Some(&g), true));
        let body = state.form(Some(&g));
        assert_eq!(body["phuketKeyId"], 102);
        assert_eq!(body["phuketGroupId"], 88);
        assert_eq!(body["rateMultiplier"], 0.2);
        assert!(body.get("apiKey").is_none());
        assert_eq!(body["baseUrl"], format!("{}/v1", crate::BASE_URL));
        assert!(body.get("appType").is_none());
        state.pick_source(None, false);
        state.base = "https://example.invalid/v1".into();
        assert!(!state.save_enabled(None, false));
        assert_eq!(state.form(None)["phuketGroupId"], Value::Null);
        assert!(state.binding.is_empty());
        state.key = "new synthetic".into();
        assert!(state.save_enabled(None, false));
    }
}
