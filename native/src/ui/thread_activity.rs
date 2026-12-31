//! 与页面数据分离：只保存排他锁、当前线路的临时指纹和两分钟内的固定提示。
//! 不保存会话编号、标题、正文、搜索词、选择票据、错误原文或可复制的链接。
use super::*;
use std::hash::{DefaultHasher, Hash, Hasher};

pub(super) const LIST: &str = "对话列表";
pub(super) const FORK: &str = "接续对话";
pub(super) const TEXT: &str = "文字预览";
const TTL: Duration = Duration::from_secs(120);

#[derive(Clone, Copy)]
enum Outcome {
    Done { existing: bool, notes: u8 },
    Uncertain,
    Busy,
    Unverified,
    Failed,
}

// 只映射客户端认识的提示。尤其不能在没有保留链接时提示复制“下方链接”。
const NOTES: [(&str, &str); 6] = [
    (
        "旧分支已不含所选末轮",
        "旧分支已不含所选末轮，已从原对话另建分支。旧分支保留不变。",
    ),
    (
        "本地索引未保存",
        "本地索引未保存。请先在 Codex 最近对话中找到并保留该分支，不要重复创建。",
    ),
    ("未能设置标题", "已创建，但未能设置标题。"),
    ("手动选择项目", "请在 Codex 手动选择项目。"),
    (
        "原对话刚有新内容",
        "原对话刚有新内容，本次只接续到已确认的轮次。",
    ),
    ("请核对原对话的最新一轮", "请核对原对话的最新一轮。"),
];

impl Outcome {
    fn from_reply(done: &crate::Result<Value>) -> Self {
        match done {
            Ok(value) if !s(value, "id").is_empty() => {
                let warning = s(value, "warning");
                let mut notes = 0;
                for (i, (pattern, _)) in NOTES.iter().enumerate() {
                    if warning.contains(pattern) {
                        notes |= 1 << i;
                    }
                }
                if notes == 0 && !warning.is_empty() {
                    notes = 1 << 7;
                }
                Self::Done {
                    existing: value["existing"] == true,
                    notes,
                }
            }
            Ok(_) => Self::Uncertain,
            Err(err) if err.message.contains("旧分支仍在运行") => Self::Busy,
            Err(err) if err.message.contains("无法核实旧分支") => Self::Unverified,
            Err(err)
                if ["未确认", "超时", "中断", "断开"]
                    .iter()
                    .any(|word| err.message.contains(word)) =>
            {
                Self::Uncertain
            }
            Err(_) => Self::Failed,
        }
    }

    fn message(self) -> String {
        match self {
            Self::Done { existing, notes } => {
                let mut text = if existing {
                    "已找到原先的接续分支。"
                } else {
                    "已创建接续分支。"
                }
                .to_owned();
                for (i, (_, note)) in NOTES.iter().enumerate() {
                    if notes & (1 << i) != 0 {
                        text.push_str(note);
                    }
                }
                if notes & (1 << 7) != 0 {
                    text.push_str("本次接续另有提示，请在 Codex 核对结果。");
                }
                if notes & 2 == 0 {
                    text.push_str(
                        "请在 Codex 查看最近对话。如需再次接续，请重新选择并确认；进度变化时可能新建分支。",
                    );
                }
                text
            }
            Self::Uncertain => {
                "创建结果未确认。请先在 Codex 查看最近对话，不要立即重复创建。".into()
            }
            Self::Busy => "旧分支仍在运行。请等待结束后再选择对话，或改用「仅文字」。".into(),
            Self::Unverified => {
                "无法核实旧分支的来源或进度，未另建分支。请先在 Codex 核对旧分支。".into()
            }
            Self::Failed => {
                "接续失败。请先核对当前账号、线路和最近对话，需要重试时再点「选择对话」。".into()
            }
        }
    }
}

#[derive(Default)]
pub(super) struct Activity {
    pending: Option<(u64, &'static str)>,
    scope: Option<u64>,
    receipt: Option<(Outcome, Instant)>,
}

impl Activity {
    pub(super) fn running(&self) -> bool {
        self.pending.is_some()
    }

    pub(super) fn pending_hint(&self) -> Option<&'static str> {
        self.pending.map(|(_, hint)| hint)
    }
}

