//! 只在隔离库启动当前测试程序。子进程自行退出，不执行析构；不向其他进程发信号。
use super::*;
use crate::{Core, configs::files};
use std::{cell::RefCell, fs, io::Write, path::PathBuf, process::Command};

mod review;

type Hook = Box<dyn Fn(&str)>;
thread_local! {
    static HOOK: RefCell<Option<Hook>> = const { RefCell::new(None) };
}

pub(crate) fn cut(point: &str) {
    HOOK.with(|hook| {
        if let Some(f) = hook.borrow().as_ref() {
            f(point);
        }
    });
}

const NAME: &str = "native-pending-logs.jsonl";
const TIME: &str = "2026-12-29T22:00:00Z";

fn packet(entries: &[Value]) -> Vec<u8> {
    let mut data = LOG_HEADER.to_vec();
    for item in entries {
        writeln!(data, "{item}").unwrap();
    }
    data
}

fn tagged(c: &Core, entries: &[Value]) -> Vec<u8> {
    let mut bytes = packet(entries);
    log_clear::origin::attach(&c.db.0.lock().conn, &mut bytes).unwrap();
    bytes
}
fn entry(key: &str, owner: i64) -> Value {
    json!({"id":key,"createdAt":TIME,"statusCode":200,"_billingOwner":owner})
}

fn temp() -> tempfile::TempDir {
    tempfile::Builder::new()
        .prefix("phuket-log-clear-")
        .tempdir_in(std::env::current_exe().unwrap().parent().unwrap())
        .unwrap()
}

fn seed(c: &Core) -> PathBuf {
    c.db.add_log(&entry("原行", 1), Some(1)).unwrap();
    let file = c.data.join(NAME);
    fs::write(&file, tagged(c, &[entry("暂存", 2)])).unwrap();
    file
}

fn hold(c: &Core) -> bool {
    log_clear::read(&c.db.0.lock().conn).unwrap().is_some()
}

fn refuse(c: &Core) {
    c.db.0
        .lock()
        .conn
        .execute_batch(
            "CREATE TABLE proof(p TEXT REFERENCES proxy_logs(id) DEFERRABLE INITIALLY DEFERRED);
         INSERT INTO proof VALUES('原行');",
        )
        .unwrap();
}

fn crash(dir: &Path, point: &str) {
    let status = Command::new(std::env::current_exe().unwrap())
        .current_dir(dir)
        .args([
            "--exact",
            "db::clear_tests::interrupted_clear_and_recovery",
            "--test-threads=1",
            "--quiet",
        ])
        .env("PHUKET_LOG_CLEAR_TEST_POINT", point)
        .status()
        .unwrap();
    assert_eq!(status.code(), Some(73), "未命中中断点：{point}");
}

