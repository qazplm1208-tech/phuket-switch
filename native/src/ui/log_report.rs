//! 日志报告只接受当前预览的进程内回执。页面不保存源记录，也不从数据库二次定位。
use super::*;
pub(super) mod inspection;
mod readable;

pub(super) const KEY: &str = "请求日志.范围报告";
const PATH: &str = "/api/desktop/report/selection";
const LIMIT: usize = 100;
const TIMEOUT: Duration = Duration::from_secs(15);
const UNSUPPORTED: &str = "此版本无法生成指定范围的报告。未复制任何内容。";
const FAILED: &str = "暂时无法生成指定范围的报告，请关闭后重试。";
const INVALID: &str = "返回的报告与预览范围不符或无效，未复制任何内容。";

#[derive(Clone, Copy, PartialEq, Eq)]
enum Scope {
    Filtered,
    Recent,
    Single,
    Inspection,
    Unresolved,
    Global,
}

impl Scope {
    fn key(self) -> &'static str {
        match self {
            Self::Filtered => "filtered",
            Self::Recent => "recent",
            Self::Single => "single",
            Self::Inspection => "inspection",
            Self::Unresolved => "unresolved",
            Self::Global => "global",
        }
    }

    fn title(self) -> &'static str {
        match self {
            Self::Filtered => "当前匹配",
            Self::Recent => "最近记录",
            Self::Single => "单条请求",
            Self::Inspection => "本次体检",
            Self::Unresolved => "待核实失败",
            Self::Global => "最近记录与网络状态",
        }
    }
}

enum Phase {
    Empty,
    Pending(Instant),
    Failed(&'static str),
    Ready {
        body: String,
        table: Option<readable::Table>,
    },
}

pub(super) struct Preview {
    owner: Option<u64>,
    origin: (Page, usize),
    original: bool,
    scope: Scope,
    matched: usize,
    generation: u64,
    // 与本次选区一起冻结的可见短码。只给本机确认栏使用，不参与请求、回执校验或复制。
    local_badge: Option<String>,
    stale: Option<String>,
    phase: Phase,
}

// 只撤掉上一份报告的成功通知。其他操作有自己的时限，尤其不能吞掉失败原因。
pub(super) fn forget_copy(app: &mut Studio) {
    if std::mem::take(&mut app.proxy.report_notice)
        && app.message.as_ref().is_some_and(|(_, error, _)| !*error)
    {
        app.message = None;
    }
}

pub(super) fn cancel(app: &mut Studio) {
    if let Some(preview) = app.proxy.report.take() {
        app.cache.remove(if preview.scope == Scope::Global {
            inspection::GLOBAL
        } else {
            KEY
        });
        app.ctx.request_repaint();
    }
}

pub(super) fn guard(app: &mut Studio) {
    let Some(preview) = &app.proxy.report else {
        return;
    };
    let rescue = preview.origin.0 == Page::Assistant;
    if app.hidden
        || app.quit
        || (rescue && (!app.ctx.input(|i| i.focused) || app.busy(assistant::RESCUE)))
        || (app.page, app.tab) != preview.origin
        || app.modal.is_some()
        || app.connection.open()
        || app.exit_confirm
        || app.tutorial
        || app.feedback_box.visible
        || app.search.is_some()
        || app.appearance.is_open()
        || app.busy("清空日志")
        || preview.owner != usage::owner(&app.data("auth"))
    {
        cancel(app);
    } else if !rescue && arr(&app.data("logs")["items"]).is_empty() {
        cancel(app);
        app.notice("请求记录已不可用，原预览已关闭。");
    } else if let Phase::Pending(start) = preview.phase {
        let remaining = TIMEOUT.saturating_sub(start.elapsed());
        let key = if preview.scope == Scope::Global {
            inspection::GLOBAL
        } else {
            KEY
        };
        if !app.busy(key) || remaining.is_zero() {
            app.cache.remove(key);
            if let Some(report) = &mut app.proxy.report {
                report.phase = Phase::Failed(FAILED);
            }
        } else {
            app.ctx.request_repaint_after(remaining);
        }
    }
}

fn begin<'a>(
    app: &mut Studio,
    scope: Scope,
    rows: impl ExactSizeIterator<Item = &'a Value>,
    original: bool,
) {
    cancel(app);
    if app.busy("清空日志") {
        return;
    }
    forget_copy(app);
    let matched = rows.len();
    let phase = if matched == 0 {
        Phase::Empty
    } else if matched > crate::db::LOG_CAPACITY || scope == Scope::Single && matched != 1 {
        Phase::Failed(INVALID)
    } else {
        let items: Vec<_> = rows.take(LIMIT).collect();
        if items.iter().all(|row| row.is_object()) {
            app.request(
                KEY,
                "GET",
                PATH,
                json!({"scope":scope.key(),"matched":matched,"items":items}),
            );
            Phase::Pending(Instant::now())
        } else {
            Phase::Failed(INVALID)
        }
    };
    app.ctx.memory_mut(|m| {
        if let Some(id) = m.focused() {
            m.surrender_focus(id);
        }
    });
    app.proxy.report = Some(Preview {
        owner: usage::owner(&app.data("auth")),
        origin: (app.page, app.tab),
        original,
        scope,
        matched,
        generation: app.data_epoch,
        local_badge: app
            .proxy
            .health_scope()
            .filter(|_| app.page == Page::Proxy && app.tab == 5)
            .map(lab::health::Scope::badge),
        stale: log_snapshot::stale_note(app),
        phase,
    });
    app.ctx.request_repaint();
}

