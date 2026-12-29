//! 快速切换只打开页面、客户端或目录卡片，不执行添加、启用、建密钥或更改模型。
use super::*;
use connection::Source;
use egui::{Key, Modifiers};
use providers::find::{Matches, quality};

#[derive(Clone, Copy, PartialEq, Eq)]
enum Target {
    Command(usize),
    Page(usize),
    Client(&'static str),
    Provider(usize),
    Group(usize),
}

#[derive(Default)]
pub(in crate::ui) struct QuickFind {
    text: String,
    term: String,
    results: Matches,
    groups: groups::catalog::find::Matches,
    targets: Vec<Target>,
    cursor: Option<usize>,
    offset: f32,
    revision: u64,
    composing: bool,
}

fn field_id() -> Id {
    Id::new("快速切换输入")
}

impl QuickFind {
    fn rebuild(&mut self, app: &Studio) -> bool {
        let term = self.text.trim().to_lowercase();
        let edited = self.revision == 0 || term != self.term;
        let previous = self.results.rows.clone();
        let previous_groups = self.groups.rows.clone();
        let sources_changed = self.results.update(app, &term);
        let groups_changed = self.groups.update(app, &term);
        if !edited && !sources_changed && !groups_changed {
            return false;
        }
        let selected = self.cursor.and_then(|i| self.targets.get(i).copied());
        self.revision += 1;
        self.term = term;
        let term = self.term.as_str();
        let mut ranked = Vec::new();
        if !term.is_empty() {
            for (i, &(name, aliases, _)) in SHORTCUTS.iter().enumerate() {
                let alias = aliases
                    .split_whitespace()
                    .filter_map(|a| quality(a, term))
                    .min()
                    .or_else(|| quality(aliases, term));
                if let Some(rank) = quality(name, term).into_iter().chain(alias).min() {
                    ranked.push((rank, Target::Command(i)));
                }
            }
        }
        for (i, &(page, name, id, _)) in PAGES.iter().enumerate() {
            let aliases = (page == Page::Groups).then_some("分组广场");
            if let Some(rank) = quality(name, term)
                .into_iter()
                .chain(quality(id, term))
                .chain(aliases.and_then(|name| quality(name, term)))
                .min()
            {
                ranked.push((rank, Target::Page(i)));
            }
        }
        for client in APPS {
            if let Some(rank) = quality(app_name(client), term)
                .into_iter()
                .chain(quality(client, term))
                .min()
            {
                ranked.push((rank, Target::Client(client)));
            }
        }
        // 直接输入编号先到分组。同等匹配的名称、模型优先保留已有供应商与指令的顺序。
        for (i, group) in self
            .groups
            .rows
            .iter()
            .enumerate()
            .filter(|(_, g)| g.number)
        {
            ranked.push((group.rank, Target::Group(i)));
        }
        for (i, hit) in self.results.rows.iter().enumerate() {
            ranked.push((hit.quality, Target::Provider(i)));
        }
        for (i, group) in self
            .groups
            .rows
            .iter()
            .enumerate()
            .filter(|(_, g)| !g.number)
        {
            ranked.push((group.rank, Target::Group(i)));
        }
        ranked.sort_by_key(|&(rank, _)| rank);
        self.targets = ranked.into_iter().map(|(_, target)| target).collect();
        self.cursor = if edited {
            (!self.targets.is_empty()).then_some(0)
        } else {
            selected.and_then(|prior| {
                self.targets.iter().position(|&now| match (prior, now) {
                    (Target::Provider(old), Target::Provider(new)) => {
                        previous[old].same(&self.results.rows[new])
                    }
                    (Target::Group(old), Target::Group(new)) => {
                        previous_groups[old] == self.groups.rows[new]
                    }
                    _ => prior == now,
                })
            })
        };
        true
    }

