//! 只由本机请求日志页发起。核查和确认使用独立的一次性回执通道，不进入普通请求缓存。
use super::*;

const PATH: &str = "/api/desktop/logs/recovery";
const REVIEW_WINDOW: Duration = Duration::from_secs(20);
const CHANGED: &str = "暂存或本机日志已变化，原核查结果已失效。请重新核查。";
const UNSUPPORTED: &str = "此版本不支持核查暂存。仍可查看本机日志，不能在这里恢复或放弃。";
const INVALID: &str = "无法核实暂存状态，未开放处理操作。请重新核查。";
const UNKNOWN: &str = "没有取得可核对的处理结果。请先重新核查，不要重复提交。";

type Answer = crate::Result<Value>;
type Inbox = mpsc::Receiver<Answer>;
#[cfg(test)]
pub(in crate::ui) type Job = (&'static str, &'static str, Value, mpsc::Sender<Answer>);

#[derive(Default)]
pub(in crate::ui) struct State {
    serial: u64,
    remaining: Option<Owner>,
    panel: Option<Panel>,
    write: Option<Write>,
    #[cfg(test)]
    pub(in crate::ui) requests: Option<mpsc::Sender<Job>>,
}

struct Write {
    owner: Owner,
    snapshot: Weak<Value>,
    started: Instant,
    action: Action,
    checked: u64,
    inbox: Inbox,
    detached: bool,
}

struct Panel {
    owner: Owner,
    snapshot: Weak<Value>,
    step: Step,
}

enum Step {
    Checking(Inbox, Instant),
    Offer(Batch, Option<Action>),
    Error(&'static str),
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum Action {
    Restore,
    Discard,
    Cleanup,
}

impl Action {
    fn verb(self) -> &'static str {
        match self {
            Self::Restore => "restore",
            Self::Discard | Self::Cleanup => "discard",
        }
    }
}

// 白名单按返回状态和文案成对核实，兼容同一版本下两种内核。不能回显未核对的自由文本。
const EXPLANATIONS: &[(&str, &str)] = &[
    ("none", "没有待核查的暂存批次。"),
    (
        "file_only",
        "原位置有文件，没有对应的隔离批次。请核对文件和权限后重新打开，正常暂存由启动流程处理。",
    ),
    ("file_only", "原位置还有无法识别的文件，请核对数据目录。"),
    ("busy", "还有日志等待写入或正在退出，请稍后重新核查。"),
    (
        "unavailable",
        "暂存路径不可读、正被占用或含链接。请核对数据目录和权限后再试。",
    ),
    (
        "damaged",
        "未能核对本库的隔离结构。请先检查数据目录和数据库，未导入或删除任何记录。",
    ),
    ("damaged", "暂存内容无法安全核对，未导入。请检查原件。"),
    (
        "damaged",
        "隔离数据未通过校验，不能恢复。若原位置仍有文件，请先移开并保管，再确认是否仅放弃库内隔离记录。",
    ),
    (
        "consumed",
        "上次暂存已处理，不会再次导入。可清理核对一致的原件及残留标记，不删除已入库日志或后来文件。",
    ),
    (
        "cleared",
        "旧版已清空日志，不再恢复。可确认移除残留的隔离标记及核对一致的原件，后来文件不会被删除。",
    ),
    (
        "cleared",
        "原库历史已清空或代次已变，不再恢复。可确认清理核对一致的残留，后来文件不会被删除。",
    ),
    (
        "different",
        "原位置是另一文件，未导入或改动。要恢复旧批次，请先移开后来文件并重新核查；放弃只会删除旧隔离记录。",
    ),
    (
        "disabled",
        "请求日志已关闭，不会导入。可放弃这批记录，或启用日志后重新核查。",
    ),
    (
        "conflict",
        "有相同编号但内容或归属不同的记录，不会覆盖或合并。可确认放弃这批暂存。",
    ),
    (
        "capacity",
        "剩余位置不足，不会挤掉已有日志。可确认放弃这批暂存。",
    ),
    (
        "ambiguous",
        "清空时原库为空，无法判定是否曾在旧版清空。请核对后选择恢复或放弃这批记录。",
    ),
    (
        "ambiguous",
        "清空时缺少可核对的原库行，无法判定是否曾在旧版清空。恢复可能让旧记录重新出现。",
    ),
    (
        "ambiguous",
        "暂存缺少可核对的原库见证，无法判定是否曾清空。恢复可能让旧记录重新出现。",
    ),
    (
        "ready",
        "已核对内容、归属和余量，可重试恢复。相同记录不会重复入账。",
    ),
];

#[derive(Clone, Copy, PartialEq, Eq)]
enum Original {
    Same,
    Missing,
    Different,
    Untracked,
    Unavailable,
}

impl Original {
    fn label(self) -> &'static str {
        match self {
            Self::Same => "原件与这批记录核对一致",
            Self::Missing => "原位置未找到文件",
            Self::Different => "原位置是另一文件，会保留",
            Self::Untracked => "原件没有同库比对凭据",
            Self::Unavailable => "无法核对原位置",
        }
    }

