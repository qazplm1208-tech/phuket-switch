//! 只用临时数据库、本机模拟上游和模拟代理。
use super::*;
use std::net::{IpAddr, Ipv4Addr};

fn isolated() -> (tempfile::TempDir, Core) {
    let dir = tempfile::tempdir_in(std::env::current_exe().unwrap().parent().unwrap()).unwrap();
    let mut core = Core::isolated(dir.path()).unwrap();
    core.base_url = "http://127.0.0.1:1".into();
    core.client = transport::builder().build().unwrap();
    (dir, core)
}
#[test]
fn decisions_and_hold() {
    use Lane::*;
    for (a, b, previous, held, expected) in [
        (Some(110), Some(80), Direct, false, Direct),
        (Some(1300), Some(1200), Direct, false, Direct),
        (Some(100), Some(350), Proxy, true, Proxy),
        (Some(100), Some(350), Proxy, false, Direct),
        (None, Some(170), Direct, true, Proxy),
        (Some(200), None, Proxy, true, Direct),
        (None, None, Proxy, true, Proxy),
    ] {
        assert_eq!(policy::choose(a, b, previous, held).0, expected);
    }
}
#[test]
fn private_and_virtual_are_not_cached() {
    for ip in [
        "127.0.0.1",
        "10.1.2.3",
        "192.168.1.1",
        "::ffff:10.0.0.1",
        "2001:db8::1",
        "198.18.0.2",
        "198.19.1.3",
        "fe80::1",
        "::1",
    ] {
        let value = ip.parse::<IpAddr>().unwrap();
        assert!(!dns::public(value));
        assert!(
            dns::Source::addresses(
                0,
                vec![(value, 60), (IpAddr::V4(Ipv4Addr::new(1, 1, 1, 1)), 60)],
                Instant::now()
            )
            .answers
            .is_empty()
        );
    }
}
#[tokio::test]
async fn empty_state() {
    let (_dir, core) = isolated();
    let v = handle(&core, "GET", "/api/network/startup-check", json!({}))
        .await
        .unwrap();
    assert_eq!(v["status"], "idle");
    assert_eq!(v["routing"]["config"]["mode"], "inherit");
    close(&core).await;
}