pub(super) fn single(app: &mut Studio, row: &Value) {
    begin(app, Scope::Single, std::iter::once(row), false);
}

impl Preview {
    fn checked_body(&self, mut value: Value) -> Option<String> {
        if value.as_object()?.len() != 5
            || value["version"].as_u64()? != 1
            || value["scope"].as_str()? != self.scope.key()
            || value["matched"].as_u64()? != self.matched as u64
            || value["included"].as_u64()? != self.matched.min(LIMIT) as u64
        {
            return None;
        }
        let Value::String(body) = value["report"].take() else {
            return None;
        };
        // 正文由内核的白名单渲染；拒绝异常回包，不在预览后另行拼接或改写。
        if !body.contains(self.scope.title())
            || !body.contains("UTC")
            || self.matched > LIMIT && !body.contains("仅含最近 100 条")
            || body.contains("## 最近网络检测")
            || body.contains("仅含本机最近的请求概要")
            || body.contains("含最近全部记录")
            || body.contains("://")
            || body.contains(['@', '\0'])
            || crate::redact(&body) != body
            || matches!(self.scope, Scope::Single | Scope::Filtered | Scope::Recent)
                && !inspection::valid_selection(&body, self.matched.min(LIMIT))
        {
            return None;
        }
        Some(body)
    }
}

pub(super) fn receive(app: &mut Studio, reply: Reply) {
    if !app
        .cache
        .get(KEY)
        .is_some_and(|c| c.busy && c.generation == reply.generation)
    {
        return;
    }
    // 每个代次只接收一次终态。取消或切换范围后迟到的结果没有对应的缓存项。
    app.cache.remove(KEY);
    let Some(preview) = &mut app.proxy.report else {
        return;
    };
    let Phase::Pending(start) = preview.phase else {
        return;
    };
    preview.phase = if reply.path != PATH || start.elapsed() >= TIMEOUT {
        Phase::Failed(FAILED)
    } else {
        match reply.done {
            Err(error) if error.status == 404 => Phase::Failed(UNSUPPORTED),
            Err(_) => Phase::Failed(FAILED),
            Ok(value) => match preview.checked_body(value) {
                Some(body) => Phase::Ready {
                    table: readable::Table::parse(&body, preview.scope, preview.matched),
                    body,
                },
                None => Phase::Failed(INVALID),
            },
        }
    };
}

fn choice(ui: &mut Ui, selected: bool, name: impl Into<String>) -> bool {
    let p = palette(ui);
    let text = RichText::new(name.into())
        .font(if selected {
            heading(13.)
        } else {
            FontId::proportional(13.)
        })
        .color(if selected { p.accent } else { p.secondary() });
    ui.selectable_label(selected, text).clicked() && !selected
}

