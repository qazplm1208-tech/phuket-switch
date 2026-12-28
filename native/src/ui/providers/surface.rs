//! 供应商页的平面材质与轻操作。只给整组内容铺底，焦点描边不参与尺寸计算。
use super::*;

pub(super) fn compact(ui: &Ui) -> bool {
    ui.ctx().content_rect().height() < 680.
}

// 总览与上下文只按真实外沿取样一次。紧凑行不足全局卡片识别高度时
// 也用同一层磨砂，底色不会突然变成不透明的黑条。
pub(super) fn group<R>(ui: &mut Ui, margin: Margin, contents: impl FnOnce(&mut Ui) -> R) -> R {
    let frame = sheet(ui, margin);
    if let Some(skin) = glass::skin(ui.ctx()) {
        let background = ui.painter().add(egui::Shape::Noop);
        let result = frame
            .fill(Color32::TRANSPARENT)
            .stroke(Stroke::new(1_f32, Color32::TRANSPARENT))
            .show(ui, contents);
        ui.painter()
            .set(background, skin.card(result.response.rect));
        result.inner
    } else {
        frame.show(ui, contents).inner
    }
}

// 同组轻操作共用一块轻薄衬底。经典模式不创建底板，也不占用额外空间。
pub(super) fn tools(ui: &mut Ui, content: impl FnOnce(&mut Ui) -> Rect) {
    let backing = glass::skin(ui.ctx()).map(|s| (s, ui.painter().add(egui::Shape::Noop)));
    let rect = content(ui);
    if let Some((skin, index)) = backing {
        let bounds = Rect::from_center_size(
            rect.center(),
            vec2(rect.width() + 6., rect.height().max(32.)),
        );
        ui.painter().set(index, skin.quiet(bounds));
    }
}

pub(super) fn sheet(ui: &Ui, margin: Margin) -> Frame {
    content_frame(ui)
        .shadow(egui::Shadow::NONE)
        .inner_margin(margin)
}

pub(super) fn accent(ui: &Ui) -> Color32 {
    glass::skin(ui.ctx()).map_or_else(|| palette(ui).accent, |s| s.active_ink())
}

pub(super) fn wash(ui: &Ui) -> Color32 {
    let p = palette(ui);
    glass::skin(ui.ctx()).map_or_else(
        || {
            p.panel
                .lerp_to_gamma(p.accent, if ui.visuals().dark_mode { 0.19 } else { 0.095 })
        },
        |s| s.active_fill(),
    )
}

pub(super) fn rule(ui: &Ui) -> Stroke {
    Stroke::new(1_f32, palette(ui).border.gamma_multiply(0.72))
}

#[derive(Clone, Copy, PartialEq)]
pub(super) enum Tone {
    Plain,
    Neutral,
    Soft,
    Remove,
}

pub(super) fn action(ui: &mut Ui, icon: Option<Icon>, label: &str, tone: Tone) -> Response {
    let p = palette(ui);
    let font = if tone == Tone::Soft {
        heading(12.5)
    } else {
        FontId::proportional(12.5)
    };
    let galley = ui
        .painter()
        .layout_no_wrap(label.into(), font, Color32::PLACEHOLDER);
    let extra = if icon.is_some() { 20. } else { 0. };
    let pad = if tone == Tone::Soft { 10. } else { 6. };
    let (b, r) = ui.allocate_exact_size(
        vec2((galley.size().x + extra + pad * 2.).max(24.), 28.),
        Sense::click(),
    );
    r.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, r.enabled(), label));
    let hover = r.hovered() || r.has_focus();
    let c = match tone {
        Tone::Remove if hover => p.bad,
        Tone::Remove => p.muted,
        Tone::Neutral if !hover => p.text,
        Tone::Plain if icon.is_some() && glass::skin(ui.ctx()).is_some() && !hover => p.text,
        Tone::Plain if !hover => p.secondary(),
        _ => accent(ui),
    };
    let radius = glass::skin(ui.ctx()).map_or(7., |s| s.control_radius());
    if hover || tone == Tone::Soft {
        let fill = if tone == Tone::Remove {
            p.bad.gamma_multiply(0.09)
        } else if tone == Tone::Soft || r.is_pointer_button_down_on() {
            wash(ui)
        } else {
            p.faint
        };
        ui.painter().rect_filled(b, radius, fill);
    }
    if r.has_focus() {
        ui.painter().rect_stroke(
            b,
            radius,
            Stroke::new(1_f32, p.accent),
            egui::StrokeKind::Inside,
        );
    }
    let x = b.center().x - (galley.size().x + extra) * 0.5;
    if let Some(icon) = icon {
        draw_icon(ui, pos2(x + 7., b.center().y), 14.5, icon, c);
    }
    ui.painter().galley(
        pos2(x + extra, b.center().y - galley.size().y * 0.5),
        galley,
        c,
    );
    r.on_hover_cursor(egui::CursorIcon::PointingHand)
}

// 文字和箭头共享命中区；提供真实展开状态，不依赖当前中文字库的数学符号。
pub(super) fn disclosure(ui: &mut Ui, label: &str, open: bool) -> Response {
    let p = palette(ui);
    let ink = if open { accent(ui) } else { p.secondary() };
    let text = ui
        .painter()
        .layout_no_wrap(label.to_owned(), FontId::proportional(12.5), ink);
    let w = if label.is_empty() {
        25.
    } else {
        text.size().x + 32.
    };
    let (rect, r) = ui.allocate_exact_size(vec2(w, 28.), Sense::click());
    r.widget_info(|| {
        egui::WidgetInfo::selected(
            egui::WidgetType::CollapsingHeader,
            r.enabled(),
            open,
            if label.is_empty() {
                "切换选项与默认模型"
            } else {
                label
            },
        )
    });
    let radius = glass::skin(ui.ctx()).map_or(7., |s| s.control_radius());
    if r.hovered() || r.has_focus() {
        ui.painter().rect_filled(rect, radius, p.faint);
    }
    if r.has_focus() {
        ui.painter().rect_stroke(
            rect,
            radius,
            Stroke::new(1_f32, p.accent),
            egui::StrokeKind::Inside,
        );
    }
    if !label.is_empty() {
        centered_line(ui, rect.left_center() + vec2(6., 0.), text, ink);
    }
    let center = rect.right_center() - vec2(12., 0.);
    let delta = if open { -2. } else { 2. };
    let points = [
        center + vec2(-4., -delta),
        center + vec2(0., delta),
        center + vec2(4., -delta),
    ];
    let color = if r.hovered() { accent(ui) } else { ink };
    ui.painter().add(egui::Shape::line(
        points.to_vec(),
        Stroke::new(1.45_f32, color),
    ));
    for pt in points {
        ui.painter().circle_filled(pt, 0.72, color);
    }
    r.on_hover_cursor(egui::CursorIcon::PointingHand)
}

pub(super) fn centered_line(ui: &Ui, at: Pos2, line: Arc<egui::Galley>, color: Color32) {
    ui.painter()
        .galley(at - vec2(0., line.size().y * 0.5), line, color);
}
