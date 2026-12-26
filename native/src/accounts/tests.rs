use super::*;

#[test]
fn login_url_only_accepts_official_https_origins() {
    for url in [
        "https://auth.openai.com/oauth/authorize?state=sample",
        "https://chatgpt.com/auth/login",
    ] {
        assert_eq!(rpc::login_url(url).unwrap().as_str(), url);
    }
    for url in [
        "https://auth.openai.com:444",
        "http://auth.openai.com",
        "https://auth.openai.com.invalid",
        "https://third@auth.openai.com/",
        "https://@chatgpt.com",
        "file:///tmp/login",
        "https:///auth.openai.com",
        "https://auth.openai.com\\@example.invalid",
        "https://auth.openai.com/ x",
    ] {
        assert!(rpc::login_url(url).is_err());
    }
}

#[test]
fn windows_credits_and_missing_limits_are_distinct() {
    let raw = json!({"ordinaryUsageAllowed":false,
        "rateLimits":{"limitId":"codex","primary":{"usedPercent":80},"secondary":null},
        "rateLimitsByLimitId":{"codex":{"primary":{"usedPercent":102,"windowDurationMins":10080,"resetsAt":1900000010}},
            "reviews":{"primary":{"usedPercent":0}}}});
    let q = profile::quota(&raw, "example").unwrap();
    assert_eq!(q["buckets"].as_array().unwrap().len(), 2);
    assert_eq!(
        q["buckets"][0]["windows"],
        json!([{"usedPercent":100,"minutes":10080,"resetsAt":1900000010000i64}])
    );
    assert_eq!(q["buckets"][1]["windows"][0]["usedPercent"], 0);
    assert_eq!(q["allowed"], false);
    assert_eq!(q["credits"], Value::Null);
    assert!(profile::quota(&json!({}), "example").is_err());
    assert!(
        profile::quota(
            &json!({"accountId":"elsewhere","ordinaryUsageAllowed":true}),
            "example"
        )
        .is_err()
    );
    assert_eq!(
        profile::quota(
            &json!({"rateLimits":{"credits":{"unlimited":true}}}),
            "example"
        )
        .unwrap()["credits"],
        "不限量"
    );
}

use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use std::{
    fs,
    sync::atomic::{AtomicBool, AtomicUsize, Ordering},
    time::Duration,
};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader, DuplexStream},
    sync::Notify,
    time::timeout,
};

fn auth(who: &str, revision: &str) -> String {
    let payload=URL_SAFE_NO_PAD.encode(serde_json::to_vec(&json!({
        "sub":who, "email":format!("{who}@example.invalid"),
        "https://api.openai.com/auth":{"chatgpt_account_id":"mock-workspace","chatgpt_user_id":who,"chatgpt_plan_type":"pro"}
    })).unwrap());
    json!({"auth_mode":"chatgpt","tokens":{"id_token":format!("fake.{payload}.example"),
        "access_token":format!("mock-private-{who}-{revision}"),"refresh_token":format!("mock-refresh-{who}-{revision}"),
        "account_id":"mock-workspace"}}).to_string()
}

fn limits() -> Value {
    json!({"accountId":"mock-workspace","ordinaryUsageAllowed":true,"trace":"mock-private-trace",
        "rateLimits":{"limitId":"codex","primary":{"usedPercent":15,"windowDurationMins":300,"resetsAt":1900000010},
            "secondary":{"usedPercent":32,"windowDurationMins":10080,"resetsAt":1900000011},
            "planType":"plus","credits":{"balance":"12.50"}}})
}

fn private(view: &Value) {
    let encoded = view.to_string();
    for field in [
        "mock-private",
        "mock-refresh",
        "mock-workspace",
        "id_token",
        "access_token",
        "auth.json",
        "authUrl",
        "loginId",
    ] {
        assert!(!encoded.contains(field), "界面不应含有账号内部信息");
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Default)]
enum Mode {
    #[default]
    Normal,
    Renew,
    WrongAccount,
    WrongWorkspace,
    ExternalLogin,
    ExternalConfig,
    NetworkError,
    Wait,
    MissingLaunch,
    SameLogin,
}

