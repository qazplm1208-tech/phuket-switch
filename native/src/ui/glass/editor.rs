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
        self.look.prefs.enabled
            && (parse_hex(&self.tint_hex).is_none() || parse_hex(&self.accent_hex).is_none())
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
        Button::new(RichText::new(title).font(heading(12.5)).color(if on {
            p.contrast()
        } else {
            p.text
        }))
        .fill(if on { p.primary } else { p.faint })
        .stroke(if on {
            Stroke::NONE
        } else {
            Stroke::new(1_f32, p.border)
        })
        .corner_radius(glass::skin(ui.ctx()).map_or(12., |s| s.control_radius()))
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

fn color_control(
    ui: &mut Ui,
    title: &str,
    value: &mut [u8; 3],
    input: &mut String,
    options: &[[u8; 3]],
) {
    let p = palette(ui);
    ui.push_id(title, |ui| {
        ui.horizontal(|ui| {
            label(ui, title);
            ui.spacing_mut().item_spacing.x = 5.;
            let count = if ui.available_width() < 250. {
                3
            } else {
                options.len()
            };
            for &rgb in &options[..count] {
                let name = hex(rgb);
                let (rect, response) = ui.allocate_exact_size(Vec2::splat(23.), Sense::click());
                let response = response
                    .on_hover_cursor(egui::CursorIcon::PointingHand)
                    .on_hover_text(format!("{title} · {name}"));
                response.widget_info(|| {
                    egui::WidgetInfo::selected(
                        egui::WidgetType::RadioButton,
                        ui.is_enabled(),
                        rgb == *value,
                        format!("{title} {name}"),
                    )
                });
                if response.clicked() {
                    *value = rgb;
                    *input = name;
                }
                ui.painter().circle_filled(
                    rect.center(),
                    8.6,
                    Color32::from_rgb(rgb[0], rgb[1], rgb[2]),
                );
                ui.painter()
                    .circle_stroke(rect.center(), 8.6, Stroke::new(0.8_f32, p.border));
                if response.has_focus() || response.hovered() || *value == rgb {
                    ui.painter()
                        .circle_stroke(rect.center(), 11., Stroke::new(1.6_f32, p.accent));
                }
            }
            let mut tint = Color32::from_rgb(value[0], value[1], value[2]);
            let picker = ui
                .add_sized(
                    vec2(32., 26.),
                    Button::new("")
                        .fill(tint)
                        .stroke(Stroke::new(1_f32, p.strong_border()))
                        .corner_radius(glass::skin(ui.ctx()).map_or(7., |s| s.control_radius())),
                )
                .on_hover_text("打开取色器");
            picker.widget_info(|| {
                egui::WidgetInfo::labeled(
                    egui::WidgetType::ColorButton,
                    ui.is_enabled(),
                    format!("{title}取色器"),
                )
            });
            egui::Popup::menu(&picker)
                .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
                .show(|ui| {
                    ui.spacing_mut().slider_width = 260.;
                    if egui::color_picker::color_picker_color32(
                        ui,
                        &mut tint,
                        egui::color_picker::Alpha::Opaque,
                    ) {
                        *value = [tint.r(), tint.g(), tint.b()];
                        *input = hex(*value);
                    }
                });
            let response = ui.add(
                TextEdit::singleline(input)
                    .char_limit(7)
                    .margin(Margin::symmetric(6, 4))
                    .desired_width((ui.available_width() - 12.).max(72.))
                    .hint_text("#RRGGBB")
                    .font(egui::TextStyle::Monospace),
            );
            if response.changed()
                && let Some(rgb) = parse_hex(input)
            {
                *value = rgb;
            }
            if response.lost_focus() && parse_hex(input).is_some() {
                *input = hex(*value);
            }
        });
    });
}

