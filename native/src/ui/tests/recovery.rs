//! 所有核查和处理仅走合成内存通道，不接入用户文件。
use super::*;
use crate::ui::log_snapshot::{self, KEY, recovery};

const REVIEW: &str = "/api/desktop/logs/recovery";
const READ: &str = "核查暂存";
const RESTORE: &str = "恢复这批暂存";
const DISCARD: &str = "放弃这批暂存";
type Response = mpsc::Sender<crate::Result<Value>>;

struct Rig {
    w: Window,
    reads: mpsc::Receiver<Query>,
    jobs: mpsc::Receiver<recovery::Job>,
    deletes: mpsc::Receiver<Query>,
}

fn marker(n: u64) -> String {
    format!("{n:064x}")
}

fn batch(n: u64) -> Value {
    json!({"version":1,"state":"ambiguous","count":2,"fileState":"missing",
        "canRestore":true,"canDiscard":true,"revision":marker(n),
        "message":"清空时原库为空，无法判定是否曾在旧版清空。请核对后选择恢复或放弃这批记录。"})
}

fn envelope(review: Value, display: Value) -> Value {
    json!({"version":2,"review":review,"display":display})
}

fn snapshot(version: &str, added: bool) -> Value {
    let mut second = super::usage_log::sample("other");
    second["model"] = json!("qa-cedar");
    let mut rows = vec![super::usage_log::sample("original"), second];
    if added {
        rows.push(super::usage_log::sample("returned"));
    }
    json!({"snapshotVersion":1,"revision":version,"unchanged":false,"items":rows,"total":rows.len(),"pendingRecoveryError":!added})
}

impl Rig {
    async fn start() -> Self {
        let mut w = super::usage_log::small_window().await;
        let (tx, reads) = mpsc::channel();
        w.state.log_snapshot.requests = Some(tx);
        let (tx, jobs) = mpsc::channel();
        w.state.log_snapshot.recovery.requests = Some(tx);
        let (tx, deletes) = mpsc::channel();
        w.state.log_snapshot.clear_requests = Some(tx);
        w.state.launch.demo = false;
        w.state.invalidate(KEY);
        w.state.go_tab(Page::Proxy, 5);
        let mut t = Self {
            w,
            reads,
            jobs,
            deletes,
        };
        t.draw();
        t.reply_read(snapshot("start", false));
        let text = t.draw();
        assert!(
            text.contains("未能完整恢复") && text.contains(READ) && !text.contains("已保留原文件")
        );
        t.no_action();
        t
    }
    fn draw(&mut self) -> String {
        self.w.state.last_poll = Instant::now();
        let f = self.w.idle();
        assert!(!f.platform_output.commands.iter().any(|c| matches!(
            c,
            egui::OutputCommand::CopyText(_) | egui::OutputCommand::OpenUrl(_)
        )));
        let text = texts(&f)
            .into_iter()
            .map(|(s, _)| s)
            .collect::<Vec<_>>()
            .join("\n");
        let safe = |s: &str| {
            !s.as_bytes()
                .windows(64)
                .any(|part| part.iter().all(u8::is_ascii_hexdigit))
                && !s.contains("private.invalid")
                && !s.contains("fixture-pending")
        };
        assert!(safe(&text));
        for cache in self.w.state.cache.values() {
            assert!(cache.value.as_ref().is_none_or(|v| safe(&v.to_string())));
            assert!(cache.failure.as_ref().is_none_or(|e| safe(&e.message)));
        }
        assert!(
            self.w
                .state
                .message
                .as_ref()
                .is_none_or(|(s, _, _)| safe(s))
        );
        text
    }
    fn click(&mut self, name: &str) {
        let f = self.w.idle();
        let point = texts(&f)
            .into_iter()
            .rfind(|(s, _)| s == name)
            .unwrap_or_else(|| panic!("缺少核查控件 {name}"))
            .1
            .center();
        assert!(
            Rect::from_min_size(Pos2::ZERO, self.w.size).contains(point),
            "按钮不在首屏：{name}"
        );
        self.w.click(point.x, point.y);
        self.draw();
    }
    fn reply_read(&mut self, body: Value) {
        let q = self.reads.try_recv().expect("未按需读取本机快照");
        assert_eq!(q.method, "GET");
        assert_eq!(q.path, "/api/desktop/logs/snapshot");
        assert!(self.reads.try_recv().is_err());
        self.w
            .state
            .tx
            .send(Reply {
                key: q.key,
                path: q.path,
                generation: q.generation,
                done: Ok(body),
                success: String::new(),
                refresh: vec![],
            })
            .unwrap();
        self.draw();
    }
    fn no_action(&self) {
        assert!(self.jobs.try_recv().is_err() && self.deletes.try_recv().is_err());
    }
    fn get(&mut self, label: &str) -> Response {
        self.click(label);
        let (method, path, params, tx) = self.jobs.try_recv().expect("必须由用户点击核查");
        assert!(method == "GET" && path == REVIEW && params == json!({"version":2}));
        self.no_action();
        tx
    }
    fn offer(&mut self, body: Value) {
        self.offer_display(body, Value::Null);
    }
    fn offer_display(&mut self, body: Value, display: Value) {
        assert!(self.get(READ).send(Ok(envelope(body, display))).is_ok());
        self.draw();
        self.no_action();
    }
    fn post(&mut self, label: &str, verb: &str, n: u64) -> Response {
        self.click(label);
        let (method, path, params, tx) = self.jobs.try_recv().expect("缺少明确确认的操作");
        assert!(method == "POST" && path == REVIEW);
        assert!(params == json!({"action":verb,"confirm":true,"revision":marker(n)}));
        assert!(self.w.state.log_snapshot.recovery.writing());
        self.no_action();
        tx
    }
    async fn close(self) {
        self.no_action();
        assert!(self.w.state.core.db.snapshot().unwrap().is_empty());
        self.w.state.core.close().await;
    }
}

