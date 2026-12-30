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
            // 将三条都排在首次观测新代之前，不让调度偶然把后两条变成已证实的新行。
            {
                let _gate = lock.then(|| c.db.0.lock());
                offer(&c, 1001, 3, 2);
            }
            if lock {
                tokio::time::sleep(Duration::from_millis(760)).await;
                let page = c.db.logs(None, 10).unwrap();
                assert!(page["pendingLogWrites"].is_null());
                assert_eq!(page["total"], 1);
                assert_eq!(owners(&c, 2), [50000]);
                assert_eq!(c.db.log_snapshot(None).unwrap()["items"], page["items"]);
                assert_eq!(c.db.1.buffer.lock().pending.len(), 3);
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

// 普通待写：只撤销在清空提交以前已经核实的部分，不用连接延迟或请求时间估计位置。
async fn blocked(c: &Core, start: usize, n: usize) {
    offer(c, start, n, 1);
    tokio::time::timeout(Duration::from_secs(4), async {
        loop {
            let seen = c.db.logs(None, 1).unwrap();
            if seen["pendingLogWrites"] == n {
                break;
            }
            tokio::time::sleep(Duration::from_millis(15)).await;
        }
    })
    .await
    .expect("未观察到待写前缀");
}
fn external_change(p: &Connection, kind: usize) {
    let text: String = p
        .query_row("SELECT metadata FROM proxy_logs WHERE id='行0'", [], |r| {
            r.get(0)
        })
        .unwrap();
    p.execute("DELETE FROM proxy_logs", []).unwrap();
    if kind == 1 {
        p.execute("INSERT INTO proxy_logs VALUES('行0',?)", [text])
            .unwrap();
    }
    if kind == 2 {
        let item = Db::log_record(&entry(50000), Some(2)).unwrap();
        p.execute(
            "INSERT INTO proxy_logs VALUES(?,?)",
            params![item.id, item.body],
        )
        .unwrap();
    }
    p.execute_batch("COMMIT").unwrap();
}
#[tokio::test]
async fn 旧版换代已见证的普通前缀不再可见() {
    for earlier in [0, 32] {
        for kind in [0, 1, 2] {
            let (dir, c, p) = old(earlier).await;
            p.execute_batch("BEGIN IMMEDIATE").unwrap();
            blocked(&c, 33, 1).await;
            external_change(&p, kind);
            // 不等下一轮退避结束。先检查用量与窗口，再投递明确的新业务。
            assert!(owners(&c, 1).is_empty());
            let info = c.db.log_snapshot(None).unwrap();
            assert!(
                info["items"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .all(|x| x["id"] != "行33")
            );
            offer(&c, 1001, 3, 2);
            idle(&c).await;
            assert!(owners(&c, 1).is_empty());
            let expected = if kind == 2 {
                vec![1003, 1002, 1001, 50000]
            } else {
                vec![1003, 1002, 1001]
            };
            assert_eq!(owners(&c, 2), expected);
            c.try_close().await.unwrap();
            drop(c);
            let next = Core::isolated(dir.path()).unwrap();
            assert_eq!(owners(&next, 2), expected);
            assert!(owners(&next, 1).is_empty());
            next.db.clear_history(&next).unwrap();
            offer(&next, 2001, 1, 1);
            idle(&next).await;
            assert_eq!(owners(&next, 1), [2001]);
        }
    }
}

#[tokio::test]
async fn 退避期间清空后立刻接收的新行要么已保存要么单独可核查() {
    for earlier in [0, 32] {
        let (dir, c, p) = old(earlier).await;
        p.execute_batch("BEGIN IMMEDIATE").unwrap();
        blocked(&c, 33, 4).await;
        external_change(&p, 0);
        offer(&c, 1001, 3, 2);
        idle(&c).await;
        assert!(owners(&c, 1).is_empty());
        offer(&c, 2001, 1, 2);
        idle(&c).await;
        assert!(owners(&c, 2).contains(&2001));
        c.try_close().await.unwrap();
        drop(c);
        let next = Core::isolated(dir.path()).unwrap();
        assert!(owners(&next, 1).is_empty());
        let info = next.db.pending_log_review(&next).unwrap();
        if info["canRestore"] == true {
            assert_eq!(info["state"], "ambiguous");
            next.db
                .resolve_pending_logs(&next, "restore", info["revision"].as_str().unwrap())
                .unwrap();
        }
        let mut v = owners(&next, 2);
        v.sort();
        assert_eq!(v, [1001, 1002, 1003, 2001]);
        assert!(owners(&next, 1).is_empty());
    }
}

#[tokio::test]
async fn 旧版清空事务回滚不能误删待写() {
    let (_dir, c, p) = old(0).await;
    p.execute_batch("BEGIN IMMEDIATE").unwrap();
    blocked(&c, 1, 70).await;
    p.execute_batch("DELETE FROM proxy_logs;ROLLBACK").unwrap();
    idle(&c).await;
    assert_eq!(owners(&c, 1), (1..=70).rev().collect::<Vec<_>>());
    assert_eq!(owners(&c, 9), [0]);
}

#[tokio::test]
async fn 正常退出先于旧版清空提交时不回灌() {
    let (dir, c, p) = old(0).await;
    p.execute_batch("BEGIN IMMEDIATE").unwrap();
    blocked(&c, 33, 1).await;
    p.execute("DELETE FROM proxy_logs", []).unwrap();
    c.try_close().await.unwrap();
    p.execute_batch("COMMIT").unwrap();
    drop(c);
    let next = Core::isolated(dir.path()).unwrap();
    assert!(owners(&next, 1).is_empty());
    let info = next.db.pending_log_review(&next).unwrap();
    assert_eq!(info["state"], "cleared");
    assert_eq!(info["canRestore"], false);
}

#[tokio::test]
async fn 前端淘汰后已见证的数量不能越界() {
    let (_dir, c, p) = old(0).await;
    p.execute_batch("BEGIN IMMEDIATE").unwrap();
    blocked(&c, 1, 1000).await;
    offer(&c, 1001, 200, 1);
    assert_eq!(owners(&c, 1), (201..=1200).rev().collect::<Vec<_>>());
    external_change(&p, 0);
    idle(&c).await;
    assert!(owners(&c, 1).is_empty());
    offer(&c, 1201, 1, 2);
    idle(&c).await;
    assert_eq!(owners(&c, 2), [1201]);
}

// 仅观察队尾不产生延迟写资格；争锁时的前缀不能跨到之后到达的新行。
#[test]
fn 不把旧批拒写和前台查页当成后来行等锁() {
    let dir = tempfile::tempdir().unwrap();
    let c = Core::isolated(dir.path()).unwrap();
    let p = peer(&c);
    write(&p, "proxySettings", &json!({})).unwrap();
    let proof = log_clear::origin::capture(&p).unwrap();
    let mut q = LogBuffer {
        boundary: log_boundary::Boundary::start(proof),
        ..Default::default()
    };
    let row = |i| Arc::new(Db::log_record(&entry(i), Some(1)).unwrap());
    q.pending.push_back(row(1));
    let before = q.pending.back().cloned();
    q.pending.push_back(row(2));
    let after = q.pending.back().cloned();
    q.observe(proof, after.as_ref(), false);
    drop(after);
    q.observe(proof, before.as_ref(), true);
    drop(before);
    let (first, ready) = q.pending_batch();
    assert!(ready);
    assert_eq!(first.len(), 1);
    assert!(first[0].gate.unwrap().check(&p).is_err());
    assert!(q.evict_pending());
    let (last, ready) = q.pending_batch();
    assert!(ready && last[0].gate.unwrap().check(&p).is_ok());
    let mut changed = proof.unwrap().0;
    changed[0] ^= 1;
    q.observe(Some((changed, None)), None, false);
    assert!(q.pending.is_empty());
}
#[tokio::test]
async fn 再次清空以后不能让没有恢复权限的旧行与新代混合() {
    let (dir, c, p) = old(32).await;
    for event in [1001, 2001] {
        p.execute("DELETE FROM proxy_logs", []).unwrap();
        let x = Core::isolated(dir.path()).unwrap();
        x.db.add_log(&entry(event + 10000), Some(9)).unwrap();
        x.try_close().await.unwrap();
        reject(&p);
        offer(&c, event, 3, 2);
        idle(&c).await;
        permit(&p);
        assert_eq!(c.db.1.buffer.lock().unsaved.len(), 3);
    }
    c.try_close().await.unwrap();
    drop(c);
    let c = Core::isolated(dir.path()).unwrap();
    let reply = c.db.pending_log_review(&c).unwrap();
    assert_eq!(reply["state"], "ambiguous");
    assert_eq!(reply["count"], 3);
    c.db.resolve_pending_logs(&c, "restore", reply["revision"].as_str().unwrap())
        .unwrap();
    assert_eq!(owners(&c, 2), [2003, 2002, 2001]);
    assert!(owners(&c, 1).is_empty());
}
#[tokio::test]
async fn 空库拒写不能被追认但后来确已清空的旧批绝不再恢复() {
    let dir = tempfile::tempdir().unwrap();
    let c = Core::isolated(dir.path()).unwrap();
    let p = peer(&c);
    reject(&p);
    offer(&c, 1, 3, 1);
    idle(&c).await;
    permit(&p);
    assert!(matches!(c.db.1.buffer.lock().exit_evidence, Some(None)));
    let x = Core::isolated(dir.path()).unwrap();
    x.db.add_log(&entry(0), Some(9)).unwrap();
    p.execute("DELETE FROM proxy_logs", []).unwrap();
    c.try_close().await.unwrap();
    drop(c);
    let c = Core::isolated(dir.path()).unwrap();
    assert!(owners(&c, 1).is_empty());
    assert_eq!(c.db.pending_log_review(&c).unwrap()["state"], "none");
}

// 外部提交后再持有另一把写锁，不允许测试靠等写者空闲来隐藏跨代行。
async fn overlap(c: &Core, p: &Connection, hidden: usize, anchors: usize) {
    p.execute_batch("BEGIN IMMEDIATE").unwrap();
    blocked(c, 33, 1).await;
    {
        let _gate = c.db.0.lock();
        p.execute("DELETE FROM proxy_logs", []).unwrap();
        offer(c, 40001, hidden, 1);
        for i in 0..anchors {
            let row = Db::log_record(&entry(50000 + i), Some(9)).unwrap();
            p.execute(
                "INSERT INTO proxy_logs VALUES(?,?)",
                params![row.id, row.body],
            )
            .unwrap();
        }
        p.execute_batch("COMMIT;BEGIN IMMEDIATE").unwrap();
    }
}

fn models(v: &Value) -> Vec<usize> {
    v["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["model"].as_str().unwrap().parse().unwrap())
        .collect()
}

#[tokio::test]
async fn 可见边界只给同代后缀计数翻页和用量() {
    let (dir, c, p) = old(0).await;
    overlap(&c, &p, 2, 1).await;
    let first = c.db.log_snapshot(None).unwrap();
    assert_eq!(first["total"], 1);
    assert_eq!(models(&first), [50000]);
    assert!(first["pendingLogWrites"].is_null());
    let revision = first["revision"].as_str().unwrap();
    assert_eq!(
        c.db.log_snapshot(Some(revision)).unwrap()["unchanged"],
        true
    );
    assert!(owners(&c, 1).is_empty());
    assert_eq!(c.db.1.buffer.lock().pending.len(), 2);
    offer(&c, 1001, 3, 2);
    let a = c.db.logs(None, 2).unwrap();
    let b = c.db.logs(Some("行1002"), 2).unwrap();
    assert_eq!(a["total"], 4);
    assert_eq!(b["total"], 4);
    assert_eq!(a["pendingLogWrites"], 3);
    assert_eq!(models(&a), [1003, 1002]);
    assert_eq!(models(&b), [1001, 50000]);
    let hidden = c.db.logs(Some("行40002"), 10).unwrap();
    assert!(models(&hidden).is_empty());
    assert_eq!(hidden["total"], 4);
    let snap = c.db.log_snapshot(Some(revision)).unwrap();
    assert_eq!(snap["unchanged"], false);
    assert_eq!(snap["pendingLogWrites"], 3);
    assert_eq!(models(&snap), [1003, 1002, 1001, 50000]);
    assert_eq!(owners(&c, 2), [1003, 1002, 1001]);
    assert_eq!(owners(&c, 9), [50000]);
    assert!(owners(&c, 1).is_empty() && owners(&c, 8).is_empty());
    p.execute_batch("ROLLBACK").unwrap();
    idle(&c).await;
    assert_eq!(owners(&c, 2), [1003, 1002, 1001]);
    assert!(owners(&c, 1).is_empty());
    c.try_close().await.unwrap();
    drop(c);
    let c = Core::isolated(dir.path()).unwrap();
    assert_eq!(owners(&c, 2), [1003, 1002, 1001]);
    assert!(owners(&c, 1).is_empty());
    let info = c.db.pending_log_review(&c).unwrap();
    assert_eq!(info["state"], "ambiguous");
    assert_eq!(info["count"], 2);
}

#[tokio::test]
async fn 可见边界满区轮转只淘汰可见行且再次清空不回灌() {
    let (dir, c, p) = old(0).await;
    overlap(&c, &p, 2, 3).await;
    assert_eq!(owners(&c, 9), [50002, 50001, 50000]);
    offer(&c, 1001, 1000, 2);
    let mut expected = (1003..=2000).rev().collect::<Vec<_>>();
    expected.extend([50002, 50001]);
    let v = c.db.logs(None, LOG_CAPACITY).unwrap();
    assert_eq!(v["total"], 1000);
    assert_eq!(v["pendingLogWrites"], 998);
    assert_eq!(models(&v), expected);
    assert_eq!(
        models(&c.db.logs(Some("行1003"), 10).unwrap()),
        [50002, 50001]
    );
    assert_eq!(models(&c.db.log_snapshot(None).unwrap()), expected);
    assert!(owners(&c, 1).is_empty());
    {
        let q = c.db.1.buffer.lock();
        assert_eq!(q.pending.len(), LOG_CAPACITY);
        assert_eq!(q.pending[0].id, "行40001");
        assert_eq!(q.pending[1].id, "行40002");
    }
    p.execute_batch("DELETE FROM proxy_logs;COMMIT;BEGIN IMMEDIATE")
        .unwrap();
    let cleared = c.db.logs(None, 10).unwrap();
    assert_eq!(cleared["total"], 0);
    assert!(cleared["pendingLogWrites"].is_null());
    offer(&c, 3001, 1, 2);
    p.execute_batch("ROLLBACK").unwrap();
    idle(&c).await;
    c.try_close().await.unwrap();
    drop(c);
    let c = Core::isolated(dir.path()).unwrap();
    assert_eq!(owners(&c, 2), [3001]);
    assert!(owners(&c, 1).is_empty());
    assert_eq!(c.db.pending_log_review(&c).unwrap()["state"], "none");
}

#[tokio::test]
async fn 可见边界已满全是待核则拒收且锁内退出不丢原批() {
    let (dir, c, p) = old(0).await;
    overlap(&c, &p, LOG_CAPACITY, 0).await;
    assert_eq!(c.db.logs(None, 10).unwrap()["total"], 0);
    offer(&c, 1001, 1, 2);
    let page = c.db.logs(None, 10).unwrap();
    assert_eq!(page["logWriteFailures"], 1);
    assert!(page["pendingLogWrites"].is_null() && models(&page).is_empty());
    assert!(owners(&c, 1).is_empty() && owners(&c, 2).is_empty());
    {
        let q = c.db.1.buffer.lock();
        assert_eq!(q.pending.len(), LOG_CAPACITY);
        assert_eq!(q.pending[0].id, "行40001");
        assert_eq!(q.pending[999].id, "行41000");
    }
    c.try_close().await.unwrap();
    p.execute_batch("ROLLBACK").unwrap();
    drop(c);
    let c = Core::isolated(dir.path()).unwrap();
    let info = c.db.pending_log_review(&c).unwrap();
    assert_eq!(info["state"], "ambiguous");
    assert_eq!(info["count"], LOG_CAPACITY);
    assert!(owners(&c, 1).is_empty() && owners(&c, 2).is_empty());
}
