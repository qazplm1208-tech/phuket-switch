use super::*;
use crate::configs::download as native;
use std::{fs, path::PathBuf};

fn fixture() -> (tempfile::TempDir, Core) {
    let manifest = Path::new(env!("CARGO_MANIFEST_DIR"));
    let project = manifest
        .ancestors()
        .find(|p| p.join("native/Cargo.toml").is_file())
        .unwrap();
    let qa = project.join(".desktop/native");
    fs::create_dir_all(&qa).unwrap();
    let root = tempfile::Builder::new()
        .prefix("qa-extensions-")
        .tempdir_in(qa)
        .unwrap();
    let mut core = Core::isolated(root.path()).unwrap();
    core.base_url = "http://127.0.0.1:1".to_owned();
    let bin = native::program(&core);
    write(&bin, "隔离附件占位，不得作为实际命令执行");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&bin, fs::Permissions::from_mode(0o700)).unwrap();
    }
    (root, core)
}

// 仅用于验证桌面端 argv 与 JSON 协议，不依赖正式下载器的编译顺序，也不访问外部地址。
fn mock_cli(c: &Core) {
    let file = native::program(c);
    let dir = file.parent().unwrap();
    let source = dir.join("fixture.rs");
    write(
        &source,
        r####"
use std::{io::{Read,Write},net::TcpStream};
fn main(){
    let args:Vec<_>=std::env::args().skip(1).collect();
    assert!(std::env::var_os("HTTP_PROXY").is_none());
    assert!(std::env::var_os("PHUKET_SWITCH_HOME").is_none());
    if args==["--self-check"]{
        println!("{}",r#"{"ok":true,"version":"2.0.7","capabilities":["batch","magnet","parallel-chunks"]}"#);
        return;
    }
    assert_eq!(args[..6],["--system-route","--info","--json","--timeout","10","--"]);
    let addr=args[6].strip_prefix("http://").unwrap().strip_suffix("/file.bin").unwrap();
    assert!(addr.starts_with("127.0.0.1:"));
    let mut socket=TcpStream::connect(addr).unwrap();
    write!(socket,"HEAD /file.bin HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\n\r\n").unwrap();
    let mut response=String::new();
    socket.read_to_string(&mut response).unwrap();
    assert!(response.contains("Content-Length: 456"));
    let info=r#"{"ok":true,"finalUrl":"URL","filename":"file.bin","totalSize":456,"acceptRanges":true,"route":{"name":"local","description":"loopback","systemRoute":true,"dnsServers":[]}}"#;
    println!("{}",info.replace("URL",&args[6]));
}
"####,
    );
    let mut compiler =
        std::process::Command::new(std::env::var_os("RUSTC").unwrap_or_else(|| "rustc".into()));
    compiler
        .current_dir(dir)
        .env("TEMP", dir)
        .env("TMP", dir)
        .env("TMPDIR", dir);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        compiler.creation_flags(0x08000000);
    }
    let result = compiler
        .args([
            "--edition",
            "2024",
            "--crate-name",
            "dl_fixture",
            "-C",
            "debuginfo=0",
        ])
        .arg(source)
        .arg("-o")
        .arg(&file)
        .output()
        .unwrap();
    assert!(
        result.status.success(),
        "隔离的命令行模拟程序构建失败：{}",
        String::from_utf8_lossy(&result.stderr)
    );
}

const IMAGE_KEY: &str = "example-image-credential-not-live";
const TARGETS: [&str; 8] = [
    "codex",
    "claude-code",
    "gemini-cli",
    "antigravity",
    "deepseek-harness",
    "windsurf",
    "opencode",
    "cline",
];
fn write(file: &Path, data: &str) {
    fs::create_dir_all(file.parent().unwrap()).unwrap();
    fs::write(file, data).unwrap();
}
fn read(file: &Path) -> String {
    fs::read_to_string(file).unwrap()
}
fn json_file(file: &Path) -> Value {
    serde_json::from_str(&read(file)).unwrap()
}
async fn get(core: &Core, path: &str) -> Value {
    handle(core, "GET", path, json!({})).await.unwrap()
}
async fn post(core: &Core, path: &str, v: Value) -> Value {
    handle(core, "POST", path, v).await.unwrap()
}
fn file(state: &Value, id: &str) -> PathBuf {
    PathBuf::from(field(&state["liveTargets"][id], "path"))
}
fn request() -> Value {
    json!({"targets":TARGETS,"mode":"physical-nic","interfaceName":"Office Ethernet","connections":8,"retries":2,
        "resume":false,"maxRate":"2.5MB","enableTorrent":true,"dnsServers":["192.0.2.53","2001:db8::53"],"customInstructions":"下载完成后核对文件。"})
}

