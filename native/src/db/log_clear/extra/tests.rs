//! 同一隔离目录的多次真实写锁退出。只使用合成元数据和数字归属。
use super::*;
use serde_json::json;
use std::{
    fs,
    path::{Path, PathBuf},
};
const API: &str = "/api/desktop/logs/recovery";

fn tmp() -> tempfile::TempDir {
    tempfile::Builder::new()
        .prefix("pending-batches-")
        .tempdir_in(std::env::current_exe().unwrap().parent().unwrap())
        .unwrap()
}
fn paths(root: &Path) -> [PathBuf; 3] {
    [
        "native-pending-logs.jsonl",
        "native-pending-logs-2.batch",
        "native-pending-logs-3.batch",
    ]
    .map(|n| root.join("data").join(n))
}
fn row(n: i64) -> Value {
    json!({"id":format!("批-{n}"),"createdAt":"2026-12-30T08:00:00Z","statusCode":200,
           "requestBody":"不应保存","apiKey":"不应保存"})
}
fn lock(c: &Core) -> Connection {
    let peer = Connection::open(c.data.join("phuket-switch.db")).unwrap();
    peer.execute_batch("BEGIN IMMEDIATE").unwrap();
    peer
}
async fn queue(dir: &Path, owner: i64) {
    let c = Core::isolated(dir).unwrap();
    let peer = lock(&c);
    c.db.record_response(&row(owner), Some(owner));
    c.db.close_logs(&c).await.unwrap();
    c.db.close_logs(&c).await.unwrap();
    assert!(c.db.1.buffer.lock().pending.is_empty());
    peer.execute_batch("ROLLBACK").unwrap();
}
async fn inspect(c: &Core) -> Value {
    let v = c.call("GET", API, json!({})).await.unwrap();
    assert_eq!(v.as_object().unwrap().len(), 8);
    assert!(!v.to_string().contains("批-"));
    v
}
async fn decide(c: &Core, v: &Value, act: &str) -> Result<Value> {
    c.call(
        "POST",
        API,
        json!({"action":act,"revision":v["revision"],"confirm":true}),
    )
    .await
}
fn count(c: &Core, n: i64) -> usize {
    c.db.billing_logs(n).unwrap().len()
}

#[tokio::test]
async fn three_unknown_exits_require_three_specific_authorizations() {
    let dir = tmp();
    let files = paths(dir.path());
    queue(dir.path(), 1).await;
    let first = fs::read(&files[0]).unwrap();
    let review_core = Core::isolated(dir.path()).unwrap();
    let stale = inspect(&review_core).await;
    queue(dir.path(), 2).await;
    let second = fs::read(&files[1]).unwrap();
    assert_eq!(
        decide(&review_core, &stale, "discard")
            .await
            .unwrap_err()
            .status,
        409
    );
    queue(dir.path(), 3).await;
    assert_eq!(fs::read(&files[0]).unwrap(), first);
    assert_eq!(fs::read(&files[1]).unwrap(), second);
    for (i, path) in files.iter().enumerate() {
        let data = fs::read(path).unwrap();
        assert_eq!(data.starts_with(LOG_HEADER), i == 0);
        assert!(!String::from_utf8_lossy(&data).contains("不应保存"));
        if i != 0 {
            assert!(data.starts_with(HEADERS[i - 1]));
        }
    }
    drop(review_core);
    let c = Core::isolated(dir.path()).unwrap();
    assert_eq!(c.db.logs(None, 1000).unwrap()["total"], 0);
    for (i, act) in ["restore", "discard", "restore"].into_iter().enumerate() {
        let info = inspect(&c).await;
        assert_eq!(info["state"], "ambiguous");
        assert_eq!(info["count"], 1);
        let result = decide(&c, &info, act).await.unwrap();
        assert_eq!(result.as_object().unwrap().len(), 3);
        assert_eq!(result["pendingRecoveryError"], i != 2);
        assert_eq!(decide(&c, &info, act).await.unwrap_err().status, 409);
        for (j, file) in files.iter().enumerate() {
            assert_eq!(file.exists(), j > i);
        }
    }
    drop(c);
    for _ in 0..2 {
        let c = Core::isolated(dir.path()).unwrap();
        assert_eq!((count(&c, 1), count(&c, 2), count(&c, 3)), (1, 0, 1));
        assert_eq!(inspect(&c).await["state"], "none");
    }
}