#[tokio::test]
async fn checks_are_explicit_cancel_is_final_and_clear_is_mutually_exclusive() {
    let mut t = Rig::start().await;
    log_snapshot::refresh(&mut t.w.state);
    t.reply_read(json!({"snapshotVersion":1,"revision":"start","unchanged":true}));
    t.no_action();
    let late = t.get(READ);
    t.click("取消");
    assert!(late.send(Ok(envelope(batch(1), Value::Null))).is_err());
    assert!(!t.draw().contains(RESTORE));
    for choice in [RESTORE, DISCARD] {
        t.offer(batch(2));
        let screen = t.draw();
        assert!(screen.contains("可核对 2 条") && screen.contains("原位置未找到文件"));
        log_snapshot::confirm_clear(&mut t.w.state, Some(1));
        assert!(t.w.state.modal.is_none());
        t.click(choice);
        t.no_action();
        if choice == RESTORE {
            let confirm = t.draw();
            assert!(
                confirm.contains("若在旧版或另一个窗口清空过")
                    && confirm.contains("「取消」保留暂存")
            );
            t.click("取消");
        } else {
            let confirm = t.draw();
            assert!(
                confirm.contains("不删除已入库历史")
                    && confirm.contains("取消会保留暂存")
                    && confirm.contains("放弃不可撤销")
            );
            t.w.key(Key::Escape, Modifiers::NONE);
        }
        t.no_action();
        assert!(!t.w.state.log_snapshot.recovery.active());
    }
    t.click("清空");
    assert!(t.w.state.modal.is_some());
    t.w.key(Key::Escape, Modifiers::NONE);
    t.no_action();
    t.close().await;
}

#[tokio::test]
async fn ambiguous_restore_warns_before_both_decisions_and_cancel_never_writes() {
    let mut t = Rig::start().await;
    let risk = "整批可能含清空前记录，不能只恢复新记录。";
    for (i, message) in [
        "清空时原库为空，无法判定是否曾在旧版清空。请核对后选择恢复或放弃这批记录。",
        "清空时缺少可核对的原库行，无法判定是否曾在旧版清空。恢复可能让旧记录重新出现。",
        "暂存缺少可核对的原库见证，无法判定是否曾清空。恢复可能让旧记录重新出现。",
        "fixture-pending private.invalid",
    ]
    .iter()
    .enumerate()
    {
        let mut body = batch(69);
        body["message"] = json!(message);
        let hint = json!({"slot":"extraA","otherItems":5,"days":["2026-12-29","2026-12-30"]});
        t.offer_display(body, hint);
        for (button, stop) in [
            (RESTORE, "「关闭」保留暂存"),
            ("确认恢复", "「取消」保留暂存"),
        ] {
            let text = t.draw();
            assert_eq!(text.matches(risk).count(), 1);
            let explanation = "无法确定哪些记录在清空前写入。";
            assert!(text.contains("若在旧版或另一个窗口清空过") && text.contains(stop));
            assert!(text.find(risk).unwrap() < text.find(explanation).unwrap());
            assert!(!text.contains("原库") && !text.contains("旧记录重新出现"));
            if button == RESTORE {
                assert!(text.contains("确认后永久放弃这批暂存，不清空历史。"));
            }
            assert!(text.contains("附加 A") && text.contains("可核对 2 条"));
            let f = t.w.idle();
            let screen = Rect::from_min_size(Pos2::ZERO, t.w.size);
            let warning = texts(&f)
                .into_iter()
                .find(|(s, _)| s.contains(risk))
                .unwrap()
                .1;
            let action = label(&f, button);
            assert!(screen.contains_rect(warning) && screen.contains_rect(action));
            let advice = texts(&f)
                .into_iter()
                .find(|(s, _)| s.contains(stop))
                .unwrap()
                .1;
            assert!(
                screen.contains_rect(advice)
                    && warning.bottom() < advice.top()
                    && advice.bottom() < action.top()
            );
            t.no_action();
            if button == RESTORE {
                t.click(RESTORE);
            }
        }
        if i % 2 == 0 {
            t.click("取消");
        } else {
            t.w.key(Key::Escape, Modifiers::NONE);
        }
        assert!(!t.w.state.log_snapshot.recovery.active() && !t.draw().contains(risk));
        t.no_action();
    }
    // 只认状态和既有恢复权限，不因消息碰巧相同而误报或开放操作。
    for state in ["ready", "cleared", "ambiguous"] {
        let mut body = batch(70);
        body["state"] = json!(state);
        body["canRestore"] = json!(state == "ready");
        if state == "cleared" {
            body["count"] = json!(0);
        }
        t.offer(body);
        let text = t.draw();
        assert!(!text.contains(risk));
        assert_eq!(text.contains(RESTORE), state == "ready");
        if state == "ambiguous" {
            assert!(text.contains("本次核查不允许恢复") && text.contains("「关闭」保留暂存"));
        }
        if state == "ready" {
            t.click(RESTORE);
            let confirm = t.draw();
            assert!(!confirm.contains(risk) && confirm.contains("若以前在旧版清空过"));
            t.click("取消");
        } else {
            t.click("关闭");
        }
        t.no_action();
    }
    t.close().await;
}

#[tokio::test]
async fn restoring_rereads_the_list_once_without_releasing_original_usage_filters() {
    let mut t = Rig::start().await;
    t.w.state.go_tab(Page::Usage, 2);
    t.draw();
    t.reply_read(json!({"snapshotVersion":1,"revision":"start","unchanged":true}));
    t.click("全部模型");
    t.click("qa-orchid");
    t.click("查看请求日志");
    t.reply_read(json!({"snapshotVersion":1,"revision":"start","unchanged":true}));
    assert!(t.draw().contains("用量范围 1 条 / 最近 2 条"));
    t.offer(batch(3));
    t.click(RESTORE);
    log_snapshot::refresh(&mut t.w.state);
    t.click("确认恢复");
    t.no_action();
    t.reply_read(json!({"snapshotVersion":1,"revision":"start","unchanged":true}));
    let tx = t.post("确认恢复", "restore", 3);
    let progress = t.draw();
    assert!(
        progress.contains("正在恢复暂存（本批 2 条）")
            && progress.contains("上次快照 · 用量筛选后 1 条 / 本页 1 条")
    );
    log_snapshot::confirm_clear(&mut t.w.state, Some(1));
    assert!(t.w.state.modal.is_none());
    log_snapshot::refresh(&mut t.w.state);
    assert!(t.reads.try_recv().is_err());
    assert!(
        tx.send(Ok(
            json!({"ok":true,"action":"restore","pendingRecoveryError":false})
        ))
        .is_ok()
    );
    t.draw();
    t.reply_read(snapshot("after", true));
    let page = t.draw();
    assert!(!page.contains(READ) && page.contains("用量范围 2 条 / 最近 3 条"));
    t.click("返回用量");
    assert!(t.draw().contains("匹配 2 条 / 最近 3 条"));
    t.close().await;
}

