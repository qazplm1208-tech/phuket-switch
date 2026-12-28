use super::*;
impl Page {
    pub(super) fn info(self) -> (&'static str, Icon) {
        let row = PAGES[self as usize];
        (row.1, row.3)
    }
    pub(super) fn section(self) -> &'static str {
        [
            "Providers",
            "AI Assistant",
            "Credentials",
            "Usage",
            "Channels",
            "Local proxy",
            "Speed lab",
            "Preferences",
        ][self as usize]
    }
}

// 快捷入口和教程共用同一个目标描述。扩展页内部编号与显示顺序不同，不能当成外层标签。
#[derive(Clone, Copy)]
struct Destination {
    page: Page,
    tab: usize,
    extension: Option<usize>,
    focus: Option<network::Focus>,
}
impl Destination {
    const fn tab(page: Page, tab: usize) -> Self {
        Self {
            page,
            tab,
            extension: None,
            focus: None,
        }
    }
    const fn extension(tab: usize) -> Self {
        Self {
            page: Page::Settings,
            tab: 1,
            extension: Some(tab),
            focus: None,
        }
    }
    fn open(self, app: &mut Studio) {
        if let Some(index) = self.extension {
            app.extensions.tab = index;
        }
        if self.page == Page::Proxy && self.tab == 5 {
            app.proxy.all_logs();
        }
        app.go_tab(self.page, self.tab);
        if let Some(focus) = self.focus {
            app.network.reveal(focus);
        }
    }
}

const BACKUP_PAGE: Destination = Destination::extension(5);
const SHORTCUTS: &[(&str, &str, Destination)] = &[
    (
        "配置备份",
        "恢复 还原 回滚 快照 backup restore",
        BACKUP_PAGE,
    ),
    (
        "跨协议路由",
        "路由 映射 routes",
        Destination::tab(Page::Proxy, 2),
    ),
    (
        "供应商连接模式",
        "直连 路由 聚合 代理接管 供应商",
        Destination::tab(Page::Providers, 0),
    ),
    (
        "请求日志",
        "错误 报错 日志 log 断流",
        Destination::tab(Page::Proxy, 5),
    ),
    (
        "极速模式",
        "fast ultrafast 速度 加速",
        Destination::tab(Page::Proxy, 1),
    ),
    (
        "网络优化",
        "路径 代理 dns 网络检测 服务出口 测网",
        Destination {
            focus: Some(network::Focus::Overview),
            ..Destination::tab(Page::Settings, 0)
        },
    ),
    (
        "网络直连（绕过代理）",
        "网卡 物理网卡 网络直连 绕过代理",
        Destination {
            focus: Some(network::Focus::Bypass),
            ..Destination::tab(Page::Settings, 0)
        },
    ),
    (
        "Codex 官方账号与额度",
        "订阅 换号 官方 余量 对话 历史 接续 同步",
        Destination::tab(Page::Usage, 1),
    ),
    (
        "本地代理用量",
        "缓存 统计 词元 tokens",
        Destination::tab(Page::Usage, 2),
    ),
    ("我的密钥", "api key", Destination::tab(Page::Groups, 1)),
    (
        "账户与用量",
        "登录 账号 余额",
        Destination::tab(Page::Groups, 2),
    ),
    ("余额充值", "订单 兑换", Destination::tab(Page::Groups, 3)),
    ("MCP 服务器", "mcp", Destination::extension(0)),
    (
        "系统提示词",
        "提示词 预设 prompt",
        Destination::extension(1),
    ),
    ("生图适配", "图片 绘图 image", Destination::extension(4)),
    (
        "AI 直连下载",
        "下载器 下载 download",
        Destination::extension(3),
    ),
    ("Skills", "技能 插件", Destination::extension(2)),
    ("CC-Switch 导入", "ccs 迁移", Destination::extension(6)),
    (
        "偏好设置",
        "外观 主题 玻璃 壁纸",
        Destination::tab(Page::Settings, 0),
    ),
    (
        "版本与更新",
        "关于 升级 更新",
        Destination::tab(Page::Settings, 2),
    ),
    ("连接检测", "诊断", Destination::tab(Page::Lab, 0)),
    (
        "Fast 速度对比",
        "测试 速度 对比",
        Destination::tab(Page::Lab, 1),
    ),
    ("协议对话测试", "对话 聊天", Destination::tab(Page::Lab, 2)),
];

fn nav(ui: &mut Ui, icon: Icon, text: &str, selected: bool, detail: &str) -> bool {
    nav_item(ui, icon, text, selected, false, detail)
}

