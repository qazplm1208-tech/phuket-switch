use super::*;
use std::fs;

fn fixture() -> (tempfile::TempDir, Core) {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    let parent = if dir.ends_with("native") {
        dir.parent().unwrap().join(".desktop/native")
    } else {
        dir.to_path_buf()
    };
    fs::create_dir_all(&parent).unwrap();
    let root = tempfile::Builder::new()
        .prefix("qa-configs-")
        .tempdir_in(parent)
        .unwrap();
    let core = Core::isolated(root.path()).unwrap();
    (root, core)
}

#[test]
fn empty_live_is_read_only() {
    let (_root, core) = fixture();
    let states = live(&core).unwrap();
    assert_eq!(states.as_array().unwrap().len(), 6);
    assert!(
        states
            .as_array()
            .unwrap()
            .iter()
            .all(|s| s["detected"] == false && s["warnings"] == json!([]))
    );
    assert_eq!(std::fs::read_dir(&core.home).unwrap().count(), 0);
}

const KEY: &str = "fixture-not-a-real-credential";
const ROOT: &str = "http://127.0.0.1:15722";
const LOGIN: &str =
    r#"{"auth_mode":"chatgpt","tokens":{"access_token":"private-session","account_id":"team"}}"#;
fn write(file: &Path, content: &str) {
    fs::create_dir_all(file.parent().unwrap()).unwrap();
    fs::write(file, content).unwrap();
}
fn read(file: &Path) -> String {
    fs::read_to_string(file).unwrap()
}
fn doc(file: &Path) -> Value {
    serde_json::from_str(&read(file)).unwrap()
}
fn provider(c: &Core, app: &str, extra: Value) -> Value {
    let mut value = json!({"appType":app,"baseUrl":"https://example.invalid/v1","protocol":crate::protocol_for(app),
        "name":"测试供应商","model":"gpt-6-astra","apiKey":KEY});
    value
        .as_object_mut()
        .unwrap()
        .extend(extra.as_object().unwrap().clone());
    let row = c.db.create_provider(&value).unwrap();
    c.db.set_current(app, str_field(&row, "id")).unwrap()
}
fn observed(c: &Core, app: &str) -> Value {
    live(c)
        .unwrap()
        .as_array()
        .unwrap()
        .iter()
        .find(|v| v["appType"] == app)
        .unwrap()
        .clone()
}
fn backup(r: &Value) -> &str {
    r["backupId"].as_str().unwrap()
}
fn enable(c: &Core, p: &Value) -> Value {
    let _lock = c.configs.0.lock();
    apply_locked(c, p, &json!({"proxyRoot":ROOT,"takeover":"enable"}), true).unwrap()
}
fn entry<'a>(catalog: &'a Value, model: &str) -> &'a Value {
    catalog["models"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["slug"] == model)
        .unwrap()
}

#[test]
fn codex_surgical_preserves_bytes_preview_undo_and_redo() {
    let (_root, c) = fixture();
    let f = Paths::new(&c);
    let p = provider(
        &c,
        "codex",
        json!({"codexFastConfig":{"speedMode":"fast","strategy":"hybrid",
        "fastModelMap":{"gpt-6-astra":"gpt-6-astra-fast"},"reasoningEffort":"xhigh"}}),
    );
    let rest = "[mcp_servers.node]\r\ncommand = \"node\"  # 原样保留\r\nargs = [\r\n \"--version\", # 数组\r\n]\r\n[marketplaces.\"custom.shop\"]\r\nsource='store'\r\n";
    let prefix = "\u{feff}model_reasoning_effort  = \"medium\"  # 由 Codex 管理\r\n";
    let original = format!(
        "{prefix}model = \"old\" # 行尾\r\nservice_tier = \"flex\"\r\ndoc = \"\"\"keep\r\n[not.a.section]\r\nmodel = fake\r\n\"\"\"\r\n[model_providers.custom]\r\nexperimental_bearer_token = 'private-old'\r\n{rest}"
    );
    write(&f.codex, &original);
    let template = f.catalog.with_file_name("cc-switch-model-catalog.json");
    let old = r#"{"version":4,"models":[{"slug":"gpt-6-astra","extension":true}]}"#;
    write(&template, old);
    let diff = preview(&c, &p).unwrap();
    assert_eq!(diff["files"].as_array().unwrap().len(), 3);
    assert!(diff["files"][1]["before"].is_null());
    assert!(!diff.to_string().contains("private-old") && !diff.to_string().contains(KEY));
    assert_eq!(read(&f.codex), original);
    assert!(c.db.backups(None).unwrap().is_empty());
    let applied = apply(&c, &p, &json!({})).unwrap();
    assert_eq!(applied["changedPaths"], json!([f.codex, f.catalog, f.auth]));
    let text = read(&f.codex);
    assert!(
        text.starts_with(prefix)
            && text.ends_with(rest)
            && text.contains("model = \"gpt-6-astra-fast\" # 行尾")
    );
    assert!(text.contains("[not.a.section]\r\nmodel = fake"));
    let config = toml::parse(&text).unwrap();
    assert_eq!(config["service_tier"], "fast");
    assert_eq!(
        config["model_providers"]["custom"],
        json!({"name":"测试供应商","base_url":"https://example.invalid/v1",
        "wire_api":"responses","requires_openai_auth":false,"experimental_bearer_token":KEY})
    );
    assert_eq!(doc(&f.auth)["OPENAI_API_KEY"], KEY);
    assert_eq!(read(&template), old);
    let models = doc(&f.catalog);
    assert_eq!(models["models"][0]["slug"], "gpt-6-astra");
    assert!(models["models"][0].get("extension").is_none());
    assert_eq!(apply(&c, &p, &json!({})).unwrap()["applied"], false);
    let restored = restore(&c, backup(&applied)).unwrap();
    assert_eq!(read(&f.codex), original);
    assert!(!f.auth.exists() && !f.catalog.exists());
    restore(&c, backup(&restored)).unwrap();
    assert_eq!(read(&f.codex), text);
    assert!(!json!(c.db.backups(None).unwrap()).to_string().contains(KEY));
}

