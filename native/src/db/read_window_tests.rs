//! 只操作本轮临时库。显式在 SQLite 释放写锁之后、归还主缓存之前改变策略。
use super::*;
use rusqlite::TransactionBehavior::Immediate;

fn fixture() -> (tempfile::TempDir, Db, Connection, String, String) {
    let temp = tempfile::tempdir().unwrap();
    let db = Db::open(temp.path()).unwrap();
    let other = Connection::open(temp.path().join("phuket-switch.db")).unwrap();
    let add = |name: &str| {
        let p = db
            .create_provider(
                &json!({"name":name,"appType":"codex","protocol":"openai-responses",
            "model":"model-test","apiKey":"mock-one","baseUrl":"http://127.0.0.1"}),
            )
            .unwrap();
        p["id"].as_str().unwrap().to_owned()
    };
    let (a, b) = (add("甲"), add("乙"));
    db.set_current("codex", &a).unwrap();
    db.set_many(&[
        ("phuketSession", &json!({"account":{"id":1}})),
        ("proxyTakeover", &json!({"codex":true})),
        ("connectionAggregates", &json!({"codex":[a,b]})),
        ("directBypass", &json!({"enabled":true})),
    ])
    .unwrap();
    (temp, db, other, a, b)
}

fn pending(id: &str) -> Arc<LogRow> {
    Arc::new(Db::log_record(&json!({"id":id,"statusCode":200}), Some(1)).unwrap())
}

fn publish<'a>(db: &'a Db, main: &'a mut Inner) -> (WriteWindow<'a>, rusqlite::Transaction<'a>) {
    let Inner {
        conn,
        staging,
        cache,
        providers,
        version,
    } = main;
    let tx = conn.transaction_with_behavior(Immediate).unwrap();
    let mut window = WriteWindow {
        db,
        staging,
        cache,
        providers,
        version,
        published: false,
    };
    assert!(window.prepare(&tx).unwrap() && window.published);
    assert!(db.0.reader.lock().is_autocommit());
    (window, tx)
}

#[test]
fn external_switch_after_unlock_rejects_the_lent_settings_and_provider() {
    let (_temp, db, mut other, a, b) = fixture();
    let old = db.snapshot().unwrap();
    for &key in HOT {
        db.get(key).unwrap();
    }
    let mut main = db.0.lock();
    let (window, tx) = publish(&db, &mut main);
    assert!(Arc::ptr_eq(&old, &db.snapshot().unwrap()));
    assert!(db.current("codex").unwrap().unwrap()["id"] == a);
    assert!(db.get("directBypass").unwrap()["enabled"] == true);
    tx.execute("INSERT INTO proxy_logs VALUES('模拟','{}')", [])
        .unwrap();
    tx.commit().unwrap();
    let changed = other.transaction_with_behavior(Immediate).unwrap();
    select_current(&changed, "codex", &b).unwrap();
    changed
        .execute("UPDATE providers SET apiKey='mock-two' WHERE id=?", [&b])
        .unwrap();
    for (key, value) in [
        ("phuketSession", json!({"account":{"id":2}})),
        ("proxySettings", json!({"logRequests":false})),
        ("directBypass", json!({"enabled":false})),
        (
            "networkRouting",
            json!({"mode":"proxy","allowDirect":false,"allowProxy":true}),
        ),
        ("connectionAggregates", json!({})),
        ("proxyTakeover", json!({"codex":false})),
    ] {
        write(&changed, key, &value).unwrap();
    }
    changed.commit().unwrap();
    let check = || {
        let current = db.current("codex").unwrap().unwrap();
        assert!(current["id"] == b && current["apiKey"] == "mock-two");
        assert!(db.get("phuketSession").unwrap()["account"]["id"] == 2);
        assert!(db.get("networkRouting").unwrap()["mode"] == "proxy");
        assert!(db.get("directBypass").unwrap()["enabled"] == false);
        assert!(db.get("proxyTakeover").unwrap()["codex"] == false);
        assert!(db.get("connectionAggregates").unwrap() == json!({}));
        assert!(db.get("proxySettings").unwrap()["logRequests"] == false);
        assert!(db.1.buffer.lock().disabled);
    };
    check();
    assert!(!db.0.reader.lock().view.as_ref().unwrap().valid);
    drop(window);
    drop(main);
    assert!(db.0.reader.lock().view.is_none());
    check();
}

