//! 模式回归只使用临时主目录、合成配置和随机回环端口。不会加载真实登录或访问上游。
use super::*;
use crate::aggregation::is_alias;
use std::fs;
use tower::ServiceExt;

const PATH: &str = "/api/desktop/connection-mode";
const SECRET: &str = "fixture-test-credential";
const LOGIN: &str = r#"{"auth_mode":"chatgpt","tokens":{"access_token":"fixture-session","account_id":"fixture-team"}}"#;

fn isolated() -> (tempfile::TempDir, Core, Paths) {
    let root = tempfile::Builder::new()
        .prefix("qa-mode-")
        .tempdir()
        .unwrap();
    let core = Core::isolated(root.path()).unwrap();
    let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let mut cfg = core.db.get("proxySettings").unwrap();
    cfg["port"] = json!(listener.local_addr().unwrap().port());
    core.db.set("proxySettings", &cfg).unwrap();
    let paths = Paths::new(&core);
    (root, core, paths)
}

fn write(path: &Path, data: &str) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, data).unwrap();
}

fn read(path: &Path) -> String {
    fs::read_to_string(path).unwrap()
}

fn doc(path: &Path) -> Value {
    serde_json::from_str(&read(path)).unwrap()
}

fn add(core: &Core, app: &str, model: &str, current: bool) -> String {
    let p = core
        .db
        .create_provider(&json!({
            "appType":app, "protocol":crate::protocol_for(app), "model":model,
            "name":"同名分组", "apiKey":SECRET, "availableModels":[model,"second-text"],
            "baseUrl":format!("http://127.0.0.1:1/{}/v1", crate::id()),
        }))
        .unwrap();
    let id = str_field(&p, "id").to_owned();
    if current {
        core.db.set_current(app, &id).unwrap();
    }
    id
}

async fn view(c: &Core, app: &str) -> Value {
    c.call("GET", PATH, json!({"appType":app})).await.unwrap()
}

async fn change(c: &Core, app: &str, mode: &str) -> Value {
    let snapshot = view(c, app).await;
    let mut data = json!({"appType":app, "mode":mode, "version":snapshot["version"]});
    if mode == "aggregate" {
        data["providerIds"] = snapshot["providerIds"].clone();
    }
    c.call("POST", PATH, data).await.unwrap()
}

fn model_ids(snapshot: &Value) -> Vec<String> {
    snapshot["models"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| str_field(r, "id").to_owned())
        .collect()
}

fn slugs(f: &Paths) -> Vec<String> {
    doc(&f.catalog)["models"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| str_field(r, "slug").to_owned())
        .collect()
}

#[tokio::test]
async fn private_contract_no_selection_stale_or_untrusted_input() {
    let (_root, c, f) = isolated();
    for method in ["GET", "POST"] {
        let req = axum::http::Request::builder()
            .method(method)
            .uri(PATH)
            .header("Host", "127.0.0.1")
            .body(axum::body::Body::empty())
            .unwrap();
        assert_eq!(
            crate::api::router(c.clone())
                .oneshot(req)
                .await
                .unwrap()
                .status(),
            404
        );
    }
    let empty = view(&c, "codex").await;
    assert!(empty["currentProviderId"].is_null());
    assert_eq!(empty["models"], json!([]));
    assert!(
        c.call("GET", PATH, json!({"appType":"gpt-native"}))
            .await
            .is_err()
    );
    let p = add(&c, "codex", "gpt-test", true);
    let q = add(&c, "claude", "claude-test", false);
    let s = view(&c, "codex").await;
    assert_eq!(s["providerIds"], json!([p]));
    for text in [SECRET, "apiKey", "baseUrl", ".invalid", "maskedKey"] {
        assert!(!s.to_string().contains(text));
    }
    let preview = c
        .call("GET", PATH, json!({"appType":"codex","providerIds":[q,p]}))
        .await
        .unwrap();
    assert_eq!(preview["version"], s["version"]);
    assert_eq!(preview["providerIds"], json!([p, q]));
    assert!(!f.codex.exists());
    for ids in [
        json!([q]),
        json!([p, p]),
        json!([p, "invalid"]),
        json!([]),
        json!([p, 123]),
    ] {
        assert!(c.call("POST",PATH,json!({"appType":"codex","mode":"aggregate","providerIds":ids,"version":s["version"]})).await.is_err());
    }
    assert!(
        c.call(
            "POST",
            PATH,
            json!({"appType":"codex","mode":"route","version":s["version"],"providerIds":[p]})
        )
        .await
        .is_err()
    );
    c.db.update_provider(&p, &json!({"availableModels":["new-text"]}))
        .unwrap();
    assert_eq!(
        c.call(
            "POST",
            PATH,
            json!({"appType":"codex","mode":"route","version":s["version"]})
        )
        .await
        .unwrap_err()
        .status,
        409
    );
    let next = view(&c, "codex").await;
    write(&f.codex, "model='external'\n");
    assert_eq!(
        c.call(
            "POST",
            PATH,
            json!({"appType":"codex","mode":"direct","version":next["version"]})
        )
        .await
        .unwrap_err()
        .status,
        409
    );
    assert_eq!(read(&f.codex), "model='external'\n");
    assert_eq!(c.proxy_status().unwrap()["running"], false);
    assert!(c.db.backups(None).unwrap().is_empty());
}

