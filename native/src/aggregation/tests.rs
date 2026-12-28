use super::*;

fn provider(id: &str, app: &str, model: &str) -> Value {
    json!({"id":id, "name":"同名分组", "appType":app,"protocol":crate::protocol_for(app),
        "model":model, "baseUrl":"http://127.0.0.1:1/v1", "apiKey":"mock-local-credential"})
}

fn names(values: &[&str]) -> Vec<String> {
    values.iter().map(|s| s.to_string()).collect()
}

#[test]
fn aggregation_stable_aliases_and_private_view() {
    let long = "a".repeat(254);
    let mut second = provider("id2", "codex", "gpt-test");
    second["availableModels"] = json!([
        "gpt-test",
        "second",
        format!("{long}xy"),
        format!("{long}xz")
    ]);
    let mut all = vec![
        second,
        provider("id1", "codex", "gpt-test"),
        provider("native", "gpt-native", "native-txt"),
        provider("claude", "claude", "claude-test"),
        provider("gemini", "gemini", "gemini-test"),
    ];
    let first = catalog("codex", &all, &all[1], None).unwrap();
    assert_eq!(first.provider_ids, names(&["id1", "id2"]));
    assert_eq!(first.providers.len(), 4);
    assert_eq!(first.models.len(), 5);
    assert_eq!(first.models[0]["id"], "gpt-test");
    assert_eq!(first.models[0]["providerId"], "id1");
    let alias = text(&first.models[1], "id");
    assert_eq!(
        first.resolve(&all, alias).unwrap(),
        (0, "gpt-test".to_owned())
    );
    assert_ne!(
        first.models[0]["displayName"],
        first.models[1]["displayName"]
    );
    assert_ne!(first.models[3]["id"], first.models[4]["id"]);
    for row in &first.models[1..] {
        let id = text(row, "id");
        assert!(
            is_alias(id)
                && id.len() <= 63
                && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
        );
    }
    let displayed = format!("{first:?}");
    for hidden in [
        "apiKey",
        "mock-local-credential",
        "baseUrl",
        "127.0.0.1",
        "maskedKey",
    ] {
        assert!(!displayed.contains(hidden));
    }
    let original = first.models[1]["id"].clone();
    all[0]["name"] = json!("线路已更名");
    all[0]["apiKey"] = json!("another-mock-key");
    all.swap(0, 2);
    all.push(provider("id3", "codex", "gpt-test"));
    let changed = catalog("codex", &all, &all[1], None).unwrap();
    assert_eq!(changed.resolve(&all, alias).unwrap().0, 2);
    assert_eq!(changed.models[1]["id"], original);
    all[2]["phuketGroupId"] = json!(52);
    assert!(
        catalog("codex", &all, &all[1], None)
            .unwrap()
            .resolve(&all, alias)
            .is_err()
    );
    all.remove(2);
    assert!(
        catalog("codex", &all, &all[1], None)
            .unwrap()
            .resolve(&all, alias)
            .is_err()
    );
}

#[test]
fn aggregation_invalid_ids_and_models_fail_closed() {
    let mut main = provider("main", "codex", "normal");
    main["availableModels"] = json!([
        "../name",
        "image-2",
        "gpt-image-2",
        "gemini-3-video",
        "sora-2",
        "veo3",
        "dall-e-3",
        "text-embedding-3",
        "tts-1",
        "gpt-realtime",
        "abc--fast",
        "k--ultrafast",
        "pks-ag-malicious",
        "PKS-AG-conflict",
        "pro:generate",
        "a//b",
        "abc?x",
        "a%2Fb",
        "*",
        "unsafe\n",
        "mock-local-credential",
        "custom-text",
        "custom-text"
    ]);
    let mut all = vec![main, provider("other", "codex", "other")];
    for (key, value) in [
        ("enabled", json!(false)),
        ("apiKey", json!("")),
        ("model", json!("only-image")),
        ("phuketGroupId", json!(129)),
        ("baseUrl", json!("https://user@localhost/")),
    ] {
        let mut p = provider(key, "codex", "m");
        p[key] = value;
        all.push(p);
    }
    let group = catalog("codex", &all, &all[0], None).unwrap();
    assert_eq!(group.provider_ids, names(&["main", "other"]));
    assert_eq!(group.models.len(), 3);
    for ids in [
        &[][..],
        &["other"],
        &["main", "main"],
        &["main", "bogus"],
        &["main", "enabled"],
        &["main", "model"],
    ] {
        assert!(catalog("codex", &all, &all[0], Some(&names(ids))).is_err());
    }
    assert!(catalog("gpt-native", &all, &all[0], None).is_err());
    assert!(
        catalog("codex", &all, &Value::Null, None)
            .unwrap()
            .models
            .is_empty()
    );
    for bad in ["other", "normal--fast", "pks-ag-fake", "NORMAL", ""] {
        assert!(group.resolve(&all, bad).is_err());
    }
}

