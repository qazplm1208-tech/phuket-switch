//! 快照只在临时库和进程内管理路由验证，不监听端口，不访问用户日志。
use super::*;
use crate::Core;
use axum::{body::Body, http::Request};
use tower::ServiceExt;

const PATH: &str = "/api/desktop/logs/snapshot";

fn isolated() -> (tempfile::TempDir, Core) {
    let dir = tempfile::tempdir_in(std::env::current_exe().unwrap().parent().unwrap()).unwrap();
    let core = Core::isolated(dir.path()).unwrap();
    (dir, core)
}

async fn read(core: &Core, prior: Option<&str>) -> Value {
    let params = prior.map_or_else(|| json!({}), |v| json!({"revision":v}));
    core.call("GET", PATH, params).await.unwrap()
}

async fn changed(core: &Core, prior: Option<&str>) -> String {
    let mut view = read(core, prior).await;
    let map = view.as_object_mut().unwrap();
    assert_eq!(map.remove("snapshotVersion"), Some(json!(1)));
    assert_eq!(map.remove("unchanged"), Some(json!(false)));
    let Value::String(key) = map.remove("revision").unwrap() else {
        panic!("遗漏日志标记")
    };
    assert!(key.len() == 64 && key.bytes().all(|b| b.is_ascii_hexdigit()));
    assert!(prior != Some(&key));
    assert!(view == core.db.logs(None, LOG_CAPACITY).unwrap());
    key
}

async fn stable(core: &Core, key: &str) {
    let result = read(core, Some(key)).await;
    assert!(result == json!({"snapshotVersion":1,"revision":key,"unchanged":true}));
}

#[tokio::test]
async fn marker_is_instance_local_and_private_with_no_public_fallback() {
    let (dir, core) = isolated();
    let empty = changed(&core, None).await;
    stable(&core, &empty).await;
    assert!(read(&core, None).await["items"].is_array());
    core.db
        .add_log(&json!({"id":"旧编号","model":"演示"}), Some(7))
        .unwrap();
    let previous = changed(&core, Some(&empty)).await;
    stable(&core, &previous).await;
    let plain = core
        .call("GET", "/api/proxy/logs", json!({"limit":1000}))
        .await
        .unwrap();
    assert!(
        plain.get("revision").is_none()
            && plain.get("unchanged").is_none()
            && plain.get("snapshotVersion").is_none()
    );
    assert!(
        core.call("GET", "/api/proxy/logs", json!({"revision":previous}))
            .await
            .is_err()
    );
    for bad in [
        json!({"limit":1000}),
        json!({"cursor":"无效"}),
        json!({"revision":123}),
        json!({"revision":[]}),
        json!({"revision":"a".repeat(161)}),
        json!({"revision":"含空格 标记"}),
    ] {
        assert!(core.call("GET", PATH, bad).await.is_err());
    }
    for method in ["GET", "HEAD", "POST"] {
        let req = Request::builder()
            .method(method)
            .uri(PATH)
            .header("host", "127.0.0.1")
            .body(Body::empty())
            .unwrap();
        assert_eq!(
            crate::api::router(core.clone())
                .oneshot(req)
                .await
                .unwrap()
                .status(),
            404
        );
    }
    core.close().await;
    drop(core);
    let reopened = Core::isolated(dir.path()).unwrap();
    let fresh = changed(&reopened, Some(&previous)).await;
    stable(&reopened, &fresh).await;
    reopened.close().await;
}

