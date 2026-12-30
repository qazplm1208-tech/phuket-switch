//! 合成关闭、写入拒绝和禁用：已发布原件与尚未获准落盘的内存必须分开。
use super::*;
use crate::Core;
use std::fs;

const PATH: &str = "/api/desktop/logs/recovery";
fn temp() -> tempfile::TempDir {
    tempfile::Builder::new()
        .prefix("b32-retry-")
        .tempdir_in(std::env::current_exe().unwrap().parent().unwrap())
        .unwrap()
}
fn file_bytes(dir: &Path) -> [Option<Vec<u8>>; 3] {
    [
        "native-pending-logs.jsonl",
        "native-pending-logs-2.batch",
        "native-pending-logs-3.batch",
    ]
    .map(|name| fs::read(dir.join("data").join(name)).ok())
}
fn add(c: &Core, owner: i64) {
    c.db.record_response(
        &json!({"id":format!("批-{owner}"),"statusCode":200,"requestBody":"不保存"}),
        Some(owner),
    );
}
fn busy(c: &Core) -> Connection {
    let other = Connection::open(c.data.join("phuket-switch.db")).unwrap();
    other.execute_batch("BEGIN IMMEDIATE").unwrap();
    other
}
async fn seed(dir: &Path) {
    for owner in 1..=3 {
        let c = Core::isolated(dir).unwrap();
        let other = busy(&c);
        add(&c, owner);
        c.db.close_logs(&c).await.unwrap();
        other.execute_batch("ROLLBACK").unwrap();
    }
}
fn count(c: &Core, owner: i64) -> usize {
    c.db.billing_logs(owner).unwrap().len()
}
fn enabled(c: &Core, value: bool) {
    let mut p = c.db.get("proxySettings").unwrap();
    p["logRequests"] = json!(value);
    c.db.set("proxySettings", &p).unwrap();
}

#[tokio::test]
async fn refused_and_silently_ignored_rows_are_not_forgotten() {
    for statement in ["SELECT RAISE(IGNORE)", "SELECT RAISE(ABORT,'模拟拒绝')"] {
        let dir = temp();
        let c = Core::isolated(dir.path()).unwrap();
        // 明确的原库末行才能授权自动补写；旧版清空空表的反例另测。
        c.db.add_log(&json!({"id":"原库末行"}), Some(9)).unwrap();
        let other = Connection::open(c.data.join("phuket-switch.db")).unwrap();
        other
            .execute_batch(&format!(
                "CREATE TRIGGER refuse BEFORE INSERT ON proxy_logs BEGIN {statement};END;"
            ))
            .unwrap();
        add(&c, 1);
        add(&c, 2);
        c.db.flush_logs().await;
        let view = c.db.logs(None, 10).unwrap();
        assert_eq!(view["logWriteFailures"], 2);
        assert_eq!(view["total"], 1);
        assert_eq!(view["items"][0]["id"], "原库末行");
        assert_eq!(c.db.1.buffer.lock().unsaved.len(), 2);
        other.execute_batch("DROP TRIGGER refuse").unwrap();
        c.db.close_logs(&c).await.unwrap();
        c.db.close_logs(&c).await.unwrap();
        assert!(c.db.1.buffer.lock().unsaved.is_empty());
        assert!(file_bytes(dir.path()).iter().all(Option::is_none));
        drop(c);
        for _ in 0..2 {
            let c = Core::isolated(dir.path()).unwrap();
            assert_eq!((count(&c, 1), count(&c, 2)), (1, 1));
        }
    }
}

#[tokio::test]
async fn a_persistent_database_failure_preserves_the_exit_file_for_retry() {
    let dir = temp();
    let c = Core::isolated(dir.path()).unwrap();
    c.db.add_log(&json!({"id":"已有"}), Some(1)).unwrap();
    let other = Connection::open(c.data.join("phuket-switch.db")).unwrap();
    other.execute_batch("CREATE TRIGGER deny BEFORE INSERT ON proxy_logs BEGIN SELECT RAISE(ABORT,'拒绝'); END;").unwrap();
    add(&c, 2);
    c.db.flush_logs().await;
    c.db.close_logs(&c).await.unwrap();
    let original = file_bytes(dir.path());
    assert!(original[0].is_some());
    drop(c);
    let c = Core::isolated(dir.path()).unwrap();
    assert!(c.db.logs(None, 1).unwrap()["pendingRecoveryError"] == true);
    assert_eq!(file_bytes(dir.path()), original);
    assert_eq!(count(&c, 2), 0);
    other.execute_batch("DROP TRIGGER deny").unwrap();
    drop(c);
    let c = Core::isolated(dir.path()).unwrap();
    assert_eq!(count(&c, 2), 1);
    assert!(file_bytes(dir.path()).iter().all(Option::is_none));
}

#[tokio::test]
async fn full_slots_keep_the_original_core_retryable_after_writer_unlocks() {
    let dir = temp();
    seed(dir.path()).await;
    let files = file_bytes(dir.path());
    let c = Core::isolated(dir.path()).unwrap();
    let other = busy(&c);
    add(&c, 4);
    for _ in 0..2 {
        assert_eq!(c.db.close_logs(&c).await.unwrap_err().status, 409);
        assert_eq!(c.db.1.buffer.lock().pending.len(), 1);
        assert_eq!(file_bytes(dir.path()), files);
    }
    other.execute_batch("ROLLBACK").unwrap();
    c.db.close_logs(&c).await.unwrap();
    c.db.close_logs(&c).await.unwrap();
    assert_eq!(file_bytes(dir.path()), files);
    assert!(c.db.1.buffer.lock().pending.is_empty());
    assert_eq!(count(&c, 4), 1);
    assert_eq!(c.db.logs(None, 10).unwrap()["total"], 1);
}

