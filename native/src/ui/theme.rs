//! 原生界面的颜色、字体、交互控件和线性图标。浅色和深色使用同一布局。
use super::*;

mod clients;
pub(super) use clients::client_mark;

#[derive(Clone, Copy)]
pub(super) struct Palette {
    pub text: Color32,
    pub muted: Color32,
    pub secondary_weight: f32,
    pub accent: Color32,
    pub soft: Color32,
    pub border: Color32,
    pub panel: Color32,
    pub bg: Color32,
    pub good: Color32,
    pub warn: Color32,
    pub bad: Color32,
    pub faint: Color32,
    pub rail: Color32,
    pub primary: Color32,
    pub live_dot: Color32,
    pub idle_dot: Color32,
}
const fn rgb(n: u32) -> Color32 {
    Color32::from_rgb((n >> 16) as u8, (n >> 8) as u8, n as u8)
}
// 经典主题：冷灰底、纸白或石墨面板。只把交互、当前项和焦点染成蓝色。
pub(super) fn colors(dark: bool) -> Palette {
    if dark {
        Palette {
            text: rgb(0xf1f3f7),
            muted: rgb(0xa0a9ba),
            secondary_weight: 0.76,
            accent: rgb(0x88b4ff),
            soft: rgb(0x313744),
            border: rgb(0x373c47),
            panel: rgb(0x21252e),
            bg: rgb(0x171a21),
            good: rgb(0x8ac6f9),
            warn: rgb(0xffbe6c),
            bad: rgb(0xff8988),
            faint: rgb(0x2a2f3a),
            rail: rgb(0x1c2028),
            primary: rgb(0x3570d8),
            live_dot: rgb(0x46cda1),
            idle_dot: rgb(0x8b94a4),
        }
    } else {
        Palette {
            text: rgb(0x191f2b),
            muted: rgb(0x626d80),
            secondary_weight: 0.73,
            accent: rgb(0x225ec7),
            soft: rgb(0xe9edf4),
            border: rgb(0xdfe4ec),
            panel: Color32::WHITE,
            bg: rgb(0xf6f7fa),
            good: rgb(0x326596),
            warn: rgb(0xa65a15),
            bad: rgb(0xc4393f),
            faint: rgb(0xf1f4f8),
            rail: rgb(0xeff2f6),
            primary: rgb(0x2463d5),
            live_dot: rgb(0x22b982),
            idle_dot: rgb(0x939daf),
        }
    }
}
impl Palette {
    pub(super) fn contrast(self) -> Color32 {
        if self.primary.intensity() < 0.52 {
            Color32::WHITE
        } else {
            rgb(0x09090b)
        }
    }
    pub(super) fn strong_border(self) -> Color32 {
        self.panel.lerp_to_gamma(self.text, 0.155)
    }
    pub(super) fn secondary(self) -> Color32 {
        self.panel.lerp_to_gamma(self.text, self.secondary_weight)
    }
    pub(super) fn live(self) -> Color32 {
        self.live_dot
    }
    pub(super) fn idle(self) -> Color32 {
        self.idle_dot
    }
}
pub(super) fn palette(ui: &Ui) -> Palette {
    colors_for(ui.ctx(), ui.visuals().dark_mode)
}
pub(super) fn colors_for(ctx: &egui::Context, dark: bool) -> Palette {
    glass::skin(ctx).map_or_else(|| colors(dark), |s| s.palette)
}
pub(super) fn set_style(ctx: &egui::Context, dark: bool) {
    ctx.set_theme(if dark {
        egui::Theme::Dark
    } else {
        egui::Theme::Light
    });
    let material = glass::skin(ctx);
    let p = colors_for(ctx, dark);
    let mut v = if dark {
        egui::Visuals::dark()
    } else {
        egui::Visuals::light()
    };
    v.override_text_color = None;
    v.weak_text_color = Some(p.muted);
    v.panel_fill = p.bg;
    v.window_fill = p.panel;
    v.faint_bg_color = p.faint;
    v.extreme_bg_color = p.faint;
    v.text_edit_bg_color = Some(if material.is_some() { p.bg } else { p.faint });
    v.warn_fg_color = p.warn;
    v.error_fg_color = p.bad;
    v.selection.bg_fill = if let Some(skin) = material {
        skin.active_fill()
    } else {
        p.panel
            .lerp_to_gamma(p.accent, if dark { 0.23 } else { 0.12 })
    };
    v.selection.stroke = Stroke::new(1.5_f32, p.text);
    v.hyperlink_color = material.map_or(p.accent, |s| s.link_ink());
    v.window_corner_radius =
        CornerRadius::same(material.map_or(14, |s| s.outer_radius().round() as u8));
    v.menu_corner_radius = CornerRadius::same(material.map_or(10, |s| s.radius().round() as u8));
    v.window_stroke = Stroke::new(0.8_f32, p.border);
    v.widgets.noninteractive.weak_bg_fill = p.panel;
    v.widgets.noninteractive.bg_stroke = Stroke::new(1_f32, p.border);
    v.widgets.noninteractive.fg_stroke = Stroke::new(1.4_f32, p.text);
    v.widgets.inactive.bg_stroke = Stroke::new(1_f32, p.border);
    v.widgets.inactive.weak_bg_fill = p.panel;
    v.widgets.inactive.fg_stroke = Stroke::new(1.4_f32, p.text);
    v.widgets.inactive.bg_fill = p.faint;
    v.widgets.hovered.weak_bg_fill = p.soft;
    v.widgets.hovered.bg_stroke = Stroke::new(0.9_f32, p.panel.lerp_to_gamma(p.accent, 0.44));
    v.widgets.hovered.fg_stroke = Stroke::new(1.4_f32, p.accent);
    v.widgets.hovered.bg_fill = p.soft;
    v.widgets.active.bg_stroke = Stroke::new(1.25_f32, p.accent);
    // egui 同时拿此色绘制所有 strong 正文，不能让普通标题看起来都像链接。
    v.widgets.active.fg_stroke = Stroke::new(1.4_f32, p.text);
    v.widgets.active.weak_bg_fill = p.soft;
    v.widgets.open.weak_bg_fill = p.soft;
    for w in [
        &mut v.widgets.noninteractive,
        &mut v.widgets.inactive,
        &mut v.widgets.active,
        &mut v.widgets.hovered,
        &mut v.widgets.open,
    ] {
        w.corner_radius =
            CornerRadius::same(material.map_or(8, |s| s.control_radius().round() as u8));
        w.expansion = 0.;
    }
    ctx.set_visuals(v);
    ctx.style_mut(|style| {
        style.spacing.item_spacing = vec2(8., 8.);
        style.spacing.interact_size = vec2(34., 30.);
        style.spacing.combo_width = 165.;
        style.spacing.button_padding = vec2(11., 5.);
        style.spacing.icon_width = 16.;
        style.spacing.menu_margin = Margin::same(7);
        style.spacing.window_margin = Margin::same(18);
        style.visuals.resize_corner_size = 8.;
        style.animation_time = 0.125;
        for (kind, size) in [
            (egui::TextStyle::Small, 12.),
            (egui::TextStyle::Body, 13.5),
            (egui::TextStyle::Button, 13.),
            (egui::TextStyle::Heading, 20.),
        ] {
            style.text_styles.insert(kind, FontId::proportional(size));
        }
        style
            .text_styles
            .insert(egui::TextStyle::Monospace, FontId::monospace(12.));
    });
}
pub(super) fn load_fonts(ctx: &egui::Context) {
    // 使用操作系统的简体中文字体；仅上传当前界面实际需要的字形。
    let mut fonts = egui::FontDefinitions::default();
    let win = std::env::var_os("WINDIR")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| "C:/Windows".into())
        .join("Fonts");
    let chinese = [
        win.join("msyh.ttc"),
        win.join("Deng.ttf"),
        win.join("simhei.ttf"),
        win.join("NotoSansSC-VF.ttf"),
        "/System/Library/Fonts/PingFang.ttc".into(),
        "/System/Library/Fonts/STHeiti Medium.ttc".into(),
        "/System/Library/Fonts/Supplemental/Songti.ttc".into(),
        "/usr/share/fonts/opentype/noto/NotoSansCJK-Regular.ttc".into(),
        "/usr/share/fonts/truetype/wqy/wqy-microhei.ttc".into(),
    ];
    // 字体只来自系统目录。只读映射由进程持有到退出，避免 FontData 和字体解析器各复制一份大字库。
    type Map = std::sync::OnceLock<Option<(memmap2::Mmap, u32)>>;
    static CJK: Map = Map::new();
    static LATIN: Map = Map::new();
    static CJK_BOLD: Map = Map::new();
    static LATIN_BOLD: Map = Map::new();
    fn register(
        fonts: &mut egui::FontDefinitions,
        cache: &'static Map,
        paths: &[std::path::PathBuf],
        name: &str,
    ) -> bool {
        let data = cache.get_or_init(|| {
            paths.iter().find_map(|path| {
                let mut opts = std::fs::File::options();
                opts.read(true);
                #[cfg(windows)]
                {
                    use std::os::windows::fs::OpenOptionsExt;
                    opts.share_mode(1 | 4);
                }
                let file = opts.open(path).ok()?;
                if !file.metadata().ok()?.is_file() {
                    return None;
                }
                // 系统字体文件只读，Windows 禁止并发写入；映射不会用于用户可编辑的字体。
                let data = unsafe { memmap2::Mmap::map(&file) }.ok()?;
                let index = if path.ends_with("NotoSansCJK-Regular.ttc") {
                    2
                } else {
                    0
                };
                Some((data, index))
            })
        });
        let Some((data, index)) = data else {
            return false;
        };
        let mut font = egui::FontData::from_static(data);
        font.index = *index;
        fonts.font_data.insert(name.into(), Arc::new(font));
        true
    }
    if register(&mut fonts, &CJK, &chinese, "系统中文") {
        for family in fonts.families.values_mut() {
            family.push("系统中文".into())
        }
    }
    if register(&mut fonts, &LATIN, &[win.join("segoeui.ttf")], "界面西文") {
        fonts
            .families
            .entry(egui::FontFamily::Proportional)
            .or_default()
            .insert(0, "界面西文".into());
    }
    let mut bold = Vec::new();
    if register(
        &mut fonts,
        &LATIN_BOLD,
        &[win.join("seguisb.ttf"), win.join("segoeuib.ttf")],
        "西文标题",
    ) {
        bold.push("西文标题".into())
    }
    if register(&mut fonts, &CJK_BOLD, &[win.join("msyhbd.ttc")], "中文标题") {
        bold.push("中文标题".into())
    }
    bold.extend_from_slice(&fonts.families[&egui::FontFamily::Proportional]);
    fonts
        .families
        .insert(egui::FontFamily::Name("标题".into()), bold);
    // Windows 使用系统符号字体补全对勾、箭头等符号。
    static SYMBOLS: Map = Map::new();
    if register(&mut fonts, &SYMBOLS, &[win.join("seguisym.ttf")], "符号") {
        for family in fonts.families.values_mut() {
            family.push("符号".into())
        }
    }
    ctx.set_fonts(fonts);
}
pub(super) fn heading(size: f32) -> FontId {
    FontId::new(size, egui::FontFamily::Name("标题".into()))
}
pub(super) fn elevated(ui: &Ui) -> egui::Shadow {
    if glass::skin(ui.ctx()).is_some() {
        return egui::Shadow::NONE;
    }
    egui::Shadow {
        offset: [0, 2],
        blur: 10,
        spread: 0,
        color: if ui.visuals().dark_mode {
            Color32::from_black_alpha(21)
        } else {
            Color32::from_rgba_unmultiplied(36, 53, 84, 9)
        },
    }
}