#[test]
fn aggregation_protocol_and_special_groups_are_explicit() {
    let mut all = vec![
        provider("main", "codex", "normal"),
        provider("only", "codex", "gpt-6.3-astra"),
        provider("ultra", "gpt-native", "gpt-6.3-astra"),
        provider("claude", "claude", "claude-a"),
        provider("gem", "gemini", "models/gemini-pro"),
        provider("ag", "antigravity", "gemini-b"),
        provider("dsh", "deepseek-harness", "normal"),
    ];
    all[1]["phuketGroupId"] = json!(155);
    all[1]["availableModels"] = json!(["not-eligible"]);
    all[2]["phuketGroupId"] = json!(153);
    all[2]["availableModels"] = json!(["gpt-6.2-sol", "plain"]);
    all[3]["claudeModelMap"] = json!({"haiku":"haiku-a","defaultModel":"claude-a"});
    assert_eq!(
        catalog("codex", &all, &all[0], None).unwrap().provider_ids,
        names(&["main"])
    );
    let group = catalog(
        "codex",
        &all,
        &all[0],
        Some(&names(&["claude", "only", "ultra", "main"])),
    )
    .unwrap();
    assert_eq!(group.models.len(), 5);
    assert!(
        group
            .models
            .iter()
            .any(|m| m["model"] == "gpt-6.2-sol" && m["providerId"] == "ultra")
    );
    let claude = catalog(
        "claude-desktop",
        &all,
        &all[3],
        Some(&names(&["main", "claude"])),
    )
    .unwrap();
    assert_eq!(claude.models[0]["model"], "claude-a");
    assert!(catalog("claude", &all, &all[3], Some(&names(&["claude", "gem"]))).is_err());
    let gem = catalog("gemini", &all, &all[4], Some(&names(&["ag", "gem"]))).unwrap();
    assert_eq!(gem.models[0]["id"], "gemini-pro");
    assert!(catalog(DSH, &all, &all[6], Some(&names(&["dsh", "claude"]))).is_err());
    assert!(catalog(DSH, &all, &all[6], Some(&names(&["dsh", "main"]))).is_ok());
    all[6]["model"] = json!("deepseek-chat");
    assert!(catalog(DSH, &all, &all[6], Some(&names(&["dsh", "main"]))).is_err());
}

#[test]
fn aggregation_namespace_scope_and_unsafe_components() {
    for app in ["codex", "claude", "gemini"] {
        let mut main = provider("main", app, "vendor/model-name");
        main["availableModels"] = json!([
            "legit",
            "vendor/a/b",
            "vendor/..",
            "../model",
            "/model",
            "model/",
            "vendor/pks-ag-other",
            "vendor/gpt-image-2",
            "vendor/text-embedding-3",
            "vendor/?key=hidden",
            "vendor/%2e%2e"
        ]);
        let list = [main];
        let catalog = catalog(app, &list, &list[0], None).unwrap();
        if app == "gemini" {
            assert_eq!(catalog.models.len(), 1);
            assert!(catalog.resolve(&list, "vendor/model-name").is_err());
        } else {
            assert_eq!(catalog.models.len(), 2);
            let alias = text(&catalog.models[0], "id");
            assert!(is_alias(alias) && !alias.contains('/'));
            assert_eq!(
                catalog.resolve(&list, "vendor/model-name").unwrap(),
                catalog.resolve(&list, alias).unwrap()
            );
        }
    }
}

#[test]
fn duplicate_provider_names_share_the_same_visible_tag_in_every_view() {
    let mut all = vec![
        provider("p", "codex", "shared"),
        provider("q", "codex", "shared"),
        provider("r", "codex", "shared"),
        provider("g", "gemini", "unrelated"),
    ];
    all[0]["name"] = json!("  Group 名称 ");
    all[1]["name"] = json!("group 名称");
    all[2]["name"] = json!("唯一组");
    all[3]["name"] = json!("唯一组");
    let group = catalog("codex", &all, &all[0], None).unwrap();
    let tags: Vec<_> = group
        .providers
        .iter()
        .map(|v| text(v, "sourceTag"))
        .collect();
    assert_eq!(tags.len(), 3);
    assert_ne!(tags[0], tags[1]);
    assert_eq!(tags[2], "");
    assert_eq!(group.models[2]["displayName"], "shared · 唯一组");
    for (index, tag) in tags.iter().take(2).enumerate() {
        assert_eq!(tag.len(), 8);
        assert!(tag.bytes().all(|b| b.is_ascii_hexdigit()));
        let item = &group.models[index];
        assert_eq!(item["sourceTag"], *tag);
        assert_eq!(
            item["displayName"],
            format!("shared · {} [{tag}]", text(item, "providerName"))
        );
    }
    let edited = catalog("codex", &all, &all[0], Some(&names(&["p"]))).unwrap();
    assert_eq!(edited.providers, group.providers);
    assert_eq!(edited.models[0], group.models[0]);
    all[1]["apiKey"] = json!("changed-mock-credential");
    let switched = catalog("codex", &all, &all[1], None).unwrap();
    assert_eq!(switched.providers[0]["sourceTag"], tags[1]);
    assert_eq!(
        switched.models[1]["displayName"],
        group.models[0]["displayName"]
    );
    // 不能用另一个名称伪装成已展示的同名来源。
    all[2]["name"] = json!(format!("Group 名称 [{}]", tags[0]));
    assert_eq!(
        catalog("codex", &all, &all[0], None).unwrap_err().status,
        409
    );
}
