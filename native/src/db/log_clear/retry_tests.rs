//! 旧核清空后，原件的删除失败不是重新准备或导入它的授权。
use super::*;
use serde_json::json;
use std::{fs, path::PathBuf};

const API: &str = "/api/desktop/logs/recovery";
fn refuse(c: &Core) {
    c.db.0
        .lock()
        .conn
        .execute_batch(
            "CREATE TABLE refusal(p TEXT REFERENCES proxy_logs(id) DEFERRABLE INITIALLY DEFERRED);
         INSERT INTO refusal VALUES('保留行');",
        )
        .unwrap();
}

fn expired(later: bool) -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::Builder::new()
        .prefix("log-clear-retry-")
        .tempdir_in(std::env::current_exe().unwrap().parent().unwrap())
        .unwrap();
    let c = Core::isolated(dir.path()).unwrap();
    c.db.add_log(&json!({"id":"保留行"}), Some(1)).unwrap();
    let file = c.data.join("native-pending-logs.jsonl");
    let item = json!({"id":"已清空","createdAt":"2026-12-30T06:10:00Z","_billingOwner":2});
    fs::write(
        &file,
        [LOG_HEADER, item.to_string().as_bytes(), b"\n"].concat(),
    )
    .unwrap();
    refuse(&c);
    assert_eq!(c.db.clear_history(&c).unwrap_err().status, 409);
    let other = Connection::open(c.data.join("phuket-switch.db")).unwrap();
    other
        .execute_batch("DROP TABLE refusal; DELETE FROM proxy_logs;")
        .unwrap();
    if later {
        c.db.add_log(&json!({"id":"保留行","statusCode":201}), Some(3))
            .unwrap();
    }
    (dir, file)
}

async fn still_cleared(c: &Core, later: bool) {
    let info = c.call("GET", API, json!({})).await.unwrap();
    assert_eq!(info["state"], "cleared");
    assert_eq!(info["fileState"], "same");
    assert!(info["canRestore"] == false && info["canDiscard"] == true);
    assert_eq!(
        c.call(
            "POST",
            API,
            json!({"action":"restore","confirm":true,"revision":info["revision"]})
        )
        .await
        .expect_err("旧批次不应允许恢复")
        .status,
        403
    );
    assert!(
        read(&c.db.0.lock().conn)
            .unwrap()
            .is_some_and(|row| row.batch.is_none())
    );
    assert!(c.db.billing_logs(2).unwrap().is_empty());
    assert_eq!(c.db.billing_logs(3).unwrap().len(), usize::from(later));
}

#[tokio::test]
async fn failed_clear_cannot_rearm_an_expired_source() {
    let (dir, file) = expired(true);
    let bytes = fs::read(&file).unwrap();
    let c = Core::isolated(dir.path()).unwrap();
    still_cleared(&c, true).await;
    refuse(&c);
    for _ in 0..2 {
        let error = c
            .call("DELETE", "/api/proxy/logs", json!({}))
            .await
            .expect_err("延迟外键应拒绝提交");
        assert_eq!(error.status, 409);
        assert_eq!(fs::read(&file).unwrap(), bytes);
        still_cleared(&c, true).await;
    }
    c.db.0
        .lock()
        .conn
        .execute_batch("DROP TABLE refusal")
        .unwrap();
    drop(c);
    for _ in 0..2 {
        let c = Core::isolated(dir.path()).unwrap();
        still_cleared(&c, true).await;
    }
    let c = Core::isolated(dir.path()).unwrap();
    c.db.clear_history(&c).unwrap();
    assert!(!file.exists() && read(&c.db.0.lock().conn).unwrap().is_none());
    drop(c);
    assert_eq!(
        Core::isolated(dir.path())
            .unwrap()
            .db
            .logs(None, 1)
            .unwrap()["total"],
        0
    );
}

#[cfg(windows)]
#[tokio::test]
async fn file_busy_must_not_change_cleared_to_ready_or_ambiguous() {
    use std::os::windows::fs::OpenOptionsExt;
    use windows_sys::Win32::Storage::FileSystem::FILE_SHARE_READ;
    for later in [false, true] {
        let (dir, file) = expired(later);
        let c = Core::isolated(dir.path()).unwrap();
        let reader = fs::OpenOptions::new()
            .read(true)
            .share_mode(FILE_SHARE_READ)
            .open(&file)
            .unwrap();
        assert!(c.db.clear_history(&c).is_err());
        drop(reader);
        still_cleared(&c, later).await;
        drop(c);
        for _ in 0..2 {
            let again = Core::isolated(dir.path()).unwrap();
            still_cleared(&again, later).await;
        }
    }
}

#[tokio::test]
async fn another_generation_needs_its_own_decision_even_when_bytes_match() {
    let (dir, file) = expired(true);
    let old = file.with_extension("old");
    fs::rename(&file, &old).unwrap();
    let bytes = fs::read(&old).unwrap();
    fs::write(&file, &bytes).unwrap();
    let c = Core::isolated(dir.path()).unwrap();
    let info = c.db.pending_log_review(&c).unwrap();
    assert_eq!(info["fileState"], "different");
    assert_eq!(c.db.clear_history(&c).unwrap_err().status, 409);
    assert_eq!(fs::read(&file).unwrap(), bytes);
    assert_eq!(fs::read(&old).unwrap(), bytes);
    fs::rename(&file, file.with_extension("new")).unwrap();
    fs::rename(&old, &file).unwrap();
    refuse(&c);
    assert!(c.db.clear_history(&c).is_err());
    still_cleared(&c, true).await;
}

#[test]
fn non_in_place_rollback_rebinds_only_the_verified_tombstone() {
    let (dir, file) = expired(true);
    let c = Core::isolated(dir.path()).unwrap();
    let db = c.db.0.lock();
    let old = read(&db.conn).unwrap().unwrap();
    let bytes = fs::read(&file).unwrap();
    fs::rename(&file, file.with_extension("old")).unwrap();
    fs::write(&file, bytes).unwrap();
    // 模拟非原位撤销已经取得的新描述符；不允许对后来修改的凭据重绑。
    let stamp = files::pending_snapshot(&c).unwrap().unwrap().stamp;
    assert_ne!(stamp, old.source);
    rebind(&db.conn, Some(&old), stamp).unwrap();
    let rebound = read(&db.conn).unwrap().unwrap();
    assert!(rebound.batch.is_none() && rebound.source == stamp);
    assert!(rebind(&db.conn, Some(&old), old.source).is_err());
    assert!(read(&db.conn).unwrap().as_ref() == Some(&rebound));
}
