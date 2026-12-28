//! 左侧实时预览面板。应用、取消固定在滚动区外，窄窗和大字号下不必翻到最后。
use super::*;

pub(super) fn hex([r, g, b]: [u8; 3]) -> String {
    format!("#{r:02X}{g:02X}{b:02X}")
}

pub(super) fn parse_hex(value: &str) -> Option<[u8; 3]> {
    let value = value.trim();
    let value = value.strip_prefix('#').unwrap_or(value);
    if value.len() != 6 || !value.bytes().all(|c| c.is_ascii_hexdigit()) {
        return None;
    }
    Some([
        u8::from_str_radix(&value[..2], 16).ok()?,
        u8::from_str_radix(&value[2..4], 16).ok()?,
        u8::from_str_radix(&value[4..], 16).ok()?,
    ])
}

impl Draft {
    pub(super) fn invalid_hex(&self) -> bool {
        self.look.prefs.enabled &&
            (parse_hex(&self.tint_hex).is_none() || parse_hex(&self.accent_hex).is_none())
    }
}

#[derive(Clone, Copy)]
enum Action {
    Apply,
    Cancel,
    Restore,
    Choose(WallpaperSource),
    Pick,
    Remove,
    UndoRemove,
}

fn choice(ui: &mut Ui, title: &str, on: bool, width: f32) -> bool {
    let p = palette(ui);
    ui.add_sized(
        vec2(width, 32.),
        Button::new(RichText::new(title).font(heading(12.5)).color(if on { p.contrast() } else { p.text }))
            .fill(if on { p.primary } else { p.faint })
            .stroke(if on { Stroke::NONE } else { Stroke::new(1_f32, p.border) })
            .corner_radius(12.)
            .selected(on),
    )
    .on_hover_cursor(egui::CursorIcon::PointingHand)
    .clicked()
}

fn label(ui: &mut Ui, text: &str) {
    ui.allocate_ui_with_layout(vec2(63., 23.), Layout::left_to_right(Align::Center), |ui| {
        ui.set_min_width(63.);
        ui.label(RichText::new(text).size(13.));
    });
}

fn color_control(ui: &mut Ui, title: &str, value: &mut [u8; 3], input: &mut String, options: &[[u8; 3]]) {
    let p = palette(ui);
    ui.push_id(title, |ui| {
        ui.horizontal(|ui| {
            label(ui, title);
            ui.spacing_mut().item_spacing.x = 5.;
            let count = if ui.available_width() < 250. { 3 } else { options.len() };
            for &rgb in &options[..count] {
                let name = hex(rgb);
                let (rect, response) = ui.allocate_exact_size(Vec2::splat(23.), Sense::click());
                let response = response.on_hover_cursor(egui::CursorIcon::PointingHand)
                    .on_hover_text(format!("{title} · {name}"));
                response.widget_info(|| egui::WidgetInfo::selected(
                    egui::WidgetType::RadioButton, ui.is_enabled(), rgb == *value, format!("{title} {name}")));
                if response.clicked() {
                    *value = rgb;
                    *input = name;
                }
                ui.painter().circle_filled(rect.center(), 8.6, Color32::from_rgb(rgb[0], rgb[1], rgb[2]));
                ui.painter().circle_stroke(rect.center(), 8.6, Stroke::new(0.8_f32, p.border));
                if response.has_focus() || response.hovered() || *value == rgb {
                    ui.painter().circle_stroke(rect.center(), 11., Stroke::new(1.6_f32, p.accent));
                }
            }
            if ui.color_edit_button_srgb(value).on_hover_text("打开取色器").changed() {
                *input = hex(*value);
            }
            let response = ui.add(TextEdit::singleline(input).char_limit(7).desired_width(79.)
                .hint_text("#RRGGBB").font(egui::TextStyle::Monospace));
            if response.changed() && let Some(rgb) = parse_hex(input) {
                *value = rgb;
            }
            if response.lost_focus() && parse_hex(input).is_some() {
                *input = hex(*value);
            }
        });
    });
}

fn adjust(ui: &mut Ui, name: &str, value: &mut f32, range: std::ops::RangeInclusive<f32>, unit: &str) {
    ui.push_id(name, |ui| {
        ui.horizontal(|ui| {
            label(ui, name);
            ui.visuals_mut().selection.bg_fill = palette(ui).accent;
            ui.spacing_mut().slider_width = (ui.available_width() - 80.).max(78.);
            ui.spacing_mut().interact_size.y = 24.;
            let response = ui.add(
                Slider::new(value, range)
                    .suffix(unit)
                    .step_by(1.)
                    .fixed_decimals(0)
                    .trailing_fill(true)
                    .update_while_editing(true),
            );
            if response.changed() {
                ui.ctx().request_repaint();
            }
        });
    });
}

fn percentage(ui: &mut Ui, name: &str, value: &mut f32, ceiling: f32, inverse: bool) {
    let mut display = if inverse { 1. - *value } else { *value } * 100.;
    let original = display;
    adjust(ui, name, &mut display, 0.0..=ceiling, "%");
    if display != original {
        *value = if inverse { 1. - display / 100. } else { display / 100. };
    }
}