pub(super) fn show(
    app: &mut Studio,
    ui: &Ui,
    items: &[Value],
    rows: &[&Value],
    filtered: bool,
    open: bool,
) {
    let choose = |app: &mut Studio, current: bool, original: bool| {
        if current {
            begin(app, Scope::Filtered, rows.iter().copied(), original);
        } else {
            begin(app, Scope::Recent, items.iter(), original);
        }
    };
    if open {
        choose(app, filtered, false);
    }
    if let Some(current) = dialog(app, ui, filtered.then_some((rows.len(), items.len()))) {
        // 仅同一弹层内手动换范围时沿用阅读选择。失效或只能显示原文的回执不传递偏好。
        let original = app.proxy.report.as_ref().is_some_and(|p| {
            p.original && !matches!(p.phase, Phase::Failed(_) | Phase::Ready { table: None, .. })
        });
        choose(app, current, original);
        ui.ctx().request_discard("切换报告范围后立即撤下旧正文");
    }
}

pub(super) fn show_single(app: &mut Studio, ui: &Ui) {
    dialog(app, ui, None);
}

fn modes(ui: &mut Ui, original: &mut bool) {
    right(ui, |ui| {
        if choice(ui, *original, "查看复制原文") {
            *original = true;
        }
        if choice(ui, !*original, "易读预览") {
            *original = false;
        }
    });
}

fn source_mark(ui: &mut Ui, badge: &str, widened: bool) {
    let p = palette(ui);
    let text = if widened {
        format!("不限于{badge}")
    } else {
        badge.to_owned()
    };
    ui.add(
        Label::new(RichText::new(text).monospace().size(13.).color(if widened {
            p.warn
        } else {
            p.text
        }))
        .selectable(false),
    )
    .on_hover_text("这是通道监控中所选来源的本机短码，不写入报告。");
}

