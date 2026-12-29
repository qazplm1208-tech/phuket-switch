//! 用量、请求日志与本机分组健康共用同一页。修订标记只跟随当前窗口的真实日志引用。
use super::*;
use chrono::{DateTime, Local};
use std::sync::Weak;

pub(super) const KEY: &str = "logs";
const SNAPSHOT: &str = "/api/desktop/logs/snapshot";
const LEGACY: &str = "/api/proxy/logs";
const CLEAR: &str = "清空日志";

struct Saved {
    source: Weak<Value>,
    revision: Option<String>,
    checked: DateTime<Local>,
    recent: Option<String>,
}

#[derive(Default)]
pub(super) struct State {
    saved: Option<Saved>,
    owner: Option<u64>,
    demo: bool,
    legacy: bool,
    due: bool,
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

pub(super) fn guard(app: &mut Studio) {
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
    if app.hidden || app.quit || app.busy(CLEAR) || app.busy(KEY) {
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
            hint(ui, "正在读取本机日志…");
        }
        return;
    }
    let retry = ui
        .horizontal_wrapped(|ui| {
            let p = palette(ui);
            ui.spacing_mut().interact_size.y = 19.;
            if failed {
                let text = if saved.is_some() {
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
            let label = if cache.busy { "重试中…" } else { "重试" };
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