// 标签是信息而非按钮。按文字本身定高，不继承整行按钮的高度。
pub(super) fn chip(ui: &mut Ui, text: &str, color: Color32) {
    let p = palette(ui);
    let material = glass::skin(ui.ctx());
    let plain = color == p.muted || color == p.text || color == p.secondary();
    let fill = if plain {
        p.faint
    } else {
        p.panel
            .lerp_to_gamma(color, if ui.visuals().dark_mode { 0.15 } else { 0.085 })
    };
    let ink = if plain { p.secondary() } else { color };
    let space = if ui.layout().main_wrap() {
        ui.max_rect().width()
    } else {
        ui.available_width()
    };
    let mut job =
        egui::text::LayoutJob::simple_singleline(text.into(), FontId::proportional(11.6), ink);
    job.wrap.max_width = (space - 14.).max(1.);
    job.wrap.break_anywhere = true;
    job.wrap.max_rows = 1;
    let line = ui.painter().layout_job(job);
    let size = vec2(
        (line.size().x + 14.).min(space.max(1.)),
        line.size().y.max(14.) + 5.,
    );
    let (rect, response) = ui.allocate_exact_size(size, Sense::hover());
    response
        .widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Label, ui.is_enabled(), text));
    if line.elided {
        response.on_hover_text(text);
    }
    if material.is_none() {
        ui.painter().rect_filled(rect, 5.5, fill);
    }
    ui.painter()
        .with_clip_rect(rect)
        .galley(rect.center() - line.size() * 0.5, line, ink);
}
pub(super) fn section(ui: &mut Ui, title: &str) {
    ui.label(
        RichText::new(title)
            .font(heading(15.))
            .color(palette(ui).text),
    );
}
pub(super) fn hint(ui: &mut Ui, body: &str) {
    ui.label(RichText::new(body).size(13.).color(palette(ui).muted));
}
pub(super) fn empty(ui: &mut Ui, title: &str, description: &str) {
    let p = palette(ui);
    content_frame(ui).inner_margin(24.).show(ui, |ui| {
        ui.set_min_width(ui.available_width().max(1.));
        ui.vertical_centered(|ui| {
            ui.add_space(8.);
            let (r, _) = ui.allocate_exact_size(Vec2::splat(38.), Sense::hover());
            draw_icon(ui, r.center(), 27., Icon::Stack, p.accent);
            section(ui, title);
            hint(ui, description);
            ui.add_space(12.);
        });
    });
}

