//! 清空只对本机日志生效。所有文件、连接和恢复操作都在独立的临时数据目录内。
use super::*;
use crate::{Core, configs::files};
use std::{fs, io::Write, path::PathBuf};

fn fixture() -> (tempfile::TempDir, Core, PathBuf, Vec<u8>) {
    let dir = tempfile::tempdir_in(std::env::current_exe().unwrap().parent().unwrap()).unwrap();
    let core = Core::isolated(dir.path()).unwrap();
    for i in 0..4 {
        core.db
            .add_log(&json!({"id":format!("本地-{i}")}), Some(3))
            .unwrap();
    }
    let path = core.data.join("native-pending-logs.jsonl");
    let saved = json!({"id":"待恢复","createdAt":"2026-12-29T12:00:00Z","_billingOwner":7});
    let mut bytes = LOG_HEADER.to_vec();
    writeln!(bytes, "{saved}").unwrap();
    log_clear::origin::attach(&core.db.0.lock().conn, &mut bytes).unwrap();
    (dir, core, path, bytes)
}

#[tokio::test]
async fn partial_refusal_silent_skip_and_commit_failure_keep_the_original() {
    for (sql, staged) in [
        (
            "CREATE TRIGGER stop BEFORE DELETE ON proxy_logs WHEN OLD.id='本地-2' BEGIN SELECT RAISE(FAIL,'停止'); END;",
            true,
        ),
        (
            "CREATE TRIGGER stop BEFORE DELETE ON proxy_logs WHEN OLD.id='本地-2' BEGIN SELECT RAISE(FAIL,'停止'); END;",
            false,
        ),
        (
            "CREATE TRIGGER stop BEFORE DELETE ON proxy_logs WHEN OLD.id='本地-2' BEGIN SELECT RAISE(IGNORE); END;",
            true,
        ),
        (
            "CREATE TABLE proof(p TEXT REFERENCES proxy_logs(id) DEFERRABLE INITIALLY DEFERRED); INSERT INTO proof VALUES('本地-1');",
            true,
        ),
    ] {
        let (dir, core, file, bytes) = fixture();
        let other = Connection::open(core.data.join("phuket-switch.db")).unwrap();
        other.execute_batch(sql).unwrap();
        if staged {
            fs::write(&file, &bytes).unwrap();
        }
        core.db.note_log_error();
        let before = core.db.logs(None, 20).unwrap();
        let error = core
            .call("DELETE", "/api/proxy/logs", json!({}))
            .await
            .unwrap_err();
        assert_eq!(error.status, 409);
        assert_eq!(core.db.logs(None, 20).unwrap(), before);
        assert_eq!(
            fs::read(&file).ok().as_deref(),
            staged.then_some(bytes.as_slice())
        );
        assert!(core.db.0.lock().conn.is_autocommit());
        other
            .execute_batch("DROP TRIGGER IF EXISTS stop; DROP TABLE IF EXISTS proof;")
            .unwrap();
        drop(other);
        core.close().await;
        drop(core);
        for _ in 0..2 {
            let reopened = Core::isolated(dir.path()).unwrap();
            assert_eq!(reopened.db.billing_logs(3).unwrap().len(), 4);
            assert_eq!(
                reopened.db.billing_logs(7).unwrap().len(),
                usize::from(staged)
            );
            assert!(!file.exists());
            reopened.close().await;
        }
    }
}

#[cfg(windows)]
#[tokio::test]
async fn denied_file_removal_rolls_back_sql_before_retry() {
    use std::os::windows::fs::OpenOptionsExt;
    use windows_sys::Win32::Storage::FileSystem::FILE_SHARE_READ;
    let (dir, core, file, bytes) = fixture();
    fs::write(&file, &bytes).unwrap();
    let held = fs::OpenOptions::new()
        .read(true)
        .share_mode(FILE_SHARE_READ)
        .open(&file)
        .unwrap();
    let before = core.db.logs(None, 20).unwrap();
    assert!(core.db.clear_history(&core).is_err());
    assert_eq!(core.db.logs(None, 20).unwrap(), before);
    assert_eq!(fs::read(&file).unwrap(), bytes);
    drop(held);
    assert!(
        core.call("DELETE", "/api/proxy/logs", json!({}))
            .await
            .unwrap()
            .is_null()
    );
    assert!(!file.exists());
    core.close().await;
    drop(core);
    let reopened = Core::isolated(dir.path()).unwrap();
    assert_eq!(reopened.db.logs(None, 10).unwrap()["total"], 0);
    reopened.close().await;
}