use std::sync::atomic::{AtomicU16, AtomicUsize};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    net::{TcpListener, TcpStream},
};
#[derive(Clone, Default)]
struct Calls {
    records: Arc<Mutex<Vec<(u16, String, String)>>>,
    connections: Arc<AtomicUsize>,
    delay: Arc<AtomicU64>,
    status: Arc<AtomicU16>,
    reject: Arc<AtomicBool>,
    stop: CancellationToken,
}
struct Server {
    port: u16,
    calls: Calls,
}
impl Drop for Server {
    fn drop(&mut self) {
        self.calls.stop.cancel();
    }
}
impl Server {
    async fn listen() -> Self {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let calls = Calls::default();
        let c = calls.clone();
        tokio::spawn(async move {
            loop {
                let stream = tokio::select! {
                    _=c.stop.cancelled()=>break,
                    s=listener.accept()=>s.unwrap().0,
                };
                c.connections.fetch_add(1, Ordering::Relaxed);
                let c = c.clone();
                tokio::spawn(async move {
                    tokio::select! {_=c.stop.cancelled()=>{},_=mock_connection(stream,&c)=>{}}
                });
            }
        });
        Self { port, calls }
    }
    fn url(&self) -> String {
        format!("http://service.native.invalid:{}", self.port)
    }
    fn local(&self) -> String {
        format!("http://127.0.0.1:{}", self.port)
    }
    fn proxy(&self) -> String {
        format!("http://mock:p%40ss@127.0.0.1:{}", self.port)
    }
    fn count(&self, prefix: &str) -> usize {
        self.calls
            .records
            .lock()
            .iter()
            .filter(|(_, req, _)| req.starts_with(prefix))
            .count()
    }
    fn delay(&self, ms: u64) {
        self.calls.delay.store(ms, Ordering::Relaxed);
    }
}
async fn mock_connection(stream: TcpStream, c: &Calls) -> std::io::Result<()> {
    let peer = stream.peer_addr()?.port();
    stream.set_nodelay(true)?;
    let mut reader = BufReader::new(stream);
    loop {
        let mut head = String::new();
        if reader.read_line(&mut head).await? == 0 {
            return Ok(());
        }
        let first = head.trim_end().to_string();
        let mut len = 0;
        loop {
            let mut line = String::new();
            if reader.read_line(&mut line).await? == 0 {
                return Ok(());
            }
            if line == "\r\n" {
                break;
            }
            if let Some(n) = line.to_lowercase().strip_prefix("content-length: ") {
                len = n.trim().parse().unwrap();
            }
            head.push_str(&line);
        }
        let mut body = vec![0u8; len];
        reader.read_exact(&mut body).await?;
        c.records
            .lock()
            .push((peer, first.clone(), head.to_ascii_lowercase()));
        let s = reader.get_mut();
        if first.starts_with("CONNECT ") {
            if c.reject.load(Ordering::Relaxed) {
                s.write_all(b"HTTP/1.1 407 Denied\r\nContent-Length: 0\r\n\r\n")
                    .await?;
                return Ok(());
            }
            s.write_all(b"HTTP/1.1 200 OK\r\n\r\n").await?;
            continue;
        }
        if first.contains("/drop") {
            return Ok(());
        }
        if first.contains("/ws ") {
            s.write_all(b"HTTP/1.1 101 Switching Protocols\r\nConnection: Upgrade\r\nUpgrade: websocket\r\nSec-WebSocket-Accept: s3pPLMBiTxaQ9kYGzzhZRbK+xOo=\r\n\r\n").await?;
            let mut line = [0; 5];
            s.read_exact(&mut line).await?;
            s.write_all(&line).await?;
            return Ok(());
        }
        if first.contains("/events") {
            s.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: 25\r\n\r\ndata: first\n\n").await?;
            tokio::time::sleep(Duration::from_millis(180)).await;
            s.write_all(b"data: done\n\n").await?;
            continue;
        }
        let mut code = 200;
        let mut mime = "application/json";
        let mut body = if first.starts_with("HEAD ") {
            String::new()
        } else {
            r#"{"secret":"private-body"}"#.to_owned()
        };
        if first.starts_with("OPTIONS ") {
            body =
                json!({"unsafe":false,"entries":[{"handle":"a".repeat(64),"family":4,"ttl":56}]})
                    .to_string();
        }
        if first.contains("/v1/models") {
            let ms = c.delay.load(Ordering::Relaxed);
            if ms != 0 {
                tokio::time::sleep(Duration::from_millis(ms)).await;
            }
            code = match c.status.load(Ordering::Relaxed) {
                0 => 401,
                299 => {
                    mime = "text/html";
                    200
                }
                n => n,
            };
        } else if first.contains("/busy") {
            code = 503;
        } else if first.contains("/redirect") {
            code = 302;
        }
        let idle = if first.contains("/v1/short-idle") {
            "Keep-Alive: timeout=0\r\n"
        } else {
            ""
        };
        let response = format!(
            "HTTP/1.1 {code} OK\r\n{idle}Content-Type: {mime}\r\nLocation: /never\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        );
        s.write_all(response.as_bytes()).await?;
    }
}
fn env(core: &Core, server: &Server, required: bool) {
    let mut fixture = core.network.0.environment.fixture.lock();
    fixture.0 = if required {
        policy::Settings {
            env_http: server.proxy(),
            ..Default::default()
        }
    } else {
        policy::Settings {
            server: Some(server.proxy()),
            ..Default::default()
        }
    };
}
async fn check(core: &Core) -> Value {
    handle(core, "POST", "/api/network/startup-check", json!({}))
        .await
        .unwrap()
}
async fn state(core: &Core) -> Value {
    handle(core, "GET", "/api/network/startup-check", json!({}))
        .await
        .unwrap()
}
async fn set_mode(core: &Core, mode: &str) -> Value {
    let id = state(core).await["routing"]["proxyId"].clone();
    handle(core,"PUT","/api/network/routing",json!({"mode":mode,
        "allowDirect":matches!(mode,"direct"|"auto"),"allowProxy":matches!(mode,"proxy"|"auto"),"proxyId":id})).await.unwrap()
}
async fn post(core: &Core, suffix: &str) -> reqwest::Result<String> {
    let url = format!("{}/{}", core.base_url, suffix);
    client(core, &url)
        .await
        .post(url)
        .body("模拟请求")
        .timeout(Duration::from_secs(2))
        .send()
        .await?
        .text()
        .await
}
#[tokio::test]
async fn automatic_selection_pool_hold_failure_and_redaction() {
    let (_dir, mut core) = isolated();
    let direct = Server::listen().await;
    let proxy = Server::listen().await;
    core.base_url = direct.url();
    env(&core, &proxy, false);
    direct.delay(135);
    let r = set_mode(&core, "auto").await;
    assert_eq!(r["routing"]["active"], "proxy", "{}", r["report"]);
    assert_eq!(r["dnsFlush"], Value::Null);
    assert_eq!(r["recheckedAfterFlush"], false);
    for lane in ["direct", "proxy"] {
        assert_eq!(r[lane]["ok"], true, "{}", r["report"]);
        assert_eq!(r[lane]["api"][0]["reused"], false);
        assert_eq!(r[lane]["api"][1]["reused"], true);
        assert_eq!(r[lane]["website"]["statusCode"], 200);
    }
    assert!(r["proxy"]["api"][0]["tunnelMs"].is_number());
    for bad in [
        "private-body",
        "mock:",
        "p%40ss",
        "p@ss",
        "proxy-authorization",
        "Basic ",
        "127.0.0.1",
    ] {
        assert!(!r.to_string().contains(bad));
    }
    assert_eq!(proxy.count("CONNECT "), 2);
    assert!(proxy.calls.records.lock().iter().all(|(_, line, headers)| {
        if line.starts_with("CONNECT ") {
            headers.contains(
                "proxy-authorization: basic bw9jazpwqhnz"
                    .to_ascii_lowercase()
                    .as_str(),
            )
        } else {
            !headers.contains("authorization") && !headers.contains("cookie")
        }
    }));
    for _ in 0..2 {
        post(&core, "v1/responses").await.unwrap();
    }
    assert_eq!(direct.count("POST "), 0);
    assert_eq!(proxy.count("POST "), 2);
    let ports: Vec<_> = proxy
        .calls
        .records
        .lock()
        .iter()
        .filter(|(_, s, _)| s.starts_with("POST"))
        .map(|(p, _, _)| *p)
        .collect();
    assert_eq!(ports[0], ports[1]);
    direct.delay(0);
    proxy.delay(120);
    assert_eq!(check(&core).await["routing"]["active"], "proxy");
    proxy.calls.status.store(503, Ordering::Relaxed);
    proxy.delay(0);
    assert_eq!(check(&core).await["routing"]["active"], "direct");
    post(&core, "v1/responses").await.unwrap();
    assert!(post(&core, "drop").await.is_err());
    assert_eq!(direct.count("POST "), 2);
    assert_eq!(proxy.count("POST "), 2);
    close(&core).await;
}
#[tokio::test]
async fn proxy_required_no_local_dns_or_fallback() {
    let (_dir, mut core) = isolated();
    let d = Server::listen().await;
    let p = Server::listen().await;
    core.base_url = d.url();
    env(&core, &p, true);
    let r = check(&core).await;
    assert_eq!(r["routing"]["proxyRequired"], true);
    assert_eq!(r["routing"]["active"], "proxy");
    assert_eq!(r["dns"]["kind"], "skipped");
    assert_eq!(r["direct"]["skipped"], true);
    assert_eq!(r["proxy"]["ok"], true, "{}", r["report"]);
    let e = handle(
        &core,
        "PUT",
        "/api/network/routing",
        json!({"mode":"auto","proxyId":r["routing"]["proxyId"],
        "allowDirect":true,"allowProxy":true}),
    )
    .await
    .unwrap_err();
    assert_eq!(e.status, 409);
    set_mode(&core, "proxy").await;
    post(&core, "v1/responses").await.unwrap();
    p.calls.reject.store(true, Ordering::Relaxed);
    assert_eq!(check(&core).await["proxy"]["error"], "代理要求认证");
    let replacement = Server::listen().await;
    env(&core, &replacement, true);
    let next = check(&core).await;
    assert_eq!(next["routing"]["active"], "blocked");
    assert_eq!(next["proxy"]["skipped"], true);
    assert!(post(&core, "v1/responses").await.is_err());
    assert_eq!(replacement.count("CONNECT "), 0);
    assert_eq!(p.count("POST "), 1);
    assert_eq!(d.calls.connections.load(Ordering::Relaxed), 0);
    close(&core).await;
}
#[tokio::test]
async fn manual_change_preserves_sse_and_never_replays() {
    let (_dir, mut core) = isolated();
    let d = Server::listen().await;
    let p = Server::listen().await;
    core.base_url = d.url();
    env(&core, &p, false);
    set_mode(&core, "proxy").await;
    let url = format!("{}/events", core.base_url);
    let mut response = core.http(&url).await.post(url).send().await.unwrap();
    assert_eq!(
        &response.chunk().await.unwrap().unwrap()[..],
        b"data: first\n\n"
    );
    set_mode(&core, "direct").await;
    assert_eq!(
        &response.chunk().await.unwrap().unwrap()[..],
        b"data: done\n\n"
    );
    assert!(response.chunk().await.unwrap().is_none());
    assert!(post(&core, "drop").await.is_err());
    assert_eq!(p.count("POST "), 1);
    assert_eq!(d.count("POST "), 1);
    close(&core).await;
}
#[tokio::test]
async fn preheated_connection_is_the_business_connection_and_expires_on_change() {
    let (_dir, mut core) = isolated();
    let d = Server::listen().await;
    let p = Server::listen().await;
    core.base_url = d.url();
    env(&core, &p, true);
    core.network.0.environment.fixture.lock().1.fingerprint = Some([1; 32]);
    let config = set_mode(&core, "proxy").await;
    assert_eq!(
        config["routing"]["proxyPath"]["state"], "ready",
        "{}",
        config["report"]
    );
    assert_eq!(config["routing"]["proxyPath"]["selectedResolver"], 0);
    assert_eq!(config["routing"]["proxyPath"]["reused"], true);
    post(&core, "v1/responses").await.unwrap();
    let ports: Vec<_> = p
        .calls
        .records
        .lock()
        .iter()
        .filter(|(_, s, _)| s.contains("/v1/"))
        .map(|r| r.0)
        .collect();
    assert_eq!(ports.len(), 3);
    assert!(ports.iter().all(|p| *p == ports[0]));
    core.network.0.environment.fixture.lock().1.fingerprint = Some([2; 32]);
    assert_eq!(
        state(&core).await["routing"]["proxyPath"]["state"],
        "expired"
    );
    let mut config = config["routing"]["config"].clone();
    config["preselect"] = json!(false);
    let r = handle(&core, "PUT", "/api/network/routing", config)
        .await
        .unwrap();
    assert!(r["routing"]["proxyPath"].is_null());
    close(&core).await;
}
#[tokio::test]
async fn only_future_requests_change_after_a_failed_connection() {
    let (_dir, mut core) = isolated();
    let d = Server::listen().await;
    let p = Server::listen().await;
    core.base_url = d.url();
    env(&core, &p, false);
    assert_eq!(set_mode(&core, "auto").await["routing"]["active"], "proxy");
    p.calls.reject.store(true, Ordering::Relaxed);
    assert!(post(&core, "v1/responses").await.is_err());
    assert_eq!(d.count("POST "), 0);
    let route = &state(&core).await["routing"];
    assert_eq!(route["active"], "direct");
    assert!(route["reason"].as_str().unwrap().contains("连接失败"));
    post(&core, "v1/responses").await.unwrap();
    assert_eq!(d.count("POST "), 1);
    close(&core).await;
}
#[tokio::test]
async fn physical_bridge_protocol_and_failure_closed() {
    let (_dir, mut core) = isolated();
    let d = Server::listen().await;
    core.base_url = d.url();
    let bridge = bridge::Bridge::new(
        nic::Adapter::mock(0),
        platform::Identity::default(),
        core.network.0.cancel.child_token(),
    );
    let target = Url::parse(&d.url()).unwrap();
    let pool = Pool::build(
        &core,
        &target,
        &Route::Physical(bridge),
        &Endpoint::Default,
        true,
    )
    .unwrap();
    assert!(
        pool.measure(
            &target,
            true,
            false,
            Instant::now() + Duration::from_secs(2)
        )
        .await
        .ok
    );
    assert!(
        pool.measure(
            &target,
            true,
            false,
            Instant::now() + Duration::from_secs(2)
        )
        .await
        .reused
    );
    assert_eq!(d.count("GET /v1/models"), 2);
    assert!(
        d.calls
            .records
            .lock()
            .iter()
            .all(|(_, _, h)| !h.contains("x-phuket-") && !h.contains("authorization"))
    );
    let cfg = handle(
        &core,
        "PUT",
        "/api/network/direct-bypass",
        json!({"enabled":true}),
    )
    .await
    .unwrap();
    assert_eq!(cfg["bridgeRunning"], false);
    assert!(cfg["error"].is_string());
    assert!(post(&core, "v1/responses").await.is_err());
    assert_eq!(d.count("POST "), 0);
    let result = handle(
        &core,
        "POST",
        "/api/network/direct-bypass/probe",
        json!({"url":d.local()}),
    )
    .await
    .unwrap();
    assert_eq!(result["ok"], true);
    assert_eq!(result["bypassUsed"], false);
    close(&core).await;
}

#[test]
fn no_proxy_compatibility_reserved_ports_and_environment() {
    let url = Url::parse("https://service.native.invalid").unwrap();
    for s in [
        "*.native.invalid",
        ".native.invalid:443",
        "other.invalid,service.native.invalid",
        "*",
    ] {
        assert!(policy::bypasses(&url, s));
    }
    for s in [".notnative.invalid", "native.invalid:123", "<local>"] {
        assert!(!policy::bypasses(&url, s));
    }
    for s in [
        "http://[::1]",
        "http://[::ffff:127.0.0.1]",
        "http://127.12.2.4",
        "http://x.localhost.",
    ] {
        assert!(loopback(&Url::parse(s).unwrap()));
    }
    let mut cfg = policy::Settings {
        server: Some("http=bad.invalid:22;https=127.0.0.1:21133".into()),
        ..Default::default()
    };
    let exit = cfg.discover(&url, 15722);
    assert!(!exit.required);
    assert_eq!(exit.id.unwrap().len(), 24);
    for raw in [
        "127.0.0.1:15722",
        "localhost:15720",
        "other.invalid:17222",
        "https://service.native.invalid",
    ] {
        cfg.env_https = raw.into();
        let exit = cfg.discover(&url, 17222);
        assert!(exit.required);
        assert!(exit.unsafe_route);
        assert!(exit.id.is_none());
    }
    cfg.env_https = "socks5://localhost:9301".into();
    let exit = cfg.discover(&url, 15722);
    assert!(exit.required);
    assert!(exit.proxy.is_none());
    cfg.no_proxy = "native.invalid".into();
    let exit = cfg.discover(&url, 15722);
    assert!(exit.excluded);
    assert!(!exit.required);
}
#[test]
fn dns_categories_and_redacted_measurements() {
    for (raw, kind) in [
        ("1.1.1.1 1.1.1.1 8.8.8.8 2606:4700::1", "public"),
        ("1.1.1.1 10.0.0.1", "mixed"),
        ("fd00::123 192.168.1.1", "nonpublic"),
        ("198.18.1.1 198.19.0.1", "virtual"),
        ("", "no-record"),
    ] {
        let e = dns::Evidence::classify(
            raw.split_whitespace()
                .map(|ip| ip.parse().unwrap())
                .collect(),
            false,
        );
        assert_eq!(e.kind, kind);
        let report = json!(e).to_string();
        for ip in raw.split_whitespace() {
            assert!(!report.contains(ip));
        }
        if kind == "public" {
            assert_eq!(e.address_count, 3);
        }
    }
}
#[test]
fn dns_records_match_query_cname_and_ttl() {
    let name = "service.native.invalid";
    let response = json!({"Status":0,"Question":[{"type":1,"name":name}],"Answer":[
        {"name":name,"type":5,"TTL":12,"data":"other.invalid."},
        {"name":"other.invalid.","type":1,"TTL":500,"data":"1.1.1.1"},
        {"name":"else.invalid","type":1,"TTL":100,"data":"9.9.9.9"}]});
    let expected = vec![("1.1.1.1".parse().unwrap(), 12)];
    assert_eq!(dns::json_answers(&response, name, 1), expected);
    assert!(dns::json_answers(&response, "bad.invalid", 1).is_empty());
    assert!(dns::json_answers(&response, name, 28).is_empty());
    let mut cyclic = response.clone();
    cyclic["Answer"][0]["data"] = json!(name);
    assert!(dns::json_answers(&cyclic, name, 1).is_empty());
    let mut packet = dns::question(122, name, 1);
    packet[2] = 0x81;
    packet[3] = 0x80;
    packet[7] = 1;
    packet.extend([0xc0, 0x0c, 0, 1, 0, 1, 0, 0, 0, 12, 0, 4, 1, 1, 1, 1]);
    assert_eq!(dns::packet_answers(&packet, 122, name, 1), Some(expected));
    for n in 0..packet.len() {
        assert!(dns::packet_answers(&packet[..n], 122, name, 1).is_none());
    }
    assert!(dns::packet_answers(&packet, 123, name, 1).is_none());
    packet[2] |= 2;
    assert!(dns::packet_answers(&packet, 122, name, 1).is_none());
    packet[2] = 0x81;
    packet[12] = 0xc0;
    packet[13] = 0x0c;
    assert!(dns::packet_answers(&packet, 122, name, 1).is_none());
}
#[tokio::test]
async fn adapter_state_validation_and_probe_contract() {
    let (_dir, core) = isolated();
    let route = "/api/network/direct-bypass";
    let status = handle(&core, "GET", route, json!({"refreshAdapters":"false"}))
        .await
        .unwrap();
    assert_eq!(status["config"], json!(Bypass::default()));
    assert_eq!(status["error"], Value::Null);
    for value in [
        json!({"enabled":42}),
        json!({"interfaceName":"x\ny"}),
        json!({"mode":"system"}),
        json!({"dnsServers":["unsafe.invalid"]}),
        json!({"interfaceName":"x".repeat(129)}),
        json!({"extra":true}),
    ] {
        assert_eq!(
            handle(&core, "PUT", route, value).await.unwrap_err().status,
            400
        );
    }
    assert_eq!(
        handle(&core, "GET", route, json!({"refreshAdapters":"maybe"}))
            .await
            .unwrap_err()
            .status,
        400
    );
    handle(
        &core,
        "PUT",
        route,
        json!({"enabled":true,"mode":"skip-proxy","dnsServers":["192.0.2.53","2001:db8::53"]}),
    )
    .await
    .unwrap();
    let cfg = handle(&core, "PUT", route, json!({"interfaceName":"  模拟网卡 "}))
        .await
        .unwrap();
    assert_eq!(cfg["config"]["interfaceName"], "模拟网卡");
    assert_eq!(cfg["config"]["mode"], "skip-proxy");
    assert_eq!(cfg["config"]["dnsServers"].as_array().unwrap().len(), 2);
    let probe = "/api/network/direct-bypass/probe";
    for url in [
        "ftp://bad",
        "http://@bad",
        "http://name:secret@bad",
        "http://",
        "http://bad:65536",
    ] {
        assert_eq!(
            handle(&core, "POST", probe, json!({"url":url}))
                .await
                .unwrap_err()
                .status,
            400
        );
    }
    let server = Server::listen().await;
    for (path, code) in [("busy", 503), ("redirect", 302), ("v1/models", 401)] {
        let url = format!("{}/{path}", server.url());
        let result = handle(&core, "POST", probe, json!({"url":url}))
            .await
            .unwrap();
        assert_eq!(result["bypassUsed"], true);
        assert_eq!(result["statusCode"], code);
        assert_eq!(result["targetOrigin"], server.url());
        assert_eq!(result["ok"], code < 500);
    }
    assert_eq!(server.count("GET "), 3);
    assert_eq!(server.count("GET /never"), 0);
    close(&core).await;
}
#[tokio::test]
async fn strict_diagnostic_and_routing_requests() {
    let (_dir, mut core) = isolated();
    let service = Server::listen().await;
    core.base_url = service.url();
    for v in [
        json!({"url":"https://another.invalid"}),
        json!({"proxyUrl":"test"}),
        json!({"url":"http://127.0.0.1"}),
        json!({"url":format!("{}/login?token=example",service.url())}),
        json!({"url":null}),
    ] {
        assert_eq!(
            handle(&core, "POST", "/api/network/startup-check", v)
                .await
                .unwrap_err()
                .status,
            400
        );
    }
    for v in [
        json!({"mode":"direct","allowDirect":false,"allowProxy":false,"proxyId":null}),
        json!({"mode":"auto","allowDirect":true,"allowProxy":false,"proxyId":null}),
        json!({"mode":"inherit","allowDirect":false,"allowProxy":false,"proxyId":"http://x"}),
        json!({"mode":"direct","allowDirect":true,"allowProxy":false,"proxyId":null,"url":"http://x"}),
    ] {
        assert_eq!(
            handle(&core, "PUT", "/api/network/routing", v)
                .await
                .unwrap_err()
                .status,
            400
        );
    }
    assert_eq!(service.count("GET "), 0);
    let result = handle(
        &core,
        "POST",
        "/api/network/startup-check",
        json!({"url":format!("{}/login",service.url())}),
    )
    .await
    .unwrap();
    assert_eq!(result["targetUrl"], service.url());
    assert_eq!(result["proxy"]["configured"], false);
    assert_eq!(result["recommendation"]["needsAttention"], false);
    assert_eq!(service.count("GET /login"), 0);
    assert_eq!(service.count("GET /v1/models"), 2);
    assert_eq!(
        handle(&core, "GET", "/api/network/startup-check/extra", json!({}))
            .await
            .unwrap_err()
            .status,
        404
    );
    close(&core).await;
}
#[tokio::test]
async fn startup_shared_cancellable_and_repeatable() {
    let (_dir, mut core) = isolated();
    let service = Server::listen().await;
    core.base_url = service.url();
    service.delay(20);
    tokio::join!(startup(&core), startup(&core));
    startup(&core).await;
    assert_eq!(service.count("GET "), 2);
    service.delay(4000);
    let c = core.clone();
    let run = tokio::spawn(async move { check(&c).await });
    timeout(Duration::from_secs(2), async {
        while service.count("GET ") < 3 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    assert_eq!(state(&core).await["status"], "running");
    timeout(Duration::from_secs(1), close(&core)).await.unwrap();
    let result = run.await.unwrap();
    assert_eq!(result["status"], "completed");
    assert!(result["recommendation"].is_null());
    assert_eq!(service.count("GET "), 3);
    close(&core).await;
}
#[tokio::test]
async fn separates_response_timeout_tls_connect_and_html() {
    let (_dir, core) = isolated();
    let service = Server::listen().await;
    let url = Url::parse(&service.local()).unwrap();
    service.delay(700);
    let pool = Pool::build(&core, &url, &Route::Direct, &Endpoint::Default, true).unwrap();
    let m = pool
        .measure(
            &url,
            true,
            false,
            Instant::now() + Duration::from_millis(120),
        )
        .await;
    assert_eq!(m.failed_at, Some("response"));
    assert!(m.error.unwrap().contains("超时"));
    service.delay(0);
    service.calls.status.store(299, Ordering::Relaxed);
    let m = pool
        .measure(&url, true, false, Instant::now() + Duration::from_secs(1))
        .await;
    assert!(!m.ok);
    assert!(m.error.unwrap().contains("网页"));
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    let address = listener.local_addr().unwrap();
    let https = Url::parse(&format!("https://{address}")).unwrap();
    let serve = tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap();
        let mut buf = [0; 4096];
        let _ = socket.read(&mut buf).await;
        let _ = socket.write_all(b"HTTP/1.1 400 Invalid\r\n\r\n").await;
    });
    let tls = Pool::build(&core, &https, &Route::Direct, &Endpoint::Default, true).unwrap();
    let m = tls
        .measure(&https, true, false, Instant::now() + Duration::from_secs(3))
        .await;
    assert_eq!(m.failed_at, Some("tls"));
    serve.await.unwrap();
    let invalid = Url::parse(&format!("http://{address}")).unwrap();
    let m = pool
        .measure(
            &invalid,
            true,
            false,
            Instant::now() + Duration::from_secs(3),
        )
        .await;
    assert_eq!(m.failed_at, Some("connect"));
    close(&core).await;
}

#[tokio::test]
async fn websocket_upgrade_and_new_requests_follow_selected_route() {
    let (_tmp, mut core) = isolated();
    let d = Server::listen().await;
    let p = Server::listen().await;
    core.base_url = d.url();
    env(&core, &p, false);
    for mode in ["proxy", "direct"] {
        set_mode(&core, mode).await;
        let url = format!("{}/ws", d.url());
        let response = core
            .http(&url)
            .await
            .get(url)
            .version(reqwest::Version::HTTP_11)
            .header("connection", "Upgrade")
            .header("upgrade", "websocket")
            .header("sec-websocket-version", "13")
            .header("sec-websocket-key", "dGhlIHNhbXBsZSBub25jZQ==")
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), 101);
        let mut stream = response.upgrade().await.unwrap();
        stream.write_all(b"frame").await.unwrap();
        let mut bytes = [0u8; 5];
        stream.read_exact(&mut bytes).await.unwrap();
        assert_eq!(&bytes, b"frame");
    }
    assert_eq!(p.count("GET /ws "), 1);
    assert_eq!(d.count("GET /ws "), 1);
    close(&core).await;
}
#[tokio::test]
async fn approved_numeric_connect_keeps_original_host_and_does_not_resolve_it_locally() {
    let (_tmp, core) = isolated();
    let p = Server::listen().await;
    let url = Url::parse("http://service.native.invalid:27880/").unwrap();
    let route = Route::Proxy(Url::parse(&p.proxy()).unwrap());
    // 数字目标只是 CONNECT 请求行中的模拟内容；模拟代理不会再向外发起连接。
    let endpoint = Endpoint::Ip("1.1.1.1".parse().unwrap());
    let pool = Pool::build(&core, &url, &route, &endpoint, true).unwrap();
    let result = pool
        .measure(&url, true, true, Instant::now() + Duration::from_secs(3))
        .await;
    assert!(result.ok);
    assert!(result.dns_ms.is_none());
    assert!(result.tunnel_ms.is_some());
    assert_eq!(p.count("CONNECT 1.1.1.1:27880 "), 1);
    assert!(p.calls.records.lock().iter().any(|(_, line, headers)| {
        line.starts_with("GET /v1/models ")
            && headers.contains("host: service.native.invalid:27880")
            && !headers.contains("authorization")
    }));
    close(&core).await;
}
#[tokio::test]
async fn direct_preselection_skips_tunnel_mixed_and_virtual_then_reuses_until_ttl() {
    let (_tmp, mut core) = isolated();
    let d = Server::listen().await;
    core.base_url = d.url();
    core.network.0.environment.fixture.lock().1.fingerprint = Some([5; 32]);
    let policy = Policy::read(&core, &policy::target(&core).unwrap(), true).unwrap();
    let deadline = Instant::now() + Duration::from_secs(4);
    for (addresses, reason) in [
        ("198.18.2.1", "tunnel"),
        ("10.0.0.2 8.8.8.8", "dns"),
        ("fd00::2", "dns"),
    ] {
        let info = dns::Evidence::classify(
            addresses
                .split_whitespace()
                .map(|v| v.parse().unwrap())
                .collect(),
            false,
        );
        let check = paths::preselect(&core, &policy, &Route::Direct, Some(&info), deadline).await;
        assert_eq!(check.view.unwrap().reason, Some(reason));
    }
    assert_eq!(d.count("GET "), 0);
    let mut info = dns::Evidence::classify(vec!["1.1.1.1".parse().unwrap()], false);
    info.duration_ms = Some(24);
    let selected = paths::preselect(&core, &policy, &Route::Direct, Some(&info), deadline).await;
    assert_eq!(selected.measurements.len(), 2);
    assert!(selected.measurements[1].reused);
    assert_eq!(selected.measurements[0].dns_ms, Some(24));
    core.network.0.state.lock().sync(Scope::new(&policy));
    store(&core, &policy, &Route::Direct, selected);
    let latest = state(&core).await;
    assert_eq!(latest["routing"]["directPath"]["state"], "ready");
    assert!(!latest.to_string().contains("1.1.1.1"));
    post(&core, "v1/responses").await.unwrap();
    assert_eq!(d.calls.connections.load(Ordering::Relaxed), 1);
    core.network.0.state.lock().paths[0].expires = Some(Instant::now());
    assert_eq!(
        state(&core).await["routing"]["directPath"]["state"],
        "expired"
    );
    close(&core).await;
}
#[tokio::test]
async fn changing_credentials_retires_connections_not_user_authorization() {
    let (_tmp, mut core) = isolated();
    let d = Server::listen().await;
    let p = Server::listen().await;
    core.base_url = d.url();
    env(&core, &p, false);
    let original = set_mode(&core, "proxy").await;
    post(&core, "v1/responses").await.unwrap();
    let count = p.count("CONNECT ");
    core.network.0.environment.fixture.lock().0.server =
        Some(p.proxy().replace("p%40ss", "updated"));
    let after = state(&core).await;
    assert_eq!(after["routing"]["proxyId"], original["routing"]["proxyId"]);
    assert_eq!(after["routing"]["active"], "proxy");
    post(&core, "v1/responses").await.unwrap();
    assert_eq!(p.count("CONNECT "), count + 1);
    assert!(!after.to_string().contains("updated"));
    close(&core).await;
}