// 细线只界定层级，投影只给整块内容；避免每层嵌套都叠一圈深色边缘。
pub(super) fn content_frame(ui: &Ui) -> Frame {
    let p = palette(ui);
    let glass = glass::skin(ui.ctx());
    Frame::new()
        .fill(p.panel)
        .stroke(Stroke::new(
            1_f32,
            if glass.is_some() {
                p.border
            } else {
                p.border.gamma_multiply(0.64)
            },
        ))
        .shadow(elevated(ui))
        .corner_radius(glass.map_or(13., |s| s.radius()))
}
pub(super) fn card<R>(ui: &mut Ui, content: impl FnOnce(&mut Ui) -> R) -> R {
    let result = content_frame(ui).inner_margin(14.).show(ui, |ui| {
        ui.set_min_width(ui.available_width().max(1.));
        ui.vertical(content).inner
    });
    ui.add_space(4.);
    result.inner
}

// 一组说明或工具共用一块磨砂底；经典模式不额外套卡，不改变布局。
pub(super) fn quiet_group<R>(ui: &mut Ui, content: impl FnOnce(&mut Ui) -> R) -> R {
    let Some(skin) = glass::skin(ui.ctx()) else {
        return content(ui);
    };
    let paint = ui.painter().add(egui::Shape::Noop);
    let band = Frame::new()
        .inner_margin(Margin::symmetric(12, 7))
        .show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            content(ui)
        });
    ui.painter().set(paint, skin.quiet(band.response.rect));
    band.inner
}

