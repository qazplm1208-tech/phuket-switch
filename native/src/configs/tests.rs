use super::*;
use std::fs;

fn fixture() -> (tempfile::TempDir, Core) {
    // 尊重测试进程指定的临时目录，不在工作区或用户配置根下生成测试数据。
    let root = tempfile::Builder::new()
        .prefix("qa-configs-")
        .tempdir()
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
fn vip_astra_catalog_follows_primary_without_merging_both_tiers() {
    let (_root, c) = fixture();
    let paths = Paths::new(&c);
    let make = |gid: i64, group: &str, model: &str| {
        provider(
            &c,
            "codex",
            json!({"model":model,"phuketGroupId":gid,"phuketGroupName":group}),
        )
    };
    let normal = make(155, "Only Astra", "gpt-6.2-astra");
    let vip = make(724, "VIP Only Astra", "gpt-6.3-astra");
    let main = make(142, "VIP专属分组 Pro 500", "gpt-6.2-sol");
    let mut cfg = crate::db::fast_defaults();
    cfg["routeAstraToOnlyAstra"] = json!(true);
    cfg["astraOnlyProviderId"] = normal["id"].clone();
    cfg["vipAstraOnlyProviderId"] = vip["id"].clone();
    c.db.set("fastMode", &cfg).unwrap();
    enable(&c, &main);
    let from_vip = read(&paths.catalog);
    assert!(from_vip.contains("gpt-6.3-astra--fast"));
    assert!(!from_vip.contains("gpt-6.2-astra"));
    let regular = make(49, "Pro 500", "gpt-6.2-sol");
    enable(&c, &regular);
    let from_normal = read(&paths.catalog);
    assert!(from_normal.contains("gpt-6.2-astra--fast"));
    assert!(!from_normal.contains("gpt-6.3-astra"));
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

fn test_port(c: &Core) -> u16 {
    let tcp = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let port = tcp.local_addr().unwrap().port();
    let mut settings = c.db.get("proxySettings").unwrap();
    settings["port"] = json!(port);
    c.db.set("proxySettings", &settings).unwrap();
    port
}

#[tokio::test]
async fn preview_recovery_never_reconnects_to_a_dead_or_reassigned_listener() {
    let (_root, c) = fixture();
    let f = Paths::new(&c);
    let port = test_port(&c);
    let p = provider(
        &c,
        "codex",
        json!({"name":"一号","baseUrl":"http://127.0.0.1:31111/v1"}),
    );
    apply(&c, &p, &json!({})).unwrap();
    let direct = read(&f.codex);
    takeover(&c, "codex", true, None, None).await.unwrap();
    let through = read(&f.codex);
    assert!(through.contains(&format!(":{port}/v1")));
    let off = takeover(&c, "codex", false, None, None).await.unwrap();
    let id = backup(&off["system"]);
    let protected = read(&c.data.join("backups").join(id).join("workbench.json"));
    assert!(!protected.contains(KEY) && !protected.contains("http"));
    assert_eq!(read(&f.codex), direct);
    let preview = restore_preview(&c, id).unwrap();
    assert!(preview["summary"].as_str().unwrap().contains("启用接管"));
    assert!(!preview.to_string().contains(KEY));
    crate::proxy::stop(&c).await.unwrap();
    let count = c.db.backups(None).unwrap().len();
    assert!(
        restore_preview(&c, id)
            .unwrap_err()
            .message
            .contains("已停止")
    );
    let err = c
        .call("POST", &format!("/api/backups/{id}/restore"), json!({}))
        .await
        .unwrap_err();
    assert_eq!(err.status, 409);
    assert!(err.message.contains(&port.to_string()));
    assert_eq!(c.db.backups(None).unwrap().len(), count);
    assert_eq!(read(&f.codex), direct);
    assert_eq!(c.db.get("proxyTakeover").unwrap()["codex"], false);
    let mut settings = c.db.get("proxySettings").unwrap();
    settings["port"] = json!(if port == 20000 { 20001 } else { 20000 });
    c.db.set("proxySettings", &settings).unwrap();
    assert!(restore(&c, id).unwrap_err().message.contains("旧代理端口"));
    settings["port"] = json!(port);
    c.db.set("proxySettings", &settings).unwrap();
    crate::proxy::start(&c).await.unwrap();
    let redone = restore(&c, id).unwrap();
    assert_eq!(read(&f.codex), through);
    assert_eq!(c.proxy_status().unwrap()["takeover"]["codex"], true);
    assert_eq!(
        c.db.get("proxyOriginalConfigs").unwrap()["codex"]["backupId"],
        redone["backupId"]
    );
    restore(&c, backup(&redone)).unwrap();
    assert_eq!(read(&f.codex), direct);
    assert_eq!(c.proxy_status().unwrap()["takeover"]["codex"], false);
    crate::proxy::stop(&c).await.unwrap();
    // 模拟旧版快照：不依赖新增的线路信息也不能写入死端口。
    fs::remove_file(c.data.join("backups").join(id).join("workbench.json")).unwrap();
    assert!(restore(&c, id).unwrap_err().message.contains("已停止"));
    assert_eq!(read(&f.codex), direct);
}

#[tokio::test]
async fn preview_recovery_context_global_and_private_preferences_round_trip() {
    let (_root, c) = fixture();
    let f = Paths::new(&c);
    let mut pref = crate::db::fast_defaults();
    pref["respectClientServiceTier"] = json!(true);
    let p = provider(&c, "codex", json!({"codexFastConfig":pref}));
    apply(&c, &p, &json!({})).unwrap();
    let change = |window, mode| {
        c.call(
            "PUT",
            "/api/fast-mode",
            json!({"config":{
        "codexContextWindow":window,"codexAutoCompactTokenLimit":window*9/10,
        "speedMode":mode},"applyToCodex":true}),
        )
    };
    let before = change(500000, "standard").await.unwrap();
    let initial = read(&f.codex);
    let changed = change(272000, "fast").await.unwrap();
    let id = backup(&changed["system"]);
    let diff = restore_preview(&c, id).unwrap();
    let info = diff["summary"].as_str().unwrap();
    assert!(info.contains("272000 → 500000") && info.contains("244800 → 450000"));
    let undone = restore(&c, id).unwrap();
    assert_eq!(read(&f.codex), initial);
    let current = c.db.current("codex").unwrap().unwrap();
    for actual in [
        c.db.get("fastMode").unwrap(),
        c.db.get("settings").unwrap()["defaultGptFastConfig"].clone(),
        current["codexFastConfig"].clone(),
    ] {
        assert_eq!(actual["codexContextWindow"], 500000);
        assert_eq!(actual["codexAutoCompactTokenLimit"], 450000);
        assert_eq!(actual["speedMode"], "standard");
    }
    assert_eq!(current["codexFastConfig"]["respectClientServiceTier"], true);
    apply(&c, &current, &json!({})).unwrap();
    assert_eq!(read(&f.codex), initial);
    restore(&c, backup(&undone)).unwrap();
    assert_eq!(c.db.get("fastMode").unwrap()["codexContextWindow"], 272000);
    restore(&c, backup(&before["system"])).unwrap();
    assert!(c.db.get("fastMode").unwrap()["codexContextWindow"].is_null());
    assert!(
        c.db.current("codex").unwrap().unwrap()["codexFastConfig"]["codexAutoCompactTokenLimit"]
            .is_null()
    );
}

#[test]
fn preview_route_failures_roll_back_state_and_files() {
    let (_root, c) = fixture();
    let f = Paths::new(&c);
    let a = provider(&c, "codex", json!({"baseUrl":"https://a.invalid/v1"}));
    apply(&c, &a, &json!({})).unwrap();
    let b=c.db.create_provider(&json!({"appType":"codex","name":"二号","protocol":"openai-responses","baseUrl":"https://b.invalid/v1","apiKey":KEY,"model":"gpt-6-astra"})).unwrap();
    let s = apply(&c, &b, &json!({})).unwrap();
    c.db.set_current("codex", str_field(&b, "id")).unwrap();
    let original = read(&f.codex);
    let id = backup(&s);
    let (app, mut plan) = files::backup_plan(&c, id).unwrap();
    recovery::prepare(&c, id, &app, &mut plan).unwrap();
    assert_eq!(
        plan.restored_provider.as_ref().unwrap().id,
        str_field(&a, "id")
    );
    c.db.delete_provider(str_field(&a, "id")).unwrap();
    assert!(
        plan.commit(
            &c,
            &app,
            "模拟提交失败",
            Policy {
                skip_backup: true,
                ..Default::default()
            }
        )
        .is_err()
    );
    assert_eq!(read(&f.codex), original);
    assert_eq!(c.db.current("codex").unwrap().unwrap()["id"], b["id"]);
    assert!(restore(&c, id).is_err());
    assert_eq!(read(&f.codex), original);
}

#[tokio::test]
async fn preview_recovery_all_file_clients_and_old_direct_snapshots() {
    for app in APPS.into_iter().filter(|s| *s != "gpt-native") {
        let (_root, c) = fixture();
        test_port(&c);
        let f = Paths::new(&c);
        if app == "claude" {
            write(&f.meta, "{}");
            write(&f.claude, "{}");
        }
        let a = provider(
            &c,
            app,
            json!({"baseUrl":"https://one.invalid","name":"一号"}),
        );
        apply(&c, &a, &json!({})).unwrap();
        let mut b = a.clone();
        b["baseUrl"] = json!("https://two.invalid");
        b["name"] = json!("二号");
        let b = c.db.create_provider(&b).unwrap();
        let change = apply(&c, &b, &json!({})).unwrap();
        c.db.set_current(app, str_field(&b, "id")).unwrap();
        let id = backup(&change);
        fs::remove_file(c.data.join("backups").join(id).join("workbench.json")).unwrap();
        let undo = restore(&c, id).unwrap();
        assert_eq!(c.db.current(app).unwrap().unwrap()["id"], a["id"], "{app}");
        assert_eq!(observed(&c, app)["providerId"], a["id"], "{app}");
        restore(&c, backup(&undo)).unwrap();
        assert_eq!(c.db.current(app).unwrap().unwrap()["id"], b["id"]);
        takeover(&c, app, true, None, None).await.unwrap();
        let off = takeover(&c, app, false, None, None).await.unwrap();
        crate::proxy::stop(&c).await.unwrap();
        let e = restore(&c, backup(&off["system"])).unwrap_err();
        assert!(e.message.contains("已停止"), "{app} {}", e.message);
        assert_eq!(observed(&c, app)["providerId"], b["id"]);
        assert_eq!(c.proxy_status().unwrap()["takeover"][app], false);
    }
}

#[tokio::test]
async fn backup_round_trip_contains_related_credentials_and_keeps_earlier_settings() {
    let (_dir, c) = fixture();
    let f = Paths::new(&c);
    let a = provider(
        &c,
        "codex",
        json!({"name":"同名","baseUrl":"https://a.invalid"}),
    );
    apply(&c, &a, &json!({})).unwrap();
    let original = read(&f.auth);
    let mut spec = a.clone();
    spec["baseUrl"] = json!("https://b.invalid");
    let b = c.db.create_provider(&spec).unwrap();
    let activate = |p: &Value| format!("/api/providers/{}/activate", str_field(p, "id"));
    let backup_a = c.call("POST", &activate(&b), json!({})).await.unwrap();
    let id = backup(&backup_a["system"]);
    spec["apiKey"] = json!("different-isolated-value");
    spec["baseUrl"] = json!("https://c.invalid");
    let other = c.db.create_provider(&spec).unwrap();
    c.call("POST", &activate(&other), json!({})).await.unwrap();
    assert_ne!(read(&f.auth), original);
    restore(&c, id).unwrap();
    assert_eq!(read(&f.auth), original);
    assert_eq!(observed(&c, "codex")["providerId"], a["id"]);

    // 旧版会省略本次未变更的配套文件；此处只备份 TOML，还原时不得混用第三条线路。
    let before = read(&f.codex);
    let mut single = Plan::default();
    single
        .put(&c, &f.codex, before.replace("a.invalid", "b.invalid"))
        .unwrap();
    let partial = single
        .commit(&c, "codex", "旧版线路", Policy::default())
        .unwrap();
    let old = backup(&partial);
    fs::remove_file(c.data.join("backups").join(old).join("workbench.json")).unwrap();
    c.call("POST", &activate(&other), json!({})).await.unwrap();
    let diff = restore_preview(&c, old).unwrap();
    assert!(diff["summary"].as_str().unwrap().contains("配套认证"));
    assert_eq!(diff["fileCount"], 2);
    assert!(!diff.to_string().contains(KEY));
    let undo = restore(&c, old).unwrap();
    assert_eq!(read(&f.auth), original);
    assert_eq!(read(&f.codex), before);
    restore(&c, backup(&undo)).unwrap();
    assert_eq!(observed(&c, "codex")["providerId"], other["id"]);
    let untouched = read(&f.codex);
    write(&f.auth, r#"{"OPENAI_API_KEY":"foreign-key"}"#);
    assert!(restore(&c, old).is_err());
    assert_eq!(read(&f.codex), untouched);
    write(&f.auth, LOGIN);
    restore(&c, old).unwrap();
    assert_eq!(read(&f.auth), LOGIN);
    assert_eq!(read(&f.codex), before);
    test_port(&c);
    takeover(&c, "codex", true, None, None).await.unwrap();
    let switched = c.call("POST", &activate(&b), json!({})).await.unwrap();
    let id = backup(&switched["system"]);
    assert_eq!(c.db.current("codex").unwrap().unwrap()["id"], b["id"]);
    restore(&c, id).unwrap();
    assert_eq!(c.db.current("codex").unwrap().unwrap()["id"], a["id"]);
    assert_eq!(c.proxy_status().unwrap()["takeover"]["codex"], true);
    takeover(&c, "codex", false, None, None).await.unwrap();
    assert_eq!(observed(&c, "codex")["providerId"], a["id"]);
    crate::proxy::stop(&c).await.unwrap();
}

#[tokio::test]
async fn legacy_proxy_uses_the_original_name_and_model_instead_of_the_active_group() {
    for app in ["codex", "deepseek-harness"] {
        let (_tmp, c) = fixture();
        test_port(&c);
        let f = Paths::new(&c);
        let file = if app == "codex" { &f.codex } else { &f.patch };
        let a = provider(
            &c,
            app,
            json!({"name":"甲线路","model":"lab-alpha","baseUrl":"https://first.invalid/v1"}),
        );
        apply(&c, &a, &json!({})).unwrap();
        takeover(&c, app, true, None, None).await.unwrap();
        let original = read(file);
        let off = takeover(&c, app, false, None, None).await.unwrap();
        let id = backup(&off["system"]);
        let sidecar = c.data.join("backups").join(id).join("workbench.json");
        let meta = read(&sidecar);
        fs::remove_file(&sidecar).unwrap();
        let mut b = a.clone();
        b["name"] = json!("乙线路");
        b["baseUrl"] = json!("https://second.invalid/v1");
        b["model"] = json!("lab-beta");
        let b = c.db.create_provider(&b).unwrap();
        c.db.set_current(app, str_field(&b, "id")).unwrap();
        takeover(&c, app, true, None, None).await.unwrap();
        let current = read(file);
        let preview = restore_preview(&c, id).unwrap();
        let summary = preview["summary"].as_str().unwrap();
        assert!(summary.contains("乙线路 → 甲线路"), "{app}: {summary}");
        assert!(summary.contains("lab-alpha"));
        let undo = restore(&c, id).unwrap();
        assert_eq!(c.db.current(app).unwrap().unwrap()["id"], a["id"]);
        assert_eq!(read(file), original);
        assert_eq!(c.proxy_status().unwrap()["takeover"][app], true);
        restore(&c, backup(&undo)).unwrap();
        assert_eq!(c.db.current(app).unwrap().unwrap()["id"], b["id"]);
        assert_eq!(read(file), current);
        // 同名同模型仍然不能凭“当前”猜。即便能确定 ID，若后来换了地址也不能把请求送错。
        let mut clone = a.clone();
        clone["baseUrl"] = json!("https://third.invalid/v1");
        c.db.create_provider(&clone).unwrap();
        let n = c.db.backups(None).unwrap().len();
        assert!(restore_preview(&c, id).is_err());
        assert!(restore(&c, id).is_err());
        write(&sidecar, &meta);
        let view = restore_preview(&c, id).unwrap();
        assert!(
            view["summary"]
                .as_str()
                .unwrap()
                .contains("https://first.invalid")
        );
        assert!(
            view["summary"]
                .as_str()
                .unwrap()
                .contains("lab-beta → lab-alpha")
        );
        assert!(!view.to_string().contains(KEY));
        let aid = str_field(&a, "id");
        c.db.update_provider(aid, &json!({"availableModels":["lab-alpha","extra"]}))
            .unwrap();
        let notice = restore_preview(&c, id).unwrap();
        assert!(
            notice["summary"]
                .as_str()
                .unwrap()
                .contains("可用模型列表已变更")
        );
        c.db.update_provider(aid, &json!({"model":"lab-gamma"}))
            .unwrap();
        assert!(restore_preview(&c, id).is_err());
        assert!(restore(&c, id).is_err());
        c.db.update_provider(aid, &json!({"model":"lab-alpha"}))
            .unwrap();
        c.db.update_provider(
            str_field(&a, "id"),
            &json!({"baseUrl":"https://new.invalid/v1"}),
        )
        .unwrap();
        assert!(restore_preview(&c, id).is_err());
        assert!(restore(&c, id).is_err());
        assert_eq!(read(file), current);
        assert_eq!(c.db.backups(None).unwrap().len(), n);
        assert_eq!(c.db.current(app).unwrap().unwrap()["id"], b["id"]);
        crate::proxy::stop(&c).await.unwrap();
    }
}

#[tokio::test]
async fn recovery_partial_metadata_must_not_override_the_snapshot_model_or_name() {
    for app in ["codex", "deepseek-harness"] {
        let (_dir, c) = fixture();
        let port = test_port(&c);
        let paths = Paths::new(&c);
        let p = provider(
            &c,
            app,
            json!({"baseUrl":"https://route.invalid/other-team/v1","name":"甲线路","model":"lab-alpha","availableModels":["lab-alpha"]}),
        );
        let aid = str_field(&p, "id");
        apply(&c, &p, &json!({})).unwrap();
        takeover(&c, app, true, None, None).await.unwrap();
        let off = takeover(&c, app, false, None, None).await.unwrap();
        let id = backup(&off["system"]);
        let path = c.data.join("backups").join(id).join("workbench.json");
        // R2 格式：带记录编号，不带模型或地址摘要。不在快照中伪造历史地址。
        write(
            &path,
            &json!({"version":1,"app":app,"providerId":aid,"port":port}).to_string(),
        );
        let before = read(if app == "codex" {
            &paths.codex
        } else {
            &paths.patch
        });
        let count = c.db.backups(None).unwrap().len();
        c.db.update_provider(
            aid,
            &json!({"model":"lab-gamma","availableModels":["lab-gamma"]}),
        )
        .unwrap();
        assert!(
            restore_preview(&c, id).is_err(),
            "{app} 不能只凭供应商编号放行不同模型"
        );
        let e = restore(&c, id).unwrap_err();
        assert_eq!(e.status, 409);
        assert!(e.message.contains("模型"));
        c.db.update_provider(
            aid,
            &json!({"name":"已更名","model":"lab-alpha","availableModels":["lab-alpha"]}),
        )
        .unwrap();
        assert!(restore(&c, id).is_err());
        assert_eq!(c.db.backups(None).unwrap().len(), count);
        assert_eq!(c.proxy_status().unwrap()["takeover"][app], false);
        assert_eq!(
            read(if app == "codex" {
                &paths.codex
            } else {
                &paths.patch
            }),
            before
        );
        c.db.update_provider(aid, &json!({"name":"甲线路"}))
            .unwrap();
        let preview = restore_preview(&c, id).unwrap();
        assert!(str_field(&preview, "summary").contains("旧接管快照"));
        assert!(str_field(&preview, "summary").contains("https://route.invalid/other-team/v1"));
        let undo = restore(&c, id).unwrap();
        assert_eq!(c.proxy_status().unwrap()["takeover"][app], true);
        restore(&c, backup(&undo)).unwrap();
        assert_eq!(c.proxy_status().unwrap()["takeover"][app], false);
        crate::proxy::stop(&c).await.unwrap();
    }
}

#[tokio::test]
async fn recovery_preview_distinguishes_same_host_paths_and_hides_sensitive_parts() {
    let (_dir, c) = fixture();
    test_port(&c);
    let a = provider(
        &c,
        "codex",
        json!({"baseUrl":"https://route.invalid/v1","name":"原线路","model":"lab-alpha"}),
    );
    let aid = str_field(&a, "id");
    apply(&c, &a, &json!({})).unwrap();
    takeover(&c, "codex", true, None, None).await.unwrap();
    let switched = takeover(&c, "codex", false, None, None).await.unwrap();
    let id = backup(&switched["system"]);
    fs::remove_file(c.data.join("backups").join(id).join("workbench.json")).unwrap();
    let preview = || restore_preview(&c, id).unwrap();
    let old = preview();
    c.db.update_provider(
        aid,
        &json!({"baseUrl":"https://route.invalid/other-team/v1"}),
    )
    .unwrap();
    let new = preview();
    assert_ne!(
        old["summary"], new["summary"],
        "同主机不同服务路径不能显示为同一地址"
    );
    assert!(str_field(&new, "summary").contains("https://route.invalid/other-team/v1"));
    for path in [
        "token/abc-secret",
        "sk-abcdef12345",
        "%73%6b-abcdef12345",
        "key/fixture-private-data",
        KEY,
        "a4f5c9d78eab42a1b8fa026cfe88ef08",
        "other%2fteam",
        "private%3Ftoken%3Dx",
    ] {
        let url = format!("https://route.invalid/{path}/v1");
        c.db.update_provider(aid, &json!({"baseUrl":url})).unwrap();
        let v = preview();
        let summary = str_field(&v, "summary");
        assert!(!v.to_string().contains(path));
        assert!(summary.contains("隐藏"));
        assert!(summary.contains("route.invalid"));
    }
    let info = preview();
    for key in [
        "token",
        "private",
        "fixture",
        "abcdef",
        "a4f5c9d78eab42a1",
        "?",
        "%3F",
    ] {
        assert!(!info.to_string().contains(key));
    }
    crate::proxy::stop(&c).await.unwrap();
}

#[tokio::test]
async fn recovery_review_locks_hidden_route_and_rejects_change_before_confirmation() {
    let (_tmp, c) = fixture();
    test_port(&c);
    let f = Paths::new(&c);
    let a = provider(
        &c,
        "codex",
        json!({"name":"示例","model":"lab-alpha","baseUrl":"https://route.invalid/token/part-a/v1"}),
    );
    let aid = str_field(&a, "id");
    apply(&c, &a, &json!({})).unwrap();
    takeover(&c, "codex", true, None, None).await.unwrap();
    let off = takeover(&c, "codex", false, None, None).await.unwrap();
    let id = backup(&off["system"]);
    fs::remove_file(c.data.join("backups").join(id).join("workbench.json")).unwrap();
    let preview = || c.call("GET", "/api/desktop/backups/preview", json!({"id":id}));
    let first = preview().await.unwrap();
    assert!(!first.to_string().contains("part-a"));
    let n = c.db.backups(None).unwrap().len();
    let before = read(&f.codex);
    c.db.update_provider(
        aid,
        &json!({"baseUrl":"https://route.invalid/token/part-b/v1"}),
    )
    .unwrap();
    let other = preview().await.unwrap();
    assert!(!other.to_string().contains("part-b"));
    assert_ne!(first["review"], other["review"]);
    for kind in [
        "/api/desktop/backups/restore",
        "/api/desktop/backups/rescue",
    ] {
        let stale = c
            .call(
                "POST",
                kind,
                json!({"backupId":id,"review":first["review"]}),
            )
            .await
            .unwrap_err();
        assert_eq!(stale.status, 409);
        assert!(stale.message.contains("重新"));
        assert_eq!(read(&f.codex), before);
        assert_eq!(c.db.backups(None).unwrap().len(), n);
        assert_eq!(c.proxy_status().unwrap()["takeover"]["codex"], false);
        assert!(c.call("POST", kind, json!({"backupId":id})).await.is_err());
    }
    let done = c
        .call(
            "POST",
            "/api/desktop/backups/rescue",
            json!({"backupId":id,"review":other["review"]}),
        )
        .await
        .unwrap();
    assert_eq!(done["ok"], true);
    assert!(done["changed"] == true);
    assert_eq!(c.proxy_status().unwrap()["takeover"]["codex"], true);
    assert_eq!(n + 1, c.db.backups(None).unwrap().len());
    // 从恢复入口读取同一快照，确认语义仍会重新计算。
    let view = preview().await.unwrap();
    assert!(str_field(&view, "summary").contains("保持"));
    assert_ne!(view["review"], other["review"]);
    crate::proxy::stop(&c).await.unwrap();
}

#[tokio::test]
async fn deferred_synchronization_preserves_file_and_explains_which_model_will_change() {
    let (_tmp, c) = fixture();
    let path = Paths::new(&c).codex;
    test_port(&c);
    let a = provider(
        &c,
        "codex",
        json!({"name":"已保存","model":"lab-alpha","availableModels":["lab-alpha","lab-gamma"]}),
    );
    let aid = str_field(&a, "id");
    apply(&c, &a, &json!({})).unwrap();
    takeover(&c, "codex", true, None, None).await.unwrap();
    let original = read(&path);
    let saved =
        c.db.update_provider(aid, &json!({"model":"lab-gamma"}))
            .unwrap();
    let mut b = saved.clone();
    b["name"] = json!("下一条");
    b["model"] = json!("lab-beta");
    let b = c.db.create_provider(&b).unwrap();
    let switch = |p: &Value| format!("/api/providers/{}/activate", str_field(p, "id"));
    let change = c.call("POST", &switch(&b), json!({})).await.unwrap();
    let id = backup(&change["system"]);
    let info = restore_preview(&c, id).unwrap();
    assert!(str_field(&info, "summary").contains("下次同步将改用 lab-gamma"));
    c.call(
        "POST",
        "/api/desktop/backups/restore",
        json!({"backupId":id,"review":info["review"]}),
    )
    .await
    .unwrap();
    let live = observed(&c, "codex");
    assert_eq!(live["modelPending"], true);
    assert_eq!(live["modelOnSync"], "lab-gamma");
    assert_eq!(live["model"], "lab-alpha");
    assert_eq!(read(&path), original);
    c.call("POST", &switch(&saved), json!({})).await.unwrap();
    assert_eq!(observed(&c, "codex")["model"], "lab-gamma");
    assert_ne!(observed(&c, "codex")["modelPending"], true);
    crate::proxy::stop(&c).await.unwrap();
}

#[test]
fn b4a_live_and_managed_configuration_are_distinct_from_error_text() {
    let (_dir, c) = fixture();
    let f = Paths::new(&c);
    let path = r"C:\Users\中文 用户\模型\路径";
    let marker = crate::id().replace('-', "");
    let settings = |model: &str| {
        format!(
            "model = '{model}'\nmodel_provider = 'local'\n[model_providers.local]\nbase_url = 'https://example.invalid/v1'\nexperimental_bearer_token = '{marker}'\n"
        )
    };
    write(&f.codex, &settings(path));
    let state = observed(&c, "codex");
    assert_eq!(state["model"], path);
    assert_eq!(state["baseUrl"], "https://example.invalid/v1");
    assert!(!state.to_string().contains(&marker));
    write(&f.codex, &settings(&format!("本机-{marker}")));
    assert!(!observed(&c, "codex").to_string().contains(&marker));
    let cleaner = Secrets::collect(&c, &marker).unwrap();
    let url = "https://example.invalid/v1/file?format=json&download=1";
    let token = crate::id().replace('-', "");
    let source = format!("运行 \"{path}\" {url}\n{marker}\nX-API-Key: '{token}'");
    let clean = cleaner.clean(&source);
    assert!(clean.contains(path) && clean.contains(url));
    assert!(!clean.contains(&marker) && !clean.contains(&token));
    assert!(cleaner.clean(&clean) == clean);
    assert!(!http_base(url));
    let error = crate::Error::upstream(&source);
    assert!(!error.message.contains(path) && !error.message.contains(url));
    assert!(!crate::redact(path).contains("中文 用户"));
}
