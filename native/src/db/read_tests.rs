//! 只用空白临时库。由通道控制写锁释放次序，不靠猜测机器速度判断是否阻塞。
use super::*;
use std::{sync::mpsc, thread};

fn fixture() -> (tempfile::TempDir, Db, String, String) {
    let temp = tempfile::tempdir().unwrap();
    let db = Db::open(temp.path()).unwrap();
    let add = |name: &str| {
        let row = db
            .create_provider(&json!({
                "appType":"codex","name":name,"protocol":"openai-responses",
                "baseUrl":"http://127.0.0.1","apiKey":"mock-old","model":"同名模型"
            }))
            .unwrap();
        row["id"].as_str().unwrap().to_owned()
    };
    let (a, b) = (add("甲"), add("乙"));
    db.set_current("codex", &a).unwrap();
    db.set_many(&[
        ("proxySettings", &json!({"logRequests":true})),
        ("directDownload", &json!({"targets":{"codex":true}})),
        ("antigravityModelBindings", &json!({"模拟":a})),
        ("phuketSession", &json!({"account":{"id":1}})),
    ])
    .unwrap();
    (temp, db, a, b)
}

fn while_busy(db: &Db, writing_log: bool, check: impl FnOnce()) {
    let db = db.clone();
    let (held, ready) = mpsc::channel();
    let (done, release) = mpsc::channel();
    let holder = thread::spawn(move || {
        let mut main = db.0.lock();
        let tx = writing_log.then(|| {
            let tx = main
                .conn
                .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
                .unwrap();
            tx.execute("INSERT INTO proxy_logs VALUES('已写','{}')", [])
                .unwrap();
            tx
        });
        held.send(()).unwrap();
        let read_first = release.recv_timeout(Duration::from_secs(5)).is_ok();
        if let Some(tx) = tx {
            tx.commit().unwrap();
        }
        read_first
    });
    ready.recv().unwrap();
    check();
    let _ = done.send(());
    assert!(holder.join().unwrap(), "配置读取等待了日志写锁");
}

#[test]
fn held_log_commit_allows_reads_and_keeps_the_primary_snapshot() {
    let (_temp, db, a, _) = fixture();
    let hot = db.snapshot().unwrap();
    let keys = [
        "proxySettings",
        "proxyTakeover",
        "phuketSession",
        "directDownload",
        "antigravityModelBindings",
    ];
    let expected = keys.map(|k| db.get(k).unwrap());
    while_busy(&db, true, || {
        for (key, want) in keys.into_iter().zip(expected) {
            assert!(
                db.get(key).unwrap() == want,
                "{key} 读取与原默认合并规则不同"
            );
        }
        let read = db.snapshot().unwrap();
        assert!(read == hot && db.current("codex").unwrap().unwrap()["id"] == a);
        assert!(
            provider_view(&db.provider(&a).unwrap())
                .get("apiKey")
                .is_none()
        );
        let weak = Arc::downgrade(&read);
        drop(read);
        assert!(weak.upgrade().is_none(), "额外的连接不应保留含凭据的结果");
    });
    assert!(Arc::ptr_eq(&hot, &db.snapshot().unwrap()));
    let reader = db.0.reader.lock();
    assert!(reader.is_autocommit() && reader.is_readonly("main").unwrap());
    for sql in ["PRAGMA busy_timeout", "PRAGMA trusted_schema"] {
        assert_eq!(
            reader.query_row(sql, [], |r| r.get::<_, i64>(0)).unwrap(),
            0
        );
    }
}