fn nav_item(
    ui: &mut Ui,
    icon: Icon,
    text: &str,
    selected: bool,
    pressed: bool,
    detail: &str,
) -> bool {
    let p = palette(ui);
    let (rect, r) = ui.allocate_exact_size(vec2(ui.available_width(), 35.), Sense::click());
    let r = r.on_hover_cursor(egui::CursorIcon::PointingHand);
    let painter = ui.painter();
    r.widget_info(|| {
        egui::WidgetInfo::selected(egui::WidgetType::SelectableLabel, true, selected, text)
    });
    let material = glass::skin(ui.ctx());
    if let Some(skin) = material {
        let radius = skin.control_radius();
        if selected || pressed || r.hovered() || r.has_focus() {
            painter.rect_filled(
                rect,
                radius,
                if selected {
                    skin.active_fill()
                } else if pressed {
                    p.text.gamma_multiply(0.07)
                } else {
                    p.border
                },
            );
        }
        if selected {
            let mark = Rect::from_center_size(rect.left_center() + vec2(4., 0.), vec2(2.6, 16.));
            painter.rect_filled(mark, radius.min(1.3), skin.indicator());
        }
        if r.has_focus() {
            painter.rect_stroke(
                rect,
                radius,
                Stroke::new(1.4_f32, p.accent),
                egui::StrokeKind::Inside,
            );
        }
    } else {
        // 与正文同一强调色，只给当前页铺一层色，不再绘制凸起的白键。
        let fade =
            ui.ctx()
                .animate_bool_with_time(r.id.with("侧栏指向"), r.hovered() || pressed, 0.13);
        let wash = if selected {
            p.accent
                .gamma_multiply(if ui.visuals().dark_mode { 0.15 } else { 0.082 })
        } else {
            p.text.gamma_multiply(fade * 0.055)
        };
        if wash.a() > 0 {
            painter.rect_filled(rect, 9., wash);
        }
        if r.has_focus() {
            painter.rect_stroke(
                rect,
                9.,
                Stroke::new(1.25_f32, p.accent),
                egui::StrokeKind::Inside,
            );
        }
    }
    let c = if let Some(skin) = material
        && selected
    {
        skin.active_ink()
    } else if selected || r.hovered() || pressed {
        p.text
    } else if let Some(skin) = material {
        skin.nav_ink()
    } else {
        p.secondary()
    };
    let icon_color = if selected {
        material.map_or(p.accent, |s| s.indicator())
    } else if material.is_none() && !r.hovered() {
        p.muted
    } else {
        c
    };
    draw_icon(
        ui,
        rect.left_center() + vec2(19., 0.),
        17.4,
        icon,
        icon_color,
    );
    painter.text(
        rect.left_center() + vec2(37., 0.),
        Align2::LEFT_CENTER,
        text,
        if selected {
            heading(13.4)
        } else {
            FontId::proportional(13.4)
        },
        c,
    );
    if !detail.is_empty() {
        painter.text(
            rect.right_center() - vec2(11., 0.),
            Align2::RIGHT_CENTER,
            detail,
            heading(11.),
            p.text,
        );
    }
    r.clicked()
}

pub(super) fn logo(ui: &mut Ui, center: Pos2, size: f32) {
    let panel = Rect::from_center_size(center, vec2(size, size));
    let p = palette(ui);
    let painter = ui.painter();
    painter.rect_filled(panel, size * 0.263, Color32::from_rgb(37, 94, 218));
    bolt_mark(painter, panel, Color32::WHITE);
    if ui.visuals().dark_mode {
        painter.rect_stroke(
            panel,
            size * 0.263,
            Stroke::new(0.8_f32, p.text.gamma_multiply(0.2)),
            egui::StrokeKind::Inside,
        );
    }
}
fn bolt_mark(painter: &egui::Painter, panel: Rect, bolt: Color32) {
    let size = panel.width();
    let v = |x: f32, y: f32| panel.min + vec2(x, y) * size;
    let points = [
        v(0.5625, 0.167),
        v(0.7, 0.167),
        v(0.544, 0.431),
        v(0.763, 0.431),
        v(0.391, 0.833),
        v(0.468, 0.57),
        v(0.235, 0.57),
    ];
    // 两个凸多边形共边，在任意缩放比例下都不依赖小图缩放。
    painter.add(egui::Shape::convex_polygon(
        vec![points[0], points[1], points[2], points[5], points[6]],
        bolt,
        Stroke::NONE,
    ));
    painter.add(egui::Shape::convex_polygon(
        vec![points[2], points[3], points[4], points[5]],
        bolt,
        Stroke::NONE,
    ));
    painter.line_segment([points[2], points[5]], Stroke::new(1_f32, bolt));
}

fn status_item(
    ui: &mut Ui,
    icon: Option<Icon>,
    dot: Option<Color32>,
    text: &str,
    strong: &str,
    tail: &str,
    flash: bool,
) -> Response {
    let p = palette(ui);
    let painter = ui.painter().clone();
    let skin = glass::skin(ui.ctx());
    let muted = skin.map_or_else(|| p.secondary(), |s| s.tool_ink());
    let title = painter.layout_no_wrap(text.to_owned(), FontId::proportional(12.), muted);
    let value = painter.layout_no_wrap(strong.to_owned(), heading(12.), p.text);
    let after = painter.layout_no_wrap(tail.to_owned(), FontId::proportional(12.), muted);
    let pad = if icon.is_some() {
        30.
    } else if dot.is_some() {
        22.
    } else {
        10.
    };
    let space = if !text.is_empty() && !strong.is_empty() {
        5.
    } else {
        0.
    };
    let before = pad + title.size().x;
    let width = before
        + space
        + value.size().x
        + if tail.is_empty() {
            10.
        } else {
            15. + after.size().x
        };
    let (rect, r) = ui.allocate_exact_size(vec2(width, 30.), Sense::click());
    r.widget_info(|| {
        egui::WidgetInfo::labeled(
            egui::WidgetType::Button,
            true,
            format!("{text} {strong} {tail}"),
        )
    });
    let bend = skin.map_or(8., |s| s.control_radius());
    if skin.is_none() && dot.is_none() {
        let at = rect.left_center() - vec2(ui.spacing().item_spacing.x * 0.5, 0.);
        painter.vline(
            at.x,
            at.y - 6.5..=at.y + 6.5,
            Stroke::new(0.85_f32, p.strong_border()),
        );
    }
    if r.hovered() || r.has_focus() {
        painter.rect_filled(
            rect,
            bend,
            if skin.is_some() {
                p.soft
            } else {
                p.text.gamma_multiply(0.052)
            },
        );
    }
    if r.has_focus() {
        painter.rect_stroke(
            rect,
            bend,
            Stroke::new(1.25_f32, p.accent),
            egui::StrokeKind::Inside,
        );
    }
    let left = rect.left_center();
    if flash {
        let tone = if ui.visuals().dark_mode {
            Color32::from_rgb(255, 179, 87)
        } else {
            Color32::from_rgb(225, 119, 31)
        };
        bolt_mark(
            &painter,
            Rect::from_center_size(left + vec2(17., 0.), vec2(20., 20.)),
            tone,
        );
    } else if let Some(icon) = icon {
        draw_icon(
            ui,
            left + vec2(17., 0.),
            15.,
            icon,
            if r.hovered() { p.accent } else { muted },
        )
    }
    if let Some(c) = dot {
        painter.circle_filled(left + vec2(14., 0.), 3.1, c);
    }
    painter.galley(left + vec2(pad, -title.size().y * 0.5), title, muted);
    if !tail.is_empty() {
        painter.galley(
            left + vec2(before + space + value.size().x + 5., -after.size().y / 2.),
            after,
            muted,
        );
    }
    if !strong.is_empty() {
        painter.galley(
            left + vec2(before + space, -value.size().y / 2.),
            value,
            p.text,
        );
    }
    r.on_hover_cursor(egui::CursorIcon::PointingHand)
}

