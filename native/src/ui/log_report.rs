//! 日志报告只接受当前预览的进程内回执。页面不保存源记录，也不从数据库二次定位。
use super::*;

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
}

impl Scope {
    fn key(self) -> &'static str {
        match self {
            Self::Filtered => "filtered",
            Self::Recent => "recent",
            Self::Single => "single",
        }
    }

    fn title(self) -> &'static str {
        match self {
            Self::Filtered => "当前匹配",
            Self::Recent => "最近记录",
            Self::Single => "单条请求",
        }
    }
}

enum Phase {
    Empty,
    Pending(Instant),
    Failed(&'static str),
    Ready { body: String, stamp: String },
}

pub(super) struct Preview {
    owner: Option<u64>,
    scope: Scope,
    matched: usize,
    generation: u64,
    phase: Phase,
}

pub(super) fn cancel(app: &mut Studio) {
    if app.proxy.report.take().is_some() {
        app.cache.remove(KEY);
        app.ctx.request_repaint();
    }
}

pub(super) fn guard(app: &mut Studio) {
    let Some(preview) = &app.proxy.report else {
        return;
    };
    if app.hidden
        || app.quit
        || app.page != Page::Proxy
        || app.tab != 5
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
    } else if arr(&app.data("logs")["items"]).is_empty() {
        cancel(app);
        app.notice("请求记录已不可用，原预览已关闭。");
    } else if let Phase::Pending(start) = preview.phase {
        let remaining = TIMEOUT.saturating_sub(start.elapsed());
        if !app.busy(KEY) || remaining.is_zero() {
            app.cache.remove(KEY);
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
        scope,
        matched,
        generation: app.data_epoch,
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
                    body,
                    stamp: chrono::Utc::now()
                        .format("预览生成于 %Y-%m-%d %H:%M:%S UTC")
                        .to_string(),
                },
                None => Phase::Failed(INVALID),
            },
        }
    };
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
    let Some(preview) = &app.proxy.report else {
        return;
    };
    let (mut close, mut copy, mut change) = (false, false, None);
    let screen = ui.ctx().content_rect();
    let modal = egui::Modal::new(Id::new("请求日志.预览")).show(ui.ctx(), |ui| {
        ui.set_width((screen.width() - 80.).clamp(250., 760.));
        ui.set_max_height((screen.height() - 64.).max(220.));
        ui.horizontal_wrapped(|ui| {
            section(ui, "脱敏报告预览");
            if let Phase::Ready { stamp, .. } = &preview.phase {
                hint(ui, stamp);
            }
        });
        ui.horizontal_wrapped(|ui| {
            if filtered && preview.scope != Scope::Single {
                for (scope, count) in [(Scope::Filtered, rows.len()), (Scope::Recent, items.len())]
                {
                    let selected = scope == preview.scope;
                    let n = if selected { preview.matched } else { count };
                    if ui
                        .add_enabled_ui(n > 0, |ui| {
                            ui.selectable_label(selected, format!("{} · {n} 条", scope.title()))
                        })
                        .inner
                        .clicked()
                        && !selected
                    {
                        change = Some(scope == Scope::Filtered);
                    }
                }
            } else {
                ui.strong(format!(
                    "{} · {} 条",
                    preview.scope.title(),
                    preview.matched
                ));
            }
            if preview.matched > LIMIT {
                hint(ui, "仅含最近 100 条");
            } else if matches!(preview.phase, Phase::Ready { .. }) {
                hint(ui, &format!("收录 {} 条", preview.matched));
            }
        });
        hint(
            ui,
            "按选择范围时的快照预览。记录刷新不改变正文，确认后只复制下方内容。",
        );
        ui.separator();
        ScrollArea::vertical()
            .id_salt(("报告正文", preview.generation))
            .auto_shrink([false, true])
            .max_height((screen.height() - 238.).clamp(80., 480.))
            .show(ui, |ui| {
                ui.set_min_height(72.);
                match &preview.phase {
                    Phase::Empty => {
                        ui.label("当前匹配为 0 条，未生成报告。如需全部范围，请选择「最近记录」。");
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
                    Phase::Ready { body, .. } => {
                        ui.add(
                            Label::new(RichText::new(body).monospace().size(12.8))
                                .selectable(false)
                                .wrap(),
                        );
                    }
                }
            });
        ui.separator();
        ui.horizontal(|ui| {
            close = button(ui, "取消").clicked();
            right(ui, |ui| {
                copy = ui
                    .add_enabled_ui(matches!(preview.phase, Phase::Ready { .. }), |ui| {
                        primary(ui, "复制预览内容")
                    })
                    .inner
                    .clicked();
            });
        });
    });
    if close || modal.should_close() {
        cancel(app);
    } else if let Some(current) = change {
        choose(app, current);
    } else if copy
        && let Some(Preview {
            phase: Phase::Ready { body, .. },
            ..
        }) = app.proxy.report.take()
    {
        ui.ctx().copy_text(body);
        app.notice("已复制预览中的脱敏报告。");
    }
}