#[test]
fn interrupted_clear_and_recovery() {
    if let Ok(point) = std::env::var("PHUKET_LOG_CLEAR_TEST_POINT") {
        let dir = std::env::current_dir().unwrap();
        assert_eq!(
            dir.parent().unwrap().canonicalize().unwrap(),
            std::env::current_exe()
                .unwrap()
                .parent()
                .unwrap()
                .canonicalize()
                .unwrap()
        );
        assert!(
            dir.file_name()
                .unwrap()
                .to_string_lossy()
                .starts_with("phuket-log-clear-")
        );
        let wanted = point
            .strip_prefix("恢复持原件")
            .or_else(|| point.strip_prefix("普通收尾"))
            .unwrap_or(&point)
            .to_string();
        HOOK.with(|slot| {
            *slot.borrow_mut() = Some(Box::new(move |at| {
                if at == wanted {
                    std::process::exit(73)
                }
            }))
        });
        let c = Core::isolated(&dir).unwrap();
        if point.starts_with("手动") {
            fs::write(c.data.join(NAME), packet(&[entry("暂存", 2)])).unwrap();
            staged(&c, false);
            let status = c.db.pending_log_review(&c).unwrap();
            let action = if point.starts_with("手动恢复") {
                "restore"
            } else {
                "discard"
            };
            let _ =
                c.db.resolve_pending_logs(&c, action, status["revision"].as_str().unwrap());
            panic!("手动确认断点未命中");
        }
        if point.starts_with("普通核查") {
            fs::write(c.data.join(NAME), packet(&[entry("暂存", 2)])).unwrap();
            let current = c.db.pending_log_review(&c).unwrap();
            let _ =
                c.db.resolve_pending_logs(&c, "restore", current["revision"].as_str().unwrap());
            panic!("普通核查断点未命中");
        }
        assert!(!point.starts_with("恢复"), "恢复断点未命中");
        seed(&c);
        if matches!(point.as_str(), "提交被拒" | "已撤销") {
            refuse(&c);
        }
        if point.starts_with("普通导入") || point.starts_with("普通收尾") {
            let _ = c.db.recover_logs(&c);
        } else {
            let _ = c.db.clear_history(&c);
        }
        panic!("中断点未命中");
    }
    for point in [
        "准备待提交",
        "准备已提交",
        "隔离已撤待删库行",
        "库行已删",
        "已标记",
        "清空已提交",
        "提交被拒",
        "已撤销",
        "普通导入待提交",
        "普通导入已提交",
        "普通收尾已标记",
        "普通收尾清空已提交",
        "普通收尾恢复待提交",
        "恢复已插入",
        "恢复已核对",
        "恢复待提交",
        "恢复已提交",
        "恢复持原件已标记",
        "恢复持原件清空已提交",
        "普通核查待提交",
        "普通核查已提交",
        "手动恢复待提交",
        "手动恢复已提交",
        "手动放弃待提交",
        "手动放弃已提交",
    ] {
        let dir = temp();
        if point.starts_with("恢复持原件") {
            crash(dir.path(), "准备已提交");
        } else if point.starts_with("恢复") {
            crash(dir.path(), "已标记");
        }
        crash(dir.path(), point);
        let count = usize::from(point != "清空已提交");
        for _ in 0..2 {
            let c = Core::isolated(dir.path()).unwrap();
            let rows = c.db.logs(None, 10).unwrap();
            if point.starts_with("普通核查") {
                let committed = point.ends_with("已提交");
                assert_eq!(rows["total"], usize::from(committed));
                assert_eq!(rows["pendingRecoveryError"] == true, !committed);
                assert_eq!(c.data.join(NAME).exists(), !committed);
                assert!(!hold(&c));
                continue;
            }
            if point.starts_with("手动") {
                let pending = point.ends_with("待提交");
                assert_eq!(rows["total"], usize::from(point == "手动恢复已提交"));
                assert_eq!(rows["pendingRecoveryError"] == true, pending);
                assert_eq!(hold(&c), pending);
                continue;
            }
            assert_eq!(rows["total"], 2 * count, "{point}");
            assert!(rows["pendingRecoveryError"].is_null(), "{point}");
            assert_eq!(c.db.billing_logs(1).unwrap().len(), count);
            assert_eq!(c.db.billing_logs(2).unwrap().len(), count);
            assert!(!c.data.join(NAME).exists());
            assert!(!hold(&c));
        }
    }
}

// 常规边界用产品的准备事务制造中断状态；完整强退路径见上面的独立进程对照。
fn staged(c: &Core, keep: bool) {
    let snapshot = files::pending_snapshot(c).unwrap().unwrap();
    let db = c.db.0.lock();
    let tx =
        rusqlite::Transaction::new_unchecked(&db.conn, rusqlite::TransactionBehavior::Immediate)
            .unwrap();
    assert!(
        log_clear::advance(&tx, c, Some(&snapshot), None)
            .unwrap()
            .is_some()
    );
    tx.commit().unwrap();
    if !keep {
        files::clear_pending_snapshot(
            c,
            Some(&snapshot),
            || Ok::<(), Error>(()),
            |_| unreachable!(),
        )
        .unwrap();
    }
}

fn rows(c: &Core) -> Vec<(i64, String, String)> {
    c.db.0
        .lock()
        .conn
        .prepare("SELECT rowid,id,metadata FROM proxy_logs ORDER BY rowid")
        .unwrap()
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
        .unwrap()
        .collect::<rusqlite::Result<Vec<_>>>()
        .unwrap()
}