#[tokio::test]
async fn snapshot_race_and_conflict_both_require_a_new_review_and_explicit_confirmation() {
    let mut t = Rig::start().await;
    t.offer(batch(4));
    t.click(DISCARD);
    let p = label(&t.w.idle(), "确认放弃").center();
    let press = |pressed| {
        vec![
            Event::PointerMoved(p),
            Event::PointerButton {
                pos: p,
                button: PointerButton::Primary,
                pressed,
                modifiers: Modifiers::NONE,
            },
        ]
    };
    t.w.run(press(true));
    log_snapshot::refresh(&mut t.w.state);
    t.reply_read(snapshot("replacement", false));
    t.w.run(press(false));
    assert!(t.draw().contains("已变化"));
    t.no_action();
    assert!(
        t.get("重新核查")
            .send(Ok(envelope(batch(5), Value::Null)))
            .is_ok()
    );
    t.draw();
    t.click(DISCARD);
    let tx = t.post("确认放弃", "discard", 5);
    assert!(
        tx.send(Err(crate::Error::conflict(
            "fixture-pending private.invalid"
        )))
        .is_ok()
    );
    assert!(t.draw().contains("已变化"));
    t.no_action();
    assert!(t.reads.try_recv().is_err());
    assert!(
        t.get("重新核查")
            .send(Ok(envelope(batch(6), Value::Null)))
            .is_ok()
    );
    t.draw();
    t.click(DISCARD);
    t.no_action();
    let tx = t.post("确认放弃", "discard", 6);
    assert!(
        tx.send(Ok(
            json!({"ok":true,"action":"discard","pendingRecoveryError":true})
        ))
        .is_ok()
    );
    t.draw();
    t.reply_read(snapshot("remaining", false));
    assert!(t.draw().contains("本次处理已生效，仍有暂存需要核查"));
    t.close().await;
}

#[tokio::test]
async fn stale_reviews_never_survive_ownership_visibility_or_page_changes() {
    for mode in 0..4 {
        let mut t = Rig::start().await;
        t.offer(batch(7));
        t.click(RESTORE);
        match mode {
            0 => t.w.state.hidden = true,
            1 => {
                t.w.state
                    .put("auth", json!({"authenticated":true,"account":{"id":123}}))
            }
            2 => t.w.state.go_tab(Page::Monitor, 0),
            _ => t.w.state.launch.demo = true,
        }
        t.draw();
        t.no_action();
        assert!(!t.w.state.log_snapshot.recovery.active());
        t.close().await;
    }
}

#[tokio::test]
async fn consumed_and_cleared_offer_cleanup_only_without_claiming_empty_history() {
    for state in ["consumed", "cleared"] {
        let mut t = Rig::start().await;
        let mut v = batch(8);
        v["state"] = json!(state);
        v["count"] = json!(0);
        v["fileState"] = json!("same");
        v["canRestore"] = json!(false);
        v["message"] = json!(
            "上次暂存已处理，不会再次导入。可清理核对一致的原件及残留标记，不删除已入库日志或后来文件。"
        );
        t.offer(v);
        let page = t.draw();
        assert!(
            page.contains("清理残留")
                && page.contains("不代表历史为空")
                && !page.contains("可核对 0 条")
        );
        assert!(!page.contains(RESTORE) && !page.contains(DISCARD));
        t.click("清理残留");
        t.no_action();
        let tx = t.post("确认清理", "discard", 8);
        assert!(
            tx.send(Ok(
                json!({"ok":true,"action":"discard","pendingRecoveryError":false})
            ))
            .is_ok()
        );
        t.draw();
        let mut same = snapshot("cleaned", false);
        same["pendingRecoveryError"] = json!(false);
        t.reply_read(same);
        assert!(t.draw().contains("共 2 条"));
        t.close().await;
    }
}

#[tokio::test]
async fn no_inferred_permission_and_no_fallback_on_legacy_or_untrusted_receipts() {
    let mut t = Rig::start().await;
    assert!(
        t.get(READ)
            .send(Err(crate::Error::missing("fixture-pending")))
            .is_ok()
    );
    assert!(t.draw().contains("当前内核没有暂存核查入口"));
    t.click("关闭");
    t.no_action();
    for (key, invalid) in [
        ("version", json!(2)),
        ("count", json!(-1)),
        ("canRestore", json!("true")),
        ("revision", json!("ABC")),
        ("extra", json!(1)),
    ] {
        let mut body = batch(9);
        body[key] = invalid;
        t.offer(body);
        let screen = t.draw();
        assert!(
            screen.contains("无法核实") && !screen.contains(RESTORE) && !screen.contains(DISCARD)
        );
        t.click("关闭");
    }
    let mut v = batch(9);
    v["canRestore"] = json!(false);
    v["canDiscard"] = json!(false);
    v["revision"] = json!("");
    v["message"] = json!("fixture-pending private.invalid");
    t.offer(v);
    assert!(!t.draw().contains(RESTORE) && !t.draw().contains(DISCARD));
    t.click("关闭");
    for state in ["file_only", "future_state"] {
        let mut v = batch(10);
        v["state"] = json!(state);
        v["fileState"] = json!("untracked");
        v["canDiscard"] = json!(false);
        t.offer(v);
        let text = t.draw();
        assert!(
            text.contains("无法核实暂存状态") && !text.contains(RESTORE) && !text.contains(DISCARD)
        );
        t.click("关闭");
        t.no_action();
    }
    t.close().await;
}

