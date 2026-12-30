//! 临时数据库与合成序号。时间戳故意全部相同；页面和用量只按实际归属、入队顺序核对。
use super::*;
use crate::Core;

fn fixture(anchor: bool) -> (tempfile::TempDir, Core, Connection) {
    let dir = tempfile::tempdir().unwrap();
    let c = Core::isolated(dir.path()).unwrap();
    let other = Connection::open(c.data.join("phuket-switch.db")).unwrap();
    if anchor {
        c.db.add_log(&item(0), Some(9)).unwrap();
    }
    (dir, c, other)
}
fn item(n: usize) -> Value {
    json!({"id":format!("序{n}"),"model":n.to_string(),"statusCode":200,"createdAt":"固定",
        "requestBody":"不得公开"})
}
fn reject(other: &Connection) {
    other.execute_batch("CREATE TRIGGER refused BEFORE INSERT ON proxy_logs BEGIN SELECT RAISE(ABORT,'合成写入拒绝');END").unwrap();
}
fn repair(other: &Connection) {
    other.execute_batch("DROP TRIGGER refused").unwrap();
}
fn send(c: &Core, n: usize) {
    c.db.record_response(&item(n), Some(1));
}
async fn flush(c: &Core) {
    tokio::time::timeout(Duration::from_secs(12), c.db.flush_logs())
        .await
        .expect("写者未按预期退出");
    let q = c.db.1.buffer.lock();
    assert!(!q.active && q.pending.len() + q.unsaved.len() <= LOG_CAPACITY);
}
fn ids(c: &Core) -> Vec<usize> {
    let p = c.db.logs(None, LOG_CAPACITY).unwrap();
    assert!(!p.to_string().contains("不得公开") && !p.to_string().contains("_billingOwner"));
    let entries = p["items"].as_array().unwrap();
    assert_eq!(p["total"], entries.len());
    entries
        .iter()
        .map(|v| v["model"].as_str().unwrap().parse().unwrap())
        .collect()
}
fn rejected(c: &Core) -> (usize, usize) {
    let q = c.db.1.buffer.lock();
    (q.failed, q.unsaved.len())
}
fn state_now(c: &Core) -> Value {
    c.db.pending_log_review(c).unwrap()
}
fn settings(other: &Connection, flag: bool) {
    write(other, "proxySettings", &json!({"logRequests":flag})).unwrap()
}
#[tokio::test]
async fn 非空同代逐批恢复而不按时间排序() {
    let (dir, c, other) = fixture(true);
    reject(&other);
    for n in 1..=65 {
        send(&c, n)
    }
    flush(&c).await;
    assert_eq!(rejected(&c), (65, 65));
    assert_eq!(ids(&c), [0]);
    assert!(c.db.billing_logs(1).unwrap().is_empty());
    repair(&other);
    flush(&c).await;
    assert_eq!(ids(&c), [0]);
    send(&c, 66);
    flush(&c).await;
    assert_eq!(ids(&c), (0..=66).rev().collect::<Vec<_>>());
    assert_eq!(rejected(&c), (0, 0));
    assert_eq!(c.db.billing_logs(1).unwrap().len(), 66);
    assert_eq!(c.db.billing_logs(9).unwrap().len(), 1);
    c.try_close().await.unwrap();
    drop(c);
    let next = Core::isolated(dir.path()).unwrap();
    assert_eq!(ids(&next), (0..=66).rev().collect::<Vec<_>>());
    assert_eq!(state_now(&next)["state"], "none");
}
#[tokio::test]
async fn 空表首次拒写不由后来记录追认且只能手动核查() {
    for later in [false, true] {
        let (dir, c, other) = fixture(false);
        reject(&other);
        send(&c, 1);
        flush(&c).await;
        repair(&other);
        other.execute("DELETE FROM proxy_logs", []).unwrap();
        if later {
            send(&c, 2);
            flush(&c).await;
        }
        let expected = if later { vec![2] } else { vec![] };
        assert_eq!(ids(&c), expected);
        c.try_close().await.unwrap();
        drop(c);
        let c = Core::isolated(dir.path()).unwrap();
        assert_eq!(ids(&c), expected);
        let check = state_now(&c);
        assert_eq!(check["state"], "ambiguous");
        assert_eq!(check["count"], 1);
        assert_eq!(c.db.billing_logs(1).unwrap().len(), expected.len());
        let revision = check["revision"].as_str().unwrap();
        assert_eq!(
            c.db.resolve_pending_logs(&c, "restore", "失效值")
                .unwrap_err()
                .status,
            409
        );
        c.db.resolve_pending_logs(&c, "restore", revision).unwrap();
        assert_eq!(c.db.billing_logs(1).unwrap().len(), expected.len() + 1);
        assert!(c.db.resolve_pending_logs(&c, "restore", revision).is_err());
    }
}
#[tokio::test]
async fn 旧版或同版跨实例清空即使原样重建也不复活() {
    for legacy in [true, false] {
        let (dir, c, other) = fixture(true);
        reject(&other);
        send(&c, 1);
        flush(&c).await;
        repair(&other);
        if legacy {
            other.execute("DELETE FROM proxy_logs", []).unwrap();
        } else {
            let second = Core::isolated(dir.path()).unwrap();
            second.db.clear_history(&second).unwrap();
        }
        c.db.add_log(&item(0), Some(9)).unwrap();
        send(&c, 2);
        flush(&c).await;
        assert_eq!(ids(&c), [2, 0]);
        assert_eq!(rejected(&c), (1, 1));
        c.try_close().await.unwrap();
        drop(c);
        let next = Core::isolated(dir.path()).unwrap();
        assert_eq!(ids(&next), [2, 0]);
        let check = state_now(&next);
        assert_eq!(check["state"], "cleared");
        assert_eq!(check["canRestore"], false);
        assert_eq!(
            next.db
                .resolve_pending_logs(&next, "restore", check["revision"].as_str().unwrap())
                .unwrap_err()
                .status,
            403
        );
        next.db.clear_history(&next).unwrap();
        send(&next, 3);
        flush(&next).await;
        assert_eq!(ids(&next), [3]);
    }
}
#[tokio::test]
async fn 满区先拒收触发行有见证才让已有写者排空() {
    for anchor in [true, false] {
        let (dir, c, other) = fixture(anchor);
        reject(&other);
        for i in 1..=LOG_CAPACITY {
            send(&c, i)
        }
        flush(&c).await;
        assert_eq!(rejected(&c), (1000, 1000));
        send(&c, 1001);
        flush(&c).await;
        assert_eq!(rejected(&c), (1001, 1000));
        repair(&other);
        other.execute_batch("BEGIN IMMEDIATE").unwrap();
        send(&c, 1002);
        flush(&c).await;
        assert_eq!(rejected(&c), (1002, 1000));
        assert!(c.db.billing_logs(1).unwrap().is_empty());
        other.execute_batch("ROLLBACK").unwrap();
        send(&c, 1003);
        flush(&c).await;
        if anchor {
            assert_eq!(rejected(&c), (3, 0));
            assert_eq!(ids(&c), (1..=1000).rev().collect::<Vec<_>>());
            send(&c, 1004);
            flush(&c).await;
            let mut expected = vec![1004];
            expected.extend((2..=1000).rev());
            assert_eq!(ids(&c), expected);
            assert_eq!(rejected(&c), (3, 0));
        } else {
            assert_eq!(rejected(&c), (1003, 1000));
            assert!(ids(&c).is_empty());
            c.try_close().await.unwrap();
            drop(c);
            let next = Core::isolated(dir.path()).unwrap();
            assert_eq!(state_now(&next)["state"], "ambiguous");
            assert_eq!(state_now(&next)["count"], 1000);
            assert!(ids(&next).is_empty());
            send(&next, 1004);
            flush(&next).await;
            assert_eq!(ids(&next), [1004]);
            assert_eq!(state_now(&next)["state"], "capacity");
        }
    }
}
#[tokio::test]
async fn 持续拒绝和不同编号冲突不能覆盖或重复计数() {
    let (dir, c, other) = fixture(true);
    reject(&other);
    for n in 1..=12 {
        send(&c, n);
        flush(&c).await;
        assert_eq!(rejected(&c), (n, n));
    }
    repair(&other);
    // 在已知末行之前制造编号相同但归属不同的行，确保见证相同时仍不覆盖。
    let raw = Db::log_record(&item(5), Some(3)).unwrap();
    other
        .execute(
            "INSERT INTO proxy_logs(rowid,id,metadata) VALUES(0,?,?)",
            params![raw.id, raw.body],
        )
        .unwrap();
    send(&c, 13);
    flush(&c).await;
    assert_eq!(rejected(&c), (12, 12));
    assert_eq!(ids(&c), [13, 0, 5]);
    assert_eq!(c.db.billing_logs(1).unwrap().len(), 1);
    assert_eq!(c.db.billing_logs(3).unwrap().len(), 1);
    c.try_close().await.unwrap();
    drop(c);
    let next = Core::isolated(dir.path()).unwrap();
    assert_eq!(state_now(&next)["state"], "conflict");
    assert_eq!(ids(&next), [13, 0, 5]);
}
#[tokio::test]
async fn 预热后禁用与清空不留脏回执() {
    for disable in [true, false] {
        let (_dir, c, other) = fixture(true);
        reject(&other);
        send(&c, 1);
        flush(&c).await;
        repair(&other);
        other.execute_batch("BEGIN IMMEDIATE").unwrap();
        send(&c, 2);
        tokio::time::timeout(Duration::from_secs(2), async {
            while c.db.1.buffer.lock().waiting.is_none() {
                tokio::time::sleep(Duration::from_millis(3)).await;
            }
        })
        .await
        .unwrap();
        if disable {
            settings(&other, false);
            other.execute_batch("COMMIT").unwrap();
            flush(&c).await;
            assert_eq!(ids(&c), [0]);
            assert!(c.db.1.buffer.lock().unsaved.is_empty());
            settings(&other, true);
            c.db.get("proxySettings").unwrap();
        } else {
            let copy = c.clone();
            let clear = tokio::task::spawn_blocking(move || copy.db.clear_history(&copy));
            tokio::time::sleep(Duration::from_millis(8)).await;
            other.execute_batch("ROLLBACK").unwrap();
            clear.await.unwrap().unwrap();
            flush(&c).await;
            assert!(ids(&c).is_empty());
        }
        send(&c, 3);
        flush(&c).await;
        assert_eq!(ids(&c), if disable { vec![3, 0] } else { vec![3] });
    }
}
#[tokio::test]
async fn 同代备份重试遇到部分提交拒绝必须整批回滚() {
    let (_dir, c, other) = fixture(true);
    reject(&other);
    for i in 1..=32 {
        send(&c, i)
    }
    flush(&c).await;
    repair(&other);
    other.execute_batch("CREATE TRIGGER tamper AFTER INSERT ON proxy_logs WHEN NEW.id='序16' BEGIN UPDATE proxy_logs SET metadata='{}' WHERE id=NEW.id; END;").unwrap();
    send(&c, 33);
    flush(&c).await;
    assert_eq!(ids(&c), [33, 0]);
    assert_eq!(rejected(&c), (32, 32));
    other.execute_batch("DROP TRIGGER tamper;").unwrap();
    send(&c, 34);
    flush(&c).await;
    assert_eq!(ids(&c), [34, 33, 0]);
    let main = c.db.0.lock();
    assert!(main.conn.is_autocommit());
    assert_eq!(
        main.conn
            .query_row("PRAGMA synchronous", [], |r| r.get::<_, u32>(0))
            .unwrap(),
        2
    );
    assert_eq!(
        main.conn
            .query_row("PRAGMA busy_timeout", [], |r| r.get::<_, u32>(0))
            .unwrap(),
        5000
    );
}
#[tokio::test]
async fn 关键信息缺失和后写末行不能成为恢复凭据() {
    for cause in ["见证缺失", "末行变化", "原始开关缺失", "非法嵌套"] {
        let (dir, c, other) = fixture(true);
        reject(&other);
        let mut v = item(1);
        if cause == "非法嵌套" {
            v["retryEvents"] = json!([{"status":429,"额外内容":"合成私有值"}]);
        }
        c.db.record_response(&v, Some(1));
        flush(&c).await;
        repair(&other);
        match cause {
            "见证缺失" => other
                .execute_batch("DROP TRIGGER native_log_epoch_rotate_v1")
                .unwrap(),
            "末行变化" => c.db.add_log(&item(6), Some(6)).unwrap(),
            "原始开关缺失" => write(&other, "proxySettings", &json!({})).unwrap(),
            _ => {}
        }
        send(&c, 2);
        flush(&c).await;
        assert!(!ids(&c).contains(&1));
        assert_eq!(rejected(&c), (1, 1));
        if cause == "原始开关缺失" {
            assert!(c.db.close_logs(&c).await.is_err());
            assert_eq!(rejected(&c), (1, 1));
            settings(&other, true);
        }
        c.db.close_logs(&c).await.unwrap();
        drop(c);
        let body =
            std::fs::read_to_string(dir.path().join("data/native-pending-logs.jsonl")).unwrap();
        assert!(!body.contains("合成私有值") && !body.contains("不得公开"));
        let next = Core::isolated(dir.path()).unwrap();
        assert!(!ids(&next).contains(&1));
        assert_eq!(state_now(&next)["state"], "ambiguous");
        next.db.clear_history(&next).unwrap();
    }
}