#[test]
fn toml_dotted_inline_multiline_and_neighbours() {
    let content = "# 首行\nmodel_providers.custom.name='旧'\nmodel_providers.other.name='保留'\nmodel='old'\n[tools]\ncommand='cmd'\n";
    let replaced = toml::subtree(
        content,
        &["model_providers", "custom"],
        Some(&json!({"name":"新","http_headers":{"X-Z":"v"}})),
    )
    .unwrap();
    assert!(replaced.contains("model_providers.other.name='保留'\nmodel='old'\n"));
    let inline = "model_providers = { other = { value = 3 }, custom = { name = 'before' } }\nfeatures = { my_flag = true }\n";
    let out = toml::subtree(
        inline,
        &["model_providers", "custom"],
        Some(&json!({"name":"替换"})),
    )
    .unwrap();
    let out = toml::update(&out, &["features"], &json!({"image_generation":true})).unwrap();
    let cfg = toml::parse(&out).unwrap();
    assert_eq!(cfg["model_providers"]["other"]["value"], 3);
    assert_eq!(cfg["features"]["my_flag"], true);
    let input = "a='''第一行\n[x.y]\n最后一行'''\n[[plugins]]\nenv = { API_KEY = 'private' }\n";
    let safe = toml::redact(input).unwrap();
    assert!(!safe.contains("private") && safe.contains("[x.y]"));
}

#[test]
fn context_catalog_fast_and_reasoning_contract() {
    let (_root, c) = fixture();
    let f = Paths::new(&c);
    let p = provider(
        &c,
        "codex",
        json!({"model":"gpt-6.3-astra","availableModels":["gpt-6.2-astra","gpt-5.5","gpt-image-2","deepseek-v4"]}),
    );
    write(
        &f.catalog,
        r#"{"version":4,"models":[{"slug":"gpt-6.2-astra","supported_reasoning_levels":[{"effort":"ultra","description":"自定义"}],"input_modalities":["text","image","video"]},{"slug":"deepseek-v4","default_service_tier":"flex"}]}"#,
    );
    apply(&c, &p, &json!({})).unwrap();
    let models = doc(&f.catalog);
    assert_eq!(entry(&models, "gpt-6.3-astra")["context_window"], 1_050_000);
    let older = entry(&models, "gpt-6.2-astra");
    assert_eq!(older["input_modalities"], json!(["text", "image", "audio"]));
    assert_eq!(
        older["supported_reasoning_levels"][5]["description"],
        "自定义"
    );
    assert_eq!(
        older["supported_reasoning_levels"][6]["effort"],
        "persistent"
    );
    assert_eq!(
        entry(&models, "gpt-5.5")["supported_reasoning_levels"]
            .as_array()
            .unwrap()
            .len(),
        3
    );
    assert_eq!(
        entry(&models, "deepseek-v4")["default_service_tier"],
        "flex"
    );
    assert_eq!(
        older["additional_speed_tiers"],
        json!(["fast", "ultrafast"])
    );
    let mut fast = c.db.get("fastMode").unwrap();
    fast["codexContextWindow"] = json!(500_000);
    fast["codexAutoCompactTokenLimit"] = json!(500_000);
    assert_eq!(
        apply(&c, &p, &json!({"fast":fast})).unwrap_err().status,
        400
    );
    fast["codexAutoCompactTokenLimit"] = json!(450_000);
    c.db.set("fastMode", &fast).unwrap();
    apply(&c, &p, &json!({})).unwrap();
    let models = doc(&f.catalog);
    assert_eq!(
        entry(&models, "gpt-6.2-astra")["max_context_window"],
        500_000
    );
    assert_eq!(
        entry(&models, "gpt-6.3-astra")["max_context_window"],
        1_050_000
    );
    assert_eq!(entry(&models, "gpt-image-2")["context_window"], 272_000);
    let diff = preview(&c, &p).unwrap();
    assert!(
        diff["files"][0]["after"]
            .as_str()
            .unwrap()
            .contains("model_auto_compact_token_limit = 450000")
    );
    assert!(
        diff["files"][1]["after"]
            .as_str()
            .unwrap()
            .contains("\"auto_compact_token_limit\": 450000")
    );
    apply(&c, &p, &json!({"fast":{"speedMode":"standard"}})).unwrap();
    let out = toml::parse(&read(&f.codex)).unwrap();
    assert!(
        out.get("model_context_window").is_none()
            && out.get("model_auto_compact_token_limit").is_none()
    );
    assert_eq!(out["service_tier"], "default");
}

#[test]
fn dedicated_groups_and_routes_require_explicit_catalog_sync() {
    let (_root, c) = fixture();
    let f = Paths::new(&c);
    let p = provider(&c, "codex", json!({"model":"gpt-6.2-sol"}));
    let mut fast = c.db.get("fastMode").unwrap();
    fast["speedMode"] = json!("ultrafast");
    assert!(
        apply(&c, &p, &json!({"fast":fast}))
            .unwrap_err()
            .message
            .contains("Pro500")
    );
    assert!(!f.codex.exists());
    let ultra = provider(
        &c,
        "gpt-native",
        json!({"model":"gpt-6.3-astra","phuketGroupId":153,"baseUrl":"https://dedicated.invalid","apiKey":"dedicated-credential"}),
    );
    let astra = provider(
        &c,
        "gpt-native",
        json!({"model":"gpt-6.3-astra","phuketGroupId":155,"availableModels":["gpt-5.5","gpt-6.2-astra"]}),
    );
    fast["routeAstraToOnlyAstra"] = json!(true);
    c.db.set("fastMode", &fast).unwrap();
    apply(&c, &p, &json!({})).unwrap();
    assert_eq!(doc(&f.auth)["OPENAI_API_KEY"], "dedicated-credential");
    assert_eq!(
        toml::parse(&read(&f.codex)).unwrap()["model"],
        ultra["model"]
    );
    assert!(
        !preview(&c, &p)
            .unwrap()
            .to_string()
            .contains("dedicated-credential")
    );
    let rules = json!([{"enabled":true,"sourceClient":"codex","sourceModel":"claude-routed"},
        {"enabled":false,"sourceClient":"codex","sourceModel":"disabled"},{"enabled":true,"sourceClient":"codex","sourceModel":"*"}]);
    c.db.set("modelRoutes", &rules).unwrap();
    assert_eq!(catalog(&c, true).unwrap_err().status, 409);
    enable(&c, &p);
    let models = doc(&f.catalog);
    let menu: Vec<_> = models["models"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| str_field(e, "slug"))
        .collect();
    assert_eq!(
        menu,
        [
            "gpt-6.3-astra",
            "gpt-6.3-astra--fast",
            "gpt-6.3-astra--ultrafast",
            "gpt-6.2-astra",
            "gpt-6.2-astra--fast",
            "gpt-6.2-sol",
            "gpt-6.2-sol--fast"
        ]
    );
    let auth = read(&f.auth);
    let before = read(&f.codex);
    catalog(&c, true).unwrap();
    let models = doc(&f.catalog);
    let routed = entry(&models, "claude-routed");
    assert_eq!(routed["priority"], 1000);
    assert_eq!(routed["context_window"], 200000);
    assert_eq!(
        c.db.get("codexCatalogRouteSlugs").unwrap(),
        json!(["claude-routed"])
    );
    let count = c.db.backups(None).unwrap().len();
    let aid = str_field(&astra, "id");
    c.db.update_provider(aid, &json!({"availableModels":["gpt-6.4-astra"]}))
        .unwrap();
    assert_eq!(
        refresh_catalog(&c, &[aid.to_owned()]).unwrap()["applied"],
        true
    );
    assert_eq!(c.db.backups(None).unwrap().len(), count);
    assert!(read(&f.catalog).contains("gpt-6.4-astra"));
    assert_eq!(read(&f.auth), auth);
    assert_eq!(read(&f.codex), before);
    c.db.set("modelRoutes", &json!([])).unwrap();
    catalog(&c, false).unwrap();
    assert!(!read(&f.catalog).contains("claude-routed"));
}

