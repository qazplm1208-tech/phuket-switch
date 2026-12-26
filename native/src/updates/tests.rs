//! 原生更新只连接隔离的 127.0.0.1 模拟服务，不启动安装器。
use super::*;
use base64::{Engine, engine::general_purpose::STANDARD};
use sha2::{Digest, Sha512};
use url::Url;
fn platform() -> Platform {
    Platform {
        mode: Mode::Nsis,
        current: "2.0.0".into(),
        arch: "x64",
        mac: false,
    }
}
const NEXT: &str = "2.0.1";
const PAYLOAD: &[u8] = b"mock-upgrade-0123456789";
fn manifest() -> Value {
    let digest = STANDARD.encode(Sha512::digest(PAYLOAD));
    json!({"version":NEXT,"prerelease":false,"draft":false,"path":setup_name(NEXT),"sha512":digest,
        "files":[{"url":setup_name(NEXT),"size":PAYLOAD.len(),"sha512":digest}]})
}
#[test]
fn only_native_and_stable() {
    let info = manifest();
    assert!(matches!(
        feed::manifest(&serde_json::to_vec(&info).unwrap(), Some(NEXT), &platform()),
        Ok(Discovery::Available(_))
    ));
    for v in [
        "1.99.99",
        "2.0.0",
        "2.0.1-alpha",
        "v2.0.1",
        "2.0.1+other",
        "2.0.1.0",
    ] {
        assert!(!feed::eligible(v, "2.0.0"));
    }
    assert!(feed::eligible("2.2.10", "2.2.2"));
    for url in [
        "https://other.invalid/a",
        "https://github.com/other/phuket-switch/releases/download/v2/abc",
        "https://github.com:444/qazplm1208-tech/phuket-switch/releases/latest",
        "https://mock@api.github.com/repos/qazplm1208-tech/phuket-switch/releases/latest",
        "http://github.com/qazplm1208-tech/phuket-switch/releases/latest",
    ] {
        assert!(!feed::trusted(&Url::parse(url).unwrap()));
    }
}

