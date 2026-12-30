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
async fn write_failure_guidance_needs_a_positive_count_and_never_starts_recovery() {
    let mut t = Test::new().await;
    let (tx, recovery) = mpsc::channel();
    t.w.state.log_snapshot.recovery.requests = Some(tx);
    let mut prior = None;
    for (rev, count, pending, review) in [
        ("normal", None, false, false),
        ("waiting", None, true, false),
        ("zero", Some(0), false, false),
        ("failed", Some(2), false, false),
        ("failed-no-queue", Some(2), false, false),
        ("mixed", Some(7), true, true),
        ("saved", None, false, true),
    ] {
        t.w.state.last_poll = Instant::now();
        let job = t.start(prior);
        let mut body = full(rev);
        if let Some(n) = count {
            body["logWriteFailures"] = json!(n);
        }
        if pending {
            body["pendingLogWrites"] = json!(3);
        } else if matches!(rev, "zero" | "failed-no-queue") {
            body["pendingLogWrites"] = json!(0);
        }
        if review {
            body["pendingRecoveryError"] = json!(true);
        }
        t.deliver(&job, Ok(body));
        prior = Some(rev);
        let text = t.draw();
        let failed = count.is_some_and(|n| n > 0);
        assert_eq!(
            text.contains("待写 3 条：数据库暂时忙，记录仍可查询，解锁后自动保存。"),
            pending
        );
        assert_eq!(text.matches("数据库暂时忙").count(), usize::from(pending));
        assert!(!text.contains("待写 0 条"));
        for phrase in [
            "条日志未能保存",
            "先核对原应用回复和服务平台用量",
            "本机统计也可能漏记这笔",
            "模型可能已收到请求",
            "请勿为补日志重发",
            "写入权限或占用",
            "请求结束后再正常退出",
            "本地代理 → 请求日志",
            "如有提示请先核查暂存",
        ] {
            assert_eq!(
                text.matches(phrase).count(),
                usize::from(failed),
                "快照 {rev}：{phrase}"
            );
        }
        if let Some(n) = count.filter(|n| *n > 0) {
            assert!(text.contains(&format!("本次运行有 {n} 条日志未能保存。")));
        }
        if rev == "mixed" {
            let frame = t.w.idle();
            let all = texts(&frame);
            let rect = |prefix: &str| all.iter().find(|(s, _)| s.starts_with(prefix)).unwrap().1;
            let waiting = rect("待写 3 条");
            let warning = rect("本次运行有 7 条日志未能保存。先核对原应用回复和服务平台用量");
            let guide = rect("模型可能已收到请求");
            let search = rect("搜索模型、分组");
            assert!(waiting.bottom() <= warning.top() && warning.bottom() <= guide.top());
            assert!(guide.bottom() <= search.top());
            let screen = Rect::from_min_size(Pos2::ZERO, t.w.size);
            for label in ["核查暂存", "清空", "预览单条报告", "用量与转发详情"] {
                assert!(screen.contains_rect(rect(label)), "混合状态遮挡了{label}");
            }
            if glass::skin(&t.w.state.ctx).is_some() {
                let area = waiting.union(warning).union(guide).union(search);
                assert!(
                    frame
                        .shapes
                        .iter()
                        .any(|s| matches!(&s.shape, egui::Shape::Vec(_))
                            && s.shape.visual_bounding_rect().contains_rect(area)
                            && s.shape.visual_bounding_rect().top() > rect("核查暂存").bottom()),
                    "待写、失败和搜索应共用原有磨砂底板"
                );
            }
        }
        assert_eq!(text.contains("未能完整恢复"), review);
        assert!(text.contains("example-model") && !t.w.state.log_snapshot.recovery.active());
        assert!(recovery.try_recv().is_err());
        t.none();
    }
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
    let (tx, rx) = mpsc::channel();
    t.w.state.log_snapshot.clear_requests = Some(tx);
    t.w.press_text("清空");
    t.w.press_text(log_snapshot::CONFIRM);
    let clear = rx.try_recv().expect("确认后才应发出清空命令");
    assert!(clear.method == "DELETE" && clear.path == OLD && clear.params == json!({}));
    t.deliver(&loading, Ok(full("discard")));
    assert!(t.data().is_null());
    t.deliver(&clear, Ok(Value::Null));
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

fn list(revision: &str) -> Value {
    let items: Vec<_> = (0..39)
        .map(|i| {
            let mut v = super::usage_log::sample(&format!("check-{i}"));
            if i >= 4 {
                v["model"] = json!("qa-cedar");
            }
            if i == 0 || i == 36 {
                v["statusCode"] = json!(429);
                v["outcome"] = json!("failed");
            }
            v
        })
        .collect();
    json!({"snapshotVersion":1,"unchanged":false,"revision":revision,"items":items,"total":39})
}

impl Test {
    fn detail(&mut self) -> bool {
        for _ in 0..10 {
            self.w.idle();
        }
        self.draw().contains("会话  ca11aabb0011")
    }

    fn clear_in_memory(&mut self) -> mpsc::Receiver<Query> {
        let (tx, rx) = mpsc::channel();
        self.w.state.log_snapshot.clear_requests = Some(tx);
        rx
    }
}

#[tokio::test]
async fn mixed_save_notices_keep_the_first_action_clear_of_the_bottom_edge() {
    for scoped in [false, true] {
        let mut t = Test::new().await;
        let (tx, previews) = mpsc::channel();
        t.w.state.proxy.report_requests = Some(tx);
        let (tx, recovery) = mpsc::channel();
        t.w.state.log_snapshot.recovery.requests = Some(tx);
        let mut body = list("mixed");
        if scoped {
            body["items"].as_array_mut().unwrap().truncate(6);
            body["total"] = json!(6);
        }
        body["items"][0]["statusCode"] = json!(503);
        body["items"][0]["error"] = json!("合成来源暂不可用");
        body["pendingLogWrites"] = json!(3);
        body["logWriteFailures"] = json!(2);
        body["pendingRecoveryError"] = json!(true);
        let read = t.start(None);
        t.deliver(&read, Ok(body));
        if scoped {
            t.w.state.go_tab(Page::Usage, 2);
            t.draw();
            let read = t.request(Some("mixed"));
            t.deliver(&read, Ok(same("mixed")));
            t.w.press_text("查看请求日志");
            let read = t.request(Some("mixed"));
            t.deliver(&read, Ok(same("mixed")));
        }
        let text = t.draw();
        assert!(text.contains(if scoped {
            "用量范围 6 条"
        } else {
            "共 39 条 · 第 1 / 3 页"
        }));
        let frame = t.w.idle();
        let screen = Rect::from_min_size(Pos2::ZERO, t.w.size);
        for action in ["用量与转发详情", "预览单条报告"] {
            let hit = label(&frame, action);
            assert!(
                screen.contains_rect(hit) && screen.bottom() - hit.bottom() >= 12.,
                "首条操作贴底：{action} {hit:?}"
            );
        }
        assert!(previews.try_recv().is_err() && recovery.try_recv().is_err());
        t.w.press_text("预览单条报告");
        let report = previews.try_recv().unwrap();
        assert_eq!(report.params["scope"], "single");
        assert_eq!(report.params["items"][0]["id"], "check-0");
        t.w.key(Key::Escape, Modifiers::NONE);
        assert!(t.w.state.proxy.report.is_none() && previews.try_recv().is_err());
        assert!(recovery.try_recv().is_err());
        t.none();
        t.close().await;
    }
}

#[tokio::test]
async fn paged_scope_keeps_the_first_report_visible_after_filter_and_page_changes() {
    check_paged_scope(false).await;
}

#[tokio::test]
async fn releasing_a_paged_scope_keeps_the_first_report_visible_and_guards_the_old_button() {
    check_paged_scope(true).await;
}

async fn check_paged_scope(released: bool) {
    for health in [false, true] {
        let mut t = Test::new().await;
        let (tx, previews) = mpsc::channel();
        t.w.state.proxy.report_requests = Some(tx);
        let (tx, recovery) = mpsc::channel();
        t.w.state.log_snapshot.recovery.requests = Some(tx);
        let clear = t.clear_in_memory();
        let mut body = list("paged");
        body["pendingLogWrites"] = json!(3);
        body["logWriteFailures"] = json!(2);
        body["pendingRecoveryError"] = json!(true);
        for (i, row) in body["items"].as_array_mut().unwrap().iter_mut().enumerate() {
            row["phuketGroupId"] = json!(8102);
            row["phuketGroupName"] = json!("合成东岸");
            if [0, 2, 3, 36].contains(&i) {
                row["statusCode"] = json!(503);
                row["outcome"] = json!("failed");
                row["error"] = json!("合成来源暂不可用");
            }
        }
        let read = t.start(None);
        t.deliver(&read, Ok(body));
        // 小窗夹具已支持白龙，这里也用同一隔离目录覆盖无壁纸的磨砂。
        if std::env::var("PHUKET_QA_GLASS").as_deref() == Ok("mist") {
            let w = &mut t.w;
            w.state.appearance = glass::Appearance::new(&w.state.ctx, w._profile.path(), true);
            tokio::time::timeout(Duration::from_secs(10), async {
                while !w.state.appearance.ready_to_capture() {
                    w.idle();
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
            })
            .await
            .expect("磨砂预览未就绪");
        }
        let (source, tab, entry, title, back) = if health {
            (
                Page::Monitor,
                0,
                "合成东岸",
                "健康范围 39 条",
                "返回通道监控",
            )
        } else {
            (Page::Usage, 2, "查看请求日志", "用量范围 39 条", "返回用量")
        };
        t.w.state.go_tab(source, tab);
        t.draw();
        let read = t.request(Some("paged"));
        t.deliver(&read, Ok(same("paged")));
        t.w.press_text(entry);
        let read = t.request(Some("paged"));
        t.deliver(&read, Ok(same("paged")));
        let original = t.w.idle();
        let all = label(&original, "查看全部日志");
        let old = all.center();
        let (title, marker) = if released {
            t.w.press_text("下一页");
            assert!(t.draw().contains("第 2 / 3 页"));
            t.w.click(old.x, old.y);
            let marker = if health {
                "已解除健康范围"
            } else {
                "已解除用量范围"
            };
            assert!(t.draw().contains(marker));
            // 实点原按钮中心和两端内侧，不能用提示字框代替点击区域。
            let edge = all.width() / 2. + t.w.state.ctx.style().spacing.button_padding.x - 2.;
            for dx in [0., -edge, edge] {
                t.w.click(old.x + dx, old.y);
                assert_eq!(t.w.state.page, Page::Proxy);
                assert!(t.draw().contains("共 39 条 · 第 1 / 3 页"));
            }
            ("全部日志 39 条", marker)
        } else {
            (title, "查看全部日志")
        };
        for (action, expected) in [
            ("", "共 39 条 · 第 1 / 3 页"),
            ("失败或断流", "共 4 条"),
            ("全部状态", "共 39 条 · 第 1 / 3 页"),
            ("下一页", "共 39 条 · 第 2 / 3 页"),
            ("上一页", "共 39 条 · 第 1 / 3 页"),
        ] {
            if matches!(action, "上一页" | "下一页") {
                // 按解除、筛选前的位置操作，避免重新定位掩盖分页跳动。
                let point = label(&original, action).center();
                t.w.click(point.x, point.y);
            } else if !action.is_empty() {
                t.w.press_text(action);
            }
            let text = t.draw();
            assert!(text.contains(title) && text.contains(expected) && text.contains(back));
            assert!(text.contains(marker));
            if released {
                assert!(text.contains("查找已重置") && !text.contains("查看全部日志"));
            }
            assert!(
                text.contains("核查暂存")
                    && text.contains("上次刷新成功")
                    && text.contains("最近请求")
            );
            assert_eq!(text.contains("下一页"), action != "失败或断流");
            if action != "失败或断流" {
                let frame = t.w.idle();
                let view = Rect::from_min_size(Pos2::ZERO, t.w.size);
                for name in [
                    "上一页",
                    "下一页",
                    marker,
                    back,
                    "用量与转发详情",
                    "预览单条报告",
                ] {
                    let r = if released && name == marker {
                        // 居中文字的绘制原点不是左边缘，按实际字形和裁剪区核对。
                        frame
                            .shapes
                            .iter()
                            .find_map(|entry| {
                                let egui::Shape::Text(t) = &entry.shape else {
                                    return None;
                                };
                                let ink = t.visual_bounding_rect();
                                (t.galley.text() == marker
                                    && !t.galley.elided
                                    && entry.clip_rect.contains_rect(ink)
                                    && ink.contains(old))
                                .then_some(ink)
                            })
                            .expect("解除提示未完整显示在原按钮位置")
                    } else {
                        label(&frame, name)
                    };
                    assert!(view.contains_rect(r), "{title} {name} 超出窗口：{r:?}");
                    if !health || released {
                        assert!(
                            view.bottom() - r.bottom() >= 12.,
                            "{title} 操作贴底：{name}"
                        );
                    }
                }
            }
            assert!(previews.try_recv().is_err());
        }
        t.w.press_text("预览单条报告");
        let q = previews.try_recv().unwrap();
        assert_eq!(q.params["scope"], "single");
        assert_eq!(q.params["items"].as_array().unwrap().len(), 1);
        assert_eq!(q.params["items"][0]["id"], "check-0");
        t.w.key(Key::Escape, Modifiers::NONE);
        assert!(t.w.state.proxy.report.is_none() && t.draw().contains(title));
        t.none();
        t.w.press_text(back);
        assert!(t.w.state.page == source);
        let read = t.request(Some("paged"));
        t.deliver(&read, Ok(same("paged")));
        assert!(
            previews.try_recv().is_err()
                && recovery.try_recv().is_err()
                && clear.try_recv().is_err()
        );
        t.none();
        t.close().await;
    }
}

#[tokio::test]
async fn rejected_clear_preserves_scope_filter_and_only_the_verified_row() {
    let mut t = Test::new().await;
    let actions = t.clear_in_memory();
    let first = t.start(None);
    t.deliver(&first, Ok(list("before")));
    t.w.state.go_tab(Page::Usage, 2);
    t.draw();
    let usage = t.request(Some("before"));
    t.deliver(&usage, Ok(same("before")));
    t.w.press_text("全部模型");
    t.w.press_text("qa-orchid");
    assert!(t.draw().contains("匹配 4 条 / 最近 39 条"));
    t.w.press_text("查看请求日志");
    let read = t.request(Some("before"));
    t.deliver(&read, Ok(same("before")));
    t.w.press_text("失败或断流");
    t.w.press_text("用量与转发详情");
    assert!(t.detail());
    t.w.press_text("清空");
    let dialog = t.w.state.modal.as_ref().unwrap();
    assert!(dialog.title.contains("清空全部本机请求日志"));
    for part in [
        "匹配 1 条",
        "筛选",
        "其他页",
        "暂存",
        "不可撤销",
        "网站账单",
        "聊天",
    ] {
        assert!(dialog.body.contains(part));
    }
    // 日志状态栏另有“取消”，只按最上层确认框的按钮。
    let cancel = texts(&t.w.idle())
        .into_iter()
        .rfind(|(s, _)| s == "取消")
        .unwrap()
        .1
        .center();
    t.w.click(cancel.x, cancel.y);
    assert!(t.w.state.modal.is_none() && actions.try_recv().is_err() && t.detail());
    let prior = Arc::downgrade(&t.data());
    let late = t.start(Some("before"));
    t.w.press_text("清空");
    t.w.press_text(log_snapshot::CONFIRM);
    let clear = actions.try_recv().unwrap();
    assert!(
        prior.upgrade().is_none() && t.data().is_null(),
        "不得另留旧日志副本"
    );
    assert!(clear.path == OLD && clear.method == "DELETE" && clear.params == json!({}));
    t.w.state
        .action("清空日志", "DELETE", OLD, json!({}), "", &[]);
    assert!(actions.try_recv().is_err());
    t.deliver(&late, Ok(list("discard")));
    assert!(t.data().is_null());
    t.deliver(&clear, Err(crate::Error::conflict("合成拒绝")));
    assert!(t.draw().contains("清空未完成"));
    let reread = t.request(None);
    t.deliver(&reread, Err(crate::Error::bad("临时无法读取")));
    let failed = t.draw();
    assert!(failed.contains("暂时无法核对") && failed.contains("重新读取记录"));
    t.w.press_text("重新读取记录");
    let check = t.request(None);
    t.deliver(&check, Ok(list("before")));
    assert!(t.detail());
    assert!(t.draw().contains("用量范围 4 条 / 最近 39 条") && t.draw().contains("共 1 条"));
    t.w.press_text("返回用量");
    assert!(t.draw().contains("匹配 4 条 / 最近 39 条"));
    assert!(actions.try_recv().is_err());
    t.close().await;
}

#[tokio::test]
async fn third_page_keeps_verified_expansion_on_failure_but_not_for_a_twin() {
    let mut t = Test::new().await;
    let seed = t.start(None);
    t.deliver(&seed, Ok(list("stable")));
    t.w.press_text("下一页");
    t.w.press_text("下一页");
    t.w.press_text("用量与转发详情");
    assert!(t.detail());
    t.w.state.last_poll = Instant::now() - Duration::from_secs(4);
    t.draw();
    let auto = t.request(Some("stable"));
    t.deliver(&auto, Err(crate::Error::bad("合成自动读取错误")));
    assert!(t.detail() && t.draw().contains("显示旧数据"));
    t.w.press_text("重试");
    let retry = t.request(Some("stable"));
    t.deliver(&retry, Ok(same("stable")));
    assert!(t.detail() && t.draw().contains("第 3 / 3 页"));
    let read = t.start(Some("stable"));
    t.deliver(&read, Err(crate::Error::bad("合成手动读取错误")));
    t.w.press_text("用量与转发详情");
    assert!(!t.detail());
    t.w.press_text("用量与转发详情");
    assert!(t.detail());
    let retry = t.start(Some("stable"));
    t.deliver(&retry, Ok(same("stable")));
    assert!(t.detail());
    let read = t.start(Some("stable"));
    let mut duplicate = list("duplicate");
    duplicate["items"][37] = duplicate["items"][36].clone();
    t.deliver(&read, Ok(duplicate));
    assert!(!t.detail() && t.draw().contains("第 3 / 3 页"));
    t.close().await;
}

#[tokio::test]
async fn account_change_dismisses_clear_and_empty_failure_is_not_empty_loading() {
    let mut t = Test::new().await;
    let actions = t.clear_in_memory();
    let first = t.start(None);
    t.deliver(&first, Ok(list("start")));
    t.w.press_text("清空");
    let warning = &t.w.state.modal.as_ref().unwrap().body;
    assert!(
        warning.contains("当前筛选以外")
            && !warning.contains("用量范围")
            && !warning.contains("健康范围")
    );
    t.w.state
        .put("auth", json!({"authenticated":true,"account":{"id":222}}));
    t.draw();
    assert!(t.w.state.modal.is_none() && actions.try_recv().is_err());
    let now = t.request(None);
    t.deliver(
        &now,
        Ok(json!({"snapshotVersion":1,"unchanged":false,"revision":"empty","items":[],"total":0})),
    );
    let read = t.start(Some("empty"));
    t.deliver(&read, Err(crate::Error::bad("合成空库错误")));
    assert!(t.draw().contains("上次成功时为 0 条") && t.draw().contains("重试"));
    t.close().await;
}

#[tokio::test]
async fn confirmed_clear_explains_the_old_range_until_leaving_but_never_crosses_owners() {
    for health in [false, true] {
        let (_, requests) = mpsc::channel();
        let mut t = Test {
            w: super::usage_log::small_window().await,
            requests,
        };
        let deletes = t.clear_in_memory();
        let mut row = super::usage_log::sample("clear-row");
        row["phuketGroupId"] = json!(13);
        row["phuketGroupName"] = json!("仅供演示");
        t.w.state.put(KEY, json!({"total":1,"items":[row]}));
        let origin = if health {
            t.w.state.go_tab(Page::Monitor, 0);
            t.w.press_text("仅供演示");
            "健康范围"
        } else {
            t.w.state.go_tab(Page::Usage, 2);
            t.w.press_text("查看请求日志");
            "用量范围"
        };
        assert!(t.draw().contains(origin));
        t.w.press_text("清空");
        let warning = &t.w.state.modal.as_ref().unwrap().body;
        assert!(warning.contains(&format!("当前筛选和{origin}以外")));
        assert_eq!(warning.contains("用量范围"), !health);
        for part in [
            "永久删除全部本机请求日志",
            "其他页",
            "暂存",
            "不可撤销",
            "网站账单",
            "聊天",
        ] {
            assert!(warning.contains(part));
        }
        assert!(deletes.try_recv().is_err());
        t.w.press_text(log_snapshot::CONFIRM);
        let job = deletes.try_recv().unwrap();
        assert_eq!(job.method, "DELETE");
        t.deliver(&job, Ok(Value::Null));
        assert!(
            t.draw()
                .contains(&format!("本机日志已清空，原{origin}不再适用"))
        );
        if health {
            t.w.state.message = None;
            assert!(t.draw().contains("本机日志已清空"));
        }
        t.w.state
            .put("auth", json!({"authenticated":true,"account":{"id":222}}));
        let view = t.draw();
        assert!(view.contains(&format!("{origin}已失效")) && !view.contains("已清空"));
        assert!(deletes.try_recv().is_err());
        t.close().await;
    }
}