#[test]
fn protect_official_keep_auth_and_restore_only_controlled_scalars() {
    let (_root, c) = fixture();
    let f = Paths::new(&c);
    let p = provider(&c, "codex", json!({}));
    write(&f.auth, LOGIN);
    write(
        &f.codex,
        "# 保留\nmodel='official'\nmodel_context_window=200000\n[projects.special]\ntrust_level='trusted'\n",
    );
    assert!(is_official(&c));
    assert_eq!(observed(&c, "codex")["codexOfficial"], true);
    assert_eq!(
        preview(&c, &p).unwrap()["files"].as_array().unwrap().len(),
        2
    );
    apply(&c, &p, &json!({})).unwrap();
    enable(&c, &p);
    assert!(!is_official(&c));
    assert_eq!(read(&f.auth), LOGIN);
    assert_eq!(observed(&c, "codex")["providerId"], p["id"]);
    switch_official(&c).unwrap();
    let text = read(&f.codex);
    let config = toml::parse(&text).unwrap();
    assert_eq!(config["model"], "official");
    assert_eq!(config["model_context_window"], 200000);
    assert!(config.get("model_catalog_json").is_none() && config.get("model_provider").is_none());
    assert!(text.contains("# 保留") && text.contains("[projects.special]"));
    assert!(is_official(&c));
    assert_eq!(read(&f.auth), LOGIN);
    assert_eq!(c.db.get("proxyTakeover").unwrap()["codex"], false);
    assert_eq!(c.db.get("codexResumeProxy").unwrap(), true);
    assert_eq!(c.db.current("codex").unwrap().unwrap()["id"], p["id"]);
    assert!(
        c.db.backups(None)
            .unwrap()
            .iter()
            .all(|b| !b["files"].to_string().contains("auth.json"))
    );
}

#[test]
fn reject_foreign_auth_unsafe_official_endpoints_and_stale_state() {
    let (_root, c) = fixture();
    let f = Paths::new(&c);
    for sample in [
        "cli_auth_credentials_store='keyring'",
        "forced_login_method='api'",
        "openai_base_url='https://api.openai.com:999/v1'",
        "chatgpt_base_url='https://chatgpt.com.other.invalid/backend-api'",
        "[features]\nchatgpt_account_switching=true",
        "openai_base_url='https://user@api.openai.com/v1'",
        "openai_base_url='https://api.openai.com/v1?token=test'",
        "[model_providers.openai]\nname='override'",
        "profile='x'\n[profiles.x]\nmodel_provider='custom'",
        "profile='x'\n[profiles.x.model_providers.openai]\nname='custom'",
    ] {
        write(&f.codex, sample);
        assert!(check_official(&c).is_err());
        assert!(use_official_account(&c, None, LOGIN, Some(sample)).is_err());
        assert_eq!(read(&f.codex), sample);
        assert!(!f.auth.exists());
    }
    let workspace = "forced_chatgpt_workspace_id='different'";
    write(&f.codex, workspace);
    assert!(
        use_official_account(&c, None, LOGIN, Some(workspace))
            .unwrap_err()
            .message
            .contains("工作区")
    );
    write(&f.codex, "");
    let foreign = r#"{"OPENAI_API_KEY":"other-key"}"#;
    write(&f.auth, foreign);
    assert!(use_official_account(&c, None, LOGIN, Some("")).is_err());
    assert!(use_official_account(&c, Some(foreign), LOGIN, Some("")).is_err());
    assert_eq!(read(&f.auth), foreign);
    let p = provider(&c, "codex", json!({}));
    let initial = apply(&c, &p, &json!({})).unwrap();
    let result =
        use_official_account(&c, Some(&read(&f.auth)), LOGIN, Some(&read(&f.codex))).unwrap();
    assert_eq!(read(&f.auth), LOGIN);
    assert!(
        !c.db.backups(Some(backup(&result))).unwrap()[0]["files"]
            .to_string()
            .contains("auth.json")
    );
    assert!(
        restore(&c, backup(&initial))
            .unwrap_err()
            .message
            .contains("登录")
    );
    assert_eq!(read(&f.auth), LOGIN);
}

#[test]
fn atomic_abort_before_backup_and_rollback_after_second_write_fails() {
    let (_root, c) = fixture();
    let f = Paths::new(&c);
    let p = provider(&c, "codex", json!({}));
    write(&f.codex, "[broken");
    assert_eq!(apply(&c, &p, &json!({})).unwrap_err().status, 409);
    write(&f.codex, "# untouched\n");
    write(&f.auth, "not-json");
    assert_eq!(apply(&c, &p, &json!({})).unwrap_err().status, 409);
    write(&f.auth, "{}");
    let mut plan = provider_plan(&c, &p, &json!({})).unwrap();
    plan.fail_at = Some(1);
    assert!(
        plan.commit(
            &c,
            "codex",
            "回滚测试",
            Policy {
                skip_backup: true,
                ..Policy::default()
            }
        )
        .is_err()
    );
    assert_eq!(read(&f.codex), "# untouched\n");
    assert_eq!(read(&f.auth), "{}");
    assert!(!f.catalog.exists());
    let plan = provider_plan(&c, &p, &json!({})).unwrap();
    write(&f.auth, LOGIN);
    assert_eq!(
        plan.commit(&c, "codex", "竞态测试", Policy::default())
            .unwrap_err()
            .status,
        409
    );
    assert_eq!(read(&f.auth), LOGIN);
    assert!(c.db.backups(None).unwrap().is_empty());
}

