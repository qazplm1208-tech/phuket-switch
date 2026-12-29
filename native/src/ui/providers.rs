use super::*;

mod card;
mod context;
mod editor;
pub(super) mod find;
#[cfg(test)]
mod layout_tests;
mod overview;
mod surface;
use card::provider_card;
use context::context_bar;
use overview::{client_cards, summary};
use surface::*;

struct ListOrigin {
    client: String,
    search: String,
    page: usize,
}

#[derive(Default)]
pub(super) struct State {
    editor: Option<Editor>,
    search: String,
    matches: find::Matches,
    pinned: Option<find::Hit>,
    origin: Option<ListOrigin>,
    exit_requested: bool,
    reveal_match: bool,
    page: usize,
    preview: Option<String>,
    tests: HashMap<String, Value>,
    context: Option<(String, String)>,
    context_expanded: Option<bool>,
    options: Option<String>,
    saved_id: Option<String>,
    reveal_saved: bool,
}
impl State {
    pub(super) fn locating(&self) -> bool {
        self.pinned.is_some()
    }

    fn forget_location(&mut self) {
        self.origin = None;
        self.pinned = None;
        self.exit_requested = false;
        self.reveal_match = false;
    }

    fn clear_filter(&mut self) {
        self.forget_location();
        self.search.clear();
        self.matches = find::Matches::default();
        self.page = 0;
    }

    pub(super) fn locate(&mut self, client: &mut String, hit: find::Hit, term: &str) {
        // 连续查找保留第一次出发的列表；不保留供应商记录、表单或凭据。
        let origin = self.origin.take().unwrap_or_else(|| ListOrigin {
            client: client.clone(),
            search: std::mem::take(&mut self.search),
            page: self.page,
        });
        self.select_client();
        *client = hit.client.into();
        self.origin = Some(origin);
        self.search = term.to_owned();
        self.pinned = Some(hit);
        self.reveal_match = true;
    }

    fn restore_list(&mut self, client: &mut String) {
        if let Some(origin) = self.origin.take() {
            self.clear_filter();
            self.options = None;
            *client = origin.client;
            self.search = origin.search;
            self.page = origin.page;
        }
    }

    pub(super) fn select_client(&mut self) {
        self.clear_sensitive();
        self.clear_filter();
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
        self.clear_filter();
        self.options = None;
    }
    pub(super) fn reset_context(&mut self) {
        self.context = None;
        self.context_expanded = None;
    }
    pub(super) fn editing(&self) -> bool {
        self.editor.is_some()
    }

    pub(super) fn explain_search_block(&mut self) {
        if let Some(editor) = &mut self.editor
            && editor.leaving.is_none()
        {
            editor.search_hint = Some(Instant::now());
        }
    }