#[tokio::test]
async fn external_commit_changes_the_binding_and_disables_pending_logs() {
    let (temp, db, a, b) = fixture();
    let prior = db.snapshot().unwrap();
    let session = db.get("phuketSession").unwrap();
    let mut other = Connection::open(temp.path().join("phuket-switch.db")).unwrap();
    while_busy(&db, false, || {
        db.record_response(&json!({"id":"待写"}), Some(1));
        assert_eq!(db.1.buffer.lock().pending.len(), 1);
        let tx = other.transaction().unwrap();
        select_current(&tx, "codex", &b).unwrap();
        tx.execute("UPDATE providers SET apiKey='mock-new' WHERE id=?", [&b])
            .unwrap();
        write(&tx, "proxySettings", &json!({"logRequests":false})).unwrap();
        write(&tx, "antigravityModelBindings", &json!({"模拟":b})).unwrap();
        write(&tx, "phuketSession", &json!({"account":{"id":2}})).unwrap();
        assert!(db.get("phuketSession").unwrap() == session);
        assert!(db.snapshot().unwrap() == prior);
        assert!(db.get("proxySettings").unwrap()["logRequests"] == true);
        assert!(db.get("antigravityModelBindings").unwrap()["模拟"] == a);
        tx.commit().unwrap();
        let selected = db.current("codex").unwrap().unwrap();
        assert!(selected["id"] == b && selected["apiKey"] == "mock-new");
        assert!(db.get("phuketSession").unwrap()["account"]["id"] == 2);
        assert!(db.get("antigravityModelBindings").unwrap()["模拟"] == b);
        assert!(db.get("proxySettings").unwrap()["logRequests"] == false);
        db.record_response(&json!({"id":"禁用后"}), Some(2));
        assert!(db.1.buffer.lock().pending.is_empty());
    });
    db.flush_logs().await;
    assert!(db.logs(None, 10).unwrap()["total"] == 0);
    assert!(db.current("codex").unwrap().unwrap()["id"] == b);
    assert!(db.get("phuketSession").unwrap()["account"]["id"] == 2);
    assert!(!Arc::ptr_eq(&prior, &db.snapshot().unwrap()));
    db.set("proxySettings", &json!({"logRequests":true}))
        .unwrap();
    db.record_response(&json!({"id":"新行","requestBody":"禁止留存"}), Some(2));
    db.flush_logs().await;
    assert!(db.billing_logs(1).unwrap().is_empty());
    let visible = db.billing_logs(2).unwrap();
    assert!(
        visible.len() == 1 && visible[0]["id"] == "新行" && visible[0].get("requestBody").is_none()
    );
}

#[test]
fn malformed_external_changes_never_fall_back_to_old_policy_or_key() {
    let (temp, db, a, _) = fixture();
    let other = Connection::open(temp.path().join("phuket-switch.db")).unwrap();
    assert!(db.provider(&a).is_ok() && db.get("proxyTakeover").is_ok());
    while_busy(&db, false, || {
        other
            .execute_batch(
                "BEGIN; UPDATE kv_state SET value='{' WHERE key='proxyTakeover';
            UPDATE providers SET availableModels='[' WHERE isCurrent=1; COMMIT;",
            )
            .unwrap();
        assert!(db.get("proxyTakeover").is_err());
        assert!(db.provider(&a).is_err());
    });
    assert!(db.get("proxyTakeover").is_err());
    assert!(db.snapshot().is_err());
}

#[test]
fn failed_and_successful_config_switches_publish_only_the_committed_selection() {
    let (_temp, db, a, b) = fixture();
    let route = RestoredProvider {
        app: "codex".into(),
        id: b.clone(),
        fast: None,
    };
    let invalid = PromptSelection {
        app: "codex".into(),
        id: Some("无此预设".into()),
    };
    let cfg = json!({"logRequests":false});
    let items = [("proxySettings", &cfg), ("phuketSession", &Value::Null)];
    assert!(db.commit_config(&items, Some(&route), &[invalid]).is_err());
    while_busy(&db, false, || {
        assert!(db.current("codex").unwrap().unwrap()["id"] == a);
        assert!(db.get("phuketSession").unwrap()["account"]["id"] == 1);
        assert!(db.get("proxySettings").unwrap()["logRequests"] == true);
    });
    db.commit_config(&items, Some(&route), &[]).unwrap();
    db.update_provider(&b, &json!({"apiKey":"mock-new"}))
        .unwrap();
    db.delete_provider(&a).unwrap();
    while_busy(&db, false, || {
        assert!(db.provider(&a).is_err());
        let current = db.current("codex").unwrap().unwrap();
        assert!(current["id"] == b && current["apiKey"] == "mock-new");
        assert!(db.get("phuketSession").unwrap().is_null());
        assert!(db.get("proxySettings").unwrap()["logRequests"] == false);
    });
    assert!(db.1.buffer.lock().disabled);
}

#[test]
fn older_reader_cannot_undo_a_concurrent_disable() {
    let (_temp, db, _, _) = fixture();
    // 暂停在旧设置已读出、尚未更新队列开关的位置，同时让写方完成 SQLite 提交。
    let reader = db.0.reader.lock();
    let old = state(&reader, "proxySettings").unwrap();
    assert!(old["logRequests"] == true);
    let writer = db.clone();
    let background = thread::spawn(move || {
        writer
            .set("proxySettings", &json!({"logRequests":false}))
            .unwrap();
    });
    let start = Instant::now();
    while state(&reader, "proxySettings").unwrap()["logRequests"] != false {
        assert!(
            start.elapsed() < Duration::from_secs(10),
            "配置提交未能完成"
        );
        thread::sleep(Duration::from_millis(1));
    }
    // 写方仍持有主锁，读方只能尝试它，不能反过来阻塞。旧开关必须先于新开关发布。
    assert!(db.0.main.try_lock().is_none());
    db.update_log_switch(&old);
    drop(reader);
    background.join().unwrap();
    assert!(db.1.buffer.lock().disabled);
}