fn group(ui: &mut Ui, name: &str, hint: &str) {
    let p = palette(ui);
    ui.horizontal_wrapped(|ui| {
        ui.label(RichText::new(name).font(heading(14.)));
        ui.label(RichText::new(hint).size(11.5).color(p.muted));
    });
}

fn focus(ui: &mut Ui, value: &mut f32, axis: &str) {
    let mut percent = *value * 100.;
    ui.label(axis);
    let r = ui.add(egui::DragValue::new(&mut percent)
        .range(0.0..=100.)
        .speed(0.5)
        .fixed_decimals(0)
        .suffix("%"))
        .on_hover_text("拖动或点击输入比例。只有图片超出窗口的方向会发生裁切。");
    if r.changed() {
        *value = percent / 100.;
        ui.ctx().request_repaint();
    }
}

fn controls(ui: &mut Ui, draft: &mut Draft, action: &mut Option<Action>) {
    let prefs = &mut draft.look.prefs;
    let p = palette(ui);
    ui.spacing_mut().item_spacing.y = 5.;
    ui.horizontal(|ui| {
        let width = ((ui.available_width() - ui.spacing().item_spacing.x) * 0.5).floor();
        if choice(ui, "经典", !prefs.enabled, width) {
            prefs.enabled = false;
        }
        if choice(ui, "磨砂玻璃", prefs.enabled, width) {
            prefs.enabled = true;
            if prefs.wallpaper != WallpaperSource::None && draft.look.photo.is_none() {
                let source = std::mem::take(&mut prefs.wallpaper);
                *action = Some(Action::Choose(source));
            }
        }
    });
    ui.add_space(4.);
    if !prefs.enabled {
        ui.label("保留原来的布局、配色和字号。");
        ui.label(RichText::new("选择「磨砂玻璃」可在这里实时调整透明度、配色与壁纸。两种风格都沿用当前的深浅主题。").color(p.muted));
        return;
    }
    group(ui, "玻璃", "透明度越高，底色越淡");
    percentage(ui, "透明度", &mut prefs.opacity, 100., true);
    percentage(ui, "模糊强度", &mut prefs.blur, 100., false);
    color_control(ui, "玻璃颜色", &mut prefs.tint, &mut draft.tint_hex,
        &[[238,243,250], [207,222,255], [221,206,255], [255,215,232], [255,231,199]]);
    color_control(ui, "强调色", &mut prefs.accent, &mut draft.accent_hex,
        &[[93,97,203], [33,110,211], [137,77,211], [190,66,131], [183,83,47]]);
    adjust(ui, "圆角", &mut prefs.radius, 0.0..=28., " pt");
    ui.add_space(2.);
    ui.separator();
    group(ui, "壁纸", "仅保存在本机 · PNG / JPEG，最大 20 MiB");
    let source = prefs.wallpaper;
    ui.horizontal_wrapped(|ui| {
        let w = (ui.available_width() - 2. * ui.spacing().item_spacing.x) / 3.;
        if choice(ui, "无壁纸", source == WallpaperSource::None, w * 0.8) {
            *action = Some(Action::Choose(WallpaperSource::None));
        }
        if choice(ui, "云上白龙守望者", source == WallpaperSource::Dragon, w * 1.2) {
            *action = Some(Action::Choose(WallpaperSource::Dragon));
        }
        if choice(ui, "从本机选图…", source == WallpaperSource::Custom, w - 1.) {
            *action = Some(Action::Pick);
        }
    });
    ui.horizontal_wrapped(|ui| {
        if draft.remove {
            ui.colored_label(p.warn, "应用时删除本机副本，不删除原图。");
            if ui.link("撤销移除").clicked() {
                *action = Some(Action::UndoRemove);
            }
        } else if draft.pending.is_some() {
            ui.label("正在预览新图，应用后替换本机副本。");
            if ui.link("放弃新图").clicked() {
                *action = Some(Action::Choose(WallpaperSource::None));
            }
        } else if source == WallpaperSource::Custom {
            ui.label("正在使用已存的本机副本");
            if ui.link("移除本机副本").clicked() {
                *action = Some(Action::Remove);
            }
        } else {
            ui.label(RichText::new(if source == WallpaperSource::None { "柔和渐变" } else { "内置壁纸" }).color(p.muted));
            if ui.link("使用已存的本机副本").clicked() {
                *action = Some(Action::Choose(WallpaperSource::Custom));
            }
        }
    });
    percentage(ui, "壁纸亮度", &mut prefs.brightness, 150., false);
    if source != WallpaperSource::None {
        ui.horizontal_wrapped(|ui| {
            label(ui, "裁切焦点");
            focus(ui, &mut prefs.focus_x, "左右");
            focus(ui, &mut prefs.focus_y, "上下");
            if ui.link("居中").clicked() {
                prefs.focus_x = 0.5;
                prefs.focus_y = 0.5;
            }
        });
    }
}

