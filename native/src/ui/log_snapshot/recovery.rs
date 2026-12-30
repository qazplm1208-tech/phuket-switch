//! 只由本机请求日志页发起。核查和确认使用独立的一次性回执通道，不进入普通请求缓存。
use super::*;

const PATH: &str = "/api/desktop/logs/recovery";
const REVIEW_WINDOW: Duration = Duration::from_secs(20);
const CHANGED: &str = "暂存或本机日志已变化，原核查结果已失效。请重新核查。";
const INCOMPATIBLE: &str = "核查请求不兼容或格式无效。";
const UNSUPPORTED: &str = "当前内核不支持这个核查版本。请更新 Phuket Switch 后重试。";
const NO_ENTRY: &str = "当前内核没有暂存核查入口。请更新 Phuket Switch 后重试。";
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
    receipt: Option<Receipt>,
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
    label: Option<&'static str>,
    inbox: Inbox,
    detached: bool,
}

// 代号只能来自刚刚确认的固定白名单。日期、余项和确认材料都不进入回执。
struct Receipt {
    owner: Owner,
    snapshot: Weak<Value>,
    label: &'static str,
    expires: Instant,
    read: Option<u64>,
}

impl Receipt {
    fn valid(&self, app: &Studio) -> bool {
        current(app)
            && app.ctx.input(|i| i.focused)
            && self.owner == identity(app)
            && self.snapshot.ptr_eq(&Arc::downgrade(&app.data(KEY)))
            && Instant::now() < self.expires
            && self.read.is_none_or(|n| {
                !app.log_snapshot.due && app.cache.get(KEY).is_some_and(|c| c.generation == n)
            })
    }
}

struct Panel {
    owner: Owner,
    snapshot: Weak<Value>,
    step: Step,
}