struct DnsServer {
    port: u16,
    requests: Arc<Mutex<Vec<String>>>,
    stop: CancellationToken,
}
impl Drop for DnsServer {
    fn drop(&mut self) {
        self.stop.cancel();
    }
}
fn reply_dns(query: &[u8], tcp: bool) -> Vec<u8> {
    let mut response = query.to_vec();
    let alias = query.get(12..20) == Some(b"\x07storage".as_slice());
    let negative = query.get(12..20) == Some(b"\x07missing".as_slice());
    if negative {
        response[2] = 0x81;
        response[3] = 0x83;
        return response;
    }
    if !tcp && !alias {
        response[2] = 0x83;
        response[3] = 0x80;
        return response;
    }
    response[2] = 0x81;
    response[3] = 0x80;
    response[7] = 1;
    if !alias {
        let encoded = dns::question(1, "storage.native.invalid", 1);
        let name = &encoded[12..encoded.len() - 4];
        response.extend_from_slice(&[0xc0, 12, 0, 5, 0, 1, 0, 0, 0, 13]);
        response.extend_from_slice(&(name.len() as u16).to_be_bytes());
        response.extend_from_slice(name);
    } else {
        response.extend_from_slice(&[0xc0, 12, 0, 1, 0, 1, 0, 0, 0, 100, 0, 4, 127, 0, 0, 1]);
    }
    response
}
impl DnsServer {
    async fn spawn() -> Self {
        let (tcp, udp, port) = loop {
            let tcp = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
            let port = tcp.local_addr().unwrap().port();
            if let Ok(udp) = tokio::net::UdpSocket::bind((Ipv4Addr::LOCALHOST, port)).await {
                break (tcp, udp, port);
            }
        };
        let requests = Arc::new(Mutex::new(Vec::new()));
        let stop = CancellationToken::new();
        let result = Self {
            port,
            requests: requests.clone(),
            stop: stop.clone(),
        };
        tokio::spawn(async move {
            let mut input = [0u8; 2048];
            loop {
                tokio::select! {
                    _=stop.cancelled()=>break,
                    io=tcp.accept()=>{
                        let (mut stream,peer)=io.unwrap();
                        assert!(peer.ip().is_loopback());
                        let Ok(len)=stream.read_u16().await else{continue;};
                        if stream.read_exact(&mut input[..len as usize]).await.is_err(){continue;}
                        requests.lock().push("TCP".into());
                        let reply=reply_dns(&input[..len as usize],true);
                        stream.write_u16(reply.len() as u16).await.unwrap();
                        stream.write_all(&reply).await.unwrap();
                    }
                    io=udp.recv_from(&mut input)=>{
                        let (len,peer)=io.unwrap();assert!(peer.ip().is_loopback());
                        requests.lock().push("UDP".into());
                        let reply=reply_dns(&input[..len],false);
                        udp.send_to(&reply,peer).await.unwrap();
                    }
                }
            }
        });
        result
    }
}
#[tokio::test]
async fn physical_download_bound_resolver_coalesces_and_never_follows_redirects() {
    let dns = DnsServer::spawn().await;
    let service = Server::listen().await;
    nic::FIXTURE
        .scope(vec![nic::Adapter::mock(dns.port)], async {
            let view = physical_route("模拟网卡", &[]).await.unwrap();
            assert_eq!(view["index"], 99);
            assert_eq!(view["systemRoute"], false);
            assert_eq!(adapters(&[]).unwrap(), vec![view.clone()]);
            assert!(physical_route("无效网卡", &[]).await.is_err());
            let c = physical_client("99", &[]).await.unwrap();
            let url = format!("{}/asset", service.url());
            let responses = futures_util::future::join_all((0..8).map(|_| async {
                c.get(&url)
                    .timeout(Duration::from_secs(3))
                    .send()
                    .await
                    .unwrap()
                    .bytes()
                    .await
                    .unwrap()
            }))
            .await;
            assert_eq!(responses.len(), 8);
            assert_eq!(service.count("GET /asset "), 8);
            assert_eq!(service.count("CONNECT "), 0);
            assert_eq!(&*dns.requests.lock(), &["UDP", "TCP", "UDP"]);
            let response = c
                .get(format!("{}/redirect", service.url()))
                .send()
                .await
                .unwrap();
            assert_eq!(response.status(), 302);
            assert_eq!(service.count("GET /never"), 0);
            assert_eq!(dns.requests.lock().len(), 3);
        })
        .await;
}
#[tokio::test]
async fn physical_connected_tcp_udp_and_timeout_are_scoped() {
    let dns = DnsServer::spawn().await;
    let tcp = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    let udp = tokio::net::UdpSocket::bind((Ipv4Addr::LOCALHOST, 0))
        .await
        .unwrap();
    let limit = Duration::from_secs(3);
    nic::FIXTURE
        .scope(vec![nic::Adapter::mock(dns.port)], async {
            let mut stream = physical_tcp(
                "模拟网卡",
                &[],
                "service.native.invalid",
                tcp.local_addr().unwrap().port(),
                limit,
            )
            .await
            .unwrap();
            let (mut peer, _) = tcp.accept().await.unwrap();
            assert_eq!(stream.peer_addr().unwrap(), tcp.local_addr().unwrap());
            stream.write_all(b"ping").await.unwrap();
            let mut buf = [0; 4];
            peer.read_exact(&mut buf).await.unwrap();
            assert_eq!(&buf, b"ping");
            let datagram = physical_udp(
                "99",
                &[],
                "service.native.invalid",
                udp.local_addr().unwrap().port(),
                limit,
            )
            .await
            .unwrap();
            assert_eq!(datagram.peer_addr().unwrap(), udp.local_addr().unwrap());
            datagram.send(b"echo").await.unwrap();
            let (n, sender) = udp.recv_from(&mut buf).await.unwrap();
            assert_eq!(n, 4);
            assert_eq!(&buf, b"echo");
            udp.send_to(b"done", sender).await.unwrap();
            assert_eq!(datagram.recv(&mut buf).await.unwrap(), 4);
            assert_eq!(&buf, b"done");
            assert_eq!(dns.requests.lock().len(), 6);
            assert!(
                physical_tcp("99", &[], "service.native.invalid", 0, limit)
                    .await
                    .is_err()
            );
            assert!(
                physical_udp("99", &[], "service.native.invalid", 12, Duration::ZERO)
                    .await
                    .is_err()
            );
            assert!(
                physical_udp("99", &[], "missing.native.invalid", 12, limit)
                    .await
                    .is_err()
            );
            assert_eq!(dns.requests.lock().len(), 7);
            assert!(
                physical_tcp("不存在", &[], "service.native.invalid", 12, limit)
                    .await
                    .is_err()
            );
            assert_eq!(dns.requests.lock().len(), 7);
        })
        .await;
    let silent = tokio::net::UdpSocket::bind((Ipv4Addr::LOCALHOST, 0))
        .await
        .unwrap();
    nic::FIXTURE
        .scope(
            vec![nic::Adapter::mock(silent.local_addr().unwrap().port())],
            async {
                let err = physical_udp(
                    "99",
                    &[],
                    "service.native.invalid",
                    8080,
                    Duration::from_millis(45),
                )
                .await
                .unwrap_err();
                assert_eq!(err.status, 504);
            },
        )
        .await;
}
#[tokio::test]
async fn physical_session_locks_authority_and_obeys_mandatory_proxy() {
    let (_tmp, mut core) = isolated();
    let dns = DnsServer::spawn().await;
    let d = Server::listen().await;
    let other = Server::listen().await;
    let proxy = Server::listen().await;
    core.base_url = d.url();
    nic::FIXTURE
        .scope(vec![nic::Adapter::mock(dns.port)], async {
            let status = handle(
                &core,
                "PUT",
                "/api/network/direct-bypass",
                json!({"enabled":true,"interfaceName":"模拟网卡"}),
            )
            .await
            .unwrap();
            assert_eq!(status["bridgeRunning"], true);
            assert_eq!(status["selected"]["index"], 99);
            let c = core.http(&d.url()).await;
            assert!(c.get(other.url()).send().await.is_err());
            assert_eq!(other.calls.connections.load(Ordering::Relaxed), 0);
            assert!(dns.requests.lock().is_empty());
            post(&core, "v1/responses").await.unwrap();
            post(&core, "v1/responses").await.unwrap();
            assert_eq!(d.count("POST "), 2);
            assert_eq!(d.calls.connections.load(Ordering::Relaxed), 1);
            assert_eq!(dns.requests.lock().len(), 3);
            let result = check(&core).await;
            assert_eq!(result["direct"]["mode"], "physical-nic");
            assert_eq!(result["direct"]["ok"], true);
            assert_eq!(result["direct"]["api"][1]["reused"], true);
            assert!(!result.to_string().contains("模拟网卡"));
            env(&core, &proxy, true);
            let forced = check(&core).await;
            assert_eq!(forced["direct"]["skipped"], true);
            assert_eq!(forced["dns"]["kind"], "skipped");
            post(&core, "v1/responses").await.unwrap();
            assert_eq!(proxy.count("POST "), 1);
            assert_eq!(d.count("POST "), 2);
            assert_eq!(dns.requests.lock().len(), 3);
            close(&core).await;
        })
        .await;
}