#[tokio::test]
async fn contradictory_rechecks_drop_the_old_batch_and_never_offer_a_write() {
    let mut t = Rig::start().await;
    let hint = json!({"slot":"extraA","otherItems":1,"days":null});
    for (state, restore, discard) in [
        ("damaged", true, false),
        ("damaged", true, true),
        ("damaged", false, true),
        ("qa_future", false, false),
        ("qa_future", true, false),
        ("qa_future", false, true),
        ("qa_future", true, true),
    ] {
        t.offer_display(batch(30), hint.clone());
        let prior = t.draw();
        assert!(prior.contains(EXTRA_A) && prior.contains(RESTORE) && prior.contains(DISCARD));
        let mut v = batch(31);
        v["state"] = json!(state);
        v["fileState"] = json!("same");
        v["canRestore"] = json!(restore);
        v["canDiscard"] = json!(discard);
        if !restore && !discard {
            v["revision"] = json!("");
        }
        if state == "damaged" {
            v["count"] = json!(0);
            v["message"] = json!(
                "隔离数据未通过校验，不能恢复。若原位置仍有文件，请先移开并保管，再确认是否仅放弃库内隔离记录。"
            );
        }
        let tx = t.get("重新核查");
        assert!(tx.send(Ok(envelope(v, hint.clone()))).is_ok());
        let page = t.draw();
        assert!(page.contains("无法核实暂存状态") && page.contains("重新核查"));
        assert_no_batch_hint(&page);
        for forbidden in [
            RESTORE,
            DISCARD,
            "清理残留",
            "确认恢复",
            "确认放弃",
            "确认清理",
        ] {
            assert!(!page.contains(forbidden), "{state} 误开 {forbidden}");
        }
        t.w.key(Key::Enter, Modifiers::NONE);
        t.no_action();
        t.click("关闭");
        t.no_action();
    }
    // 只有后续重新核实通过的那批可进入二次确认。损坏原件已移开时只允许放弃。
    let mut v = batch(32);
    v["state"] = json!("damaged");
    v["canRestore"] = json!(false);
    v["count"] = json!(0);
    t.offer(v);
    let page = t.draw();
    assert!(!page.contains(RESTORE) && page.contains(DISCARD));
    t.click(DISCARD);
    t.no_action();
    t.click("取消");
    t.no_action();
    t.offer(batch(33));
    t.click(RESTORE);
    let post = t.post("确认恢复", "restore", 33);
    assert!(post.send(Err(crate::Error::bad("合成回执"))).is_ok());
    t.draw();
    t.close().await;
}

#[tokio::test]
async fn ordinary_untracked_batch_then_pending_cleanup_never_restores_twice() {
    let mut t = Rig::start().await;
    let mut v = batch(11);
    v["fileState"] = json!("untracked");
    v["message"] =
        json!("暂存缺少可核对的原库见证，无法判定是否曾清空。恢复可能让旧记录重新出现。");
    t.offer(v);
    let summary = t.draw();
    assert!(
        summary.contains("整批可能含清空前记录，不能只恢复新记录。")
            && summary.contains("无法确定哪些记录在清空前写入。")
    );
    t.click(RESTORE);
    let post = t.post("确认恢复", "restore", 11);
    assert!(
        post.send(Ok(
            json!({"ok":true,"action":"restore","pendingRecoveryError":true})
        ))
        .is_ok()
    );
    t.draw();
    let mut update = snapshot("restored", true);
    update["pendingRecoveryError"] = json!(true);
    t.reply_read(update);
    assert!(t.draw().contains("本次处理已生效，仍有暂存需要核查"));
    t.no_action();
    let mut remaining = batch(12);
    remaining["state"] = json!("consumed");
    remaining["fileState"] = json!("different");
    remaining["count"] = json!(0);
    remaining["canRestore"] = json!(false);
    remaining["message"] = json!(
        "上次暂存已处理，不会再次导入。可清理核对一致的原件及残留标记，不删除已入库日志或后来文件。"
    );
    t.offer(remaining);
    let status = t.draw();
    assert!(
        status.contains("清理残留")
            && status.contains("另一文件，会保留")
            && !status.contains(RESTORE)
    );
    t.click("清理残留");
    t.click("取消");
    t.close().await;
}

#[tokio::test]
async fn wrong_or_detached_commit_receipts_are_neither_success_nor_retry() {
    for detach in [false, true] {
        let mut t = Rig::start().await;
        t.offer(batch(13));
        t.click(RESTORE);
        let post = t.post("确认恢复", "restore", 13);
        if detach {
            t.w.state.hidden = true;
            t.draw();
            t.w.state.hidden = false;
        }
        let action = if detach { "restore" } else { "discard" };
        assert!(
            post.send(Ok(
                json!({"ok":true,"action":action,"pendingRecoveryError":false})
            ))
            .is_ok()
        );
        let view = t.draw();
        assert!(!view.contains("已恢复这批") && !view.contains("已放弃这批"));
        if !detach {
            assert!(view.contains("没有取得可核对的处理结果"));
        }
        assert!(!t.w.state.log_snapshot.recovery.writing());
        t.close().await;
    }
}

#[tokio::test]
async fn denied_and_read_only_states_do_not_create_cleanup_or_restore_permissions() {
    let mut t = Rig::start().await;
    for (name, file, discard) in [
        ("none", "missing", false),
        ("file_only", "untracked", false),
        ("unavailable", "unavailable", false),
        ("busy", "same", false),
        ("damaged", "untracked", false),
        ("damaged", "missing", true),
        ("different", "different", true),
        ("disabled", "same", true),
        ("conflict", "missing", true),
        ("capacity", "untracked", true),
        ("consumed", "same", false),
        ("cleared", "same", false),
    ] {
        let mut v = batch(14);
        v["state"] = json!(name);
        v["fileState"] = json!(file);
        v["canRestore"] = json!(false);
        v["canDiscard"] = json!(discard);
        v["message"] = json!("仅限合成状态核对");
        if !discard {
            v["revision"] = json!("");
        }
        if matches!(
            name,
            "cleared" | "consumed" | "damaged" | "busy" | "unavailable" | "file_only" | "none"
        ) {
            v["count"] = json!(0);
        }
        t.offer(v);
        let text = t.draw();
        assert!(
            !text.contains("无法核实暂存状态")
                && !text.contains(RESTORE)
                && !text.contains("清理残留")
        );
        assert_eq!(text.contains(DISCARD), discard);
        t.click("关闭");
        t.no_action();
    }
    t.close().await;
}