// 复用页面本来就读取的状态，不查询历史，不把轮询时间、用量等变化当成切换。
fn scope(app: &Studio) -> Option<u64> {
    let accounts = app.data("accounts");
    let overview = app.data("overview");
    let providers = app.data("providers");
    let status = app.data("status");
    let fast = app.data("fast");
    if !usage::accounts_ready(app)
        || !overview.is_object()
        || !providers.is_array()
        || !status.is_object()
        || !fast.is_object()
    {
        return None;
    }
    let mut hash = DefaultHasher::new();
    app.account_owner.hash(&mut hash);
    (status["takeover"]["codex"] == true).hash(&mut hash);
    for key in [
        "speedMode",
        "serviceTier",
        "ultraFastProviderId",
        "astraOnlyProviderId",
        "vipAstraOnlyProviderId",
    ] {
        s(&fast, key).hash(&mut hash);
    }
    (fast["routeAstraToOnlyAstra"] == true).hash(&mut hash);
    for key in ["codexContextWindow", "codexAutoCompactTokenLimit"] {
        fast[key].as_i64().hash(&mut hash);
    }
    (accounts["official"] == true).hash(&mut hash);
    arr(&accounts["accounts"])
        .iter()
        .find(|a| a["current"] == true)
        .map(|a| s(a, "id"))
        .hash(&mut hash);
    if let Some(live) = arr(&overview["liveCliStates"])
        .iter()
        .find(|v| v["appType"] == "codex")
    {
        (live["codexOfficial"] == true).hash(&mut hash);
        for k in ["providerId", "baseUrl", "model"] {
            s(live, k).hash(&mut hash);
        }
    }
    if let Some(active) = arr(&providers)
        .iter()
        .find(|p| p["appType"] == "codex" && p["isCurrent"] == true)
    {
        for k in ["id", "updatedAt", "baseUrl", "model"] {
            s(active, k).hash(&mut hash);
        }
    }
    Some(hash.finish())
}

fn invalidate(app: &mut Studio) {
    // 旧请求仍在运行时保留无身份的锁，直到对应序号真正返回。
    app.thread_activity.scope = None;
    app.thread_activity.receipt = None;
    usage::clear_threads(app);
}

pub(super) fn observe(app: &mut Studio) {
    if !app.usage.threads.open
        && !app.thread_activity.running()
        && app.thread_activity.receipt.is_none()
    {
        app.thread_activity.scope = None;
        return;
    }
    if let Some(expected) = app.thread_activity.scope
        && (scope(app).is_some_and(|actual| actual != expected)
            || (app.cache.contains_key("accounts")
                && !app.busy("accounts")
                && !usage::accounts_ready(app)))
    {
        invalidate(app);
    }
    if let Some((_, started)) = app.thread_activity.receipt {
        let elapsed = started.elapsed();
        if elapsed >= TTL {
            app.thread_activity.receipt = None;
            if !app.usage.threads.open {
                app.thread_activity.scope = None;
            }
        } else {
            app.ctx.request_repaint_after(TTL - elapsed);
        }
    }
}

pub(super) fn begin(app: &mut Studio, job: &Query) -> bool {
    let hint = match job.key.as_str() {
        LIST => Some("读取对话列表：正在处理中，请稍候。无需重新提交。"),
        TEXT => Some("仅文字预览：正在处理中，请稍候。无需重新提交。"),
        FORK => Some("接续旧对话：正在处理中，请稍候。无需重新提交。"),
        _ => None,
    };
    if let Some(hint) = hint {
        if app.thread_activity.running() {
            return false;
        }
        app.thread_activity = Activity {
            pending: Some((job.generation, hint)),
            scope: scope(app),
            receipt: None,
        };
    } else if app.thread_activity.scope.is_some()
        && job.method != "GET"
        && (job.path == "/api/fast-mode" && job.params["applyToCodex"] == true
            || matches!(job.path.as_str(), "/api/proxy/takeover" | connection::PATH)
                && job.params["appType"] == "codex"
            || job.path.ends_with("/restore")
            || job.path.ends_with("/activate"))
    {
        invalidate(app);
    }
    true
}

pub(super) fn finish(app: &mut Studio, reply: &Reply) {
    if app.thread_activity.pending.map(|(seq, _)| seq) != Some(reply.generation) {
        return;
    }
    app.thread_activity.pending = None;
    if reply.key == FORK && app.thread_activity.scope.is_some() {
        app.thread_activity.receipt = Some((Outcome::from_reply(&reply.done), Instant::now()));
    } else if !app.usage.threads.open {
        app.thread_activity.scope = None;
    }
}

pub(super) fn show(app: &Studio, ui: &mut Ui) {
    if let Some(message) = app.thread_activity.pending_hint() {
        hint(ui, message);
    } else if let Some((outcome, _)) = app.thread_activity.receipt
        && app.thread_activity.scope.is_some()
        && scope(app) == app.thread_activity.scope
    {
        ui.add(Label::new(RichText::new(outcome.message()).strong()).wrap());
    }
}

#[cfg(test)]
#[test]
fn thread_receipts_keep_only_known_recovery_hints() {
    for (raw, expected) in [
        ("请求失败：合成私文", "接续失败"),
        ("创建结果未确认。合成私文", "不要立即重复创建"),
        ("无法核实旧分支的来源或进度。合成私文", "未另建分支"),
        ("旧分支仍在运行。合成私文", "等待结束"),
    ] {
        let message = Outcome::from_reply(&Err(crate::Error::bad(raw))).message();
        assert!(message.contains(expected) && !message.contains("合成私文"));
    }
    let note = Outcome::from_reply(&Ok(json!({
        "id":"合成编号","existing":false,"warning":"旧分支已不含所选末轮。本地索引未保存。未能设置标题。合成私文"
    }))).message();
    for expected in [
        "另建分支",
        "旧分支保留不变",
        "本地索引未保存",
        "未能设置标题",
    ] {
        assert!(note.contains(expected));
    }
    assert!(!note.contains("合成") && !note.contains("下方链接"));
}
