//! 供应商页的平面材质与轻操作。只给整组内容铺底，焦点描边不参与尺寸计算。
use super::*;

pub(super) fn compact(ui: &Ui) -> bool {
    ui.ctx().content_rect().height() < 680.
}

// 总览与摘要只取样一次；其余卡片仍交给全局磨砂材质处理。
pub(super) fn selector<R>(ui: &mut Ui, contents: impl FnOnce(&mut Ui) -> R) -> R {
    let frame = sheet(ui, Margin::symmetric(6, if compact(ui) { 4 } else { 6 }));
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
    Link,
    Soft,
    Remove,
}

pub(super) fn action(ui: &mut Ui, icon: Option<Icon>, label: &str, tone: Tone) -> Response {
    let p = palette(ui);
    let font = if matches!(tone, Tone::Link | Tone::Soft) {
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

pub(super) fn toolbar(ui: &mut Ui, icon: Icon, label: &str) -> bool {
    action(ui, Some(icon), label, Tone::Plain).clicked()
}

pub(super) fn centered_line(ui: &Ui, at: Pos2, line: Arc<egui::Galley>, color: Color32) {
    ui.painter()
        .galley(at - vec2(0., line.size().y * 0.5), line, color);
}