#[tokio::test]
async fn handled_batches_with_work_left_only_show_an_inline_receipt() {
    let mut t = Rig::start().await;
    for (n, choice, confirm, verb) in [
        (21, DISCARD, "确认放弃", "discard"),
        (22, "清理残留", "确认清理", "discard"),
        (23, RESTORE, "确认恢复", "restore"),
    ] {
        let mut v = batch(n);
        if choice != RESTORE {
            v["fileState"] = json!("different");
            v["canRestore"] = json!(false);
            v["state"] = json!("different");
            if choice != DISCARD {
                v["state"] = json!("cleared");
                v["count"] = json!(0);
            }
        }
        t.offer(v);
        t.click(choice);
        let screen = t.draw();
        if choice != RESTORE {
            assert!(screen.contains("保留原位置的另一文件") && !screen.contains("核对一致的原件"));
        }
        let post = t.post(confirm, verb, n);
        let waiting = t.draw();
        assert!(
            waiting.contains("上次快照 · 未筛选 2 条 / 本页 2 条") && waiting.contains("本页只读")
        );
        let expected = match choice {
            RESTORE => "正在恢复暂存（本批 2 条）",
            DISCARD => "正在放弃暂存（本批 2 条）",
            _ => "正在清理暂存残留",
        };
        assert!(waiting.contains(expected) && !waiting.contains("本批 0 条"));
        t.no_action();
        assert!(
            post.send(Ok(
                json!({"action":verb,"ok":true,"pendingRecoveryError":true})
            ))
            .is_ok()
        );
        t.draw();
        t.reply_read(snapshot(&format!("remaining-{n}"), false));
        let result = t.draw();
        assert!(result.contains("本次处理已生效，仍有暂存需要核查") && result.contains(READ));
        assert!(!result.contains("未完成") && !result.contains("反馈这个问题"));
        assert!(t.w.state.message.is_none());
        t.no_action();
    }
    // 上次已生效不代表下一次也生效。无法核对的回执不产生成功提示。
    t.offer(batch(24));
    t.click(RESTORE);
    let post = t.post("确认恢复", "restore", 24);
    drop(post);
    let result = t.draw();
    assert!(result.contains("没有取得可核对的处理结果") && !result.contains("已生效"));
    t.close().await;
}

#[tokio::test]
async fn confirmation_only_describes_the_verified_file_and_batch() {
    let mut t = Rig::start().await;
    for (file, label, expected) in [
        ("same", DISCARD, "待恢复记录及核对一致的原件"),
        ("missing", DISCARD, "只放弃本机隔离的这批记录"),
        ("untracked", DISCARD, "本次重新核对通过的暂存文件"),
        ("same", RESTORE, "移除核对一致的原件"),
        ("missing", RESTORE, "从本机隔离记录恢复"),
        ("untracked", RESTORE, "重新核对这份暂存文件"),
        ("missing", "清理残留", "只清理本批残留标记"),
        ("same", "清理残留", "核对一致的原件和本批残留标记"),
    ] {
        let mut v = batch(25);
        v["fileState"] = json!(file);
        if label == "清理残留" {
            v["state"] = json!("consumed");
            v["canRestore"] = json!(false);
            v["count"] = json!(0);
        }
        t.offer(v);
        t.click(label);
        let screen = t.draw();
        assert!(screen.contains(expected));
        if label != RESTORE {
            assert!(screen.contains("不可撤销") && screen.contains("不删除已入库历史"));
        }
        t.click("取消");
        t.no_action();
    }
    t.close().await;
}

#[tokio::test]
async fn the_pending_view_uses_only_verified_filtered_rows_and_cannot_be_reactivated() {
    let mut t = Rig::start().await;
    let mut updated = snapshot("changed", false);
    updated["items"][1]["outcome"] = json!("failed");
    updated["items"][1]["statusCode"] = json!(504);
    updated["items"][1]["latencyMs"] = json!(30000);
    updated["items"][1]["error"] = json!("合成错误内容");
    log_snapshot::refresh(&mut t.w.state);
    t.reply_read(updated);
    t.click("失败或断流");
    t.offer(batch(26));
    t.click(RESTORE);
    let post = t.post("确认恢复", "restore", 26);
    let waiting = t.draw();
    assert!(
        waiting.contains("上次快照 · 筛选后 1 条 / 本页 1 条")
            && waiting.contains("本页只读")
            && waiting.contains("正在恢复暂存（本批 2 条）")
            && waiting.contains("504 · 失败")
            && waiting.contains("30.00 s")
    );
    for hidden in [
        "200 · 完成",
        "合成错误内容",
        "qa-cedar",
        "预览脱敏报告",
        "核查暂存",
        "清空",
        "确认恢复",
    ] {
        assert!(!waiting.contains(hidden), "只读区域出现了 {hidden}");
    }
    t.click("504 · 失败");
    t.w.key(Key::Escape, Modifiers::NONE);
    t.no_action();
    assert!(t.w.state.log_snapshot.recovery.writing());
    log_snapshot::defer(&mut t.w.state);
    let masked = t.draw();
    assert!(masked.contains("已隐藏旧日志") && !masked.contains("504 · 失败"));
    assert!(
        masked.contains("正在更新本机暂存状态")
            && masked.contains("等待结果时请勿重复提交")
            && !masked.contains("正在恢复")
            && !masked.contains("本批")
            && !masked.contains("筛选后")
    );
    assert!(t.reads.try_recv().is_err());
    assert!(
        post.send(Err(crate::Error::conflict("fixture-pending")))
            .is_ok()
    );
    let result = t.draw();
    assert!(result.contains("原核查结果已失效") && !result.contains("本页只读"));
    t.no_action();
    t.close().await;
}

#[tokio::test]
async fn a_pending_snapshot_does_not_cross_an_owner_or_data_change() {
    for replace in [true, false] {
        let mut t = Rig::start().await;
        t.offer(batch(27));
        t.click(DISCARD);
        let post = t.post("确认放弃", "discard", 27);
        assert!(t.draw().contains("上次快照"));
        if replace {
            t.w.state.put(KEY, snapshot("other", false));
        } else {
            t.w.state
                .put("auth", json!({"authenticated":true,"account":{"id":828}}));
        }
        let hidden = t.draw();
        assert!(
            !hidden.contains("上次快照")
                && !hidden.contains("正在放弃")
                && !hidden.contains("本批")
                && hidden.contains("正在更新本机暂存状态")
                && !hidden.contains("200 · 完成")
                && hidden.contains("已隐藏旧日志")
        );
        assert!(
            post.send(Ok(
                json!({"action":"discard","ok":true,"pendingRecoveryError":true})
            ))
            .is_ok()
        );
        let result = t.draw();
        assert!(!result.contains("上次快照"));
        if !replace {
            assert!(!result.contains("已生效"));
        }
        t.close().await;
    }
}