    pub(super) fn clear_sensitive(&mut self) {
        self.editor = None;
        self.preview = None;
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Leave {
    Browse,
    Dismiss,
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
    models_open: bool,
    newly_opened: bool,
    leaving: Option<Leave>,
    initial_mark: u64,
    search_hint: Option<Instant>,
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
const CLIENT_GAP: f32 = 5.;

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
    let body = rect.shrink2(vec2(pad, if rect.height() < 75. { 3. } else { 8. }));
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
    let below = top.y + header.size().y + if rect.height() < 75. { 1. } else { 4. };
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

fn provider_filter(app: &mut Studio, ui: &mut Ui) {
    let filled = !app.providers.search.is_empty();
    let width = ui.available_width() - if filled { 107. } else { 20. };
    let field = ui
        .add(
            TextEdit::singleline(&mut app.providers.search)
                .id(Id::new("供应商页筛选"))
                .hint_text("筛选名称、模型或分组")
                .margin(Margin::symmetric(9, 6))
                .desired_width(width.clamp(54., 250.)),
        )
        .on_hover_text("按供应商名称、分组、默认模型或可用模型筛选");
    if field.changed() {
        app.connection.reveal |= app.providers.locating();
        app.providers.forget_location();
        app.providers.page = 0;
    }
    let locating = app.providers.locating();
    let escape = app.search.is_none()
        && !app.providers.editing()
        && app.providers.preview.is_none()
        && ui.memory(|m| m.top_modal_layer().is_none())
        && !egui::Popup::is_any_open(ui.ctx())
        && (field.has_focus() || field.lost_focus() || locating)
        && ui.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Escape));
    if escape && locating {
        app.providers.exit_requested = true;
    } else if filled && (escape || button(ui, "清空筛选").clicked()) {
        app.connection.reveal |= locating;
        app.providers.clear_filter();
        field.request_focus();
    }
}

pub(super) fn show(app: &mut Studio, ui: &mut Ui) {
    if compact(ui) {
        ui.spacing_mut().item_spacing.y = 5.;
    }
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
        app.providers.reset_context();
    }
    let actions = |app: &mut Studio, ui: &mut Ui| {
        tools(ui, |ui| {
            let routes = action(ui, Some(Icon::Routes), "跨协议路由", Tone::Plain);
            let threads = action(ui, Some(Icon::Users), "接续 Codex 对话", Tone::Plain);
            if routes.clicked() {
                app.go_tab(Page::Proxy, 2);
            }
            if threads.clicked() {
                app.go_tab(Page::Usage, 1);
            }
            routes.rect.union(threads.rect)
        });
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
    let margin = Margin::symmetric(6, if compact(ui) { 4 } else { 6 });
    let (active, official, count, current, empty_start) = group(ui, margin, |ui| {
        ui.set_min_width(ui.available_width());
        ui.spacing_mut().item_spacing.y = if compact(ui) { 4. } else { 6. };
        client_cards(app, ui, &providers, &overview, &status);
        let active = arr(&overview["liveCliStates"])
            .iter()
            .find(|v| v["appType"] == app.client);
        let official = active.is_some_and(|v| v["codexOfficial"] == true);
        let mut members = arr(&providers)
            .iter()
            .filter(|v| v["appType"] == app.client);
        let count = members.clone().count();
        let current = members.find(|v| v["isCurrent"] == true);
        let empty_start =
            count == 0 && !official && !providers.is_null() && app.error("providers").is_none();
        if !empty_start {
            summary(app, ui, active, current, official);
        }
        (active, official, count, current, empty_start)
    });
    if app.error("overview").is_some() {
        app.feedback(ui, "overview");
    }
    let name = app_name(&app.client);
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
        if !compact(ui) {
            ui.add_space(3.);
        }
    }
    let mut inline = false;
    if !empty_start {
        ui.horizontal_wrapped(|ui| {
            section(ui, &format!("{name} 供应商"));
            ui.label(RichText::new(count.to_string()).size(13.).color(p.muted));
            // 少量来源也能直接筛选；优先使用标题行的空位，不挤走首张卡片上的操作。
            let room = ui.available_size_before_wrap().x - 286.;
            if count > 0 && room >= 164. {
                inline = true;
                ui.allocate_ui_with_layout(
                    vec2(room.min(340.), 30.),
                    Layout::left_to_right(Align::Center),
                    |ui| provider_filter(app, ui),
                );
            }
            right(ui, |ui| {
                if primary(ui, "＋  添加配置").clicked() {
                    app.edit_provider(None)
                }
                tools(ui, |ui| {
                    let groups = action(ui, Some(Icon::Folder), "从分组添加", Tone::Plain);
                    if groups.clicked() {
                        app.goto(Page::Groups);
                    }
                    if count == 0 || !app.providers.search.is_empty() {
                        return groups.rect;
                    }
                    let refresh = ui
                        .add_enabled_ui(!app.busy("刷新模型"), |ui| {
                            grouped_icon(ui, Icon::Refresh, "刷新全部供应商模型")
                        })
                        .inner;
                    if refresh.clicked() {
                        app.action(
                            "刷新模型",
                            "POST",
                            "/api/providers/refresh-models",
                            json!({}),
                            "",
                            &["providers", "overview"],
                        );
                    }
                    groups.rect.union(refresh.rect)
                });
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
    if !inline && (count > 0 || !app.providers.search.is_empty()) {
        ui.horizontal(|ui| provider_filter(app, ui));
    }
    let keyword = app.providers.search.trim().to_lowercase();
    let matches = if keyword.is_empty() {
        app.providers.matches = find::Matches::default();
        None
    } else {
        let mut matches = std::mem::take(&mut app.providers.matches);
        matches.update(app, &keyword);
        let rows = matches.rows.clone();
        app.providers.matches = matches;
        Some(rows)
    };
    let list = if let Some(ref hits) = matches {
        hits.iter()
            .filter(|hit| hit.client == app.client)
            .map(|hit| (&providers[hit.index], Some(hit)))
            .collect::<Vec<_>>()
    } else {
        let mut rows = arr(&providers)
            .iter()
            .filter(|r| r["appType"] == app.client)
            .map(|r| (r, None))
            .collect::<Vec<_>>();
        rows.sort_by_key(|(r, _)| r["isCurrent"] != true);
        rows
    };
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
    // 跨页进入时原缓存可能正在重读。只在拿到新快照后按来源定位，不借用之前的页码。
    if let Some(pinned) = &app.providers.pinned {
        let found = list
            .iter()
            .position(|(_, hit)| hit.is_some_and(|hit| hit.same(pinned)));
        if let Some(index) = found {
            let page = index / per_page;
            app.providers.reveal_match |= app.providers.page != page;
            app.providers.page = page;
        } else if (!providers.is_null() || app.error("providers").is_some())
            && !app.providers.editing()
            && app.providers.preview.is_none()
            && app.modal.is_none()
        {
            // 刷新时编辑器仍持有原稿。等它退出再提示与返回，避免遮住保存按钮。
            app.warn("供应商或模型已变化，已取消定位。请重新查找。");
            app.providers.exit_requested = true;
        }
    }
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
                    app.connection.reveal |= app.providers.locating();
                    app.providers.forget_location();
                    app.providers.page += 1;
                }
                if ui
                    .add_enabled_ui(app.providers.page > 0, |ui| button(ui, "上一页"))
                    .inner
                    .clicked()
                {
                    app.connection.reveal |= app.providers.locating();
                    app.providers.forget_location();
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
                for (column, &(row, hit)) in columns.iter_mut().zip(pair) {
                    column.push_id(s(row, "id"), |ui| {
                        provider_card(app, ui, row, official, hit)
                    });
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
    // 当前帧所有控件仍属于原客户端。编辑或预览尚未完成时不得在其下方换页。
    if app.page == Page::Providers
        && app.providers.exit_requested
        && !app.providers.editing()
        && app.providers.preview.is_none()
        && app.modal.is_none()
    {
        app.providers.restore_list(&mut app.client);
        ui.ctx().request_repaint();
    }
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
        self.models_open = false;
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
    // 只记打开时的可编辑字段标记，不复制表单，也不依赖随时会刷新的供应商目录。
    // 折叠、滚动和焦点不算修改；密钥及绑定不参与计算，输入框初始一律留空。
    fn draft_mark(&self) -> u64 {
        use std::hash::{DefaultHasher, Hash, Hasher};
        let mut mark = DefaultHasher::new();
        (
            &self.app,
            &self.name,
            &self.protocol,
            &self.base,
            &self.model,
            &self.models,
            &self.notes,
            self.backup,
            self.priority,
            self.group,
            &self.claude,
            &self.fast,
        )
            .hash(&mut mark);
        mark.finish()
    }

    fn has_draft(&self) -> bool {
        !self.key.is_empty() || !self.binding.is_empty() || self.initial_mark != self.draft_mark()
    }

    // 底栏提示和保存的可用性共用一套判断，编辑时留空仍表示沿用原密钥。
    fn save_issue(&self, group: Option<&Value>, logged: bool) -> Option<&'static str> {
        if self.name.trim().is_empty() {
            return Some("请填写显示名称");
        }
        if self.base.trim().is_empty() {
            return Some("请选择分组或填写服务地址");
        }
        if self.group_changed() && self.group.is_some() && group.is_none() {
            return Some("请重新选择可用分组");
        }
        if self.binding == "auto" {
            return Some("正在读取分组密钥…");
        }
        let same = !self.id.is_empty() && !self.address_changed() && !self.group_changed();
        let bound = !self.binding.is_empty() && logged && group.is_some();
        if !same && !bound && self.key.trim().is_empty() {
            return Some(if logged && group.is_some() {
                "请选择或填写分组密钥"
            } else {
                "请填写 API 密钥"
            });
        }
        None
    }
    #[cfg(test)]
    fn save_enabled(&self, group: Option<&Value>, logged: bool) -> bool {
        self.save_issue(group, logged).is_none()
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
        let mut editor = Editor {
            app: app.clone(),
            newly_opened: true,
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
        };
        editor.initial_mark = editor.draft_mark();
        self.providers.editor = Some(editor);
        self.invalidate("保存供应商");
        self.invalidate("编辑器.刷新模型");
        self.invalidate("编辑器.刷新分组");
    }
    fn provider_overlay(&mut self, ctx: &egui::Context) {
        self.show_editor(ctx);
        if self.providers.preview.is_some() {
            let mut close = false;
            let modal = egui::Modal::new(Id::new("文件预览")).show(ctx, |ui| {
                ui.set_width((ctx.content_rect().width() - 130.).min(790.));
                section(ui, "客户端配置预览");
                hint(ui, "仅预览待写入内容，密钥已隐藏。此处不会修改文件。");
                let data = self.data("预览差异");
                // 占位、警告、长路径和对比正文都在固定高度内滚动，不移动关闭入口。
                let body_h = (ctx.content_rect().height() - 202.).clamp(128., 540.);
                ScrollArea::vertical()
                    .id_salt(("预览正文", self.providers.preview.as_deref()))
                    .auto_shrink([false, false])
                    .min_scrolled_height(body_h)
                    .max_height(body_h)
                    .show(ui, |ui| {
                        self.feedback(ui, "预览差异");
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