const CUSTOM_FRAME: bool = cfg!(target_os = "windows");
fn maximize(ctx: &egui::Context) {
    let max = ctx.input(|i| i.viewport().maximized.unwrap_or(false));
    ctx.send_viewport_cmd(egui::ViewportCommand::Maximized(!max));
}
fn drag_area(ui: &Ui, rect: Rect, id: &str) {
    if !(CUSTOM_FRAME || cfg!(target_os = "macos")) || rect.width() <= 1. {
        return;
    }
    let r = ui.interact(rect, ui.id().with(id), Sense::click_and_drag());
    if r.double_clicked() {
        maximize(ui.ctx())
    } else if r.drag_started_by(egui::PointerButton::Primary) {
        ui.ctx().send_viewport_cmd(egui::ViewportCommand::StartDrag);
    }
}
fn window_controls(ui: &mut Ui) {
    if !CUSTOM_FRAME {
        return;
    }
    let p = palette(ui);
    let material = glass::skin(ui.ctx());
    let floating = material.is_some();
    let maximized = ui.input(|i| i.viewport().maximized.unwrap_or(false));
    ui.scope(|ui| {
        ui.spacing_mut().item_spacing.x = 0.;
        for (idx, title) in ["关闭", if maximized { "还原" } else { "最大化" }, "最小化"]
            .iter()
            .enumerate()
        {
            let (rect, r) = ui.allocate_exact_size(vec2(36., 47.), Sense::click());
            let center = rect.center();
            let painter = ui.painter();
            if r.hovered() || (floating && r.has_focus()) {
                painter.rect_filled(
                    if floating {
                        rect.shrink2(vec2(3., 9.))
                    } else {
                        rect
                    },
                    material.map_or(0., |s| s.control_radius()),
                    if idx == 0 && r.hovered() {
                        Color32::from_rgb(213, 22, 43)
                    } else if floating {
                        p.soft
                    } else {
                        p.border
                    },
                );
            }
            let ink = Stroke::new(
                1_f32,
                if r.hovered() && idx == 0 {
                    Color32::WHITE
                } else {
                    material.map_or_else(|| p.secondary(), |s| s.tool_ink())
                },
            );
            match idx {
                0 => {
                    for s in [-1., 1.] {
                        painter.line_segment(
                            [center + vec2(-4., s * 4.), center + vec2(4., -s * 4.)],
                            ink,
                        );
                    }
                }
                1 => {
                    if maximized {
                        painter.rect_stroke(
                            Rect::from_center_size(center + vec2(1., -1.), Vec2::splat(8.)),
                            1.,
                            ink,
                            egui::StrokeKind::Middle,
                        );
                    }
                    painter.rect(
                        Rect::from_center_size(
                            center + if maximized { vec2(-1., 1.) } else { Vec2::ZERO },
                            Vec2::splat(if maximized { 8. } else { 9. }),
                        ),
                        1.,
                        if floating && !maximized {
                            Color32::TRANSPARENT
                        } else if r.hovered() {
                            p.border
                        } else {
                            p.bg
                        },
                        ink,
                        egui::StrokeKind::Middle,
                    );
                }
                _ => {
                    painter.line_segment([center - vec2(4.5, 0.), center + vec2(4.5, 0.)], ink);
                }
            }
            if r.on_hover_text(*title).clicked() {
                use egui::ViewportCommand as Cmd;
                match idx {
                    0 => ui.ctx().send_viewport_cmd(Cmd::Close),
                    1 => maximize(ui.ctx()),
                    _ => ui.ctx().send_viewport_cmd(Cmd::Minimized(true)),
                }
            }
        }
        let x = ui.cursor().right();
        let separator = ui.max_rect().shrink2(vec2(0., 15.));
        ui.painter()
            .vline(x, separator.y_range(), Stroke::new(1_f32, p.border));
    });
}
// 无边框窗口交还系统处理尺寸拖动，使用系统原生吸附、跨屏和最大化行为。
pub(super) fn resize_border(ctx: &egui::Context) {
    if !CUSTOM_FRAME || ctx.input(|i| i.viewport().maximized.unwrap_or(false)) {
        return;
    }
    let Some(pos) = ctx.pointer_hover_pos() else {
        return;
    };
    let frame = ctx.viewport_rect();
    let x = if pos.x - frame.left() <= 4. {
        -1
    } else if frame.right() - pos.x <= 4. {
        1
    } else {
        0
    };
    let y = if pos.y - frame.top() <= 4. {
        -1
    } else if frame.bottom() - pos.y <= 4. {
        1
    } else {
        0
    };
    use egui::{CursorIcon as C, ResizeDirection as R};
    let (dir, icon) = match (x, y) {
        (-1, -1) => (R::NorthWest, C::ResizeNwSe),
        (1, 1) => (R::SouthEast, C::ResizeNwSe),
        (-1, 1) => (R::SouthWest, C::ResizeNeSw),
        (1, -1) => (R::NorthEast, C::ResizeNeSw),
        (-1, 0) => (R::West, C::ResizeHorizontal),
        (1, 0) => (R::East, C::ResizeHorizontal),
        (0, -1) => (R::North, C::ResizeVertical),
        (0, 1) => (R::South, C::ResizeVertical),
        _ => return,
    };
    ctx.set_cursor_icon(icon);
    if ctx.input(|i| i.pointer.button_pressed(egui::PointerButton::Primary)) {
        ctx.send_viewport_cmd(egui::ViewportCommand::BeginResize(dir));
    }
}