#[tokio::test]
async fn official_to_direct_writes_and_official_restore_preserves_login() {
    let (_root, c, f) = isolated();
    let p = add(&c, "codex", "gpt-6.3-astra", true);
    add(&c, "codex", "gpt-6.3-astra", false);
    write(&f.auth, LOGIN);
    write(
        &f.codex,
        "model='official-choice'\n[projects.private]\ntrust_level='trusted'\n",
    );
    let official = view(&c, "codex").await;
    assert_eq!(official["official"], true);
    assert_eq!(official["mode"], "direct");
    assert!(
        c.call(
            "POST",
            "/api/proxy/takeover",
            json!({"appType":"codex","enable":true})
        )
        .await
        .is_err()
    );
    let direct = change(&c, "codex", "direct").await;
    assert_eq!(direct["system"]["applied"], true);
    let cfg = toml::parse(&read(&f.codex)).unwrap();
    assert_eq!(cfg["model_provider"], "custom");
    assert_eq!(
        cfg["model_providers"]["custom"]["base_url"],
        c.db.provider(&p).unwrap()["baseUrl"]
    );
    assert_eq!(cfg["model_catalog_json"], files::CATALOG);
    assert_eq!(read(&f.auth), LOGIN);
    assert_eq!(view(&c, "codex").await["official"], false);
    assert_eq!(c.proxy_status().unwrap()["running"], false);
    change(&c, "codex", "aggregate").await;
    let menu = slugs(&f);
    assert!(menu.iter().any(|m| is_alias(m)));
    let restored = switch_official(&c).unwrap();
    assert_eq!(read(&f.auth), LOGIN);
    assert_eq!(
        toml::parse(&read(&f.codex)).unwrap()["model"],
        "official-choice"
    );
    assert_eq!(c.db.get("connectionAggregates").unwrap(), json!({}));
    assert!(!slugs(&f).iter().any(|m| is_alias(m)));
    let id = str_field(&restored, "backupId");
    let preview = restore_preview(&c, id).unwrap();
    assert!(str_field(&preview, "summary").contains("聚合模式"));
    assert!(!preview.to_string().contains(SECRET));
    c.call(
        "POST",
        "/api/desktop/backups/restore",
        json!({"backupId":id,"review":preview["review"]}),
    )
    .await
    .unwrap();
    assert_eq!(view(&c, "codex").await["mode"], "aggregate");
    assert_eq!(slugs(&f), menu);
    switch_official(&c).unwrap();
    assert_eq!(
        toml::parse(&read(&f.codex)).unwrap()["model"],
        "official-choice"
    );
    assert_eq!(read(&f.auth), LOGIN);
    c.close().await;
}

#[tokio::test]
async fn codex_switch_on_existing_takeover_clear_and_restore() {
    let (_root, c, f) = isolated();
    let p = add(&c, "codex", "gpt-6.3-astra", true);
    let q = add(&c, "codex", "gpt-6.3-astra", false);
    let other = add(&c, "gpt-native", "gpt-6.3-astra", true);
    let rule = json!([{"sourceClient":"codex","sourceModel":"manual-choice","targetProviderId":p,"targetModel":"gpt-6.3-astra","enabled":true}]);
    c.db.set("modelRoutes", &rule).unwrap();
    c.db.set("codexIncludeRoutedModels", &json!(true)).unwrap();
    let route = change(&c, "codex", "route").await;
    let first = route["system"]["backupId"].clone();
    assert!(slugs(&f).iter().any(|m| m == "manual-choice"));
    let a = view(&c, "codex").await;
    let switched = c.call("POST",PATH,json!({"appType":"codex","mode":"aggregate","providerIds":[p,q,other],"version":a["version"]})).await.unwrap();
    assert_eq!(switched["proxy"]["running"], true);
    let s = view(&c, "codex").await;
    assert_eq!(s["mode"], "aggregate");
    assert_eq!(s["providerIds"], json!([p, q, other]));
    let expected = model_ids(&s);
    assert_eq!(slugs(&f), expected);
    let catalog = doc(&f.catalog);
    let rows = catalog["models"].as_array().unwrap();
    let mut labels = HashSet::new();
    for (entry, model) in rows.iter().zip(s["models"].as_array().unwrap()) {
        assert_eq!(entry["display_name"], model["displayName"]);
        assert!(str_field(entry, "description").contains(str_field(model, "displayName")));
        assert!(labels.insert(str_field(entry, "display_name")));
    }
    assert_eq!(rows[0]["slug"], "gpt-6.3-astra");
    for (model, entry) in s["models"].as_array().unwrap().iter().zip(rows) {
        let provider = s["providers"]
            .as_array()
            .unwrap()
            .iter()
            .find(|p| p["id"] == model["providerId"])
            .unwrap();
        let marker = str_field(provider, "sourceTag");
        assert_eq!(marker.len(), 8);
        assert_eq!(model["sourceTag"], marker);
        assert_eq!(
            entry["display_name"],
            format!("{} · 同名分组 [{marker}]", str_field(model, "model"))
        );
    }
    assert!(str_field(&rows[2], "display_name").contains("同名分组 ["));
    assert_eq!(expected.iter().filter(|id| is_alias(id)).count(), 4);
    assert!(!read(&f.catalog).contains("manual-choice"));
    assert_eq!(
        c.db.get("proxyOriginalConfigs").unwrap()["codex"]["backupId"],
        first
    );
    assert!(c.db.delete_provider(&q).is_err());
    assert!(!read(&f.codex).contains(SECRET));
    assert_eq!(doc(&f.auth)["OPENAI_API_KEY"], LOCAL_KEY);
    c.call("POST", "/api/routes/clear-codex-catalog", json!({}))
        .await
        .unwrap();
    assert_eq!(slugs(&f), expected);
    c.call("POST", "/api/routes/sync-codex-catalog", json!({}))
        .await
        .unwrap();
    assert_eq!(slugs(&f), expected);
    let to_route = change(&c, "codex", "route").await;
    assert_eq!(view(&c, "codex").await["mode"], "route");
    assert!(slugs(&f).iter().any(|m| m == "manual-choice"));
    assert!(!slugs(&f).iter().any(|m| is_alias(m)));
    assert!(!read(&f.catalog).contains("同名分组"));
    assert!(!read(&f.catalog).contains("Phuket Switch 聚合"));
    restore(&c, str_field(&to_route["system"], "backupId")).unwrap();
    assert_eq!(slugs(&f), expected);
    assert_eq!(view(&c, "codex").await["mode"], "aggregate");
    let off = c
        .call(
            "POST",
            "/api/proxy/takeover",
            json!({"appType":"codex","enable":false}),
        )
        .await
        .unwrap();
    assert_eq!(off["proxy"]["takeover"]["codex"], false);
    assert_eq!(c.db.get("connectionAggregates").unwrap(), json!({}));
    assert!(!slugs(&f).iter().any(|m| is_alias(m)));
    assert_eq!(c.db.get("modelRoutes").unwrap(), rule);
    assert_eq!(doc(&f.auth)["OPENAI_API_KEY"], SECRET);
    let id = str_field(&off["system"], "backupId");
    restore(&c, id).unwrap();
    assert_eq!(view(&c, "codex").await["providerIds"], json!([p, q, other]));
    assert_eq!(slugs(&f), expected);
    change(&c, "codex", "direct").await;
    c.db.delete_provider(&q).unwrap();
    assert!(restore_preview(&c, id).is_err());
    assert_eq!(view(&c, "codex").await["mode"], "direct");
    c.close().await;
}

