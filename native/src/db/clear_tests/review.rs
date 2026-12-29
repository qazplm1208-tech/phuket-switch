//! 核查只走进程内桌面调用。HTTP 用真实路由和内存请求，不开启服务或读取用户目录。
use super::*;
use axum::{body::Body, http::Request};
use tower::ServiceExt;

const PATH: &str = "/api/desktop/logs/recovery";

fn ambiguous(keep: bool) -> (tempfile::TempDir, Core) {
    let dir = temp();
    let c = Core::isolated(dir.path()).unwrap();
    fs::write(c.data.join(NAME), packet(&[entry("仅核查合成记录", 2)])).unwrap();
    staged(&c, keep);
    drop(c);
    let c = Core::isolated(dir.path()).unwrap();
    assert_eq!(c.db.logs(None, 1).unwrap()["pendingRecoveryError"], true);
    (dir, c)
}
async fn read(c: &Core) -> Value {
    let v = c.call("GET", PATH, json!({})).await.unwrap();
    assert_eq!(v["version"], 1);
    assert_eq!(v.as_object().unwrap().len(), 8);
    assert!(
        [
            "仅核查合成记录",
            "_billingOwner",
            "createdAt",
            "native-pending-logs",
            "phuket-switch.db"
        ]
        .iter()
        .all(|s| !v.to_string().contains(s))
    );
    v
}
fn action(v: &Value, name: &str) -> Value {
    json!({"action":name,"revision":v["revision"],"confirm":true})
}
async fn denied(c: &Core, p: Value, code: u16) {
    let e = c
        .call("POST", PATH, p.clone())
        .await
        .expect_err("无效请求不能成功");
    assert_eq!(e.status, code);
    if let Some(s) = p["revision"].as_str().filter(|s| !s.is_empty()) {
        assert!(!e.message.contains(s));
    }
}
#[tokio::test]
async fn desktop_only_strict_confirmation_no_http_or_assistant_path() {
    let (_dir, c) = ambiguous(false);
    let v = read(&c).await;
    assert_eq!(v["state"], "ambiguous");
    assert_eq!(v["fileState"], "missing");
    assert_eq!(v["count"], 1);
    assert!(v["canRestore"] == true && v["canDiscard"] == true);
    assert_eq!(v["revision"].as_str().unwrap().len(), 64);
    for bad in [
        Value::Null,
        json!([]),
        json!({"revision":null}),
        json!({"force":true}),
    ] {
        assert!(c.call("GET", PATH, bad).await.is_err());
    }
    for bad in [
        Value::Null,
        json!([]),
        json!({"action":"restore","revision":"x","confirm":true}),
        json!({"action":"restore","revision":"A".repeat(64),"confirm":true}),
        json!({"action":"restore","revision":"0".repeat(65),"confirm":true}),
        json!({"action":"cancel","revision":v["revision"],"confirm":true}),
        json!({"action":"restore","revision":v["revision"],"confirm":true,"force":true}),
    ] {
        denied(&c, bad, 400).await;
    }
    for confirm in [Value::Null, json!(false), json!(1), json!("true")] {
        denied(
            &c,
            json!({"action":"restore","revision":v["revision"],"confirm":confirm}),
            403,
        )
        .await;
    }
    denied(
        &c,
        json!({"action":"restore","revision":v["revision"]}),
        403,
    )
    .await;
    denied(
        &c,
        json!({"action":"restore","revision":"0".repeat(64),"confirm":true}),
        409,
    )
    .await;
    assert!(c.call("DELETE", PATH, json!({})).await.is_err());
    for method in ["GET", "HEAD", "POST", "DELETE", "PUT"] {
        for uri in [
            PATH.to_owned(),
            format!("{PATH}/"),
            format!("{PATH}?action=restore&action=discard"),
        ] {
            let req = Request::builder()
                .method(method)
                .uri(uri)
                .header("host", "127.0.0.1")
                .header("content-type", "application/json")
                .body(Body::from(if method == "POST" {
                    serde_json::to_vec(&action(&v, "restore")).unwrap()
                } else {
                    Vec::new()
                }))
                .unwrap();
            let result = crate::api::router(c.clone()).oneshot(req).await.unwrap();
            assert_eq!(result.status(), 404);
            assert_eq!(result.headers()["cache-control"], "no-store");
        }
    }
    for method in ["GET", "POST"] {
        assert!(
            crate::assistant::handle(&c, method, PATH, json!({}))
                .await
                .is_err()
        );
    }
    for path in [
        "/api/assistant/rescue",
        "/api/assistant/chat",
        "/api/assistant/decision",
    ] {
        assert!(
            c.call(
                "POST",
                path,
                json!({"action":"restore","path":PATH,"confirm":true})
            )
            .await
            .is_err()
        );
    }
    assert!(hold(&c) && rows(&c).is_empty());
    assert!(read(&c).await["revision"] == v["revision"]);
}