fn dialog(app: &mut Studio, ui: &Ui, counts: Option<(usize, usize)>) -> Option<bool> {
    let preview = app.proxy.report.as_mut()?;
    let health = preview.local_badge.is_some();
    let (mut close, mut copy, mut change) = (false, false, None);
    let ready = matches!(preview.phase, Phase::Ready { .. });
    let readable = matches!(preview.phase, Phase::Ready { table: Some(_), .. });
    let screen = ui.ctx().content_rect();
    let compact = screen.width() < 710. || screen.height() < 520.;
    let width = (screen.width() - if compact { 40. } else { 72. }).clamp(236., 760.);
    let height = (screen.height() - if compact { 40. } else { 72. }).max(140.);
    let frame = Frame::popup(ui.style())
        .inner_margin(if compact {
            Margin::symmetric(12, 10)
        } else {
            Margin::symmetric(18, 14)
        })
        .corner_radius(14);
    let modal = egui::Modal::new(Id::new("请求日志.预览"))
        .frame(frame)
        .show(ui.ctx(), |ui| {
            ui.set_width(width);
            ui.set_max_height(height);
            if compact {
                ui.spacing_mut().interact_size.y = 24.;
                ui.spacing_mut().item_spacing.y = 4.;
            }
            let start = ui.cursor().top();
            let previous = preview.original;
            let mut jump = None;
            // 小窗也保留 UTC 与当前位置；空间紧时让切换按钮单独成行。
            let split = width < 458.;
            ui.horizontal(|ui| {
                section(ui, "脱敏报告预览");
                if ready {
                    ui.add(
                        Label::new(
                            RichText::new("UTC")
                                .size(12.)
                                .monospace()
                                .color(palette(ui).muted),
                        )
                        .selectable(false),
                    )
                    .on_hover_text("报告中的时间都为 UTC；日志列表显示本地时间。");
                    if let Phase::Ready {
                        table: Some(table), ..
                    } = &preview.phase
                        && let Some(index) = table.index_label()
                    {
                        ui.add(
                            Label::new(
                                RichText::new(index)
                                    .size(13.)
                                    .color(palette(ui).secondary()),
                            )
                            .selectable(false),
                        )
                        .on_hover_text("当前阅读位置，不改变复制范围。");
                    }
                }
                if preview.scope == Scope::Single {
                    chip(ui, "单条请求 · 1 条", palette(ui).muted);
                }
                if readable && !split {
                    modes(ui, &mut preview.original);
                } else if ready && !readable && !split {
                    right(ui, |ui| hint(ui, "原文预览"));
                }
            });
            if readable && split {
                ui.horizontal(|ui| modes(ui, &mut preview.original));
            }
            if preview.scope != Scope::Single {
                let mut separate = false;
                ui.horizontal_wrapped(|ui| {
                    if let Some((current, recent)) = counts {
                        for (scope, count) in [(Scope::Filtered, current), (Scope::Recent, recent)]
                        {
                            let selected = scope == preview.scope;
                            let n = if selected { preview.matched } else { count };
                            if choice(ui, selected, format!("{} · {n} 条", scope.title())) {
                                // 即使匹配为零也要允许撤回「最近记录」，但绝不能生成空报告。
                                change = Some(scope == Scope::Filtered);
                            }
                        }
                    } else if preview.scope == Scope::Global {
                        ui.strong("最近记录（最多 100 条）与已有网络状态");
                    } else {
                        ui.strong(format!(
                            "{} · {} 条",
                            preview.scope.title(),
                            preview.matched
                        ));
                    }
                    if preview.matched > LIMIT {
                        hint(ui, "仅含最近 100 条");
                    } else if ready
                        && !matches!(preview.scope, Scope::Inspection | Scope::Unresolved)
                    {
                        hint(ui, &format!("收录 {} 条", preview.matched));
                    }
                    if let Phase::Ready {
                        table: Some(table), ..
                    } = &preview.phase
                    {
                        separate = table.separate_controls(ui);
                        if !separate {
                            jump = table.controls(ui, previous != preview.original);
                        }
                    }
                });
                if separate
                    && let Phase::Ready {
                        table: Some(table), ..
                    } = &preview.phase
                {
                    jump = ui
                        .horizontal(|ui| table.controls(ui, previous != preview.original))
                        .inner;
                }
            }
            // 范围和数据新旧只作本地提醒，不进入复制原文。长表让出提示实际占用的高度。
            let note = match preview.scope {
                Scope::Filtered if health => Some("仅所选来源 · 保留当前筛选"),
                Scope::Filtered => Some("仅含当前范围内符合筛选的记录"),
                Scope::Recent if counts.is_some() => Some("所有来源 · 不受当前来源和筛选限制"),
                _ => None,
            };
            if note.is_some() || preview.stale.is_some() {
                ui.scope(|ui| {
                    ui.spacing_mut().interact_size.y = 18.;
                    ui.horizontal_wrapped(|ui| {
                        if let Some(note) = note {
                            let p = palette(ui);
                            let color = if preview.scope == Scope::Recent {
                                p.warn
                            } else {
                                p.secondary()
                            };
                            ui.label(RichText::new(note).size(12.5).color(color));
                        }
                        if let Some(warning) = &preview.stale {
                            ui.label(RichText::new(warning).size(12.5).color(palette(ui).warn));
                        }
                    });
                });
            }
            ui.separator();
            // 先留出取消、来源核对及确认的位置，只有正文滚动。按实测标题高度扣减，避免临界宽度换行后挤掉按钮。
            let badge_above = health && width < 380.;
            let spacing = ui.spacing().item_spacing.y;
            let footer = 32. + 6. + 2. * spacing + if badge_above { 24. + spacing } else { 0. };
            let body_height = (height - (ui.cursor().top() - start) - footer).clamp(30., 500.);
            // 只在正文需要滚动时让出滑块展开后的宽度；悬停不会盖住右对齐的耗时或原文。
            let bar = &mut ui.spacing_mut().scroll;
            bar.floating_allocated_width =
                bar.bar_width + bar.bar_inner_margin + bar.bar_outer_margin;
            let scroll = ScrollArea::vertical()
                .animated(false)
                .id_salt(("报告正文", preview.generation, preview.original))
                .auto_shrink([false, true])
                .min_scrolled_height(30.)
                .max_height(body_height)
                .show_viewport(ui, |ui, viewport| {
                    ui.set_min_height(72_f32.min(body_height));
                    match &mut preview.phase {
                        Phase::Empty if preview.scope == Scope::Global => {
                            hint(ui, "最近记录为 0 条，没有可复制的请求报告。");
                        }
                        Phase::Empty => {
                            ui.add_space(10.);
                            ui.strong("当前匹配为 0 条，未生成报告。");
                            hint(
                                ui,
                                "可取消并调整筛选，或选择「最近记录」，最多收录最近 100 条。",
                            );
                        }
                        Phase::Pending(_) => {
                            ui.horizontal(|ui| {
                                ui.spinner();
                                hint(ui, "正在生成预览…");
                            });
                        }
                        Phase::Failed(message) => {
                            ui.colored_label(palette(ui).bad, *message);
                        }
                        Phase::Ready {
                            table: Some(table),
                            body,
                        } => table.show(
                            ui,
                            viewport,
                            preview.original.then_some(body.as_str()),
                            jump,
                        ),
                        Phase::Ready { body, .. } => {
                            // 原文直接绘制，链接和指令均为普通文字，不作富文本解释。
                            ui.add(
                                Label::new(RichText::new(body.as_str()).monospace().size(12.8))
                                    .selectable(false)
                                    .wrap(),
                            );
                        }
                    }
                });
            ui.separator();
            let n = preview.matched.min(LIMIT);
            let label = match preview.scope {
                Scope::Filtered => format!("复制当前 {n} 条"),
                Scope::Recent => format!("复制最近 {n} 条"),
                Scope::Single => "复制这 1 条".to_owned(),
                Scope::Inspection => format!("复制本次全部 {n} 条"),
                Scope::Unresolved => format!("复制待核实 {n} 条"),
                Scope::Global if ready => format!("复制最近 {n} 条及网络状态"),
                Scope::Global => "复制最近记录".into(),
            };
            let note = if scroll.content_size.y > scroll.inner_rect.height() + 1. {
                "滚动核对全文。只复制本次快照的 Markdown 原文。"
            } else {
                "只复制本次快照的 Markdown 原文，刷新不会改变内容。"
            };
            let widened = preview.scope == Scope::Recent;
            if badge_above && let Some(badge) = &preview.local_badge {
                ui.horizontal(|ui| source_mark(ui, badge, widened));
            }
            ui.horizontal(|ui| {
                close = button(ui, "取消").clicked();
                right(ui, |ui| {
                    // 换范围、换回执或切换排版时，不让上一次按下的指针确认另一份预览。
                    let key = (preview.generation, preview.scope.key(), preview.original);
                    copy = ui
                        .push_id(key, |ui| {
                            ui.add_enabled_ui(ready, |ui| primary(ui, label))
                                .inner
                                .on_hover_text(note)
                                .clicked()
                        })
                        .inner;
                    if !badge_above && let Some(badge) = &preview.local_badge {
                        source_mark(ui, badge, widened);
                    }
                    if health && ui.available_width() > 145. {
                        hint(ui, "短码不随报告复制");
                    } else if ready && ui.available_width() > 344. {
                        hint(ui, note);
                    } else if ready && ui.available_width() > 155. {
                        hint(ui, "仅复制本次快照原文");
                    }
                });
            });
        });
    if close || modal.should_close() {
        cancel(app);
    } else if change.is_some() {
        return change;
    } else if copy
        && ready
        && ui.input(|i| i.focused && !i.key_pressed(egui::Key::Escape))
        && let Some(Preview {
            scope,
            matched,
            phase: Phase::Ready { body, .. },
            ..
        }) = app.proxy.report.take()
    {
        ui.ctx().copy_text(body);
        let n = matched.min(LIMIT);
        let notice = match scope {
            Scope::Filtered => format!("已复制当前匹配 {n} 条"),
            Scope::Recent => format!("已复制最近 {n} 条"),
            Scope::Single => "已复制单条请求 1 条".into(),
            Scope::Inspection => format!("已复制本次全部 {n} 条"),
            Scope::Unresolved => format!("已复制待核实 {n} 条"),
            Scope::Global => format!("已复制最近 {n} 条和网络状态"),
        };
        app.notice(notice);
        app.proxy.report_notice = true;
        log_snapshot::bind_notice(app);
    }
    None
}
