use super::*;

fn directory_data() -> Value {
    json!({
        "auto":{"desc":"自动选择","ratio":"auto"},
        "team":{"desc":"团队","ratio":0},
        "default":{"desc":"普通","ratio":0.5}
    })
}

fn plaza_data() -> Value {
    json!({
        "success":true,
        "usable_group":{"default":"普通","team":"团队","auto":"自动选择"},
        "group_ratio":{"default":9,"team":1,"auto":2,"hidden":1},
        "auto_groups":["team","hidden"],
        "supported_endpoint":{"自定义响应":{"method":"POST","path":"/v1/responses"}},
        "data":[
            {"model_name":"a","enable_groups":["default"],"supported_endpoint_types":["自定义响应"],
                "quota_type":0,"model_ratio":2,"completion_ratio":4,"cache_ratio":0.25,
                "create_cache_ratio":1.25,"private":"不能返回的内部字段"},
            {"model_name":"b","enable_groups":["team"],"supported_endpoint_types":["anthropic","openai"]},
            {"model_name":"c","enable_groups":["all"],"supported_endpoint_types":["openai-response"]},
            {"model_name":"d","enable_groups":["hidden"],"supported_endpoint_types":["gemini"]},
            {"model_name":"e","enable_groups":["default"],"supported_endpoint_types":["image-generation","openai"]},
            {"model_name":"f","enable_groups":["default"],"supported_endpoint_types":["openai-video"]}
        ]
    })
}

fn view(name: &str, models: Option<Value>, full: &Value) -> Value {
    let mut groups = directory(&directory_data()).unwrap();
    if let Some(data) = models {
        // 只装载选中组，模拟导入单把密钥；匿名广场使用完整公开分组表。
        groups.retain(|g| g.name == name);
        groups[0].models = Some(account_models(&data).unwrap());
    }
    let plaza = Plaza::new(full, &groups);
    let group = select(groups, group_id(name).unwrap()).unwrap();
    plaza.project(group, Some(500_000.))
}

fn names(group: &Value) -> Vec<&str> {
    group["models"]
        .as_array()
        .unwrap()
        .iter()
        .map(|m| m["name"].as_str().unwrap())
        .collect()
}

#[test]
fn ids_are_stable_short_exact_and_scoped_to_authorized_names() {
    assert_eq!(group_id("default").unwrap(), 5_933_818_049);
    assert_ne!(group_id("A").unwrap(), group_id("a").unwrap());
    for name in ["default", "32", "auto", "香港 + 线路"] {
        let id = group_id(name).unwrap();
        assert!(is_group_id(id));
        assert_eq!(id.to_string().len(), 10);
        assert_eq!(id, id as f64 as i64);
    }
    for name in ["", " ", "default ", "a\tb", "sk-模拟名称"] {
        assert!(group_id(name).is_err());
    }
    for id in [0, 32, 129, 155, i64::MAX] {
        assert!(!is_group_id(id));
    }
    let groups = directory(&directory_data()).unwrap();
    assert_eq!(groups[0].name, "default");
    assert!(select(groups, group_id("hidden").unwrap()).is_err());
    assert!(directory(&json!({"":{},"all":{}})).unwrap().is_empty());
    assert!(directory(&json!({"team":false})).is_err());
    assert!(account_models(&Value::Null).is_err());
}

#[test]
fn empty_account_group_is_selectable_and_never_filled_from_the_plaza() {
    let group = view("default", Some(json!([])), &plaza_data());
    assert_eq!(group["status"], "active");
    assert_eq!(group["models"], json!([]));
    assert!(groups::supports(&group, "codex"));
    assert!(groups::can_create(&group, &json!({})));
    assert!(groups::allowed_models(&group).is_empty());
    let empty = view("default", Some(json!([])), &Value::Null);
    assert_eq!(empty["models"], json!([]));
    assert!(groups::can_create(&empty, &json!({})));
}

#[test]
fn public_membership_including_wildcards_does_not_grant_permissions() {
    let full = plaza_data();
    let public = view("default", None, &full);
    assert_eq!(names(&public), ["a", "c", "e", "f"]);
    assert_eq!(names(&view("team", None, &full)), ["b", "c"]);
    assert_eq!(names(&view("auto", None, &full)), ["b", "c"]);
    assert!(!groups::can_create(&public, &json!({})));
    assert!(groups::allowed_models(&public).is_empty());
    let mut no_auto = full.clone();
    no_auto["auto_groups"] = json!([]);
    assert!(names(&view("auto", None, &no_auto)).is_empty());
    assert!(names(&view("default", None, &Value::Null)).is_empty());
}

#[test]
fn account_models_are_scoped_deduplicated_and_filtered_by_protocol() {
    let data = json!([
        "f",
        "a",
        "e",
        "a",
        "new",
        "pks-ag-local",
        "sk-synthetic",
        " a "
    ]);
    let group = view("default", Some(data), &plaza_data());
    assert_eq!(names(&group), ["a", "e", "f", "new"]);
    assert_eq!(group["protocol"], "openai-responses");
    assert_eq!(groups::allowed_models(&group), ["a"]);
    assert_eq!(group["models"][1]["endpoint_type"], "image-generation");
    assert!(group["models"][3]["newapi_pricing"].is_null());
    assert!(!group.to_string().contains("不能返回的内部字段"));
    let image = view("default", Some(json!(["e"])), &plaza_data());
    assert_eq!(image["adapterCategory"], "image_prompt");
    assert!(image["protocol"].is_null());
    assert_eq!(groups::allowed_models(&image), ["e"]);
    let video = view("default", Some(json!(["f"])), &plaza_data());
    assert!(!groups::can_create(&video, &json!({})));
    assert!(groups::allowed_models(&video).is_empty());
}