struct Mock {
    home: PathBuf,
    binary: Mutex<Option<PathBuf>>,
    available: AtomicBool,
    fail_saving: AtomicBool,
    storage: Mutex<HashMap<Vec<u8>, Vec<u8>>>,
    mode: Mutex<Mode>,
    searches: AtomicUsize,
    calls: Mutex<Vec<(PathBuf, PathBuf, Task)>>,
    entered: Notify,
}

impl Host for Mock {
    // 仅替换系统加密与外部程序。配置事务直接使用联调副本中的真实实现，根目录为临时目录。
    fn files(&self, core: &Core) -> Result<(Option<String>, Option<String>)> {
        System.files(core)
    }
    fn activate(&self, core: &Core, before: &Live, next: &Profile) -> Result<()> {
        System.activate(core, before, next)
    }
    fn storage_available(&self) -> bool {
        self.available.load(Ordering::SeqCst)
    }
    fn protect(&self, data: &[u8], encrypt: bool) -> Result<Vec<u8>> {
        if encrypt {
            if self.fail_saving.load(Ordering::SeqCst) {
                return Err(Error::conflict("模拟安全存储不可用。"));
            }
            let opaque = crate::id().into_bytes();
            self.storage.lock().insert(opaque.clone(), data.to_vec());
            Ok(opaque)
        } else {
            self.storage.lock().get(data).cloned().ok_or_else(changed)
        }
    }
    fn locate(&self, _core: &Core) -> Option<PathBuf> {
        self.searches.fetch_add(1, Ordering::SeqCst);
        self.binary.lock().clone()
    }
    fn run<'a>(
        &'a self,
        binary: &'a Path,
        home: &'a Path,
        task: Task,
        cancel: &'a CancellationToken,
    ) -> BoxFuture<'a, Result<Value>> {
        Box::pin(async move {
            self.calls
                .lock()
                .push((binary.to_owned(), home.to_owned(), task));
            let mode = *self.mode.lock();
            if mode == Mode::MissingLaunch {
                *self.mode.lock() = Mode::Normal;
                return Err(Error::new(503, "CODEX_LAUNCH_FAILED", "模拟路径失效。"));
            }
            if mode == Mode::NetworkError {
                return Err(Error::upstream("官方请求过于频繁，请稍后刷新。"));
            }
            if task == Task::Login {
                assert_ne!(home, self.home);
                fs::write(
                    home.join("auth.json"),
                    auth(
                        if mode == Mode::SameLogin {
                            "one"
                        } else {
                            "two"
                        },
                        "initial",
                    ),
                )
                .unwrap();
                if mode == Mode::Wait {
                    self.entered.notify_one();
                    cancel.cancelled().await;
                    return Err(cancelled());
                }
                return Ok(Value::Null);
            }
            match mode {
                Mode::Renew => fs::write(home.join("auth.json"), auth("two", "rotated")).unwrap(),
                Mode::WrongAccount => {
                    fs::write(home.join("auth.json"), auth("third", "other")).unwrap()
                }
                Mode::ExternalLogin => {
                    fs::write(self.home.join("auth.json"), auth("third", "external")).unwrap()
                }
                Mode::ExternalConfig => {
                    fs::write(self.home.join("config.toml"), "model=\"user-edited\"\n").unwrap()
                }
                Mode::WrongWorkspace => {
                    return Ok(json!({"accountId":"elsewhere","ordinaryUsageAllowed":true}));
                }
                _ => {}
            }
            Ok(limits())
        })
    }
}

struct Fixture {
    core: Core,
    host: Arc<Mock>,
    _dir: tempfile::TempDir,
}

fn fake_binary(dir: &Path, name: &str) -> PathBuf {
    let path = dir.join(format!("{name}.exe"));
    fs::write(&path, "仅用于模拟程序路径，禁止启动").unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&path, fs::Permissions::from_mode(0o700)).unwrap();
    }
    path
}