#[tokio::test]
async fn mcp_stdio_and_http_redact_restore_and_preserve_neighbours() {
    let (_root, c) = fixture();
    let paths = Paths::new(&c);
    let other = "[mcp_servers.node_repl]\ncommand = \"node\" # 原样保留\n[desktop]\nx = 42\n";
    write(&paths.codex, other);
    write(&paths.mcp, r#"{"unrelated":true}"#);
    let mut body = json!({"target":"codex","name":"test.with.dots","enabled":false,"transport":{"type":"stdio","command":"node",
        "args":["demo"],"env":{"API_TOKEN":"opaque-env-credential","MODE":"qa"}}});
    let item = post(&c, "/api/extensions/mcp", body.clone()).await;
    assert_eq!(item["enabled"], false);
    assert_eq!(item["transport"]["env"]["API_TOKEN"], "[REDACTED]");
    assert_eq!(item["transport"]["env"]["MODE"], "qa");
    body["transport"] = item["transport"].clone();
    body["transport"]["args"] = json!(["second"]);
    body["enabled"] = json!(true);
    post(&c, "/api/extensions/mcp", body).await;
    assert!(
        read(&paths.codex).contains("opaque-env-credential") && read(&paths.codex).contains(other)
    );
    let mut http = json!({"target":"claude","name":"本地","enabled":false,"transport":{"type":"http","url":"https://example.invalid/mcp",
        "headers":{"Authorization":"Bearer private","Accept":"application/json"}}});
    let item = post(&c, "/api/extensions/mcp", http.clone()).await;
    assert_eq!(item["transport"]["headers"]["Authorization"], "[REDACTED]");
    assert_eq!(item["transport"]["headers"]["Accept"], "application/json");
    assert_eq!(json_file(&paths.mcp)["unrelated"], true);
    assert_eq!(json_file(&paths.mcp)["disabledMcpServers"], json!(["本地"]));
    http["transport"] = item["transport"].clone();
    http["transport"]["url"] = json!("https://other.invalid");
    assert_eq!(
        handle(&c, "POST", "/api/extensions/mcp", http)
            .await
            .unwrap_err()
            .status,
        400
    );
    let list = get(&c, "/api/extensions/mcp").await;
    assert_eq!(array(&list).len(), 3);
    assert!(
        !list.to_string().contains("opaque-env-credential")
            && !list.to_string().contains("Bearer private")
    );
    handle(
        &c,
        "DELETE",
        "/api/extensions/mcp/codex/test.with.dots",
        json!({}),
    )
    .await
    .unwrap();
    handle(
        &c,
        "DELETE",
        "/api/extensions/mcp/claude/%E6%9C%AC%E5%9C%B0",
        json!({}),
    )
    .await
    .unwrap();
    assert!(
        read(&paths.codex).contains(other) && !read(&paths.codex).contains("opaque-env-credential")
    );
    assert_eq!(json_file(&paths.mcp)["mcpServers"], json!({}));
    assert_eq!(json_file(&paths.mcp)["disabledMcpServers"], json!([]));
}

#[tokio::test]
async fn cloudless_image_apply_remove_preserves_managed_blocks_and_hides_credentials() {
    let (_root, c) = fixture();
    let paths = Paths::new(&c);
    let initial = "# 用户规则\r\n保留本行。\r\n";
    write(&paths.codex_prompt, initial);
    let before = get(&c, "/api/image-prompt").await;
    assert_eq!(before["codexNative"]["ready"], false);
    assert_eq!(before["config"]["enabled"], false);
    assert!(
        before["previewMarkdown"]
            .as_str()
            .unwrap()
            .contains("/v1/images/generations")
    );
    let mut settings = c.db.get("proxySettings").unwrap();
    settings["port"] = json!(15832);
    c.db.set("proxySettings", &settings).unwrap();
    let body = json!({"targets":["codex","claude"],"apiKey":IMAGE_KEY,"models":["gpt-image-2","gpt-image-2.5"],
        "defaultModel":"gpt-image-2.5","customInstructions":format!("保留要求 {IMAGE_KEY} api_key=not-public")});
    let result = post(&c, "/api/image-prompt/apply", body).await;
    assert!(!result.to_string().contains(IMAGE_KEY) && !result.to_string().contains("not-public"));
    for file in [&paths.codex_prompt, &paths.claude_prompt] {
        let saved = read(file);
        assert!(
            saved.contains("127.0.0.1:15832/v1/images/generations") && saved.contains("保留要求")
        );
        assert!(!saved.contains(IMAGE_KEY) && !saved.contains("not-public"));
    }
    assert_eq!(c.db.get("imagePrompt").unwrap()["apiKey"], IMAGE_KEY);
    assert_eq!(result["status"]["liveTargets"]["codex"]["injected"], true);
    post(
        &c,
        "/api/image-prompt/apply",
        json!({"targets":["codex"],"defaultModel":"gpt-image-2.6"}),
    )
    .await;
    let new = read(&paths.codex_prompt);
    assert!(new.starts_with(initial) && new.contains("gpt-image-2.6"));
    assert_eq!(new.matches(configs::IMAGE_START).count(), 1);
    let removed = post(&c, "/api/image-prompt/remove", json!({"targets":["codex"]})).await;
    assert_eq!(read(&paths.codex_prompt), initial);
    assert_eq!(removed["status"]["config"]["enabled"], true);
    assert_eq!(
        removed["status"]["config"]["targets"],
        json!({"codex":false,"claude":true})
    );
    configs::restore(&c, field(&removed["system"], "backupId")).unwrap();
    assert_eq!(read(&paths.codex_prompt), new);
}

#[tokio::test]
async fn image_validates_before_writing_and_preserves_official_on_removal() {
    let (_root, c) = fixture();
    let f = Paths::new(&c);
    for bad in [
        json!({}),
        json!({"targets":[]}),
        json!({"targets":["codex"],"groupId":0}),
        json!({"targets":["codex"],"groupId":65,"apiKey":IMAGE_KEY}),
        json!({"targets":["codex"],"apiKey":IMAGE_KEY,"phuketKeyId":1}),
        json!({"targets":["claude"],"defaultModel":"bad model"}),
        json!({"targets":["codex"],"apiKey":IMAGE_KEY,"customInstructions":configs::IMAGE_END}),
    ] {
        assert_eq!(
            handle(&c, "POST", "/api/image-prompt/apply", bad)
                .await
                .unwrap_err()
                .status,
            400
        );
    }
    assert_eq!(
        handle(
            &c,
            "POST",
            "/api/image-prompt/apply",
            json!({"codexNative":true,"apiKey":IMAGE_KEY})
        )
        .await
        .unwrap_err()
        .status,
        409
    );
    assert!(
        handle(&c, "POST", "/api/image-prompt/remove", json!({}))
            .await
            .is_err()
    );
    assert_eq!(fs::read_dir(&c.home).unwrap().count(), 0);
    assert_eq!(c.db.get("imagePrompt").unwrap()["apiKey"], "");
    let p=c.db.create_provider(&json!({"appType":"codex","protocol":"openai-responses","name":"测试","model":"gpt-6.3-astra","apiKey":"fake-provider","baseUrl":"https://fixture.invalid"})).unwrap();
    c.db.set_current("codex", field(&p, "id")).unwrap();
    write(&f.codex, "# 官方\nmodel = 'official'\n");
    write(
        &f.auth,
        r#"{"auth_mode":"chatgpt","tokens":{"access_token":"fixture"}}"#,
    );
    post(
        &c,
        "/api/image-prompt/remove",
        json!({"removeCodexNative":true}),
    )
    .await;
    assert_eq!(read(&f.codex), "# 官方\nmodel = 'official'\n");
    assert!(!f.catalog.exists());
}

#[tokio::test]
async fn direct_preview_apply_all_targets_idempotent_and_remove() {
    let (_root, c) = fixture();
    let initial = get(&c, "/api/direct-download").await;
    assert_eq!(initial["scriptInstalled"], false);
    assert_eq!(initial["config"]["mode"], "physical-nic");
    assert_eq!(initial["liveTargets"].as_object().unwrap().len(), 8);
    let original = format!(
        "保留 $& 原文\r\n{}\r\n原有生图说明\r\n{}\r\n",
        configs::IMAGE_START,
        configs::IMAGE_END
    );
    for id in TARGETS {
        write(&file(&initial, id), &original);
    }
    let req = request();
    let preview = post(&c, "/api/direct-download/preview-diff", req.clone()).await;
    assert!(array(&preview["warnings"]).is_empty());
    assert_eq!(array(&preview["files"]).len(), 10);
    for token in [
        "-c 8",
        "--retries 2",
        "--max-rate 2.5MB",
        "--no-resume",
        "--physical-nic",
        "--interface=\"Office Ethernet\"",
        "--dns 192.0.2.53,2001:db8::53",
        "--bt-info",
        "--bt-select",
        "下载完成后核对文件。",
    ] {
        assert!(
            field(&preview, "previewMarkdown").contains(token),
            "{token}"
        );
    }
    assert!(
        array(&preview["files"])
            .iter()
            .all(|f| !field(f, "path").ends_with(".py")
                && Path::new(field(f, "path")) != native::program(&c))
    );
    assert!(
        !preview.to_string().contains("隔离附件占位") && !preview.to_string().contains("python")
    );
    assert!(field(&preview, "previewMarkdown").contains(native::LAUNCHER));
    assert!(c.db.backups(None).unwrap().is_empty() && !download::runtime(&c).exists());
    let result = post(&c, "/api/direct-download/apply", req.clone()).await;
    assert_eq!(
        result["system"]["changedPaths"].as_array().unwrap().len(),
        10
    );
    assert_eq!(result["status"]["scriptInstalled"], true);
    let root = download::runtime(&c);
    assert_eq!(fs::read_dir(&root).unwrap().count(), 1);
    assert_eq!(read(&native::launcher(&c)), native::content(&c).unwrap());
    assert!(
        !json!(c.db.backups(None).unwrap())
            .to_string()
            .contains(&native::program(&c).to_string_lossy().to_string())
    );
    for id in TARGETS {
        let src = read(&file(&initial, id));
        assert!(src.starts_with(&original));
        assert_eq!(src.matches(download::BLOCK.start).count(), 1);
        assert_eq!(
            download::BLOCK
                .read(&src)
                .unwrap()
                .unwrap()
                .replace("\r\n", "\n"),
            result["status"]["previewMarkdown"]
        );
    }
    let repeat = post(&c, "/api/direct-download/apply", req).await;
    assert_eq!(repeat["system"]["applied"], false);
    assert_eq!(
        repeat["status"]["config"]["updatedAt"],
        result["status"]["config"]["updatedAt"]
    );
    post(
        &c,
        "/api/direct-download/apply",
        json!({"targets":["codex"],"mode":"skip-proxy","enableTorrent":false}),
    )
    .await;
    assert!(!read(&file(&initial, "codex")).contains("magnet:"));
    assert!(read(&file(&initial, "codex")).contains("--system-route"));
    assert!(read(&file(&initial, "claude-code")).contains("--bt-info"));
    let removed = post(
        &c,
        "/api/direct-download/remove",
        json!({"targets":TARGETS}),
    )
    .await;
    assert_eq!(removed["status"]["scriptInstalled"], false);
    for id in TARGETS {
        assert_eq!(read(&file(&initial, id)), original);
    }
}

#[tokio::test]
async fn direct_download_keeps_live_unselected_rules_and_migrates_legacy_backup() {
    let (_root, c) = fixture();
    let initial = get(&c, "/api/direct-download").await;
    let f = Paths::new(&c);
    let original = "\u{feff}个人规则\r\n";
    write(&f.dsh_rules, original);
    let result = post(
        &c,
        "/api/direct-download/apply",
        json!({"targets":["deepseek-harness","cline","antigravity"]}),
    )
    .await;
    let id = field(&result["system"], "backupId");
    let backup = c.data.join("backups").join(id).join("direct-download.json");
    let mut old = json_file(&backup);
    old["config"]["targets"]
        .as_object_mut()
        .unwrap()
        .remove("deepseek-harness");
    write(&backup, &old.to_string());
    let undo = configs::restore(&c, id).unwrap();
    assert_eq!(read(&f.dsh_rules), original);
    assert_eq!(c.db.get("directDownload").unwrap(), initial["config"]);
    assert!(!file(&initial, "cline").exists());
    configs::restore(&c, field(&undo, "backupId")).unwrap();
    assert_eq!(
        c.db.get("directDownload").unwrap(),
        result["status"]["config"]
    );
    let plugin = file(&initial, "antigravity")
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .join("plugin.json");
    assert_eq!(json_file(&plugin)["rules"], json!(["./rules/AGENTS.md"]));
    let other = plugin
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .join("other/rules/AGENTS.md");
    write(&other, "保留");
    let outside = file(&initial, "gemini-cli");
    write(
        &outside,
        &format!("用户规则\n{}", read(&file(&initial, "cline"))),
    );
    let one = post(
        &c,
        "/api/direct-download/remove",
        json!({"targets":["deepseek-harness","cline","antigravity"]}),
    )
    .await;
    assert_eq!(one["status"]["config"]["targets"]["gemini-cli"], true);
    assert_eq!(one["status"]["scriptInstalled"], true);
    assert!(
        !plugin.exists()
            && !file(&initial, "antigravity").exists()
            && !file(&initial, "cline").exists()
    );
    assert_eq!(read(&other), "保留");
    let two = post(
        &c,
        "/api/direct-download/remove",
        json!({"targets":["gemini-cli"],"removeScripts":false}),
    )
    .await;
    assert_eq!(two["status"]["config"]["enabled"], false);
    assert_eq!(read(&outside), "用户规则\n");
    let root = download::runtime(&c);
    write(&root.join("preserve.txt"), "保留");
    let last = post(
        &c,
        "/api/direct-download/remove",
        json!({"targets":["cline"]}),
    )
    .await;
    assert_eq!(last["status"]["scriptInstalled"], false);
    assert_eq!(fs::read_dir(root).unwrap().count(), 1);
    configs::restore(&c, field(&last["system"], "backupId")).unwrap();
    assert_eq!(
        get(&c, "/api/direct-download").await["scriptInstalled"],
        true
    );
}

#[tokio::test]
async fn preset_crud_preserves_download_and_image_flags_and_returns_undo() {
    let (_root, c) = fixture();
    let paths = Paths::new(&c);
    let old = "# 只保留我自己的规则\n";
    write(&paths.codex_prompt, old);
    post(
        &c,
        "/api/image-prompt/apply",
        json!({"targets":["codex","claude"],"apiKey":IMAGE_KEY}),
    )
    .await;
    let req = json!({"targets":["codex","claude-code"],"customInstructions":format!("下载备注 {IMAGE_KEY} Bearer fixture-private")});
    let preview = post(&c, "/api/direct-download/preview-diff", req.clone()).await;
    assert!(
        !preview.to_string().contains(IMAGE_KEY)
            && !preview.to_string().contains("fixture-private")
    );
    let applied = post(&c, "/api/direct-download/apply", req).await;
    assert!(!applied.to_string().contains(IMAGE_KEY));
    for (app, file) in [
        ("codex", &paths.codex_prompt),
        ("claude", &paths.claude_prompt),
    ] {
        let before = read(file);
        assert!(!before.contains(IMAGE_KEY) && !before.contains("fixture-private"));
        let preset = post(
            &c,
            "/api/extensions/prompts",
            json!({"appType":app,"name":"模板","content":"旧模板"}),
        )
        .await;
        let route = format!("/api/extensions/prompts/{}", field(&preset, "id"));
        handle(&c, "PUT", &route, json!({"content":"新模板\n"}))
            .await
            .unwrap();
        let result = post(&c, &format!("{route}/apply"), json!({})).await;
        let text = read(file);
        assert!(text.starts_with("新模板\n") && text.contains(configs::IMAGE_START));
        assert_eq!(
            download::BLOCK.read(&text).unwrap(),
            download::BLOCK.read(&before).unwrap()
        );
        assert_eq!(get(&c, "/api/extensions/prompts").await[0]["enabled"], true);
        let undo = configs::restore(&c, field(&result, "backupId")).unwrap();
        assert_eq!(read(file), before);
        assert_eq!(
            get(&c, "/api/extensions/prompts").await[0]["enabled"],
            false
        );
        configs::restore(&c, field(&undo, "backupId")).unwrap();
        assert_eq!(get(&c, "/api/extensions/prompts").await[0]["enabled"], true);
        assert_eq!(read(file), text);
        handle(&c, "DELETE", &route, json!({})).await.unwrap();
        assert!(array(&get(&c, "/api/extensions/prompts").await).is_empty());
    }
}

#[tokio::test]
async fn cc_read_only_wal_import_and_nested_skill_metadata() {
    use rusqlite::{Connection, params};
    let (_root, c) = fixture();
    assert_eq!(get(&c, "/api/cc-switch/detect").await["detected"], false);
    let dir = c.home.join(".cc-switch");
    fs::create_dir_all(&dir).unwrap();
    let source = Connection::open(dir.join("cc-switch.db")).unwrap();
    source.execute_batch("PRAGMA journal_mode=WAL; CREATE TABLE providers(id TEXT,app_type TEXT,name TEXT,settings_config TEXT);").unwrap();
    for (id, app, cfg) in [
        (
            "cc",
            "claude",
            json!({"env":{"ANTHROPIC_AUTH_TOKEN":"not-real-claude","ANTHROPIC_BASE_URL":"https://example.invalid","ANTHROPIC_DEFAULT_SONNET_MODEL":"sonnet-local"}}),
        ),
        (
            "grok",
            "grokbuild",
            json!({"baseUrl":"https://grok.invalid/v1","apiKey":"not-real-grok"}),
        ),
        (
            "gem",
            "gemini",
            json!({"env":"GEMINI_API_KEY=not-real-gemini\nGOOGLE_GEMINI_BASE_URL=https://gem.invalid/relay\nGEMINI_MODEL=gemini-4"}),
        ),
        (
            "code",
            "codex",
            json!({"config":"model = 'gpt-6.3-astra'\nmodel_provider = 'x'\n[model_providers.x]\nbase_url = 'https://example.invalid/v1'\n","auth":"{\"OPENAI_API_KEY\":\"not-real-codex\"}"}),
        ),
        ("bad", "codex", json!({})),
        ("ignore", "not-supported", json!({})),
    ] {
        source
            .execute(
                "INSERT INTO providers VALUES(?,?,?,?)",
                params![id, app, format!("测试 {id}"), cfg.to_string()],
            )
            .unwrap();
    }
    let fingerprint = || {
        let mut rows: Vec<_> = fs::read_dir(&dir)
            .unwrap()
            .map(|r| {
                let path = r.unwrap().path();
                let info = fs::metadata(&path).unwrap();
                (
                    path.clone(),
                    info.modified().unwrap(),
                    fs::read(&path).unwrap(),
                )
            })
            .collect();
        rows.sort_by_key(|r| r.0.clone());
        rows
    };
    let before = fingerprint();
    let found = get(&c, "/api/cc-switch/detect").await;
    assert_eq!(array(&found["providers"]).len(), 5);
    assert!(!found.to_string().contains("not-real-"));
    let result = post(
        &c,
        "/api/cc-switch/import",
        json!({"sourceIds":["cc","grok","gem","bad","code","missing"]}),
    )
    .await;
    assert_eq!(array(&result["imported"]).len(), 4);
    assert_eq!(array(&result["skipped"]).len(), 2);
    assert!(
        array(&result["imported"])
            .iter()
            .all(|p| p["isCurrent"] == false && p.get("apiKey").is_none())
    );
    for (app, key) in [
        ("claude", "not-real-claude"),
        ("gpt-native", "not-real-grok"),
        ("codex", "not-real-codex"),
        ("gemini", "not-real-gemini"),
    ] {
        let row = c.db.providers(Some(app)).unwrap();
        assert_eq!(row[0]["apiKey"], key);
        assert!(!result.to_string().contains(key));
        assert!(c.db.current(app).unwrap().is_none());
    }
    let repeat = post(&c, "/api/cc-switch/import", json!({"sourceIds":["cc"]})).await;
    assert_eq!(array(&repeat["skipped"]).len(), 1);
    assert_eq!(fingerprint(), before);
    assert_eq!(fs::read_dir(&c.home).unwrap().count(), 1);
    assert!(!fs::read_dir(&c.data).unwrap().any(|r| {
        r.unwrap()
            .file_name()
            .to_string_lossy()
            .starts_with("cc-import-")
    }));
    drop(source);
    write(
        &dir.join("skills/folder/nested/SKILL.md"),
        "\u{feff}---\r\nname: \"共享技能\"\r\ndescription: >\r\n  只读\r\n  说明\r\n---\r\n# 内容",
    );
    write(
        &c.home.join(".codex/skills/.system/built-in/SKILL.md"),
        "---\nname: 内置\ndescription: 测试\n---\n# 说明",
    );
    write(
        &c.home.join(".codex/skills/.git/ignored/SKILL.md"),
        "不要加载此文件",
    );
    let list = get(&c, "/api/extensions/skills").await;
    assert_eq!(array(&list).len(), 2);
    assert_eq!(list[0]["name"], "内置");
    assert_eq!(list[1]["name"], "共享技能");
    assert_eq!(list[1]["description"], "只读 说明");
    assert_eq!(list[1]["appTypes"], json!(["claude", "codex"]));
}

#[tokio::test]
async fn cc_duplicate_source_ids_camelcase_and_unknown_schema() {
    let (_root, c) = fixture();
    let file = c.home.join(".cc-switch/cc-switch.db");
    fs::create_dir_all(file.parent().unwrap()).unwrap();
    let db = rusqlite::Connection::open(&file).unwrap();
    db.execute_batch("CREATE TABLE providers(id TEXT,appType TEXT,name TEXT,baseUrl TEXT,apiKey TEXT);
        INSERT INTO providers VALUES ('same','claude-desktop','桌面','https://example.invalid','fake-one');
        INSERT INTO providers VALUES ('same','codex','代码','https://example.invalid/v1','fake-two');").unwrap();
    let list = get(&c, "/api/cc-switch/detect").await;
    assert_eq!(list["providers"][0]["sourceId"], "claude-desktop:same");
    assert_eq!(list["providers"][0]["appType"], "claude");
    let result = post(
        &c,
        "/api/cc-switch/import",
        json!({"sourceIds":["codex:same"]}),
    )
    .await;
    assert_eq!(array(&result["imported"]).len(), 1);
    assert_eq!(result["imported"][0]["appType"], "codex");
    assert!(c.db.providers(Some("claude")).unwrap().is_empty());
    db.execute_batch(
        "ALTER TABLE providers RENAME TO legacy; CREATE VIEW providers AS SELECT * FROM legacy;",
    )
    .unwrap();
    assert!(!array(&get(&c, "/api/cc-switch/detect").await["warnings"]).is_empty());
    assert!(
        handle(&c, "POST", "/api/cc-switch/import", json!({}))
            .await
            .is_err()
    );
}

#[tokio::test]
async fn direct_invalid_input_ambiguous_sections_and_no_writes() {
    let (_root, c) = fixture();
    let original = c.db.get("directDownload").unwrap();
    for patch in [
        json!({"targets":[]}),
        json!({"targets":["cursor"]}),
        json!({"targets":["codex","codex"]}),
        json!({"dnsServers":["invalid"]}),
        json!({"dnsServers":["::1","::1","::1","::1","::1"]}),
        json!({"interfaceName":"x\ny"}),
        json!({"connections":17}),
        json!({"connections":1.5}),
        json!({"retries":-1}),
        json!({"retries":21}),
        json!({"maxRate":"-1M"}),
        json!({"maxRate":"0.5"}),
        json!({"maxRate":"10P"}),
        json!({"mode":"auto"}),
        json!({"customInstructions":download::BLOCK.start}),
        json!({"customInstructions":"x".repeat(2001)}),
        json!({"scriptPath":"other.py"}),
    ] {
        let mut p = request();
        p.as_object_mut()
            .unwrap()
            .extend(patch.as_object().unwrap().clone());
        assert_eq!(
            handle(&c, "POST", "/api/direct-download/apply", p)
                .await
                .unwrap_err()
                .status,
            400
        );
    }
    for url in [
        "http://@127.0.0.1",
        "http://a:b@127.0.0.1",
        "file:///local",
        "http://",
        "http://127.0.0.1?token=private",
    ] {
        assert_eq!(
            handle(&c, "POST", "/api/direct-download/test", json!({"url":url}))
                .await
                .unwrap_err()
                .status,
            400
        );
    }
    let status = get(&c, "/api/direct-download").await;
    let codex = file(&status, "codex");
    for text in [
        download::BLOCK.start.to_string(),
        format!("{}\n{}", download::BLOCK.end, download::BLOCK.start),
        format!(
            "{}{}{}",
            download::BLOCK.start,
            download::BLOCK.start,
            download::BLOCK.end
        ),
    ] {
        write(&codex, &text);
        assert_eq!(
            handle(&c, "POST", "/api/direct-download/apply", request())
                .await
                .unwrap_err()
                .status,
            409
        );
        assert_eq!(read(&codex), text);
    }
    write(&codex, "保留");
    write(&file(&status, "windsurf"), &"x".repeat(11990));
    for route in [
        "/api/direct-download/apply",
        "/api/direct-download/preview-diff",
    ] {
        assert_eq!(
            handle(&c, "POST", route, request())
                .await
                .unwrap_err()
                .status,
            409
        );
    }
    assert_eq!(c.db.get("directDownload").unwrap(), original);
    assert!(c.db.backups(None).unwrap().is_empty() && !download::runtime(&c).exists());
}

#[test]
fn command_quotes_native_windows_and_posix_paths_and_uses_bypass_preference() {
    let (_root, c) = fixture();
    let sh = native::render("/opt/Tool's bin/phuket-dl", false).unwrap();
    assert!(sh.contains("exec '/opt/Tool'\\''s bin/phuket-dl' \"$@\""));
    assert!(native::render("x\nbad", false).is_err());
    assert!(native::render("phuket-dl.exe", true).is_err());
    assert!(native::render("C:\\bin\\..\\phuket-dl.exe", true).is_err());
    let win = native::render("C:\\a%b\\phuket-dl.exe", true).unwrap();
    assert!(win.contains("\"C:\\a%%b\\phuket-dl.exe\" %*"));
    let mut cfg = c.db.get("directDownload").unwrap();
    cfg["mode"] = json!("follow-bypass");
    assert_eq!(
        download::route_args(&download::effective(&c, &cfg).unwrap()),
        vec!["--system-route"]
    );
    c.db.set("directBypass",&json!({"enabled":true,"mode":"physical-nic","interfaceName":"Office $LAN","dnsServers":["192.0.2.1"]})).unwrap();
    let route = download::effective(&c, &cfg).unwrap();
    let ps = download::rule(&cfg, "C:\\Tools\\phuket-dl-native.cmd", &route, true).unwrap();
    assert!(ps.contains("--interface=\"Office \x60$LAN\" --dns 192.0.2.1"));
    let sh = download::rule(&cfg, "/tmp/$HOME/phuket-dl-native", &route, false).unwrap();
    assert!(
        sh.contains("\"/tmp/\\$HOME/phuket-dl-native\"")
            && sh.contains("--interface=\"Office \\$LAN\"")
    );
}

#[tokio::test]
async fn native_only_self_check_and_loopback_probe_without_reading_payload() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let (_root, mut c) = fixture();
    c.resources = c.resources.join("原生 下载器 100% & 试用");
    // 整库联调时复制刚构建的真实附件；分模块校验时另编译最小隔离协议夹具。
    let real = std::env::var("PHUKET_TEST_NATIVE_DL").as_deref() == Ok("1");
    if real {
        let exe = std::env::current_exe().unwrap();
        let built = exe.parent().unwrap().parent().unwrap().join(native::NAME);
        let dst = native::program(&c);
        fs::create_dir_all(dst.parent().unwrap()).unwrap();
        fs::copy(built, dst).unwrap();
    } else {
        mock_cli(&c);
    }
    let check = post(&c, "/api/direct-download/test", json!({})).await;
    assert_eq!(check["ok"], true, "{}", check["error"]);
    let version = check["runtimeVersion"].clone();
    assert!(version.is_string());
    if !real {
        assert_eq!(version, "2.0.7");
    }
    assert_eq!(check["scriptVersion"], check["runtimeVersion"]);
    assert!(array(&check["capabilities"]).iter().any(|s| s == "magnet"));
    assert_eq!(fs::read_dir(&c.home).unwrap().count(), 0);
    let request = json!({"targets":["codex"],"interfaceName":"不存在的网卡"});
    post(&c, "/api/direct-download/apply", request.clone()).await;
    // 额外从实际下发的启动器启动附件，验证空格、中文、百分号及特殊字符路径。
    #[cfg(windows)]
    let mut command = {
        use std::os::windows::process::CommandExt;
        let system = PathBuf::from(std::env::var_os("SystemRoot").unwrap()).join("System32");
        let mut cmd = std::process::Command::new(system.join("cmd.exe"));
        cmd.creation_flags(0x08000000)
            .args(["/d", "/v:off", "/c", native::LAUNCHER]);
        cmd
    };
    #[cfg(not(windows))]
    let mut command = std::process::Command::new(native::launcher(&c));
    let check = command
        .arg("--self-check")
        .current_dir(download::runtime(&c))
        .env_remove("HTTP_PROXY")
        .env_remove("PHUKET_SWITCH_HOME")
        .output()
        .unwrap();
    assert!(
        check.status.success(),
        "启动器未正确调用原生附件：{}",
        String::from_utf8_lossy(&check.stderr)
    );
    let launched = serde_json::from_slice::<Value>(&check.stdout).unwrap();
    assert_eq!(launched["version"], version);
    if real {
        assert_eq!(launched["runtime"], "rust");
    }
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
        .await
        .unwrap();
    let target = if real {
        "/file.bin?channel=stable&revision=7"
    } else {
        "/file.bin"
    };
    let url = format!("http://{}{target}", listener.local_addr().unwrap());
    let server = tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap();
        let mut data = Vec::new();
        while !data.ends_with(b"\r\n\r\n") && data.len() < 8192 {
            let mut buf = [0; 1024];
            let n = socket.read(&mut buf).await.unwrap();
            if n == 0 {
                break;
            }
            data.extend_from_slice(&buf[..n]);
        }
        socket
            .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 456\r\nConnection: close\r\n\r\n")
            .await
            .unwrap();
        String::from_utf8(data).unwrap()
    });
    let probe = post(&c, "/api/direct-download/test", json!({"url":url})).await;
    assert_eq!(probe["ok"], true, "{}", probe["error"]);
    assert_eq!(probe["probe"]["totalSize"], 456);
    assert_eq!(probe["probe"]["url"], url);
    // 非凭据查询随真实请求转发；原生下载器公开的最终地址仍须剔除查询串。
    assert_eq!(probe["probe"]["finalUrl"], url.split('?').next().unwrap());
    assert_eq!(probe["probe"]["route"]["systemRoute"], true);
    assert!(
        server
            .await
            .unwrap()
            .starts_with(&format!("HEAD {target} "))
    );
    let root = download::runtime(&c);
    assert!(!root.join("file.bin").exists());
    write(&root.join("direct_download.py"), "绝不可执行的旧版文件");
    fs::remove_file(native::program(&c)).unwrap();
    let missing = post(&c, "/api/direct-download/test", json!({})).await;
    assert_eq!(missing["ok"], false);
    assert!(missing["executable"].is_null());
    assert_eq!(
        get(&c, "/api/direct-download").await["runtime"]["available"],
        false
    );
    assert!(
        !array(&post(&c, "/api/direct-download/preview-diff", request.clone()).await["warnings"])
            .is_empty()
    );
    assert!(
        handle(&c, "POST", "/api/direct-download/apply", request)
            .await
            .is_err()
    );
}