#[tokio::test]
async fn failed_write_rolls_back_files_state_and_listener() {
    let (_root, c, f) = isolated();
    add(&c, "codex", "gpt-primary", true);
    add(&c, "codex", "gpt-foreign", false);
    write(&f.catalog, r#"{"models":{}}"#);
    for running in [false, true] {
        if running {
            crate::proxy::start(&c).await.unwrap();
        }
        let s = view(&c, "codex").await;
        assert!(c.call("POST",PATH,json!({"appType":"codex","mode":"aggregate","providerIds":s["providerIds"],"version":s["version"]})).await.is_err());
        assert!(!f.codex.exists() && !f.auth.exists());
        assert_eq!(c.proxy_status().unwrap()["running"], running);
        assert_eq!(c.db.get("connectionAggregates").unwrap(), json!({}));
    }
    write(&f.catalog, r#"{"models":[]}"#);
    change(&c, "codex", "aggregate").await;
    let before = (read(&f.codex), read(&f.catalog), read(&f.auth));
    let p = c.db.current("codex").unwrap().unwrap();
    let mut plan = provider_plan(&c, &p, &json!({})).unwrap();
    plan.toggle = Some(("codex".to_owned(), None));
    plan.members = Some(Vec::new());
    plan.fail_at = Some(1);
    assert!(
        plan.commit(&c, "codex", "模拟中途失败", Policy::default())
            .is_err()
    );
    assert_eq!((read(&f.codex), read(&f.catalog), read(&f.auth)), before);
    assert_eq!(view(&c, "codex").await["mode"], "aggregate");
    c.close().await;
}

#[tokio::test]
async fn claude_cli_discovery_preference_desktop_and_backup_round_trip() {
    for pref in [None, Some(json!("0")), Some(json!("1")), Some(json!(false))] {
        let (_root, c, f) = isolated();
        let p = add(&c, "claude", "claude-sonnet", true);
        let q = add(&c, "claude", "claude-sonnet", false);
        let mut cli =
            json!({"user":"保留","env":{"OTHER":"ok","ANTHROPIC_DEFAULT_OPUS_MODEL":"keep-opus"}});
        if let Some(value) = &pref {
            cli["env"][claude::DISCOVERY] = value.clone();
        }
        write(&f.claude, &cli.to_string());
        let owned = json!([{"name":"claude-sonnet","labelOverride":"我的模型","extra":"手工选项"},{"name":"unmanaged","supports1m":false}]);
        let foreign = f.meta.with_file_name("user.json");
        let external = json!({"inferenceModels":owned,"user":"untouched"}).to_string();
        write(&foreign, &external);
        write(
            &f.meta,
            r#"{"appliedId":"user","entries":[{"id":"user","name":"原有配置"}]}"#,
        );
        let enter = change(&c, "claude-desktop", "aggregate").await;
        let root = str_field(&enter["proxy"], "baseUrl");
        let s = view(&c, "claude").await;
        assert_eq!(s["providerIds"], json!([p, q]));
        let env = doc(&f.claude)["env"].clone();
        assert_eq!(env["ANTHROPIC_BASE_URL"], format!("{root}/claude"));
        assert_eq!(env[claude::DISCOVERY], "1");
        assert_eq!(env["ANTHROPIC_DEFAULT_OPUS_MODEL"], "keep-opus");
        assert_eq!(env["OTHER"], "ok");
        let desktop = doc(&f.profile);
        assert_eq!(
            desktop["inferenceGatewayBaseUrl"],
            format!("{root}/claude-desktop")
        );
        assert_eq!(desktop["inferenceModels"][0], owned[0]);
        assert_eq!(desktop["inferenceModels"][1], owned[1]);
        let menu = desktop["inferenceModels"].as_array().unwrap();
        for id in model_ids(&s) {
            assert_eq!(menu.iter().filter(|v| v["name"] == id).count(), 1);
        }
        assert_eq!(live(&c).unwrap()[0]["warnings"], json!([]));
        assert_eq!(live(&c).unwrap()[0]["providerId"], p);
        change(&c, "claude", "aggregate").await;
        assert_eq!(
            doc(&f.profile)["inferenceModels"],
            desktop["inferenceModels"]
        );
        let route = change(&c, "claude", "route").await;
        assert_eq!(doc(&f.claude)["env"]["ANTHROPIC_BASE_URL"], root);
        assert_eq!(doc(&f.claude)["env"].get(claude::DISCOVERY), pref.as_ref());
        assert_eq!(doc(&f.profile)["inferenceModels"], owned);
        assert!(!read(&f.claude).contains("pks-ag-"));
        restore(&c, str_field(&route["system"], "backupId")).unwrap();
        assert_eq!(doc(&f.claude)["env"][claude::DISCOVERY], "1");
        assert_eq!(view(&c, "claude").await["mode"], "aggregate");
        assert_eq!(
            doc(&f.profile)["inferenceModels"],
            desktop["inferenceModels"]
        );
        c.call(
            "POST",
            "/api/proxy/takeover",
            json!({"appType":"claude-desktop","enable":false}),
        )
        .await
        .unwrap();
        assert_eq!(doc(&f.claude)["env"].get(claude::DISCOVERY), pref.as_ref());
        assert_eq!(doc(&f.profile)["inferenceModels"], owned);
        assert_eq!(read(&foreign), external);
        assert_eq!(c.db.get("connectionAggregates").unwrap(), json!({}));
        c.close().await;
    }
}

#[tokio::test]
async fn claude_cli_original_default_survives_aggregate_and_restore() {
    for (previous, mode) in [(Some("claude-opus"), "direct"), (None, "route")] {
        let (root, c, f) = isolated();
        add(&c, "claude", "claude-sonnet", true);
        let other = add(&c, "claude", "claude-haiku", false);
        let mut cli = json!({"env":{"UNRELATED":"fixture-ignored"}});
        if let Some(name) = previous {
            cli["env"]["ANTHROPIC_MODEL"] = json!(name);
        }
        write(&f.claude, &cli.to_string());
        change(&c, "claude", "aggregate").await;
        assert_eq!(doc(&f.claude)["env"]["ANTHROPIC_MODEL"], "claude-sonnet");
        change(&c, "claude", "aggregate").await;
        c.call(
            "POST",
            &format!("/api/providers/{other}/activate"),
            json!({}),
        )
        .await
        .unwrap();
        assert_eq!(doc(&f.claude)["env"]["ANTHROPIC_MODEL"], "claude-haiku");
        let exit = change(&c, "claude", mode).await;
        assert_eq!(
            doc(&f.claude)["env"].get("ANTHROPIC_MODEL"),
            cli["env"].get("ANTHROPIC_MODEL")
        );
        let backup = str_field(&exit["system"], "backupId");
        let meta = read(&c.data.join("backups").join(backup).join("workbench.json"));
        assert!(!meta.contains("fixture-ignored") && !meta.contains(SECRET));
        restore(&c, backup).unwrap();
        assert_eq!(doc(&f.claude)["env"]["ANTHROPIC_MODEL"], "claude-haiku");
        c.close().await;
        drop(c);
        let c = Core::isolated(root.path()).unwrap();
        c.call(
            "POST",
            "/api/proxy/takeover",
            json!({"appType":"claude-desktop","enable":false}),
        )
        .await
        .unwrap();
        assert_eq!(
            doc(&f.claude)["env"].get("ANTHROPIC_MODEL"),
            cli["env"].get("ANTHROPIC_MODEL")
        );
        assert_eq!(doc(&f.claude)["env"]["UNRELATED"], "fixture-ignored");
        c.close().await;
    }
}

#[tokio::test]
async fn claude_cli_manual_edits_and_missing_family_mapping_survive_refresh() {
    let (_root, c, f) = isolated();
    let main = add(&c, "claude", "claude-sonnet", true);
    let other = add(&c, "claude", "claude-other", false);
    c.db.update_provider(
        &main,
        &json!({"claudeModelMap":{
            "opus":"claude-new-opus","sonnet":"claude-new-sonnet","haiku":"claude-new-haiku"
        }}),
    )
    .unwrap();
    write(
        &f.claude,
        r#"{"env":{"ANTHROPIC_MODEL":"claude-opus","ANTHROPIC_DEFAULT_OPUS_MODEL":"opus[1m]","ANTHROPIC_DEFAULT_SONNET_MODEL":"original-sonnet","USER_PREF":"keep"}} "#,
    );
    change(&c, "claude", "aggregate").await;
    let mut cli = doc(&f.claude);
    let env = &mut cli["env"];
    assert_eq!(env["ANTHROPIC_MODEL"], "claude-sonnet");
    assert_eq!(env["ANTHROPIC_DEFAULT_OPUS_MODEL"], "claude-new-opus");
    assert_eq!(env["ANTHROPIC_DEFAULT_HAIKU_MODEL"], "claude-new-haiku");
    env["ANTHROPIC_MODEL"] = json!("claude-manual");
    env.as_object_mut()
        .unwrap()
        .remove("ANTHROPIC_DEFAULT_SONNET_MODEL");
    env.as_object_mut()
        .unwrap()
        .remove("ANTHROPIC_CUSTOM_MODEL_OPTION");
    write(&f.claude, &cli.to_string());
    refresh_catalog(&c, std::slice::from_ref(&main)).unwrap();
    let refreshed = doc(&f.claude);
    assert_eq!(refreshed["env"]["ANTHROPIC_MODEL"], "claude-manual");
    assert!(
        refreshed["env"]
            .get("ANTHROPIC_DEFAULT_SONNET_MODEL")
            .is_none()
    );
    assert!(
        refreshed["env"]
            .get("ANTHROPIC_CUSTOM_MODEL_OPTION")
            .is_none()
    );
    c.call(
        "POST",
        &format!("/api/providers/{other}/activate"),
        json!({}),
    )
    .await
    .unwrap();
    let changed = doc(&f.claude);
    assert_eq!(changed["env"]["ANTHROPIC_DEFAULT_OPUS_MODEL"], "opus[1m]");
    assert!(
        changed["env"]
            .get("ANTHROPIC_DEFAULT_HAIKU_MODEL")
            .is_none()
    );
    change(&c, "claude", "direct").await;
    let exited = doc(&f.claude);
    assert_eq!(exited["env"]["USER_PREF"], "keep");
    assert_eq!(exited["env"]["ANTHROPIC_MODEL"], "claude-manual");
    assert_eq!(exited["env"]["ANTHROPIC_DEFAULT_OPUS_MODEL"], "opus[1m]");
    assert!(exited["env"].get("ANTHROPIC_DEFAULT_HAIKU_MODEL").is_none());
    assert!(
        exited["env"]
            .get("ANTHROPIC_DEFAULT_SONNET_MODEL")
            .is_none()
    );
    c.close().await;
}

#[tokio::test]
async fn claude_cli_explicit_maps_still_resolve_and_failed_exit_is_atomic() {
    let (_root, c, f) = isolated();
    let p = add(&c, "claude", "claude-sonnet", true);
    c.db.update_provider(
        &p,
        &json!({"claudeModelMap":{"defaultModel":"vendor/sonnet","opus":"vendor/opus"}}),
    )
    .unwrap();
    write(&f.claude, r#"{"env":{"ANTHROPIC_MODEL":"claude-opus"}}"#);
    write(&f.meta, "{}");
    change(&c, "claude", "aggregate").await;
    let cli = doc(&f.claude);
    for key in ["ANTHROPIC_MODEL", "ANTHROPIC_DEFAULT_OPUS_MODEL"] {
        assert!(is_alias(str_field(&cli["env"], key)));
    }
    let before = c.db.get("proxyOriginalConfigs").unwrap();
    let mut plan = provider_plan(&c, &c.db.provider(&p).unwrap(), &json!({})).unwrap();
    plan.toggle = Some(("claude".to_owned(), None));
    plan.members = Some(Vec::new());
    plan.fail_at = Some(1);
    assert!(
        plan.commit(&c, "claude", "模拟解除接管失败", Policy::default())
            .is_err()
    );
    assert_eq!(doc(&f.claude), cli);
    assert_eq!(c.db.get("proxyOriginalConfigs").unwrap(), before);
    change(&c, "claude", "direct").await;
    let cli = doc(&f.claude);
    assert_eq!(cli["env"]["ANTHROPIC_MODEL"], "vendor/sonnet");
    assert_eq!(cli["env"]["ANTHROPIC_DEFAULT_OPUS_MODEL"], "vendor/opus");
    assert!(!read(&f.claude).contains("pks-ag-"));
    c.close().await;
}

#[tokio::test]
async fn claude_cli_defaults_do_not_leak_across_official_or_replay_untrusted_fields() {
    let (_root, c, f) = isolated();
    add(&c, "codex", "gpt-primary", true);
    add(&c, "claude", "claude-sonnet", true);
    write(&f.auth, LOGIN);
    write(&f.codex, "model='official-choice'\n");
    write(&f.claude, r#"{"env":{"ANTHROPIC_MODEL":"claude-opus"}}"#);
    change(&c, "claude", "aggregate").await;
    let cli = read(&f.claude);
    change(&c, "codex", "aggregate").await;
    switch_official(&c).unwrap();
    assert_eq!(read(&f.claude), cli);
    assert_eq!(read(&f.auth), LOGIN);
    assert_eq!(
        toml::parse(&read(&f.codex)).unwrap()["model"],
        "official-choice"
    );
    let route = change(&c, "claude", "route").await;
    assert_eq!(doc(&f.claude)["env"]["ANTHROPIC_MODEL"], "claude-opus");
    assert!(
        c.db.get("proxyOriginalConfigs").unwrap()["claude"]
            .get("aggregateDefaults")
            .is_none()
    );
    let id = str_field(&route["system"], "backupId");
    let file = c.data.join("backups").join(id).join("workbench.json");
    let original = doc(&file);
    let mut broken = original.clone();
    broken["aggregate"]["defaults"]["ANTHROPIC_AUTH_TOKEN"] = json!({"written":"invalid"});
    write(&file, &broken.to_string());
    assert_eq!(restore_preview(&c, id).unwrap_err().status, 409);
    write(&file, &original.to_string());
    let review = restore_preview(&c, id).unwrap();
    broken = original.clone();
    broken["aggregate"]["defaults"]["ANTHROPIC_MODEL"]["before"] = json!("substitution");
    write(&file, &broken.to_string());
    assert_eq!(
        c.call(
            "POST",
            "/api/desktop/backups/restore",
            json!({"backupId":id,"review":review["review"]})
        )
        .await
        .unwrap_err()
        .status,
        409
    );
    write(&file, &original.to_string());
    restore(&c, id).unwrap();
    let mut edited = doc(&f.claude);
    edited["env"]
        .as_object_mut()
        .unwrap()
        .remove("ANTHROPIC_MODEL");
    write(&f.claude, &edited.to_string());
    change(&c, "claude", "route").await;
    assert!(doc(&f.claude)["env"].get("ANTHROPIC_MODEL").is_none());
    c.close().await;
}

#[tokio::test]
async fn codex_implicit_default_returns_to_prior_choice_and_official_login() {
    let (_root, c, f) = isolated();
    let p = add(&c, "codex", "gpt-sonnet-test", true);
    c.db.update_provider(&p, &json!({"model":null})).unwrap();
    write(&f.auth, LOGIN);
    write(&f.codex, "model='second-text'\n");
    change(&c, "codex", "aggregate").await;
    assert_eq!(
        toml::parse(&read(&f.codex)).unwrap()["model"],
        "gpt-sonnet-test"
    );
    c.call(
        "PUT",
        &format!("/api/providers/{p}"),
        json!({"availableModels":["fresh-text","second-text"]}),
    )
    .await
    .unwrap();
    assert_eq!(toml::parse(&read(&f.codex)).unwrap()["model"], "fresh-text");
    let off = change(&c, "codex", "route").await;
    assert_eq!(
        toml::parse(&read(&f.codex)).unwrap()["model"],
        "second-text"
    );
    restore(&c, str_field(&off["system"], "backupId")).unwrap();
    change(&c, "codex", "direct").await;
    assert_eq!(
        toml::parse(&read(&f.codex)).unwrap()["model"],
        "second-text"
    );
    change(&c, "codex", "aggregate").await;
    switch_official(&c).unwrap();
    assert_eq!(
        toml::parse(&read(&f.codex)).unwrap()["model"],
        "second-text"
    );
    assert_eq!(read(&f.auth), LOGIN);
    assert!(
        c.db.get("proxyOriginalConfigs")
            .unwrap()
            .get("codex")
            .is_none()
    );
    c.close().await;
}

#[tokio::test]
async fn google_only_discovered_models_do_not_leak_temporary_defaults() {
    for previous in [Some("my-gemini"), None] {
        let (_root, c, f) = isolated();
        let mut settings = json!({"user":"keep"});
        let mut env = "KEEP='user\r\nGEMINI_MODEL=not-a-setting'\r\n".to_owned();
        if let Some(old) = previous {
            settings["model"] = json!(old);
            env.push_str(&format!("export GEMINI_MODEL={old} # 保留\r\n"));
        }
        write(&f.env, &env);
        write(&f.agy, &settings.to_string());
        for app in ["gemini", "antigravity"] {
            let id = add(&c, app, "gemini-default", true);
            c.db.update_provider(&id, &json!({"model":null})).unwrap();
            change(&c, app, "aggregate").await;
            change(&c, app, "route").await;
        }
        let actual = google::parse_env(&read(&f.env)).unwrap();
        assert_eq!(actual.get("GEMINI_MODEL").and_then(Value::as_str), previous);
        assert_eq!(actual["KEEP"], "user\r\nGEMINI_MODEL=not-a-setting");
        assert_eq!(doc(&f.agy).get("model"), settings.get("model"));
        assert_eq!(doc(&f.agy)["user"], "keep");
        if previous.is_some() {
            assert!(read(&f.env).contains("# 保留"));
        }
        c.close().await;
    }
}

#[tokio::test]
async fn claude_edited_discovery_and_unmanaged_cli_choices_survive_exit() {
    let (_root, c, f) = isolated();
    add(&c, "claude", "claude-opus", true);
    add(&c, "claude", "claude-haiku", false);
    write(
        &f.claude,
        r#"{"env":{"ANTHROPIC_CUSTOM_MODEL_OPTION":"my-choice"}}"#,
    );
    change(&c, "claude", "aggregate").await;
    let mut cli = doc(&f.claude);
    assert_eq!(cli["env"]["ANTHROPIC_CUSTOM_MODEL_OPTION"], "my-choice");
    cli["env"][claude::DISCOVERY] = json!("0");
    write(&f.claude, &cli.to_string());
    change(&c, "claude", "direct").await;
    assert_eq!(doc(&f.claude)["env"][claude::DISCOVERY], "0");
    assert_eq!(
        doc(&f.claude)["env"]["ANTHROPIC_CUSTOM_MODEL_OPTION"],
        "my-choice"
    );
    assert!(!f.meta.exists());
    c.close().await;
}

#[tokio::test]
async fn switch_primary_refresh_secondary_rollback_and_restart() {
    let (root, c, f) = isolated();
    let p = add(&c, "codex", "vendor/base", true);
    let q = add(&c, "codex", "gpt-secondary", false);
    let r = add(&c, "codex", "gpt-excluded", false);
    let init = view(&c, "codex").await;
    c.call(
        "POST",
        PATH,
        json!({"appType":"codex","mode":"aggregate","providerIds":[p,q],"version":init["version"]}),
    )
    .await
    .unwrap();
    let original = view(&c, "codex").await;
    assert!(is_alias(str_field(&original["models"][0], "id")));
    assert_eq!(
        toml::parse(&read(&f.codex)).unwrap()["model"],
        original["models"][0]["id"]
    );
    let url = |id: &str| format!("/api/providers/{id}/activate");
    assert_eq!(
        c.call("POST", &url(&r), json!({}))
            .await
            .unwrap_err()
            .status,
        409
    );
    assert_eq!(
        c.call("POST", &url(&q), json!({"applyToSystem":false}))
            .await
            .unwrap_err()
            .status,
        409
    );
    assert_eq!(c.db.current("codex").unwrap().unwrap()["id"], p);
    let switched = c.call("POST", &url(&q), json!({})).await.unwrap();
    let s = view(&c, "codex").await;
    assert_eq!(s["currentProviderId"], q);
    assert_eq!(s["providerIds"], json!([q, p]));
    assert_eq!(s["models"][0]["id"], "gpt-secondary");
    assert_eq!(slugs(&f), model_ids(&s));
    restore(&c, str_field(&switched["system"], "backupId")).unwrap();
    assert_eq!(view(&c, "codex").await["currentProviderId"], p);
    assert_eq!(slugs(&f), model_ids(&original));
    let updated = format!("/api/providers/{q}");
    c.call("PUT", &updated, json!({"availableModels":["fresh-text"]}))
        .await
        .unwrap();
    let latest = view(&c, "codex").await;
    assert_eq!(slugs(&f), model_ids(&latest));
    assert!(
        latest["models"]
            .as_array()
            .unwrap()
            .iter()
            .any(|m| m["model"] == "fresh-text")
    );
    let valid = read(&f.catalog);
    write(&f.catalog, "{\"models\":false}");
    assert!(
        c.call(
            "PUT",
            &updated,
            json!({"availableModels":["should-rollback"]})
        )
        .await
        .is_err()
    );
    assert_eq!(
        c.db.provider(&q).unwrap()["availableModels"],
        json!(["fresh-text"])
    );
    write(&f.catalog, &valid);
    c.close().await;
    drop(c);
    let c = Core::isolated(root.path()).unwrap();
    let saved = view(&c, "codex").await;
    assert_eq!(saved["mode"], "aggregate");
    assert_eq!(saved["providerIds"], json!([p, q]));
    assert_eq!(slugs(&f), model_ids(&saved));
    assert_eq!(saved["running"], false);
    let resumed = change(&c, "codex", "aggregate").await;
    assert_eq!(resumed["proxy"]["running"], true);
    change(&c, "codex", "direct").await;
    assert_eq!(
        toml::parse(&read(&f.codex)).unwrap()["model"],
        "vendor/base"
    );
    assert!(!slugs(&f).iter().any(|m| is_alias(m)));
    c.close().await;
}

async fn discovered(url: &str) -> Vec<String> {
    assert!(url.starts_with("http://127.0.0.1:"));
    let client = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(std::time::Duration::from_secs(3))
        .build()
        .unwrap();
    // 仅请求测试自己的本机代理，无版本头、认证、推理请求和外部连接。
    let v: Value = client
        .get(url)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(!v.to_string().contains(SECRET));
    if let Some(rows) = v["models"].as_array() {
        rows.iter()
            .map(|row| {
                str_field(row, "name")
                    .strip_prefix("models/")
                    .unwrap()
                    .to_owned()
            })
            .collect()
    } else {
        v["data"]
            .as_array()
            .unwrap()
            .iter()
            .map(|row| str_field(row, "id").to_owned())
            .collect()
    }
}

#[tokio::test]
async fn discovery_matches_menus_across_five_clients_and_scoped_refresh() {
    let (_root, c, f) = isolated();
    write(&f.meta, "{}");
    write(&f.claude, "{}");
    write(&f.env, "KEEP=1\n");
    write(
        &f.agy,
        r#"{"user":true,"customModelsConfig":{"customModels":{"mine":{"label":"原有","modelName":"gemini-api://example.invalid/v1beta/models/mine"}}}}"#,
    );
    write(&f.patch, "- id: foreign\n  name: keep\n");
    for (app, main, secondary) in [
        ("codex", "gpt-main", "gpt-other"),
        ("claude", "claude-main", "claude-other"),
        ("deepseek-harness", "gpt-dsh", "gpt-other-dsh"),
        ("gemini", "gemini-main", "gemini-other"),
        ("antigravity", "gemini-agy", "gemini-other-agy"),
    ] {
        add(&c, app, main, true);
        add(&c, app, secondary, false);
        change(&c, app, "aggregate").await;
    }
    let toml = toml::parse(&read(&f.codex)).unwrap();
    let codex = str_field(&toml["model_providers"]["custom"], "base_url");
    let env = google::parse_env(&read(&f.env)).unwrap();
    let claude = doc(&f.claude);
    let desktop = doc(&f.profile);
    let dsh: serde_yaml::Value = serde_yaml::from_str(&read(&f.patch)).unwrap();
    let dsh_provider = &dsh[1]["config"]["providers"]["phuket-switch"];
    assert_eq!(dsh[0]["name"], "keep");
    let dsh_url = dsh_provider["baseURL"].as_str().unwrap();
    let agy_base = format!(
        "{}/antigravity",
        str_field(&c.proxy_status().unwrap(), "baseUrl")
    );
    for (app, url) in [
        ("codex", format!("{codex}/models")),
        (
            "claude",
            format!(
                "{}/v1/models",
                str_field(&claude["env"], "ANTHROPIC_BASE_URL")
            ),
        ),
        (
            "claude",
            format!(
                "{}/v1/models",
                str_field(&desktop, "inferenceGatewayBaseUrl")
            ),
        ),
        ("deepseek-harness", format!("{dsh_url}/models")),
        (
            "gemini",
            format!(
                "{}/v1beta/models",
                str_field(&env, "GOOGLE_GEMINI_BASE_URL")
            ),
        ),
        ("antigravity", format!("{agy_base}/v1beta/models")),
    ] {
        let group = view(&c, app).await;
        let ids = model_ids(&group);
        assert_eq!(discovered(&url).await, ids, "{app}");
        match app {
            "codex" => assert_eq!(slugs(&f), ids),
            "claude" => assert_eq!(
                desktop["inferenceModels"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|m| str_field(m, "name"))
                    .collect::<Vec<_>>(),
                ids
            ),
            "deepseek-harness" => assert_eq!(
                dsh_provider["models"]
                    .as_sequence()
                    .unwrap()
                    .iter()
                    .map(|m| m["id"].as_str().unwrap())
                    .collect::<Vec<_>>(),
                ids
            ),
            "antigravity" => {
                let d = doc(&f.agy);
                let menu = &d["customModelsConfig"]["customModels"];
                assert_eq!(menu["mine"]["label"], "原有");
                for id in &ids {
                    assert!(str_field(&menu[id], "modelName").ends_with(&format!("/models/{id}")));
                }
            }
            "gemini" => {
                assert_eq!(env["GEMINI_MODEL"], ids[0]);
                assert_eq!(env["KEEP"], "1");
                assert!(doc(&f.gemini).get("customModelsConfig").is_none());
            }
            _ => unreachable!(),
        }
    }
    let untouched = (read(&f.codex), read(&f.catalog), read(&f.auth));
    for app in ["gemini", "antigravity", "deepseek-harness", "claude"] {
        let group = view(&c, app).await;
        let id = group["providerIds"][1].as_str().unwrap();
        let model = format!("fresh-{app}");
        c.call(
            "PUT",
            &format!("/api/providers/{id}"),
            json!({"availableModels":[model]}),
        )
        .await
        .unwrap();
        let updated = view(&c, app).await;
        let alias = updated["models"]
            .as_array()
            .unwrap()
            .iter()
            .find(|m| m["model"] == model)
            .unwrap()["id"]
            .as_str()
            .unwrap();
        assert!(is_alias(alias));
        match app {
            "claude" => assert!(read(&f.profile).contains(alias)),
            "deepseek-harness" => assert!(read(&f.patch).contains(alias)),
            "antigravity" => assert!(read(&f.agy).contains(alias)),
            _ => assert!(
                discovered(&format!(
                    "{}/v1beta/models",
                    str_field(&env, "GOOGLE_GEMINI_BASE_URL")
                ))
                .await
                .contains(&alias.to_owned())
            ),
        }
        assert_eq!((read(&f.codex), read(&f.catalog), read(&f.auth)), untouched);
        let off = change(&c, app, "direct").await;
        assert_eq!(view(&c, app).await["mode"], "direct");
        let file = match app {
            "claude" => &f.profile,
            "deepseek-harness" => &f.patch,
            "antigravity" => &f.agy,
            _ => &f.env,
        };
        assert!(!read(file).contains("pks-ag-"));
        restore(&c, str_field(&off["system"], "backupId")).unwrap();
        assert_eq!(view(&c, app).await["mode"], "aggregate");
        if app != "gemini" {
            assert!(read(file).contains(alias));
        }
        change(&c, app, "route").await;
        assert!(!read(file).contains("pks-ag-"));
    }
    assert_eq!(view(&c, "codex").await["mode"], "aggregate");
    assert_eq!(
        c.db.get("connectionAggregates")
            .unwrap()
            .as_object()
            .unwrap()
            .len(),
        1
    );
    c.close().await;
}

#[tokio::test]
async fn stale_members_are_repairable_and_aliases_cannot_be_saved_as_models() {
    let (_root, c, f) = isolated();
    let p = add(&c, "codex", "gpt-main", true);
    let q = add(&c, "codex", "gpt-alt", false);
    change(&c, "codex", "aggregate").await;
    let s = view(&c, "codex").await;
    let alias = model_ids(&s).into_iter().find(|id| is_alias(id)).unwrap();
    let edit = format!("/api/providers/{q}");
    for patch in [json!({"availableModels":[alias]}), json!({"model":alias})] {
        assert!(c.call("PUT", &edit, patch).await.is_err());
    }
    assert!(c.call("PUT","/api/routes",json!({"rules":[{"sourceClient":"codex","sourceModel":alias,"targetModel":"gpt-main","targetProviderId":p,"enabled":true}]})).await.is_err());
    c.db.set("connectionAggregates", &json!({"codex":[p,"removed"]}))
        .unwrap();
    let broken = view(&c, "codex").await;
    assert_eq!(broken["mode"], "aggregate");
    assert_eq!(broken["models"], json!([]));
    let fixed = c
        .call("GET", PATH, json!({"appType":"codex","providerIds":[p,q]}))
        .await
        .unwrap();
    assert_eq!(fixed["version"], broken["version"]);
    c.call("POST",PATH,json!({"appType":"codex","mode":"aggregate","providerIds":[p,q],"version":broken["version"]})).await.unwrap();
    assert_eq!(slugs(&f), model_ids(&fixed));
    c.db.set("connectionAggregates", &json!({"codex":[p,"removed"]}))
        .unwrap();
    change(&c, "codex", "direct").await;
    assert_eq!(c.db.get("connectionAggregates").unwrap(), json!({}));
    assert!(!read(&f.catalog).contains("pks-ag-"));
    c.close().await;
}

#[tokio::test]
async fn aggregate_speed_is_pinned_and_does_not_replace_previous_preference() {
    let (_root, c, f) = isolated();
    add(&c, "codex", "gpt-6.3-astra", true);
    let mut fast = c.db.get("fastMode").unwrap();
    fast["speedMode"] = json!("ultrafast");
    fast["serviceTier"] = json!("ultrafast");
    c.db.set("fastMode", &fast).unwrap();
    change(&c, "codex", "aggregate").await;
    assert_eq!(
        toml::parse(&read(&f.codex)).unwrap()["service_tier"],
        "default"
    );
    assert!(!read(&f.catalog).contains("ultrafast"));
    assert_eq!(c.db.get("fastMode").unwrap(), fast);
    let route = change(&c, "codex", "route").await;
    assert_eq!(
        toml::parse(&read(&f.codex)).unwrap()["service_tier"],
        "ultrafast"
    );
    restore(&c, str_field(&route["system"], "backupId")).unwrap();
    assert_eq!(c.db.get("fastMode").unwrap()["speedMode"], "ultrafast");
    assert_eq!(
        toml::parse(&read(&f.codex)).unwrap()["service_tier"],
        "default"
    );
    c.close().await;
}
