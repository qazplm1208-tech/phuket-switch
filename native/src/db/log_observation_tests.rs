//! 用同一临时主连接验证：只给既有读取以后新入队的首组提供一次证明。
use super::*;
use crate::Core;

fn row(i: usize) -> Value {
    json!({"id":format!("号{i}"),"model":i.to_string(),"statusCode":200,"createdAt":"同一刻"})
}
fn send(c: &Core, i: usize) {
    c.db.record_response(&row(i), Some(if i < 1000 { 53 } else { 62 }));
}
fn entries(c: &Core, owner: i64) -> Vec<usize> {
    c.db.billing_logs(owner)
        .unwrap()
        .iter()
        .map(|r| r["model"].as_str().unwrap().parse().unwrap())
        .collect()
}
async fn denied() -> (tempfile::TempDir, Core, Connection) {
    let dir = tempfile::tempdir().unwrap();
    let c = Core::isolated(dir.path()).unwrap();
    let p = Connection::open(c.data.join("phuket-switch.db")).unwrap();
    c.db.add_log(&row(50000), Some(62)).unwrap();
    p.execute_batch("CREATE TRIGGER obs_stop BEFORE INSERT ON proxy_logs BEGIN SELECT RAISE(ABORT,'合成拒写'); END").unwrap();
    for i in 1..=32 {
        send(&c, i);
    }
    c.db.flush_logs().await;
    p.execute_batch("DROP TRIGGER obs_stop").unwrap();
    assert_eq!(c.db.1.buffer.lock().unsaved.len(), 32);
    (dir, c, p)
}
fn seed(p: &Connection) {
    let log = Db::log_record(&row(99502), Some(62)).unwrap();
    p.execute(
        "INSERT INTO proxy_logs(id,metadata) VALUES(?,?)",
        params![log.id, log.body],
    )
    .unwrap();
}
fn read_main(c: &Core) {
    assert_eq!(c.db.get("proxySettings").unwrap()["logRequests"], true);
}
#[tokio::test]
async fn 观察后新首批只按同一主连接完整证明入库() {
    for mode in [
        "分两次",
        "同一事务",
        "仅副读",
        "无预读",
        "读在前",
        "无新锚",
        "提交间读取",
        "读后主写",
        "读后外写",
        "读后再清",
        "开关缺证",
    ] {
        let (dir, c, p) = denied().await;
        if mode == "读在前" {
            read_main(&c);
        }
        if mode == "同一事务" {
            p.execute_batch("BEGIN IMMEDIATE").unwrap();
        }
        p.execute("DELETE FROM proxy_logs", []).unwrap();
        if mode == "提交间读取" {
            read_main(&c);
        }
        if mode != "无新锚" {
            seed(&p);
        }
        if mode == "同一事务" {
            p.execute_batch("COMMIT").unwrap();
        }
        if mode == "开关缺证" {
            write(&p, "proxySettings", &json!({})).unwrap();
        }
        if mode == "仅副读" {
            let _guard = c.db.0.lock();
            read_main(&c);
        } else if !matches!(mode, "读在前" | "无预读" | "提交间读取") {
            read_main(&c);
        }
        match mode {
            "读后主写" => c.db.set("占位", &json!(1)).unwrap(),
            "读后外写" => write(&p, "占位", &json!(1)).unwrap(),
            "读后再清" => {
                p.execute("DELETE FROM proxy_logs", []).unwrap();
                seed(&p);
            }
            _ => {}
        }
        {
            let _hold = c.db.0.lock();
            for i in 1001..=1003 {
                send(&c, i);
            }
        }
        c.db.flush_logs().await;
        let proven = matches!(mode, "分两次" | "同一事务");
        let mut expected = if proven {
            vec![1003, 1002, 1001]
        } else {
            vec![]
        };
        if mode != "无新锚" {
            expected.push(99502);
        }
        assert_eq!(entries(&c, 62), expected, "条件：{mode}");
        assert!(entries(&c, 53).is_empty() && entries(&c, 620).is_empty());
        if proven {
            let q = c.db.1.buffer.lock();
            assert_eq!(q.unsaved.len(), 32);
            assert!(q.parked && !q.retry);
            assert_eq!(q.failed, 32);
        }
        if mode == "开关缺证" {
            write(&p, "proxySettings", &json!({"logRequests":true})).unwrap();
        }
        c.try_close().await.unwrap();
        drop(c);
        let c = Core::isolated(dir.path()).unwrap();
        assert_eq!(entries(&c, 62), expected);
        assert!(entries(&c, 53).is_empty() && entries(&c, 620).is_empty());
        let info = c.db.pending_log_review(&c).unwrap();
        if proven {
            assert_eq!(info["state"], "cleared");
            assert_eq!(info["canRestore"], false);
        } else {
            assert_eq!(info["state"], "ambiguous");
            assert_eq!(info["count"], 3);
            c.db.resolve_pending_logs(&c, "restore", info["revision"].as_str().unwrap())
                .unwrap();
            assert_eq!(entries(&c, 62)[..3], [1003, 1002, 1001]);
            assert!(entries(&c, 53).is_empty());
        }
    }
}
#[tokio::test]
async fn 观察不跨已有待写及后续锁忙() {
    for had_pending in [false, true] {
        let (dir, c, p) = denied().await;
        if had_pending {
            p.execute_batch("BEGIN IMMEDIATE").unwrap();
            send(&c, 33);
            tokio::time::sleep(Duration::from_millis(750)).await;
            assert_eq!(c.db.logs(None, 1).unwrap()["pendingLogWrites"], 1);
        }
        {
            let _guard = c.db.0.lock();
            p.execute("DELETE FROM proxy_logs", []).unwrap();
            seed(&p);
            if had_pending {
                p.execute_batch("COMMIT").unwrap();
            }
            p.execute_batch("BEGIN IMMEDIATE").unwrap();
            if had_pending {
                send(&c, 1001);
            }
        }
        read_main(&c);
        if !had_pending {
            send(&c, 1001);
        }
        tokio::time::sleep(Duration::from_millis(760)).await;
        assert_eq!(c.db.1.buffer.lock().pending.len(), 1);
        assert!(c.db.logs(None, 10).unwrap()["pendingLogWrites"].is_null());
        p.execute_batch("ROLLBACK").unwrap();
        c.db.flush_logs().await;
        assert!(entries(&c, 53).is_empty());
        assert_eq!(entries(&c, 62), [99502]);
        send(&c, 1002);
        c.db.flush_logs().await;
        assert_eq!(entries(&c, 62), [1002, 99502]);
        c.try_close().await.unwrap();
        drop(c);
        let c = Core::isolated(dir.path()).unwrap();
        let info = c.db.pending_log_review(&c).unwrap();
        assert_eq!(info["state"], "ambiguous");
        assert_eq!(info["count"], 1);
        assert!(entries(&c, 53).is_empty());
    }
}