    fn discard(self) -> &'static str {
        match self {
            Self::Same => "永久放弃这批待恢复记录及核对一致的原件。",
            Self::Missing => "只放弃本机隔离的这批记录，没有原件需要移除。",
            Self::Different => "只放弃旧批次，保留原位置的另一文件。",
            Self::Untracked => "放弃这批暂存，移除本次重新核对通过的暂存文件。",
            Self::Unavailable => "放弃这批暂存；原件状态未核实。",
        }
    }

    fn cleanup(self) -> &'static str {
        match self {
            Self::Same => "移除核对一致的原件和本批残留标记。",
            Self::Missing => "原位置未找到文件，只清理本批残留标记。",
            Self::Different => "只清理旧批次的残留标记，保留原位置的另一文件。",
            Self::Untracked | Self::Unavailable => "清理本批残留标记，只移除重新核对一致的文件。",
        }
    }
}

struct Batch {
    count: u64,
    cleanup: bool,
    file: Original,
    message: &'static str,
    can_restore: bool,
    can_discard: bool,
    revision: String,
}

impl Batch {
    fn parse(mut response: Value) -> Option<Self> {
        if response.as_object()?.len() != 8 || response["version"] != 1 {
            return None;
        }
        let count = response["count"]
            .as_u64()
            .filter(|&n| n <= crate::db::LOG_CAPACITY as u64)?;
        let can_restore = response["canRestore"].as_bool()?;
        let can_discard = response["canDiscard"].as_bool()?;
        let Value::String(revision) = response["revision"].take() else {
            return None;
        };
        if can_restore || can_discard {
            if revision.len() != 64
                || !revision
                    .bytes()
                    .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
            {
                return None;
            }
        } else if !revision.is_empty() {
            return None;
        }
        let state = response["state"].as_str()?;
        let file = match response["fileState"].as_str()? {
            "missing" => Original::Missing,
            "same" => Original::Same,
            "different" => Original::Different,
            "unavailable" => Original::Unavailable,
            "untracked" => Original::Untracked,
            _ => return None,
        };
        // 权限必须来自这一份回执。状态只能收紧权限，不能凭状态猜测允许处理。
        // 普通暂存也可以经内核核查；untracked 不等同于禁止操作。
        let cleanup = matches!(state, "consumed" | "cleared");
        if state.is_empty()
            || state.len() > 48
            || !state
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
            || (can_restore
                && (cleanup
                    || matches!(state, "disabled" | "capacity" | "conflict" | "different")
                    || file == Original::Different))
            || (cleanup && count != 0)
            || (state == "different" && file != Original::Different)
        {
            return None;
        }
        let raw = response["message"].as_str()?;
        if raw.is_empty() || raw.len() > 768 || raw.chars().any(char::is_control) {
            return None;
        }
        // 未知状态也只依照内核返回的两个权限位，不给新状态猜动作或原件归属。
        let message = EXPLANATIONS
            .iter()
            .find_map(|&(name, value)| (state == name && raw == value).then_some(value))
            .unwrap_or(match state {
                "consumed" => "本批已经处理，不会再次导入。",
                "cleared" => "旧版已清空或原库代次已变化，不能恢复。",
                "ambiguous" => "无法确认旧版清空情况。恢复可能使以前清空过的记录重新出现。",
                "different" => "原位置文件已变化。要恢复旧批次，请先移开后来文件并重新核查。",
                _ if can_restore || can_discard => "请核对本批条数与原件状态，再决定是否处理。",
                _ => "当前仅可查看状态，未允许恢复或放弃。",
            });
        Some(Self {
            count,
            cleanup,
            file,
            message,
            can_restore,
            can_discard,
            revision,
        })
    }