    fn open(&self, app: &mut Studio, target: Target) {
        match target {
            Target::Command(i) => {
                let (name, _, dest) = SHORTCUTS[i];
                if dest.page == Page::Providers {
                    app.connection.reveal = true;
                    if name == "供应商连接模式" && app.client == "gpt-native" {
                        app.client = "codex".into();
                        app.providers.select_client();
                    }
                }
                dest.open(app);
            }
            Target::Page(i) => {
                let page = PAGES[i].0;
                if page == Page::Providers {
                    app.connection.reveal = true;
                }
                if page == Page::Groups {
                    groups::catalog::open_cached(app, None);
                } else {
                    app.goto(page);
                }
            }
            Target::Client(client) => {
                app.client = client.into();
                app.providers.select_client();
                app.connection.reveal = true;
                app.goto(Page::Providers);
            }
            Target::Provider(i) => {
                let hit = &self.results.rows[i];
                app.client = hit.client.into();
                app.goto(Page::Providers);
                app.providers.locate(hit.clone(), self.text.trim());
            }
            Target::Group(i) => {
                groups::catalog::open_cached(app, Some(&self.groups.rows[i]));
            }
        }
    }

    fn row(&self, ui: &mut Ui, index: usize) -> bool {
        let selected = self.cursor == Some(index);
        let source;
        let (icon, name, category, detail) = match self.targets[index] {
            Target::Command(i) => {
                let (name, _, dest) = SHORTCUTS[i];
                let (page, icon) = dest.page.info();
                (icon, Source::plain(name), "快捷指令", page)
            }
            Target::Page(i) => {
                let (page, name, _, icon) = PAGES[i];
                if page == Page::Groups {
                    if self.term.is_empty() {
                        (icon, Source::plain(name), "页面", "分组广场")
                    } else {
                        (icon, Source::plain("分组广场"), "页面", name)
                    }
                } else {
                    (icon, Source::plain(name), "页面", page.section())
                }
            }
            Target::Client(client) => (
                Icon::Stack,
                Source::plain(app_name(client)),
                "客户端",
                "查看供应商",
            ),
            Target::Group(i) => {
                let hit = &self.groups.rows[i];
                source = format!("分组 #{}", hit.id);
                (
                    Icon::Folder,
                    Source::plain(&hit.name),
                    source.as_str(),
                    hit.detail.as_str(),
                )
            }
            Target::Provider(i) => {
                let hit = &self.results.rows[i];
                source = format!("供应商 · {}", app_name(hit.client));
                (
                    Icon::Link,
                    hit.title(),
                    source.as_str(),
                    hit.detail.as_str(),
                )
            }
        };
        let p = palette(ui);
        let skin = glass::skin(ui.ctx());
        let (_, rect) = ui.allocate_space(vec2(ui.available_width(), ROW));
        let r = ui
            .interact(rect, ui.id().with((self.revision, index)), Sense::click())
            .on_hover_cursor(egui::CursorIcon::PointingHand);
        let ink = if selected {
            skin.map_or(p.accent, |s| s.active_ink())
        } else {
            p.secondary()
        };
        let radius = skin.map_or(8., |s| s.control_radius());
        let painter = ui.painter().with_clip_rect(ui.clip_rect().intersect(rect));
        if selected {
            let fill = skin.map_or_else(
                || {
                    p.panel
                        .lerp_to_gamma(p.accent, if ui.visuals().dark_mode { 0.18 } else { 0.10 })
                },
                |s| s.active_fill(),
            );
            painter.rect_filled(rect, radius, fill);
            painter.rect_filled(
                Rect::from_center_size(rect.left_center() + vec2(3., 0.), vec2(3., 22.)),
                2.,
                ink,
            );
        } else if r.hovered() {
            painter.rect_filled(rect, radius, p.soft);
        }
        paint_icon(&painter, rect.left_center() + vec2(20., 0.), 16., icon, ink);
        let right = painter.text(
            rect.right_center() - vec2(13., 0.),
            Align2::RIGHT_CENTER,
            category,
            FontId::proportional(12.),
            ink,
        );
        let left = rect.left() + 38.;
        let width = (right.left() - left - 10.).max(10.);
        let title = name.matched_layout(ui, width, heading(14.), p.text, &self.term);
        let note = Source::plain(detail).matched_layout(
            ui,
            width,
            FontId::proportional(12.),
            p.secondary(),
            &self.term,
        );
        let center = rect.center().y;
        let y = center - (title.size().y + note.size().y + 1.) * 0.5;
        painter.galley(pos2(left, y + title.size().y + 1.), note, p.secondary());
        painter.galley(pos2(left, y), title, p.text);
        r.on_hover_text(format!("{} · {category}\n{detail}", name.full()))
            .clicked()
    }

