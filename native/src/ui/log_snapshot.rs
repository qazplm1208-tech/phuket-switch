//! 用量、请求日志与本机分组健康共用同一页。修订标记只跟随当前窗口的真实日志引用。
use super::*;
use chrono::{DateTime, Local};
use std::sync::Weak;

pub(super) mod recovery;

pub(super) const KEY: &str = "logs";
const SNAPSHOT: &str = "/api/desktop/logs/snapshot";
const LEGACY: &str = "/api/proxy/logs";
pub(super) const CLEAR: &str = "清空日志";
pub(super) const CONFIRM: &str = "清空全部本机记录";

type Owner = (Option<i64>, Option<u64>, bool);
fn identity(app: &Studio) -> Owner {
    (
        app.account_owner,
        usage::owner(&app.data("auth")),
        app.launch.demo,
    )
}

struct Saved {
    source: Weak<Value>,
    revision: Option<String>,
    checked: DateTime<Local>,
    recent: Option<String>,
}

#[derive(Default)]
pub(super) struct State {
    pub(super) recovery: recovery::State,
    saved: Option<Saved>,
    owner: Option<u64>,
    demo: bool,
    legacy: bool,
    due: bool,
    confirmation: Option<Owner>,
    // 从提交到重新读回的边界。只保留归属；不备份日志或报告。
    clearing: Option<Owner>,
    // 只标记本次日志通知；换账号时不能清掉后来覆盖它的其它操作提示。
    notice: Option<(Owner, Instant)>,
    #[cfg(test)]
    pub(super) clear_requests: Option<mpsc::Sender<Query>>,
    #[cfg(test)]
    pub(super) requests: Option<mpsc::Sender<Query>>,
}

impl State {
    pub(super) fn new(demo: bool) -> Self {
        Self {
            demo,
            ..Self::default()
        }
    }

    pub(super) fn invalidate(&mut self) {
        self.saved = None;
        self.due = false;
    }

    fn attached(&self, cache: &Cache) -> Option<&Saved> {
        let value = cache.value.as_ref()?;
        self.saved
            .as_ref()
            .filter(|stamp| stamp.source.ptr_eq(&Arc::downgrade(value)))
    }
}

// 切页和普通刷新需要重新核对，不需要销毁上一份成功记录。等实际进入读日志的视图再发起。
pub(super) fn defer(app: &mut Studio) {
    if !app.launch.demo && !app.busy(KEY) {
        app.log_snapshot.due = true;
    }
}

pub(super) fn bind_notice(app: &mut Studio) {
    app.log_snapshot.notice = app.message.as_ref().map(|(_, _, at)| (identity(app), *at));
}

pub(super) fn guard(app: &mut Studio) {
    recovery::guard(app);
    if let Some((owner, at)) = app.log_snapshot.notice {
        if app.message.as_ref().is_none_or(|(_, _, time)| *time != at) {
            app.log_snapshot.notice = None;
        } else if app.hidden || app.quit || owner != identity(app) {
            app.message = None;
            app.proxy.report_notice = false;
            app.log_snapshot.notice = None;
        }
    }
    if let Some(auth) = app.log_snapshot.confirmation {
        if !app.modal.as_ref().is_some_and(|m| m.query.key == CLEAR) {
            app.log_snapshot.confirmation = None;
        } else if auth != identity(app) || !can_confirm(app) {
            app.modal = None;
            app.log_snapshot.confirmation = None;
        }
    }
    if let Some(auth) = app.log_snapshot.clearing
        && (app.hidden || app.quit || auth != identity(app))
    {
        app.log_snapshot.clearing = None;
        usage::clear_context(app);
    }
    if app.log_snapshot.demo != app.launch.demo {
        app.log_snapshot.demo = app.launch.demo;
        app.log_snapshot.legacy = false;
        app.invalidate(KEY);
        usage::clear_context(app);
    }
    if app.launch.demo || !app.cache.contains_key(KEY) {
        return;
    }
    let owner = usage::owner(&app.data("auth"));
    if app.hidden || app.quit || app.log_snapshot.owner != owner {
        app.invalidate(KEY);
        if app.log_snapshot.owner != owner {
            usage::check_owner(app);
        }
    }
}