#[test]
fn claude_desktop_owns_new_profile_and_preserves_both_installations() {
    let (_root, c) = fixture();
    let f = Paths::new(&c);
    let other = f.meta.with_file_name("other.json");
    let meta = r#"{"appliedId":"other","entries":[{"id":"other","name":"已安装","keep":true}],"revision":5}"#;
    let foreign = r#"{"desktopHome":"private","builtinBrowserEnabled":false,"inferenceModels":[{"name":"a","labelOverride":"b"}],"inferenceGatewayBaseUrl":"http://127.0.0.1:15721/claude-desktop","inferenceGatewayApiKey":"ccs-private-fixture","note":"ccs-private-fixture"}"#;
    write(&f.meta, meta);
    write(&other, foreign);
    let p = provider(
        &c,
        "claude-desktop",
        json!({"claudeModelMap":{"defaultModel":"a","opus":"opus-a"}}),
    );
    let stale = observed(&c, "claude");
    assert_eq!(stale["configPaths"], json!([f.meta, other]));
    assert_eq!(stale["model"], "b");
    assert!(stale["warnings"][0].as_str().unwrap().contains("15721"));
    let diff = preview(&c, &p).unwrap();
    assert_eq!(diff["files"].as_array().unwrap().len(), 2);
    assert!(diff["files"][1]["before"].is_null());
    assert!(!diff.to_string().contains(KEY) && !diff.to_string().contains("ccs-private-fixture"));
    assert!(!f.profile.exists() && !f.claude.exists());
    let original = r#"{"user":"keep","env":{"ANTHROPIC_DEFAULT_HAIKU_MODEL":"h"}}"#;
    write(&f.claude, original);
    let mut plan = provider_plan(&c, &p, &json!({})).unwrap();
    plan.fail_at = Some(2);
    assert!(
        plan.commit(&c, "claude", "双端失败", Policy::default())
            .is_err()
    );
    assert_eq!(read(&f.claude), original);
    assert_eq!(read(&f.meta), meta);
    assert!(!f.profile.exists());
    let applied = apply(&c, &p, &json!({})).unwrap();
    assert_eq!(
        applied["changedPaths"],
        json!([f.claude, f.meta, f.profile])
    );
    assert_eq!(doc(&f.meta)["entries"][0]["keep"], true);
    assert_eq!(doc(&f.meta)["appliedId"], files::DESKTOP_ID);
    assert_eq!(doc(&f.profile)["inferenceGatewayApiKey"], KEY);
    assert_eq!(doc(&f.profile)["desktopHome"], "private");
    assert_eq!(doc(&f.profile)["builtinBrowserEnabled"], false);
    assert_eq!(doc(&f.claude)["env"]["ANTHROPIC_DEFAULT_HAIKU_MODEL"], "h");
    assert_eq!(observed(&c, "claude")["providerId"], p["id"]);
    assert_eq!(apply(&c, &p, &json!({})).unwrap()["applied"], false);
    let mut changed = doc(&f.profile);
    changed["inferenceGatewayApiKey"] = json!("different");
    write(&f.profile, &changed.to_string());
    let state = observed(&c, "claude");
    assert!(state["providerId"].is_null() && state["warnings"].to_string().contains("不一致"));
    enable(&c, &p);
    assert_eq!(doc(&f.claude)["env"]["ANTHROPIC_BASE_URL"], ROOT);
    assert_eq!(
        doc(&f.profile)["inferenceGatewayBaseUrl"],
        format!("{ROOT}/claude-desktop")
    );
    assert_eq!(doc(&f.profile)["inferenceGatewayApiKey"], LOCAL_KEY);
    restore(&c, backup(&applied)).unwrap();
    assert_eq!(read(&other), foreign);
    assert_eq!(read(&f.meta), meta);
    assert_eq!(read(&f.claude), original);
    assert!(!f.profile.exists());
}

