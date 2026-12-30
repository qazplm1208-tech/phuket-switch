//! 真实本机管理端口和实例锁，用户目录、账户、更新及外部服务都不参与。
use super::*;
use rusqlite::Connection;
use serde_json::json;
use std::fs;

fn temp() -> tempfile::TempDir {
    tempfile::Builder::new()
        .prefix("runtime-close-")
        .tempdir_in(std::env::current_exe().unwrap().parent().unwrap())
        .unwrap()
}

async fn launch(dir: &Path) -> Runtime {
    fs::create_dir_all(dir.join("home")).unwrap();
    Runtime::launch(
        dir.join("home"),
        dir.join("data"),
        dir.join("resources"),
        0,
        false,
    )
    .await
    .unwrap()
}

#[tokio::test]
async fn failed_stop_keeps_instance_and_retry_never_reopens_listeners() {
    let dir = temp();
    let mut service = launch(dir.path()).await;
    let c = service.core.clone();
    let data = c.data.clone();
    assert_eq!(c.retry_log_close().await.unwrap_err().status, 409);
    assert!(!c.shutdown.is_cancelled());
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let res = client
        .get(format!("http://{}/api/health", service.addr))
        .send()
        .await
        .unwrap();
    assert!(res.status().is_success());
    drop(res);
    drop(client);
    let local = TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))
        .await
        .unwrap();
    let port = local.local_addr().unwrap().port();
    drop(local);
    let mut settings = c.db.get("proxySettings").unwrap();
    settings["port"] = json!(port);
    c.db.set("proxySettings", &settings).unwrap();
    c.call("POST", "/api/proxy/start", json!({})).await.unwrap();
    assert_eq!(c.proxy_status().unwrap()["running"], true);
    for name in [
        "native-pending-logs.jsonl",
        "native-pending-logs-2.batch",
        "native-pending-logs-3.batch",
    ] {
        fs::create_dir(data.join(name)).unwrap();
    }
    let lock = Connection::open(data.join("phuket-switch.db")).unwrap();
    lock.execute_batch("BEGIN IMMEDIATE").unwrap();
    c.db.record_response(&json!({"id":"重试行","statusCode":200}), Some(3));
    let err = service.try_stop().await.unwrap_err();
    assert_eq!(err.code, "PENDING_LOGS_UNSAVED");
    assert!(!err.message.contains("重试行"));
    assert!(service.listener.is_none() && c.shutdown.is_cancelled());
    assert_eq!(c.proxy_status().unwrap()["running"], false);
    assert!(instance_lock(&data).is_err());
    assert_eq!(c.db.billing_logs(3).unwrap().len(), 1);
    assert_eq!(
        service.try_stop().await.unwrap_err().code,
        "PENDING_LOGS_UNSAVED"
    );
    assert!(instance_lock(&data).is_err());
    assert!(tokio::net::TcpStream::connect(service.addr).await.is_err());
    assert!(
        tokio::net::TcpStream::connect((std::net::Ipv4Addr::LOCALHOST, port))
            .await
            .is_err()
    );
    lock.execute_batch("ROLLBACK").unwrap();
    c.retry_log_close().await.unwrap();
    c.retry_log_close().await.unwrap();
    service.try_stop().await.unwrap();
    assert!(instance_lock(&data).is_err());
    assert_eq!(c.db.billing_logs(3).unwrap().len(), 1);
    assert_eq!(
        lock.query_row("SELECT count(*) FROM proxy_logs", [], |r| r
            .get::<_, i64>(0))
            .unwrap(),
        1
    );
    assert!(c.shutdown.is_cancelled());
    drop(lock);
    drop(service);
    assert!(instance_lock(&data).is_ok());
    drop(c);
    let check = Core::isolated(dir.path()).unwrap();
    assert_eq!(check.db.billing_logs(3).unwrap().len(), 1);
}

#[tokio::test]
async fn normal_stop_and_existing_callers_are_idempotent() {
    let dir = temp();
    let service = launch(dir.path()).await;
    let core = service.core.clone();
    let saved = core.data.clone();
    core.db.record_response(&json!({"id":"正常退出"}), Some(1));
    core.try_close().await.unwrap();
    core.try_close().await.unwrap();
    service.stop().await;
    core.close().await;
    assert!(instance_lock(&saved).is_ok());
    assert_eq!(core.db.billing_logs(1).unwrap().len(), 1);
}