    fn body(&mut self, app: &Studio, ui: &mut Ui) -> Option<Target> {
        let screen = ui.ctx().content_rect();
        ui.set_width((screen.width() - 60.).clamp(260., 510.));
        let height = (screen.height() - 158.).clamp(ROW * 2., 360.);
        let mut enter = false;
        let mut up = 0;
        let mut down = 0;
        // 先处理方向键，保留左右键给编辑器；输入法确认候选的回车不是一次跳转。
        ui.input_mut(|input| {
            let mut ime = self.composing;
            for event in &input.events {
                if let egui::Event::Ime(event) = event {
                    ime = true;
                    self.composing =
                        matches!(event, egui::ImeEvent::Preedit(text) if !text.is_empty());
                }
            }
            if !ime {
                up = input.count_and_consume_key(Modifiers::NONE, Key::ArrowUp);
                down = input.count_and_consume_key(Modifiers::NONE, Key::ArrowDown);
                enter = input.consume_key(Modifiers::NONE, Key::Enter);
            }
        });
        // 新弹层的首帧只测量布局，egui 会禁用 TextEdit。保留与快捷键同时到达的输入。
        if ui.is_sizing_pass() && self.revision == 0 {
            ui.input_mut(|i| {
                i.events.retain(|e| {
                    if let egui::Event::Text(text) | egui::Event::Paste(text) = e {
                        self.text.push_str(text);
                        false
                    } else {
                        true
                    }
                })
            });
        }
        let mut cleared = false;
        ui.horizontal(|ui| {
            let field = ui.add(
                TextEdit::singleline(&mut self.text)
                    .id(field_id())
                    .hint_text("搜索页面、客户端、供应商、模型或分组")
                    .return_key(None)
                    .margin(Margin::symmetric(9, 7))
                    .desired_width((ui.available_width() - 141.).max(60.)),
            );
            if ui
                .add_enabled_ui(!self.text.is_empty(), |ui| button(ui, "清空"))
                .inner
                .clicked()
            {
                self.text.clear();
                cleared = true;
                field.request_focus();
            }
            if button(ui, "取消").clicked() {
                ui.close();
            }
        });

        let updated = self.rebuild(app);
        let count = self.targets.len();
        let moved = count > 0 && up + down > 0;
        if moved {
            self.cursor = Some(match self.cursor {
                Some(i) => (i + down).saturating_sub(up).min(count - 1),
                None if up > down => count - 1,
                None => 0,
            });
        }
        let mut chosen = None;
        let p = palette(ui);
        ui.spacing_mut().item_spacing.y = 4.;
        let stride = ROW + ui.spacing().item_spacing.y;
        let mut area = ScrollArea::vertical()
            .id_salt("快速结果")
            .animated(false)
            .auto_shrink([false, false])
            .min_scrolled_height(height)
            .max_height(height);
        if updated || moved {
            let top = self.cursor.unwrap_or_default() as f32 * stride;
            let offset = self.offset.min(top).max(top + ROW - height);
            area = area.vertical_scroll_offset(offset);
        }
        let out = area.show_rows(ui, ROW, count.max(1), |ui, range| {
            if count == 0 {
                ui.add_space(22.);
                ui.vertical_centered(|ui| {
                    if let Some(note) = self.groups.unavailable {
                        section(ui, "已读取的内容中没有匹配项");
                        hint(ui, note);
                        if button(ui, "前往分组广场").clicked() {
                            chosen = Some(Target::Page(Page::Groups as usize));
                        }
                    } else if !app.launch.demo && app.data("auth")["authenticated"] != true {
                        section(ui, "已读取的内容中没有匹配项");
                        hint(ui, "当前未登录，仅搜索本机配置和已读取的公开分组。");
                    } else {
                        section(ui, "没有找到匹配项");
                        hint(ui, "试试分组编号、名称或模型，也可以清空搜索。");
                    }
                });
            } else {
                for i in range {
                    if self.row(ui, i) && !updated {
                        chosen = Some(self.targets[i]);
                    }
                }
            }
        });
        self.offset = out.state.offset.y;
        // 鼠标滚轮或拖动滚动条移走原行时，只把光标移到最近的完整可见行。
        // 新高亮尚未绘制前不接受回车，避免打开视口之外的旧项。
        if let Some(i) = self.cursor
            && !updated
            && !moved
        {
            let first = ((self.offset - 1.) / stride).ceil() as usize;
            let last =
                ((self.offset + out.inner_rect.height() - ROW + 1.) / stride).floor() as usize;
            let visible = i.clamp(first.min(last), last).min(count - 1);
            if i != visible {
                self.cursor = Some(visible);
                enter = false;
                ui.ctx().request_repaint();
            }
        }
        let expired = count > 0 && self.cursor.is_none();
        ui.horizontal(|ui| {
            let help = if expired {
                "结果已变化，请重新选择"
            } else {
                "↑ ↓ 选择    Enter 前往    Esc 取消"
            };
            ui.label(RichText::new(help).size(12.).color(if expired {
                p.warn
            } else {
                p.secondary()
            }));
            right(ui, |ui| {
                let n = self.cursor.map_or(0, |i| i + 1);
                ui.label(
                    RichText::new(format!("{n} / {count}"))
                        .size(12.)
                        .color(p.secondary()),
                );
                if !self.term.is_empty() && ui.available_width() > 148. {
                    let status = if self.groups.unavailable.is_some() {
                        "分组目录未就绪"
                    } else if app.data("auth")["authenticated"] != true && !app.launch.demo {
                        "未登录 · 仅查已载目录"
                    } else {
                        "仅查已载目录"
                    };
                    ui.label(RichText::new(status).size(11.8).color(p.secondary()));
                }
            });
        });
        if enter && !updated && !cleared {
            chosen = self.cursor.map(|i| self.targets[i]);
        }
        chosen
    }
}

const ROW: f32 = 48.;

impl Studio {
    fn editing_before_search(&self) -> bool {
        self.providers.editing()
            || self.page == Page::Groups && self.groups.protects_draft(self.tab)
    }

