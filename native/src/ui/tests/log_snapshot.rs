//! 桌面日志的进程内联调和异常回执回归。只用隔离窗口与临时数据库。
use super::*;
use crate::ui::log_snapshot::{self, KEY};

const PATH: &str = "/api/desktop/logs/snapshot";
const OLD: &str = "/api/proxy/logs";

async fn local_window() -> Window {
    let mut w = super::usage_log::small_window().await;
    w.state.launch.demo = false;
    w.state.invalidate(KEY);
    w.state.go_tab(Page::Proxy, 5);
    w.state.last_poll = Instant::now();
    w
}

fn row() -> Value {
    json!({"id":"example","model":"example-model","providerName":"合成供应商","statusCode":200,
        "createdAt":"2026-04-23T01:12:34Z","outcome":"completed","attempts":1,"latencyMs":125})
}

async fn real(app: &mut Studio, unchanged: bool) {
    let (tx, rx) = mpsc::channel();
    let prior = std::mem::replace(&mut app.tx, tx);
    log_snapshot::refresh(app);
    app.tx = prior;
    let reply = tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            if let Ok(reply) = rx.try_recv() {
                break reply;
            }
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
    })
    .await
    .expect("隔离日志读取超时");
    assert_eq!(reply.path, PATH);
    let body = reply.done.as_ref().expect("旧内核没有桌面快照");
    assert_eq!(body["snapshotVersion"], 1);
    assert_eq!(body["unchanged"], unchanged);
    assert_eq!(body.get("items").is_none(), unchanged);
    app.tx.send(reply).unwrap();
    app.drain();
    assert!(!app.busy(KEY) && app.error(KEY).is_none());
    let ordinary = app
        .core
        .call("GET", OLD, json!({"limit":crate::db::LOG_CAPACITY}))
        .await
        .unwrap();
    assert!(*app.data(KEY) == ordinary, "显示数据与公开只读日志不一致");
}