impl Appearance {
    pub(in crate::ui) fn editor(&mut self, ctx: &egui::Context) {
        if self.draft.is_none() {
            if let Some(warning) = &self.warning {
                let mut dismiss = false;
                let mut show = false;
                egui::Area::new(Id::new("外观加载提示"))
                    .anchor(Align2::RIGHT_BOTTOM, vec2(-16., -16.))
                    .order(egui::Order::Foreground)
                    .show(ctx, |ui| {
                        Frame::popup(ui.style()).show(ui, |ui| {
                            ui.set_max_width(320.);
                            ui.label(warning);
                            ui.horizontal(|ui| {
                                show = button(ui, "外观与壁纸").clicked();
                                dismiss = button(ui, "关闭").clicked();
                            });
                        });
                    });
                if dismiss {
                    self.warning = None;
                }
                if show {
                    self.open();
                }
            }
            return;
        }
        let id = Id::new("外观与壁纸");
        let screen = ctx.content_rect();
        let width = (screen.width() - 66.).clamp(230., if screen.width() < 1040. { 360. } else { 390. });
        let p = colors_for(ctx, ctx.style().visuals.dark_mode);
        let mut action = None;
        let work = self.work.as_ref().map(|(job, _)| *job);
        let draft = self.draft.as_mut().unwrap();
        let popup = egui::Modal::new(id)
            .area(egui::Modal::default_area(id).anchor(Align2::LEFT_TOP, vec2(7., 7.)))
            .frame(Frame::new().inner_margin(18.).corner_radius(20.)
                .fill(p.panel).stroke(Stroke::new(1_f32, p.border))
                .shadow(egui::Shadow { offset: [4, 9], blur: 28, spread: 0, color: Color32::from_black_alpha(38) }))
            .backdrop_color(Color32::TRANSPARENT)
            .show(ctx, |ui| {
                ui.set_width(width);
                ui.horizontal(|ui| {
                    ui.label(RichText::new("外观与壁纸").font(heading(19.)));
                    right(ui, |ui| {
                        ui.label(RichText::new("实时预览").size(12.).color(p.accent));
                    });
                });
                let startup_warning = self.warning.as_ref().filter(|_| draft.pending.is_none() && !draft.remove);
                let issue = draft.warning.as_ref().or(startup_warning);
                let reserved = if issue.is_some() || draft.invalid_hex() { 206. } else if work.is_some() { 186. } else { 161. };
                ScrollArea::vertical().id_salt("外观选项")
                    .auto_shrink([false, true])
                    .max_height((screen.height() - reserved).max(85.))
                    .show(ui, |ui| {
                        ui.set_width(width - 12.);
                        ui.add_enabled_ui(work.is_none(), |ui| controls(ui, draft, &mut action));
                    });
                ui.separator();
                if let Some(job) = work {
                    ui.label(match job {
                        Work::Save => "正在保存本机外观…",
                        Work::Pick => "等待选择或处理图片…",
                        Work::Read | Work::Init => "正在加载壁纸…",
                    });
                } else if draft.invalid_hex() {
                    ui.colored_label(p.bad, "请输入 6 位十六进制颜色，例如 #EEF3FA。");
                } else if let Some(error) = draft.warning.as_ref().or(startup_warning) {
                    ui.horizontal_wrapped(|ui| {
                        ui.colored_label(p.bad, error);
                        if draft.look.prefs.enabled && !draft.remove && draft.pending.is_none()
                            && draft.look.prefs.wallpaper != WallpaperSource::Custom
                            && (startup_warning.is_some() || draft.save_failed)
                            && ui.link("移除失效副本").clicked() {
                            action = Some(Action::Remove);
                        }
                    });
                }
                ui.horizontal(|ui| {
                    if ui.add_enabled_ui(work.is_none(), |ui| button(ui, "恢复默认")).inner
                        .on_hover_text("预览经典模式和默认参数，不删除本机副本").clicked() {
                        action = Some(Action::Restore);
                    }
                    right(ui, |ui| {
                        if ui.add_enabled_ui(work.is_none() && !draft.invalid_hex(), |ui| primary(ui, "应用")).inner.clicked() {
                            action = Some(Action::Apply);
                        }
                        if ui.add_enabled_ui(work != Some(Work::Save), |ui| button(ui, "取消")).inner.clicked() {
                            action = Some(Action::Cancel);
                        }
                    });
                });
            });
        if popup.should_close() && work != Some(Work::Save) {
            action = Some(Action::Cancel);
        }
        match action {
            Some(Action::Restore) => *draft = Draft::new(Look::default()),
            Some(Action::Remove) => {
                draft.select(WallpaperSource::None, None);
                draft.remove = true;
            }
            Some(Action::UndoRemove) => {
                draft.remove = false;
                self.load(ctx, WallpaperSource::Custom);
            }
            Some(Action::Choose(source)) => self.load(ctx, source),
            Some(Action::Pick) => self.pick(ctx),
            Some(Action::Apply) => self.apply(ctx),
            Some(Action::Cancel) => self.cancel(),
            None => {}
        }
        if action.is_some() {
            ctx.request_repaint();
        }
    }
}