#[tokio::test]
async fn same_size_external_edit_order_and_invalid_rows_cannot_reuse_old_results() {
    let (_dir, c) = isolated();
    let external = Connection::open(c.data.join("phuket-switch.db")).unwrap();
    let entry =
        |i| json!({"id":format!("row-{i}"),"createdAt":"2026-12-29T00:00:00Z","latencyMs":123});
    for i in 0..5 {
        c.db.add_log(&entry(i), Some(i % 2)).unwrap();
    }
    let key = changed(&c, None).await;
    let raw: String = external
        .query_row(
            "SELECT metadata FROM proxy_logs WHERE id='row-2'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    let revised = raw.replace("\"latencyMs\":123", "\"latencyMs\":124");
    assert!(raw != revised && raw.len() == revised.len());
    external
        .execute(
            "UPDATE proxy_logs SET metadata=? WHERE id='row-2'",
            [&revised],
        )
        .unwrap();
    let key = changed(&c, Some(&key)).await;
    // 交换中间行，最大行号、行数、每行内容与时间均未改变。
    external.execute_batch("BEGIN; UPDATE proxy_logs SET rowid=-1 WHERE id='row-1';
        UPDATE proxy_logs SET rowid=2 WHERE id='row-2'; UPDATE proxy_logs SET rowid=3 WHERE rowid=-1; COMMIT;").unwrap();
    let key = changed(&c, Some(&key)).await;
    assert_eq!(
        c.db.logs(Some("row-1"), 1).unwrap()["items"][0]["id"],
        "row-2"
    );
    assert_eq!(c.db.billing_logs(0).unwrap().len(), 3);
    assert_eq!(c.db.billing_logs(1).unwrap().len(), 2);
    stable(&c, &key).await;
    external
        .execute("UPDATE proxy_logs SET metadata='{' WHERE id='row-2'", [])
        .unwrap();
    assert!(c.call("GET", PATH, json!({"revision":key})).await.is_err());
    external
        .execute(
            "UPDATE proxy_logs SET metadata=? WHERE id='row-2'",
            [revised],
        )
        .unwrap();
    stable(&c, &key).await;
    external.execute_batch("CREATE TRIGGER refuse_clear BEFORE DELETE ON proxy_logs BEGIN SELECT RAISE(ABORT,'仅本机测试'); END;").unwrap();
    assert!(
        c.call("DELETE", "/api/proxy/logs", json!({}))
            .await
            .is_err()
    );
    stable(&c, &key).await;
    external.execute_batch("DROP TRIGGER refuse_clear").unwrap();
    c.call("DELETE", "/api/proxy/logs", json!({}))
        .await
        .unwrap();
    let empty = changed(&c, Some(&key)).await;
    stable(&c, &empty).await;
    c.close().await;
}

#[tokio::test]
async fn write_and_recovery_warnings_are_part_of_the_snapshot() {
    let (_dir, c) = isolated();
    let item = json!({"id":"同号","error":"HTTP 429 请稍候"});
    c.db.add_log(&item, None).unwrap();
    let initial = changed(&c, None).await;
    // 唯一约束使本次后台写入失败；已有行完全没变，只有提示改变。
    c.db.record_response(&item, None);
    c.db.flush_logs().await;
    let failed = changed(&c, Some(&initial)).await;
    assert_eq!(c.db.logs(None, 1).unwrap()["logWriteFailures"], 1);
    c.db.note_log_error();
    let recovery = changed(&c, Some(&failed)).await;
    stable(&c, &recovery).await;
    c.db.clear_history(&c).unwrap();
    let cleared = changed(&c, Some(&recovery)).await;
    let now = read(&c, None).await;
    assert!(
        now["logWriteFailures"].is_null()
            && now["pendingRecoveryError"].is_null()
            && now["total"] == 0
    );
    stable(&c, &cleared).await;
    c.close().await;
}

#[tokio::test]
async fn pending_rows_match_the_full_page_and_do_not_double_count_on_flush() {
    let (_dir, c) = isolated();
    let lock = Connection::open(c.data.join("phuket-switch.db")).unwrap();
    c.db.add_log(&json!({"id":"旧行"}), Some(1)).unwrap();
    lock.execute_batch("BEGIN IMMEDIATE").unwrap();
    for i in 0..LOG_CAPACITY {
        c.db.record_response(&json!({"id":format!("等待-{i}"),"statusCode":200}), Some(2));
    }
    assert_eq!(c.db.billing_logs(2).unwrap().len(), LOG_CAPACITY);
    assert!(c.db.billing_logs(1).unwrap().is_empty());
    let prior = read(&c, None).await;
    assert_eq!(prior["items"][0]["id"], "等待-999");
    assert_eq!(prior["total"], LOG_CAPACITY);
    lock.execute_batch("ROLLBACK").unwrap();
    c.db.flush_logs().await;
    let next = read(&c, prior["revision"].as_str()).await;
    // 如果未到待写提示阈值，纯粹从内存转到磁盘不是内容变化。
    assert_eq!(next["unchanged"], prior["pendingLogWrites"].is_null());
    assert!(c.db.logs(None, LOG_CAPACITY).unwrap()["items"] == prior["items"]);
    c.close().await;
}

#[tokio::test(flavor = "current_thread")]
async fn waiting_for_the_database_does_not_block_the_async_worker_or_enqueue() {
    let (_dir, c) = isolated();
    let db = c.db.clone();
    let (locked, ready) = std::sync::mpsc::channel();
    let (release, gate) = std::sync::mpsc::channel();
    let holder = std::thread::spawn(move || {
        let _db = db.0.lock();
        locked.send(()).unwrap();
        gate.recv_timeout(Duration::from_secs(3)).is_ok()
    });
    ready.recv().unwrap();
    let reader = c.clone();
    let pending = tokio::spawn(async move { read(&reader, None).await });
    tokio::task::yield_now().await;
    c.db.record_response(&json!({"id":"入队未阻塞"}), None);
    assert!(!pending.is_finished());
    assert!(release.send(()).is_ok() && holder.join().unwrap());
    assert_eq!(pending.await.unwrap()["total"], 1);
    c.db.flush_logs().await;
    c.close().await;
}