pub(super) fn right<R>(ui: &mut Ui, content: impl FnOnce(&mut Ui) -> R) -> R {
    ui.with_layout(Layout::right_to_left(Align::Center), content)
        .inner
}
fn btn(ui: &mut Ui, label: String, kind: u8) -> Response {
    let p = palette(ui);
    let material = glass::skin(ui.ctx());
    let radius = material.map_or(8., |s| s.control_radius());
    let (fg, bg) = match kind {
        1 if !ui.is_enabled() => (p.secondary(), p.soft),
        1 => (p.contrast(), p.primary),
        2 => (p.bad, p.panel.lerp_to_gamma(p.bad, 0.085)),
        3 => (
            material.map_or(p.accent, |s| s.link_ink()),
            p.panel
                .lerp_to_gamma(p.accent, if ui.visuals().dark_mode { 0.14 } else { 0.08 }),
        ),
        _ => (
            p.text,
            if material.is_some() {
                p.faint
            } else {
                p.panel
                    .lerp_to_gamma(p.text, if ui.visuals().dark_mode { 0.084 } else { 0.052 })
            },
        ),
    };
    let font = if kind == 1 {
        heading(12.6)
    } else {
        FontId::proportional(12.8)
    };
    let text = RichText::new(label).font(font).color(fg);
    let r = ui
        .add(
            Button::new(text)
                .min_size(vec2(0., 32.))
                .corner_radius(radius)
                .fill(bg)
                .stroke(Stroke::NONE),
        )
        .on_hover_cursor(egui::CursorIcon::PointingHand);
    if r.has_focus() {
        ui.painter().rect_stroke(
            r.rect.expand(1.5),
            radius + 1.5,
            Stroke::new(1.2_f32, if kind == 2 { p.bad } else { p.accent }),
            egui::StrokeKind::Inside,
        );
    }
    if r.hovered() || r.is_pointer_button_down_on() {
        let tint = if kind == 1 {
            Color32::BLACK
        } else if kind == 2 {
            p.bad
        } else {
            p.accent
        };
        ui.painter().rect_filled(
            r.rect,
            radius,
            tint.gamma_multiply(if r.is_pointer_button_down_on() {
                0.14
            } else {
                0.065
            }),
        );
    }
    r
}
pub(super) fn primary(ui: &mut Ui, label: impl Into<String>) -> Response {
    btn(ui, label.into(), 1)
}
pub(super) fn button(ui: &mut Ui, label: impl Into<String>) -> Response {
    btn(ui, label.into(), 0)
}
pub(super) fn soft_action(ui: &mut Ui, label: impl Into<String>) -> Response {
    btn(ui, label.into(), 3)
}
pub(super) fn danger(ui: &mut Ui, label: impl Into<String>) -> Response {
    btn(ui, label.into(), 2)
}
pub(super) fn tabs(ui: &mut Ui, chosen: &mut usize, names: &[&str]) -> bool {
    let surface = glass::skin(ui.ctx());
    let p = palette(ui);
    let previous = *chosen;
    let start = ui.cursor().left();
    let end = ui.max_rect().right();
    let base = surface.map(|_| ui.painter().add(egui::Shape::Noop));
    let width = ui.available_width();
    let tight = names.len() >= 7 && width < 770.;
    let (size, pad) = if tight { (12., 8.) } else { (12.8, 12.) };
    let row = ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing = vec2(3., 4.);
        for (i, name) in names.iter().enumerate() {
            let on = *chosen == i;
            let font = if on {
                heading(size)
            } else {
                FontId::proportional(size)
            };
            let title = ui.painter().layout_no_wrap(
                (*name).to_string(),
                font,
                if let Some(skin) = surface
                    && on
                {
                    skin.active_ink()
                } else if on {
                    p.accent
                } else {
                    p.secondary()
                },
            );
            let (rect, r) =
                ui.allocate_exact_size(vec2(title.size().x + 2. * pad, 38.), Sense::click());
            let r = r.on_hover_cursor(egui::CursorIcon::PointingHand);
            r.widget_info(|| {
                egui::WidgetInfo::selected(
                    egui::WidgetType::SelectableLabel,
                    r.enabled(),
                    on,
                    *name,
                )
            });
            if let Some(s) = surface {
                let radius = s.control_radius();
                if on || r.hovered() || r.has_focus() {
                    ui.painter().rect_filled(
                        rect.shrink(2.),
                        radius,
                        if on { s.active_fill() } else { p.faint },
                    );
                }
                if on {
                    let bar = Rect::from_center_size(
                        rect.center_bottom() - vec2(0., 4.),
                        vec2((title.size().x * 0.6).clamp(18., 48.), 2.),
                    );
                    ui.painter().rect_filled(bar, radius.min(1.), s.indicator());
                }
                if r.has_focus() {
                    ui.painter().rect_stroke(
                        rect.shrink(1.),
                        radius,
                        Stroke::new(1.2_f32, p.accent),
                        egui::StrokeKind::Inside,
                    );
                }
            } else if r.has_focus() {
                ui.painter().rect_stroke(
                    rect.shrink(1.5),
                    7.,
                    Stroke::new(1.1_f32, p.accent),
                    egui::StrokeKind::Inside,
                );
            } else if r.hovered() && !on {
                ui.painter().rect_filled(rect.shrink(2.), 6., p.faint);
            }
            let title_width = title.size().x;
            ui.painter().galley(
                rect.center() - title.size() * 0.5 - vec2(0., 1.),
                title,
                p.text,
            );
            if on && surface.is_none() {
                let underline = Rect::from_center_size(
                    rect.center_bottom() - vec2(0., 1.6),
                    vec2(title_width, 2.4),
                );
                ui.painter().rect_filled(underline, 1.2, p.accent);
            }
            if r.clicked() {
                *chosen = i;
            }
        }
    });
    if let Some(idx) = base
        && let Some(skin) = surface
    {
        ui.painter().set(idx, skin.quiet(row.response.rect));
    } else {
        ui.painter().hline(
            start..=end,
            row.response.rect.bottom() + 0.5,
            Stroke::new(1_f32, p.border),
        );
    }
    ui.add_space(13.);
    previous != *chosen
}
pub(super) fn login_prompt(ui: &mut Ui, title: &str) -> bool {
    let p = palette(ui);
    let text = RichText::new(title).font(heading(13.)).color(p.text);
    let width = ui.available_width();
    content_frame(ui)
        .inner_margin(Margin::symmetric(17, 16))
        .show(ui, |ui| {
            ui.set_min_width(ui.available_width().max(1.));
            if width < 415. {
                return ui
                    .vertical_centered(|ui| {
                        ui.label(text);
                        primary(ui, "登录").clicked()
                    })
                    .inner;
            }
            ui.horizontal(|ui| {
                let (mark, _) = ui.allocate_exact_size(Vec2::splat(32.), Sense::hover());
                ui.painter().circle_filled(mark.center(), 16., p.faint);
                draw_icon(ui, mark.center(), 18., Icon::Person, p.secondary());
                let room = (ui.available_width() - 82.).max(1.);
                ui.allocate_ui_with_layout(
                    vec2(room, 32.),
                    Layout::left_to_right(Align::Center),
                    |ui| {
                        ui.set_width(room);
                        ui.add(Label::new(text).wrap());
                    },
                );
                right(ui, |ui| primary(ui, "登录").clicked())
            })
            .inner
        })
        .inner
}
pub(super) fn toggle(ui: &mut Ui, v: &mut bool, label: &str) -> bool {
    let p = palette(ui);
    let text = ui
        .painter()
        .layout_no_wrap(label.to_owned(), FontId::proportional(13.5), p.text);
    let width = if label.is_empty() {
        36.
    } else {
        44. + text.size().x
    };
    let (rect, mut resp) = ui.allocate_exact_size(vec2(width, 29.), Sense::click());
    resp = resp.on_hover_cursor(egui::CursorIcon::PointingHand);
    if resp.clicked() {
        *v = !*v;
        resp.mark_changed();
    }
    resp.widget_info(|| {
        egui::WidgetInfo::selected(egui::WidgetType::Checkbox, resp.enabled(), *v, label)
    });
    let anim = ui.ctx().animate_bool_with_time(resp.id, *v, 0.13);
    let center = rect.left_center() + vec2(18., 0.);
    let track = Rect::from_center_size(center, vec2(36., 20.));
    let base = if ui.visuals().dark_mode {
        rgb(0x545c6d)
    } else {
        rgb(0xc2cad6)
    };
    ui.painter()
        .rect_filled(track, 10., base.lerp_to_gamma(p.primary, anim));
    if resp.has_focus() {
        ui.painter().rect_stroke(
            track.expand(2.),
            12.,
            Stroke::new(1.15_f32, p.accent),
            egui::StrokeKind::Inside,
        );
    }
    ui.painter().circle_filled(
        center + vec2(16. * anim - 8., 0.),
        7.4,
        if *v { p.contrast() } else { Color32::WHITE },
    );
    if !label.is_empty() {
        ui.painter().galley(
            rect.left_center() + vec2(44., -text.size().y / 2.),
            text,
            p.text,
        );
    }
    resp.changed()
}
pub(super) fn select(
    ui: &mut Ui,
    key: impl std::hash::Hash,
    selected: &mut String,
    items: &[(String, String)],
    placeholder: &str,
) -> bool {
    select_width(
        ui,
        key,
        selected,
        items,
        placeholder,
        ui.available_width().clamp(112., 320.),
    )
}
// 下拉框共用一枚细线箭头，展开后反向，点击热区仍由原生控件负责。
pub(super) fn combo_indicator(ui: &Ui, rect: Rect, _: &egui::style::WidgetVisuals, open: bool) {
    let direction = if open { -1. } else { 1. };
    let c = rect.center();
    let p = palette(ui);
    let ink = if open { p.accent } else { p.muted };
    let end = vec2(4., -1.8 * direction);
    let right = c + end;
    let left = c + vec2(-end.x, end.y);
    for point in [left, right] {
        ui.painter().circle_filled(point, 0.72, ink);
    }
    ui.painter().add(egui::Shape::line(
        vec![left, c + vec2(0., 2. * direction), right],
        Stroke::new(1.45_f32, ink),
    ));
}