fn fill(c: &Core, count: usize) {
    let mut db = c.db.0.lock();
    let tx = db.conn.transaction().unwrap();
    for i in 0..count {
        let row = Db::log_record(&entry(&format!("行-{i}"), 1), Some(1)).unwrap();
        tx.execute(
            "INSERT INTO proxy_logs VALUES(?,?)",
            params![row.id, row.body],
        )
        .unwrap();
    }
    tx.commit().unwrap();
}

#[test]
fn no_trimming_no_owner_drift_or_partial_success() {
    for (count, entries, sql, added) in [
        (1000, vec![entry("额外", 2)], "", None),
        (999, vec![entry("额外", 2)], "", Some(1)),
        (999, vec![entry("甲", 2), entry("乙", 3)], "", None),
        (1000, vec![entry("行-0", 1)], "", Some(0)),
        (1, vec![entry("行-0", 2)], "", None),
        (
            1,
            vec![json!({"id":"行-0","createdAt":TIME,"statusCode":502,"_billingOwner":1})],
            "",
            None,
        ),
        (1, vec![entry("甲", 2), entry("甲", 2)], "", Some(1)),
        (1, vec![entry("甲", 2), entry("甲", 3)], "", None),
        (
            1,
            vec![entry("甲", 2)],
            "CREATE TRIGGER skip BEFORE INSERT ON proxy_logs BEGIN SELECT RAISE(IGNORE); END;",
            None,
        ),
        (
            1,
            vec![entry("甲", 2)],
            "CREATE TRIGGER rewrite AFTER INSERT ON proxy_logs BEGIN UPDATE proxy_logs SET metadata='{}' WHERE id=NEW.id; END;",
            None,
        ),
        (
            1,
            vec![entry("甲", 2)],
            "CREATE TRIGGER rewrite AFTER INSERT ON proxy_logs BEGIN UPDATE proxy_logs SET metadata='{}' WHERE id='行-0'; END;",
            None,
        ),
    ] {
        let dir = temp();
        let c = Core::isolated(dir.path()).unwrap();
        fill(&c, count);
        fs::write(c.data.join(NAME), tagged(&c, &entries)).unwrap();
        let before = rows(&c);
        staged(&c, false);
        c.db.0.lock().conn.execute_batch(sql).unwrap();
        drop(c);
        for _ in 0..2 {
            let c = Core::isolated(dir.path()).unwrap();
            let after = rows(&c);
            assert_eq!(after.len(), before.len() + added.unwrap_or_default());
            assert_eq!(&after[..count], before.as_slice());
            assert_eq!(
                c.db.logs(None, 2).unwrap()["pendingRecoveryError"] == true,
                added.is_none()
            );
            assert_eq!(hold(&c), added.is_none());
            assert_eq!(
                c.db.billing_logs(2).unwrap().len(),
                added.unwrap_or_default()
            );
        }
        let c = Core::isolated(dir.path()).unwrap();
        c.db.clear_history(&c).unwrap();
        assert!(!hold(&c));
        assert!(rows(&c).is_empty());
    }
}

#[test]
fn old_clear_invalidation_and_ambiguous_empty_history() {
    for (empty, deleted) in [(false, true), (true, false), (true, true)] {
        let dir = temp();
        let c = Core::isolated(dir.path()).unwrap();
        if !empty {
            c.db.add_log(&entry("原行", 1), Some(1)).unwrap();
        }
        fs::write(c.data.join(NAME), packet(&[entry("暂存", 2)])).unwrap();
        staged(&c, false);
        if deleted {
            let other = Connection::open(c.data.join("phuket-switch.db")).unwrap();
            other
                .execute_batch("PRAGMA foreign_keys=OFF; DELETE FROM proxy_logs;")
                .unwrap();
        }
        // 即使旧版恰好又写入同编号同内容，不能把旧的暂存当成新一轮日志。
        c.db.add_log(&entry("原行", 1), Some(1)).unwrap();
        drop(c);
        for _ in 0..2 {
            let current = Core::isolated(dir.path()).unwrap();
            assert_eq!(hold(&current), empty);
            assert_eq!(
                current.db.logs(None, 1).unwrap()["pendingRecoveryError"] == true,
                empty
            );
            assert!(current.db.billing_logs(2).unwrap().is_empty());
        }
        let current = Core::isolated(dir.path()).unwrap();
        current.db.clear_history(&current).unwrap();
        assert!(!hold(&current));
        assert!(rows(&current).is_empty());
    }
}