#[tokio::test]
async fn 暂时写锁不把失败保留区挪到查询和用量() {
    let (_dir, c, other) = fixture(true);
    reject(&other);
    send(&c, 1);
    flush(&c).await;
    repair(&other);
    other.execute_batch("BEGIN IMMEDIATE").unwrap();
    send(&c, 2);
    tokio::time::sleep(Duration::from_millis(20)).await;
    assert_eq!(ids(&c), [2, 0]);
    assert_eq!(c.db.billing_logs(1).unwrap().len(), 1);
    assert_eq!(rejected(&c), (1, 1));
    other.execute_batch("ROLLBACK").unwrap();
    flush(&c).await;
    assert_eq!(ids(&c), [2, 1, 0]);
    assert_eq!(rejected(&c), (0, 0));
}
#[tokio::test]
async fn 裁剪被忽略时保留最后一批且不突破上限() {
    let (_dir, c, other) = fixture(true);
    reject(&other);
    for n in 1..=1000 {
        send(&c, n);
    }
    flush(&c).await;
    repair(&other);
    other
        .execute_batch(
            "CREATE TRIGGER skip_trim BEFORE DELETE ON proxy_logs BEGIN SELECT RAISE(IGNORE);END",
        )
        .unwrap();
    send(&c, 1001);
    flush(&c).await;
    assert_eq!(ids(&c), (0..=992).rev().collect::<Vec<_>>());
    assert_eq!(rejected(&c), (9, 8));
    other.execute_batch("DROP TRIGGER skip_trim").unwrap();
    send(&c, 1002);
    flush(&c).await;
    let mut wanted = vec![1002];
    wanted.extend((2..=1000).rev());
    assert_eq!(ids(&c), wanted);
    assert_eq!(rejected(&c), (1, 0));
}

#[test]
fn 同步拒写原库为空时不允许退出追认() {
    let (dir, c, other) = fixture(false);
    reject(&other);
    send(&c, 1);
    repair(&other);
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    rt.block_on(c.db.close_logs(&c)).unwrap();
    drop(c);
    let next = Core::isolated(dir.path()).unwrap();
    assert_eq!(state_now(&next)["state"], "ambiguous");
    assert!(ids(&next).is_empty());
}