pub(super) fn load(app: &mut Studio) {
    if app.log_snapshot.due || !app.cache.contains_key(KEY) {
        refresh(app);
    }
}

pub(super) fn refresh(app: &mut Studio) {
    guard(app);
    if app.hidden
        || app.quit
        || app.busy(CLEAR)
        || app.busy(KEY)
        || app.log_snapshot.recovery.writing()
    {
        return;
    }
    app.log_snapshot.due = false;
    if app.launch.demo {
        // 演示数据由原来的只读演示入口提供，绝不拿演示内容去验证本机数据库。
        app.demo();
        return;
    }
    app.log_snapshot.owner = usage::owner(&app.data("auth"));
    if !app
        .cache
        .get(KEY)
        .is_some_and(|cache| app.log_snapshot.attached(cache).is_some())
    {
        app.log_snapshot.saved = None;
    }
    let (path, params) = if app.log_snapshot.legacy {
        (LEGACY, json!({"limit":crate::db::LOG_CAPACITY}))
    } else {
        let prior = app
            .log_snapshot
            .saved
            .as_ref()
            .and_then(|s| s.revision.as_deref());
        (
            SNAPSHOT,
            prior.map_or_else(|| json!({}), |revision| json!({"revision":revision})),
        )
    };
    app.request(KEY, "GET", path, params);
}

fn complete(body: &Value) -> bool {
    let Some(rows) = body["items"].as_array() else {
        return false;
    };
    rows.len() <= crate::db::LOG_CAPACITY
        && body["total"].as_u64() == Some(rows.len() as u64)
        && rows.iter().all(Value::is_object)
        && ["pendingLogWrites", "logWriteFailures"]
            .iter()
            .all(|&k| body.get(k).is_none_or(Value::is_u64))
        && body
            .get("pendingRecoveryError")
            .is_none_or(Value::is_boolean)
        && body.as_object().is_some_and(|obj| {
            obj.keys().all(|key| {
                matches!(
                    key.as_str(),
                    "total"
                        | "items"
                        | "pendingLogWrites"
                        | "logWriteFailures"
                        | "pendingRecoveryError"
                )
            })
        })
}

impl State {
    fn accept(&mut self, cache: &mut Cache, mut body: Value) -> Option<()> {
        let mut revision = None;
        if !self.legacy {
            let obj = body.as_object_mut()?;
            if obj.remove("snapshotVersion")?.as_u64() != Some(1) {
                return None;
            }
            let Value::String(mark) = obj.remove("revision")? else {
                return None;
            };
            if mark.is_empty() || mark.len() > 160 || !mark.bytes().all(|b| b.is_ascii_graphic()) {
                return None;
            }
            let same = self.attached(cache).and_then(|s| s.revision.as_ref()) == Some(&mark);
            if obj.remove("unchanged")?.as_bool()? {
                if !same || !obj.is_empty() {
                    return None;
                }
                self.saved.as_mut()?.checked = Local::now();
                return Some(());
            }
            if same {
                return None;
            }
            revision = Some(mark);
        }
        if !complete(&body) {
            return None;
        }
        // 旧内核只能回整页，内容完全一致才可省去本地索引重建。新内核只认修订标记。
        if self.legacy && self.attached(cache).is_some() && cache.value.as_deref() == Some(&body) {
            self.saved.as_mut()?.checked = Local::now();
            return Some(());
        }
        let recent = DateTime::parse_from_rfc3339(s(&body["items"][0], "createdAt"))
            .ok()
            .map(|date| {
                date.with_timezone(&Local)
                    .format("%m-%d %H:%M:%S")
                    .to_string()
            });
        let data = Arc::new(body);
        self.saved = Some(Saved {
            source: Arc::downgrade(&data),
            revision,
            checked: Local::now(),
            recent,
        });
        cache.value = Some(data);
        Some(())
    }
}