#[test]
fn reject_path_escape_links_and_tampered_snapshots() {
    let (_root, c) = fixture();
    let f = Paths::new(&c);
    write(&f.meta, r#"{"appliedId":"../outside","entries":[]}"#);
    let external = f
        .meta
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .join("outside.json");
    write(&external, r#"{"marker":"not-owned"}"#);
    let p = provider(
        &c,
        "claude",
        json!({"model":"claude-b","availableModels":["a","b","c","d","e","f","g","h"],
        "claudeModelMap":{"opus":"claude-a","sonnet":"claude-b","haiku":"claude-c"}}),
    );
    let applied = apply(&c, &p, &json!({})).unwrap();
    assert!(!read(&f.profile).contains("not-owned"));
    assert_eq!(
        doc(&f.profile)["inferenceModels"].as_array().unwrap().len(),
        8
    );
    assert!(commit_files(&c, "claude", "越界", vec![(external.clone(), None)]).is_err());
    assert!(managed_text(&c, &external).is_err());
    assert!(restore(&c, "../outside").is_err());
    for uid in [
        "CON",
        "nul",
        "aux",
        "LPT2",
        "_meta",
        "../../path",
        "bad:stream",
    ] {
        assert!(!files::valid_id(uid));
    }
    let snapshot = c
        .data
        .join("backups")
        .join(backup(&applied))
        .join("manifest.json");
    let mut manifest = doc(&snapshot);
    manifest[0]["path"] = json!(external);
    write(&snapshot, &manifest.to_string());
    assert!(restore(&c, backup(&applied)).is_err());
    assert_eq!(doc(&external)["marker"], "not-owned");
    fs::create_dir_all(f.auth.parent().unwrap()).unwrap();
    fs::hard_link(&external, &f.auth).unwrap();
    assert!(managed_text(&c, &f.auth).is_err());
    assert!(commit_files(&c, "codex", "硬链接", vec![(f.auth.clone(), None)]).is_err());
    assert_eq!(doc(&external)["marker"], "not-owned");
}

#[test]
fn gemini_env_preserves_line_endings_export_comments_and_redacts_multiline() {
    let (_root, c) = fixture();
    let f = Paths::new(&c);
    let env = "# AIzaOldFixture123456\r\nKEEP=\"unchanged # value\"\r\n\r\nexport GEMINI_API_KEY = 'old-env'  # 换新\r\nOTHER_TOKEN='private-start\r\nGEMINI_MODEL=private-end'\r\nGOOGLE_GEMINI_BASE_URL=http://127.0.0.1:15721/gemini\r\nGEMINI_MODEL=old\r\n";
    let settings = r#"{"ui":{"theme":"keep"},"security":{"trustedFolders":true,"auth":{"selectedType":"oauth-personal","keep":42}}}"#;
    write(&f.env, env);
    write(&f.gemini, settings);
    let p = provider(
        &c,
        "gemini",
        json!({"baseUrl":"https://gem.invalid/relay/v1beta/","model":"gemini-4"}),
    );
    let stale = observed(&c, "gemini");
    assert!(stale["warnings"].to_string().contains("同步写入"));
    let diff = preview(&c, &p).unwrap().to_string();
    for s in [
        KEY,
        "old-env",
        "private-start",
        "private-end",
        "AIzaOldFixture123456",
    ] {
        assert!(!diff.contains(s));
    }
    assert_eq!(read(&f.env), env);
    let r = apply(&c, &p, &json!({})).unwrap();
    assert_eq!(
        read(&f.env),
        env.replace("'old-env'", KEY)
            .replace("http://127.0.0.1:15721/gemini", "https://gem.invalid/relay")
            .replace("GEMINI_MODEL=old", "GEMINI_MODEL=gemini-4")
    );
    assert_eq!(
        doc(&f.gemini)["security"]["auth"],
        json!({"selectedType":"gemini-api-key","keep":42})
    );
    assert_eq!(observed(&c, "gemini")["providerId"], p["id"]);
    assert_eq!(apply(&c, &p, &json!({})).unwrap()["applied"], false);
    enable(&c, &p);
    assert!(!read(&f.env).contains(KEY));
    assert_eq!(observed(&c, "gemini")["baseUrl"], format!("{ROOT}/gemini"));
    restore(&c, backup(&r)).unwrap();
    assert_eq!(read(&f.env), env);
    assert_eq!(read(&f.gemini), settings);
    write(&f.env, "GEMINI_API_KEY='unclosed\n");
    assert_eq!(apply(&c, &p, &json!({})).unwrap_err().status, 409);
}

#[test]
fn agy_manages_only_bound_models_and_never_writes_real_environment() {
    let (_root, c) = fixture();
    let f = Paths::new(&c);
    let original = r#"{"customModelsConfig":{"other":true,"customModels":{"gemini-4":{"label":"用户","modelName":"gemini-api://user.invalid/v1beta/models/own"}}}}"#;
    write(&f.agy, original);
    let p = provider(
        &c,
        "antigravity",
        json!({"baseUrl":"https://gem.invalid/antigravity/v1beta/","model":"gemini-4",
        "availableModels":std::iter::once("gemini-image".to_owned()).chain((0..30).map(|n|format!("gemini-{n}"))).collect::<Vec<_>>()}),
    );
    assert_eq!(
        preview(&c, &p).unwrap()["files"].as_array().unwrap().len(),
        1
    );
    let first = apply(&c, &p, &json!({})).unwrap();
    assert!(first["warnings"].to_string().contains("GEMINI_API_KEY"));
    let saved = read(&f.agy);
    assert!(!saved.contains(KEY) && !saved.contains("gemini-image") && !f.env.exists());
    let doc1 = doc(&f.agy);
    let m = &doc1["customModelsConfig"]["customModels"];
    assert_eq!(m.as_object().unwrap().len(), 25);
    assert_eq!(
        m["phuket-switch:gemini-4"]["modelName"],
        "gemini-api://gem.invalid/antigravity/v1beta/models/gemini-4"
    );
    assert_eq!(m["gemini-4"]["label"], "用户");
    assert_eq!(observed(&c, "antigravity")["providerId"], p["id"]);
    let b = provider(
        &c,
        "antigravity",
        json!({"baseUrl":"http://other.invalid","model":"name/with:part"}),
    );
    let second = apply(&c, &b, &json!({})).unwrap();
    assert_eq!(
        doc(&f.agy)["customModelsConfig"]["customModels"]
            .as_object()
            .unwrap()
            .len(),
        2
    );
    assert!(read(&f.agy).contains("name%2Fwith%3Apart"));
    assert_eq!(
        observed(&c, "antigravity")["baseUrl"],
        "http://other.invalid"
    );
    restore(&c, backup(&second)).unwrap();
    assert_eq!(read(&f.agy), saved);
    assert_eq!(
        c.db.get("antigravityModelBindings")
            .unwrap()
            .as_object()
            .unwrap()
            .len(),
        24
    );
    restore(&c, backup(&first)).unwrap();
    assert_eq!(read(&f.agy), original);
    assert_eq!(c.db.get("antigravityModelBindings").unwrap(), json!({}));
    assert!(agy::read(&c).unwrap().is_none());
}

#[test]
fn deepseek_all_protocols_keep_tagged_scalars_and_foreign_plugins() {
    for (protocol, model, api, suffix) in [
        ("openai-responses", "gpt-6.2-sol", "openai-responses", "/v1"),
        (
            "openai-responses",
            "deepseek-v4",
            "openai-completions",
            "/v1",
        ),
        ("anthropic-messages", "claude-5", "anthropic-messages", ""),
        (
            "gemini-native",
            "gemini-4",
            "google-generative-ai",
            "/v1beta",
        ),
    ] {
        let (_root, c) = fixture();
        let f = Paths::new(&c);
        let credentials = "\u{feff}version: 3\r\nrecords: {login: [private-session, {device: private-device}]}\r\nrefs: {OTHER_API_KEY: private-ref}\r\n";
        let patch = "- id: user\n  condition: !!js 'globalThis.fixture = true'\n  headers: {custom: private-header}\n- id: llm-pi-ai\n  config:\n    other: keep\n    providers:\n      existing: {custom: true}\n- id: agent-default-model\n  config: {context: keep, model: prior}\n";
        write(&f.credentials, credentials);
        write(&f.patch, patch);
        let base = format!("https://example.invalid/relay{suffix}");
        let p = provider(
            &c,
            "deepseek-harness",
            json!({"baseUrl":base,"model":model,"protocol":protocol,"availableModels":["alternate",model]}),
        );
        let diff = preview(&c, &p).unwrap().to_string();
        for s in [
            KEY,
            "private-session",
            "private-device",
            "private-ref",
            "private-header",
        ] {
            assert!(!diff.contains(s));
        }
        assert!(diff.contains("OTHER_API_KEY") && diff.contains("[REDACTED]"));
        let initial = apply(&c, &p, &json!({})).unwrap();
        assert!(
            read(&f.patch).contains("!!js") && read(&f.patch).contains("globalThis.fixture = true")
        );
        assert!(
            read(&f.credentials).contains("private-ref") && !read(&f.credentials).contains('\r')
        );
        let out: serde_yaml::Value = serde_yaml::from_str(&read(&f.patch)).unwrap();
        let plugin = &out[1]["config"];
        assert_eq!(plugin["providers"]["existing"]["custom"], true);
        assert_eq!(plugin["providers"]["phuket-switch"]["api"], api);
        assert_eq!(
            plugin["providers"]["phuket-switch"]["models"]
                .as_sequence()
                .unwrap()
                .len(),
            2
        );
        assert_eq!(out[2]["config"]["reasoningEffort"], "max");
        assert_eq!(out[2]["config"]["context"], "keep");
        assert_eq!(observed(&c, "deepseek-harness")["providerId"], p["id"]);
        assert_eq!(apply(&c, &p, &json!({})).unwrap()["applied"], false);
        let on = enable(&c, &p);
        assert_eq!(
            observed(&c, "deepseek-harness")["baseUrl"],
            format!("{ROOT}/deepseek-harness{suffix}")
        );
        assert!(!read(&f.credentials).contains(KEY));
        restore(&c, backup(&on)).unwrap();
        assert_eq!(
            c.db.get("proxyTakeover").unwrap()["deepseek-harness"],
            false
        );
        restore(&c, backup(&initial)).unwrap();
        assert_eq!(read(&f.patch), patch);
        assert_eq!(read(&f.credentials), credentials);
    }
}

#[test]
fn deepseek_rejects_malformed_patches_without_writes() {
    let (_root, c) = fixture();
    let f = Paths::new(&c);
    let p = provider(&c, "deepseek-harness", json!({}));
    let original = "refs: {EXISTING: original}\n";
    write(&f.credentials, original);
    for patch in [
        "null",
        "unexpected: root",
        "- id: llm-pi-ai\n  config: {providers: []}",
        "- &cycle [*cycle]",
        "- !!unknown private-value",
        "- !unknown private-value",
    ] {
        write(&f.patch, patch);
        let error = apply(&c, &p, &json!({})).unwrap_err();
        assert_eq!(error.status, 409);
        assert!(!error.message.contains("private-value"));
        assert_eq!(read(&f.patch), patch);
        assert_eq!(read(&f.credentials), original);
    }
    assert!(c.db.backups(None).unwrap().is_empty());
}

#[test]
fn virtual_route_and_non_billing_validation() {
    let (_root, c) = fixture();
    let p = provider(&c, "gpt-native", json!({}));
    let diff = preview(&c, &p).unwrap();
    assert_eq!(diff["files"], json!([]));
    assert_eq!(diff["warnings"], json!([VIRTUAL]));
    assert_eq!(apply(&c, &p, &json!({})).unwrap()["applied"], false);
    assert_eq!(observed(&c, "gpt-native")["providerId"], p["id"]);
    assert!(c.db.backups(None).unwrap().is_empty());
    let codex = provider(&c, "codex", json!({}));
    for root in [
        "http://outside.invalid:15722",
        "http://127.0.0.1:15722?key=x",
        "https://127.0.0.1",
        "http://127.0.0.1:15722/path",
    ] {
        assert!(apply(&c, &codex, &json!({"proxyRoot":root})).is_err());
    }
    assert_eq!(fs::read_dir(&c.home).unwrap().count(), 0);
}

#[tokio::test]
async fn takeover_disable_uses_latest_provider_reconcile_is_scoped() {
    let (_root, c) = fixture();
    let f = Paths::new(&c);
    let old = provider(&c, "claude", json!({}));
    c.db.set("settings", &json!({"backupBeforeSwitch":false}))
        .unwrap();
    assert_eq!(
        apply(&c, &old, &json!({})).unwrap()["backupId"],
        Value::Null
    );
    let on = enable(&c, &old);
    let same = handle(
        &c,
        "POST",
        "/api/proxy/takeover",
        json!({"appType":"claude-desktop","enable":true}),
    )
    .await
    .unwrap();
    assert_eq!(same["system"]["applied"], false);
    let mut cli = doc(&f.claude);
    cli["other"] = json!(true);
    write(&f.claude, &cli.to_string());
    let next = provider(
        &c,
        "claude",
        json!({"baseUrl":"https://new.invalid/v1","apiKey":"next-key"}),
    );
    let off = handle(
        &c,
        "POST",
        "/api/proxy/takeover",
        json!({"appType":"claude","enable":false}),
    )
    .await
    .unwrap();
    assert!(off["system"]["backupId"].is_string());
    assert_eq!(doc(&f.claude)["env"]["ANTHROPIC_AUTH_TOKEN"], "next-key");
    assert_eq!(doc(&f.claude)["other"], true);
    enable(&c, &next);
    let p = provider(&c, "codex", json!({}));
    enable(&c, &p);
    let undo = handle(
        &c,
        "POST",
        &format!("/api/backups/{}/restore", backup(&on)),
        json!({}),
    )
    .await
    .unwrap();
    assert!(undo["backupId"].is_string());
    assert_eq!(c.db.get("proxyTakeover").unwrap()["claude"], false);
    assert_eq!(c.db.get("proxyTakeover").unwrap()["codex"], true);
    assert!(
        c.db.get("proxyOriginalConfigs")
            .unwrap()
            .get("claude")
            .is_none()
    );
    let list = handle(&c, "GET", "/api/backups", json!({})).await.unwrap();
    assert!(!list.to_string().contains("next-key") && !list.to_string().contains(KEY));
    assert_eq!(
        handle(
            &c,
            "POST",
            "/api/proxy/takeover",
            json!({"appType":"codex","enable":true,"extra":1})
        )
        .await
        .unwrap_err()
        .status,
        400
    );
    assert!(
        handle(&c, "POST", "/api/backups/../restore", json!({}))
            .await
            .is_err()
    );
}

#[test]
fn image_actor_and_websocket_preserve_user_preferences() {
    let (_root, c) = fixture();
    let f = Paths::new(&c);
    let p = provider(&c, "codex", json!({"model":"deepseek-v4"}));
    write(
        &f.codex,
        "model_reasoning_effort = 'persistent'\n[model_providers.custom.http_headers]\nX-Client = 'keep'\nX-OpenAI-Actor-Authorization = 'stale'\n[features]\nimage_generation=false\nother=false\n",
    );
    c.db.set(
        "imagePrompt",
        &json!({"apiKey":"image-only-credential","codexNative":true}),
    )
    .unwrap();
    c.db.set("proxySettings", &json!({"openaiWebSocket":true}))
        .unwrap();
    enable(&c, &p);
    let text = read(&f.codex);
    assert!(
        !text.contains("stale") && !text.contains("image-only-credential") && !text.contains(KEY)
    );
    assert!(inspect_codex_native_image_config(&c));
    let config = toml::parse(&text).unwrap();
    assert_eq!(
        config["model_providers"]["custom"]["supports_websockets"],
        true
    );
    assert_eq!(
        config["model_providers"]["custom"]["http_headers"]["X-Client"],
        "keep"
    );
    assert_eq!(config["model_reasoning_effort"], "persistent");
    apply(&c, &p, &json!({})).unwrap();
    let config = toml::parse(&read(&f.codex)).unwrap();
    assert_eq!(
        config["model_providers"]["custom"]["http_headers"],
        json!({"X-Client":"keep"})
    );
    assert!(
        config["model_providers"]["custom"]
            .get("supports_websockets")
            .is_none()
    );
    assert_eq!(
        config["features"],
        json!({"image_generation":true,"other":false})
    );
    assert!(!inspect_codex_native_image_config(&c));
}

#[test]
fn legacy_image_credentials_are_not_backed_up_or_restored() {
    let (_root, c) = fixture();
    let f = Paths::new(&c);
    c.db.set("imagePrompt", &json!({"apiKey":"old-private-value"}))
        .unwrap();
    let source = format!(
        "首行\r\n{IMAGE_START}\r\n生图专用 API 密钥：old-private-value\r\n### 补充要求\r\n保持原有要求\r\n{IMAGE_END}\r\n尾行\r\n"
    );
    write(&f.codex_prompt, &source);
    let result = migrate_image_prompts(&c).unwrap();
    let clean = read(&f.codex_prompt);
    assert!(
        clean.starts_with("首行\r\n")
            && clean.ends_with("尾行\r\n")
            && clean.contains("保持原有要求")
    );
    assert!(clean.contains("http://127.0.0.1:15722/v1") && !clean.contains("old-private-value"));
    assert_eq!(migrate_image_prompts(&c).unwrap()["applied"], false);
    let stored = c
        .data
        .join("backups")
        .join(backup(&result))
        .join("0.original");
    assert_eq!(read(&stored), clean);
    write(&f.codex_prompt, "首行");
    restore(&c, backup(&result)).unwrap();
    assert_eq!(read(&f.codex_prompt), clean);
}

#[test]
fn migration_only_changes_marked_content_and_filters_both_prompt_types() {
    let (_root, c) = fixture();
    let paths = Paths::new(&c);
    provider(&c, "codex", json!({}));
    c.db.set("imagePrompt", &json!({"apiKey":"isolated-image-value"}))
        .unwrap();
    c.db.set(
        "phuketSession",
        &json!({"token":"isolated-session-value","refreshToken":"isolated-refresh-value"}),
    )
    .unwrap();
    let head = "\u{feff}# 原样保留\r\napi_key = 用户自己写的占位符\r\n";
    let middle = "\r\n用户备注：  空格与符号 $& 不可变更\r\n";
    let tail = "\r\n最后一行无换行";
    let original = format!(
        "{head}{IMAGE_START}\r\n生图专用 API 密钥：isolated-image-value\r\n### 补充要求\r\n保留这条说明：{KEY} isolated-session-value\r\n{IMAGE_END}{middle}<!-- PHUKET_SWITCH_DIRECT_DOWNLOAD_START -->\r\n下载时核对摘要 isolated-refresh-value\r\n<!-- PHUKET_SWITCH_DIRECT_DOWNLOAD_END -->{tail}"
    );
    write(&paths.codex_prompt, &original);
    let result = migrate_image_prompts(&c).unwrap();
    let cleaned = read(&paths.codex_prompt);
    assert!(cleaned.starts_with(head) && cleaned.ends_with(tail) && cleaned.contains(middle));
    assert!(cleaned.contains("保留这条说明") && cleaned.contains("下载时核对摘要"));
    for private in [
        KEY,
        "isolated-image-value",
        "isolated-refresh-value",
        "isolated-session-value",
    ] {
        assert!(!cleaned.contains(private));
    }
    assert_eq!(
        read(
            &c.data
                .join("backups")
                .join(backup(&result))
                .join("0.original")
        ),
        cleaned
    );
    assert_eq!(migrate_image_prompts(&c).unwrap()["applied"], false);
}

#[test]
fn concurrent_edits_do_not_become_a_partial_commit() {
    let (_root, c) = fixture();
    let f = Paths::new(&c);
    let p = provider(&c, "codex", json!({}));
    let variant = provider(
        &c,
        "codex",
        json!({"apiKey":"another-isolated-key","model":"gpt-6.2-sol","name":"备用"}),
    );
    c.db.set("settings", &json!({"backupBeforeSwitch":false}))
        .unwrap();
    std::thread::scope(|scope| {
        for item in [p.clone(), variant.clone(), p.clone(), variant.clone()] {
            let core = c.clone();
            scope.spawn(move || apply(&core, &item, &json!({})).unwrap());
        }
    });
    let doc1 = toml::parse(&read(&f.codex)).unwrap();
    let chosen = if doc1["model"] == p["model"] {
        &p
    } else {
        &variant
    };
    assert_eq!(
        doc1["model_providers"]["custom"]["experimental_bearer_token"],
        chosen["apiKey"]
    );
    assert_eq!(doc(&f.auth)["OPENAI_API_KEY"], chosen["apiKey"]);
    assert_eq!(doc(&f.catalog)["models"][0]["slug"], chosen["model"]);
    assert_eq!(fs::read_dir(f.auth.parent().unwrap()).unwrap().count(), 3);
}

#[test]
fn never_forward_secret_headers_to_another_origin_or_replace_a_live_login() {
    let (_root, c) = fixture();
    let paths = Paths::new(&c);
    let p = provider(&c, "codex", json!({}));
    write(&paths.auth, LOGIN);
    write(
        &paths.codex,
        r#"# 旧值副本：unlisted-old-credential
[model_providers.custom]
base_url = "https://other.invalid/v1"
experimental_bearer_token = "unlisted-old-credential"
[model_providers.custom.http_headers]
X-Client = "user-setting"
Authorization = "opaque-auth-header"
X-Other = "Bearer unseen-value"
"#,
    );
    let diff = preview(&c, &p).unwrap();
    for secret in [
        "unlisted-old-credential",
        "opaque-auth-header",
        "unseen-value",
        "private-session",
        KEY,
    ] {
        assert!(!diff.to_string().contains(secret));
    }
    assert!(diff["warnings"].to_string().contains("敏感请求头"));
    let applied = apply(&c, &p, &json!({})).unwrap();
    assert_eq!(applied["warnings"], diff["warnings"]);
    let config = toml::parse(&read(&paths.codex)).unwrap();
    assert_eq!(
        config["model_providers"]["custom"]["http_headers"],
        json!({"X-Client":"user-setting"})
    );
    assert_eq!(read(&paths.auth), LOGIN);
    assert!(
        commit_files(
            &c,
            "codex",
            "越过账号保护",
            vec![(paths.auth.clone(), None)]
        )
        .is_err()
    );
    assert_eq!(read(&paths.auth), LOGIN);
}

#[test]
fn native_image_transaction_rolls_back_and_keeps_the_first_takeover_snapshot() {
    let (_root, c) = fixture();
    let paths = Paths::new(&c);
    let p = provider(&c, "codex", json!({}));
    write(&paths.auth, LOGIN);
    let prior = "# 用户说明\n";
    write(&paths.codex_prompt, prior);
    let old = c.db.get("imagePrompt").unwrap();
    let mut cfg = old.clone();
    cfg["apiKey"] = json!("only-for-image-generation");
    cfg["codexNative"] = json!(true);
    let mut proxy = json!({"running":true,"baseUrl":ROOT,"takeover":{"codex":false},"settings":c.db.get("proxySettings").unwrap()});
    let make_plan = || {
        let mut plan = Plan::default();
        plan.put(&c, &paths.codex_prompt, "更新说明\n".into())
            .unwrap();
        plan
    };
    let mut failed = make_plan();
    failed.fail_at = Some(2);
    assert!(commit_image_locked(&c, failed, &old, &cfg, Some(&proxy), "模拟失败").is_err());
    assert_eq!(read(&paths.auth), LOGIN);
    assert_eq!(read(&paths.codex_prompt), prior);
    assert!(!paths.codex.exists() && !paths.catalog.exists());
    assert_eq!(c.db.get("imagePrompt").unwrap(), old);
    assert_eq!(c.db.get("proxyTakeover").unwrap()["codex"], false);
    let on = commit_image_locked(&c, make_plan(), &old, &cfg, Some(&proxy), "生图接入").unwrap();
    assert_eq!(c.db.get("proxyTakeover").unwrap()["codex"], true);
    assert_eq!(
        c.db.get("proxyOriginalConfigs").unwrap()["codex"]["providerId"],
        p["id"]
    );
    assert_eq!(
        c.db.get("proxyOriginalConfigs").unwrap()["codex"]["backupId"],
        on["backupId"]
    );
    assert!(inspect_codex_native_image_config(&c));
    assert!(!read(&paths.codex).contains("only-for-image-generation"));
    assert_eq!(read(&paths.auth), LOGIN);
    proxy["takeover"]["codex"] = json!(true);
    let mut disabled = cfg.clone();
    disabled["codexNative"] = json!(false);
    commit_image_locked(
        &c,
        Plan::default(),
        &cfg,
        &disabled,
        Some(&proxy),
        "停用原生生图",
    )
    .unwrap();
    assert!(!inspect_codex_native_image_config(&c));
    assert_eq!(
        c.db.get("proxyOriginalConfigs").unwrap()["codex"]["backupId"],
        on["backupId"]
    );
    assert_eq!(c.db.get("proxyTakeover").unwrap()["codex"], true);
    assert_eq!(
        c.db.get("imagePrompt").unwrap()["apiKey"],
        "only-for-image-generation"
    );
}

#[test]
fn active_proxy_observations_and_protocol_mismatch() {
    let (_root, c) = fixture();
    let f = Paths::new(&c);
    write(&f.meta, "{}");
    write(&f.claude, "{}");
    let mut proxy = json!({"running":true,"baseUrl":ROOT,"takeover":{},"settings":c.db.get("proxySettings").unwrap()});
    for app in APPS {
        let p = provider(&c, app, json!({}));
        let result = enable(&c, &p);
        if app == "gpt-native" {
            assert_eq!(result["applied"], false);
        } else {
            assert!(result["backupId"].is_string());
        }
        proxy["takeover"][app] = json!(true);
        let state = live::state(&c, &f, app, &c.db.snapshot().unwrap(), &proxy);
        assert_eq!(state["providerId"], p["id"], "{app}");
        assert_eq!(state["warnings"], json!([]));
        assert!(!state.to_string().contains(KEY));
        if app == "deepseek-harness" {
            c.db.update_provider(str_field(&p, "id"), &json!({"protocol":"gemini-native"}))
                .unwrap();
            let stale = live::state(&c, &f, app, &c.db.snapshot().unwrap(), &proxy);
            assert!(stale["providerId"].is_null());
            assert!(stale["warnings"].to_string().contains("同步写入"));
        }
    }
}

#[test]
fn stale_route_and_speed_slugs_are_not_reused_in_direct_mode() {
    let (_root, c) = fixture();
    let f = Paths::new(&c);
    let p = provider(&c, "codex", json!({"model":null}));
    write(&f.codex, "model = 'gpt-6.2-astra--fast'\n");
    write(
        &f.catalog,
        r#"{"models":[{"slug":"stale-route"},{"slug":"gpt-6.2-astra--fast"},{"slug":"gpt-6.2-astra--ultrafast"},{"slug":"retired","phuket_switch_route":true}]}"#,
    );
    c.db.set("codexCatalogRouteSlugs", &json!(["stale-route"]))
        .unwrap();
    apply(&c, &p, &json!({})).unwrap();
    assert_eq!(
        toml::parse(&read(&f.codex)).unwrap()["model"],
        "gpt-6.2-astra"
    );
    for old in ["--fast", "--ultrafast", "stale-route", "retired"] {
        assert!(!read(&f.catalog).contains(old));
    }
    assert_eq!(c.db.get("codexCatalogRouteSlugs").unwrap(), json!([]));
}