#[tokio::test]
async fn inherited_unknown_proxy_never_authorizes_direct_preselection() {
    let (_tmp, mut core) = isolated();
    core.base_url = crate::BASE_URL.to_owned();
    let url = policy::target(&core).unwrap();
    let enabled = || {
        Policy::read(&core, &url, false)
            .unwrap()
            .can_preselect(Lane::Direct)
    };
    assert!(enabled());
    core.network.0.environment.fixture.lock().0.server = Some("socks=127.0.0.1:1080".to_string());
    assert!(!enabled());
    core.network.0.environment.fixture.lock().0.server = Some("127.0.0.1:15722".to_string());
    assert!(!enabled());
    core.network.0.environment.fixture.lock().0.no_proxy = policy::host(&url).to_string();
    assert!(enabled());
    close(&core).await;
}

#[tokio::test]
async fn metric_refresh_waits_before_post_and_reuses_only_the_validated_exit() {
    let (_root, mut core) = isolated();
    let upstream = Server::listen().await;
    let proxy = Server::listen().await;
    let dns = DnsServer::spawn().await;
    core.base_url = upstream.url();
    let fixture = nic::Adapter::mock(dns.port);
    let env = &core.network.0.environment.fixture;
    env.lock().1.fingerprint = Some([1; 32]);
    let set = json!({"enabled":true,"mode":"physical-nic","interfaceName":"模拟网卡"});
    nic::FIXTURE
        .scope(vec![fixture.clone()], async {
            let status = handle(&core, "PUT", "/api/network/direct-bypass", set)
                .await
                .unwrap();
            assert_eq!(status["bridgeRunning"], true);
            post(&core, "v1/responses").await.unwrap();
        })
        .await;
    let mut shifted = fixture.clone();
    shifted.metric += 10;
    env.lock().1.ranking = Some([9; 32]);
    nic::FIXTURE
        .scope(vec![shifted], async {
            post(&core, "v1/responses").await.unwrap();
            assert_eq!(upstream.count("POST "), 2);
            assert_eq!(upstream.calls.connections.load(Ordering::Relaxed), 1);
            let current = core
                .network
                .0
                .bridge
                .snapshot(&Bypass::from_db(&core).unwrap());
            assert_eq!(current["selected"]["metric"], 11);
        })
        .await;
    env.lock().1.fingerprint = Some([2; 32]);
    nic::FIXTURE
        .scope(vec![fixture.clone()], async {
            post(&core, "v1/responses").await.unwrap();
            assert_eq!(upstream.count("POST "), 3);
            assert_eq!(upstream.calls.connections.load(Ordering::Relaxed), 2);
        })
        .await;
    env.lock().1.ranking = Some([10; 32]);
    let mut changed = fixture.clone();
    changed.index += 1;
    nic::FIXTURE
        .scope(vec![changed], async {
            post(&core, "v1/responses").await.unwrap();
            assert_eq!(upstream.count("POST "), 4);
            assert_eq!(upstream.calls.connections.load(Ordering::Relaxed), 3);
        })
        .await;
    env.lock().1.fingerprint = Some([4; 32]);
    nic::FIXTURE
        .scope(vec![], async {
            assert!(post(&core, "v1/responses").await.is_err());
            assert_eq!(upstream.count("POST "), 4);
            assert_eq!(proxy.count("POST "), 0);
        })
        .await;
    close(&core).await;
}

#[path = "idle_tests.rs"]
mod idle_tests;