#[tokio::test]
async fn pending_history_counts_use_the_search_and_page_not_the_batch() {
    let mut t = Rig::start().await;
    let mut data = snapshot("twenty", false);
    let rows: Vec<_> = (0..20)
        .map(|i| {
            let mut row = super::usage_log::sample(&format!("row{i}"));
            row["latencyMs"] = json!(if i < 18 { 87 } else { 1200 });
            row
        })
        .collect();
    data["total"] = json!(rows.len());
    data["items"] = json!(rows);
    log_snapshot::refresh(&mut t.w.state);
    t.reply_read(data);
    t.click("搜索模型、分组、会话、来源或状态码");
    t.w.run(vec![Event::Text("qa-orchid".into())]);
    t.click("下一页");
    let mut offer = batch(28);
    offer["count"] = json!(3);
    t.offer(offer);
    t.click(DISCARD);
    let post = t.post("确认放弃", "discard", 28);
    let text = t.draw();
    assert!(
        text.contains("正在放弃暂存（本批 3 条）")
            && text.contains("上次快照 · 筛选后 20 条 / 本页 2 条")
    );
    assert_eq!(text.matches("1.20 s").count(), 2);
    assert!(!text.contains("87 ms") && !text.contains("qa-orchid"));
    t.no_action();
    assert!(
        post.send(Err(crate::Error::conflict("fixture-pending")))
            .is_ok()
    );
    assert!(t.draw().contains("已失效"));
    t.click("关闭");
    t.click("文件");
    t.offer(batch(29));
    t.click(RESTORE);
    let _held = t.post("确认恢复", "restore", 29);
    let empty = t.draw();
    assert!(
        empty.contains("正在恢复暂存（本批 2 条）")
            && empty.contains("上次快照 · 筛选后 0 条 / 本页 0 条")
    );
    assert!(!empty.contains("1.20 s") && !empty.contains("本机时间"));
    t.close().await;
}

const MAIN: &str = "主批";
const EXTRA_A: &str = "附加 A";
const EXTRA_B: &str = "附加 B";

fn assert_no_batch_hint(text: &str) {
    for part in [
        MAIN,
        EXTRA_A,
        EXTRA_B,
        "记录日期（UTC）",
        "项待核查",
        "2026-12-28",
        "2026-12-30",
        "extraA",
        "extraB",
    ] {
        assert!(!text.contains(part), "核查上下文未清理：{part}");
    }
}

#[tokio::test]
async fn each_equal_size_batch_requires_its_own_review_hint_and_confirmation() {
    let mut t = Rig::start().await;
    for (i, slot, label, days) in [
        (2, "main", MAIN, json!(["2026-12-28", "2026-12-30"])),
        (1, "extraA", EXTRA_A, json!(["2026-12-29", "2026-12-29"])),
        (0, "extraB", EXTRA_B, Value::Null),
    ] {
        let n = 41 + i;
        t.offer_display(batch(n), json!({"slot":slot,"otherItems":i,"days":days}));
        let first = t.draw();
        let pick = label_point(&mut t.w, DISCARD);
        t.click(DISCARD);
        let second = t.draw();
        for screen in [first, second] {
            assert!(
                screen.contains(label)
                    && screen.contains("可核对 2 条")
                    && screen.contains("不表示时间先后")
            );
            assert_eq!(screen.contains("项待核查"), i > 0);
            if i > 0 {
                assert!(
                    screen.contains(&format!("另有 {i} 项待核查"))
                        && screen.contains("不是日志条数或可恢复批数")
                );
                assert!(screen.contains("记录日期（UTC）"));
            }
            match i {
                2 => assert!(screen.contains("2026-12-28 至 2026-12-30")),
                1 => assert_eq!(screen.matches("2026-12-29").count(), 1),
                _ => assert!(!screen.contains("记录日期") && !screen.contains("最后一批")),
            }
            assert!(!screen.contains(slot));
        }
        // 相同条数与相同操作时，在第一次选择的原位置再点也不能直接提交。
        t.w.click(pick.x, pick.y);
        t.no_action();
        let hold = t.post("确认放弃", "discard", n);
        assert_confirmed_label(&t.draw(), label);
        // 剩余提示为零也不能自行推断所有处理均已完成。
        assert!(
            hold.send(Ok(
                json!({"ok":true,"action":"discard","pendingRecoveryError":true})
            ))
            .is_ok()
        );
        t.draw();
        t.reply_read(snapshot(&format!("batch-{n}"), false));
        let page = t.draw();
        assert!(page.contains("已生效") && page.contains(READ));
        assert_no_batch_hint(&page);
        t.no_action();
    }
    t.close().await;
}

fn label_point(w: &mut Window, name: &str) -> Pos2 {
    texts(&w.idle())
        .into_iter()
        .rfind(|(t, _)| t == name)
        .expect("缺少暂存核查控件")
        .1
        .center()
}