use std::{fs, path::PathBuf};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    net::TcpListener,
    time::timeout,
};
use tokio_util::sync::CancellationToken;
const STATE: &str = "/api/desktop/updates/state";
const CHECK: &str = "/api/desktop/updates/check";
const DOWNLOAD: &str = "/api/desktop/updates/download";
const INSTALL: &str = "/api/desktop/updates/install";
#[derive(Clone)]
struct Request {
    path: String,
    range: String,
    header: String,
}
struct Reply {
    code: u16,
    headers: String,
    content: Vec<u8>,
    declared: usize,
    wait: Duration,
}
impl Reply {
    fn new(code: u16, bytes: impl AsRef<[u8]>) -> Self {
        let content = bytes.as_ref().to_vec();
        Self {
            code,
            headers: String::new(),
            declared: content.len(),
            content,
            wait: Duration::ZERO,
        }
    }
    fn json(data: Value) -> Self {
        Self::new(200, data.to_string())
    }
    fn partial(from: usize, end: usize) -> Self {
        let mut res = Self::new(206, &PAYLOAD[from..end]);
        res.headers = format!(
            "Content-Range: bytes {from}-{}/{}\r\n",
            end - 1,
            PAYLOAD.len()
        );
        res
    }
    fn bad() -> Self {
        Self::new(404, "未找到")
    }
    fn header(mut self, s: &str) -> Self {
        self.headers.push_str(s);
        self.headers.push_str("\r\n");
        self
    }
}
fn metadata() -> Value {
    json!({"tag_name":format!("v{NEXT}"),"draft":false,"prerelease":false,
        "name":"模拟正式版","body":"<p>清单内容</p>","assets":[{"name":setup_name(NEXT),"id":17},{"name":"native-latest.yml","id":18}]})
}
fn plain(r: &Request) -> Reply {
    if r.path.ends_with("/latest") || r.path.ends_with("/tags/v2.0.1") {
        Reply::json(metadata())
    } else if r.path.ends_with("/native-latest.yml") || r.path.ends_with("/assets/18") {
        Reply::json(manifest())
    } else if r.path.ends_with(".exe") || r.path.ends_with("/assets/17") {
        Reply::new(200, PAYLOAD)
    } else {
        Reply::bad()
    }
}
struct Server {
    url: Url,
    calls: Arc<Mutex<Vec<Request>>>,
    cancel: CancellationToken,
}
impl Drop for Server {
    fn drop(&mut self) {
        self.cancel.cancel();
    }
}
impl Server {
    async fn listen(f: impl Fn(&Request) -> Reply + Send + Sync + 'static) -> Self {
        let server = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let url = Url::parse(&format!("http://{}", server.local_addr().unwrap())).unwrap();
        let cancel = CancellationToken::new();
        let calls = Arc::new(Mutex::new(Vec::new()));
        let instance = Self {
            url,
            calls: calls.clone(),
            cancel: cancel.clone(),
        };
        let f = Arc::new(f);
        tokio::spawn(async move {
            loop {
                let socket = tokio::select! {
                    s=server.accept()=>s.unwrap().0,
                    _=cancel.cancelled()=>break,
                };
                let cancel = cancel.clone();
                let calls = calls.clone();
                let f = f.clone();
                tokio::spawn(async move {
                    let mut req = BufReader::new(socket);
                    let mut head = String::new();
                    let mut range = String::new();
                    loop {
                        let mut line = String::new();
                        if !matches!(req.read_line(&mut line).await,Ok(n) if n>0) {
                            return;
                        }
                        if line == "\r\n" {
                            break;
                        }
                        if let Some(r) = line.to_ascii_lowercase().strip_prefix("range: ") {
                            range = r.trim().to_owned();
                        }
                        head.push_str(&line);
                    }
                    let item = Request {
                        path: head.split_whitespace().nth(1).unwrap().into(),
                        range,
                        header: head.to_ascii_lowercase(),
                    };
                    calls.lock().push(item.clone());
                    let out = f(&item);
                    let message = format!(
                        "HTTP/1.1 {} Test\r\n{}Content-Length: {}\r\nConnection: close\r\n\r\n",
                        out.code, out.headers, out.declared
                    );
                    let _ = req.get_mut().write_all(message.as_bytes()).await;
                    let _ = req.get_mut().write_all(&out.content).await;
                    if !out.wait.is_zero() {
                        tokio::select! {_=tokio::time::sleep(out.wait)=>{},_=cancel.cancelled()=>{}}
                    }
                });
            }
        });
        instance
    }
    fn core(&self, path: &std::path::Path, platform: Platform) -> Core {
        let mut core = Core::isolated(path).unwrap();
        let mut settings = core.db.get("settings").unwrap();
        settings["autoSilentUpdate"] = json!(false);
        core.db.set("settings", &settings).unwrap();
        let mut feed = Feed::default();
        feed.fixture = Some(self.url.clone());
        feed.idle = Some(Duration::from_secs(2));
        core.updates = Updates(Arc::new(Inner {
            platform,
            feed,
            ..Default::default()
        }));
        core
    }
    fn transfers(&self) -> Vec<String> {
        self.calls
            .lock()
            .iter()
            .filter(|c| c.path.ends_with(".exe") || c.path.ends_with("/assets/17"))
            .map(|c| c.range.clone())
            .collect()
    }
}
fn temp() -> tempfile::TempDir {
    tempfile::tempdir_in(std::env::current_exe().unwrap().parent().unwrap()).unwrap()
}
fn package(c: &Core) -> PathBuf {
    c.data
        .join("native-updates/verified")
        .join(setup_name(NEXT))
}
fn part(c: &Core) -> PathBuf {
    c.data
        .join("native-updates/partial")
        .join(format!("{}.part", hex::encode(Sha512::digest(PAYLOAD))))
}
fn seed(c: &Core, bytes: &[u8]) {
    let file = part(c);
    fs::create_dir_all(file.parent().unwrap()).unwrap();
    fs::write(file, bytes).unwrap();
}
async fn call(c: &Core, path: &str) -> Value {
    handle(
        c,
        if path == STATE { "GET" } else { "POST" },
        path,
        json!({}),
    )
    .await
    .unwrap()
}
#[test]
fn rejects_bad_manifests_and_normalizes_notes() {
    for (key, val) in [
        ("/files/0/url", json!("https://example.invalid/file.exe")),
        ("/files/0/size", json!(0)),
        ("/files/0/size", json!(1u64 << 40)),
        ("/files/0/sha512", json!("test")),
        ("/sha512", json!("bad")),
        ("/path", json!("../package.exe")),
        ("/version", json!("2.0.2")),
    ] {
        let mut data = manifest();
        *data.pointer_mut(key).unwrap() = val;
        assert!(
            feed::manifest(&serde_json::to_vec(&data).unwrap(), Some(NEXT), &platform()).is_err(),
            "{key}"
        );
    }
    assert_eq!(
        feed::notes(&json!([{"version":"2.0.1","note":"<li>更快</li><li>稳定 &amp; 简洁</li>"}])),
        "2.0.1\n• 更快\n• 稳定 & 简洁"
    );
    assert_eq!(
        feed::notes(&json!("测".repeat(22000))).chars().count(),
        16000
    );
    assert!(!feed::notes(&json!("token=fixture-sensitive")).contains("fixture-sensitive"));
    assert!(feed::eligible("2.0.0", "2.0.0-preview.1"));
}
#[tokio::test]
async fn preview_missing_or_old_is_not_an_error() {
    for release in [
        Some(
            json!({"tag_name":"v1.99.9","assets":[{"name":"Phuket.Switch.Setup.1.99.9.exe","id":20}]}),
        ),
        Some(json!({"tag_name":"v2.0.1","draft":true,"assets":[]})),
        Some(json!({"tag_name":"v2.2.0-beta.1","prerelease":true,"assets":[]})),
        Some(json!({"tag_name":"v2.0.1","assets":[{"name":"Phuket.Switch.Setup.2.0.1.exe"}]})),
        Some(json!({"tag_name":"v2.0.1","assets":[{"name":setup_name(NEXT)}]})),
        None,
    ] {
        let server =
            Server::listen(move |_| release.clone().map(Reply::json).unwrap_or_else(Reply::bad))
                .await;
        let dir = temp();
        let c = server.core(dir.path(), platform());
        let state = call(&c, CHECK).await;
        assert_eq!(state["status"], "not-available");
        assert_eq!(state["releaseName"], "最新原生版未发布");
        assert!(state.get("error").is_none());
        assert!(state.get("downloadUrl").is_none());
        assert_eq!(
            handle(&c, "POST", DOWNLOAD, json!({}))
                .await
                .unwrap_err()
                .status,
            409
        );
        assert!(server.transfers().is_empty());
    }
}
#[tokio::test]
async fn github_release_verified_cached_and_explicit_confirmation() {
    let server = Server::listen(plain).await;
    let dir = temp();
    let c = server.core(dir.path(), platform());
    assert_eq!(call(&c, STATE).await["status"], "idle");
    assert_eq!(call(&c, CHECK).await["status"], "available");
    assert_eq!(call(&c, DOWNLOAD).await["status"], "downloaded");
    assert_eq!(fs::read(package(&c)).unwrap(), PAYLOAD);
    assert!(!part(&c).exists());
    assert!(c.updates.0.state.lock().approved.is_none());
    assert_eq!(
        handle(&c, "POST", INSTALL, json!({}))
            .await
            .unwrap_err()
            .status,
        409
    );
    assert_eq!(
        handle(
            &c,
            "POST",
            INSTALL,
            json!({"version":"2.1.0","confirm":true})
        )
        .await
        .unwrap_err()
        .status,
        409
    );
    assert_eq!(
        handle(
            &c,
            "POST",
            INSTALL,
            json!({"version":NEXT,"confirm":true,"path":"ignored.exe"})
        )
        .await
        .unwrap_err()
        .status,
        400
    );
    let approved = handle(&c, "POST", INSTALL, json!({"version":NEXT,"confirm":true}))
        .await
        .unwrap();
    assert_eq!(approved["status"], "downloaded");
    assert_eq!(
        c.updates.0.state.lock().approved.as_ref().unwrap().version,
        NEXT
    );
    assert!(!c.shutdown.is_cancelled());
    drop(c);
    let fresh = server.core(dir.path(), platform());
    assert!(fresh.updates.0.state.lock().approved.is_none());
    call(&fresh, CHECK).await;
    call(&fresh, DOWNLOAD).await;
    assert_eq!(server.transfers().len(), 1);
    for r in server.calls.lock().iter() {
        assert!(r.header.contains("cache-control: no-store"));
        for field in ["cookie:", "authorization:", "api-key:", "referer:"] {
            assert!(!r.header.contains(field));
        }
    }
    fs::write(package(&fresh), vec![0; PAYLOAD.len()]).unwrap();
    assert!(
        handle(
            &fresh,
            "POST",
            INSTALL,
            json!({"version":NEXT,"confirm":true})
        )
        .await
        .is_err()
    );
    assert!(fresh.updates.0.state.lock().approved.is_none());
    assert_eq!(call(&fresh, STATE).await["status"], "available");
}
#[tokio::test]
async fn manual_platform_and_architecture_never_fall_back_to_other_executables() {
    for (mode, arch, asset) in [
        (Mode::Dmg, "arm64", "Phuket.Switch.Native.2.0.1-arm64.dmg"),
        (Mode::Dmg, "x64", "Phuket.Switch.Native.2.0.1-x64.dmg"),
        (Mode::Portable, "x64", "Phuket.Switch.Native.2.0.1.exe"),
        (Mode::Dev, "x64", "Phuket.Switch.Native.2.0.1.exe"),
    ] {
        let server=Server::listen(|_|Reply::json(json!({"tag_name":"v2.0.1","assets":[
            {"name":"Phuket.Switch.Native.2.0.1-arm64.dmg"},{"name":"Phuket.Switch.Native.2.0.1-x64.dmg"},
            {"name":"Phuket.Switch.Native.2.0.1.exe"},{"name":"Phuket.Switch.Setup.2.0.1.exe"}]}))).await;
        let dir = temp();
        let c = server.core(
            dir.path(),
            Platform {
                mode,
                arch,
                ..platform()
            },
        );
        let result = call(&c, CHECK).await;
        assert_eq!(result["status"], "available");
        assert!(result["downloadUrl"].as_str().unwrap().ends_with(asset));
        assert!(
            handle(&c, "POST", INSTALL, json!({"confirm":true,"version":NEXT}))
                .await
                .is_err()
        );
        assert!(handle(&c, "POST", DOWNLOAD, json!({})).await.is_err());
        assert!(server.transfers().is_empty());
    }
}
#[tokio::test]
async fn pinned_alternate_entry_and_redirect_whitelist() {
    let server=Server::listen(|r|{
        if r.path.ends_with("/native-latest.yml"){return Reply::new(503,"");}
        if r.path.ends_with("/assets/17"){return Reply::new(302,[]).header("Location: https://release-assets.githubusercontent.com/mock.bin?signature=temporary");}
        if r.path.starts_with("/mock.bin?"){return Reply::new(200,PAYLOAD);}
        plain(r)
    }).await;
    let dir = temp();
    let c = server.core(dir.path(), platform());
    call(&c, CHECK).await;
    let r = call(&c, DOWNLOAD).await;
    assert_eq!(r["status"], "downloaded", "{r}");
    assert!(!r.to_string().contains("temporary"));
    assert!(
        server
            .calls
            .lock()
            .iter()
            .any(|r| r.path.starts_with("/mock.bin?"))
    );
    let bad = Server::listen(|_| {
        Reply::new(302, []).header("Location: https://example.invalid/not-allowed?secret=hidden")
    })
    .await;
    let root = temp();
    let c = bad.core(root.path(), platform());
    let r = call(&c, CHECK).await;
    assert_eq!(r["status"], "error");
    assert!(!r.to_string().contains("hidden"));
    assert_eq!(bad.calls.lock().len(), 2);
}
#[tokio::test]
async fn resume_after_shutdown_preserves_the_prefix() {
    let server = Server::listen(|r| {
        if r.path.ends_with(".exe") && r.range.is_empty() {
            let mut reply = Reply::new(200, &PAYLOAD[..7]);
            reply.declared = PAYLOAD.len();
            reply.wait = Duration::from_millis(75);
            reply
        } else if !r.range.is_empty() {
            Reply::partial(7, PAYLOAD.len())
        } else {
            plain(r)
        }
    })
    .await;
    let dir = temp();
    let c = server.core(dir.path(), platform());
    call(&c, CHECK).await;
    let result = call(&c, DOWNLOAD).await;
    assert_eq!(result["status"], "available");
    assert_eq!(result["partialBytes"], 7, "{result}");
    assert!(!package(&c).exists());
    assert_eq!(fs::read(part(&c)).unwrap(), &PAYLOAD[..7]);
    drop(c);
    let c = server.core(dir.path(), platform());
    call(&c, CHECK).await;
    assert_eq!(call(&c, DOWNLOAD).await["status"], "downloaded");
    assert_eq!(
        server.transfers(),
        ["".to_string(), format!("bytes=7-{}", PAYLOAD.len() - 1)]
    );
    assert_eq!(fs::read(package(&c)).unwrap(), PAYLOAD);
}
#[tokio::test]
async fn range_ignored_wrong_416_corrupt_complete_or_too_large() {
    for kind in [
        "ignored",
        "416",
        "wrong",
        "corrupt",
        "complete",
        "oversized",
    ] {
        let server = Server::listen(move |r| {
            if r.range.is_empty() {
                return plain(r);
            }
            match kind {
                "ignored" => Reply::new(200, PAYLOAD),
                "wrong" => Reply::partial(5, PAYLOAD.len()),
                "416" => Reply::new(416, []),
                _ => Reply::partial(4, PAYLOAD.len()),
            }
        })
        .await;
        let dir = temp();
        let c = server.core(dir.path(), platform());
        seed(
            &c,
            match kind {
                "corrupt" => b"xxxx",
                "complete" => PAYLOAD,
                "oversized" => &[0; 128],
                _ => &PAYLOAD[..4],
            },
        );
        call(&c, CHECK).await;
        let r = call(&c, DOWNLOAD).await;
        assert_eq!(r["status"], "downloaded", "{kind}: {r}");
        assert_eq!(fs::read(package(&c)).unwrap(), PAYLOAD);
        let range = format!("bytes=4-{}", PAYLOAD.len() - 1);
        let expected = match kind {
            "ignored" => vec![range],
            "oversized" => vec![String::new()],
            "complete" => vec![],
            _ => vec![range, String::new()],
        };
        assert_eq!(server.transfers(), expected, "{kind}");
    }
}
#[tokio::test]
async fn invalid_payload_html_or_hash_never_ready() {
    for kind in ["html", "oversized", "bad-checksum"] {
        let server = Server::listen(move |r| {
            if r.path.ends_with(".exe") || r.path.ends_with("/assets/17") {
                match kind {
                    "html" => {
                        Reply::new(200, "<html>模拟登录</html>").header("Content-Type: text/html")
                    }
                    "oversized" => Reply::new(200, [0; 100]),
                    _ => Reply::new(200, vec![0; PAYLOAD.len()]),
                }
            } else {
                plain(r)
            }
        })
        .await;
        let dir = temp();
        let c = server.core(dir.path(), platform());
        call(&c, CHECK).await;
        let r = call(&c, DOWNLOAD).await;
        assert_eq!(r["status"], "available");
        assert!(r["error"].is_string());
        assert!(!package(&c).exists());
        assert!(!part(&c).exists());
    }
}
fn blockmap(changed: &str) -> Vec<u8> {
    use std::io::Write;
    let mut encoder = flate2::write::GzEncoder::new(Vec::new(), Default::default());
    encoder
        .write_all(
            &serde_json::to_vec(&json!({"version":"2","files":[{"offset":0,
        "sizes":[5,8,PAYLOAD.len()-13],"checksums":["first",changed,"tail"]}]}))
            .unwrap(),
        )
        .unwrap();
    encoder.finish().unwrap()
}
fn old(c: &Core, broken: bool) {
    let base = package(c).parent().unwrap().to_owned();
    fs::create_dir_all(&base).unwrap();
    let name = setup_name("2.0.0");
    let mut data = PAYLOAD.to_vec();
    data[5..13].fill(0);
    fs::write(base.join(&name), data).unwrap();
    fs::write(
        base.join(format!("{name}.blockmap")),
        blockmap(if broken { "new" } else { "old" }),
    )
    .unwrap();
}
#[tokio::test]
async fn delta_interrupted_mid_block_then_resumes_and_reuses_old_tail() {
    let server = Server::listen(|r| {
        if r.path.ends_with(".blockmap") {
            return Reply::new(200, blockmap("new"));
        }
        if r.range == "bytes=5-12" {
            let mut response = Reply::partial(5, 13);
            response.content.truncate(4);
            response.wait = Duration::from_millis(50);
            return response;
        }
        if r.range == "bytes=9-12" {
            return Reply::partial(9, 13);
        }
        plain(r)
    })
    .await;
    let dir = temp();
    let c = server.core(dir.path(), platform());
    old(&c, false);
    call(&c, CHECK).await;
    let first = call(&c, DOWNLOAD).await;
    assert_eq!(first["partialBytes"], 9, "{first}");
    assert_eq!(fs::read(part(&c)).unwrap(), &PAYLOAD[..9]);
    drop(c);
    let c = server.core(dir.path(), platform());
    call(&c, CHECK).await;
    let second = call(&c, DOWNLOAD).await;
    assert_eq!(second["status"], "downloaded", "{second}");
    assert_eq!(server.transfers(), ["bytes=5-12", "bytes=9-12"]);
    assert_eq!(fs::read(package(&c)).unwrap(), PAYLOAD);
    assert_eq!(
        fs::read(package(&c).with_extension("exe.blockmap")).unwrap(),
        blockmap("new")
    );
}
#[tokio::test]
async fn wrong_delta_only_rebuilds_once() {
    let server = Server::listen(|r| {
        if r.path.ends_with(".blockmap") {
            Reply::new(200, blockmap("new"))
        } else {
            plain(r)
        }
    })
    .await;
    let dir = temp();
    let c = server.core(dir.path(), platform());
    old(&c, true);
    call(&c, CHECK).await;
    assert_eq!(call(&c, DOWNLOAD).await["status"], "downloaded");
    assert_eq!(server.transfers(), [""]);
}
#[tokio::test]
async fn limits_backoff_opt_out_and_cancellation() {
    let server = Server::listen(|_| Reply::new(429, []).header("Retry-After: 91")).await;
    let dir = temp();
    let c = server.core(dir.path(), platform());
    let mut state = State {
        value: json!({"status":"idle"}),
        ..State::default()
    };
    state.retry(Operation::Check, Issue::network(), true);
    assert!(state.retry.unwrap().due.duration_since(Instant::now()) > Duration::from_secs(28));
    state.retry(Operation::Check, Issue::network(), true);
    assert!(state.retry.unwrap().due.duration_since(Instant::now()) > Duration::from_secs(118));
    state.retry(Operation::Download, Issue::new(Kind::Integrity), true);
    assert!(state.retry.unwrap().refresh);
    assert!(state.retry.unwrap().due.duration_since(Instant::now()) > Duration::from_secs(898));
    state.retry(Operation::Download, Issue::storage(), true);
    assert!(state.retry.is_none());
    let mut settings = c.db.get("settings").unwrap();
    settings["autoCheckUpdates"] = json!(false);
    c.db.set("settings", &settings).unwrap();
    check(&c, true).await.unwrap();
    assert!(server.calls.lock().is_empty());
    settings["autoCheckUpdates"] = json!(true);
    c.db.set("settings", &settings).unwrap();
    let scheduled = c.clone();
    let timer = tokio::spawn(async move { startup(&scheduled).await });
    tokio::task::yield_now().await;
    let r = call(&c, CHECK).await;
    assert_eq!(r["retryOperation"], "check");
    assert!(
        c.updates
            .0
            .state
            .lock()
            .retry
            .unwrap()
            .due
            .duration_since(Instant::now())
            > Duration::from_secs(88)
    );
    call(&c, CHECK).await;
    assert_eq!(server.calls.lock().len(), 2);
    c.shutdown.cancel();
    timeout(Duration::from_secs(1), timer)
        .await
        .unwrap()
        .unwrap();
    assert!(call(&c, STATE).await.get("retryAt").is_none());
}
#[tokio::test]
async fn silent_transfer_stops_on_live_preference_change() {
    let server = Server::listen(|r| {
        if r.path.ends_with(".exe") {
            let mut res = Reply::new(200, &PAYLOAD[..3]);
            res.declared = PAYLOAD.len();
            res.wait = Duration::from_secs(8);
            return res;
        }
        plain(r)
    })
    .await;
    let dir = temp();
    let c = server.core(dir.path(), platform());
    let mut prefs = c.db.get("settings").unwrap();
    prefs["autoSilentUpdate"] = json!(true);
    c.db.set("settings", &prefs).unwrap();
    call(&c, CHECK).await;
    timeout(Duration::from_secs(3), async {
        while !part(&c).metadata().is_ok_and(|m| m.len() == 3) {
            tokio::time::sleep(Duration::from_millis(15)).await;
        }
    })
    .await
    .unwrap();
    let state = call(&c, STATE).await;
    assert_eq!(state["status"], "downloading");
    assert_eq!(state["silentDownloading"], true);
    prefs["autoSilentUpdate"] = json!(false);
    c.db.set("settings", &prefs).unwrap();
    timeout(Duration::from_secs(3), async {
        while call(&c, STATE).await["status"] == "downloading" {
            tokio::time::sleep(Duration::from_millis(15)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(call(&c, STATE).await["partialBytes"], 3);
    assert_eq!(server.transfers().len(), 1);
    assert!(c.updates.0.state.lock().approved.is_none());
}
#[tokio::test]
async fn backup_contains_committed_isolated_db_and_cache_cannot_follow_links() {
    let dir = temp();
    let core = Core::isolated(dir.path()).unwrap();
    core.db
        .set("test-updates", &json!({"isolated":true}))
        .unwrap();
    let backup = storage::backup(&core.data, NEXT).unwrap();
    assert!(backup.starts_with(core.data.join("native-update-backups")));
    let conn =
        rusqlite::Connection::open_with_flags(backup, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
            .unwrap();
    let old: String = conn
        .query_row(
            "SELECT value FROM kv_state WHERE key='test-updates'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(old, r#"{"isolated":true}"#);
    let file = dir.path().join("unchanged.txt");
    fs::write(&file, b"keep").unwrap();
    let other = dir.path().join("alias");
    fs::hard_link(&file, &other).unwrap();
    assert!(storage::open(&other, true, false).is_err());
    assert!(storage::remove(&other).is_err());
    assert_eq!(fs::read(file).unwrap(), b"keep");
    let marker = dir.path().join("native-install.json");
    let exe = dir.path().join("phuket-switch.exe");
    assert_eq!(install::marker(&exe), None);
    fs::write(&marker, r#"{"mode":"nsis","scope":"machine","schema":1}"#).unwrap();
    assert_eq!(install::marker(&exe), Some(install::Scope::Machine));
    assert_eq!(
        install::marker(&dir.path().join("Phuket.Switch.Native.2.0.0.exe")),
        None
    );
}

#[test]
fn reconnect_respects_server_backoff() {
    let now = Instant::now();
    let mut retry = Retry {
        op: Operation::Download,
        due: now + Duration::from_secs(90),
        not_before: now + Duration::from_secs(25),
        offline: false,
        refresh: false,
    };
    assert!(!retry.ready(now, Some(true)));
    assert!(!retry.ready(now, Some(false)));
    assert!(!retry.ready(now + Duration::from_secs(15), Some(true)));
    assert!(retry.ready(now + Duration::from_secs(26), Some(true)));
    assert!(retry.ready(now + Duration::from_secs(90), None));
}
#[tokio::test]
async fn startup_waits_eight_seconds_and_only_one_timer() {
    let server = Server::listen(plain).await;
    let dir = temp();
    let c = server.core(dir.path(), platform());
    let other = c.clone();
    let task = tokio::spawn(async move {
        startup(&other).await;
    });
    tokio::task::yield_now().await;
    timeout(Duration::from_secs(1), startup(&c)).await.unwrap();
    tokio::time::sleep(Duration::from_secs(6)).await;
    assert!(server.calls.lock().is_empty());
    timeout(Duration::from_secs(10), async {
        while call(&c, STATE).await["status"] != "available" {
            tokio::time::sleep(Duration::from_millis(40)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(
        server
            .calls
            .lock()
            .iter()
            .filter(|r| r.path.ends_with("/latest"))
            .count(),
        1
    );
    assert!(server.transfers().is_empty());
    c.shutdown.cancel();
    timeout(Duration::from_secs(1), task)
        .await
        .unwrap()
        .unwrap();
}
#[tokio::test]
async fn yaml_alternate_and_api_interruption_switches_without_replaying() {
    let server = Server::listen(|r| {
        if r.path.ends_with("/latest") {
            return Reply::new(502, []);
        }
        if r.path.ends_with("/native-latest.yml") {
            return Reply::new(200, serde_yaml::to_string(&manifest()).unwrap());
        }
        if r.path.ends_with(".exe") {
            let mut reply = Reply::new(200, &PAYLOAD[..5]);
            reply.declared = PAYLOAD.len();
            reply.wait = Duration::from_millis(45);
            return reply;
        }
        if r.path.ends_with("/assets/17") {
            return Reply::partial(5, PAYLOAD.len());
        }
        plain(r)
    })
    .await;
    let dir = temp();
    let c = server.core(dir.path(), platform());
    assert_eq!(call(&c, CHECK).await["status"], "available");
    let result = call(&c, DOWNLOAD).await;
    assert_eq!(result["partialBytes"], 5);
    assert_eq!(server.transfers().len(), 1);
    let result = call(&c, DOWNLOAD).await;
    assert_eq!(result["status"], "downloaded", "{result}");
    assert_eq!(
        server.transfers(),
        ["".to_owned(), format!("bytes=5-{}", PAYLOAD.len() - 1)]
    );
    assert!(
        server
            .calls
            .lock()
            .iter()
            .any(|r| r.path.ends_with("/tags/v2.0.1"))
    );
}
#[tokio::test]
async fn checks_in_flight_keep_state_and_never_accept_user_supplied_sources() {
    let server = Server::listen(|r| {
        if r.path.ends_with(".exe") {
            let mut res = Reply::new(200, &PAYLOAD[..3]);
            res.declared = PAYLOAD.len();
            res.wait = Duration::from_secs(8);
            return res;
        }
        plain(r)
    })
    .await;
    let dir = temp();
    let c = server.core(dir.path(), platform());
    for path in [STATE, CHECK, DOWNLOAD, INSTALL] {
        assert_eq!(
            handle(
                &c,
                "POST",
                path,
                json!({"url":"https://other.invalid/file"})
            )
            .await
            .unwrap_err()
            .status,
            400
        );
    }
    assert!(server.calls.lock().is_empty());
    call(&c, CHECK).await;
    let d = c.clone();
    let task = tokio::spawn(async move { call(&d, DOWNLOAD).await });
    timeout(Duration::from_secs(3), async {
        while !part(&c).metadata().is_ok_and(|m| m.len() == 3) {
            tokio::time::sleep(Duration::from_millis(15)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(call(&c, CHECK).await["status"], "downloading");
    assert_eq!(call(&c, DOWNLOAD).await["status"], "downloading");
    c.shutdown.cancel();
    timeout(Duration::from_secs(2), task)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(server.transfers().len(), 1);
    assert!(!package(&c).exists());
    assert_eq!(fs::read(part(&c)).unwrap(), &PAYLOAD[..3]);
}

#[test]
fn old_download_default_cannot_authorize_silent_install() {
    for value in [
        json!({}),
        json!({"autoSilentUpdate":true}),
        json!({"autoCheckUpdates":true,"autoSilentUpdate":true}),
        json!({"autoInstallSignedUpdates":true}),
        json!({"autoInstallSignedUpdates":true,"autoSilentUpdate":false}),
        json!({"autoInstallSignedUpdates":"true","autoSilentUpdate":true}),
        json!({"autoInstallSignedUpdates":false,"autoSilentUpdate":true}),
    ] {
        assert!(!consent(&value));
    }
    assert!(consent(
        &json!({"autoCheckUpdates":false,"autoSilentUpdate":true,"autoInstallSignedUpdates":true})
    ));
}
#[tokio::test]
async fn signed_release_follows_live_consent_once_on_natural_exit() {
    let server = Server::listen(plain).await;
    let dir = temp();
    let c = server.core(dir.path(), platform());
    call(&c, CHECK).await;
    let manual = call(&c, DOWNLOAD).await;
    assert_eq!(manual["autoInstallOnQuit"], false);
    assert!(
        c.updates
            .0
            .state
            .lock()
            .offer
            .as_ref()
            .unwrap()
            .confirmed_release
    );
    let mut settings = c.db.get("settings").unwrap();
    settings["autoSilentUpdate"] = json!(true);
    settings["autoInstallSignedUpdates"] = json!(true);
    c.db.set("settings", &settings).unwrap();
    // 模拟包没有 Authenticode 签名；仅下载和授权并不够。
    assert_eq!(call(&c, STATE).await["autoInstallOnQuit"], false);
    c.updates.0.state.lock().trust = Trust::SignedUser;
    assert_eq!(call(&c, STATE).await["autoInstallOnQuit"], true);
    assert!(quit_plan(&c).is_none());
    assert!(!c.shutdown.is_cancelled());
    settings["autoInstallSignedUpdates"] = json!(false);
    c.db.set("settings", &settings).unwrap();
    assert_eq!(call(&c, STATE).await["autoInstallOnQuit"], false);
    c.shutdown.cancel();
    assert!(quit_plan(&c).is_none());
    settings["autoInstallSignedUpdates"] = json!(true);
    c.db.set("settings", &settings).unwrap();
    let count = server.calls.lock().len();
    let (offer, permission) = quit_plan(&c).unwrap();
    assert_eq!(offer.version, NEXT);
    assert_eq!(permission, Permission::Auto);
    assert!(quit_plan(&c).is_none());
    assert_eq!(count, server.calls.lock().len());
}
#[tokio::test]
async fn previews_unverified_feeds_other_modes_and_busy_states_demand_confirmation() {
    let server = Server::listen(plain).await;
    let dir = temp();
    let c = server.core(dir.path(), platform());
    call(&c, CHECK).await;
    call(&c, DOWNLOAD).await;
    let mut state = c.updates.0.state.lock();
    state.trust = Trust::SignedUser;
    assert_eq!(state.permission(&platform(), true), Some(Permission::Auto));
    for current in [
        "2.0.0-preview.1",
        "1.5.13",
        "2.0.0+private",
        "2.0.1",
        "3.0.0",
    ] {
        assert!(
            state
                .permission(
                    &Platform {
                        current: current.into(),
                        ..platform()
                    },
                    true
                )
                .is_none()
        );
    }
    for mode in [Mode::Dev, Mode::Portable, Mode::Dmg] {
        assert!(
            state
                .permission(&Platform { mode, ..platform() }, true)
                .is_none()
        );
    }
    for status in ["idle", "available", "checking", "downloading", "error"] {
        state.value["status"] = json!(status);
        assert!(state.permission(&platform(), true).is_none());
    }
    state.value["status"] = json!("downloaded");
    state.offer.as_mut().unwrap().confirmed_release = false;
    assert!(state.permission(&platform(), true).is_none());
    state.approved = state.offer.clone();
    assert_eq!(
        state.permission(&platform(), false),
        Some(Permission::Explicit)
    );
    state.offer.as_mut().unwrap().file.as_mut().unwrap().digest[0] ^= 1;
    assert!(state.permission(&platform(), true).is_none());
}
#[tokio::test]
async fn standalone_manifest_fallback_cannot_attest_release() {
    let server = Server::listen(|r| {
        if r.path.ends_with("/latest") {
            Reply::new(502, [])
        } else {
            plain(r)
        }
    })
    .await;
    let dir = temp();
    let c = server.core(dir.path(), platform());
    call(&c, CHECK).await;
    call(&c, DOWNLOAD).await;
    let mut state = c.updates.0.state.lock();
    assert_eq!(state.status(), "downloaded");
    state.trust = Trust::SignedUser;
    assert!(!state.offer.as_ref().unwrap().confirmed_release);
    assert_eq!(state.permission(&platform(), true), None);
}

#[test]
fn merged_packaging_yaml_selects_only_the_matching_native_asset() {
    // 与打包端合并清单一致：顶层摘要对应 NSIS，便携和两种 DMG 各自使用 files 中的摘要。
    let names = [
        "Phuket.Switch.Native.Setup.2.0.1.exe",
        "Phuket.Switch.Native.2.0.1.exe",
        "Phuket.Switch.Native.2.0.1.zip",
        "Phuket.Switch.Native.2.0.1-arm64.dmg",
        "Phuket.Switch.Native.2.0.1-x64.dmg",
    ];
    let hashes: Vec<_> = names
        .iter()
        .map(|n| STANDARD.encode(Sha512::digest(n.as_bytes())))
        .collect();
    let mut yaml = format!(
        "version: \"{NEXT}\"\nprerelease: false\ndraft: false\npath: \"{}\"\nsha512: \"{}\"\nfiles:\n",
        names[0], hashes[0]
    );
    for (name, digest) in names.iter().zip(&hashes) {
        yaml.push_str(&format!(
            "  - url: \"{name}\"\n    size: {}\n    sha512: \"{digest}\"\n",
            name.len()
        ));
    }
    for (mode, arch, index) in [
        (Mode::Nsis, "x64", 0),
        (Mode::Portable, "x64", 1),
        (Mode::Dmg, "arm64", 3),
        (Mode::Dmg, "x64", 4),
    ] {
        let p = Platform {
            mode,
            arch,
            ..platform()
        };
        let Discovery::Available(item) = feed::manifest(yaml.as_bytes(), Some(NEXT), &p).unwrap()
        else {
            panic!("未选中当前平台原生包");
        };
        let file = item.file.as_ref().unwrap();
        assert_eq!(file.name, names[index]);
        assert_eq!(STANDARD.encode(file.digest), hashes[index]);
        assert_eq!(
            install::automatic(&p, &item, Trust::SignedUser),
            mode == Mode::Nsis
        );
    }
    for hidden in [
        yaml.replace("draft: false", "draft: true"),
        yaml.replace("prerelease: false", "prerelease: true"),
    ] {
        assert!(matches!(
            feed::manifest(hidden.as_bytes(), Some(NEXT), &platform()),
            Ok(Discovery::Unpublished)
        ));
    }
}