#[test]
fn log_switch_is_confirmed_again_after_obtaining_the_actual_write_lock() {
    let (_temp, db, other, _, _) = fixture();
    let row = pending("不能落盘");
    let mut main = db.0.lock();
    assert!(db.log_requests(&mut main).unwrap());
    db.1.buffer.lock().pending.push_back(row.clone());
    write(&other, "proxySettings", &json!({"logRequests":false})).unwrap();
    assert!(db.write_pending_batch(&mut main, &[row]).unwrap());
    assert!(db.1.buffer.lock().disabled);
    assert!(db.1.buffer.lock().pending.is_empty());
    assert_eq!(
        main.conn
            .query_row("SELECT count(*) FROM proxy_logs", [], |r| r
                .get::<_, i64>(0))
            .unwrap(),
        0
    );
    assert!(main.conn.is_autocommit() && db.0.reader.lock().view.is_none());
    drop(main);
    write(&other, "proxySettings", &json!({"logRequests":true})).unwrap();
    assert!(db.get("proxySettings").unwrap()["logRequests"] == true);
    assert!(!db.1.buffer.lock().disabled);
}

#[test]
fn cold_reads_keep_defaults_and_only_an_actual_snapshot_populates_the_main_arc() {
    let (_temp, db, other, _, _) = fixture();
    write(
        &other,
        "directDownload",
        &json!({"targets":{"claude":true}}),
    )
    .unwrap();
    write(&other, "proxySettings", &json!({"logRequests":true})).unwrap();
    let mut main = db.0.lock();
    let (window, tx) = publish(&db, &mut main);
    assert!(window.providers.is_none() && window.cache.is_empty());
    assert!(db.get("proxySettings").unwrap()["requestTimeoutMs"] == 300000);
    let raw = db.get("directDownload").unwrap();
    assert!(raw["targets"]["claude"] == true && raw["targets"]["codex"] == false);
    assert!(db.get("phuketSession").unwrap()["account"]["id"] == 1);
    let providers = db.snapshot().unwrap();
    assert!(Arc::ptr_eq(&providers, &db.snapshot().unwrap()));
    tx.rollback().unwrap();
    drop(window);
    assert!(!main.cache.contains_key("phuketSession"));
    assert!(Arc::ptr_eq(&providers, main.providers.as_ref().unwrap()));
    drop(main);
    assert!(Arc::ptr_eq(&providers, &db.snapshot().unwrap()));
}

#[test]
fn unavailable_or_failed_staging_does_not_block_logging_or_publish_an_old_view() {
    let (_temp, db, other, _, _) = fixture();
    let mut main = db.0.lock();
    let spare = main.staging.take().unwrap();
    assert!(spare.conn.is_readonly("main").unwrap());
    assert!(main.conn.is_autocommit() && db.0.reader.lock().is_readonly("main").unwrap());
    assert!(
        db.write_pending_batch(&mut main, &[pending("无备用")])
            .unwrap()
    );
    assert!(db.0.reader.lock().view.is_none());
    // 让备用连接无法开始自己的预热事务；原读连接仍必须读取新值。
    spare
        .conn
        .execute_batch("BEGIN;SELECT * FROM kv_state LIMIT 1;")
        .unwrap();
    main.staging = Some(spare);
    write(&other, "phuketSession", &json!({"account":{"id":2}})).unwrap();
    assert!(
        db.write_pending_batch(&mut main, &[pending("预热失败")])
            .unwrap()
    );
    assert!(db.0.reader.lock().view.is_none());
    assert!(db.get("phuketSession").unwrap()["account"]["id"] == 2);
    main.staging
        .as_ref()
        .unwrap()
        .conn
        .execute_batch("ROLLBACK")
        .unwrap();
    assert!(
        db.write_pending_batch(&mut main, &[pending("再次可用")])
            .unwrap()
    );
    assert!(
        db.write_pending_batch(&mut main, &[pending("再次可用")])
            .is_err()
    );
    assert!(db.0.reader.lock().view.is_none() && main.conn.is_autocommit());
    assert_eq!(
        main.conn
            .query_row("PRAGMA busy_timeout", [], |r| r.get::<_, i64>(0))
            .unwrap(),
        5000
    );
    assert_eq!(
        main.conn
            .query_row("PRAGMA synchronous", [], |r| r.get::<_, i64>(0))
            .unwrap(),
        2
    );
    drop(main);
    assert_eq!(db.logs(None, 10).unwrap()["total"], 3);
}