fn adjust(
    ui: &mut Ui,
    name: &str,
    value: &mut f32,
    range: std::ops::RangeInclusive<f32>,
    unit: &str,
) {
    ui.push_id(name, |ui| {
        ui.horizontal(|ui| {
            label(ui, name);
            let field = 58.;
            let p = palette(ui);
            let slider = ui
                .scope(|ui| {
                    let dark = ui.visuals().dark_mode;
                    ui.visuals_mut().selection.bg_fill = if dark {
                        p.accent.lerp_to_gamma(Color32::WHITE, 0.26)
                    } else {
                        p.accent
                    };
                    ui.visuals_mut().widgets.inactive.bg_fill = if dark {
                        Color32::from_rgb(126, 135, 161)
                    } else {
                        Color32::from_rgb(145, 153, 178)
                    };
                    ui.spacing_mut().slider_width =
                        (ui.available_width() - field - ui.spacing().item_spacing.x).max(78.);
                    ui.spacing_mut().slider_rail_height = 6.;
                    // egui 会把进度段末端延伸一个圆角。轨道只用自身半高，
                    // 不继承大面板或按钮的半径；0 pt 时保留直角。
                    let rail_radius = (ui.spacing().slider_rail_height * 0.5).floor() as u8;
                    let rail = &mut ui.visuals_mut().widgets.inactive;
                    rail.corner_radius = rail.corner_radius.at_most(rail_radius);
                    // 滑块的外形与进度段解耦，不再借用轨道的小圆角。
                    let thumb = if rail.corner_radius == CornerRadius::ZERO {
                        egui::style::HandleShape::Rect { aspect_ratio: 0.75 }
                    } else {
                        egui::style::HandleShape::Circle
                    };
                    ui.spacing_mut().interact_size.y = 24.;
                    ui.add(
                        Slider::new(value, range.clone())
                            .handle_shape(thumb)
                            .show_value(false)
                            .step_by(1.)
                            .fixed_decimals(0)
                            .trailing_fill(true)
                            .update_while_editing(true),
                    )
                })
                .inner;
            let number = ui.add_sized(
                vec2(field, 25.),
                egui::DragValue::new(value)
                    .range(range)
                    .speed(1.)
                    .fixed_decimals(0)
                    .suffix(unit),
            );
            if slider.changed() || number.changed() {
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
        *value = if inverse {
            1. - display / 100.
        } else {
            display / 100.
        };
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
    let r = ui
        .add(
            egui::DragValue::new(&mut percent)
                .range(0.0..=100.)
                .speed(0.5)
                .fixed_decimals(0)
                .suffix("%"),
        )
        .on_hover_text("拖动或点击输入比例。只有图片超出窗口的方向会发生裁切。");
    if r.changed() {
        *value = percent / 100.;
        ui.ctx().request_repaint();
    }
}

fn controls(ui: &mut Ui, draft: &mut Draft, has_custom: bool, action: &mut Option<Action>) {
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
    color_control(
        ui,
        "玻璃颜色",
        &mut prefs.tint,
        &mut draft.tint_hex,
        &[
            [238, 243, 250],
            [207, 222, 255],
            [221, 206, 255],
            [255, 215, 232],
            [255, 231, 199],
        ],
    );
    color_control(
        ui,
        "强调色",
        &mut prefs.accent,
        &mut draft.accent_hex,
        &[
            [93, 97, 203],
            [33, 110, 211],
            [137, 77, 211],
            [190, 66, 131],
            [183, 83, 47],
        ],
    );
    adjust(ui, "圆角", &mut prefs.radius, 0.0..=28., " pt");
    ui.add_space(2.);
    ui.separator();
    group(ui, "壁纸", "仅保存在本机 · PNG / JPEG，最大 20 MiB");
    let source = prefs.wallpaper;
    let available = ui.available_width();
    let w = (available - 2. * ui.spacing().item_spacing.x) / 3.;
    let sizes = if available >= 316. {
        let first = (w * 0.8).round();
        let middle = (w * 1.2).round();
        [first, middle, (3. * w - first - middle).floor()]
    } else {
        [available; 3]
    };
    ui.horizontal_wrapped(|ui| {
        if choice(ui, "无壁纸", source == WallpaperSource::None, sizes[0]) {
            *action = Some(Action::Choose(WallpaperSource::None));
        }
        if choice(
            ui,
            "云上白龙守望者",
            source == WallpaperSource::Dragon,
            sizes[1],
        ) {
            *action = Some(Action::Choose(WallpaperSource::Dragon));
        }
        if choice(
            ui,
            "从本机选图…",
            source == WallpaperSource::Custom,
            sizes[2],
        ) {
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
            ui.label(if has_custom {
                "正在预览新图，应用后替换本机副本。"
            } else {
                "正在预览新图，应用后保存到本机。"
            });
            if ui.link("放弃新图").clicked() {
                *action = Some(Action::Choose(WallpaperSource::None));
            }
        } else if source == WallpaperSource::Custom {
            ui.label("正在使用已存的本机副本");
            if ui.link("移除本机副本").clicked() {
                *action = Some(Action::Remove);
            }
        } else {
            ui.label(
                RichText::new(if source == WallpaperSource::None {
                    "柔和渐变"
                } else {
                    "内置壁纸"
                })
                .color(p.muted),
            );
            if has_custom && ui.link("使用已存的本机副本").clicked() {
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

// 预览抽屉覆盖的文本不能只留下后半句。仅处理背后已绘制的文字，不改变布局和热区。
fn protect_underlay(ctx: &egui::Context, panel: Rect, color: Color32) {
    fn visit(
        shape: &mut egui::Shape,
        clip: Rect,
        panel: Rect,
        color: Color32,
        cards: &mut Vec<Rect>,
    ) {
        match shape {
            egui::Shape::Vec(parts) => {
                for part in parts {
                    visit(part, clip, panel, color, cards);
                }
            }
            egui::Shape::Rect(r)
                if r.fill == color && r.brush.is_none() && r.rect.intersects(panel) =>
            {
                cards.push(r.rect.intersect(clip));
            }
            egui::Shape::Circle(dot) if !panel.contains(dot.center) => {
                if cards
                    .iter()
                    .rev()
                    .any(|card| card.contains(dot.center) && panel.contains(card.center()))
                {
                    // 大半张卡片已经被抽屉挡住，不让孤立状态点留在可见的窄边上。
                    *shape = egui::Shape::Noop;
                }
            }
            egui::Shape::Text(text) => {
                let bounds = text.visual_bounding_rect().intersect(clip);
                if !bounds.is_positive() || !bounds.intersects(panel) || panel.contains_rect(bounds)
                {
                    return;
                }
                // 单独居中的说明如仍有余量，只平移文字至可见区。标签、分栏和短状态
                // 没有安全余量则整项隐去，特别是不能把否定词和后续状态拆开显示。
                let pad = bounds.height() * 0.5;
                if let Some(owner) = cards.iter().rev().find(|r| r.contains_rect(bounds))
                    && bounds.left() < panel.right()
                    && bounds.right() > panel.right()
                    && (owner.center().x - bounds.center().x).abs() < pad
                    && owner.right() - panel.right() > bounds.width() + 2. * pad
                    && bounds.width() > bounds.height() * 6.
                {
                    text.pos.x += panel.right() + pad - bounds.left();
                } else {
                    *shape = egui::Shape::Noop;
                }
            }
            _ => {}
        }
    }
    let layers = ctx.memory(|m| {
        m.layer_ids()
            .filter(|l| l.order == egui::Order::Background)
            .collect::<Vec<_>>()
    });
    ctx.graphics_mut(|graphics| {
        for id in layers {
            let Some(layer) = graphics.get_mut(id) else {
                continue;
            };
            let mut cards = Vec::new();
            let count = layer.all_entries().len();
            for index in 0..count {
                layer.mutate_shape(egui::layers::ShapeIdx(index), |entry| {
                    visit(&mut entry.shape, entry.clip_rect, panel, color, &mut cards);
                });
            }
        }
    });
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
        let width =
            (screen.width() - 66.).clamp(230., if screen.width() < 1040. { 360. } else { 390. });
        let p = colors_for(ctx, ctx.style().visuals.dark_mode);
        let column = width - 12.;
        let corner = glass::skin(ctx).map_or(20., |skin| skin.outer_radius());
        let mut action = None;
        let work = self.work.as_ref().map(|(job, _)| *job);
        let draft = self.draft.as_mut().unwrap();
        let popup = egui::Modal::new(id)
            .area(egui::Modal::default_area(id).anchor(Align2::LEFT_TOP, vec2(7., 7.)))
            .frame(
                Frame::new()
                    .inner_margin(Margin {
                        top: 18,
                        bottom: 18,
                        left: 18,
                        right: 6,
                    })
                    .corner_radius(corner)
                    .fill(p.panel)
                    .stroke(Stroke::new(1_f32, p.border))
                    .shadow(egui::Shadow {
                        offset: [4, 9],
                        blur: 28,
                        spread: 0,
                        color: Color32::from_black_alpha(38),
                    }),
            )
            .backdrop_color(Color32::TRANSPARENT)
            .show(ctx, |ui| {
                ui.set_width(width);
                ui.horizontal(|ui| {
                    ui.set_width(column);
                    ui.label(RichText::new("外观与壁纸").font(heading(19.)));
                    right(ui, |ui| {
                        ui.label(RichText::new("实时预览").size(12.).color(p.accent));
                    });
                });
                let startup_warning = self
                    .warning
                    .as_ref()
                    .filter(|_| draft.pending.is_none() && !draft.remove);
                let issue = draft.warning.as_ref().or(startup_warning);
                let reserved = if issue.is_some() || draft.invalid_hex() {
                    206.
                } else if work.is_some() {
                    186.
                } else {
                    161.
                };
                ScrollArea::vertical()
                    .id_salt("外观选项")
                    .auto_shrink([false, true])
                    .max_height((screen.height() - reserved).max(85.))
                    .show(ui, |ui| {
                        ui.set_width(column);
                        ui.add_enabled_ui(work.is_none(), |ui| {
                            controls(ui, draft, self.has_custom, &mut action)
                        });
                    });
                ui.scope(|ui| {
                    ui.set_width(column);
                    ui.separator();
                });
                if let Some(job) = work {
                    ui.label(match job {
                        Work::Save => "正在保存本机外观…",
                        Work::Pick => "等待选择或处理图片…",
                        Work::Read | Work::ReadCustom | Work::Init => "正在加载壁纸…",
                    });
                } else if draft.invalid_hex() {
                    ui.colored_label(p.bad, "请输入 6 位十六进制颜色，例如 #EEF3FA。");
                } else if let Some(error) = draft.warning.as_ref().or(startup_warning) {
                    ui.horizontal_wrapped(|ui| {
                        ui.colored_label(p.bad, error);
                        if draft.look.prefs.enabled
                            && !draft.remove
                            && draft.pending.is_none()
                            && draft.look.prefs.wallpaper != WallpaperSource::Custom
                            && (startup_warning.is_some() || draft.offer_removal)
                            && ui.link("移除失效副本").clicked()
                        {
                            action = Some(Action::Remove);
                        }
                    });
                }
                ui.horizontal(|ui| {
                    ui.set_width(column);
                    if ui
                        .add_enabled_ui(work.is_none(), |ui| button(ui, "恢复默认"))
                        .inner
                        .on_hover_text("预览经典模式和默认参数，不删除本机副本")
                        .clicked()
                    {
                        action = Some(Action::Restore);
                    }
                    right(ui, |ui| {
                        if ui
                            .add_enabled_ui(work.is_none() && !draft.invalid_hex(), |ui| {
                                primary(ui, "应用")
                            })
                            .inner
                            .clicked()
                        {
                            action = Some(Action::Apply);
                        }
                        if ui
                            .add_enabled_ui(work != Some(Work::Save), |ui| button(ui, "取消"))
                            .inner
                            .clicked()
                        {
                            action = Some(Action::Cancel);
                        }
                    });
                });
            });
        protect_underlay(ctx, popup.response.rect, p.panel);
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