pub(super) fn receive(app: &mut Studio, reply: Reply) {
    guard(app);
    if app.launch.demo || app.hidden || app.quit || app.busy(CLEAR) {
        return;
    }
    let Some(cache) = app
        .cache
        .get_mut(KEY)
        .filter(|c| c.busy && c.generation == reply.generation)
    else {
        return;
    };
    cache.busy = false;
    let state = &mut app.log_snapshot;
    let expected = if state.legacy { LEGACY } else { SNAPSHOT };
    // 仅同一代次明确不支持桌面入口时降级一次。其他错误不补请求，不把失败当作新鲜数据。
    if !state.legacy
        && reply.path == SNAPSHOT
        && matches!(&reply.done, Err(e) if e.status == 404 && e.code == "NOT_FOUND")
    {
        state.legacy = true;
        if let Some(saved) = state.saved.as_mut() {
            saved.revision = None;
        }
        refresh(app);
        return;
    }
    cache.received = true;
    let success = reply.path == expected
        && reply
            .done
            .ok()
            .and_then(|body| state.accept(cache, body))
            .is_some();
    cache.failure = (!success).then(|| crate::Error::bad("本机日志刷新失败"));
    if success {
        state.clearing = None;
    }
}

pub(super) fn verified(app: &Studio) -> bool {
    app.cache
        .get(KEY)
        .is_some_and(|cache| app.log_snapshot.attached(cache).is_some())
}

// 固定在打开报告时的读数；生成报告的 UTC 时间不代表日志刷新成功时间。
pub(super) fn stale_note(app: &Studio) -> Option<String> {
    let cache = app.cache.get(KEY)?;
    cache.failure.as_ref()?;
    Some(match app.log_snapshot.attached(cache) {
        Some(saved) => format!(
            "刷新失败 · 使用旧数据（本地 {}）",
            saved.checked.format("%m-%d %H:%M:%S")
        ),
        None => "刷新失败 · 使用旧数据".into(),
    })
}

pub(super) fn awaiting_check(app: &Studio) -> bool {
    app.log_snapshot.clearing.is_some()
}

fn can_confirm(app: &Studio) -> bool {
    app.page == Page::Proxy
        && app.tab == 5
        && !app.hidden
        && !app.quit
        && !app.busy(CLEAR)
        && !app.log_snapshot.recovery.active()
        && app.proxy.report.is_none()
        && app.ctx.input(|i| i.focused)
}

pub(super) fn confirm_clear(app: &mut Studio, matched: Option<usize>) {
    if !can_confirm(app) || app.modal.is_some() {
        return;
    }
    let scope = matched.map_or_else(String::new, |n| format!("当前匹配 {n} 条。"));
    let outside = if app.proxy.health_scope().is_some() {
        "当前筛选和健康范围"
    } else if app.proxy.scoped_logs() {
        "当前筛选和用量范围"
    } else {
        "当前筛选"
    };
    let body = format!(
        "{scope}清空将永久删除全部本机请求日志。\n包括{outside}以外的记录、其他页及暂存记录。\n\n不可撤销。不会删除网站账单或聊天记录。"
    );
    app.confirm(
        "清空全部本机请求日志？",
        &body,
        CLEAR,
        "DELETE",
        LEGACY,
        json!({}),
        "",
        &[],
    );
    app.log_snapshot.confirmation = Some(identity(app));
}

pub(super) fn begin_clear(app: &mut Studio, job: &Query) -> bool {
    // 确认层只在用户点了明确的销毁按钮后才取出待发命令。
    if app.modal.is_some() {
        return false;
    }
    let permit = app.log_snapshot.confirmation.take();
    if permit != Some(identity(app))
        || !can_confirm(app)
        || job.key != CLEAR
        || job.path != LEGACY
        || job.method != "DELETE"
        || job.params != json!({})
    {
        return false;
    }
    // 只保留现有视图中的条件、页码及稳定行指纹。旧整页及其回执在发出时立即失效。
    assistant::inspection::clear(app);
    log_report::forget_copy(app);
    log_report::cancel(app);
    app.log_snapshot.clearing = permit;
    app.invalidate(KEY);
    true
}