#[tokio::test]
async fn legacy_scripts_unchanged_and_no_python_fallback_after_restore() {
    let (_root, c) = fixture();
    let paths = Paths::new(&c);
    let dir = download::runtime(&c);
    let old = dir.join("direct_download.py");
    let wrapper = dir.join(if cfg!(windows) {
        "phuket-dl.cmd"
    } else {
        "phuket-dl"
    });
    write(&old, "旧版文件一字不动");
    write(&wrapper, "旧启动器一字不动");
    let block = format!(
        "{}\r\n& \"C:\\Tools\\python.exe\" -u \"C:\\old\\direct_download.py\" --physical-nic -c 9 --retries 7 --json \"URL\"\r\n{}",
        download::BLOCK.start,
        download::BLOCK.end
    );
    let before = format!("保留原始注释\r\n{block}\r\n末行");
    write(&paths.codex_prompt, &before);
    write(&paths.claude_prompt, &before);
    assert_eq!(
        get(&c, "/api/direct-download").await["needsMigration"],
        true
    );
    let result = post(
        &c,
        "/api/direct-download/apply",
        json!({"targets":["codex"]}),
    )
    .await;
    assert!(read(&paths.codex_prompt).contains(native::LAUNCHER));
    assert!(!read(&paths.codex_prompt).contains("python"));
    assert_eq!(read(&paths.claude_prompt), before);
    assert_eq!(read(&old), "旧版文件一字不动");
    assert_eq!(read(&wrapper), "旧启动器一字不动");
    assert!(!array(&result["status"]["warnings"]).is_empty());
    let id = field(&result["system"], "backupId");
    let restored = configs::restore(&c, id).unwrap();
    assert!(!array(&restored["warnings"]).is_empty());
    let text = read(&paths.codex_prompt);
    assert!(text.starts_with("保留原始注释\r\n") && text.ends_with("\r\n末行"));
    assert!(text.contains("--physical-nic -c 9 --retries 7") && text.contains(native::LAUNCHER));
    assert!(!text.contains("direct_download.py"));
    assert_eq!(read(&native::launcher(&c)), native::content(&c).unwrap());
    post(
        &c,
        "/api/direct-download/remove",
        json!({"targets":["codex","claude-code"]}),
    )
    .await;
    assert!(!native::launcher(&c).exists() && native::program(&c).exists());
    assert_eq!(read(&old), "旧版文件一字不动");
    assert_eq!(read(&wrapper), "旧启动器一字不动");
    assert!(configs::commit_files(&c, "codex", "越界保护", vec![(old.clone(), None)]).is_err());
}