#[tokio::test]
async fn changed_files_and_hard_links_are_not_targets_for_clear_or_restore() {
    let (_dir, core, file, bytes) = fixture();
    let mut newer = bytes.clone();
    newer.extend_from_slice(b"\n");
    let before = core.db.logs(None, 20).unwrap();
    for next in [b"other".as_slice(), newer.as_slice()] {
        fs::write(&file, next).unwrap();
        for expected in [None, Some(bytes.as_slice())] {
            assert!(
                files::clear_pending_logs::<Error>(&core, expected, || panic!(
                    "暂存已变化，不能提交"
                ))
                .is_err()
            );
        }
        assert_eq!(fs::read(&file).unwrap(), next);
    }
    let other = core.data.join("其他文件");
    fs::hard_link(&file, &other).unwrap();
    assert!(core.db.clear_history(&core).is_err());
    assert_eq!(fs::read(&other).unwrap(), newer);
    assert_eq!(fs::read(&file).unwrap(), newer);
    assert_eq!(core.db.logs(None, 20).unwrap(), before);
    core.close().await;
}

#[tokio::test]
async fn rollback_must_not_replace_a_new_file_at_the_same_name() {
    let (_dir, core, file, bytes) = fixture();
    fs::write(&file, &bytes).unwrap();
    let mut created = false;
    let failed = files::clear_pending_logs(&core, Some(&bytes), || {
        // Windows 由已打开的原句柄保护；允许重建同名文件的平台只能在空位还原。
        if let Ok(mut new) = fs::OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(&file)
        {
            new.write_all(b"other").unwrap();
            created = true;
        }
        Err(Error::conflict("模拟提交失败"))
    });
    assert!(failed.is_err());
    let expected = if created { b"other".as_slice() } else { &bytes };
    assert_eq!(fs::read(&file).unwrap(), expected);
    core.close().await;
}

#[tokio::test]
async fn stale_recovery_cannot_reinsert_cleared_rows_or_remove_a_new_file() {
    let (_dir, core, file, bytes) = fixture();
    fs::write(&file, &bytes).unwrap();
    let pending = files::pending_snapshot(&core).unwrap().unwrap();
    fs::remove_file(&file).unwrap();
    for new in [None, Some(b"other".as_slice())] {
        if let Some(data) = new {
            fs::write(&file, data).unwrap();
        }
        let attempt = log_clear::recover_file(&core.db.0.lock().conn, &core, &pending);
        assert!(attempt.is_err());
        assert_eq!(fs::read(&file).ok().as_deref(), new);
        assert_eq!(core.db.logs(None, 20).unwrap()["total"], 4);
    }
    core.close().await;
}

#[tokio::test(flavor = "current_thread")]
async fn clear_waits_off_runtime_and_does_not_lose_a_queued_row_on_refusal() {
    let (_dir, core, file, bytes) = fixture();
    fs::write(&file, &bytes).unwrap();
    let other = Connection::open(core.data.join("phuket-switch.db")).unwrap();
    other.execute_batch("CREATE TRIGGER stop BEFORE DELETE ON proxy_logs BEGIN SELECT RAISE(ABORT,'拒绝'); END;").unwrap();
    let (locked, ready) = std::sync::mpsc::channel();
    let (release, gate) = std::sync::mpsc::channel();
    let db = core.db.clone();
    let holder = std::thread::spawn(move || {
        let _guard = db.0.lock();
        locked.send(()).unwrap();
        gate.recv_timeout(Duration::from_secs(3)).is_ok()
    });
    ready.recv().unwrap();
    let request = core.clone();
    let operation =
        tokio::spawn(async move { request.call("DELETE", "/api/proxy/logs", json!({})).await });
    tokio::task::yield_now().await;
    core.db.record_response(&json!({"id":"并发返回"}), None);
    assert!(!operation.is_finished());
    assert!(release.send(()).is_ok() && holder.join().unwrap());
    assert_eq!(operation.await.unwrap().unwrap_err().status, 409);
    core.db.flush_logs().await;
    assert_eq!(core.db.logs(None, 10).unwrap()["total"], 5);
    assert_eq!(fs::read(&file).unwrap(), bytes);
    core.close().await;
}

#[cfg(windows)]
#[tokio::test]
async fn rollback_unmarks_and_releases_the_original_before_formatting_errors() {
    struct Refused<'a>(&'a Path, &'a [u8]);
    impl From<Refused<'_>> for Error {
        fn from(reason: Refused<'_>) -> Self {
            // 进入错误转换时原件必须已经可以重新打开。
            assert_eq!(fs::read(reason.0).unwrap(), reason.1);
            Error::conflict("模拟提交被拒")
        }
    }
    let (_dir, core, file, bytes) = fixture();
    fs::write(&file, &bytes).unwrap();
    let created = fs::metadata(&file).unwrap().created().unwrap();
    let error =
        files::clear_pending_logs(&core, Some(&bytes), || Err(Refused(&file, &bytes))).unwrap_err();
    assert_eq!(error.status, 409);
    assert_eq!(fs::metadata(&file).unwrap().created().unwrap(), created);
    core.close().await;
}