#[tokio::test]
async fn disabled_restart_preserves_files_not_rejected_or_disabled_memory() {
    let dir = temp();
    seed(dir.path()).await;
    let saved = file_bytes(dir.path());
    let c = Core::isolated(dir.path()).unwrap();
    let initial = c.db.pending_log_review(&c).unwrap();
    let other = Connection::open(c.data.join("phuket-switch.db")).unwrap();
    other
        .execute_batch(
            "CREATE TRIGGER deny BEFORE INSERT ON proxy_logs BEGIN SELECT RAISE(FAIL,'拒绝');END;",
        )
        .unwrap();
    add(&c, 4);
    c.db.flush_logs().await;
    assert_eq!(c.db.1.buffer.lock().unsaved.len(), 1);
    enabled(&c, false);
    assert!(c.db.1.buffer.lock().unsaved.is_empty());
    add(&c, 5);
    other.execute_batch("DROP TRIGGER deny").unwrap();
    assert_eq!(
        c.db.resolve_pending_logs(&c, "restore", initial["revision"].as_str().unwrap())
            .unwrap_err()
            .status,
        409
    );
    c.db.close_logs(&c).await.unwrap();
    drop(c);
    for _ in 0..2 {
        let c = Core::isolated(dir.path()).unwrap();
        let v = c.call("GET", PATH, json!({})).await.unwrap();
        assert_eq!(v["state"], "disabled");
        assert_eq!(
            c.db.resolve_pending_logs(&c, "restore", v["revision"].as_str().unwrap())
                .unwrap_err()
                .status,
            403
        );
        assert_eq!(c.db.logs(None, 100).unwrap()["total"], 0);
        assert_eq!(file_bytes(dir.path()), saved);
    }
    let c = Core::isolated(dir.path()).unwrap();
    enabled(&c, true);
    for _ in 0..3 {
        let v = c.db.pending_log_review(&c).unwrap();
        assert_eq!(v["state"], "ambiguous");
        c.db.resolve_pending_logs(&c, "restore", v["revision"].as_str().unwrap())
            .unwrap();
    }
    assert_eq!(c.db.logs(None, 10).unwrap()["total"], 3);
    assert_eq!((count(&c, 4), count(&c, 5)), (0, 0));
    assert!(file_bytes(dir.path()).iter().all(Option::is_none));
}

#[tokio::test]
async fn explicit_clear_removes_failed_memory_and_prevents_a_late_save() {
    let dir = temp();
    let c = Core::isolated(dir.path()).unwrap();
    c.db.add_log(&json!({"id":"批-2"}), Some(1)).unwrap();
    add(&c, 2);
    c.db.flush_logs().await;
    assert_eq!(c.db.1.buffer.lock().unsaved.len(), 1);
    c.db.clear_history(&c).unwrap();
    c.db.close_logs(&c).await.unwrap();
    drop(c);
    let next = Core::isolated(dir.path()).unwrap();
    assert_eq!(next.db.logs(None, 10).unwrap()["total"], 0);
    assert!(file_bytes(dir.path()).iter().all(Option::is_none));
}

#[test]
fn synchronous_fallback_retains_failed_rows_and_obeys_the_switch() {
    let dir = temp();
    let c = Core::isolated(dir.path()).unwrap();
    // 原库已有同代见证，重试时仍应保留原行为。
    c.db.add_log(&json!({"id":"原库末行"}), Some(9)).unwrap();
    let other = Connection::open(c.data.join("phuket-switch.db")).unwrap();
    other
        .execute_batch(
            "CREATE TRIGGER deny BEFORE INSERT ON proxy_logs BEGIN SELECT RAISE(IGNORE); END;",
        )
        .unwrap();
    add(&c, 1);
    assert_eq!(c.db.1.buffer.lock().unsaved.len(), 1);
    enabled(&c, false);
    add(&c, 2);
    assert!(c.db.1.buffer.lock().unsaved.is_empty());
    enabled(&c, true);
    add(&c, 3);
    other.execute_batch("DROP TRIGGER deny;").unwrap();
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    rt.block_on(c.db.close_logs(&c)).unwrap();
    assert_eq!((count(&c, 1), count(&c, 2), count(&c, 3)), (0, 0, 1));
}

#[tokio::test]
async fn failed_memory_and_active_queue_share_the_same_capacity() {
    let dir = temp();
    let c = Core::isolated(dir.path()).unwrap();
    let other = Connection::open(c.data.join("phuket-switch.db")).unwrap();
    other.execute_batch("CREATE TRIGGER deny BEFORE INSERT ON proxy_logs BEGIN SELECT RAISE(ABORT,'拒绝'); END;").unwrap();
    for n in 0..LOG_CAPACITY {
        add(&c, n as i64);
    }
    c.db.flush_logs().await;
    add(&c, 2000);
    {
        let q = c.db.1.buffer.lock();
        assert_eq!(q.unsaved.len(), LOG_CAPACITY);
        assert!(q.pending.is_empty() && !q.active);
        assert_eq!(q.failed, LOG_CAPACITY + 1);
    }
    enabled(&c, false);
    assert!(c.db.1.buffer.lock().unsaved.is_empty());
    c.db.close_logs(&c).await.unwrap();
    assert!(file_bytes(dir.path()).iter().all(Option::is_none));
}