#[test]
fn a_replacement_even_with_identical_bytes_is_not_the_original() {
    for kind in ["同文", "新代", "异物", "硬链接", "目录"] {
        let dir = temp();
        let c = Core::isolated(dir.path()).unwrap();
        let file = seed(&c);
        let saved = c.data.join("原件");
        let before = rows(&c);
        let original = fs::read(&file).unwrap();
        let new = match kind {
            "同文" | "硬链接" => original.clone(),
            "新代" => packet(&[entry("后来", 3)]),
            _ => b"other".to_vec(),
        };
        let moved = saved.clone();
        let at = file.clone();
        let fresh = new.clone();
        HOOK.with(|slot| {
            *slot.borrow_mut() = Some(Box::new(move |point| {
                if point == "准备已提交" {
                    fs::rename(&at, &moved).unwrap();
                    match kind {
                        "硬链接" => fs::hard_link(&moved, &at).unwrap(),
                        "目录" => fs::create_dir(&at).unwrap(),
                        _ => fs::write(&at, &fresh).unwrap(),
                    }
                }
            }))
        });
        let err = c.db.clear_history(&c);
        HOOK.with(|slot| *slot.borrow_mut() = None);
        assert!(err.is_err(), "{kind}");
        assert_eq!(rows(&c), before);
        drop(c);
        for _ in 0..2 {
            let c = Core::isolated(dir.path()).unwrap();
            assert!(hold(&c) && c.db.logs(None, 1).unwrap()["pendingRecoveryError"] == true);
            assert_eq!(rows(&c), before);
            if kind == "目录" {
                assert!(file.is_dir());
            } else {
                assert_eq!(fs::read(&file).unwrap(), new);
            }
            assert_eq!(fs::read(&saved).unwrap(), original);
        }
    }
}

#[test]
fn disabled_corrupt_or_oversized_batches_never_turn_into_history() {
    for kind in [
        "禁用",
        "事后禁用",
        "无标头",
        "坏正文",
        "空正文",
        "超条数",
        "归属异常",
        "凭据编号",
    ] {
        let dir = temp();
        let c = Core::isolated(dir.path()).unwrap();
        let file = seed(&c);
        let bytes = match kind {
            "无标头" => b"foreign".to_vec(),
            "坏正文" => [LOG_HEADER, b"{"].concat(),
            "空正文" => LOG_HEADER.to_vec(),
            "超条数" => packet(&vec![entry("暂存", 2); LOG_CAPACITY + 1]),
            "归属异常" => packet(&[json!({"id":"暂存","createdAt":TIME,"_billingOwner":"2"})]),
            "凭据编号" => packet(&[entry("sk-synthetic-placeholder", 2)]),
            _ => fs::read(&file).unwrap(),
        };
        fs::write(&file, &bytes).unwrap();
        if kind == "事后禁用" {
            staged(&c, false);
            c.db.set("proxySettings", &json!({"logRequests":false}))
                .unwrap();
            drop(c);
            let c = Core::isolated(dir.path()).unwrap();
            assert!(hold(&c));
            assert!(c.db.billing_logs(2).unwrap().is_empty());
            assert_eq!(c.db.pending_log_review(&c).unwrap()["state"], "disabled");
            c.db.set("proxySettings", &json!({"logRequests":true}))
                .unwrap();
            let v = c.db.pending_log_review(&c).unwrap();
            c.db.resolve_pending_logs(&c, "discard", v["revision"].as_str().unwrap())
                .unwrap();
            drop(c);
            let c = Core::isolated(dir.path()).unwrap();
            assert!(!hold(&c) && c.db.billing_logs(2).unwrap().is_empty());
            continue;
        }
        if kind == "禁用" {
            c.db.set("proxySettings", &json!({"logRequests":false}))
                .unwrap();
        }
        let result = c.db.clear_history(&c);
        assert!(!hold(&c));
        if matches!(kind, "无标头" | "归属异常" | "凭据编号") {
            assert!(result.is_err());
            assert_eq!(fs::read(&file).unwrap(), bytes);
            assert_eq!(rows(&c).len(), 1);
        } else {
            result.unwrap();
            assert!(!file.exists());
            assert!(rows(&c).is_empty());
        }
    }
}

