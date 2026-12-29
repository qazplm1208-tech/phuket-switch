//! 专用临时库。只让本机原生队列在外部写锁下正常退出，不启动代理或访问用户配置。
use super::*;
use serde_json::json;
use std::{
    fs,
    path::{Path, PathBuf},
};

const NAME: &str = "native-pending-logs.jsonl";
fn temporary() -> tempfile::TempDir {
    tempfile::Builder::new()
        .prefix("ordinary-logs-")
        .tempdir_in(std::env::current_exe().unwrap().parent().unwrap())
        .unwrap()
}
fn item(id: &str) -> Value {
    json!({"id":id,"statusCode":200,"createdAt":"2026-12-30T06:10:00Z"})
}
async fn queue(root: &Path, n: usize) -> PathBuf {
    let c = Core::isolated(root).unwrap();
    c.db.add_log(&item("旧库行"), Some(1)).unwrap();
    let peer = Connection::open(c.data.join("phuket-switch.db")).unwrap();
    peer.execute_batch("BEGIN IMMEDIATE;").unwrap();
    for i in 0..n {
        c.db.record_response(&item(&format!("暂存-{i}")), Some(2));
    }
    c.db.close_logs(&c).await.unwrap();
    peer.execute_batch("ROLLBACK;").unwrap();
    let path = c.data.join(NAME);
    assert!(path.is_file());
    path
}
fn roll(c: &Core) {
    let mut db = c.db.0.lock();
    let tx = db.conn.transaction().unwrap();
    for i in 0..LOG_CAPACITY {
        let row = Db::log_record(&item(&format!("后来-{i}")), Some(3)).unwrap();
        tx.execute(
            "INSERT INTO proxy_logs(id,metadata) VALUES(?,?)",
            params![row.id, row.body],
        )
        .unwrap();
    }
    tx.execute(
        "DELETE FROM proxy_logs WHERE rowid <= (SELECT max(rowid)-1000 FROM proxy_logs)",
        [],
    )
    .unwrap();
    tx.commit().unwrap();
}
#[cfg(windows)]
#[tokio::test]
async fn committed_but_unremovable_is_cleanup_only_after_old_clear_or_rollover() {
    use std::os::windows::fs::OpenOptionsExt;
    use windows_sys::Win32::Storage::FileSystem::FILE_SHARE_READ;
    for action in ["留存", "清空", "清空后再写", "轮转"] {
        let dir = temporary();
        let path = queue(dir.path(), 1).await;
        let orig = fs::read(&path).unwrap();
        let held = fs::OpenOptions::new()
            .read(true)
            .share_mode(FILE_SHARE_READ)
            .open(&path)
            .unwrap();
        let c = Core::isolated(dir.path()).unwrap();
        let status = c.db.pending_log_review(&c).unwrap();
        assert_eq!(status["state"], "consumed");
        assert!(status["canRestore"] == false && status["canDiscard"] == true);
        assert_eq!(c.db.billing_logs(2).unwrap().len(), 1);
        let guard = read(&c.db.0.lock().conn).unwrap().unwrap();
        assert!(guard.consumed() && guard.batch.is_none());
        assert!(c.db.recover_logs(&c).is_err());
        assert_eq!(c.db.billing_logs(2).unwrap().len(), 1);
        assert_eq!(fs::read(&path).unwrap(), orig);
        drop(held);
        if action.starts_with("清空") {
            let other = Connection::open(c.data.join("phuket-switch.db")).unwrap();
            other.execute("DELETE FROM proxy_logs", []).unwrap();
            if action == "清空后再写" {
                c.db.add_log(&item("后来"), Some(3)).unwrap();
            }
        } else if action == "轮转" {
            roll(&c);
        }
        let before = c.db.logs(None, 1000).unwrap()["items"].clone();
        drop(c);
        for _ in 0..2 {
            let c = Core::isolated(dir.path()).unwrap();
            assert_eq!(c.db.logs(None, 1000).unwrap()["items"], before);
            assert_eq!(
                c.db.billing_logs(2).unwrap().len(),
                usize::from(action == "留存")
            );
            assert!(c.db.logs(None, 2).unwrap()["pendingRecoveryError"].is_null());
            assert!(!path.exists() && read(&c.db.0.lock().conn).unwrap().is_none());
        }
    }
}