#[tokio::test]
async fn review_is_bound_to_one_instance_and_consumed_once() {
    for keep in [true, false] {
        let (dir, c) = ambiguous(keep);
        let v = read(&c).await;
        assert_eq!(v["fileState"], if keep { "same" } else { "missing" });
        let p = action(&v, "restore");
        let peer = Core::isolated(dir.path()).unwrap();
        denied(&peer, p.clone(), 409).await;
        drop(peer);
        let v = read(&c).await;
        let p = action(&v, "restore");
        let (a, b) = tokio::join!(
            c.call("POST", PATH, p.clone()),
            c.call("POST", PATH, p.clone())
        );
        assert_ne!(a.is_ok(), b.is_ok());
        let (ok, err) = if a.is_ok() { (a, b) } else { (b, a) };
        assert!(ok.unwrap() == json!({"ok":true,"action":"restore","pendingRecoveryError":false}));
        assert_eq!(err.err().unwrap().status, 409);
        denied(&c, p, 409).await;
        assert_eq!(read(&c).await["state"], "none");
        assert!(c.db.logs(None, 1).unwrap()["pendingRecoveryError"].is_null());
        drop(c);
        for _ in 0..2 {
            let c = Core::isolated(dir.path()).unwrap();
            assert!(!hold(&c) && !c.data.join(NAME).exists());
            assert_eq!(c.db.billing_logs(2).unwrap().len(), 1);
            assert!(c.db.billing_logs(1).unwrap().is_empty());
        }
    }
}

#[tokio::test]
async fn review_cannot_cross_a_file_change_or_remove_a_different_generation() {
    let (dir, c) = ambiguous(false);
    let old = read(&c).await;
    let path = c.data.join(NAME);
    let new = packet(&[entry("后来", 3)]);
    fs::write(&path, &new).unwrap();
    denied(&c, action(&old, "restore"), 409).await;
    let now = read(&c).await;
    assert_eq!(now["state"], "different");
    assert!(now["canRestore"] == false && now["canDiscard"] == true);
    denied(&c, action(&now, "restore"), 403).await;
    fs::rename(&path, c.data.join("留存")).unwrap();
    fs::write(&path, &new).unwrap();
    denied(&c, action(&now, "discard"), 409).await;
    let post = action(&read(&c).await, "discard");
    let result = c.call("POST", PATH, post.clone()).await.unwrap();
    assert_eq!(result["pendingRecoveryError"], true);
    assert_eq!(fs::read(&path).unwrap(), new);
    assert!(c.db.logs(None, 10).unwrap()["pendingRecoveryError"] == true);
    let incoming = read(&c).await;
    assert_eq!(incoming["state"], "ambiguous");
    assert!(rows(&c).is_empty());
    // 旧代的放弃不代表授权导入另一份没有见证的文件。
    c.call("POST", PATH, action(&incoming, "restore"))
        .await
        .unwrap();
    denied(&c, post, 409).await;
    drop(c);
    for _ in 0..2 {
        let c = Core::isolated(dir.path()).unwrap();
        assert!(c.db.billing_logs(2).unwrap().is_empty());
        assert_eq!(c.db.billing_logs(3).unwrap().len(), 1);
    }
}