#[tokio::test]
async fn manual_launcher_edits_and_large_binaries_are_not_deployed_or_deleted() {
    let (_root, c) = fixture();
    let binary = native::program(&c);
    fs::OpenOptions::new()
        .write(true)
        .open(&binary)
        .unwrap()
        .set_len(100 * 1024 * 1024)
        .unwrap();
    let request = json!({"targets":["codex"]});
    let diff = post(&c, "/api/direct-download/preview-diff", request.clone()).await;
    assert_eq!(array(&diff["files"]).len(), 2);
    assert!(diff.to_string().len() < 30000);
    let result = post(&c, "/api/direct-download/apply", request.clone()).await;
    let dir = c
        .data
        .join("backups")
        .join(field(&result["system"], "backupId"));
    assert!(
        fs::read_dir(dir)
            .unwrap()
            .all(|r| r.unwrap().metadata().unwrap().len() < 30000)
    );
    let launcher = native::launcher(&c);
    write(&launcher, "用户修改的同名启动器");
    assert_eq!(
        handle(&c, "POST", "/api/direct-download/apply", request.clone())
            .await
            .unwrap_err()
            .status,
        409
    );
    let removed = post(&c, "/api/direct-download/remove", request).await;
    assert!(!array(&removed["system"]["warnings"]).is_empty());
    assert_eq!(read(&launcher), "用户修改的同名启动器");
    assert_eq!(fs::metadata(binary).unwrap().len(), 100 * 1024 * 1024);
}