    pub(in crate::ui) fn open_search(&mut self, ctx: &egui::Context) {
        // 编辑器也有自己的「放弃并前往」确认。任何快捷入口都不能绕过它，
        // 也不把紧跟快捷键的查找文字输入到原先正在编辑的字段。
        if self.editing_before_search() {
            ctx.memory_mut(|m| {
                if let Some(id) = m.focused() {
                    m.surrender_focus(id);
                }
            });
            if self.providers.editing() {
                // 编辑器在底栏留有独立说明位；右下角全局通知会挡住小窗的保存和取消。
                self.providers.explain_search_block();
            } else {
                self.notice("当前表单仍在编辑或确认中，请先完成或关闭。");
            }
            return;
        }
        if self.search.is_some() || ctx.memory(|m| m.top_modal_layer().is_none()) {
            self.search = Some(QuickFind::default());
            self.focus_search(ctx);
        }
    }

    pub(in crate::ui) fn focus_search(&self, ctx: &egui::Context) {
        if self.search.is_some() {
            ctx.memory_mut(|m| m.request_focus(field_id()));
        }
    }

    pub(super) fn quick_find(&mut self, ctx: &egui::Context) {
        let Some(mut search) = self.search.take() else {
            return;
        };
        if self.editing_before_search() {
            ctx.memory_mut(|m| m.surrender_focus(field_id()));
            return;
        }
        let modal = egui::Modal::new(Id::new("快速切换")).show(ctx, |ui| search.body(self, ui));
        if modal.should_close() {
            ctx.memory_mut(|m| m.surrender_focus(field_id()));
        } else if let Some(target) = modal.inner {
            ctx.memory_mut(|m| m.surrender_focus(field_id()));
            search.open(self, target);
        } else {
            self.search = Some(search);
        }
    }
}