#[tokio::test]
async fn invalid_or_old_envelopes_are_read_only_without_a_second_get() {
    let mut t = Rig::start().await;
    let hint = json!({"slot":"extraA","otherItems":1,"days":null});
    let version = "当前内核不支持这个核查版本。请更新 Phuket Switch 后重试。";
    let missing = "当前内核没有暂存核查入口。请更新 Phuket Switch 后重试。";
    let invalid = "核查请求不兼容或格式无效。";
    for (result, expected) in [
        (
            Err(crate::Error::bad("fixture-pending 版本不支持")),
            invalid,
        ),
        (
            Err(crate::Error::new(
                400,
                "UNSUPPORTED_RECOVERY_VERSION",
                "private.invalid",
            )),
            version,
        ),
        (Err(crate::Error::missing("private.invalid")), missing),
        (Ok(batch(51)), version),
    ] {
        assert!(t.get(READ).send(result).is_ok());
        let error = t.draw();
        assert!(error.lines().any(|s| s == expected));
        if expected == invalid {
            assert!(
                error.contains("本次核查只读取暂存状态")
                    && error.contains("客户端与内核版本是否配套")
            );
            assert!(!error.contains("请更新") && !error.contains("不支持这个核查版本"));
        }
        assert!(
            !error.contains("重新核查") && !error.contains(RESTORE) && !error.contains(DISCARD)
        );
        assert_no_batch_hint(&error);
        t.no_action();
        assert!(t.reads.try_recv().is_err());
        t.click("关闭");
    }
    for bad in [
        json!({"version":2,"review":batch(52)}),
        json!({"version":2,"review":batch(52),"display":hint,"unknown":true}),
        envelope(
            batch(52),
            json!({"slot":"extraA","otherItems":1,"days":null,"unknown":"fixture-pending"}),
        ),
        envelope(batch(52), json!({"slot":"main","otherItems":0,"days":null})),
        envelope(
            batch(52),
            json!({"slot":"extraB","otherItems":6,"days":null}),
        ),
        envelope(
            batch(52),
            json!({"slot":"extraB","otherItems":5,"days":["2026-12-30","2026-12-28"]}),
        ),
        envelope(
            batch(52),
            json!({"slot":"extraA","otherItems":0,"days":["2026-02-29","2026-02-29"]}),
        ),
    ] {
        assert!(t.get(READ).send(Ok(bad)).is_ok());
        let error = t.draw();
        assert!(
            error.contains("无法核实暂存状态")
                && !error.contains(RESTORE)
                && !error.contains(DISCARD)
        );
        assert_no_batch_hint(&error);
        t.no_action();
        t.click("关闭");
    }
    let mut denied = batch(53);
    denied["canRestore"] = json!(false);
    denied["canDiscard"] = json!(false);
    denied["revision"] = json!("");
    t.offer_display(denied, hint);
    let read_only = t.draw();
    assert!(
        read_only.contains(EXTRA_A) && !read_only.contains(RESTORE) && !read_only.contains(DISCARD)
    );
    t.click("关闭");
    t.close().await;
}

#[tokio::test]
async fn recovery_protocol_errors_discard_the_old_confirmation_without_retry() {
    let mut t = Rig::start().await;
    for (status, code, expected) in [
        (400, "INVALID_REQUEST", "核查请求不兼容或格式无效。"),
        (
            400,
            "UNSUPPORTED_RECOVERY_VERSION",
            "当前内核不支持这个核查版本",
        ),
        (404, "NOT_FOUND", "当前内核没有暂存核查入口"),
    ] {
        t.offer_display(
            batch(54),
            json!({"slot":"extraA","otherItems":1,"days":null}),
        );
        t.click(DISCARD);
        let post = t.post("确认放弃", "discard", 54);
        assert!(
            post.send(Err(crate::Error::new(status, code, marker(54))))
                .is_ok()
        );
        let text = t.draw();
        assert!(text.contains(expected) && !text.contains("重新核查") && !text.contains("已生效"));
        assert!(!text.contains("本次核查只读取") && !text.contains("版本是否配套"));
        assert_no_batch_hint(&text);
        t.click("关闭");
        assert!(t.reads.try_recv().is_err());
        t.no_action();
    }
    t.close().await;
}

#[tokio::test]
async fn only_known_preconditions_explain_a_refusal_without_changing_followup_reads() {
    let mut t = Rig::start().await;
    for (code, status, explanation) in [
        ("CONFIRM_REQUIRED", 403, "缺少明确确认，当前未获授权"),
        ("REVIEW_REQUIRED", 403, "当前核查结果未授权这次操作"),
        ("FORBIDDEN", 403, "操作返回 403，处理结果尚未核实"),
        ("OTHER", 403, "操作返回 403，处理结果尚未核实"),
        ("REVIEW_REQUIRED", 500, "没有取得可核对的处理结果"),
        ("INTERNAL", 500, "没有取得可核对的处理结果"),
    ] {
        t.offer(batch(81));
        t.click(RESTORE);
        let post = t.post("确认恢复", "restore", 81);
        let error = crate::Error::new(
            status,
            code,
            "fixture-pending private.invalid 假装授权或成功",
        );
        assert!(post.send(Err(error)).is_ok());
        let page = t.draw();
        assert!(page.contains(explanation) && page.contains("重新核查"));
        assert!(
            !page.contains("已生效") && !page.contains("确认恢复") && !page.contains("假装授权")
        );
        if status != 403 || !matches!(code, "CONFIRM_REQUIRED" | "REVIEW_REQUIRED") {
            assert!(
                page.contains("不要重复提交")
                    && !page.contains("未授权")
                    && !page.contains("未获授权")
            );
        }
        t.no_action();
        t.reply_read(json!({"snapshotVersion":1,"revision":"start","unchanged":true}));
        t.click("关闭");
        t.no_action();
    }
    t.close().await;
}

#[tokio::test]
async fn review_labels_cannot_cross_refresh_conflict_or_accounts() {
    let mut t = Rig::start().await;
    let old = json!({"slot":"extraA","otherItems":1,"days":["2026-12-28","2026-12-30"]});
    let new = json!({"slot":"extraB","otherItems":0,"days":null});
    let late = t.get(READ);
    t.click("取消");
    t.offer_display(batch(61), old.clone());
    assert!(late.send(Ok(envelope(batch(60), new.clone()))).is_err());
    t.click(RESTORE);
    assert!(t.draw().contains(EXTRA_A));
    let at = label_point(&mut t.w, "确认恢复");
    log_snapshot::refresh(&mut t.w.state);
    assert_no_batch_hint(&t.draw());
    assert_eq!(at, label_point(&mut t.w, "确认恢复"));
    t.click("确认恢复");
    t.no_action();
    t.reply_read(json!({"snapshotVersion":1,"revision":"start","unchanged":true}));
    assert!(t.draw().contains(EXTRA_A));
    assert_eq!(at, label_point(&mut t.w, "确认恢复"));
    let post = t.post("确认恢复", "restore", 61);
    assert_confirmed_label(&t.draw(), EXTRA_A);
    assert!(
        post.send(Err(crate::Error::conflict("fixture-pending")))
            .is_ok()
    );
    let error = t.draw();
    assert!(error.contains("原核查结果已失效"));
    assert_no_batch_hint(&error);
    t.no_action();
    let current = t.get("重新核查");
    assert_no_batch_hint(&t.draw());
    assert!(current.send(Ok(envelope(batch(62), new))).is_ok());
    let screen = t.draw();
    assert!(screen.contains(EXTRA_B) && !screen.contains(EXTRA_A) && !screen.contains("记录日期"));
    t.click(DISCARD);
    log_snapshot::refresh(&mut t.w.state);
    t.reply_read(snapshot("replaced", false));
    assert_no_batch_hint(&t.draw());
    t.no_action();
    t.click("关闭");
    t.offer_display(batch(63), old);
    t.click(DISCARD);
    t.w.state
        .put("auth", json!({"authenticated":true,"account":{"id":37}}));
    assert_no_batch_hint(&t.draw());
    assert!(!t.w.state.log_snapshot.recovery.open());
    t.close().await;
}