#[tokio::test]
async fn fourth_batch_fails_visibly_and_can_reuse_a_released_main_position() {
    let dir = tmp();
    for i in 1..=3 {
        queue(dir.path(), i).await;
    }
    let files = paths(dir.path());
    let before = files.each_ref().map(|p| fs::read(p).unwrap());
    let c = Core::isolated(dir.path()).unwrap();
    let db = lock(&c);
    c.db.record_response(&row(4), Some(4));
    let error = c.db.close_logs(&c).await.expect_err("槽满必须返回错误");
    assert_eq!(error.status, 409);
    assert!(error.message.contains("重试"));
    assert_eq!(count(&c, 4), 1);
    assert!(files.each_ref().map(|p| fs::read(p).unwrap()) == before);
    db.execute_batch("ROLLBACK").unwrap();
    let other = Core::isolated(dir.path()).unwrap();
    let main = inspect(&other).await;
    decide(&other, &main, "discard").await.unwrap();
    let second = inspect(&other).await;
    let locked = lock(&c);
    c.db.close_logs(&c).await.unwrap();
    locked.execute_batch("ROLLBACK").unwrap();
    assert_eq!(
        decide(&other, &second, "discard").await.unwrap_err().status,
        409
    );
    assert!(fs::read_to_string(&files[0]).unwrap().contains("批-4"));
    assert!(fs::read(&files[1]).unwrap() == before[1] && fs::read(&files[2]).unwrap() == before[2]);
    let now = inspect(&other).await;
    decide(&other, &now, "restore").await.unwrap();
    assert_eq!(
        (
            count(&other, 1),
            count(&other, 2),
            count(&other, 3),
            count(&other, 4)
        ),
        (0, 0, 0, 1)
    );
}

#[tokio::test]
async fn all_clear_rolls_back_all_slots_before_retry() {
    let dir = tmp();
    for i in 1..=3 {
        queue(dir.path(), i).await;
    }
    let files = paths(dir.path());
    let saved = files.each_ref().map(|p| fs::read(p).unwrap());
    let c = Core::isolated(dir.path()).unwrap();
    c.db.add_log(&row(4), Some(4)).unwrap();
    let other = Connection::open(c.data.join("phuket-switch.db")).unwrap();
    other.execute_batch("CREATE TABLE refusal(p TEXT REFERENCES proxy_logs(id) DEFERRABLE INITIALLY DEFERRED); INSERT INTO refusal VALUES('批-4')").unwrap();
    let previous = inspect(&c).await;
    assert_eq!(c.db.clear_history(&c).unwrap_err().status, 409);
    assert_eq!(count(&c, 4), 1);
    assert!(files.each_ref().map(|p| fs::read(p).unwrap()) == saved);
    assert!(receipt(&other, 0).unwrap().is_none() && receipt(&other, 1).unwrap().is_none());
    other.execute_batch("DROP TABLE refusal").unwrap();
    c.call("DELETE", "/api/proxy/logs", json!({}))
        .await
        .unwrap();
    assert!(!files.iter().any(|p| p.exists()));
    assert_eq!(
        decide(&c, &previous, "restore").await.unwrap_err().status,
        409
    );
    drop(c);
    for _ in 0..2 {
        let c = Core::isolated(dir.path()).unwrap();
        assert_eq!(c.db.logs(None, 2).unwrap()["total"], 0);
        assert_eq!(inspect(&c).await["state"], "none");
    }
}

#[cfg(windows)]
#[tokio::test]
async fn cleanup_receipts_block_replay_when_old_code_clears_or_files_are_locked() {
    use std::os::windows::fs::OpenOptionsExt;
    for clear_all in [true, false] {
        let dir = tmp();
        queue(dir.path(), 1).await;
        let c = Core::isolated(dir.path()).unwrap();
        c.db.add_log(&row(4), Some(4)).unwrap();
        drop(c);
        queue(dir.path(), 2).await;
        let paths = paths(dir.path());
        let held = fs::OpenOptions::new()
            .read(true)
            .share_mode(1)
            .open(&paths[1])
            .unwrap();
        let c = Core::isolated(dir.path()).unwrap();
        assert_eq!(count(&c, 2), 1);
        let other = Connection::open(c.data.join("phuket-switch.db")).unwrap();
        assert!(receipt(&other, 0).unwrap().is_some());
        if clear_all {
            c.db.clear_history(&c).unwrap();
            assert_eq!(c.db.logs(None, 1).unwrap()["pendingRecoveryError"], true);
        } else {
            other.execute("DELETE FROM proxy_logs", []).unwrap();
        }
        drop(c);
        drop(held);
        for _ in 0..2 {
            let c = Core::isolated(dir.path()).unwrap();
            assert_eq!(count(&c, 2), 0);
            assert!(!paths[1].exists());
            assert!(receipt(&other, 0).unwrap().is_none());
        }
    }
}