#[test]
fn recovery_uses_only_filtered_metadata_and_rejects_changed_proof() {
    for tamper in [
        "",
        "UPDATE native_log_clear_v1 SET batch=X'01'",
        "DROP TRIGGER native_log_clear_fence_v1",
    ] {
        let dir = temp();
        let c = Core::isolated(dir.path()).unwrap();
        let file = seed(&c);
        let data = tagged(
            &c,
            &[
                json!({"id":"暂存","createdAt":TIME,"_billingOwner":2,"statusCode":502,
            "error":"token=synthetic-no-plaintext","apiKey":"不应保存","requestBody":"不应保存",
            "headers":{"other":"不应保存"},"providerName":{"Authorization":"不应保存"},
            "retryEvents":[{"reason":"ws","status":429,"cookie":"不应保存"}],
            "nativeCache":{"signals":["tools",{"prompt":"不应保存"}],"config":"不应保存",
                "result":{"type":"cache_miss","secret":"不应保存"}}}),
            ],
        );
        fs::write(&file, &data).unwrap();
        staged(&c, false);
        let raw: Vec<u8> =
            c.db.0
                .lock()
                .conn
                .query_row("SELECT batch FROM native_log_clear_v1", [], |r| r.get(0))
                .unwrap();
        let text = std::str::from_utf8(&raw).unwrap();
        for absent in [
            "不应保存",
            "synthetic-no-plaintext",
            "apiKey",
            "requestBody",
            "Authorization",
            "phuketSwitchPendingLogs",
        ] {
            assert!(!text.contains(absent));
        }
        assert!(text.contains("cache_miss") && text.contains("429"));
        assert_eq!(c.db.logs(None, 100).unwrap()["total"], 1);
        assert!(c.db.billing_logs(2).unwrap().is_empty());
        c.db.0.lock().conn.execute_batch(tamper).unwrap();
        drop(c);
        for _ in 0..2 {
            let c = Core::isolated(dir.path()).unwrap();
            let result = c.db.logs(None, 100).unwrap();
            assert_eq!(result["pendingRecoveryError"] == true, !tamper.is_empty());
            assert_eq!(
                c.db.billing_logs(2).unwrap().len(),
                usize::from(tamper.is_empty())
            );
            assert!(!result.to_string().contains("_billingOwner"));
            if !tamper.is_empty() {
                assert!(c.db.clear_history(&c).is_err());
            }
        }
    }
}

#[test]
fn failed_clear_with_full_history_keeps_file_and_all_rows_even_after_restart() {
    let dir = temp();
    let c = Core::isolated(dir.path()).unwrap();
    let file = seed(&c);
    fill(&c, LOG_CAPACITY - 1);
    let before = rows(&c);
    let data = fs::read(&file).unwrap();
    #[cfg(windows)]
    let original = files::pending_snapshot(&c).unwrap().unwrap().stamp;
    #[cfg(windows)]
    let permissions = access_control(&file);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&file, fs::Permissions::from_mode(0o400)).unwrap();
    }
    refuse(&c);
    assert_eq!(c.db.clear_history(&c).unwrap_err().status, 409);
    c.db.0
        .lock()
        .conn
        .execute_batch("DROP TABLE proof;")
        .unwrap();
    assert!(hold(&c));
    assert_eq!(rows(&c), before);
    #[cfg(windows)]
    assert_eq!(
        files::pending_snapshot(&c).unwrap().unwrap().stamp,
        original
    );
    #[cfg(windows)]
    assert!(access_control(&file) == permissions);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            fs::metadata(&file).unwrap().permissions().mode() & 0o777,
            0o400
        );
    }
    drop(c);
    for _ in 0..2 {
        let c = Core::isolated(dir.path()).unwrap();
        assert_eq!(fs::read(&file).unwrap(), data);
        assert_eq!(rows(&c), before);
        assert!(c.db.logs(None, 10).unwrap()["pendingRecoveryError"] == true);
    }
    let c = Core::isolated(dir.path()).unwrap();
    c.db.clear_history(&c).unwrap();
    assert!(!file.exists() && !hold(&c));
    drop(c);
    assert!(rows(&Core::isolated(dir.path()).unwrap()).is_empty());
}

