//! 只对本机临时库操作。模拟旧版直接删除和同版另一实例清空，不比较时间。
use super::*;
use crate::Core;

fn entry(n: usize) -> Value {
    json!({"id":format!("行{n}"),"statusCode":200,"createdAt":"同刻","model":n.to_string()})
}
fn offer(c: &Core, from: usize, n: usize, owner: i64) {
    for i in from..from + n {
        c.db.record_response(&entry(i), Some(owner));
    }
}
async fn idle(c: &Core) {
    tokio::time::timeout(Duration::from_secs(12), c.db.flush_logs())
        .await
        .expect("写者未结束");
    let q = c.db.1.buffer.lock();
    assert!(!q.active && q.pending.len() + q.unsaved.len() <= LOG_CAPACITY);
}
fn owners(c: &Core, owner: i64) -> Vec<usize> {
    let rows = c.db.billing_logs(owner).unwrap();
    assert!(
        !serde_json::to_string(&rows)
            .unwrap()
            .contains("_billingOwner")
    );
    rows.iter()
        .map(|r| r["model"].as_str().unwrap().parse().unwrap())
        .collect()
}
fn peer(c: &Core) -> Connection {
    Connection::open(c.data.join("phuket-switch.db")).unwrap()
}
fn reject(p: &Connection) {
    p.execute_batch(
        "CREATE TRIGGER rn BEFORE INSERT ON proxy_logs BEGIN SELECT RAISE(ABORT,'模拟拒写'); END",
    )
    .unwrap();
}
fn permit(p: &Connection) {
    p.execute_batch("DROP TRIGGER rn").unwrap();
}
async fn old(n: usize) -> (tempfile::TempDir, Core, Connection) {
    let dir = tempfile::tempdir().unwrap();
    let c = Core::isolated(dir.path()).unwrap();
    let p = peer(&c);
    c.db.add_log(&entry(0), Some(9)).unwrap();
    if n != 0 {
        reject(&p);
        offer(&c, 1, n, 1);
        idle(&c).await;
        assert_eq!(c.db.1.buffer.lock().unsaved.len(), n);
        permit(&p);
    }
    (dir, c, p)
}

#[tokio::test]
async fn 两代拒写及锁内退出只给新批核查() {
    for same in [true, false] {
        for lock in [true, false] {
            let (dir, c, p) = old(32).await;
            if same {
                let other = Core::isolated(dir.path()).unwrap();
                other.db.clear_history(&other).unwrap();
                other.try_close().await.unwrap();
            } else {
                p.execute("DELETE FROM proxy_logs", []).unwrap();
            }
            let other = Core::isolated(dir.path()).unwrap();
            other.db.add_log(&entry(50000), Some(2)).unwrap();
            other.try_close().await.unwrap();
            drop(other);
            if lock {
                p.execute_batch("BEGIN IMMEDIATE").unwrap()
            } else {
                reject(&p)
            }
            offer(&c, 1001, 3, 2);
            if lock {
                tokio::time::sleep(Duration::from_millis(760)).await;
                assert_eq!(c.db.logs(None, 10).unwrap()["pendingLogWrites"], 3);
                assert_eq!(owners(&c, 2), [1003, 1002, 1001, 50000]);
            } else {
                idle(&c).await;
                permit(&p);
                assert_eq!(c.db.logs(None, 1).unwrap()["logWriteFailures"], 35);
            }
            c.try_close().await.unwrap();
            if lock {
                p.execute_batch("ROLLBACK").unwrap();
            }
            drop(c);
            let next = Core::isolated(dir.path()).unwrap();
            assert!(owners(&next, 1).is_empty());
            let info = next.db.pending_log_review(&next).unwrap();
            assert_eq!(info["state"], "ambiguous");
            assert_eq!(info["count"], 3);
            assert_eq!(info["canRestore"], true);
            assert_eq!(owners(&next, 2), [50000]);
            let rev = info["revision"].as_str().unwrap();
            next.db.resolve_pending_logs(&next, "restore", rev).unwrap();
            assert!(next.db.resolve_pending_logs(&next, "restore", rev).is_err());
            assert_eq!(owners(&next, 2), [1003, 1002, 1001, 50000]);
            assert!(owners(&next, 1).is_empty() && owners(&next, 8).is_empty());
            next.try_close().await.unwrap();
            drop(next);
            let again = Core::isolated(dir.path()).unwrap();
            assert_eq!(owners(&again, 2), [1003, 1002, 1001, 50000]);
            assert!(owners(&again, 1).is_empty());
        }
    }
}

#[tokio::test]
async fn 满区确已跨代才可释放且同文重建不重新授权() {
    for cleared in [false, true] {
        let (dir, c, p) = old(1000).await;
        if cleared {
            p.execute("DELETE FROM proxy_logs", []).unwrap();
            c.db.add_log(&entry(0), Some(9)).unwrap();
        } else {
            p.execute("UPDATE proxy_logs SET metadata=metadata||' '", [])
                .unwrap();
        }
        offer(&c, 1001, 1, 2);
        idle(&c).await;
        assert!(owners(&c, 1).is_empty());
        assert_eq!(owners(&c, 2), if cleared { vec![1001] } else { vec![] });
        assert_eq!(
            c.db.1.buffer.lock().unsaved.len(),
            if cleared { 0 } else { 1000 }
        );
        c.try_close().await.unwrap();
        drop(c);
        let next = Core::isolated(dir.path()).unwrap();
        assert!(owners(&next, 1).is_empty());
        assert_eq!(owners(&next, 2), if cleared { vec![1001] } else { vec![] });
    }
}