#[tokio::test]
async fn an_old_confirmation_does_not_survive_disabled_logs_or_successful_clear() {
    for discard in [true, false] {
        let (dir, c) = ambiguous(true);
        let v = read(&c).await;
        let old = action(&v, "restore");
        let mut settings = c.db.get("proxySettings").unwrap();
        settings["logRequests"] = json!(false);
        c.call("PUT", "/api/proxy/settings", settings.clone())
            .await
            .unwrap();
        denied(&c, old.clone(), 409).await;
        let off = read(&c).await;
        assert_eq!(off["state"], "disabled");
        denied(&c, action(&off, "restore"), 403).await;
        if discard {
            c.call("POST", PATH, action(&off, "discard")).await.unwrap();
        } else {
            c.call("DELETE", "/api/proxy/logs", json!({}))
                .await
                .unwrap();
        }
        assert!(!hold(&c) && !c.data.join(NAME).exists());
        settings["logRequests"] = json!(true);
        c.call("PUT", "/api/proxy/settings", settings)
            .await
            .unwrap();
        denied(&c, old, 409).await;
        drop(c);
        for _ in 0..2 {
            let c = Core::isolated(dir.path()).unwrap();
            assert!(rows(&c).is_empty() && !hold(&c));
            assert!(c.db.logs(None, 10).unwrap()["pendingRecoveryError"].is_null());
        }
    }
}

#[tokio::test]
async fn startup_and_manual_commit_refusal_can_be_rechecked_without_data_loss() {
    let dir = temp();
    let c = Core::isolated(dir.path()).unwrap();
    let file = seed(&c);
    let data = fs::read(&file).unwrap();
    let before = rows(&c);
    staged(&c, true);
    c.db.0.lock().conn.execute_batch(
        "CREATE TABLE retry_proof(p TEXT REFERENCES proxy_logs(id) DEFERRABLE INITIALLY DEFERRED);
         CREATE TRIGGER reject_restore AFTER INSERT ON proxy_logs BEGIN INSERT INTO retry_proof VALUES('不存在'); END;"
    ).unwrap();
    drop(c);
    let c = Core::isolated(dir.path()).unwrap();
    assert_eq!(rows(&c), before);
    assert_eq!(c.db.logs(None, 10).unwrap()["pendingRecoveryError"], true);
    let status = read(&c).await;
    assert_eq!(status["state"], "ready");
    let post = action(&status, "restore");
    denied(&c, post.clone(), 409).await;
    assert_eq!(fs::read(&file).unwrap(), data);
    assert_eq!(rows(&c), before);
    let other = Connection::open(c.data.join("phuket-switch.db")).unwrap();
    other
        .execute_batch("DROP TRIGGER reject_restore; DROP TABLE retry_proof;")
        .unwrap();
    drop(other);
    denied(&c, post, 409).await;
    c.call("POST", PATH, action(&read(&c).await, "restore"))
        .await
        .unwrap();
    assert!(!hold(&c) && !file.exists());
    assert_eq!(c.db.billing_logs(2).unwrap().len(), 1);
    assert!(c.db.logs(None, 10).unwrap()["pendingRecoveryError"].is_null());
}

#[tokio::test]
async fn conflicting_full_and_corrupt_batches_can_only_be_explicitly_discarded() {
    for state in ["conflict", "capacity", "damaged"] {
        let (dir, c) = ambiguous(false);
        match state {
            "conflict" => c.db.add_log(&entry("仅核查合成记录", 1), Some(1)).unwrap(),
            "capacity" => fill(&c, LOG_CAPACITY),
            _ => {
                c.db.0
                    .lock()
                    .conn
                    .execute_batch("UPDATE native_log_clear_v1 SET batch=X'01'")
                    .unwrap()
            }
        }
        let before = rows(&c);
        let status = read(&c).await;
        assert_eq!(status["state"], state);
        assert!(status["canRestore"] == false && status["canDiscard"] == true);
        denied(&c, action(&status, "restore"), 403).await;
        c.call("POST", PATH, action(&status, "discard"))
            .await
            .unwrap();
        assert_eq!(before, rows(&c));
        drop(c);
        for _ in 0..2 {
            let c = Core::isolated(dir.path()).unwrap();
            assert!(!hold(&c) && rows(&c) == before);
        }
    }
}