#[tokio::test]
async fn previous_download_manifest_never_restores_or_deletes_legacy_runtime() {
    let (_root, c) = fixture();
    let uid = "legacy-rollback";
    let dir = c.data.join("backups").join(uid);
    let root = download::runtime(&c);
    let script = root.join("direct_download.py");
    let launcher = root.join(if cfg!(windows) {
        "phuket-dl.cmd"
    } else {
        "phuket-dl"
    });
    let file = Paths::new(&c).codex_prompt;
    write(&script, "旧版用户文件");
    write(&launcher, "旧版启动器仍归旧版管理");
    write(&file, "现有文本");
    let paths = json!([script, launcher, file]);
    c.db.add_backup(&json!({"id":uid,"appType":"codex","createdAt":crate::now(),"reason":"旧版快照","files":paths})).unwrap();
    write(&dir.join("manifest.json"),&json!([{"path":script,"existed":true},{"path":launcher,"existed":false},{"path":file,"existed":true}]).to_string());
    write(&dir.join("0.original"), "不应恢复");
    write(&dir.join("2.original"), "用户旧规则");
    write(
        &dir.join("direct-download.json"),
        &json!({"config":c.db.get("directDownload").unwrap()}).to_string(),
    );
    let system = configs::restore(&c, uid).unwrap();
    assert_eq!(read(&script), "旧版用户文件");
    assert_eq!(read(&launcher), "旧版启动器仍归旧版管理");
    assert_eq!(read(&file), "用户旧规则");
    assert_eq!(system["changedPaths"], json!([file]));
    assert!(system["warnings"].to_string().contains("旧版下载工具"));
}

