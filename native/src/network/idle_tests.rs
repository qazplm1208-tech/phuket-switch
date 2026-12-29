//! 只使用本机合成代理、DNS 与物理网卡替身。比较上游看到的连接，不输出地址和凭据。
use super::*;

async fn request(lease: idle::Lease, url: &Url) -> bool {
    let result = lease
        .client
        .post(url.clone())
        .body("模拟请求")
        .timeout(Duration::from_secs(3))
        .send()
        .await;
    let Ok(response) = result else {
        return false;
    };
    lease.observe(&response);
    response.status().is_success() && response.bytes().await.is_ok()
}
async fn send(core: &Core, target: &str) {
    let url = Url::parse(target).unwrap();
    assert!(request(forwarding_client(core, &url).await, &url).await);
}

#[tokio::test]
async fn proxy_and_preselected_proxy_keep_their_approved_exit_after_rotation() {
    for preselected in [false, true] {
        let (_dir, mut core) = isolated();
        let direct = Server::listen().await;
        let proxy = Server::listen().await;
        core.base_url = direct.url();
        env(&core, &proxy, true);
        if preselected {
            core.network.0.environment.fixture.lock().1.fingerprint = Some([1; 32]);
        }
        let config = set_mode(&core, "proxy").await;
        assert_eq!(config["routing"]["active"], "proxy");
        assert_eq!(
            config["routing"]["proxyPath"]["state"] == "ready",
            preselected
        );
        let url = format!("{}/v1/short-idle", core.base_url);
        send(&core, &url).await;
        tokio::time::sleep(Duration::from_millis(95)).await;
        send(&core, &url).await;
        let selected: Vec<_> = proxy
            .calls
            .records
            .lock()
            .iter()
            .filter(|(_, r, _)| r.contains("/v1/short-idle"))
            .map(|r| r.0)
            .collect();
        assert_eq!(selected.len(), 2);
        assert_ne!(selected[0], selected[1]);
        assert_eq!(direct.calls.connections.load(Ordering::Relaxed), 0);
        if preselected {
            let first = proxy
                .calls
                .records
                .lock()
                .iter()
                .find(|(_, r, _)| r.contains("/v1/models"))
                .unwrap()
                .0;
            assert_eq!(first, selected[0]);
            assert_eq!(state(&core).await["routing"]["proxyPath"]["state"], "ready");
        }
        close(&core).await;
    }
}

#[tokio::test]
async fn physical_lease_survives_rotation_but_does_not_bypass_expired_binding() {
    let (_dir, core) = isolated();
    let server = Server::listen().await;
    let token = core.network.0.cancel.child_token();
    let adapter = bridge::Bridge::new(
        nic::Adapter::mock(0),
        platform::Identity::default(),
        token.clone(),
    );
    let url = Url::parse(&format!("{}/v1/short-idle", server.url())).unwrap();
    let pool = Pool::build(
        &core,
        &url,
        &Route::Physical(adapter),
        &Endpoint::Default,
        true,
    )
    .unwrap();
    assert!(request(pool.clients.checkout().await.unwrap(), &url).await);
    tokio::time::sleep(Duration::from_millis(95)).await;
    assert!(request(pool.clients.checkout().await.unwrap(), &url).await);
    assert_eq!(server.calls.connections.load(Ordering::Relaxed), 2);
    token.cancel();
    tokio::time::sleep(Duration::from_millis(95)).await;
    assert!(!request(pool.clients.checkout().await.unwrap(), &url).await);
    assert_eq!(server.count("POST "), 2);
    close(&core).await;
}

#[tokio::test]
async fn hints_do_not_cross_origins_or_replace_an_injected_inherited_client() {
    let (_dir, mut core) = isolated();
    let first = Server::listen().await;
    let second = Server::listen().await;
    let short = format!("{}/v1/short-idle", first.local());
    let unknown = format!("{}/v1/ordinary", second.local());
    send(&core, &short).await;
    send(&core, &unknown).await;
    tokio::time::sleep(Duration::from_millis(95)).await;
    send(&core, &short).await;
    send(&core, &unknown).await;
    assert_eq!(first.calls.connections.load(Ordering::Relaxed), 2);
    assert_eq!(second.calls.connections.load(Ordering::Relaxed), 1);
    let custom = Server::listen().await;
    core.base_url = custom.url();
    let mut headers = reqwest::header::HeaderMap::new();
    headers.insert(
        "x-preserve-client",
        reqwest::header::HeaderValue::from_static("yes"),
    );
    core.client = transport::builder()
        .default_headers(headers)
        .resolve(
            "service.native.invalid",
            std::net::SocketAddr::new(Ipv4Addr::LOCALHOST.into(), 0),
        )
        .build()
        .unwrap();
    let inherited = format!("{}/v1/short-idle", core.base_url);
    send(&core, &inherited).await;
    tokio::time::sleep(Duration::from_millis(95)).await;
    send(&core, &inherited).await;
    assert_eq!(custom.count("POST "), 2);
    assert!(
        custom
            .calls
            .records
            .lock()
            .iter()
            .all(|(_, _, head)| head.contains("x-preserve-client: yes"))
    );
    close(&core).await;
}