impl Fixture {
    fn new() -> Self {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR"));
        let root = if dir.ends_with("native") {
            dir.parent().unwrap().join(".desktop/native")
        } else {
            dir.to_path_buf()
        };
        fs::create_dir_all(&root).unwrap();
        let dir = tempfile::tempdir_in(root).unwrap();
        let mut core = Core::isolated(dir.path()).unwrap();
        let home = core.home.join(".codex");
        fs::create_dir_all(&home).unwrap();
        fs::write(home.join("auth.json"), auth("one", "initial")).unwrap();
        fs::write(
            home.join("config.toml"),
            "model=\"mock\"\n[model_providers.custom]\nbase_url=\"https://unused.invalid\"\n",
        )
        .unwrap();
        let host = Arc::new(Mock {
            home,
            binary: Mutex::new(Some(fake_binary(dir.path(), "first"))),
            available: true.into(),
            fail_saving: false.into(),
            storage: Mutex::default(),
            mode: Mutex::default(),
            searches: 0.into(),
            calls: Mutex::default(),
            entered: Notify::new(),
        });
        core.accounts = Accounts::with_host(host.clone());
        Self {
            core,
            host,
            _dir: dir,
        }
    }
    fn mode(&self, mode: Mode) {
        *self.host.mode.lock() = mode;
    }
    fn vault(&self) -> PathBuf {
        self.core.data.join("codex-accounts.native.enc")
    }
    fn raw(&self) -> String {
        fs::read_to_string(self.host.home.join("auth.json")).unwrap()
    }
    fn config(&self) -> PathBuf {
        self.host.home.join("config.toml")
    }
    fn clean(&self) {
        assert!(
            !fs::read_dir(&self.core.data)
                .unwrap()
                .flatten()
                .any(|entry| entry
                    .file_name()
                    .to_string_lossy()
                    .starts_with("codex-signin-"))
        );
    }
    async fn act(&self, name: &str, p: Value) -> Result<Value> {
        handle(
            &self.core,
            if name == "list" { "GET" } else { "POST" },
            &format!("/api/desktop/accounts/{name}"),
            p,
        )
        .await
    }
    async fn ok(&self, name: &str, p: Value) -> Value {
        let view = self.act(name, p).await.unwrap();
        private(&view);
        view
    }
    async fn list(&self) -> Value {
        self.ok("list", json!({})).await
    }
}

#[tokio::test]
async fn current_account_quota_does_not_copy_credentials() {
    let f = Fixture::new();
    let view = f.list().await;
    assert_eq!(view["accounts"][0]["label"], "one@example.invalid");
    assert_eq!(view["accounts"][0]["current"], true);
    assert_eq!(view["official"], true);
    assert_eq!(view["accounts"][0]["plan"], "pro");
    let q = f
        .ok("refresh", json!({"id":view["accounts"][0]["id"]}))
        .await;
    assert_eq!(q["accounts"][0]["quota"]["credits"], "12.50");
    assert_eq!(
        q["accounts"][0]["quota"]["buckets"][0]["windows"][1]["minutes"],
        10080
    );
    assert_eq!(q["accounts"][0]["quota"]["plan"], "plus");
    assert_eq!(f.host.calls.lock()[0].1, f.host.home);
    assert!(!f.vault().exists());
    assert_eq!(f.raw(), auth("one", "initial"));
    f.clean();
}

