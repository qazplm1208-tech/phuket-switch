//! 只使用临时独立库。单向标记只能撤销迟到的确认，不是导入许可。
use super::*;
use serde_json::json;
use std::fs;

fn row(n: usize) -> Value {
    json!({"id":format!("local-{n}"),"createdAt":"2026-12-30T01:00:00Z","statusCode":200,"model":format!("本机-{n}")})
}

fn raw() -> Vec<u8> {
    let mut data = LOG_HEADER.to_vec();
    for n in 1..=2 {
        let record = Db::log_record(&row(n), Some(1)).unwrap();
        data.extend_from_slice(record.body.as_bytes());
        data.push(b'\n');
    }
    data
}
fn db(c: &Core) -> Connection {
    Connection::open(c.data.join("phuket-switch.db")).unwrap()
}

#[test]
fn 没有末行的代次只允许失效_不能替后来行背书() {
    let dir = tempfile::tempdir().unwrap();
    let c = Core::isolated(dir.path()).unwrap();
    let peer = db(&c);
    let epoch = capture(&peer).unwrap().unwrap();
    assert!(epoch.1.is_none());
    let data = raw();
    let mut marked = data.clone();
    Publication::new(&peer, Some(epoch), None)
        .tag(&mut marked)
        .unwrap();
    let payload = &marked[LOG_HEADER.len()..];
    assert!(payload.starts_with(LIMIT_PREFIX) && !payload.starts_with(PREFIX));
    assert!(!String::from_utf8_lossy(payload).contains(&hex::encode(epoch.0)));
    assert_eq!(project(payload).unwrap().unwrap(), data[LOG_HEADER.len()..]);
    assert!(classify(&peer, &marked) == Origin::Unknown);
    peer.execute("DELETE FROM proxy_logs", []).unwrap();
    assert!(classify(&peer, &marked) == Origin::Unknown);
    c.db.add_log(&row(8), Some(2)).unwrap();
    let positive = capture(&peer).unwrap();
    let mut full = data.clone();
    Publication::new(&peer, positive, Some(epoch.0))
        .tag(&mut full)
        .unwrap();
    let mut manual = data.clone();
    Publication::new(&peer, None, Some(epoch.0))
        .tag(&mut manual)
        .unwrap();
    assert!(classify(&peer, &full) == Origin::Known);
    assert!(classify(&peer, &manual) == Origin::Unknown);
    assert!(classify(&peer, &marked) == Origin::Unknown);
    peer.execute_batch("BEGIN IMMEDIATE;DELETE FROM proxy_logs;ROLLBACK")
        .unwrap();
    assert!(classify(&peer, &marked) == Origin::Unknown);
    peer.execute("DELETE FROM proxy_logs", []).unwrap();
    c.db.add_log(&row(8), Some(2)).unwrap();
    for packet in [&full, &manual, &marked] {
        assert!(classify(&peer, packet) == Origin::Cleared);
    }
    let mut unmarked = data.clone();
    Publication::new(&peer, None, None)
        .tag(&mut unmarked)
        .unwrap();
    assert_eq!(unmarked, data);
    assert!(classify(&peer, &unmarked) == Origin::Unknown);
    for pos in [
        LOG_HEADER.len() + LIMIT_PREFIX.len(),
        LOG_HEADER.len() + LIMIT_PREFIX.len() + 64,
        marked.len() - 1,
    ] {
        let mut changed = marked.clone();
        changed[pos] = if changed[pos] == b'f' { b'e' } else { b'f' };
        assert!(classify(&peer, &changed) == Origin::Unknown);
    }
    peer.execute_batch("DROP TRIGGER native_log_epoch_rotate_v1")
        .unwrap();
    assert!(classify(&peer, &marked) == Origin::Unknown);
}

#[test]
fn 跨库或同路径换库缺乏本库失效依据() {
    let dir = tempfile::tempdir().unwrap();
    let mut file = raw();
    let old_path = dir.path().join("first");
    {
        let c = Core::isolated(&old_path).unwrap();
        let sql = db(&c);
        Publication::new(&sql, capture(&sql).unwrap(), None)
            .tag(&mut file)
            .unwrap();
        assert!(file[LOG_HEADER.len()..].starts_with(LIMIT_PREFIX));
    }
    let foreign = Core::isolated(&dir.path().join("foreign")).unwrap();
    assert!(classify(&db(&foreign), &file) == Origin::Unknown);
    // 保留原库，另用空目录重建同一逻辑路径；不得仅凭路径相同、代次不同就判定清空。
    fs::rename(&old_path, dir.path().join("held")).unwrap();
    let replaced = Core::isolated(&old_path).unwrap();
    assert!(classify(&db(&replaced), &file) == Origin::Unknown);
}

#[tokio::test]
async fn 三批统一换代后均只准清理且不影响同号新行() {
    let dir = tempfile::tempdir().unwrap();
    for i in 1..=3 {
        let c = Core::isolated(dir.path()).unwrap();
        let peer = db(&c);
        peer.execute_batch("BEGIN IMMEDIATE").unwrap();
        c.db.record_response(&row(i), Some(1));
        c.db.close_logs(&c).await.unwrap();
        peer.execute_batch("ROLLBACK").unwrap();
        c.try_close().await.unwrap();
    }
    let c = Core::isolated(dir.path()).unwrap();
    let before = c.db.pending_log_review(&c).unwrap();
    assert_eq!(before["state"], "ambiguous");
    assert!(before["canRestore"] == true && c.db.billing_logs(1).unwrap().is_empty());
    c.db.add_log(&row(8), Some(2)).unwrap();
    assert_eq!(c.db.pending_log_review(&c).unwrap()["state"], "ambiguous");
    db(&c).execute("DELETE FROM proxy_logs", []).unwrap();
    c.db.add_log(&row(1), Some(2)).unwrap();
    let decide = |action: &str, r: &Value| {
        c.db.resolve_pending_logs(&c, action, r["revision"].as_str().unwrap())
    };
    assert_eq!(decide("restore", &before).unwrap_err().status, 409);
    for remaining in (0..3).rev() {
        let v = c.db.pending_log_review_v2(&c).unwrap();
        let r = &v["review"];
        assert_eq!(r, &c.db.pending_log_review(&c).unwrap());
        assert_eq!(r["state"], "cleared");
        assert_eq!(r["count"], 0);
        assert!(r["canRestore"] == false && r["canDiscard"] == true);
        assert!(!v.to_string().contains("_nativePending") && !v.to_string().contains("local-"));
        assert_eq!(decide("restore", r).unwrap_err().status, 403);
        assert_eq!(
            decide("discard", r).unwrap()["pendingRecoveryError"],
            remaining != 0
        );
        assert_eq!(decide("discard", r).unwrap_err().status, 409);
    }
    assert!(c.db.billing_logs(1).unwrap().is_empty());
    assert_eq!(c.db.billing_logs(2).unwrap().len(), 1);
    assert_eq!(c.db.pending_log_review(&c).unwrap()["state"], "none");
    c.try_close().await.unwrap();
}