#[tokio::test]
#[ignore = "需完整的路由、云端和代理模块；仅使用隔离目录和本机回环模拟服务"]
async fn real_native_image_flow_reuses_key_and_resumes_loopback_proxy() {
    use axum::{
        Json, Router,
        http::{Method, Uri},
        response::IntoResponse,
    };
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };
    let (_root, mut c) = fixture();
    let issued = Arc::new(AtomicUsize::new(0));
    let counter = issued.clone();
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
        .await
        .unwrap();
    c.base_url = format!("http://{}", listener.local_addr().unwrap());
    let upstream=Router::new().fallback(move |method:Method,uri:Uri|{
        let issued=counter.clone();
        async move{
            let data=match (method,uri.path()){
                (Method::GET,"/api/v1/model-plaza")=>json!({"groups":[{"id":32,"platform":"openai","name":"生图-image","status":"active","models":[{"name":"gpt-image-2"}]}]}),
                (Method::GET,"/api/v1/groups/available")=>json!([{"id":32,"platform":"openai","name":"生图-image","status":"active"}]),
                (Method::GET,"/api/v1/groups/rates")=>json!({"rates":[]}),
                (Method::GET,"/api/v1/keys") if issued.load(Ordering::Relaxed)==0=>json!({"items":[],"total":0}),
                (Method::POST,"/api/v1/keys")=>{
                    issued.fetch_add(1,Ordering::Relaxed);
                    json!({"item":{"id":43,"group_id":32,"user_id":8,"status":"active","name":"模拟生图分组"},"key":IMAGE_KEY})
                }
                (Method::GET,"/api/v1/keys")=>json!({"items":[{"id":43,"group_id":32,"user_id":8,"status":"active","name":"模拟生图分组","key":IMAGE_KEY}],"total":1}),
                _=>return axum::http::StatusCode::NOT_FOUND.into_response(),
            };
            Json(json!({"code":0,"data":data})).into_response()
        }
    });
    let service = tokio::spawn(async move {
        axum::serve(listener, upstream).await.unwrap();
    });
    c.db.set(
        "phuketSession",
        &json!({"token":"simulated-user-login","account":{"id":8,"allowed_groups":null}}),
    )
    .unwrap();
    let p=c.db.create_provider(&json!({"appType":"codex","protocol":"openai-responses","name":"对话","model":"gpt-6.3-astra",
        "apiKey":"local-chat-credential","baseUrl":format!("{}/v1",c.base_url)})).unwrap();
    c.db.set_current("codex", field(&p, "id")).unwrap();
    let port = std::net::TcpListener::bind(("127.0.0.1", 0))
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let mut settings = c.db.get("proxySettings").unwrap();
    settings["port"] = json!(port);
    c.db.set("proxySettings", &settings).unwrap();
    let f = Paths::new(&c);
    let login = r#"{"auth_mode":"chatgpt","tokens":{"access_token":"login-fixture"}}"#;
    write(&f.auth, login);
    let req = json!({"codexNative":true,"targets":["claude"]});
    let first = c
        .call("POST", "/api/image-prompt/apply", req.clone())
        .await
        .unwrap();
    assert_eq!(first["status"]["codexNative"]["ready"], true);
    assert_eq!(first["status"]["config"]["keyId"], 43);
    assert_eq!(
        first["status"]["codexNative"]["proxyBaseUrl"],
        format!("http://127.0.0.1:{port}/v1")
    );
    assert_eq!(issued.load(Ordering::Relaxed), 1);
    let undo = c.db.get("proxyOriginalConfigs").unwrap()["codex"]["backupId"].clone();
    assert!(undo.is_string());
    assert_eq!(read(&f.auth), login);
    assert_eq!(first["system"]["backupId"], undo);
    for value in [
        first.to_string(),
        read(&f.claude_prompt),
        read(&f.codex),
        read(&f.catalog),
    ] {
        assert!(!value.contains(IMAGE_KEY) && !value.contains("local-chat-credential"));
    }
    c.call("POST", "/api/proxy/stop", json!({})).await.unwrap();
    let resumed = c
        .call("POST", "/api/image-prompt/apply", req)
        .await
        .unwrap();
    assert_eq!(resumed["status"]["codexNative"]["ready"], true);
    assert_eq!(issued.load(Ordering::Relaxed), 1);
    assert_eq!(
        c.db.get("proxyOriginalConfigs").unwrap()["codex"]["backupId"],
        undo
    );
    let off = c
        .call(
            "POST",
            "/api/image-prompt/remove",
            json!({"removeCodexNative":true,"targets":["claude"]}),
        )
        .await
        .unwrap();
    assert_eq!(off["status"]["codexNative"]["enabled"], false);
    assert_eq!(off["status"]["codexNative"]["configuredInCodex"], false);
    assert_eq!(off["proxy"]["takeover"]["codex"], true);
    let direct = c
        .call(
            "POST",
            "/api/proxy/takeover",
            json!({"appType":"codex","enable":false}),
        )
        .await
        .unwrap();
    assert_eq!(direct["proxy"]["takeover"]["codex"], false);
    assert_eq!(read(&f.auth), login);
    c.close().await;
    service.abort();
}

