//! 每个用例只开本轮临时库；按原编号、归属和提交后的实际顺序检查整段隔离。
use super::*;
use crate::Core;

fn item(n: u32) -> Value {
    json!({"id":format!("批{n}"),"statusCode":200,"createdAt":"相同","model":n.to_string()})
}
fn deny(c: &Core) {
    c.db.0.lock().conn.execute_batch("CREATE TRIGGER refused BEFORE INSERT ON proxy_logs BEGIN SELECT RAISE(ABORT,'合成拒绝');END;").unwrap();
}
fn allow(c: &Core) {
    c.db.0
        .lock()
        .conn
        .execute_batch("DROP TRIGGER refused")
        .unwrap();
}
fn initial(c: &Core, conflict: u32, owner: i64, changed: bool) {
    let mut db = c.db.0.lock();
    let tx = db.conn.transaction().unwrap();
    let mut original = item(conflict);
    if changed {
        original["statusCode"] = json!(429);
    }
    for (n, who) in (20000..21000).enumerate() {
        let r = if n == 1 {
            Db::log_record(&original, Some(owner))
        } else {
            Db::log_record(&item(who), Some(1))
        }
        .unwrap();
        tx.execute("INSERT INTO proxy_logs VALUES(?,?)", params![r.id, r.body])
            .unwrap();
    }
    tx.commit().unwrap();
}
fn original(c: &Core, n: u32) -> String {
    c.db.0
        .lock()
        .conn
        .query_row(
            "SELECT metadata FROM proxy_logs WHERE id=?",
            [format!("批{n}")],
            |r| r.get(0),
        )
        .unwrap()
}
#[tokio::test]
async fn 后组冲突不可先裁掉原归属或自动重计同文() {
    for pos in [1u32, 32, 33, 65, 1000] {
        for (owner, changed) in [(2, false), (1, false), (1, true)] {
            let dir = tempfile::tempdir().unwrap();
            let c = Core::isolated(dir.path()).unwrap();
            initial(&c, pos, owner, changed);
            let body = original(&c, pos);
            let size = if pos == 1000 { 1000 } else { 65 };
            deny(&c);
            for n in 1..=size {
                c.db.record_response(&item(n), Some(1));
            }
            c.db.flush_logs().await;
            allow(&c);
            c.db.record_response(&item(size + 1), Some(1));
            c.db.flush_logs().await;
            let p = c.db.logs(None, 1000).unwrap();
            assert_eq!(p["total"], 1000);
            assert_eq!(p["logWriteFailures"], if size == 1000 { 1001 } else { 65 });
            assert_eq!(c.db.1.buffer.lock().unsaved.len(), size as usize);
            assert_eq!(original(&c, pos), body);
            assert_eq!(c.db.billing_logs(2).unwrap().len(), usize::from(owner == 2));
            assert!(c.db.billing_logs(3).unwrap().is_empty());
            c.try_close().await.unwrap();
            drop(c);
            let reopened = Core::isolated(dir.path()).unwrap();
            assert_eq!(original(&reopened, pos), body);
            let r = reopened.db.pending_log_review(&reopened).unwrap();
            assert_eq!(
                r["state"],
                if owner != 1 || changed {
                    "conflict"
                } else {
                    "capacity"
                }
            );
            assert_eq!(r["count"], size);
            assert_eq!(r["canRestore"], false);
            assert_eq!(
                reopened
                    .db
                    .resolve_pending_logs(&reopened, "restore", r["revision"].as_str().unwrap())
                    .unwrap_err()
                    .status,
                403
            );
        }
    }
}
#[tokio::test]
async fn 跨三十二条的重复号不提前落库() {
    for owner in [1, 2] {
        let dir = tempfile::tempdir().unwrap();
        let c = Core::isolated(dir.path()).unwrap();
        c.db.add_log(&item(0), Some(1)).unwrap();
        deny(&c);
        for n in 1..=64 {
            c.db.record_response(&item(n), Some(1));
        }
        c.db.record_response(&item(1), Some(owner));
        c.db.flush_logs().await;
        allow(&c);
        c.db.record_response(&item(66), Some(1));
        c.db.flush_logs().await;
        assert_eq!(c.db.logs(None, 1000).unwrap()["total"], 2);
        assert_eq!(c.db.billing_logs(1).unwrap().len(), 2);
        assert!(c.db.billing_logs(2).unwrap().is_empty());
        c.try_close().await.unwrap();
        drop(c);
        let c = Core::isolated(dir.path()).unwrap();
        let r = c.db.pending_log_review(&c).unwrap();
        assert_eq!(r["count"], 64);
        assert_eq!(
            r["state"],
            if owner == 1 { "ambiguous" } else { "conflict" }
        );
        assert_eq!(c.db.logs(None, 1000).unwrap()["total"], 2);
        if owner == 1 {
            c.db.resolve_pending_logs(&c, "restore", r["revision"].as_str().unwrap())
                .unwrap();
            assert_eq!(c.db.billing_logs(1).unwrap().len(), 66);
        }
    }
}
#[tokio::test]
async fn 后段投影失败不能只恢复前段() {
    let dir = tempfile::tempdir().unwrap();
    let c = Core::isolated(dir.path()).unwrap();
    c.db.add_log(&item(0), Some(1)).unwrap();
    deny(&c);
    for n in 1..=65 {
        let mut v = item(n);
        if n == 65 {
            v["retryEvents"] = json!([{"status":400,"多余":"合成私有值"}]);
        }
        c.db.record_response(&v, Some(1));
    }
    c.db.flush_logs().await;
    allow(&c);
    c.db.record_response(&item(66), Some(1));
    c.db.flush_logs().await;
    let p = c.db.logs(None, 1000).unwrap();
    assert_eq!(p["total"], 2);
    assert_eq!(p["logWriteFailures"], 65);
    c.try_close().await.unwrap();
    let data = std::fs::read_to_string(c.data.join("native-pending-logs.jsonl")).unwrap();
    assert!(!data.contains("合成私有值"));
}