#[test]
fn missing_or_malformed_policy_cannot_become_a_cached_authorization() {
    let (_temp, db, other, _, _) = fixture();
    db.get("directBypass").unwrap();
    db.get("networkRouting").unwrap();
    let _old = db.snapshot().unwrap();
    other.execute_batch("BEGIN; DELETE FROM kv_state WHERE key='directBypass';UPDATE kv_state SET value='{' WHERE key='networkRouting';UPDATE providers SET availableModels='[';COMMIT;").unwrap();
    let mut main = db.0.lock();
    let (window, tx) = publish(&db, &mut main);
    assert!(
        db.get("directBypass").is_err()
            && db.get("networkRouting").is_err()
            && db.snapshot().is_err()
    );
    tx.rollback().unwrap();
    drop(window);
    assert!(main.providers.is_none());
    drop(main);
    assert!(db.get("networkRouting").is_err() && db.snapshot().is_err());
}

#[test]
fn failed_restore_and_log_trigger_cannot_publish_the_wrong_config() {
    let (_temp, db, other, a, b) = fixture();
    let restore = RestoredProvider {
        app: "codex".into(),
        id: b,
        fast: None,
    };
    let invalid = PromptSelection {
        app: "codex".into(),
        id: Some("已移除".into()),
    };
    let settings = json!({"logRequests":false});
    assert!(
        db.commit_config(&[("proxySettings", &settings)], Some(&restore), &[invalid])
            .is_err()
    );
    assert!(db.current("codex").unwrap().unwrap()["id"] == a);
    assert!(db.get("proxySettings").unwrap()["logRequests"] == true);
    other.execute_batch("CREATE TRIGGER local_edit AFTER INSERT ON proxy_logs BEGIN UPDATE kv_state SET value='null' WHERE key='phuketSession'; END;").unwrap();
    assert!(db.get("phuketSession").unwrap()["account"]["id"] == 1);
    assert!(
        db.write_pending_batch(&mut db.0.lock(), &[pending("触发更新")])
            .unwrap()
    );
    assert!(db.get("phuketSession").unwrap().is_null());
}

#[test]
fn oversized_cold_data_has_a_bounded_first_pass_and_no_extra_application_copy() {
    let (_temp, db, other, _, _) = fixture();
    let index = HOT.iter().position(|&k| k == "imagePrompt").unwrap();
    write(
        &other,
        "imagePrompt",
        &json!({"models":["m".repeat(MAX_BYTES as usize+1)]}),
    )
    .unwrap();
    other.execute_batch("WITH RECURSIVE n(i) AS (VALUES(1) UNION ALL SELECT i+1 FROM n WHERE i<257)
        INSERT INTO providers(id,appType,name,protocol,baseUrl,apiKey,isCurrent,inFailoverQueue,priority,createdAt,updatedAt)
        SELECT '手动'||i,'codex','演示','openai-responses','http://127.0.0.1','mock',0,0,100,'0','0' FROM n;").unwrap();
    let mut main = db.0.lock();
    for id in ["超限一", "超限二"] {
        assert!(db.write_pending_batch(&mut main, &[pending(id)]).unwrap());
        let staging = main.staging.as_ref().unwrap();
        assert!(staging.large_table && staging.oversized[index]);
        assert!(main.providers.is_none() && !main.cache.contains_key("imagePrompt"));
    }
    drop(main);
    assert_eq!(db.snapshot().unwrap().len(), 259);
    assert_eq!(
        db.get("imagePrompt").unwrap()["models"][0]
            .as_str()
            .unwrap()
            .len(),
        MAX_BYTES as usize + 1
    );
}
