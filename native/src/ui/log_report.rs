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

fn begin<'a>(app: &mut Studio, scope: Scope, rows: impl ExactSizeIterator<Item = &'a Value>) {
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
        original: false,
        scope,
        matched,
        generation: app.data_epoch,
        stale: log_snapshot::stale_note(app),
        phase,
    });
    app.ctx.request_repaint();
}

pub(super) fn single(app: &mut Studio, row: &Value) {
    begin(app, Scope::Single, std::iter::once(row));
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
    let choose = |app: &mut Studio, current: bool| {
        if current {
            begin(app, Scope::Filtered, rows.iter().copied());
        } else {
            begin(app, Scope::Recent, items.iter());
        }
    };
    if open {
        choose(app, filtered);
    }
    if let Some(current) = dialog(app, ui, filtered.then_some((rows.len(), items.len()))) {
        choose(app, current);
    }
}

pub(super) fn show_single(app: &mut Studio, ui: &Ui) {
    dialog(app, ui, None);
}

fn dialog(app: &mut Studio, ui: &Ui, counts: Option<(usize, usize)>) -> Option<bool> {
    let health = app.proxy.health_scope();
    let preview = app.proxy.report.as_mut()?;
    let (mut close, mut copy, mut change) = (false, false, None);
    let ready = matches!(preview.phase, Phase::Ready { .. });
    let readable = matches!(preview.phase, Phase::Ready { table: Some(_), .. });
    let screen = ui.ctx().content_rect();
    let width = (screen.width() - 96.).clamp(250., 760.);
    let compact = width < 570.;
    let frame = Frame::popup(ui.style())
        .inner_margin(Margin::symmetric(18, 14))
        .corner_radius(14);
    let modal = egui::Modal::new(Id::new("请求日志.预览"))
        .frame(frame)
        .show(ui.ctx(), |ui| {
            ui.set_width(width);
            ui.set_max_height((screen.height() - 64.).max(220.));
            let previous = preview.original;
            let mut jump = None;
            ui.horizontal_wrapped(|ui| {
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
                    if !compact
                        && let Phase::Ready {
                            table: Some(table), ..
                        } = &preview.phase
                        && let Some(index) = table.index_label()
                    {
                        hint(ui, &index);
                    }
                }
                if preview.scope == Scope::Single {
                    chip(ui, "单条请求 · 1 条", palette(ui).muted);
                }
                if readable {
                    right(ui, |ui| {
                        if choice(ui, preview.original, "查看复制原文") {
                            preview.original = true;
                        }
                        if choice(ui, !preview.original, "易读预览") {
                            preview.original = false;
                        }
                    });
                } else if ready {
                    right(ui, |ui| hint(ui, "原文预览"));
                }
            });
            if preview.scope != Scope::Single {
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
                        jump = table.controls(ui, previous != preview.original);
                    }
                });
            }
            // 范围和数据新旧只作本地提醒，不进入复制原文。长表让出提示实际占用的高度。
            let top = ui.cursor().top();
            let note = match preview.scope {
                Scope::Filtered if health => Some("仅所选来源 · 保留当前筛选"),
                Scope::Filtered => Some("仅含当前范围内符合筛选的记录"),
                Scope::Recent if counts.is_some() => Some("所有来源 · 不受当前来源和筛选限制"),
                _ => None,
            };
            if note.is_some() || preview.stale.is_some() {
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
            }
            let extra = ui.cursor().top() - top;
            ui.separator();
            let scroll = ScrollArea::vertical()
                .animated(false)
                .id_salt(("报告正文", preview.generation, preview.original))
                .auto_shrink([false, true])
                .max_height(
                    (screen.height() - extra - if compact { 262. } else { 218. }).clamp(76., 500.),
                )
                .show_viewport(ui, |ui, viewport| {
                    ui.set_min_height(72.);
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
            if ready && compact {
                hint(ui, note);
            }
            ui.horizontal(|ui| {
                close = button(ui, "取消").clicked();
                right(ui, |ui| {
                    copy = ui
                        .add_enabled_ui(ready, |ui| primary(ui, label))
                        .inner
                        .clicked();
                    if ready && !compact {
                        hint(ui, note);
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
        && (preview.origin.0 != Page::Assistant
            || ui.input(|i| i.focused && !i.key_pressed(egui::Key::Escape)))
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