#[tokio::test]
async fn preset_restore_tracks_both_clients_and_does_not_reenable_modified_text() {
    let (_root, c) = fixture();
    let f = Paths::new(&c);
    let endpoint = "/api/extensions/prompts";
    let active = |app: &str| {
        c.db.prompts()
            .unwrap()
            .into_iter()
            .filter(|v| v["appType"] == app && v["enabled"] == true)
            .map(|v| v["id"].clone())
            .collect::<Vec<_>>()
    };
    let apply = |v: &Value| format!("{endpoint}/{}/apply", field(v, "id"));
    let other = post(
        &c,
        endpoint,
        json!({"appType":"claude","name":"独立","content":"保持启用"}),
    )
    .await;
    post(&c, &apply(&other), json!({})).await;
    let a = post(
        &c,
        endpoint,
        json!({"appType":"codex","name":"甲","content":"甲正文"}),
    )
    .await;
    let b = post(
        &c,
        endpoint,
        json!({"appType":"codex","name":"乙","content":"乙正文"}),
    )
    .await;
    let first = post(&c, &apply(&a), json!({})).await;
    let second = post(&c, &apply(&b), json!({})).await;
    let original = field(&second, "backupId");
    let entry = c.db.backups(Some(original)).unwrap().remove(0);
    assert!(entry["reason"].as_str().unwrap().ends_with("前 · 甲"));
    assert!(!entry.to_string().contains("正文"));
    assert_eq!(active("codex"), vec![b["id"].clone()]);
    let undo = configs::restore(&c, original).unwrap();
    assert_eq!(read(&f.codex_prompt), "甲正文");
    assert_eq!(active("codex"), vec![a["id"].clone()]);
    assert_eq!(active("claude"), vec![other["id"].clone()]);
    assert!(
        !configs::restore_preview(&c, original)
            .unwrap()
            .to_string()
            .contains("甲正文")
    );
    configs::restore(&c, field(&undo, "backupId")).unwrap();
    assert_eq!(active("codex"), vec![b["id"].clone()]);
    assert_eq!(read(&f.codex_prompt), "乙正文");
    let sidecar = c.data.join("backups").join(original).join("workbench.json");
    assert!(!read(&sidecar).contains("甲正文"));
    let duplicate = post(
        &c,
        endpoint,
        json!({"appType":"codex","name":"同文稿","content":"甲正文"}),
    )
    .await;
    configs::restore(&c, original).unwrap();
    assert_eq!(active("codex"), vec![a["id"].clone()]);
    // 旧格式没有预设编号。同文稿有歧义时取消勾选，唯一匹配则恢复勾选。
    fs::remove_file(sidecar).unwrap();
    configs::restore(&c, original).unwrap();
    assert!(active("codex").is_empty());
    c.db.delete_prompt(field(&duplicate, "id")).unwrap();
    configs::restore(&c, original).unwrap();
    assert_eq!(active("codex"), vec![a["id"].clone()]);
    c.db.update_prompt(field(&a, "id"), &json!({"content":"已改稿"}))
        .unwrap();
    post(&c, &apply(&b), json!({})).await;
    configs::restore(&c, original).unwrap();
    assert_eq!(read(&f.codex_prompt), "甲正文");
    assert!(active("codex").is_empty());
    assert_eq!(c.db.prompt(field(&a, "id")).unwrap()["content"], "已改稿");
    configs::restore(&c, field(&first, "backupId")).unwrap();
    assert!(!f.codex_prompt.exists());
    assert!(active("codex").is_empty());
    assert_eq!(active("claude"), vec![other["id"].clone()]);
}