#[tokio::test]
async fn add_renew_deduplicate_switch_back_and_remove() {
    let mut f = Fixture::new();
    let initial = fs::read(f.config()).unwrap();
    let first = f.ok("add", json!({})).await;
    let one = &first["accounts"][0]["id"];
    let two = &first["accounts"][1]["id"];
    assert_ne!(one, two);
    assert_eq!(
        f.ok("add", json!({})).await["accounts"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    let cipher = fs::read(f.vault()).unwrap();
    assert!(!String::from_utf8_lossy(&cipher).contains("mock-private"));
    assert_eq!(f.raw(), auth("one", "initial"));
    f.mode(Mode::Renew);
    let updated = f.ok("refresh", json!({"id":two})).await;
    assert_eq!(updated["accounts"][1]["quota"]["credits"], "12.50");
    assert!(updated["accounts"][0].get("quota").is_none());
    assert_ne!(cipher, fs::read(f.vault()).unwrap());
    f.mode(Mode::Normal);
    fs::write(f.host.home.join("auth.json"), auth("one", "latest")).unwrap();
    f.core.accounts = Accounts::with_host(f.host.clone());
    let switched = f.ok("activate", json!({"id":two,"expected":one})).await;
    assert_eq!(switched["accounts"][0]["id"], *two);
    assert_eq!(f.raw(), auth("two", "rotated"));
    assert!(
        f.act("remove", json!({"id":two}))
            .await
            .unwrap_err()
            .message
            .contains("当前账号")
    );
    assert!(
        f.act("activate", json!({"id":one,"expected":one}))
            .await
            .unwrap_err()
            .message
            .contains("变化")
    );
    f.ok("activate", json!({"id":one,"expected":two})).await;
    assert_eq!(f.raw(), auth("one", "latest"));
    assert_eq!(fs::read(f.config()).unwrap(), initial);
    assert_eq!(
        f.ok("remove", json!({"id":two})).await["accounts"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    assert!(f.core.db.backups(None).unwrap().is_empty());
    f.clean();
}

#[tokio::test]
async fn cancel_and_shutdown_wait_for_login_cleanup() {
    for close in [false, true] {
        let f = Fixture::new();
        f.mode(Mode::Wait);
        let core = f.core.clone();
        let adding = tokio::spawn(async move {
            handle(&core, "POST", "/api/desktop/accounts/add", json!({})).await
        });
        timeout(Duration::from_secs(3), f.host.entered.notified())
            .await
            .unwrap();
        assert_eq!(f.list().await["signingIn"], true);
        assert!(
            f.act("add", json!({}))
                .await
                .unwrap_err()
                .message
                .contains("正在处理")
        );
        if close {
            f.core.shutdown.cancel();
            f.core.accounts.close().await;
        } else {
            assert_eq!(f.ok("cancel", json!({})).await["signingIn"], false);
        }
        let cancelled = adding.await.unwrap().unwrap_err();
        assert_eq!(cancelled.status, 499);
        assert_eq!(cancelled.code, "CODEX_ACCOUNT_CANCELLED");
        assert!(cancelled.message.contains("取消"));
        assert!(!f.vault().exists());
        assert_eq!(f.raw(), auth("one", "initial"));
        f.clean();
    }
}

#[tokio::test]
async fn failed_checks_and_concurrent_edits_preserve_live_account() {
    for mode in [
        Mode::WrongWorkspace,
        Mode::WrongAccount,
        Mode::ExternalLogin,
        Mode::ExternalConfig,
        Mode::NetworkError,
    ] {
        let f = Fixture::new();
        let view = f.ok("add", json!({})).await;
        let one = &view["accounts"][0]["id"];
        let two = &view["accounts"][1]["id"];
        f.ok("refresh", json!({"id":two})).await;
        f.mode(mode);
        assert!(
            f.act("activate", json!({"id":two,"expected":one}))
                .await
                .is_err()
        );
        if mode == Mode::ExternalLogin {
            assert_eq!(f.raw(), auth("third", "external"));
        } else {
            assert_eq!(f.raw(), auth("one", "initial"));
        }
        if mode == Mode::ExternalConfig {
            assert!(
                fs::read_to_string(f.config())
                    .unwrap()
                    .contains("user-edited")
            );
        }
        if mode == Mode::NetworkError {
            let failed = f.ok("refresh", json!({"id":two})).await;
            assert!(
                failed["accounts"][1]["error"].is_string()
                    && failed["accounts"][1]["quota"].is_object()
            );
        }
        f.clean();
    }
}

#[tokio::test]
async fn secure_store_old_vault_and_failures_preserve_user_data() {
    let f = Fixture::new();
    let old = f.core.data.join("codex-accounts.enc");
    fs::write(&old, "old-opaque-storage").unwrap();
    let view = f.list().await;
    assert!(
        view["storageWarning"]
            .as_str()
            .unwrap()
            .contains("原样保留")
    );
    let id = &view["accounts"][0]["id"];
    f.host.available.store(false, Ordering::SeqCst);
    assert!(
        f.act("add", json!({}))
            .await
            .unwrap_err()
            .message
            .contains("安全存储")
    );
    assert!(f.ok("refresh", json!({"id":id})).await["accounts"][0]["quota"].is_object());
    f.host.available.store(true, Ordering::SeqCst);
    let two = f.ok("add", json!({})).await["accounts"][1]["id"].clone();
    let before = fs::read(f.vault()).unwrap();
    f.host.fail_saving.store(true, Ordering::SeqCst);
    assert!(
        f.act("activate", json!({"id":two,"expected":id}))
            .await
            .is_err()
    );
    assert_eq!(before, fs::read(f.vault()).unwrap());
    f.host.fail_saving.store(false, Ordering::SeqCst);
    fs::write(f.vault(), "corrupt").unwrap();
    assert!(
        f.act("add", json!({}))
            .await
            .unwrap_err()
            .message
            .contains("解密")
    );
    assert_eq!(fs::read(f.vault()).unwrap(), b"corrupt");
    assert_eq!(fs::read(old).unwrap(), b"old-opaque-storage");
    assert_eq!(f.raw(), auth("one", "initial"));
    f.clean();
}

#[tokio::test]
async fn official_config_and_workspace_guards_fail_before_switch() {
    let f = Fixture::new();
    let view = f.ok("add", json!({})).await;
    let p = json!({"id":view["accounts"][1]["id"],"expected":view["accounts"][0]["id"]});
    for config in [
        "cli_auth_credentials_store=\"keyring\"",
        "openai_base_url=\"https://other.invalid/v1\"",
        "chatgpt_base_url=\"https://chatgpt.com.other.invalid/backend-api\"",
        "forced_login_method=\"api\"",
        "[features]\nchatgpt_account_switching=true",
        "profile=\"p\"\n[profiles.p]\nmodel_provider=\"custom\"",
    ] {
        fs::write(f.config(), config).unwrap();
        assert!(f.list().await["unavailable"].is_string());
        assert!(f.act("activate", p.clone()).await.is_err());
    }
    assert_eq!(f.host.calls.lock().len(), 1);
    fs::write(f.config(), "forced_chatgpt_workspace_id=\"elsewhere\"").unwrap();
    assert!(
        f.act("activate", p)
            .await
            .unwrap_err()
            .message
            .contains("工作区")
    );
    assert_eq!(f.raw(), auth("one", "initial"));
}

#[tokio::test]
async fn stale_binary_retry_is_only_for_a_new_path_before_launch() {
    let f = Fixture::new();
    f.list().await;
    f.list().await;
    assert_eq!(f.host.searches.load(Ordering::SeqCst), 1);
    let second = fake_binary(f._dir.path(), "second");
    *f.host.binary.lock() = Some(second.clone());
    f.mode(Mode::MissingLaunch);
    f.ok("add", json!({})).await;
    assert_eq!(f.host.calls.lock().len(), 2);
    assert_eq!(f.host.calls.lock()[1].0, second);
    f.mode(Mode::MissingLaunch);
    assert!(f.act("add", json!({})).await.is_err());
    assert_eq!(f.host.calls.lock().len(), 3);
    f.mode(Mode::NetworkError);
    assert!(f.act("add", json!({})).await.is_err());
    assert_eq!(f.host.calls.lock().len(), 4);
    fs::remove_file(&second).unwrap();
    assert!(f.list().await["unavailable"].is_string());
    f.clean();
}

#[tokio::test]
async fn invalid_input_and_duplicate_current_login_fail_closed() {
    let f = Fixture::new();
    let id = f.list().await["accounts"][0]["id"].clone();
    for (action, p) in [
        ("activate", json!({"id":id})),
        ("refresh", json!({"id":"wrong"})),
        ("remove", json!({"id":"UPPERCASE"})),
        ("add", json!({"token":"invalid"})),
        ("activate", json!({"id":id,"expected":"other"})),
        ("list", json!({"extra":true})),
    ] {
        assert_eq!(f.act(action, p).await.unwrap_err().status, 400);
    }
    assert!(f.host.calls.lock().is_empty());
    f.mode(Mode::SameLogin);
    assert!(
        f.act("add", json!({}))
            .await
            .unwrap_err()
            .message
            .contains("已经在 Codex 登录")
    );
    assert!(!f.vault().exists());
    f.clean();
}

async fn next(reader: &mut BufReader<DuplexStream>) -> Value {
    let mut line = String::new();
    assert!(reader.read_line(&mut line).await.unwrap() > 0);
    serde_json::from_str(&line).unwrap()
}

async fn send(reader: &mut BufReader<DuplexStream>, v: Value) {
    reader
        .get_mut()
        .write_all(format!("{v}\n").as_bytes())
        .await
        .unwrap();
}

async fn initialize(reader: &mut BufReader<DuplexStream>) {
    let init = next(reader).await;
    assert_eq!(init["method"], "initialize");
    assert_eq!(init["params"]["clientInfo"]["name"], "phuket_switch");
    reader.get_mut().write_all(b"ignored line\n").await.unwrap();
    send(reader, json!({"id":1,"result":{"userAgent":"mock"}})).await;
    let initialized = next(reader).await;
    assert_eq!(initialized["method"], "initialized");
    assert!(initialized.get("id").is_none());
}

#[tokio::test]
async fn rpc_mock_login_waits_for_matching_notification_and_only_opens_valid_urls() {
    for valid in [true, false] {
        let (client, server) = tokio::io::duplex(4096);
        let (read, write) = tokio::io::split(client);
        let server = tokio::spawn(async move {
            let mut reader = BufReader::new(server);
            initialize(&mut reader).await;
            let command = next(&mut reader).await;
            assert_eq!(command["method"], "account/login/start");
            assert_eq!(command["params"]["type"], "chatgpt");
            let url = if valid {
                "https://auth.openai.com/oauth/authorize?state=mock"
            } else {
                "https://chatgpt.com.invalid/?"
            };
            send(
                &mut reader,
                json!({"id":2,"result":{"type":"chatgpt","loginId":"test-login","authUrl":url}}),
            )
            .await;
            if valid {
                send(&mut reader,json!({"method":"account/login/completed","params":{"loginId":"other","success":false}})).await;
                send(&mut reader,json!({"method":"account/login/completed","params":{"loginId":"test-login","success":true}})).await;
            } else {
                assert_eq!(next(&mut reader).await["method"], "account/login/cancel");
            }
        });
        let token = CancellationToken::new();
        let mut opened = false;
        let result = rpc::exchange(
            read,
            write,
            Task::Login,
            &token,
            |url| {
                opened = true;
                assert_eq!(url.host_str(), Some("auth.openai.com"));
                Ok(())
            },
            Duration::from_secs(2),
        )
        .await;
        assert_eq!(result.is_ok(), valid);
        assert_eq!(opened, valid);
        server.await.unwrap();
    }
}

#[tokio::test]
async fn rpc_mock_quota_filters_errors_and_never_issues_inference() {
    for ok in [true, false] {
        let (client, server) = tokio::io::duplex(4096);
        let (read, write) = tokio::io::split(client);
        let server = tokio::spawn(async move {
            let mut reader = BufReader::new(server);
            initialize(&mut reader).await;
            let request = next(&mut reader).await;
            assert_eq!(request["method"], "account/rateLimits/read");
            assert_eq!(request["params"]["excludeResetCreditDetails"], true);
            let response = if ok {
                json!({"id":2,"result":limits()})
            } else {
                json!({"id":2,"error":{"code":-1,"message":"HTTP 401 mock-private-authorization"}})
            };
            send(&mut reader, response).await;
            let mut other = String::new();
            assert_eq!(reader.read_line(&mut other).await.unwrap(), 0);
        });
        let token = CancellationToken::new();
        let result = rpc::exchange(
            read,
            write,
            Task::Quota,
            &token,
            |_| panic!("额度查询不能打开网页登录"),
            Duration::from_secs(2),
        )
        .await;
        if ok {
            assert_eq!(result.unwrap()["accountId"], "mock-workspace");
        } else {
            let e = result.unwrap_err();
            assert!(e.message.contains("失效"));
            private(&json!(e.message));
        }
        server.await.unwrap();
    }
}

#[tokio::test]
async fn rpc_mock_sends_bounded_login_cancellation_and_times_out() {
    let (client, server) = tokio::io::duplex(4096);
    let (read, write) = tokio::io::split(client);
    let server = tokio::spawn(async move {
        let mut reader = BufReader::new(server);
        initialize(&mut reader).await;
        assert_eq!(next(&mut reader).await["method"], "account/login/start");
        send(&mut reader,json!({"id":2,"result":{"type":"chatgpt","loginId":"pending","authUrl":"https://chatgpt.com/"}})).await;
        let command = next(&mut reader).await;
        assert_eq!(command["method"], "account/login/cancel");
        assert_eq!(command["params"]["loginId"], "pending");
    });
    let cancel = CancellationToken::new();
    let result = rpc::exchange(
        read,
        write,
        Task::Login,
        &cancel,
        |_| {
            cancel.cancel();
            Ok(())
        },
        Duration::from_secs(2),
    )
    .await;
    assert!(result.unwrap_err().message.contains("取消"));
    server.await.unwrap();
    let (client, _server) = tokio::io::duplex(4096);
    let (read, write) = tokio::io::split(client);
    let result = rpc::exchange(
        read,
        write,
        Task::Quota,
        &CancellationToken::new(),
        |_| Ok(()),
        Duration::from_millis(20),
    )
    .await;
    assert_eq!(result.unwrap_err().status, 504);
}

#[tokio::test]
async fn restore_official_route_keeps_unrelated_config_and_auth_out_of_backups() {
    let f = Fixture::new();
    fs::write(
        f.config(),
        "model_provider='custom'\nmodel='custom-model'\n[features]\nweb_search=true\n",
    )
    .unwrap();
    let initial = f.list().await;
    assert_eq!(initial["official"], false);
    let id = &initial["accounts"][0]["id"];
    let result = f.ok("activate", json!({"id":id,"expected":id})).await;
    assert_eq!(result["official"], true);
    assert_eq!(f.raw(), auth("one", "initial"));
    let config = fs::read_to_string(f.config()).unwrap();
    assert!(config.contains("web_search") && !config.contains("model_provider"));
    let backups = f.core.db.backups(None).unwrap();
    assert_eq!(backups.len(), 1);
    private(&json!(backups));
}

#[tokio::test]
async fn storage_competing_changes_or_invalid_identity_cannot_replace_valid_vault() {
    let f = Fixture::new();
    let mut old = Vault::load(&f.core, f.host.as_ref()).unwrap();
    f.ok("add", json!({})).await;
    let snapshot = fs::read(f.vault()).unwrap();
    old.insert(Profile::parse(&auth("third", "simulated")).unwrap());
    assert!(old.save(&f.core, f.host.as_ref()).is_err());
    assert_eq!(fs::read(f.vault()).unwrap(), snapshot);
    let mut malformed: Value = serde_json::from_str(&auth("two", "initial")).unwrap();
    malformed["tokens"]["account_id"] = json!("different-workspace");
    assert!(Profile::parse(&malformed.to_string()).is_err());
    malformed["tokens"]["id_token"] = json!("incomplete");
    assert!(Profile::parse(&malformed.to_string()).is_err());
    assert!(Profile::parse("{}").is_err());
    f.clean();
}

#[tokio::test]
async fn abandoned_ui_request_still_reaps_the_official_login_job() {
    let f = Fixture::new();
    f.mode(Mode::Wait);
    let core = f.core.clone();
    let task =
        tokio::spawn(
            async move { handle(&core, "POST", "/api/desktop/accounts/add", json!({})).await },
        );
    timeout(Duration::from_secs(3), f.host.entered.notified())
        .await
        .unwrap();
    task.abort();
    let _ = task.await;
    timeout(Duration::from_secs(3), f.core.accounts.close())
        .await
        .unwrap();
    assert!(!f.vault().exists());
    assert_eq!(f.raw(), auth("one", "initial"));
    assert_eq!(f.list().await["signingIn"], false);
    f.clean();
}

#[tokio::test]
async fn listing_official_accounts_never_starts_codex_or_rewrites_local_state() {
    let f = Fixture::new();
    let config = fs::read(f.config()).unwrap();
    let conn = rusqlite::Connection::open_with_flags(
        f.core.data.join("phuket-switch.db"),
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
    )
    .unwrap();
    let version = || {
        conn.query_row("PRAGMA data_version", [], |row| row.get::<_, i64>(0))
            .unwrap()
    };
    let initial = version();
    for _ in 0..3 {
        let listed = f.list().await;
        assert_eq!(listed["accounts"].as_array().unwrap().len(), 1);
        assert_eq!(listed["signingIn"], false);
    }
    assert!(f.host.calls.lock().is_empty());
    assert!(!f.vault().exists());
    assert!(!f.core.data.join("codex-accounts.native.lock").exists());
    assert_eq!(version(), initial);
    assert_eq!(f.raw(), auth("one", "initial"));
    assert_eq!(fs::read(f.config()).unwrap(), config);
    f.clean();
}