#[tokio::test]
async fn real_core_reuses_arc_and_replaces_changed_rows() {
    let mut w = local_window().await;
    let app = &mut w.state;
    real(app, false).await;
    let empty = app.data(KEY);
    real(app, true).await;
    assert!(Arc::ptr_eq(&empty, &app.data(KEY)));
    app.core.db.add_log(&row(), None).unwrap();
    real(app, false).await;
    let first = app.data(KEY);
    assert!(!Arc::ptr_eq(&empty, &first));
    real(app, true).await;
    assert!(Arc::ptr_eq(&first, &app.data(KEY)));
    let db = rusqlite::Connection::open(app.core.data.join("phuket-switch.db")).unwrap();
    db.execute(r#"UPDATE proxy_logs SET metadata=replace(metadata,'"latencyMs":125','"latencyMs":127') WHERE id='example'"#,[]).unwrap();
    real(app, false).await;
    assert!(!Arc::ptr_eq(&first, &app.data(KEY)));
    assert_eq!(app.data(KEY)["items"][0]["latencyMs"], 127);
    app.core.db.clear_logs().unwrap();
    real(app, false).await;
    assert_eq!(app.data(KEY)["total"], 0);
    drop(db);
    app.core.close().await;
}

struct Test {
    w: Window,
    requests: mpsc::Receiver<Query>,
}
fn full(rev: &str) -> Value {
    json!({"snapshotVersion":1,"revision":rev,"unchanged":false,"items":[row()],"total":1})
}
fn same(rev: &str) -> Value {
    json!({"snapshotVersion":1,"revision":rev,"unchanged":true})
}
impl Test {
    async fn new() -> Self {
        let mut w = local_window().await;
        let (tx, requests) = mpsc::channel();
        w.state.log_snapshot.requests = Some(tx);
        Self { w, requests }
    }
    fn draw(&mut self) -> String {
        texts(&self.w.idle())
            .into_iter()
            .map(|(text, _)| text)
            .collect::<Vec<_>>()
            .join("\n")
    }
    fn none(&self) {
        assert!(self.requests.try_recv().is_err(), "不能重复读取或意外降级");
    }
    fn request(&self, revision: Option<&str>) -> Query {
        let job = self.requests.try_recv().expect("未收到只读日志请求");
        assert_eq!(job.method, "GET");
        match revision {
            Some("旧版") => {
                assert_eq!(job.path, OLD);
                assert!(job.params == json!({"limit":crate::db::LOG_CAPACITY}));
            }
            prior => {
                assert_eq!(job.path, PATH);
                assert!(
                    job.params
                        == prior.map_or_else(|| json!({}), |value| json!({"revision":value}))
                );
            }
        }
        self.none();
        job
    }
    fn start(&mut self, revision: Option<&str>) -> Query {
        log_snapshot::refresh(&mut self.w.state);
        self.request(revision)
    }
    fn deliver(&mut self, job: &Query, done: crate::Result<Value>) {
        self.w
            .state
            .tx
            .send(Reply {
                key: job.key.clone(),
                path: job.path.clone(),
                generation: job.generation,
                done,
                success: String::new(),
                refresh: vec![],
            })
            .unwrap();
        self.w.state.drain();
    }
    fn data(&self) -> Arc<Value> {
        self.w.state.data(KEY)
    }
    async fn close(self) {
        self.w.state.core.close().await;
    }
}

#[tokio::test]
async fn a_real_404_is_the_only_fallback_and_never_forwards_snapshot_parameters() {
    let mut t = Test::new().await;
    for (status, code) in [
        (403, "NOT_FOUND"),
        (404, "NOT_AUTHORIZED"),
        (500, "INTERNAL"),
    ] {
        let job = t.start(None);
        t.deliver(
            &job,
            Err(crate::Error::new(status, code, "合成错误正文不可见")),
        );
        let text = t.draw();
        assert!(text.contains("本机日志读取失败") && text.contains("重试"));
        assert!(
            !text.contains("上次刷新成功")
                && !text.contains("暂无请求日志")
                && !text.contains("错误正文")
        );
        t.none();
    }
    let job = t.start(None);
    t.deliver(&job, Err(crate::Error::missing("不支持快照")));
    let fallback = t.request(Some("旧版"));
    let rows = json!({"items":[row()],"total":1});
    t.deliver(&fallback, Ok(rows.clone()));
    let first = t.data();
    assert!(*first == rows);
    let next = t.start(Some("旧版"));
    t.deliver(&next, Ok(rows));
    assert!(Arc::ptr_eq(&first, &t.data()));
    let next = t.start(Some("旧版"));
    t.deliver(&next, Err(crate::Error::missing("兼容读取失败")));
    assert!(Arc::ptr_eq(&first, &t.data()) && t.w.state.error(KEY).is_some());
    t.none();
    t.close().await;
}

#[tokio::test]
async fn invalid_replies_keep_stale_data_and_retry_does_not_clear_the_error_early() {
    let mut t = Test::new().await;
    let job = t.start(None);
    t.deliver(&job, Ok(same("no-prior")));
    assert!(t.data().is_null() && t.w.state.error(KEY).is_some());
    let job = t.start(None);
    let mut saved = full("first-private-revision");
    saved["pendingLogWrites"] = json!(1);
    t.deliver(&job, Ok(saved));
    let first = t.data();
    let text = t.draw();
    assert!(
        text.contains("上次刷新成功")
            && text.contains("最近请求（全部）")
            && text.contains("仍可查询")
    );
    assert!(first.get("revision").is_none() && !text.contains("private-revision"));
    for bad in [
        same("other"),
        json!({"snapshotVersion":2,"revision":"b","unchanged":false,"items":[],"total":0}),
        json!({"snapshotVersion":1,"revision":"b","unchanged":false,"items":[{}],"total":0}),
        json!({"snapshotVersion":1,"revision":"b","unchanged":false,"total":0}),
        json!({"snapshotVersion":1,"revision":"first-private-revision","unchanged":true,"items":[]}),
        json!({"snapshotVersion":1,"revision":"b","unchanged":false,"items":[null],"total":1}),
        json!({"snapshotVersion":1,"revision":"b","unchanged":false,"items":[],"total":0,"logWriteFailures":"一"}),
        full("first-private-revision"),
        full("bad marker"),
        full(""),
        full(&"z".repeat(161)),
    ] {
        let next = t.start(Some("first-private-revision"));
        t.deliver(&next, Ok(bad));
        let text = t.draw();
        assert!(
            Arc::ptr_eq(&first, &t.data())
                && text.contains("显示旧数据")
                && text.contains("example-model")
        );
        t.none();
    }
    t.w.press_text("重试");
    let next = t.request(Some("first-private-revision"));
    assert!(t.draw().contains("显示旧数据") && t.w.state.busy(KEY));
    t.deliver(&next, Ok(same("first-private-revision")));
    assert!(!t.draw().contains("显示旧数据") && Arc::ptr_eq(&first, &t.data()));
    let next = t.start(Some("first-private-revision"));
    let mut changed = full("hint-only");
    changed["logWriteFailures"] = json!(2);
    changed["pendingRecoveryError"] = json!(true);
    t.deliver(&next, Ok(changed));
    let text = t.draw();
    assert!(
        !Arc::ptr_eq(&first, &t.data())
            && text.contains("2 条日志未能保存")
            && !text.contains("仍可查询")
    );
    assert!(text.contains("未能完整恢复"));
    let next = t.start(Some("hint-only"));
    t.deliver(
        &next,
        Ok(json!({"snapshotVersion":1,"revision":"empty","unchanged":false,"items":[],"total":0})),
    );
    let text = t.draw();
    assert!(
        text.contains("暂无请求日志")
            && text.contains("上次刷新成功")
            && !text.contains("最近请求（全部）")
    );
    t.close().await;
}

#[tokio::test]
async fn three_views_manual_and_auto_refresh_share_one_arc_without_extra_reads() {
    let mut t = Test::new().await;
    t.w.idle();
    let first = t.request(None);
    t.deliver(&first, Ok(full("rev")));
    let data = t.data();
    t.w.state.last_poll = Instant::now() - Duration::from_secs(4);
    t.w.idle();
    let auto = t.request(Some("rev"));
    t.w.state.last_poll = Instant::now() - Duration::from_secs(4);
    t.w.idle();
    t.none();
    t.deliver(&auto, Ok(same("rev")));
    t.w.state.proxy.auto_logs = false;
    t.w.state.last_poll = Instant::now() - Duration::from_secs(7);
    t.w.idle();
    t.none();
    t.w.state.go_tab(Page::Usage, 2);
    t.w.idle();
    let usage = t.request(Some("rev"));
    t.deliver(&usage, Ok(same("rev")));
    t.w.press_text("刷新记录");
    let manual = t.request(Some("rev"));
    assert!(Arc::ptr_eq(&data, &t.data()));
    t.deliver(&manual, Ok(same("rev")));
    t.w.state.go_tab(Page::Monitor, 0);
    t.w.idle();
    let monitor = t.request(Some("rev"));
    t.deliver(&monitor, Ok(same("rev")));
    t.w.state.go_tab(Page::Proxy, 5);
    t.w.idle();
    let back = t.request(Some("rev"));
    t.deliver(&back, Ok(same("rev")));
    assert!(Arc::ptr_eq(&data, &t.data()));
    t.w.idle();
    t.none();
    t.close().await;
}

#[tokio::test]
async fn hidden_account_clear_and_lost_anchors_reject_old_confirmations() {
    let mut t = Test::new().await;
    let first = t.start(None);
    t.deliver(&first, Ok(full("first")));
    let loading = t.start(Some("first"));
    t.w.state.hidden = true;
    t.w.idle();
    t.w.state.hidden = false;
    assert!(t.data().is_null());
    let next = t.start(None);
    t.deliver(&loading, Ok(full("late")));
    assert!(t.data().is_null() && t.w.state.busy(KEY));
    t.deliver(&next, Ok(full("second")));
    let loading = t.start(Some("second"));
    t.w.state
        .put("auth", json!({"authenticated":true,"account":{"id":24}}));
    t.deliver(&loading, Err(crate::Error::missing("旧账号的回执")));
    t.none();
    assert!(t.data().is_null());
    let next = t.start(None);
    t.deliver(&next, Ok(full("third")));
    let loading = t.start(Some("third"));
    let other = Arc::new(json!({"items":[],"total":0}));
    t.w.state.cache.get_mut(KEY).unwrap().value = Some(other.clone());
    t.deliver(&loading, Ok(same("third")));
    assert!(t.w.state.error(KEY).is_some());
    let next = t.start(None);
    t.deliver(&next, Ok(full("fourth")));
    let loading = t.start(Some("fourth"));
    t.w.state
        .action("清空日志", "DELETE", OLD, json!({}), "", &[KEY]);
    t.deliver(&loading, Ok(full("discard")));
    assert!(t.data().is_null());
    tokio::time::timeout(Duration::from_secs(5), async {
        while t.w.state.busy("清空日志") {
            t.w.state.drain();
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("隔离清空未完成");
    assert!(t.w.state.error("清空日志").is_none());
    let clean = t.start(None);
    t.deliver(
        &clean,
        Ok(json!({"snapshotVersion":1,"unchanged":false,"revision":"clean","items":[],"total":0})),
    );
    assert_eq!(t.data()["total"], 0);
    t.close().await;
}

#[tokio::test]
async fn demo_never_queries_the_real_store_or_mints_a_refresh_time() {
    let mut w = Window::open();
    let (tx, rx) = mpsc::channel();
    w.state.log_snapshot.requests = Some(tx);
    w.state.go_tab(Page::Proxy, 5);
    w.idle();
    log_snapshot::refresh(&mut w.state);
    assert_eq!(w.state.data(KEY)["total"], 22);
    assert!(rx.try_recv().is_err());
    assert!(
        !texts(&w.idle())
            .iter()
            .any(|(s, _)| s.contains("上次刷新成功"))
    );
    w.state.core.close().await;
}

#[tokio::test]
async fn real_and_demo_modes_never_exchange_records_or_tokens() {
    let mut t = Test::new().await;
    let first = t.start(None);
    t.deliver(&first, Ok(full("test-only-mark")));
    let earlier = t.start(Some("test-only-mark"));
    t.w.state.launch.demo = true;
    let demo = t.draw();
    assert_eq!(t.data()["total"], 22);
    assert!(!demo.contains("example-model") && !demo.contains("上次刷新成功"));
    t.deliver(&earlier, Ok(full("late")));
    assert_eq!(t.data()["total"], 22);
    t.w.state.launch.demo = false;
    t.w.idle();
    let fresh = t.request(None);
    assert!(t.data().is_null());
    t.deliver(&fresh, Ok(full("new")));
    assert_eq!(t.data()["total"], 1);
    t.close().await;
}