impl Studio {
    pub(super) fn sidebar(&mut self, ctx: &egui::Context) {
        let p = colors_for(ctx, self.dark);
        let material = glass::skin(ctx);
        let width = if ctx.content_rect().width() >= 1040. {
            204.
        } else {
            184.
        };
        egui::SidePanel::left("导航")
            .resizable(false)
            .exact_width(width)
            .show_separator_line(false)
            .frame(
                Frame::new()
                    .fill(if material.is_some() {
                        Color32::TRANSPARENT
                    } else {
                        p.rail
                    })
                    .inner_margin(Margin {
                        left: 12,
                        right: 11,
                        top: 0,
                        bottom: 0,
                    }),
            )
            .show(ctx, |ui| {
                if let Some(skin) = material {
                    let rail = ui.max_rect().expand2(vec2(5., -7.));
                    glass::plate(ui, rail, skin.outer_radius());
                } else {
                    let hairline = ctx.pixels_per_point().recip();
                    ui.painter().vline(
                        ui.max_rect().right() + 11. - hairline * 0.5,
                        ui.max_rect().y_range(),
                        Stroke::new(hairline, p.border),
                    );
                }
                ui.spacing_mut().item_spacing.y = 3.;
                if cfg!(target_os = "macos") {
                    ui.add_space(21.);
                }
                let low = ui.available_height() < 518.;
                let (brand, _) = ui.allocate_exact_size(
                    vec2(ui.available_width(), if low { 45. } else { 68. }),
                    Sense::hover(),
                );
                drag_area(ui, brand, "品牌拖动");
                logo(ui, brand.left_center() + vec2(21., 2.), 30.);
                ui.painter().text(
                    brand.left_center() + vec2(45., 2.),
                    Align2::LEFT_CENTER,
                    "Phuket Switch",
                    heading(if width < 190. { 15. } else { 15.8 }),
                    p.text,
                );
                if !low {
                    let (cap, _) =
                        ui.allocate_exact_size(vec2(ui.available_width(), 29.), Sense::hover());
                    ui.painter().text(
                        cap.left_center() + vec2(10., 2.),
                        Align2::LEFT_CENTER,
                        if self.launch.preview {
                            "工作台 · 隔离体验"
                        } else {
                            "工作台"
                        },
                        FontId::proportional(11.6),
                        p.muted,
                    );
                }
                let updates = self.data("updates");
                let available = matches!(s(&updates, "status"), "downloaded" | "available");
                ScrollArea::vertical()
                    .id_salt("侧栏滚动")
                    .max_height((ui.available_height() - 130.).max(38.))
                    .auto_shrink([false, true])
                    .show(ui, |ui| {
                        for (page, label, _, icon) in PAGES {
                            let badge = if page == Page::Settings && available {
                                "新"
                            } else {
                                ""
                            };
                            if nav(ui, icon, label, self.page == page, badge) {
                                self.goto(page)
                            }
                        }
                    });
                ui.with_layout(Layout::bottom_up(Align::Min), |ui| {
                    let label = if updates["status"] == "downloaded" {
                        "更新已就绪".into()
                    } else if updates["status"] == "available" {
                        "发现新版本".into()
                    } else {
                        format!("v{VERSION}")
                    };
                    let (foot, r) =
                        ui.allocate_exact_size(vec2(ui.available_width(), 39.), Sense::click());
                    let c = if r.hovered() { p.text } else { p.muted };
                    draw_icon(
                        ui,
                        foot.left_center() + vec2(12., 0.),
                        13.,
                        if available { Icon::Update } else { Icon::Tag },
                        c,
                    );
                    ui.painter().text(
                        foot.left_center() + vec2(23., 0.),
                        Align2::LEFT_CENTER,
                        &label,
                        FontId::proportional(if self.launch.demo && width < 190. {
                            10.
                        } else {
                            10.8
                        }),
                        c,
                    );
                    if self.launch.demo {
                        ui.painter().text(
                            foot.right_center() - vec2(4., 0.),
                            Align2::RIGHT_CENTER,
                            "演示",
                            heading(11.),
                            p.warn,
                        );
                    }
                    if r.on_hover_cursor(egui::CursorIcon::PointingHand)
                        .on_hover_text("版本与更新")
                        .clicked()
                    {
                        self.go_tab(Page::Settings, 2);
                    }
                    ui.painter()
                        .hline(foot.x_range(), foot.top(), Stroke::new(0.85_f32, p.border));
                    ui.add_space(5.);
                    if nav_item(ui, Icon::Book, "使用教程", false, self.tutorial, "") {
                        self.tutorial = true;
                        self.guide = 0;
                    }
                    if nav_item(
                        ui,
                        Icon::Feedback,
                        "反馈与建议",
                        false,
                        self.feedback_box.visible,
                        "",
                    ) {
                        self.feedback_box.open("other");
                    }
                });
            });
    }
    pub(super) fn header(&mut self, ctx: &egui::Context) {
        let p = colors_for(ctx, self.dark);
        let material = glass::skin(ctx);
        egui::TopBottomPanel::top("全局")
            .exact_height(48.)
            .show_separator_line(false)
            .frame(
                Frame::new()
                    .fill(if material.is_some() {
                        Color32::TRANSPARENT
                    } else {
                        p.bg
                    })
                    .inner_margin(Margin {
                        left: if material.is_some() { 20 } else { 16 },
                        right: if CUSTOM_FRAME { 3 } else { 12 },
                        top: 0,
                        bottom: 0,
                    }),
            )
            .show(ctx, |ui| {
                let rect = ui.max_rect();
                // 优先给窗口按钮、主题和搜索预留宽度。根据剩余宽度分级简化状态栏。
                let compact = rect.width() < 860.;
                let room = rect.width()
                    - if CUSTOM_FRAME { 108. } else { 0. }
                    - if compact { 101. } else { 154. };
                let tight = room < 445.;
                let tiny = room < 308.;
                if let Some(skin) = material {
                    let w = if CUSTOM_FRAME { 108. } else { 0. } + if compact { 90. } else { 143. };
                    glass::plate(
                        ui,
                        Rect::from_min_max(
                            rect.right_top() + vec2(-w, 6.),
                            rect.right_bottom() - vec2(2., 6.),
                        ),
                        skin.radius(),
                    );
                } else {
                    ui.painter().hline(
                        (rect.left() - 16.)..=(rect.right() + 12.),
                        rect.bottom() - 0.5,
                        Stroke::new(0.8_f32, p.border),
                    );
                }
                ui.horizontal_centered(|ui| {
                    let status_plate = material.map(|_| ui.painter().add(egui::Shape::Noop));
                    if tight {
                        ui.spacing_mut().item_spacing.x = 4.;
                    }
                    let status = self.data("status");
                    let running = status["running"] == true;
                    let port = display(&status["settings"]["port"]);
                    let label = if self.error("status").is_some() {
                        "未知"
                    } else if running {
                        "运行中"
                    } else {
                        "已停止"
                    };
                    let port_label = format!(":{port}");
                    let proxy_button = if tiny {
                        icon_button(ui, Icon::Plug, &format!("本地代理 {port_label} · {label}"))
                    } else {
                        status_item(
                            ui,
                            None,
                            Some(if running { p.live() } else { p.idle() }),
                            if tight { "" } else { "本地代理" },
                            &port_label,
                            label,
                            false,
                        )
                    };
                    if proxy_button.clicked() {
                        self.goto(Page::Proxy)
                    }
                    let fast = self.data("fast");
                    let official = arr(&self.data("overview")["liveCliStates"])
                        .iter()
                        .any(|v| v["codexOfficial"] == true);
                    if official {
                        if (if tiny {
                            icon_button(ui, Icon::Users, "Codex 官方额度")
                        } else {
                            status_item(
                                ui,
                                Some(Icon::Users),
                                None,
                                if tight { "" } else { "Codex" },
                                "官方额度",
                                "",
                                false,
                            )
                        })
                        .clicked()
                        {
                            self.go_tab(Page::Usage, 1)
                        }
                    } else {
                        let speed = match s(&fast, "speedMode") {
                            "ultrafast" => "UltraFast",
                            "fast" => "Fast",
                            _ => "标准",
                        };
                        let speed_button = if tiny {
                            icon_button(ui, Icon::Speed, &format!("极速模式 · {speed}"))
                        } else {
                            status_item(
                                ui,
                                Some(Icon::Speed),
                                None,
                                if tight { "" } else { "极速模式" },
                                speed,
                                "",
                                speed != "标准",
                            )
                        };
                        if speed_button.clicked() {
                            self.go_tab(Page::Proxy, 1)
                        }
                    }
                    let auth = self.data("auth");
                    let account = &auth["account"];
                    let user = [
                        s(account, "username"),
                        s(account, "name"),
                        s(account, "email"),
                    ]
                    .into_iter()
                    .find(|s| !s.is_empty())
                    .unwrap_or("账号")
                    .split('@')
                    .next()
                    .unwrap_or("账号");
                    let (text, balance) = if auth["authenticated"] == true {
                        (
                            short(user, if compact { 5 } else { 10 }),
                            format!("{} credits", short(&display(&account["balance"]), 10)),
                        )
                    } else {
                        ("登录 PhuketAI".into(), String::new())
                    };
                    let full_label = format!("{text}  {balance}");
                    let account_room = ui.available_width()
                        - if CUSTOM_FRAME { 108. } else { 0. }
                        - if compact { 95. } else { 148. };
                    let needed = ui
                        .painter()
                        .layout_no_wrap(text.clone(), FontId::proportional(12.), p.text)
                        .size()
                        .x
                        + ui.painter()
                            .layout_no_wrap(balance.clone(), heading(12.), p.text)
                            .size()
                            .x
                        + 51.;
                    let account_button = if account_room < 83. || tiny {
                        icon_button(ui, Icon::Person, &full_label)
                    } else if needed > account_room {
                        status_item(
                            ui,
                            Some(Icon::Person),
                            None,
                            if balance.is_empty() {
                                "登录"
                            } else {
                                "账号"
                            },
                            "",
                            "",
                            false,
                        )
                        .on_hover_text(&full_label)
                    } else {
                        status_item(ui, Some(Icon::Person), None, &text, &balance, "", false)
                    };
                    if account_button.clicked() {
                        self.go_tab(Page::Groups, 2)
                    }
                    let start = ui.cursor().left();
                    if let Some(idx) = status_plate
                        && let Some(skin) = material
                    {
                        let panel = Rect::from_min_max(
                            rect.left_top() + vec2(-3., 6.),
                            pos2(start - 4., rect.bottom() - 6.),
                        );
                        ui.painter().set(idx, skin.plate(panel, skin.radius()));
                    }
                    right(ui, |ui| {
                        window_controls(ui);
                        let mode = icon_button(
                            ui,
                            if self.dark { Icon::Sun } else { Icon::Moon },
                            "切换深浅主题 · 右键打开外观与壁纸",
                        );
                        if mode.secondary_clicked() {
                            self.appearance.open();
                        }
                        if mode.clicked() {
                            let theme = if self.dark { "light" } else { "dark" };
                            self.apply_theme(theme);
                            if !self.launch.demo {
                                self.action(
                                    "主题切换",
                                    "PUT",
                                    "/api/settings",
                                    json!({"theme":theme}),
                                    "",
                                    &["settings"],
                                );
                            }
                        }
                        let (r, b) = ui.allocate_exact_size(
                            vec2(if compact { 32. } else { 85. }, 28.),
                            Sense::click(),
                        );
                        if material.is_some() {
                            if b.hovered() || b.has_focus() {
                                ui.painter().rect_filled(
                                    r,
                                    material.map_or(0., |s| s.control_radius()),
                                    p.soft,
                                );
                            }
                        } else {
                            ui.painter().rect_filled(
                                r,
                                8.,
                                if b.hovered() {
                                    p.strong_border()
                                } else {
                                    p.soft
                                },
                            );
                            if b.has_focus() {
                                ui.painter().rect_stroke(
                                    r,
                                    8.,
                                    Stroke::new(1.25_f32, p.accent),
                                    egui::StrokeKind::Inside,
                                );
                            }
                        }
                        draw_icon(
                            ui,
                            r.left_center() + vec2(16., 0.),
                            if material.is_some() { 16. } else { 14. },
                            Icon::Search,
                            material.map_or(p.muted, |s| s.tool_ink()),
                        );
                        if !compact {
                            let key = Rect::from_center_size(
                                r.right_center() - vec2(33., 0.),
                                vec2(47., 18.),
                            );
                            ui.painter().text(
                                key.center(),
                                Align2::CENTER_CENTER,
                                if cfg!(target_os = "macos") {
                                    "⌘+K"
                                } else {
                                    "Ctrl+K"
                                },
                                FontId::proportional(11.9),
                                material.map_or_else(|| p.secondary(), |s| s.tool_ink()),
                            );
                        }
                        if b.on_hover_cursor(egui::CursorIcon::PointingHand)
                            .on_hover_text("快速跳转")
                            .clicked()
                        {
                            self.search = Some(String::new());
                        }
                        drag_area(
                            ui,
                            Rect::from_min_max(
                                pos2(start, rect.top()),
                                pos2(r.left() - 4., rect.bottom()),
                            ),
                            "标题拖动",
                        );
                    });
                });
            });
    }
    pub(super) fn content(&mut self, ctx: &egui::Context) {
        let p = colors_for(ctx, self.dark);
        let material = glass::skin(ctx);
        egui::CentralPanel::default()
            .frame(Frame::new().fill(if material.is_some() {
                Color32::TRANSPARENT
            } else {
                p.bg
            }))
            .show(ctx, |ui| {
                // 鼠标在相距较远的操作之间快速单击，不应触发主区的拖动惯性。
                // 保留触屏拖动、触摸板、鼠标滚轮和滚动条。
                let main = ScrollArea::vertical().scroll_source(egui::scroll_area::ScrollSource {
                    drag: ctx.input(|i| i.any_touches()),
                    ..Default::default()
                });
                let reveal =
                    self.page == Page::Providers && std::mem::take(&mut self.connection.reveal);
                let area = if reveal {
                    main.vertical_scroll_offset(0.)
                } else {
                    main
                };
                area.auto_shrink([false, false])
                    .id_salt((
                        "主区",
                        self.page,
                        self.tab,
                        if self.page == Page::Settings && self.tab == 1 {
                            self.extensions.tab
                        } else {
                            0
                        },
                    ))
                    .show(ui, |ui| {
                        let margin = if ui.available_width() < 760. { 18 } else { 26 };
                        Frame::new()
                            .inner_margin(Margin::symmetric(margin, 20))
                            .show(ui, |ui| {
                                ui.set_min_width(ui.available_width());
                                let (name, _) = self.page.info();
                                let (rect, _) = ui.allocate_exact_size(
                                    vec2(ui.available_width(), 42.),
                                    Sense::hover(),
                                );
                                let painter = ui.painter();
                                let heading_at = rect.left_center();
                                let title = painter.text(
                                    heading_at,
                                    Align2::LEFT_CENTER,
                                    name,
                                    heading(23.),
                                    p.text,
                                );
                                painter.text(
                                    pos2(title.right() + 11., heading_at.y + 3.),
                                    Align2::LEFT_CENTER,
                                    self.page.section(),
                                    FontId::proportional(12.4),
                                    p.muted,
                                );
                                if self.page == Page::Providers {
                                    connection::header(self, ui, rect);
                                } else if self.page == Page::Settings
                                    && self.tab == 1
                                    && rect.width() >= 356.
                                {
                                    // 入口与页面标题共用一行。右键月亮、偏好页和快捷键仍可打开同一份草稿。
                                    let mut tools = ui.new_child(
                                        egui::UiBuilder::new()
                                            .id_salt("设置页外观入口")
                                            .max_rect(rect)
                                            .layout(Layout::right_to_left(Align::Center)),
                                    );
                                    if soft_action(&mut tools, "外观与壁纸")
                                        .on_hover_text(
                                            "调整经典主题、磨砂玻璃与壁纸（Ctrl / ⌘ + ,）",
                                        )
                                        .clicked()
                                    {
                                        self.appearance.open();
                                    }
                                }
                                ui.add_space(9.);
                                ui.push_id(self.page, |ui| match self.page {
                                    Page::Providers => providers::show(self, ui),
                                    Page::Assistant => assistant::show(self, ui),
                                    Page::Groups => groups::show(self, ui),
                                    Page::Usage => usage::show(self, ui),
                                    Page::Monitor => lab::monitor(self, ui),
                                    Page::Proxy => proxy::show(self, ui),
                                    Page::Lab => lab::show(self, ui),
                                    Page::Settings => settings::show(self, ui),
                                });
                            });
                    });
            });
    }
    pub(super) fn request_quit(&mut self) {
        if self.data("status")["running"] == true || self.busy_any() {
            self.exit_confirm = true;
        } else {
            self.quit = true;
            self.ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        }
    }
    pub(super) fn overlay(&mut self, ctx: &egui::Context) {
        let p = colors_for(ctx, self.dark);
        if let Some(mut search) = self.search.take() {
            let mut keep = true;
            let modal = egui::Modal::new(Id::new("快速切换")).show(ctx, |ui| {
                ui.set_width((ctx.content_rect().width() - 68.).clamp(200., 440.));
                let field = input(ui, &mut search, "搜索页面、客户端、模型或通道");
                field.request_focus();
                let q = search.trim().to_lowercase();
                let mut targets = vec![];
                if !q.is_empty() {
                    for &(label, aliases, where_to) in SHORTCUTS {
                        if label.to_lowercase().contains(&q) || aliases.contains(&q) {
                            targets.push((
                                where_to,
                                label.to_owned(),
                                where_to.page.info().1,
                                None,
                            ));
                        }
                    }
                }
                for (page, title, id, ico) in PAGES {
                    if title.to_lowercase().contains(&q) || id.contains(&q) {
                        targets.push((
                            if page == Page::Settings {
                                Destination::extension(0)
                            } else {
                                Destination::tab(page, 0)
                            },
                            title.to_owned(),
                            ico,
                            None,
                        ))
                    }
                }
                for client in APPS {
                    if app_name(client).to_lowercase().contains(&q) {
                        targets.push((
                            Destination::tab(Page::Providers, 0),
                            app_name(client).to_owned(),
                            Icon::Stack,
                            Some(client.to_owned()),
                        ))
                    }
                }
                let rows = self.data("providers");
                for pr in arr(&rows) {
                    if !q.is_empty()
                        && [s(pr, "name"), s(pr, "model")]
                            .iter()
                            .any(|v| v.to_lowercase().contains(&q))
                    {
                        targets.push((
                            Destination::tab(Page::Providers, 0),
                            format!("{} · {}", s(pr, "name"), s(pr, "model")),
                            Icon::Link,
                            Some(s(pr, "appType").into()),
                        ));
                    }
                }
                if targets.is_empty() {
                    hint(ui, "没有找到匹配项。可搜索「备份」「日志」或客户端名称。");
                }
                ScrollArea::vertical()
                    .max_height(360_f32.min((ctx.content_rect().height() - 154.).max(105.)))
                    .show(ui, |ui| {
                        for (i, (target, label, icon, client)) in targets.into_iter().enumerate() {
                            if nav(ui, icon, &short(&label, 40), i == 0, "")
                                || i == 0 && ui.input(|i| i.key_pressed(egui::Key::Enter))
                            {
                                if let Some(client) = client {
                                    self.client = client;
                                    self.providers.select_client();
                                }
                                if target.page == Page::Providers {
                                    self.connection.reveal = true;
                                    if label == "供应商连接模式" && self.client == "gpt-native"
                                    {
                                        self.client = "codex".into();
                                        self.providers.select_client();
                                    }
                                }
                                target.open(self);
                                keep = false;
                            }
                        }
                    });
            });
            if keep && !modal.should_close() {
                self.search = Some(search);
            }
        }
        if self.tutorial {
            self.tutorial_window(ctx);
        }
        if self.feedback_box.visible {
            feedback::show(self, ctx);
        }
        if let Some(mut confirm) = self.modal.take() {
            let mut keep = true;
            let modal = egui::Modal::new(Id::new("确认操作")).show(ctx, |ui| {
                ui.set_width(435_f32.min((ctx.content_rect().width() - 64.).max(220.)));
                section(ui, &confirm.title);
                ScrollArea::vertical()
                    .max_height((ctx.content_rect().height() - 204.).max(96.))
                    .show(ui, |ui| {
                        ui.label(&confirm.body);
                    });
                if let Some(approved) = &mut confirm.api_consent {
                    ui.checkbox(approved, "我确认从官方订阅切到 API");
                }
                ui.add_space(6.);
                ui.horizontal(|ui| {
                    right(ui, |ui| {
                        if ui
                            .add_enabled_ui(confirm.api_consent != Some(false), |ui| {
                                primary(ui, "确认")
                            })
                            .inner
                            .clicked()
                        {
                            keep = false;
                            self.send(Query {
                                key: confirm.query.key.clone(),
                                method: confirm.query.method.clone(),
                                path: confirm.query.path.clone(),
                                params: confirm.query.params.clone(),
                                success: confirm.query.success.clone(),
                                refresh: confirm.query.refresh.clone(),
                                generation: 0,
                            });
                        }
                        if button(ui, "取消").clicked() {
                            keep = false;
                        }
                    })
                });
            });
            if keep && !modal.should_close() {
                self.modal = Some(confirm);
            }
        }
        if self.exit_confirm {
            let modal = egui::Modal::new(Id::new("退出确认")).show(ctx, |ui| {
                ui.set_width(400.);
                section(ui, "退出 Phuket Switch？");
                ui.label("本机代理和未完成的后台任务将停止。接管设置保留，重新启动后自动恢复。");
                ui.horizontal(|ui| {
                    right(ui, |ui| {
                        if danger(ui, "退出程序").clicked() {
                            self.quit = true;
                            self.ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                        }
                        if button(ui, "取消").clicked() {
                            self.exit_confirm = false
                        }
                    })
                });
            });
            if modal.should_close() {
                self.exit_confirm = false;
            }
        }
        if !self.connection.open()
            && let Some((text, failed, start)) = self.message.clone()
        {
            let duration = Duration::from_secs(if failed { 6 } else { 3 });
            if start.elapsed() >= duration {
                self.message = None;
            } else {
                let mut close = false;
                egui::Area::new(Id::new("通知"))
                    .order(egui::Order::Tooltip)
                    .anchor(Align2::RIGHT_BOTTOM, [-24., -24.])
                    .show(ctx, |ui| {
                        Frame::new()
                            .corner_radius(11.)
                            .fill(p.panel)
                            .stroke(Stroke::new(1_f32, p.border))
                            .inner_margin(13.)
                            .shadow(egui::epaint::Shadow {
                                offset: [0, 5],
                                blur: 22,
                                spread: 0,
                                color: Color32::from_black_alpha(30),
                            })
                            .show(ui, |ui| {
                                ui.set_max_width(390.);
                                ui.horizontal(|ui| {
                                    chip(
                                        ui,
                                        if failed { "未完成" } else { "提示" },
                                        if failed { p.bad } else { p.accent },
                                    );
                                    if ui
                                        .add(Label::new(&text).wrap().sense(Sense::click()))
                                        .clicked()
                                    {
                                        close = true
                                    }
                                });
                                if failed
                                    && !self.feedback_box.visible
                                    && self.modal.is_none()
                                    && ui
                                        .link("反馈这个问题")
                                        .on_hover_text("只打开空表单，不携带错误原文。")
                                        .clicked()
                                {
                                    self.feedback_box.open("bug");
                                    close = true;
                                }
                            });
                    });
                if close {
                    self.message = None
                }
                ctx.request_repaint_after(duration.saturating_sub(start.elapsed()));
            }
        }
    }
    fn tutorial_window(&mut self, ctx: &egui::Context) {
        let p = colors_for(ctx, self.dark);
        let steps = [
            (
                "添加第一条线路",
                "在供应商页选择你要配置的客户端。已有 PhuketAI 账号可以登录并选择分组；自定义服务只需填写兼容地址和密钥。保存后先预览，再切换。",
                Page::Providers,
                0,
            ),
            (
                "切换与恢复",
                "切换默认保存操作前的配置。到「扩展与设置 → 配置备份」可预览恢复后的线路、接管和上下文。依赖代理的快照需要代理在原端口运行。",
                Page::Settings,
                1,
            ),
            (
                "直连、路由与聚合",
                "在「供应商」页选客户端，右上角可切换连接方式。直连只用当前供应商，路由由本地代理转发。想在同一个客户端切换多家的模型，点「聚合」，勾选成员、预览模型，确认后重载客户端。",
                Page::Providers,
                0,
            ),
            (
                "本地代理",
                "普通 Fast 使用当前分组，UltraFast 使用已绑定的专属通道。切换代理端口前需解除接管。客户端重复提交会原样转发，可能重复计费。",
                Page::Proxy,
                0,
            ),
            (
                "用量与额度",
                "PhuketAI 账单、Codex 官方订阅和本地请求分别展示。本地缓存按输入词元加权，只有账单唯一匹配时才计算实付。切换官方与 API 后，在「Codex 官方 → 接续旧对话」中选择要带到当前线路的会话。保留原对话，创建后分别更新。旧版备用登录需要重新添加。",
                Page::Usage,
                1,
            ),
            (
                "排查连接",
                "可先运行网络诊断和离线体检。只有主动发起的模型测试会提交样本，可能计费。可复制不含密钥和正文的脱敏报告。",
                Page::Lab,
                0,
            ),
            (
                "后台与更新",
                "关闭窗口默认收起到托盘，退出程序才停止代理。原生版与旧版分开检查更新。可在设置中查看下载进度、校验状态及安装确认。",
                Page::Settings,
                2,
            ),
        ];
        let mut closed = false;
        let modal = egui::Modal::new(Id::new("使用教程")).show(ctx, |ui| {
            ui.set_width((ctx.content_rect().width() - 68.).clamp(220., 492.));
            ui.horizontal(|ui| {
                let (r, _) = ui.allocate_exact_size(vec2(48., 48.), Sense::hover());
                logo(ui, r.center(), 43.);
                ui.vertical(|ui| {
                    section(ui, "欢迎使用 Phuket Switch");
                    hint(ui, "原生工作台使用指南");
                });
                right(ui, |ui| {
                    if button(ui, "跳过").clicked() {
                        closed = true;
                    }
                });
            });
            ui.add_space(5.);
            for (i, (title, desc, page, tab)) in steps.iter().enumerate() {
                if i == self.guide {
                    Frame::new()
                        .fill(p.soft)
                        .corner_radius(10.)
                        .inner_margin(14.)
                        .show(ui, |ui| {
                            ui.set_min_width(ui.available_width());
                            ui.label(
                                RichText::new(format!("{:02}   {title}", i + 1))
                                    .strong()
                                    .color(p.accent),
                            );
                            ui.label(*desc);
                            if button(ui, "前往页面").clicked() {
                                if *page == Page::Providers {
                                    self.connection.reveal = true;
                                    if self.client == "gpt-native" {
                                        self.client = "codex".to_owned();
                                        self.providers.select_client();
                                    }
                                    self.goto(Page::Providers);
                                } else if *page == Page::Settings && *tab == 1 {
                                    BACKUP_PAGE.open(self);
                                } else {
                                    self.go_tab(*page, *tab);
                                }
                                closed = true;
                            }
                        });
                } else if ui
                    .add(Button::new(format!("  {:02}    {title}", i + 1)).frame(false))
                    .clicked()
                {
                    self.guide = i;
                }
            }
            ui.horizontal(|ui| {
                right(ui, |ui| {
                    let last = self.guide + 1 == steps.len();
                    if primary(ui, if last { "开始使用" } else { "下一步" }).clicked() {
                        if last {
                            closed = true
                        } else {
                            self.guide += 1;
                        }
                    }
                    if self.guide > 0 && button(ui, "上一步").clicked() {
                        self.guide -= 1;
                    }
                })
            });
        });
        if closed || modal.should_close() {
            self.tutorial = false;
            if !self.launch.isolated
                && let Err(err) = self.core.db.set("nativeTutorial", &json!(VERSION))
            {
                self.warn(err.to_string())
            }
        }
    }
}