#[test]
fn a_successful_concurrent_clear_invalidates_the_waiting_clear() {
    let dir = temp();
    let c = Core::isolated(dir.path()).unwrap();
    let file = seed(&c);
    let db_path = c.data.join("phuket-switch.db");
    let saved = file.clone();
    HOOK.with(|slot| {
        *slot.borrow_mut() = Some(Box::new(move |point| {
            if point == "准备已提交" {
                let old = Connection::open(&db_path).unwrap();
                fs::remove_file(&saved).unwrap();
                old.execute("DELETE FROM proxy_logs", []).unwrap();
                let later = Db::log_record(&entry("后来", 3), Some(3)).unwrap();
                old.execute(
                    "INSERT INTO proxy_logs VALUES(?,?)",
                    params![later.id, later.body],
                )
                .unwrap();
            }
        }))
    });
    let result = c.db.clear_history(&c);
    HOOK.with(|slot| *slot.borrow_mut() = None);
    assert!(result.is_err());
    drop(c);
    for _ in 0..2 {
        let c = Core::isolated(dir.path()).unwrap();
        assert!(!hold(&c));
        assert_eq!(rows(&c).len(), 1);
        assert_eq!(c.db.billing_logs(3).unwrap().len(), 1);
    }
}

#[cfg(windows)]
fn access_control(path: &Path) -> Vec<u32> {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Security::{
        DACL_SECURITY_INFORMATION, GROUP_SECURITY_INFORMATION, GetKernelObjectSecurity,
        OWNER_SECURITY_INFORMATION,
    };
    let file = fs::File::open(path).unwrap();
    let flags = OWNER_SECURITY_INFORMATION | GROUP_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION;
    let mut length = 0;
    // 两次调用仅查询此合成样本的权限，在内存比较，不输出安全描述符。
    unsafe {
        GetKernelObjectSecurity(
            file.as_raw_handle(),
            flags,
            std::ptr::null_mut(),
            0,
            &mut length,
        )
    };
    assert!(length > 0);
    let mut buffer = vec![0u32; (length as usize).div_ceil(4)];
    assert_ne!(
        unsafe {
            GetKernelObjectSecurity(
                file.as_raw_handle(),
                flags,
                buffer.as_mut_ptr().cast(),
                length,
                &mut length,
            )
        },
        0
    );
    buffer
}

#[test]
fn delayed_normal_resume_cannot_consume_a_prepared_clear() {
    let dir = temp();
    let c = Core::isolated(dir.path()).unwrap();
    let file = seed(&c);
    let data = fs::read(&file).unwrap();
    let original = files::pending_snapshot(&c).unwrap().unwrap();
    staged(&c, true);
    let before = rows(&c);
    let result = log_clear::recover_file(&c.db.0.lock().conn, &c, &original);
    assert!(result.is_err());
    assert_eq!(rows(&c), before);
    assert_eq!(fs::read(&file).unwrap(), data);
    c.db.clear_history(&c).unwrap();
    drop(c);
    assert!(rows(&Core::isolated(dir.path()).unwrap()).is_empty());
}

#[test]
fn another_real_close_publishing_a_pending_batch_is_not_deleted() {
    let dir = temp();
    let c = Core::isolated(dir.path()).unwrap();
    let peer = Core::isolated(dir.path()).unwrap();
    let path = seed(&c);
    let old = c.data.join("原件");
    let from = path.clone();
    let before = rows(&c);
    HOOK.with(|slot| {
        *slot.borrow_mut() = Some(Box::new(move |point| {
            if point != "准备已提交" {
                return;
            }
            fs::rename(&from, &old).unwrap();
            let worker = peer.clone();
            std::thread::spawn(move || {
                let runtime = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .unwrap();
                runtime.block_on(async {
                    let other = Connection::open(worker.data.join("phuket-switch.db")).unwrap();
                    other.execute_batch("BEGIN IMMEDIATE").unwrap();
                    worker.db.record_response(&entry("后来", 3), Some(3));
                    worker.db.close_logs(&worker).await.unwrap();
                    other.execute_batch("ROLLBACK").unwrap();
                });
            })
            .join()
            .unwrap();
        }))
    });
    let result = c.db.clear_history(&c);
    HOOK.with(|slot| *slot.borrow_mut() = None);
    assert!(result.is_err());
    assert_eq!(fs::read(&path).unwrap(), tagged(&c, &[entry("后来", 3)]));
    assert_eq!(rows(&c), before);
    drop(c);
    for _ in 0..2 {
        let c = Core::isolated(dir.path()).unwrap();
        assert_eq!(fs::read(&path).unwrap(), tagged(&c, &[entry("后来", 3)]));
        assert_eq!(rows(&c), before);
        assert!(hold(&c));
    }
}