#[tokio::test]
async fn a_refused_or_read_only_import_never_creates_a_false_receipt() {
    let dir = temporary();
    let path = queue(dir.path(), 2).await;
    let data = fs::read(&path).unwrap();
    let db = dir.path().join("data/phuket-switch.db");
    let other = Connection::open(&db).unwrap();
    other.execute_batch("CREATE TRIGGER skip BEFORE INSERT ON proxy_logs WHEN NEW.id='暂存-1' BEGIN SELECT RAISE(IGNORE); END;").unwrap();
    let c = Core::isolated(dir.path()).unwrap();
    assert_eq!(c.db.logs(None, 4).unwrap()["total"], 1);
    assert!(c.db.logs(None, 4).unwrap()["pendingRecoveryError"] == true);
    assert!(read(&c.db.0.lock().conn).unwrap().is_none());
    other.execute_batch("DROP TRIGGER skip").unwrap();
    drop(other);
    let ro = Connection::open_with_flags(&db, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
    let snap = files::pending_snapshot(&c).unwrap().unwrap();
    assert!(recover_file(&ro, &c, &snap).is_err());
    assert!(read(&ro).unwrap().is_none());
    assert_eq!(fs::read(&path).unwrap(), data);
    drop(ro);
    drop(c);
    for _ in 0..2 {
        let c = Core::isolated(dir.path()).unwrap();
        assert_eq!(c.db.billing_logs(2).unwrap().len(), 2);
        assert!(!path.exists());
    }
}

#[tokio::test]
async fn a_first_unread_batch_cannot_displace_later_rows() {
    let root = temporary();
    let c = Core::isolated(root.path()).unwrap();
    let file = queue(root.path(), 24).await;
    let original = fs::read(&file).unwrap();
    roll(&c);
    let current = c.db.logs(None, 1000).unwrap()["items"].clone();
    drop(c);
    for _ in 0..2 {
        let again = Core::isolated(root.path()).unwrap();
        assert_eq!(again.db.logs(None, 1000).unwrap()["items"], current);
        assert_eq!(again.db.billing_logs(3).unwrap().len(), 1000);
        assert_eq!(again.db.billing_logs(2).unwrap().len(), 0);
        assert_eq!(fs::read(&file).unwrap(), original);
        assert_eq!(
            again.db.logs(None, 5).unwrap()["pendingRecoveryError"],
            true
        );
    }
}

#[tokio::test]
async fn prior_clear_with_identical_reinsert_has_no_permission_to_restore() {
    let root = temporary();
    let path = queue(root.path(), 1).await;
    let other = Connection::open(path.parent().unwrap().join("phuket-switch.db")).unwrap();
    let (id, raw): (String, String) = other
        .query_row("SELECT id,metadata FROM proxy_logs", [], |r| {
            Ok((r.get(0)?, r.get(1)?))
        })
        .unwrap();
    other.execute("DELETE FROM proxy_logs", []).unwrap();
    other
        .execute(
            "INSERT INTO proxy_logs(id,metadata) VALUES(?,?)",
            params![id, raw],
        )
        .unwrap();
    drop(other);
    for _ in 0..2 {
        let c = Core::isolated(root.path()).unwrap();
        let info = c.db.pending_log_review(&c).unwrap();
        assert_eq!(info["state"], "cleared");
        assert_eq!(info["canRestore"], false);
        assert!(c.db.billing_logs(2).unwrap().is_empty());
        assert!(path.exists());
        let denied =
            c.db.resolve_pending_logs(&c, "restore", info["revision"].as_str().unwrap())
                .expect_err("旧代文件不能复活");
        assert_eq!(denied.status, 403);
    }
    let c = Core::isolated(root.path()).unwrap();
    let info = c.db.pending_log_review(&c).unwrap();
    c.db.resolve_pending_logs(&c, "discard", info["revision"].as_str().unwrap())
        .unwrap();
    assert!(!path.exists());
    assert_eq!(c.db.billing_logs(1).unwrap().len(), 1);
}

#[tokio::test]
async fn absent_or_changed_witness_requires_confirmation_and_preserves_later_rows() {
    for kind in ["旧格式", "改过内容", "后来追加", "丢失代次"] {
        let dir = temporary();
        let path = queue(dir.path(), 1).await;
        let other = Connection::open(path.parent().unwrap().join("phuket-switch.db")).unwrap();
        match kind {
            "旧格式" => {
                let row = Db::log_record(&item("暂存-0"), Some(2)).unwrap();
                fs::write(&path, [LOG_HEADER, row.body.as_bytes(), b"\n"].concat()).unwrap();
            }
            "改过内容" => {
                let s = fs::read_to_string(&path).unwrap();
                fs::write(&path, s.replace("暂存-0", "暂存-9")).unwrap();
            }
            "后来追加" => {
                other
                    .execute(
                        "INSERT INTO proxy_logs VALUES('后来',?)",
                        [Db::log_record(&item("后来"), Some(3)).unwrap().body],
                    )
                    .unwrap();
            }
            _ => other
                .execute_batch("DROP TRIGGER native_log_epoch_rotate_v1;")
                .unwrap(),
        }
        drop(other);
        let before = fs::read(&path).unwrap();
        let c = Core::isolated(dir.path()).unwrap();
        assert!(c.db.billing_logs(2).unwrap().is_empty());
        let info = c.db.pending_log_review(&c).unwrap();
        assert_eq!(info["state"], "ambiguous");
        assert_eq!(info["fileState"], "untracked");
        assert!(info["canRestore"] == true && info["canDiscard"] == true);
        assert_eq!(fs::read(&path).unwrap(), before);
        let key = info["revision"].as_str().unwrap();
        c.db.resolve_pending_logs(&c, "restore", key).unwrap();
        assert!(c.db.resolve_pending_logs(&c, "restore", key).is_err());
        assert_eq!(c.db.billing_logs(2).unwrap().len(), 1);
        assert_eq!(
            c.db.billing_logs(3).unwrap().len(),
            usize::from(kind == "后来追加")
        );
        assert!(!path.exists());
    }
}

#[tokio::test]
async fn later_file_is_not_consumed_by_an_earlier_receipt() {
    let dir = temporary();
    let c = Core::isolated(dir.path()).unwrap();
    let file = queue(dir.path(), 1).await;
    let snap = files::pending_snapshot(&c).unwrap().unwrap();
    let receipt = {
        let mut db = c.db.0.lock();
        let tx = db.conn.transaction().unwrap();
        let h = consume(&tx, snap.stamp).unwrap();
        tx.commit().unwrap();
        h
    };
    fs::rename(&file, file.with_extension("old")).unwrap();
    fs::write(&file, &snap.bytes).unwrap();
    assert!(recover(&c.db.0.lock().conn, &c, &receipt).is_err());
    let v = c.db.pending_log_review(&c).unwrap();
    assert_eq!(v["state"], "consumed");
    assert_eq!(v["fileState"], "different");
    assert_eq!(v["canRestore"], false);
    let result =
        c.db.resolve_pending_logs(&c, "discard", v["revision"].as_str().unwrap())
            .unwrap();
    assert_eq!(result["pendingRecoveryError"], true);
    assert_eq!(fs::read(&file).unwrap(), snap.bytes);
    assert_eq!(c.db.billing_logs(2).unwrap().len(), 0);
}