pub(super) fn cleared(app: &mut Studio, reply: Reply) {
    if !app
        .cache
        .get(CLEAR)
        .is_some_and(|c| c.busy && c.generation == reply.generation)
    {
        return;
    }
    app.cache.remove(CLEAR);
    guard(app);
    if app.log_snapshot.clearing.is_none() {
        return;
    }
    app.invalidate(KEY);
    if reply.path == LEGACY
        && matches!(&reply.done, Ok(value) if value.is_null()||value==&json!({"ok":true}))
    {
        app.log_snapshot.clearing = None;
        usage::clear_context(app);
        app.invalidate("billing");
        app.invalidate("logs-health");
        app.proxy.mark_logs_cleared();
        app.notice("已清空全部本机请求日志。");
    } else {
        // 下一次可见时只重新读取完整快照，绝不补发 DELETE 或把旧页装回去。
        app.warn("清空未完成，请以重新核对的本机记录为准。");
    }
    bind_notice(app);
}

// 固定显示本地绝对时间，不依赖相对倒计时，也不申请额外重绘。
pub(super) fn status(app: &mut Studio, ui: &mut Ui) {
    if app.launch.demo {
        app.feedback(ui, KEY);
        return;
    }
    if app.busy(CLEAR) {
        hint(ui, "正在清空本机日志…");
        return;
    }
    let Some(cache) = app.cache.get(KEY) else {
        return;
    };
    let saved = app.log_snapshot.attached(cache);
    let failed = cache.failure.is_some();
    if saved.is_none() && !failed {
        if cache.busy {
            hint(
                ui,
                if app.log_snapshot.clearing.is_some() {
                    "清空未完成，正在重新核对本机记录…"
                } else {
                    "正在读取本机日志…"
                },
            );
        }
        return;
    }
    let retry = ui
        .horizontal_wrapped(|ui| {
            let p = palette(ui);
            ui.spacing_mut().interact_size.y = 19.;
            if failed {
                let text = if app.log_snapshot.clearing.is_some(){
                    "清空未完成，暂时无法核对记录"
                }else if saved.is_some() && cache.value.as_ref().is_some_and(|v| arr(&v["items"]).is_empty()){
                    "刷新失败 · 上次成功时为 0 条"
                }else if saved.is_some() {
                    "刷新失败 · 显示旧数据"
                } else {
                    "本机日志读取失败"
                };
                ui.label(RichText::new(text).size(12.5).color(p.warn));
            }
            if let Some(saved) = saved {
                let checked = saved.checked.format("%m-%d %H:%M:%S");
                let recent = match saved.recent.as_deref() {
                    Some(t) => format!(" · 最近请求（全部） {t}"),
                    None if cache.value.as_ref().is_some_and(|v| !arr(&v["items"]).is_empty()) => {
                        " · 最近请求时间未记录".into()
                    }
                    _ => String::new(),
                };
                ui.label(
                    RichText::new(format!("上次刷新成功 {checked}{recent}"))
                        .size(12.)
                        .color(p.muted),
                )
                .on_hover_text("本机时间。刷新成功表示已核对日志；最近请求取自全部记录的第一条，不随筛选变化。");
            }
            let label = match (app.log_snapshot.clearing.is_some(),cache.busy) {
                (true, false) => "重新读取记录",
                (true, true) => "正在读取记录…",
                (false, true) => "重试中…",
                (false, false) => "重试",
            };
            failed && ui.add_enabled(!cache.busy, Button::new(label).small()).clicked()
        })
        .inner;
    if retry {
        refresh(app);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_matching_ack_advances_only_the_success_clock() {
        let mut state = State::default();
        let mut cache = Cache::default();
        state
            .accept(
                &mut cache,
                json!({"snapshotVersion":1,"revision":"seed","unchanged":false,"total":1,
            "items":[{"createdAt":"2021-04-10T14:15:16Z"}]}),
            )
            .unwrap();
        let first = cache.value.clone().unwrap();
        let record = state.saved.as_mut().unwrap();
        let recent = record.recent.clone();
        let prior = record.checked - chrono::Duration::days(1);
        record.checked = prior;
        let ack = |value: &str| json!({"snapshotVersion":1,"revision":value,"unchanged":true});
        assert!(state.accept(&mut cache, ack("other")).is_none());
        assert_eq!(state.saved.as_ref().unwrap().checked, prior);
        state.accept(&mut cache, ack("seed")).unwrap();
        let latest = state.saved.as_ref().unwrap();
        assert!(latest.checked > prior && latest.recent == recent && latest.recent.is_some());
        assert!(Arc::ptr_eq(&first, cache.value.as_ref().unwrap()));
    }
}
