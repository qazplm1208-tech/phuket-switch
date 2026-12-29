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

// 只为本机测试替换解析和标记；产品入口绑定的是原生默认工厂。
fn synthetic_inherited(ttl: Duration) -> reqwest::Result<Client> {
    transport::builder()
        .user_agent("native-inherited")
        .resolve(
            "service.native.invalid",
            std::net::SocketAddr::new(Ipv4Addr::LOCALHOST.into(), 0),
        )
        .pool_idle_timeout(ttl)
        .build()
}

#[tokio::test]
async fn only_native_launch_binds_the_inherited_factory() {
    let (dir, core) = isolated();
    assert!(core.network.1.is_none());
    let run = crate::runtime::Runtime::launch(
        dir.path().join("home"),
        dir.path().join("runtime"),
        dir.path().join("resources"),
        0,
        false,
    )
    .await
    .unwrap();
    assert!(run.core.network.1.is_some());
    run.stop().await;
    close(&core).await;
}

#[tokio::test]
async fn inherited_traffic_shares_one_generation_per_origin_and_rotates_on_changes() {
    let (_dir, mut core) = isolated();
    core.network.bind_inherited(synthetic_inherited);
    let first = Server::listen().await;
    let other = Server::listen().await;
    core.base_url = first.url();
    let short = format!("{}/v1/short-idle", first.url());
    let ordinary = format!("{}/v1/ordinary", other.url());
    post(&core, "manage").await.unwrap();
    send(&core, &short).await;
    send(&core, &ordinary).await;
    tokio::time::sleep(Duration::from_millis(95)).await;
    post(&core, "manage").await.unwrap();
    send(&core, &short).await;
    send(&core, &ordinary).await;
    assert_eq!(first.calls.connections.load(Ordering::Relaxed), 2);
    assert_eq!(other.calls.connections.load(Ordering::Relaxed), 1);
    assert!(
        first
            .calls
            .records
            .lock()
            .iter()
            .all(|(_, _, headers)| headers.contains("user-agent: native-inherited"))
    );
    // 不改变主服务的出口，单改系统例外，再改回。已退役的池不能重新启用。
    let fixture = &core.network.0.environment.fixture;
    for value in ["unused.invalid", ""] {
        fixture.lock().0.no_proxy = value.into();
        send(&core, &ordinary).await;
    }
    fixture.lock().1.fingerprint = Some([6; 32]);
    send(&core, &ordinary).await;
    assert_eq!(other.calls.connections.load(Ordering::Relaxed), 4);
    close(&core).await;
}

#[tokio::test]
async fn inherited_fallback_yields_to_the_preheated_path_and_resumes_only_after_expiry() {
    let (_dir, mut core) = isolated();
    let service = Server::listen().await;
    core.base_url = service.url();
    core.network.bind_inherited(synthetic_inherited);
    core.network.0.environment.fixture.lock().1.fingerprint = Some([8; 32]);
    let policy = Policy::read(&core, &policy::target(&core).unwrap(), true).unwrap();
    assert!(policy.can_preselect(Lane::Direct));
    let short = format!("{}/v1/short-idle", service.url());
    send(&core, &short).await;
    tokio::time::sleep(Duration::from_millis(95)).await;
    post(&core, "manage").await.unwrap();
    assert_eq!(service.calls.connections.load(Ordering::Relaxed), 2);
    // 预选只使用既有合成解析夹具；成功后必须复用实际预热的连接。
    let info = dns::Evidence::classify(vec!["1.1.1.1".parse().unwrap()], false);
    let selected = paths::preselect(
        &core,
        &policy,
        &Route::Direct,
        Some(&info),
        Instant::now() + Duration::from_secs(4),
    )
    .await;
    assert!(selected.ready.is_some());
    store(&core, &policy, &Route::Direct, selected);
    send(&core, &short).await;
    tokio::time::sleep(Duration::from_millis(95)).await;
    send(&core, &short).await;
    core.network.0.state.lock().paths[0].expires = Some(Instant::now());
    post(&core, "after").await.unwrap();
    {
        let records = service.calls.records.lock();
        let warm = records
            .iter()
            .rev()
            .find(|(_, r, _)| r.contains("/v1/models"))
            .unwrap()
            .0;
        let posts: Vec<_> = records
            .iter()
            .filter(|(_, r, _)| r.starts_with("POST"))
            .collect();
        assert_eq!(posts.len(), 5);
        assert_eq!(warm, posts[2].0);
        assert_ne!(posts[2].0, posts[3].0);
        for (i, entry) in posts.iter().enumerate() {
            assert_eq!(
                entry.2.contains("user-agent: native-inherited"),
                matches!(i, 0 | 1 | 4)
            );
        }
    }
    close(&core).await;
}

#[tokio::test]
async fn inherited_checkout_never_downgrades_a_required_or_changed_proxy() {
    let (_dir, mut core) = isolated();
    let direct = Server::listen().await;
    let proxy = Server::listen().await;
    core.base_url = direct.url();
    core.network.bind_inherited(synthetic_inherited);
    let url = Url::parse(&format!("{}/v1/ordinary", direct.url())).unwrap();
    let cold = dispatch(&core, &url).unwrap();
    let other = Url::parse("http://service.native.invalid:31000/").unwrap();
    let warm = dispatch(&core, &other).unwrap();
    // 只预先取得客户端，不向额外地址发包。
    assert!(warm.checkout(&core).await.is_some());
    env(&core, &proxy, true);
    post(&core, "manage").await.unwrap();
    send(&core, url.as_str()).await;
    assert!(cold.checkout(&core).await.is_none());
    assert!(warm.checkout(&core).await.is_none());
    assert_eq!(proxy.count("POST "), 2);
    core.network.0.environment.fixture.lock().0.env_http = "http://127.0.0.1:15722".into();
    assert!(dispatch(&core, &url).is_err());
    assert!(post(&core, "blocked").await.is_err());
    assert_eq!(proxy.count("POST "), 2);
    assert_eq!(direct.calls.connections.load(Ordering::Relaxed), 0);
    close(&core).await;
}

#[tokio::test]
async fn failed_inherited_rotation_cannot_use_the_original_or_startup_client() {
    let (_dir, mut core) = isolated();
    let service = Server::listen().await;
    core.base_url = service.url();
    core.client = synthetic_inherited(DEFAULT_IDLE).unwrap();
    core.network.bind_inherited(|ttl| {
        if ttl == DEFAULT_IDLE {
            return synthetic_inherited(ttl);
        }
        // 非法请求头只用于让构造器明确失败，不发送请求。
        Client::builder().user_agent("\n").build()
    });
    send(&core, &format!("{}/v1/short-idle", service.url())).await;
    tokio::time::sleep(Duration::from_millis(95)).await;
    assert!(post(&core, "manage").await.is_err());
    assert_eq!(service.count("POST "), 1);
    close(&core).await;
}

#[tokio::test]
async fn idle_pool_eviction_does_not_revoke_an_already_selected_legal_exit() {
    let (_dir, mut core) = isolated();
    core.network.bind_inherited(synthetic_inherited);
    let url = Url::parse("http://service.native.invalid:31000/").unwrap();
    let first = dispatch(&core, &url).unwrap();
    // 只选路，不对这些端口发起连接。
    for port in 31001..31041 {
        let mut next = url.clone();
        next.set_port(Some(port)).unwrap();
        dispatch(&core, &next).unwrap();
    }
    assert_eq!(core.network.0.state.lock().pool.len(), 32);
    assert!(first.checkout(&core).await.is_some());
    close(&core).await;
}