enum Step {
    Checking(Inbox, Instant),
    Offer(Review, Option<Action>),
    Error(&'static str),
    ReadProtocol(&'static str),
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
    clear_uncertain: bool,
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
        // 与内核核查结果取交集。状态不认识或任一权限矛盾，整份作废，不沿用旧批次。
        // 普通暂存经核对后也能处理；没有同库比对凭据不等于原件不可读。
        let readable = matches!(
            file,
            Original::Same | Original::Missing | Original::Untracked
        );
        let compatible = match state {
            "ready" | "ambiguous" => count > 0 && readable,
            "disabled" | "capacity" | "conflict" => !can_restore && count > 0 && readable,
            "different" => !can_restore && count > 0 && file == Original::Different,
            "consumed" | "cleared" => !can_restore && count == 0 && file != Original::Unavailable,
            "damaged" => !can_restore && count == 0 && (!can_discard || file == Original::Missing),
            "none" | "busy" | "file_only" | "unavailable" => {
                count == 0 && !can_restore && !can_discard
            }
            _ => false,
        };
        if !compatible {
            return None;
        }
        let raw = response["message"].as_str()?;
        if raw.is_empty() || raw.len() > 768 || raw.chars().any(char::is_control) {
            return None;
        }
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
            cleanup: matches!(state, "consumed" | "cleared"),
            clear_uncertain: state == "ambiguous",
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

// v2 只为这一份核查附上可见提示。批次权限和确认材料仍由原八字段解析器接管。
struct Review {
    batch: Batch,
    display: Option<BatchHint>,
}

struct BatchHint {
    label: &'static str,
    other: u64,
    days: Option<[chrono::NaiveDate; 2]>,
}

impl BatchHint {
    fn parse(value: &Value) -> Option<Self> {
        let fields = value.as_object()?;
        if fields.len() != 3 {
            return None;
        }
        let other = fields.get("otherItems")?.as_u64().filter(|&n| n <= 5)?;
        let label = match fields.get("slot")?.as_str()? {
            "main" if other > 0 => "主批",
            "extraA" => "附加 A",
            "extraB" => "附加 B",
            _ => return None,
        };
        let day = |v: &Value| {
            let text = v.as_str()?;
            if text.len() != 10 || text.starts_with("0000") {
                return None;
            }
            let date = chrono::NaiveDate::parse_from_str(text, "%Y-%m-%d").ok()?;
            (date.to_string() == text).then_some(date)
        };
        let days = match fields.get("days")? {
            Value::Null => None,
            Value::Array(pair) if pair.len() == 2 => {
                let (start, end) = (day(&pair[0])?, day(&pair[1])?);
                if start > end {
                    return None;
                }
                Some([start, end])
            }
            _ => return None,
        };
        Some(Self { label, other, days })
    }
}

impl Review {
    fn parse(mut response: Value) -> Option<Self> {
        let fields = response.as_object_mut()?;
        if fields.len() != 3 || fields.get("version")?.as_u64() != Some(2) {
            return None;
        }
        let review = fields.remove("review")?;
        let state = review["state"].as_str()?;
        let display = match fields.get("display")? {
            Value::Null => None,
            _ if matches!(state, "none" | "busy") => return None,
            value => Some(BatchHint::parse(value)?),
        };
        let incomplete = matches!(state, "damaged" | "unavailable");
        let batch = Batch::parse(review)?;
        if display.as_ref().is_some_and(|hint| hint.days.is_some())
            && (incomplete || batch.cleanup || batch.count == 0)
        {
            return None;
        }
        Some(Self { batch, display })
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
        self.receipt = None;
        if let Some(write) = &mut self.write {
            write.detached = true;
            write.label = None;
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
    let step = Step::Checking(request(app, "GET", json!({"version":2})), Instant::now());
    app.log_snapshot.recovery.remaining = None;
    app.log_snapshot.recovery.receipt = None;
    app.log_snapshot.recovery.serial += 1;
    app.log_snapshot.recovery.panel = Some(Panel {
        owner: identity(app),
        snapshot: Arc::downgrade(&app.data(KEY)),
        step,
    });
    app.ctx.request_repaint();
}

fn submit(app: &mut Studio, view: Panel) {
    let Step::Offer(Review { batch, display }, Some(action)) = view.step else {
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
        label: display.map(|d| d.label),
        inbox: request(app, "POST", params),
        detached: false,
    });
    app.ctx.request_repaint();
}

fn failure(error: &crate::Error, otherwise: &'static str) -> &'static str {
    // 旧内核拒绝新字段和新版参数错误都可能返回 INVALID_REQUEST，不能据此推断版本。
    match (error.status, error.code.as_str()) {
        (400, "INVALID_REQUEST") => INCOMPATIBLE,
        (400, "UNSUPPORTED_RECOVERY_VERSION") => UNSUPPORTED,
        (404, _) => NO_ENTRY,
        (409, _) => CHANGED,
        _ => otherwise,
    }
}

fn finish(app: &mut Studio, job: Write, result: Option<Answer>) {
    // 写入完成后只回读普通日志。离页或换号后不在另一个身份下显示本次操作或接回确认。
    // 只改变展示，不凭状态码跳过原有的结果核对。只有这两个错误码由写入前的检查返回。
    let denied = match &result {
        Some(Err(e)) if e.status == 403 => Some(match e.code.as_str() {
            "CONFIRM_REQUIRED" => "本次操作缺少明确确认，当前未获授权。请重新核查后再确认。",
            "REVIEW_REQUIRED" => "当前核查结果未授权这次操作。请重新核查后再确认。",
            _ => "操作返回 403，处理结果尚未核实。请先重新核查，不要重复提交。",
        }),
        _ => None,
    };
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
            app.log_snapshot.recovery.receipt = job.label.map(|label| Receipt {
                owner: job.owner,
                snapshot: job.snapshot,
                label,
                expires: (Instant::now() + Duration::from_secs(3)).min(job.started + REVIEW_WINDOW),
                read: None,
            });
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
                step: Step::Error(denied.unwrap_or(message)),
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
    if let Some(mut receipt) = app.log_snapshot.recovery.receipt.take()
        && receipt.valid(app)
    {
        // 只认写回后原有的那次列表核对。换快照或再次刷新，立即丢弃代号。
        if receipt.read.is_none() && app.busy(KEY) {
            receipt.read = app.cache.get(KEY).map(|c| c.generation);
        }
        app.ctx
            .request_repaint_after(receipt.expires.saturating_duration_since(Instant::now()));
        app.log_snapshot.recovery.receipt = Some(receipt);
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
        // 同一帧先检查资格再收回执，不能靠上一帧仍可见就带回旧代号。
        if write.detached || !can_show_write(app, &write) {
            write.label = None;
            write.snapshot = Weak::new();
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
    if !matches!(view.step, Step::Error(_) | Step::ReadProtocol(_))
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
                // 旧内核会拒绝新参数，也可能只回旧版八字段。两种情况都不重发空对象。
                Ok(Ok(value)) if value["version"].as_u64() == Some(1) => {
                    view.step = Step::Error(UNSUPPORTED)
                }
                Ok(Ok(value)) => {
                    view.step =
                        Review::parse(value).map_or(Step::Error(INVALID), |v| Step::Offer(v, None))
                }
                Ok(Err(e)) => {
                    let message = failure(&e, "暂时无法核查这批记录。请稍后重新核查。");
                    view.step = if e.status == 400 {
                        Step::ReadProtocol(message)
                    } else {
                        Step::Error(message)
                    };
                }
                Err(mpsc::TryRecvError::Disconnected) => view.step = Step::Error(INVALID),
                Err(mpsc::TryRecvError::Empty) => app.ctx.request_repaint_after(left),
            }
        }
    }
    app.log_snapshot.recovery.panel = Some(view);
}

fn can_show_write(app: &Studio, job: &Write) -> bool {
    current(app)
        && !app.busy(KEY)
        && !app.log_snapshot.due
        && app.ctx.input(|i| i.focused)
        && job.owner == identity(app)
        && job.started.elapsed() < REVIEW_WINDOW
        && job.snapshot.ptr_eq(&Arc::downgrade(&app.data(KEY)))
}

// 只借用提交时的同一份已核实快照。失焦、换代或等待过久后不再展示，不改变在途写入。
pub(in crate::ui) fn waiting(app: &mut Studio, ui: &mut Ui) -> Option<(Arc<Value>, String)> {
    let job = app.log_snapshot.recovery.write.as_ref()?;
    let show = !job.detached && can_show_write(app, job);
    let job = app.log_snapshot.recovery.write.as_mut()?;
    let left = REVIEW_WINDOW.saturating_sub(job.started.elapsed());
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
        let progress = match job.label {
            Some(label) => format!("{label} · {progress}"),
            None => progress,
        };
        return Some((app.data(KEY), progress));
    }
    job.label = None;
    job.snapshot = Weak::new();
    ui.horizontal_wrapped(|ui| {
        ui.add(egui::Spinner::new().size(16.));
        ui.add(Label::new("正在更新本机暂存状态，等待结果时请勿重复提交。").selectable(false));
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

// 只解释回执中的清空不确定性，不按消息、代号或日期推断哪些记录能恢复。
const MIXED_RESTORE: &str = "整批可能含清空前记录，不能只恢复新记录。";

fn mixed_restore_notice(ui: &mut Ui, exit: &str) {
    ui.colored_label(palette(ui).warn, MIXED_RESTORE);
    ui.label(format!(
        "无法确定哪些记录在清空前写入。\n若在旧版或另一个窗口清空过，拿不准请点「{exit}」保留暂存。"
    ));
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
            if batch.can_restore && batch.clear_uncertain {
                // 只收紧这份摘要的行间距，给警示留一行，不挤走下方的操作。
                ui.spacing_mut().item_spacing.y = 4.;
                mixed_restore_notice(ui, "关闭");
            } else if batch.clear_uncertain {
                ui.label("无法确定哪些记录在清空前写入。本次核查不允许恢复。\n拿不准请点「关闭」保留暂存。");
            } else {
                ui.label(batch.message);
            }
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
                        if batch.clear_uncertain {
                            "确认后永久放弃这批暂存，不清空历史。"
                        } else {
                            "不可撤销 · 只处理这批暂存，不清空历史"
                        },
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
            if batch.clear_uncertain {
                mixed_restore_notice(ui, "取消");
            } else {
                ui.colored_label(p.warn, "若以前在旧版清空过，恢复可能使旧记录重新出现。");
            }
        }
        Some(Action::Discard) => {
            ui.label(batch.file.discard());
            let warning = if batch.clear_uncertain {
                "取消会保留暂存。放弃不可撤销，不删除已入库历史。"
            } else {
                "放弃不可撤销，不删除已入库历史。"
            };
            ui.colored_label(p.bad, warning);
        }
        Some(Action::Cleanup) => {
            ui.label(batch.file.cleanup());
            ui.colored_label(p.warn, "清理不可撤销，不会再次导入，也不删除已入库历史。");
        }
    }
}

// 摘要和确认共用这段不可编辑的提示。代号不参与路由，日期不按本机时区换算。
fn batch_header(ui: &mut Ui, title: &str, display: Option<&BatchHint>, waiting: bool) -> f32 {
    let p = palette(ui);
    let start = ui.cursor().top();
    ui.horizontal_wrapped(|ui| {
        section(ui, title);
        if let Some(info) = display.filter(|_| !waiting) {
            chip(ui, info.label, p.accent);
            if info.other != 0 {
                let text = format!("另有 {} 项待核查", info.other);
                ui.add(
                    Label::new(RichText::new(text).size(13.).color(p.secondary()))
                        .selectable(false),
                );
            }
        }
        chip(ui, "仅本机", p.muted);
    });
    let Some(info) = display else {
        return 0.;
    };
    ui.scope(|ui| {
        ui.spacing_mut().item_spacing.y = 3.;
        ui.spacing_mut().interact_size.y = 18.;
        if let Some([from, to]) = info.days {
            // 普通日志刷新期间不展示旧提示；保持行数，确认键不会因轮询上下移动。
            let text = if waiting {
                "正在核对日志是否变化…".to_owned()
            } else if from == to {
                format!("记录日期（UTC）  {from}")
            } else {
                format!("记录日期（UTC）  {from} 至 {to}")
            };
            ui.add(
                Label::new(RichText::new(text).size(13.).color(p.text))
                    .selectable(false)
                    .wrap(),
            );
        }
        let note = if waiting {
            "正在刷新本机日志，已暂时隐藏批次提示。"
        } else if info.other == 0 {
            "代号只用于区分批次，不表示时间先后。"
        } else {
            "代号不表示时间先后。待核项数不是日志条数或可恢复批数。"
        };
        ui.add(
            Label::new(RichText::new(note).size(12.5).color(p.secondary()))
                .selectable(false)
                .wrap(),
        );
    });
    (ui.cursor().top() - start - ui.spacing().interact_size.y - ui.spacing().item_spacing.y).max(0.)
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
    let incompatible = matches!(
        view.step,
        Step::Error(INCOMPATIBLE | UNSUPPORTED | NO_ENTRY)
            | Step::ReadProtocol(INCOMPATIBLE | UNSUPPORTED)
    );
    let screen = ui.ctx().content_rect();
    let (selected, display) = match &view.step {
        Step::Offer(review, action) => (*action, review.display.as_ref()),
        _ => (None, None),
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
            let extra = batch_header(ui, title, display, waiting);
            ScrollArea::vertical()
                .id_salt(("核查内容", selected))
                .max_height((screen.height() - 184. - extra).max(88.))
                .show(ui, |ui| match &view.step {
                    Step::Checking(..) => {
                        ui.horizontal(|ui| {
                            ui.spinner();
                            hint(ui, "正在核对本机暂存，不修改日志…");
                        });
                    }
                    Step::Error(message) | Step::ReadProtocol(message) => {
                        ui.colored_label(p.warn, *message);
                        if matches!(view.step, Step::ReadProtocol(_)) {
                            hint(
                                ui,
                                "本次核查只读取暂存状态。请核对客户端与内核版本是否配套。",
                            );
                        }
                        if !available && !incompatible {
                            hint(ui, "关闭后查看本机日志的最新状态。");
                        }
                    }
                    Step::Offer(review, action) => {
                        if waiting && review.display.is_some() {
                            ui.disable();
                        }
                        details(ui, &review.batch, *action, &mut intent);
                        if action.is_some() && waiting && review.display.is_none() {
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
                        && !incompatible
                        && !matches!(view.step, Step::Checking(..))
                        && button(ui, "重新核查").clicked()
                    {
                        intent = Intent::Check;
                    }
                });
            });
        });
    let leaving = close
        || modal.should_close()
        || ui.input(|i| !i.focused || i.key_pressed(egui::Key::Escape));
    if display.is_some() && (leaving || matches!(intent, Intent::Check | Intent::Submit)) {
        ui.ctx().request_discard("离开核查时立即撤下本批提示");
    }
    if leaving {
        return;
    }
    match intent {
        Intent::Check => {
            check(app);
            return;
        }
        Intent::Choose(action) => {
            if let Step::Offer(review, choice) = &mut view.step
                && review.batch.permits(action)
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
                // 短代号放在按钮之后，出现或到期时不移动“核查暂存”的落点。
                if let Some(receipt) = app.log_snapshot.recovery.receipt.as_ref().filter(|r| {
                    available
                        && app.log_snapshot.recovery.remaining.is_some()
                        && r.read.is_some()
                        && r.valid(app)
                }) {
                    let text = format!("刚处理：{} · 核查只读", receipt.label);
                    ui.add(
                        Label::new(RichText::new(text).size(13.).color(p.secondary()))
                            .selectable(false),
                    );
                    return;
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

#[cfg(test)]
mod tests {
    use super::*;

    fn original() -> Value {
        json!({"version":1,"state":"ready","fileState":"same","count":3,
               "canRestore":true,"canDiscard":true,"revision":"b".repeat(64),"message":"核查样本"})
    }

    #[test]
    fn the_original_eight_fields_are_still_checked_separately() {
        let old = original();
        assert_eq!(old.as_object().unwrap().len(), 8);
        assert!(Batch::parse(old.clone()).is_some());
        assert!(Review::parse(old.clone()).is_none());
        for key in old.as_object().unwrap().keys() {
            let mut v = old.clone();
            v.as_object_mut().unwrap().remove(key);
            assert!(Batch::parse(v).is_none());
        }
        for (key, bad) in [
            ("version", json!(2)),
            ("revision", json!("短标记")),
            ("count", json!(-1)),
            ("canDiscard", json!(1)),
            ("display", Value::Null),
        ] {
            let mut v = old.clone();
            v[key] = bad;
            assert!(Batch::parse(v.clone()).is_none());
            assert!(Review::parse(json!({"version":2,"review":v,"display":null})).is_none());
        }
    }

    #[test]
    fn status_and_permissions_must_agree_before_a_receipt_can_authorize_writes() {
        // 两层回执都只认本批状态，不接受跨状态的处理权限。
        for (state, file, count, restore, discard) in [
            ("ready", "same", 3, true, true),
            ("ambiguous", "untracked", 1, true, true),
            ("consumed", "different", 0, false, true),
            ("cleared", "missing", 0, false, true),
            ("different", "different", 1, false, true),
            ("conflict", "same", 1, false, true),
            ("disabled", "untracked", 1, false, true),
            ("capacity", "missing", 1, false, true),
            ("damaged", "missing", 0, false, true),
            ("damaged", "same", 0, false, false),
            ("file_only", "untracked", 0, false, false),
            ("busy", "same", 0, false, false),
            ("unavailable", "unavailable", 0, false, false),
            ("none", "missing", 0, false, false),
            ("qa_future", "same", 3, false, false),
            ("READY", "same", 3, false, false),
            ("ready", "unavailable", 3, false, false),
            ("ambiguous", "missing", 0, false, false),
        ] {
            for (r, d) in [(false, false), (false, true), (true, false), (true, true)] {
                let mut v = original();
                v["state"] = json!(state);
                v["fileState"] = json!(file);
                v["count"] = json!(count);
                v["canRestore"] = json!(r);
                v["canDiscard"] = json!(d);
                if !r && !d {
                    v["revision"] = json!("");
                }
                let inner = Batch::parse(v.clone());
                let outer = Review::parse(json!({"version":2,"review":v,"display":null}));
                assert_eq!(inner.is_some(), outer.is_some(), "{state}");
                if r || d {
                    let valid = (!r || restore) && (!d || discard);
                    assert_eq!(inner.is_some(), valid, "{state}/{file} 恢复={r} 放弃={d}");
                }
                if let Some(b) = inner {
                    let cleanup = matches!(state, "consumed" | "cleared");
                    assert_eq!(b.permits(Action::Restore), r && restore);
                    assert_eq!(b.permits(Action::Discard), d && discard && !cleanup);
                    assert_eq!(b.permits(Action::Cleanup), d && discard && cleanup);
                }
            }
        }
    }

    #[test]
    fn hints_accept_only_exact_versions_slots_counts_and_calendar_days() {
        let display = json!({"slot":"extraA","otherItems":1,"days":["2024-02-29","2026-01-01"]});
        let valid = json!({"version":2,"review":original(),"display":display});
        assert!(Review::parse(valid.clone()).is_some());
        for path in ["version", "review", "display", "slot", "days", "otherItems"] {
            let mut v = valid.clone();
            let target = if matches!(path, "version" | "review" | "display") {
                &mut v
            } else {
                &mut v["display"]
            };
            target.as_object_mut().unwrap().remove(path);
            assert!(Review::parse(v).is_none());
        }
        for invalid in [json!(1), json!(2.0), json!("2"), json!(3), Value::Null] {
            let mut v = valid.clone();
            v["version"] = invalid;
            assert!(Review::parse(v).is_none());
        }
        for key in ["slot", "otherItems", "days"] {
            let mut v = valid.clone();
            v[key] = v["display"][key].take();
            assert!(Review::parse(v).is_none());
        }
        for slot in ["main", "extraA", "extraB"] {
            for n in 0..=5 {
                let v = json!({"version":2,"review":original(),"display":{"slot":slot,"otherItems":n,"days":null}});
                assert_eq!(Review::parse(v).is_some(), slot != "main" || n > 0);
            }
        }
        for bad in [
            json!(-1),
            json!(6),
            json!(2.0),
            json!("1"),
            json!(true),
            Value::Null,
        ] {
            let mut v = display.clone();
            v["otherItems"] = bad;
            assert!(BatchHint::parse(&v).is_none());
        }
        for bad in ["extraC", "extraa", "extraA ", "主批", "1", ""] {
            let mut v = display.clone();
            v["slot"] = json!(bad);
            assert!(BatchHint::parse(&v).is_none());
        }
        for bad in [
            json!([]),
            json!(["2026-12-30"]),
            json!([null, "2026-12-30"]),
            json!(["2026-12-29", "2026-12-30", "2026-12-31"]),
            json!(["2026-12-30", "2026-12-29"]),
            json!(["2026-02-29", "2026-12-31"]),
            json!(["0000-02-01", "2026-12-30"]),
            json!(["2026-1-01", "2026-12-30"]),
            json!(["2026-12-28T00:00:00Z", "2026-12-30"]),
            json!(["2026-04-31", "2026-12-30"]),
            json!(["2026-01-01", "2026-12-30 "]),
            json!("2026-12-30"),
        ] {
            let mut v = display.clone();
            v["days"] = bad;
            assert!(BatchHint::parse(&v).is_none());
        }
        for state in [
            "none",
            "busy",
            "consumed",
            "cleared",
            "damaged",
            "unavailable",
        ] {
            let mut v = valid.clone();
            v["review"]["state"] = json!(state);
            v["review"]["canRestore"] = json!(false);
            v["review"]["count"] = json!(0);
            assert!(Review::parse(v).is_none());
        }
    }
}