#[test]
fn stale_hold_cannot_evict_a_row_that_took_the_last_slot() {
    let dir = temp();
    let c = Core::isolated(dir.path()).unwrap();
    seed(&c);
    fill(&c, LOG_CAPACITY - 2);
    staged(&c, false);
    let peer = Connection::open(c.data.join("phuket-switch.db")).unwrap();
    peer.execute(
        "INSERT INTO proxy_logs VALUES('并发',?)",
        [entry("并发", 3).to_string()],
    )
    .unwrap();
    drop(peer);
    let before = rows(&c);
    drop(c);
    for _ in 0..2 {
        let c = Core::isolated(dir.path()).unwrap();
        assert_eq!(rows(&c), before);
        assert!(hold(&c));
        assert!(c.db.logs(None, 10).unwrap()["pendingRecoveryError"] == true);
    }
}

#[test]
fn normal_clear_does_not_create_objects_and_oversize_is_not_a_target() {
    let dir = temp();
    let c = Core::isolated(dir.path()).unwrap();
    let version = || {
        c.db.0
            .lock()
            .conn
            .query_row("PRAGMA schema_version", [], |r| r.get::<_, i64>(0))
            .unwrap()
    };
    let initial = version();
    c.db.add_log(&entry("原行", 1), Some(1)).unwrap();
    c.db.clear_history(&c).unwrap();
    assert_eq!(version(), initial);
    let file = seed(&c);
    let length = 64 * 1024 * 1024 + 1;
    fs::OpenOptions::new()
        .write(true)
        .open(&file)
        .unwrap()
        .set_len(length)
        .unwrap();
    assert!(c.db.clear_history(&c).is_err());
    assert_eq!(fs::metadata(&file).unwrap().len(), length);
    assert_eq!(rows(&c).len(), 1);
    assert_eq!(version(), initial);
    assert!(!hold(&c));
}

#[test]
fn a_late_replacement_rolls_back_an_ordinary_import_and_its_receipt() {
    for cut_at in ["恢复已插入", "普通导入已提交"] {
        let dir = temp();
        let c = Core::isolated(dir.path()).unwrap();
        let file = seed(&c);
        let data = fs::read(&file).unwrap();
        let path = file.clone();
        let copy = data.clone();
        HOOK.with(|slot| {
            *slot.borrow_mut() = Some(Box::new(move |point| {
                if point == cut_at {
                    fs::rename(&path, path.with_extension("old")).unwrap();
                    fs::write(&path, &copy).unwrap();
                }
            }))
        });
        let failed = c.db.recover_logs(&c);
        HOOK.with(|slot| *slot.borrow_mut() = None);
        assert!(failed.is_err());
        let committed = cut_at == "普通导入已提交";
        assert_eq!(c.db.billing_logs(2).unwrap().len(), usize::from(committed));
        assert_eq!(hold(&c), committed);
        assert_eq!(fs::read(&file).unwrap(), data);
        assert_eq!(fs::read(file.with_extension("old")).unwrap(), data);
    }
}