fn assert_confirmed_label(text: &str, expected: &str) {
    assert_eq!(text.matches(expected).count(), 1);
    // 只放行本轮被确认的那一个短代号，不放行日期、余项、其他批次和内部名称。
    assert_no_batch_hint(&text.replacen(expected, "", 1));
}

#[tokio::test]
async fn only_the_confirmed_label_follows_the_current_snapshot() {
    for change in ["刷新", "失焦", "切页", "换号", "新核查"] {
        let mut t = Rig::start().await;
        t.offer_display(
            batch(88),
            json!({"slot":"extraB","otherItems":1,"days":["2026-12-28","2026-12-30"]}),
        );
        t.click(RESTORE);
        let held = t.post("确认恢复", "restore", 88);
        let pending = t.draw();
        assert_confirmed_label(&pending, EXTRA_B);
        assert!(pending.contains("正在恢复") && !pending.contains("已生效"));
        assert!(
            held.send(Ok(
                json!({"ok":true,"action":"restore","pendingRecoveryError":true})
            ))
            .is_ok()
        );
        t.draw();
        t.reply_read(json!({"snapshotVersion":1,"revision":"start","unchanged":true}));
        let done = t.draw();
        assert!(done.contains("刚处理：附加 B"));
        assert_confirmed_label(&done, EXTRA_B);
        assert!(
            done.contains("本次处理已生效")
                && !done.contains("正在恢复")
                && !done.contains("已保存")
        );
        match change {
            "刷新" => {
                log_snapshot::refresh(&mut t.w.state);
                assert_no_batch_hint(&t.draw());
                t.reply_read(json!({"snapshotVersion":1,"revision":"start","unchanged":true}));
            }
            "失焦" => {
                let ctx = t.w.state.ctx.clone();
                t.w.tick += 1;
                let frame = ctx.run(
                    egui::RawInput {
                        time: Some(t.w.tick as f64 / 60.),
                        focused: false,
                        screen_rect: Some(Rect::from_min_size(Pos2::ZERO, t.w.size)),
                        ..Default::default()
                    },
                    |ctx| t.w.state.update(ctx, &mut t.w.frame),
                );
                for (s, _) in texts(&frame) {
                    assert_no_batch_hint(&s);
                }
            }
            "切页" => {
                t.w.state.go_tab(Page::Usage, 2);
                t.draw();
                t.w.state.go_tab(Page::Proxy, 5);
            }
            "换号" => {
                t.w.state
                    .put("auth", json!({"authenticated":true,"account":{"id":866}}))
            }
            _ => {
                let late = t.get(READ);
                t.click("取消");
                assert!(late.send(Ok(envelope(batch(89), Value::Null))).is_err());
            }
        }
        assert_no_batch_hint(&t.draw());
        t.no_action();
        t.close().await;
    }
}

#[tokio::test]
async fn arriving_after_snapshot_change_never_reveals_the_old_label() {
    for mode in ["数据变化", "隐藏后返回", "刷新已预约", "主动切页"] {
        let mut t = Rig::start().await;
        t.offer_display(batch(89), json!({"slot":"main","otherItems":2,"days":null}));
        t.click(DISCARD);
        let post = t.post("确认放弃", "discard", 89);
        assert_confirmed_label(&t.draw(), MAIN);
        match mode {
            "数据变化" => t.w.state.put(KEY, snapshot("other", false)),
            "隐藏后返回" => {
                t.w.state.hidden = true;
                t.draw();
                t.w.state.hidden = false;
            }
            "刷新已预约" => log_snapshot::defer(&mut t.w.state),
            _ => {
                t.w.state.go_tab(Page::Usage, 2);
                t.w.state.go_tab(Page::Proxy, 5);
            }
        }
        assert!(
            post.send(Ok(
                json!({"ok":true,"action":"discard","pendingRecoveryError":true})
            ))
            .is_ok()
        );
        assert_no_batch_hint(&t.draw());
        t.no_action();
        t.close().await;
    }
}

#[tokio::test]
async fn focus_loss_erases_the_prompt_and_never_rebinds_a_late_hint() {
    let mut t = Rig::start().await;
    let hint = json!({"slot":"extraA","otherItems":1,"days":["2026-12-28","2026-12-30"]});
    for pending in [false, true] {
        let reply = t.get(READ);
        if !pending {
            assert!(reply.send(Ok(envelope(batch(64), hint.clone()))).is_ok());
            t.draw();
            t.click(DISCARD);
            assert!(t.draw().contains(EXTRA_A));
        }
        let ctx = t.w.state.ctx.clone();
        t.w.tick += 1;
        let mut input = egui::RawInput {
            time: Some(t.w.tick as f64 / 60.),
            focused: false,
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, t.w.size)),
            ..Default::default()
        };
        input
            .viewports
            .entry(egui::ViewportId::ROOT)
            .or_default()
            .native_pixels_per_point = t.w.density;
        let frame = ctx.run(input, |ctx| t.w.state.update(ctx, &mut t.w.frame));
        for (word, _) in texts(&frame) {
            assert_no_batch_hint(&word);
        }
        assert!(!t.w.state.log_snapshot.recovery.open());
        if pending {
            assert!(reply.send(Ok(envelope(batch(65), hint.clone()))).is_err());
        }
        assert_no_batch_hint(&t.draw());
        t.no_action();
    }
    t.close().await;
}