#[tokio::test]
async fn foreign_file_or_link_never_becomes_a_target() {
    let dir = tmp();
    queue(dir.path(), 1).await;
    let files = paths(dir.path());
    let orig = fs::read(&files[0]).unwrap();
    fs::hard_link(&files[0], &files[1]).unwrap();
    queue(dir.path(), 2).await;
    assert!(files[2].exists());
    let c = Core::isolated(dir.path()).unwrap();
    assert!(c.db.clear_history(&c).is_err());
    assert_eq!(fs::read(&files[0]).unwrap(), orig);
    assert_eq!(fs::read(&files[1]).unwrap(), orig);
    let view = inspect(&c).await;
    assert_eq!(view["count"], 1);
    assert!(decide(&c, &view, "discard").await.unwrap()["pendingRecoveryError"] == true);
    assert!(!files[2].exists());
    assert!(fs::read(&files[1]).unwrap() == orig);
}

#[tokio::test]
async fn three_full_batches_do_not_extend_the_database_or_the_live_queue() {
    let dir = tmp();
    for n in 1..=3 {
        let c = Core::isolated(dir.path()).unwrap();
        let peer = lock(&c);
        for i in 0..LOG_CAPACITY {
            let mut v = row(n);
            v["id"] = json!(format!("批-{n}-{i}"));
            c.db.record_response(&v, Some(n));
        }
        assert_eq!(c.db.1.buffer.lock().pending.len(), LOG_CAPACITY);
        c.db.close_logs(&c).await.unwrap();
        peer.execute_batch("ROLLBACK").unwrap();
    }
    let c = Core::isolated(dir.path()).unwrap();
    let main = inspect(&c).await;
    assert_eq!(main["count"], LOG_CAPACITY);
    assert!(decide(&c, &main, "restore").await.unwrap()["pendingRecoveryError"] == true);
    let baseline = c.db.logs(None, LOG_CAPACITY).unwrap()["items"].clone();
    for left in [true, false] {
        let v = inspect(&c).await;
        assert_eq!(v["state"], "capacity");
        assert_eq!(v["count"], LOG_CAPACITY);
        assert_eq!(decide(&c, &v, "restore").await.unwrap_err().status, 403);
        assert_eq!(
            decide(&c, &v, "discard").await.unwrap()["pendingRecoveryError"],
            left
        );
        assert!(c.db.logs(None, LOG_CAPACITY).unwrap()["items"] == baseline);
    }
    assert_eq!(count(&c, 1), LOG_CAPACITY);
    assert_eq!(count(&c, 2) + count(&c, 3), 0);
}

#[tokio::test]
async fn extra_slots_do_not_revive_after_a_legacy_clear() {
    // 先跑无证据原件，再跑带单向标记的新批。两种情况下附加槽的原见证都独立生效。
    for legacy in [true, false] {
        verify_legacy_clear(legacy).await;
    }
}

async fn verify_legacy_clear(legacy: bool) {
    let dir = tmp();
    queue(dir.path(), 1).await;
    if legacy {
        let path = &paths(dir.path())[0];
        let raw = fs::read(path).unwrap();
        let old = project(&raw[LOG_HEADER.len()..]).unwrap().unwrap();
        fs::write(path, [LOG_HEADER, old.as_slice()].concat()).unwrap();
    }
    let c = Core::isolated(dir.path()).unwrap();
    c.db.add_log(&row(4), Some(4)).unwrap();
    drop(c);
    queue(dir.path(), 2).await;
    let other = Connection::open(dir.path().join("data/phuket-switch.db")).unwrap();
    other.execute("DELETE FROM proxy_logs", []).unwrap();
    let c = Core::isolated(dir.path()).unwrap();
    assert_eq!(count(&c, 2), 0);
    let current = inspect(&c).await;
    if legacy {
        assert_eq!(current["state"], "ambiguous");
        assert_eq!(current["canRestore"], true);
    } else {
        assert_eq!(current["state"], "cleared");
        assert_eq!(current["canRestore"], false);
        assert_eq!(
            decide(&c, &current, "restore").await.unwrap_err().status,
            403
        );
    }
    assert!(decide(&c, &current, "discard").await.unwrap()["pendingRecoveryError"] == true);
    let old = inspect(&c).await;
    assert_eq!(old["state"], "cleared");
    assert_eq!(decide(&c, &old, "restore").await.unwrap_err().status, 403);
    assert!(decide(&c, &old, "discard").await.unwrap()["pendingRecoveryError"] == false);
    assert_eq!(c.db.logs(None, 1).unwrap()["total"], 0);
}