// 多批与主槽使用同一个测试专用中断观察点；只退出本用例创建的子进程。
#[tokio::test]
async fn interrupted_extra_batch_commit_and_cleanup() {
    const CASE: &str = "PHUKET_B32_CUT";
    if let Ok(point) = std::env::var(CASE) {
        let root = std::env::current_dir().unwrap();
        assert_eq!(
            root.parent().unwrap().canonicalize().unwrap(),
            std::env::current_exe()
                .unwrap()
                .parent()
                .unwrap()
                .canonicalize()
                .unwrap()
        );
        assert!(
            root.file_name()
                .unwrap()
                .to_string_lossy()
                .starts_with("phuket-log-clear-")
        );
        for n in 1..=2 {
            let c = Core::isolated(&root).unwrap();
            if n == 2 && point.starts_with("附加导入") {
                c.db.add_log(&entry("原行", 3), Some(3)).unwrap();
            }
            let peer = Connection::open(c.data.join("phuket-switch.db")).unwrap();
            peer.execute_batch("BEGIN IMMEDIATE").unwrap();
            c.db.record_response(&entry(&format!("暂存-{n}"), n), Some(n));
            c.db.close_logs(&c).await.unwrap();
            peer.execute_batch("ROLLBACK").unwrap();
        }
        let wanted = point.clone();
        HOOK.with(|slot| {
            *slot.borrow_mut() = Some(Box::new(move |at| {
                if at == wanted {
                    std::process::exit(73)
                }
            }))
        });
        let c = Core::isolated(&root).unwrap();
        if point.starts_with("附加确认") || point == "附加原件已收尾" {
            for choice in ["discard", "restore"] {
                let v = c.db.pending_log_review(&c).unwrap();
                c.db.resolve_pending_logs(&c, choice, v["revision"].as_str().unwrap())
                    .unwrap();
            }
        } else if !point.starts_with("附加导入") {
            c.db.clear_history(&c).unwrap();
        }
        panic!("多批中断点未命中");
    }
    for point in [
        "附加导入待提交",
        "附加导入已提交",
        "附加确认待提交",
        "附加确认已提交",
        "附加原件已收尾",
        "库行已删",
        "全部清空已提交",
    ] {
        let dir = temp();
        let code = Command::new(std::env::current_exe().unwrap())
            .current_dir(dir.path())
            .args([
                "--exact",
                "db::clear_tests::interrupted_extra_batch_commit_and_cleanup",
                "--quiet",
                "--test-threads=1",
            ])
            .env(CASE, point)
            .status()
            .unwrap()
            .code();
        assert_eq!(code, Some(73), "{point}");
        for _ in 0..2 {
            let c = Core::isolated(dir.path()).unwrap();
            let state = c.db.pending_log_review(&c).unwrap();
            let waiting =
                point.starts_with("附加导入") || matches!(point, "附加确认待提交" | "库行已删");
            assert_eq!(
                state["state"],
                if waiting { "ambiguous" } else { "none" },
                "{point}"
            );
            assert!(c.db.billing_logs(1).unwrap().is_empty());
            let restored = point.starts_with("附加导入")
                || matches!(point, "附加确认已提交" | "附加原件已收尾");
            assert_eq!(
                c.db.billing_logs(2).unwrap().len(),
                usize::from(restored),
                "{point}"
            );
            assert_eq!(
                c.db.billing_logs(3).unwrap().len(),
                usize::from(point.starts_with("附加导入"))
            );
            assert_eq!(
                c.data.join("native-pending-logs-2.batch").exists(),
                matches!(point, "附加确认待提交" | "库行已删")
            );
        }
    }
}

#[tokio::test]
async fn disabled_after_sync_cancels_publication_without_creating_a_slot() {
    let dir = temp();
    let c = Core::isolated(dir.path()).unwrap();
    let queued = Arc::new(Db::log_record(&entry("发布时关闭", 2), Some(2)).unwrap());
    c.db.1.buffer.lock().pending.push_back(queued);
    let db = c.data.join("phuket-switch.db");
    HOOK.with(|slot| {
        *slot.borrow_mut() = Some(Box::new(move |point| {
            if point == "日志暂存即将发布" {
                let other = Connection::open(&db).unwrap();
                write(&other, "proxySettings", &json!({"logRequests":false})).unwrap();
            }
        }))
    });
    let out = c.db.close_logs(&c).await;
    HOOK.with(|slot| *slot.borrow_mut() = None);
    out.unwrap();
    assert!(c.db.1.buffer.lock().pending.is_empty());
    assert!(c.db.1.buffer.lock().disabled);
    assert!(fs::read_dir(&c.data).unwrap().all(|p| {
        !p.unwrap()
            .file_name()
            .to_string_lossy()
            .contains("pending-logs")
    }));
    drop(c);
    let c = Core::isolated(dir.path()).unwrap();
    c.db.set("proxySettings", &json!({"logRequests":true}))
        .unwrap();
    assert!(c.db.billing_logs(2).unwrap().is_empty());
}