#[tokio::test]
async fn old_clear_beats_retry_even_after_reenable_and_an_identical_insert() {
    let dir = temp();
    let c = Core::isolated(dir.path()).unwrap();
    let file = seed(&c);
    staged(&c, true);
    let old = read(&c).await;
    let peer = Connection::open(c.data.join("phuket-switch.db")).unwrap();
    peer.execute("DELETE FROM proxy_logs", []).unwrap();
    drop(peer);
    for enabled in [false, true] {
        c.db.set("proxySettings", &json!({"logRequests":enabled}))
            .unwrap();
    }
    c.db.add_log(&entry("原行", 1), Some(1)).unwrap();
    denied(&c, action(&old, "restore"), 409).await;
    let now = read(&c).await;
    assert_eq!(now["state"], "cleared");
    assert!(now["canRestore"] == false && now["canDiscard"] == true);
    denied(&c, action(&now, "restore"), 403).await;
    c.call("POST", PATH, action(&now, "discard")).await.unwrap();
    assert!(!file.exists());
    drop(c);
    for _ in 0..2 {
        let c = Core::isolated(dir.path()).unwrap();
        assert_eq!(rows(&c).len(), 1);
        assert!(c.db.billing_logs(2).unwrap().is_empty());
        assert!(!hold(&c));
    }
}

#[tokio::test(flavor = "current_thread")]
async fn waiting_confirmation_rechecks_queue_files_and_settings_without_blocking_the_runtime() {
    let (_dir, c) = ambiguous(false);
    let v = read(&c).await;
    let gate = crate::proxy::lifecycle(&c).await;
    let request = c.clone();
    let confirmation = action(&v, "restore");
    let task = tokio::spawn(async move { request.call("POST", PATH, confirmation).await });
    tokio::task::yield_now().await;
    assert!(!task.is_finished());
    c.db.set("proxySettings", &json!({"logRequests":false}))
        .unwrap();
    drop(gate);
    assert_eq!(task.await.unwrap().err().unwrap().status, 409);
    c.db.set("proxySettings", &json!({"logRequests":true}))
        .unwrap();
    let row = Db::log_record(&entry("待写", 1), Some(1)).unwrap();
    c.db.1.buffer.lock().pending.push_back(Arc::new(row));
    let busy = read(&c).await;
    assert_eq!(busy["state"], "busy");
    assert!(busy["revision"] == "" && busy["canRestore"] == false && busy["canDiscard"] == false);
    c.db.1.buffer.lock().pending.clear();
    let v = read(&c).await;
    let path = c.data.join(NAME);
    fs::create_dir(&path).unwrap();
    let blocked = read(&c).await;
    assert_eq!(blocked["state"], "unavailable");
    assert!(blocked["canRestore"] == false && blocked["canDiscard"] == false);
    denied(&c, action(&v, "discard"), 409).await;
    assert!(path.is_dir() && hold(&c));
}

#[tokio::test]
async fn full_size_manual_restore_is_bounded_and_does_not_repeat_billing() {
    let dir = temp();
    let c = Core::isolated(dir.path()).unwrap();
    let batch = (0..LOG_CAPACITY)
        .map(|i| entry(&format!("批次-{i}"), 2))
        .collect::<Vec<_>>();
    fs::write(c.data.join(NAME), packet(&batch)).unwrap();
    staged(&c, false);
    let v = read(&c).await;
    assert_eq!(v["count"], LOG_CAPACITY);
    let input = action(&v, "restore");
    c.call("POST", PATH, input.clone()).await.unwrap();
    denied(&c, input, 409).await;
    drop(c);
    for _ in 0..2 {
        let c = Core::isolated(dir.path()).unwrap();
        assert_eq!(c.db.billing_logs(2).unwrap().len(), LOG_CAPACITY);
        assert!(!hold(&c));
    }
}

#[tokio::test]
async fn cache_visibility_changes_only_when_restore_added_a_row() {
    for (name, exists, changed) in [
        ("restore", true, false),
        ("restore", false, true),
        ("discard", false, false),
    ] {
        let (_dir, c) = ambiguous(false);
        if exists {
            c.db.add_log(&entry("仅核查合成记录", 2), Some(2)).unwrap();
        }
        let v = read(&c).await;
        let result =
            c.db.resolve_pending_logs(&c, name, v["revision"].as_str().unwrap())
                .unwrap();
        assert_eq!(result["visibleChanged"], changed);
        assert_eq!(
            c.db.billing_logs(2).unwrap().len(),
            usize::from(exists || changed)
        );
    }
}