    fn permits(&self, action: Action) -> bool {
        match action {
            Action::Restore => self.can_restore,
            Action::Discard => self.can_discard && !self.cleanup,
            Action::Cleanup => self.can_discard && self.cleanup,
        }
    }
}

impl State {
    pub(in crate::ui) fn open(&self) -> bool {
        self.panel.is_some()
    }
    pub(in crate::ui) fn writing(&self) -> bool {
        self.write.is_some()
    }
    pub(in crate::ui) fn active(&self) -> bool {
        self.open() || self.writing()
    }

    pub(in crate::ui) fn leave(&mut self) {
        self.panel = None;
        self.remaining = None;
        if let Some(write) = &mut self.write {
            write.detached = true;
        }
    }
}

fn visible(app: &Studio) -> bool {
    app.page == Page::Proxy
        && app.tab == 5
        && !app.hidden
        && !app.quit
        && !app.launch.demo
        && app.proxy.report.is_none()
        && app.modal.is_none()
        && app.search.is_none()
        && !app.connection.open()
        && !app.exit_confirm
        && !app.tutorial
        && !app.feedback_box.visible
        && !app.appearance.is_open()
        && !app.busy(CLEAR)
        && !awaiting_check(app)
}

fn current(app: &Studio) -> bool {
    visible(app)
        && verified(app)
        && app.cache.get(KEY).is_some_and(|c| c.failure.is_none())
        && app.data(KEY)["pendingRecoveryError"] == true
}

fn request(app: &Studio, method: &'static str, params: Value) -> Inbox {
    let (tx, rx) = mpsc::channel();
    #[cfg(test)]
    if let Some(sink) = &app.log_snapshot.recovery.requests {
        let _ = sink.send((method, PATH, params, tx));
        return rx;
    }
    let core = app.core.clone();
    let ctx = app.ctx.clone();
    tokio::spawn(async move {
        let answer = core.call(method, PATH, params).await;
        let _ = tx.send(answer);
        ctx.request_repaint();
    });
    rx
}

fn check(app: &mut Studio) {
    if !current(app)
        || app.log_snapshot.recovery.writing()
        || app.busy(KEY)
        || !app.ctx.input(|i| i.focused)
    {
        return;
    }
    let step = Step::Checking(request(app, "GET", json!({})), Instant::now());
    app.log_snapshot.recovery.remaining = None;
    app.log_snapshot.recovery.serial += 1;
    app.log_snapshot.recovery.panel = Some(Panel {
        owner: identity(app),
        snapshot: Arc::downgrade(&app.data(KEY)),
        step,
    });
    app.ctx.request_repaint();
}

fn submit(app: &mut Studio, view: Panel) {
    let Step::Offer(batch, Some(action)) = view.step else {
        return;
    };
    if !current(app)
        || app.busy(KEY)
        || app.log_snapshot.recovery.writing()
        || view.owner != identity(app)
        || !view.snapshot.ptr_eq(&Arc::downgrade(&app.data(KEY)))
        || !batch.permits(action)
        || !app
            .ctx
            .input(|i| i.focused && !i.key_pressed(egui::Key::Escape))
    {
        return;
    }
    let mut params = json!({"action":action.verb(),"confirm":true});
    params["revision"] = Value::String(batch.revision);
    app.proxy.reveal_logs = true;
    app.log_snapshot.recovery.write = Some(Write {
        owner: view.owner,
        snapshot: view.snapshot,
        started: Instant::now(),
        action,
        checked: batch.count,
        inbox: request(app, "POST", params),
        detached: false,
    });
    app.ctx.request_repaint();
}