pub(super) fn select_width(
    ui: &mut Ui,
    key: impl std::hash::Hash,
    selected: &mut String,
    items: &[(String, String)],
    placeholder: &str,
    w: f32,
) -> bool {
    let before = selected.clone();
    let value = items
        .iter()
        .find(|i| i.0 == *selected)
        .map(|i| i.1.as_str())
        .unwrap_or(if selected.is_empty() {
            placeholder
        } else {
            selected.as_str()
        });
    ComboBox::from_id_salt(key)
        .width(w)
        .truncate()
        .selected_text(value.to_owned())
        .icon(combo_indicator)
        .show_ui(ui, |ui| {
            ui.set_min_width((w - 18.).max(0.));
            for (v, t) in items {
                ui.selectable_value(selected, v.clone(), t);
            }
        });
    *selected != before
}
pub(super) fn input(ui: &mut Ui, v: &mut String, placeholder: &str) -> Response {
    ui.add(
        TextEdit::singleline(v)
            .hint_text(placeholder)
            .min_size(vec2(0., 30.))
            .margin(Margin::symmetric(10, 7))
            .desired_width(ui.available_width().min(470.)),
    )
}
pub(super) fn secret(ui: &mut Ui, v: &mut String, placeholder: &str) -> Response {
    groups::protect_editor(
        ui.add(
            TextEdit::singleline(v)
                .password(true)
                .hint_text(placeholder)
                .margin(Margin::symmetric(10, 7))
                .desired_width(ui.available_width().min(470.)),
        ),
    )
}
pub(super) fn filter(ui: &mut Ui, v: &mut String, placeholder: &str) -> Response {
    ui.add(
        TextEdit::singleline(v)
            .hint_text(placeholder)
            .margin(Margin::symmetric(9, 6))
            .desired_width(ui.available_width().min(250.)),
    )
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Icon {
    Stack,
    Wand,
    Key,
    Chart,
    Pulse,
    Plug,
    Speed,
    Settings,
    Update,
    Sun,
    Moon,
    Search,
    Check,
    Refresh,
    Person,
    Eye,
    EyeOff,
    Shield,
    Link,
    Routes,
    Tag,
    Feedback,
    Book,
    Users,
    Timer,
    Folder,
    Terminal,
    Star,
    Orbit,
    Nodes,
    Boxes,
    Claude,
}
pub(super) fn icon_button(ui: &mut Ui, icon: Icon, title: &str) -> Response {
    icon_button_inner(ui, icon, title, true)
}
pub(super) fn grouped_icon(ui: &mut Ui, icon: Icon, title: &str) -> Response {
    icon_button_inner(ui, icon, title, false)
}
fn icon_button_inner(ui: &mut Ui, icon: Icon, title: &str, standalone: bool) -> Response {
    let p = palette(ui);
    let (r, resp) = ui.allocate_exact_size(vec2(34., 34.), Sense::click());
    let resp = resp
        .on_hover_text(title)
        .on_hover_cursor(egui::CursorIcon::PointingHand);
    if standalone
        && matches!(icon, Icon::Refresh | Icon::Eye | Icon::EyeOff)
        && let Some(skin) = glass::skin(ui.ctx())
    {
        ui.painter().add(skin.quiet(r.shrink(1.)));
    }
    let mode = glass::skin(ui.ctx()).filter(|_| matches!(icon, Icon::Sun | Icon::Moon));
    if resp.hovered() || resp.has_focus() {
        if let Some(s) = mode {
            ui.painter()
                .rect_filled(r.shrink2(vec2(2., 3.)), s.control_radius(), p.soft);
        } else {
            ui.painter().rect_filled(r, 7., p.faint);
        }
    }
    draw_icon(
        ui,
        r.center(),
        17.,
        icon,
        if resp.hovered() {
            p.accent
        } else {
            mode.map_or(p.muted, |s| s.tool_ink())
        },
    );
    resp
}
pub(super) fn draw_icon(ui: &Ui, center: Pos2, size: f32, icon: Icon, color: Color32) {
    paint_icon(ui.painter(), center, size, icon, color);
}

pub(super) fn paint_icon(
    painter: &egui::Painter,
    center: Pos2,
    size: f32,
    icon: Icon,
    color: Color32,
) {
    let scale = size / 24.;
    let pos = |x: f32, y: f32| center + vec2(x - 12., y - 12.) * scale;
    let stroke = Stroke::new((1.65 * scale).max(1.1), color);
    let path = |mut points: Vec<Pos2>| {
        if let (Some(&first), Some(&last)) = (points.first(), points.last()) {
            if first == last {
                points.pop();
                painter.add(egui::Shape::closed_line(points, stroke));
                return;
            }
            for end in [first, last] {
                painter.circle_filled(end, stroke.width * 0.5, color);
            }
        }
        painter.add(egui::Shape::line(points, stroke));
    };
    let line = |points: &[(i8, i8)]| {
        path(
            points
                .iter()
                .map(|&(x, y)| pos(x.into(), y.into()))
                .collect(),
        );
    };
    let arc = |origin: Pos2, radius: f32, start: f32, end: f32| {
        (0..=24)
            .map(|i| {
                let a = start + (end - start) * i as f32 / 24.;
                origin + Vec2::angled(a.to_radians()) * (scale * radius)
            })
            .collect::<Vec<_>>()
    };
    let ring = |x, y, r: f32| {
        painter.circle_stroke(pos(x, y), r * scale, stroke);
    };
    let dot = |x, y| {
        painter.circle_filled(pos(x, y), 1.45 * scale, color);
    };
    match icon {
        Icon::Stack => {
            line(&[(2, 7), (12, 2), (22, 7), (12, 12), (2, 7)]);
            line(&[(2, 12), (12, 17), (22, 12)]);
            line(&[(2, 17), (12, 22), (22, 17)]);
        }
        Icon::Wand => {
            painter.rect_stroke(
                Rect::from_min_max(pos(3., 6.5), pos(21., 20.)),
                4.4 * scale,
                stroke,
                egui::StrokeKind::Middle,
            );
            line(&[(12, 6), (12, 3)]);
            dot(12., 2.5);
            line(&[(3, 12), (1, 12)]);
            line(&[(21, 12), (23, 12)]);
            line(&[(9, 12), (9, 15)]);
            line(&[(15, 12), (15, 15)]);
        }
        Icon::Tag => {
            line(&[(3, 3), (12, 3), (22, 13), (13, 22), (3, 12), (3, 3)]);
            dot(8., 8.)
        }
        Icon::Feedback => {
            line(&[
                (6, 18),
                (4, 18),
                (2, 16),
                (2, 6),
                (4, 4),
                (20, 4),
                (22, 6),
                (22, 16),
                (20, 18),
                (12, 18),
                (6, 22),
                (6, 18),
            ]);
            for x in [7., 12., 17.] {
                dot(x, 11.);
            }
        }
        Icon::Book => line(&[
            (12, 6),
            (10, 4),
            (2, 4),
            (2, 19),
            (10, 19),
            (12, 21),
            (14, 19),
            (22, 19),
            (22, 4),
            (14, 4),
            (12, 6),
            (12, 21),
        ]),
        Icon::Routes => {
            ring(18., 5., 3.);
            ring(6., 19., 3.);
            line(&[
                (15, 5),
                (6, 5),
                (3, 7),
                (3, 10),
                (6, 12),
                (18, 12),
                (21, 14),
                (21, 17),
                (18, 19),
                (9, 19),
            ])
        }
        Icon::Users => {
            ring(9., 8., 4.);
            line(&[(2, 21), (3, 17), (6, 15), (12, 15), (15, 17), (16, 21)]);
            line(&[(16, 4), (19, 6), (19, 10), (16, 12)]);
            line(&[(18, 15), (21, 17), (22, 21)])
        }
        Icon::Timer => {
            ring(12., 12., 9.);
            line(&[(12, 6), (12, 12), (16, 15)])
        }
        Icon::Folder => {
            line(&[
                (2, 10),
                (2, 4),
                (10, 4),
                (13, 7),
                (22, 7),
                (22, 21),
                (2, 21),
                (2, 18),
            ]);
            line(&[(1, 14), (13, 14)]);
            line(&[(9, 10), (13, 14), (9, 18)])
        }
        Icon::Terminal => {
            painter.rect_stroke(
                Rect::from_min_max(pos(3., 3.), pos(21., 21.)),
                1.6,
                stroke,
                egui::StrokeKind::Middle,
            );
            line(&[(6, 7), (9, 10), (6, 13)]);
            line(&[(11, 14), (16, 14)])
        }
        Icon::Star => {
            line(&[
                (10, 2),
                (13, 10),
                (21, 12),
                (13, 14),
                (10, 22),
                (8, 14),
                (1, 12),
                (8, 10),
                (10, 2),
            ]);
            line(&[(20, 2), (20, 8)]);
            line(&[(17, 5), (23, 5)]);
            ring(3., 20., 1.7)
        }
        Icon::Orbit => {
            ring(12., 12., 3.6);
            ring(19., 4., 2.);
            ring(5., 20., 2.);
            line(&[(2, 15), (2, 10), (5, 5), (10, 2), (14, 2)]);
            line(&[(22, 9), (22, 14), (19, 19), (14, 22), (10, 22)])
        }
        Icon::Nodes => {
            for (x, y) in [(3., 12.), (12., 4.), (12., 20.), (21., 12.)] {
                ring(x, y, 2.45)
            }
            line(&[(5, 10), (10, 6)]);
            line(&[(6, 12), (18, 12)]);
            line(&[(14, 18), (19, 14)])
        }
        Icon::Boxes => {
            for (x, y) in [(12, 7), (6, 16), (18, 16)] {
                line(&[
                    (x - 5, y - 2),
                    (x, y - 5),
                    (x + 5, y - 2),
                    (x + 5, y + 3),
                    (x, y + 6),
                    (x - 5, y + 3),
                    (x - 5, y - 2),
                    (x, y + 1),
                    (x + 5, y - 2),
                ]);
                line(&[(x, y + 1), (x, y + 6)])
            }
        }
        Icon::Claude => {
            line(&[(12, 5), (12, 19)]);
            line(&[(6, 8), (18, 16)]);
            line(&[(6, 16), (18, 8)])
        }
        Icon::Key => {
            ring(16., 8., 5.5);
            line(&[(12, 12), (3, 21), (3, 17), (7, 17), (7, 13), (11, 13)]);
            dot(17., 7.)
        }
        Icon::Chart => {
            line(&[(3, 3), (3, 21), (22, 21)]);
            for (x, h) in [(8, 12), (13, 5), (18, 9)] {
                line(&[(x, 17), (x, h)])
            }
        }
        Icon::Pulse => line(&[(1, 12), (6, 12), (10, 3), (15, 21), (18, 12), (23, 12)]),
        Icon::Plug => {
            line(&[(4, 2), (4, 6), (8, 6), (8, 2)]);
            line(&[(2, 6), (10, 6), (10, 9), (8, 11), (4, 11), (2, 9), (2, 6)]);
            line(&[
                (6, 11),
                (6, 18),
                (7, 20),
                (10, 21),
                (12, 20),
                (13, 18),
                (13, 7),
                (14, 4),
                (16, 3),
                (18, 4),
                (19, 6),
                (19, 13),
            ]);
            line(&[
                (16, 18),
                (16, 15),
                (17, 13),
                (21, 13),
                (22, 15),
                (22, 18),
                (16, 18),
            ]);
            line(&[(17, 18), (17, 22)]);
            line(&[(21, 18), (21, 22)])
        }
        Icon::Speed => {
            let mut rim = arc(pos(12., 14.), 9.6, 149., 391.);
            rim.push(rim[0]);
            path(rim);
            line(&[(12, 14), (17, 9)]);
            dot(12., 14.)
        }
        Icon::Settings => {
            for (y, x) in [(6, 9), (12, 16), (18, 7)] {
                line(&[(2, y), (x - 3, y)]);
                ring(x as f32, y as f32, 2.6);
                line(&[(x + 3, y), (22, y)])
            }
        }
        Icon::Update => {
            line(&[(12, 3), (12, 16)]);
            line(&[(6, 10), (12, 16), (18, 10)]);
            line(&[(3, 15), (3, 21), (21, 21), (21, 15)])
        }
        Icon::Sun => {
            ring(12., 12., 4.);
            for n in 0..8 {
                let u = Vec2::angled(n as f32 * std::f32::consts::FRAC_PI_4);
                painter.line_segment([center + u * size * 0.32, center + u * size * 0.45], stroke);
            }
        }
        Icon::Moon => {
            let mut outer = arc(center, 9.5, 9., 261.);
            let inner = arc(pos(19.9, 4.1), 9.5, 171., 81.);
            outer.extend_from_slice(&inner[1..inner.len() - 1]);
            painter.add(egui::Shape::closed_line(outer, stroke));
        }
        Icon::Search => {
            ring(10., 10., 7.);
            line(&[(15, 15), (21, 21)])
        }
        Icon::Check => line(&[(3, 12), (9, 18), (21, 5)]),
        Icon::Refresh => {
            path(arc(center, 8.7, 31., 343.));
            line(&[(21, 3), (21, 10), (14, 10)])
        }
        Icon::Person => {
            ring(12., 7., 4.);
            path(arc(pos(12., 21.5), 8., 184., 356.))
        }
        Icon::Eye | Icon::EyeOff => {
            line(&[
                (2, 12),
                (5, 8),
                (9, 6),
                (15, 6),
                (19, 8),
                (22, 12),
                (19, 16),
                (15, 18),
                (9, 18),
                (5, 16),
                (2, 12),
            ]);
            ring(12., 12., 3.);
            if icon == Icon::EyeOff {
                line(&[(3, 3), (21, 21)])
            }
        }
        Icon::Shield => {
            line(&[
                (12, 2),
                (21, 6),
                (20, 15),
                (17, 19),
                (12, 22),
                (7, 19),
                (4, 15),
                (3, 6),
                (12, 2),
            ]);
            line(&[(8, 11), (11, 14), (16, 9)])
        }
        Icon::Link => {
            line(&[(13, 6), (21, 6), (21, 14)]);
            line(&[(10, 17), (21, 6)]);
            line(&[(9, 5), (4, 5), (4, 21), (19, 21), (19, 17)])
        }
    }
}