#[test]
fn single_auto_matches_full_catalog_without_inventing_a_price_or_a_group() {
    let full = plaza_data();
    let auto = view("auto", Some(json!(["b"])), &full);
    let mut groups = directory(&directory_data()).unwrap();
    for g in &mut groups {
        g.models = Some(account_models(&json!(["b"])).unwrap());
    }
    let plaza = Plaza::new(&full, &groups);
    let combined = plaza.project(
        select(groups, group_id("auto").unwrap()).unwrap(),
        Some(500_000.),
    );
    assert_eq!(auto, combined);
    assert_eq!(groups::allowed_models(&auto), ["b"]);
    assert_eq!(auto["protocol"], "anthropic-messages");
    assert!(!groups::supports(&auto, "codex"));
    assert!(auto["rate_multiplier"].is_null());
    assert!(auto["models"][0]["newapi_pricing"].is_null());
}

#[test]
fn only_canonical_post_routes_can_choose_the_adapter() {
    let mut full = plaza_data();
    full["supported_endpoint"]["自定义响应"]["path"] =
        json!("/v1beta/models/{model}:generateContent");
    let group = view("default", Some(json!(["a"])), &full);
    assert_eq!(group["protocol"], "gemini-native");
    assert!(groups::supports(&group, "gemini"));
    assert!(!groups::supports(&group, "codex"));
    full["supported_endpoint"]["自定义响应"]["path"] =
        json!("https://example.invalid/v1/responses");
    let group = view("default", Some(json!(["a"])), &full);
    assert!(groups::allowed_models(&group).is_empty());
    assert!(!group.to_string().contains("example.invalid"));
    full["data"][0]["supported_endpoint_types"] = json!(["openai"]);
    let group = view("default", Some(json!(["a"])), &full);
    assert!(!groups::supports(&group, "codex"));
    assert_eq!(group["models"][0]["endpoint_type"], "openai");
}

#[test]
fn only_shared_protocols_are_offered_for_the_whole_model_list() {
    let mut full = plaza_data();
    full["data"][0]["supported_endpoint_types"] = json!(["anthropic", "gemini", "openai-response"]);
    full["data"][2]["supported_endpoint_types"] = json!(["openai-response", "anthropic"]);
    let group = view("default", Some(json!(["a", "c"])), &full);
    assert_eq!(groups::allowed_models(&group), ["a", "c"]);
    assert!(groups::supports(&group, "codex"));
    assert!(groups::supports(&group, "claude"));
    assert!(!groups::supports(&group, "gemini"));
    let single = view("default", Some(json!(["a"])), &full);
    assert!(groups::supports(&single, "gemini"));
    assert!(groups::supports(&single, "antigravity"));
}

#[test]
fn top_level_ratios_keep_zero_and_conflicting_models_never_select_a_price() {
    let mut full = plaza_data();
    let mut group = select(
        directory(&directory_data()).unwrap(),
        group_id("team").unwrap(),
    )
    .unwrap();
    group.models = Some(account_models(&json!(["b"])).unwrap());
    let plaza = Plaza::new(&full, std::slice::from_ref(&group));
    assert_eq!(plaza.project(group, None)["rate_multiplier"], 0.);
    let mut group = select(
        directory(&directory_data()).unwrap(),
        group_id("default").unwrap(),
    )
    .unwrap();
    group.ratio = None;
    group.models = Some(account_models(&json!(["a"])).unwrap());
    let duplicate = full["data"][0].clone();
    full["data"].as_array_mut().unwrap().push(duplicate);
    let plaza = Plaza::new(&full, std::slice::from_ref(&group));
    let group = plaza.project(group, Some(500_000.));
    assert_eq!(group["rate_multiplier"], 9.);
    assert!(group["models"][0]["newapi_pricing"].is_null());
    assert!(groups::allowed_models(&group).is_empty());
}

#[test]
fn prices_use_the_account_ratio_once_and_never_guess_missing_values() {
    let group = view("default", Some(json!(["a"])), &plaza_data());
    let price = &group["models"][0]["newapi_pricing"];
    assert_eq!(price["currency"], "USD");
    assert_eq!(price["input_price"], 0.000002);
    assert_eq!(price["output_price"], 0.000008);
    assert_eq!(price["cache_read_price"], 0.0000005);
    assert!(group["models"][0]["pricing"].is_null());
    let per = json!({"quota_type":1,"model_price":0.3});
    assert_eq!(
        unit_prices(&per, Some(0.5), None).unwrap()["per_request_price"],
        0.15
    );
    assert_eq!(
        unit_prices(&per, Some(0.), None).unwrap()["per_request_price"],
        0.
    );
    assert!(unit_prices(&per, None, None).is_none());
    let token = json!({"quota_type":0,"model_ratio":1});
    assert!(unit_prices(&token, Some(1.), None).is_none());
    assert!(unit_prices(&token, Some(1.), Some(0.)).is_none());
    let partial = unit_prices(&token, Some(1.), Some(200_000.)).unwrap();
    assert_eq!(partial["input_price"], 0.000005);
    assert!(partial["output_price"].is_null());
    for row in [
        json!({"quota_type":0}),
        json!({"quota_type":1,"model_price":-1}),
        json!({"quota_type":0,"model_ratio":2,"billing_mode":"tiered_expr"}),
        json!({"quota_type":1,"model_price":1,"billing_plugin_variants":[{}]}),
    ] {
        assert!(unit_prices(&row, Some(1.), Some(500_000.)).is_none());
    }
}