fn failure(error: &crate::Error, otherwise: &'static str) -> &'static str {
    match error.status {
        404 => UNSUPPORTED,
        409 => CHANGED,
        _ => otherwise,
    }
}

fn finish(app: &mut Studio, job: Write, result: Option<Answer>) {
    // 写入完成后只回读普通日志。离页或换号后不在另一个身份下显示本次操作或接回确认。
    let accepted = match result {
        Some(Ok(value))
            if value.as_object().is_some_and(|o| o.len() == 3)
                && value["ok"] == true
                && value["action"] == job.action.verb() =>
        {
            value["pendingRecoveryError"].as_bool().ok_or(UNKNOWN)
        }
        Some(Err(e)) => Err(failure(&e, UNKNOWN)),
        _ => Err(UNKNOWN),
    };
    if accepted.is_ok() || accepted == Err(UNKNOWN) {
        app.log_snapshot.due = true;
    }
    if job.detached || job.owner != identity(app) || !visible(app) {
        return;
    }
    app.proxy.reveal_logs = true;
    match accepted {
        Ok(remaining) => {
            app.log_snapshot.recovery.remaining = remaining.then_some(job.owner);
            // 仍有暂存时只在核查入口提示，不把成功回执当成错误，也不遮住日志。
            if !remaining {
                app.notice(match job.action {
                    Action::Restore => "已恢复这批暂存。",
                    Action::Discard => "已放弃这批暂存，已入库历史未删除。",
                    Action::Cleanup => "已清理本批暂存残留，已入库历史未删除。",
                });
                bind_notice(app);
            }
        }
        Err(message) => {
            app.log_snapshot.recovery.panel = Some(Panel {
                owner: job.owner,
                snapshot: Weak::new(),
                step: Step::Error(message),
            });
        }
    }
    app.ctx.request_repaint();
}

pub(super) fn guard(app: &mut Studio) {
    if let Some(owner) = app.log_snapshot.recovery.remaining
        && (app.hidden
            || app.quit
            || owner != identity(app)
            || app.data(KEY)["pendingRecoveryError"] != true)
    {
        app.log_snapshot.recovery.remaining = None;
    }
    if !app.log_snapshot.recovery.active() {
        return;
    }
    let owner = identity(app);
    let visible = visible(app);
    if let Some(mut write) = app.log_snapshot.recovery.write.take() {
        if !visible || owner != write.owner {
            write.detached = true;
        }
        match write.inbox.try_recv() {
            Ok(done) => finish(app, write, Some(done)),
            Err(mpsc::TryRecvError::Disconnected) => finish(app, write, None),
            Err(mpsc::TryRecvError::Empty) => app.log_snapshot.recovery.write = Some(write),
        }
    }
    let Some(mut view) = app.log_snapshot.recovery.panel.take() else {
        return;
    };
    if !visible || view.owner != owner || !app.ctx.input(|i| i.focused) {
        return;
    }
    if !matches!(view.step, Step::Error(_))
        && (!current(app) || !view.snapshot.ptr_eq(&Arc::downgrade(&app.data(KEY))))
    {
        view.step = Step::Error(CHANGED);
    } else if let Step::Checking(rx, started) = &view.step {
        let left = REVIEW_WINDOW.saturating_sub(started.elapsed());
        // 窗口挂起后首帧收到的迟到回执也不能重新开放确认。
        if left.is_zero() {
            view.step = Step::Error("核查超时。没有提交恢复或放弃，请重新核查。");
        } else {
            match rx.try_recv() {
                Ok(Ok(value)) => {
                    view.step =
                        Batch::parse(value).map_or(Step::Error(INVALID), |v| Step::Offer(v, None))
                }
                Ok(Err(e)) => {
                    view.step = Step::Error(failure(&e, "暂时无法核查这批记录。请稍后重新核查。"))
                }
                Err(mpsc::TryRecvError::Disconnected) => view.step = Step::Error(INVALID),
                Err(mpsc::TryRecvError::Empty) => app.ctx.request_repaint_after(left),
            }
        }
    }
    app.log_snapshot.recovery.panel = Some(view);
}

// 只借用提交时的同一份已核实快照。失焦、换代或等待过久后不再展示，不改变在途写入。
pub(in crate::ui) fn waiting(app: &mut Studio, ui: &mut Ui) -> Option<(Arc<Value>, String)> {
    let data = app.data(KEY);
    let owner = identity(app);
    let eligible =
        current(app) && !app.busy(KEY) && !app.log_snapshot.due && ui.input(|i| i.focused);
    let job = app.log_snapshot.recovery.write.as_mut()?;
    let left = REVIEW_WINDOW.saturating_sub(job.started.elapsed());
    let show = eligible
        && !job.detached
        && job.owner == owner
        && !left.is_zero()
        && job.snapshot.ptr_eq(&Arc::downgrade(&data));
    if show {
        ui.ctx().request_repaint_after(left);
        // 只用用户确认时的核对数，不把它当成已新增记录数。清理残留没有待导入条数。
        let progress = match job.action {
            Action::Cleanup => "正在清理暂存残留".to_owned(),
            action => {
                let verb = if action == Action::Restore {
                    "恢复"
                } else {
                    "放弃"
                };
                if job.checked > 0 {
                    format!("正在{verb}暂存（本批 {} 条）", job.checked)
                } else {
                    format!("正在{verb}本批暂存")
                }
            }
        };
        return Some((data, progress));
    }
    job.snapshot = Weak::new();
    ui.horizontal_wrapped(|ui| {
        ui.add(egui::Spinner::new().size(16.));
        ui.add(Label::new("正在更新本机暂存状态，请稍候…").selectable(false));
        ui.add(
            Label::new(
                RichText::new("已隐藏旧日志，处理后重新读取")
                    .size(13.)
                    .color(palette(ui).secondary()),
            )
            .selectable(false),
        );
    });
    None
}

// 不复用可展开的日志卡片，也不复制行。只排版当前页的时间、固定状态和耗时。
pub(in crate::ui) fn previous(
    ui: &mut Ui,
    progress: &str,
    scope: &str,
    matched: usize,
    rows: &[&Value],
) {
    let p = palette(ui);
    quiet_group(ui, |ui| {
        ui.spacing_mut().interact_size.y = 19.;
        ui.spacing_mut().item_spacing.y = 5.;
        ui.horizontal_wrapped(|ui| {
            ui.add(egui::Spinner::new().size(16.));
            ui.add(
                Label::new(RichText::new(progress).font(heading(13.5)).color(p.text))
                    .selectable(false),
            );
            let note = format!("上次快照 · {scope} {matched} 条 / 本页 {} 条", rows.len());
            ui.add(
                Label::new(RichText::new(note).size(13.).color(p.secondary())).selectable(false),
            );
            chip(ui, "本页只读", p.muted);
        });
        if rows.is_empty() {
            return;
        }
        let cell = |ui: &mut Ui, text: &str, color| {
            ui.add(
                Label::new(RichText::new(text).monospace().size(13.).color(color))
                    .selectable(false),
            );
        };
        egui::Grid::new("暂存处理前的只读记录")
            .spacing(vec2(18., 4.))
            .show(ui, |ui| {
                for label in ["本机时间", "结果", "总耗时"] {
                    cell(ui, label, p.muted);
                }
                ui.end_row();
                for row in rows {
                    let time = DateTime::parse_from_rfc3339(s(row, "createdAt"))
                        .map(|t| t.with_timezone(&Local).format("%m-%d %H:%M:%S").to_string())
                        .unwrap_or_else(|_| "—".into());
                    let (label, _) = proxy::status(row);
                    let result = usage::counter(&row["statusCode"])
                        .filter(|n| {
                            (100..=599).contains(n) && label != usage::Outcome::Unknown.label()
                        })
                        .map_or_else(|| label.to_string(), |n| format!("{n} · {label}"));
                    cell(ui, &time, p.secondary());
                    cell(ui, &result, p.text);
                    let duration = usage::counter(&row["latencyMs"])
                        .map_or_else(|| "—".into(), |_| proxy::elapsed(&row["latencyMs"]));
                    cell(ui, &duration, p.text);
                    ui.end_row();
                }
            });
    });
}

// 两个阶段共用一个弹层。第一次只查看影响范围，第二次才可提交，取消直接销毁本次核查。
#[derive(Default)]
enum Intent {
    #[default]
    None,
    Check,
    Choose(Action),
    Submit,
}

fn details(ui: &mut Ui, batch: &Batch, action: Option<Action>, intent: &mut Intent) {
    let p = palette(ui);
    ui.horizontal_wrapped(|ui| {
        if batch.cleanup {
            ui.strong("仅剩收尾 · 不代表历史为空");
        } else if batch.count > 0 {
            ui.strong(format!("可核对 {} 条", batch.count));
        } else {
            hint(ui, "暂无可核实的条数");
        }
        chip(ui, batch.file.label(), p.secondary());
    });
    match action {
        None => {
            ui.label(batch.message);
            if batch.can_restore {
                ui.add_space(3.);
                if button(ui, "恢复这批暂存").clicked() {
                    *intent = Intent::Choose(Action::Restore);
                }
                hint(ui, "整批核对，不覆盖历史。可核对条数不等于新增条数。");
            }
            if batch.can_discard {
                ui.separator();
                let (decision, label, warning) = if batch.cleanup {
                    (Action::Cleanup, "清理残留", batch.file.cleanup())
                } else {
                    (
                        Action::Discard,
                        "放弃这批暂存",
                        "不可撤销 · 只处理这批暂存，不清空历史",
                    )
                };
                ui.label(RichText::new(warning).size(12.5).color(p.warn));
                if danger(ui, label).clicked() {
                    *intent = Intent::Choose(decision);
                }
            }
        }
        Some(Action::Restore) => {
            let scope = match batch.file {
                Original::Same => "整批恢复到本机，并移除核对一致的原件。",
                Original::Missing => "从本机隔离记录恢复这批日志，无需原件。",
                Original::Untracked => "重新核对这份暂存文件，整批恢复后移除对应文件。",
                Original::Different | Original::Unavailable => {
                    "整批恢复到本机，仅移除核对一致的原件。"
                }
            };
            ui.label(scope);
            hint(ui, "不覆盖已有历史，相同记录不重复计入。");
            ui.colored_label(p.warn, "若以前在旧版清空过，恢复可能使旧记录重新出现。");
        }
        Some(Action::Discard) => {
            ui.label(batch.file.discard());
            ui.colored_label(p.bad, "放弃不可撤销，不删除已入库历史。");
        }
        Some(Action::Cleanup) => {
            ui.label(batch.file.cleanup());
            ui.colored_label(p.warn, "清理不可撤销，不会再次导入，也不删除已入库历史。");
        }
    }
}

fn dialog(app: &mut Studio, ui: &Ui) {
    let Some(mut view) = app.log_snapshot.recovery.panel.take() else {
        return;
    };
    let serial = app.log_snapshot.recovery.serial;
    let mut intent = Intent::None;
    let mut close = false;
    let waiting = app.busy(KEY);
    let available = current(app);
    let screen = ui.ctx().content_rect();
    let selected = match &view.step {
        Step::Offer(_, action) => *action,
        _ => None,
    };
    let title = match selected {
        Some(Action::Restore) => "恢复这批暂存？",
        Some(Action::Discard) => "放弃这批暂存？",
        Some(Action::Cleanup) => "清理暂存残留？",
        None => "核查本机暂存",
    };
    let frame = Frame::popup(ui.style())
        .inner_margin(Margin::symmetric(18, 14))
        .corner_radius(14);
    let modal = egui::Modal::new(Id::new(("暂存核查", serial)))
        .frame(frame)
        .show(ui.ctx(), |ui| {
            ui.set_width((screen.width() - 78.).clamp(240., 480.));
            let p = palette(ui);
            ui.horizontal_wrapped(|ui| {
                section(ui, title);
                chip(ui, "仅本机", p.muted);
            });
            ScrollArea::vertical()
                .id_salt(("核查内容", selected))
                .max_height((screen.height() - 184.).max(88.))
                .show(ui, |ui| match &view.step {
                    Step::Checking(..) => {
                        ui.horizontal(|ui| {
                            ui.spinner();
                            hint(ui, "正在核对本机暂存，不修改日志…");
                        });
                    }
                    Step::Error(message) => {
                        ui.colored_label(p.warn, *message);
                        if !available && *message != UNSUPPORTED {
                            hint(ui, "关闭后查看本机日志的最新状态。");
                        }
                    }
                    Step::Offer(batch, action) => {
                        details(ui, batch, *action, &mut intent);
                        if action.is_some() && waiting {
                            hint(ui, "正在核对日志是否变化，请稍候。");
                        }
                    }
                });
            ui.separator();
            ui.horizontal(|ui| {
                let cancel = selected.is_some() || matches!(view.step, Step::Checking(..));
                close = button(ui, if cancel { "取消" } else { "关闭" }).clicked();
                right(ui, |ui| {
                    if let Some(action) = selected {
                        let clicked = ui
                            .push_id(action, |ui| {
                                ui.add_enabled_ui(available && !waiting, |ui| match action {
                                    Action::Restore => primary(ui, "确认恢复"),
                                    Action::Discard => danger(ui, "确认放弃"),
                                    Action::Cleanup => danger(ui, "确认清理"),
                                })
                                .inner
                                .clicked()
                            })
                            .inner;
                        if clicked {
                            intent = Intent::Submit;
                        }
                    } else if available
                        && !waiting
                        && !matches!(view.step, Step::Checking(..) | Step::Error(UNSUPPORTED))
                        && button(ui, "重新核查").clicked()
                    {
                        intent = Intent::Check;
                    }
                });
            });
        });
    if close || modal.should_close() || ui.input(|i| !i.focused || i.key_pressed(egui::Key::Escape))
    {
        return;
    }
    match intent {
        Intent::Check => {
            check(app);
            return;
        }
        Intent::Choose(action) => {
            if let Step::Offer(batch, choice) = &mut view.step
                && batch.permits(action)
            {
                *choice = Some(action);
            }
        }
        Intent::Submit => {
            submit(app, view);
            return;
        }
        Intent::None => {}
    }
    app.log_snapshot.recovery.panel = Some(view);
}

pub(in crate::ui) fn show(app: &mut Studio, ui: &mut Ui, data: &Value) {
    if data["pendingRecoveryError"] == true {
        let available = current(app) && !app.busy(KEY) && !app.log_snapshot.recovery.active();
        quiet_group(ui, |ui| {
            ui.horizontal_wrapped(|ui| {
                let p = palette(ui);
                let (message, color) = if app.log_snapshot.recovery.remaining.is_some() {
                    ("本次处理已生效，仍有暂存需要核查", p.text)
                } else {
                    ("暂存日志未能完整恢复或收尾", p.warn)
                };
                ui.label(RichText::new(message).size(13.).color(color));
                if ui
                    .add_enabled_ui(available, |ui| button(ui, "核查暂存"))
                    .inner
                    .clicked()
                {
                    check(app);
                }
                hint(
                    ui,
                    if app.launch.demo {
                        "演示模式不读取本机暂存"
                    } else if app.busy(KEY) {
                        "正在更新本机日志"
                    } else if !available && !app.log_snapshot.recovery.active() {
                        "请先刷新本机请求日志"
                    } else {
                        "只读取状态，不会自动处理"
                    },
                );
            })
        });
    }
    dialog(app, ui);
}