#[tokio::test]
async fn b4a_download_config_preserves_local_command_and_removes_only_credentials() {
    let (dir, _) = fixture();
    let mut c = Core::isolated(&dir.path().join("中文 用户 100%")).unwrap();
    c.base_url = "http://127.0.0.1:1".into();
    let binary = native::program(&c);
    fs::create_dir_all(binary.parent().unwrap()).unwrap();
    if std::env::var("PHUKET_TEST_NATIVE_DL").as_deref() == Ok("1") {
        let exe = std::env::current_exe().unwrap();
        fs::copy(
            exe.parent().unwrap().parent().unwrap().join(native::NAME),
            &binary,
        )
        .unwrap();
    } else {
        write(&binary, "仅供生成配置的隔离附件");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&binary, fs::Permissions::from_mode(0o700)).unwrap();
        }
    }
    let launcher = native::launcher(&c);
    let command = native::command(native::shell_path(&launcher).unwrap(), cfg!(windows)).unwrap();
    let link = "https://example.invalid/files?q=manual&revision=7";
    let marker = crate::id().replace('-', "");
    let req = json!({"targets":["codex"],"mode":"skip-proxy",
        "customInstructions":format!("核对 {link}\nAuthorization: Bearer {marker}")});
    let preview = post(&c, "/api/direct-download/preview-diff", req.clone()).await;
    assert!(field(&preview, "previewMarkdown").contains(&command));
    assert!(field(&preview, "previewMarkdown").contains(link));
    assert!(!preview.to_string().contains(&marker));
    let applied = post(&c, "/api/direct-download/apply", req).await;
    let stored = read(&Paths::new(&c).codex_prompt);
    assert!(stored.contains(&command) && stored.contains(link) && !stored.contains(&marker));
    assert!(field(&applied["status"], "previewMarkdown").contains(&command));
    assert!(read(&launcher) == native::content(&c).unwrap());
    assert!(!crate::Error::bad(&command).message.contains("中文 用户"));
}

#[tokio::test]
async fn b4a_mcp_preserves_command_arguments_and_safe_queries_without_revealing_credentials() {
    let (_root, c) = fixture();
    let path = r"C:\Users\中文 用户\bin\本机工具.exe";
    let config = "/Users/中文 用户/本地配置.json";
    let url = "http://127.0.0.1:1/mcp?lang=zh-CN&transport=stream";
    let marker = crate::id().replace('-', "");
    let mut req = json!({"name":"本地测试","target":"codex","transport":{"type":"stdio",
        "command":path,"args":["--config",config,"--token",marker],"env":{"WORK":config}}});
    let item = post(&c, "/api/extensions/mcp", req.clone()).await;
    assert_eq!(item["transport"]["command"], path);
    assert_eq!(item["transport"]["args"][1], config);
    assert_eq!(item["transport"]["env"]["WORK"], config);
    assert_eq!(item["transport"]["args"][3], "[REDACTED]");
    assert!(!item.to_string().contains(&marker));
    req["transport"] = item["transport"].clone();
    post(&c, "/api/extensions/mcp", req).await;
    assert!(read(&Paths::new(&c).codex).contains(&marker));
    let mut net =
        json!({"name":"本地网络","target":"claude","transport":{"type":"http","url":url}});
    let item = post(&c, "/api/extensions/mcp", net.clone()).await;
    assert_eq!(item["transport"]["url"], url);
    for key in [
        "api_key",
        "access_token",
        "%74oken",
        "signature",
        "X-Amz-Credential",
    ] {
        net["transport"]["url"] = json!(format!("{url}&{key}={marker}"));
        let item = post(&c, "/api/extensions/mcp", net.clone()).await;
        assert_eq!(item["transport"]["url"], "[REDACTED]");
        assert!(
            !get(&c, "/api/extensions/mcp")
                .await
                .to_string()
                .contains(&marker)
        );
        assert!(
            native_dl::test(&c, &json!({"url":net["transport"]["url"]}))
                .await
                .is_err()
        );
    }
}
