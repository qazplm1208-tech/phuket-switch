use super::*;

fn row(id: i64) -> Value {
    json!({
        "id":id,"user_id":9,"name":"合成测试","key":"abcd**********WXYZ","group":"default",
        "status":1,"created_time":500,"accessed_time":500,"expired_time":-1,
        "remain_quota":5000,"used_quota":0,"unlimited_quota":false,
        "model_limits_enabled":false,"model_limits":"","allow_ips":"",
        "allow_user_quota_query":false,"auto_groups":null,"cross_group_retry":false
    })
}

fn token(id: i64) -> Token {
    Token::parse(row(id), 9, Some(id)).unwrap()
}

fn sample() -> String {
    format!("abcd{}WXYZ", "n".repeat(40))
}

#[test]
fn identifiers_cannot_cross_sites_or_accounts() {
    for raw in [1, 7, NEW_API - 1] {
        let id = key_id(raw).unwrap();
        assert_eq!(token_id(id).unwrap(), raw);
        assert!(id <= MAX_ID && check_legacy_id(id).is_err());
        assert!(token_id(raw).is_err() && check_legacy_id(raw).is_ok());
    }
    for id in [-1, 0, NEW_API, MAX_ID + 1] {
        assert!(key_id(id).is_err() && token_id(id).is_err());
    }
    assert!(Token::parse(row(1), 8, None).is_err());
    assert!(Token::parse(row(1), 9, Some(2)).is_err());
    let mut missing = row(1);
    missing.as_object_mut().unwrap().remove("user_id");
    assert!(Token::parse(missing, 9, None).is_err());
}

#[test]
fn masked_list_preserves_the_effective_group_and_not_the_private_fields() {
    let mut value = row(7);
    value["group"] = json!("");
    value["allow_ips"] = json!("192.0.2.9");
    value["name"] = json!(sample());
    value["used_quota"] = json!(2500);
    value["ignored"] = json!(sample());
    let t = Token::parse(value, 9, None).unwrap();
    assert!(t.view("", 500000., 1000).is_err());
    let item = t.view("team", 500000., 1000).unwrap();
    assert_eq!(item["id"], key_id(7).unwrap());
    assert_eq!(item["group_id"], group_id("team").unwrap());
    assert_eq!(item["group"]["name"], "team");
    assert_eq!(item["quota"], 0.015);
    assert_eq!(item["quota_used"], 0.005);
    assert_eq!(item["key_display"], "sk-abcd...WXYZ");
    assert_eq!(item["name"], "[已隐藏]");
    assert!(item.get("key").is_none() && item.get("total_actual_cost").is_none());
    assert!(!item.to_string().contains("192.0.2.9") && !item.to_string().contains(&sample()));
    assert!(item["last_used_at"].is_null() && item["expires_at"].is_null());
    assert!(!t.reusable(1000));
    let mut raw = row(7);
    raw["key"] = json!(sample());
    assert!(Token::parse(raw, 9, None).is_err());
}

#[test]
fn list_limits_are_explicit_and_only_expose_valid_model_names() {
    let mut t = token(1);
    assert!(
        t.view("default", 100., 1000)
            .unwrap()
            .get("allowed_models")
            .is_none()
    );
    t.model_limits_enabled = true;
    t.model_limits = format!(
        "gpt-a,{},https://example.invalid,sk-synthetic,gpt-b",
        sample()
    );
    let item = t.view("default", 100., 1000).unwrap();
    assert_eq!(item["allowed_models"], json!(["gpt-a", "gpt-b"]));
    t.model_limits.clear();
    assert_eq!(
        t.view("default", 100., 1000).unwrap()["allowed_models"],
        json!([])
    );
}

#[test]
fn only_matching_unmasked_keys_are_accepted_once() {
    let display = "sk-abcd...WXYZ";
    let raw = sample();
    let full = format!("sk-{raw}");
    for key in [&raw, &full] {
        assert!(canonical_key(&json!({"key":key}), display).is_ok_and(|k| k == full));
    }
    for bad in [
        "abcd**********WXYZ",
        "sk-abcd...WXYZ",
        "[已隐藏]",
        "",
        "sk-",
        &"x".repeat(48),
        &format!("sk-{full}"),
        &format!("{raw}-1"),
        &format!("{raw}\n"),
    ] {
        assert!(canonical_key(&json!({"key":bad}), display).is_err());
    }
}

#[test]
fn invalid_pagination_and_ambiguous_creations_are_rejected() {
    let page = |items: Value| json!({"page":1,"page_size":100,"total":2,"items":items});
    assert!(parse_page(page(json!([row(3), row(1)])), 9, 1, 100).is_ok());
    for rows in [
        json!([row(3), row(3)]),
        json!([row(1), row(3)]),
        json!([row(1)]),
    ] {
        assert!(parse_page(page(rows), 9, 1, 100).is_err());
    }
    let body = creation(
        &json!({"name":"合成测试","quota":0.01}),
        "default",
        500000.,
        1000,
    )
    .unwrap();
    let diff = || Difference {
        previous: HashSet::from([1]),
        new: None,
    };
    let mut same_name = diff();
    same_name.observe(token(2)).unwrap();
    same_name.observe(token(1)).unwrap();
    assert_eq!(same_name.unique(&body).unwrap().id, 2);
    let mut two_new = diff();
    two_new.observe(token(3)).unwrap();
    assert!(two_new.observe(token(2)).is_err());
    let mut deleted = diff();
    deleted.observe(token(2)).unwrap();
    assert!(deleted.unique(&body).is_err());
    let mut old_only = diff();
    old_only.observe(token(1)).unwrap();
    assert!(old_only.unique(&body).is_err());
    for (field, other) in [
        ("group", json!("other")),
        ("name", json!("不同")),
        ("expired_time", json!(1200)),
        ("remain_quota", json!(4000)),
        ("unlimited_quota", json!(true)),
        ("model_limits_enabled", json!(true)),
        ("allow_ips", json!("192.0.2.9")),
    ] {
        let mut changed = row(2);
        changed[field] = other;
        assert!(!matches_creation(
            &Token::parse(changed, 9, None).unwrap(),
            &body
        ));
    }
}

#[test]
fn quota_time_and_availability_are_not_inferred_from_status_alone() {
    assert_eq!(remaining(0.0, 3, 500000.).unwrap(), (0, true));
    assert_eq!(remaining(0.01, 2500, 500000.).unwrap(), (2500, false));
    assert_eq!(remaining(0.01, 5000, 500000.).unwrap(), (0, false));
    assert_eq!(remaining(0.01, 1, 1000.).unwrap(), (9, false));
    for amount in [-1., 0.00000001, 0.000003, f64::NAN, f64::INFINITY, 1e10] {
        assert!(remaining(amount, 0, 500000.).is_err());
    }
    assert!(remaining(0.01, 5001, 500000.).is_err());
    assert!(expiration(&json!("1970-01-01T00:00:01Z"), 1000).is_err());
    assert!(expiration(&json!("2070-01-01T00:00:01.5Z"), 1000).is_err());
    assert_eq!(
        expiration(&json!("1970-01-01T08:20:00+08:00"), 1000).unwrap(),
        1200
    );
    assert!(valid_name(&json!("密".repeat(17))).is_err());
    let mut t = token(1);
    t.expired_time = 1000;
    assert_eq!(t.state(1000), "expired");
    t.expired_time = -1;
    t.remain_quota = 0;
    assert_eq!(t.state(1000), "quota_exhausted");
    assert!(t.view("", 500000., 1000).unwrap()["quota"].is_null());
    t.unlimited_quota = true;
    assert_eq!(t.state(1000), "active");
    assert_eq!(t.view("", 500000., 1000).unwrap()["quota"], 0.0);
    for status in [2, 3, 4, 9] {
        t.status = status;
        assert!(!t.reusable(1000));
    }
}

#[test]
fn full_updates_preserve_whitelists_and_do_not_reset_auto_groups() {
    let mut t = token(1);
    t.group = "auto".into();
    t.auto_groups = Some(vec!["team".into(), "other".into()]);
    t.cross_group_retry = true;
    t.allow_ips = Some("192.0.2.0/24\n2001:db8::/32".into());
    t.model_limits_enabled = true;
    t.model_limits = "a,b".into();
    t.used_quota = 2000;
    t.expired_time = 2000;
    let (route, body) = change(
        &mut t,
        &json!({"name":"更新","quota":0.03}),
        Some("auto"),
        "",
        500000.,
        1000,
    )
    .unwrap();
    assert_eq!(route, "token/");
    assert_eq!(body["remain_quota"], 13000);
    assert_eq!(body["expired_time"], 2000);
    assert_eq!(body["allow_ips"], "192.0.2.0/24\n2001:db8::/32");
    assert_eq!(body["model_limits"], "a,b");
    assert_eq!(body["model_limits_enabled"], true);
    assert_eq!(body["cross_group_retry"], true);
    for field in [
        "key",
        "status",
        "user_id",
        "auto_groups",
        "allow_user_quota_query",
    ] {
        assert!(body.get(field).is_none());
    }
    assert!(
        change(
            &mut t,
            &json!({"group_id":20}),
            Some("other"),
            "",
            500000.,
            1000
        )
        .is_err()
    );
    let mut inherited = token(2);
    inherited.group.clear();
    let (_, kept) = change(
        &mut inherited,
        &json!({"name":"改名"}),
        Some("team"),
        "team",
        500000.,
        1000,
    )
    .unwrap();
    assert_eq!(kept["group"], "");
    for field in [
        "allow_ips",
        "auto_groups",
        "cross_group_retry",
        "model_limits",
        "allow_user_quota_query",
    ] {
        let mut incomplete = row(3);
        incomplete.as_object_mut().unwrap().remove(field);
        assert!(Token::parse(incomplete, 9, None).is_err());
    }
}

#[test]
fn status_only_does_not_rewrite_limits_or_reactivate_unusable_tokens() {
    let mut t = token(4);
    let (route, request) = change(
        &mut t,
        &json!({"status":"inactive"}),
        None,
        "",
        500000.,
        1000,
    )
    .unwrap();
    assert_eq!(route, "token/?status_only=true");
    assert_eq!(request, json!({"id":4,"status":2}));
    assert!(
        change(
            &mut t,
            &json!({"status":"active","name":"改名"}),
            None,
            "",
            500000.,
            1000
        )
        .is_err()
    );
    t.remain_quota = 0;
    assert!(change(&mut t, &json!({"status":"active"}), None, "", 500000., 1000).is_err());
}

#[test]
fn models_are_the_intersection_of_both_policies() {
    let group = json!({"id":5,"name":"team","status":"active","models":[
        {"name":"a"},{"name":"b"},{"name":"c","operating_access":{"allowed":false}}
    ]});
    let mut item = json!({"group_id":5,"group":{"name":"team"},"status":"active","allowed_models":["b","c","d"]});
    assert_eq!(models_for(&group, &item, None).unwrap(), vec!["b"]);
    assert!(models_for(&group, &item, Some("b")).is_ok());
    assert!(models_for(&group, &item, Some("a")).is_err());
    item["allowed_models"] = json!([]);
    assert!(models_for(&group, &item, None).is_err());
    item["group"]["name"] = json!("other");
    assert!(models_for(&group, &item, None).is_err());
}

// 只由隔离测试夹具响应固定路由，任何未列出的请求都失败。
use crate::cloud::{group_key, handle, newapi::test_session};
use axum::{
    Json, Router,
    body::Bytes,
    http::{Method, StatusCode, Uri},
};
use parking_lot::Mutex;
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};

struct Call {
    method: Method,
    uri: Uri,
    body: Value,
}

impl Call {
    fn path(&self) -> &str {
        self.uri.path()
    }
}

struct Fixture {
    core: crate::Core,
    paths: Arc<Mutex<Vec<String>>>,
    task: tokio::task::JoinHandle<()>,
    _dir: tempfile::TempDir,
}

impl Fixture {
    fn count(&self, path: &str) -> usize {
        self.paths
            .lock()
            .iter()
            .filter(|p| p.as_str() == path)
            .count()
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        self.core.shutdown.cancel();
        self.task.abort();
    }
}

type Reply = (StatusCode, Json<Value>);

fn reply(status: u16, data: Value) -> Reply {
    (StatusCode::from_u16(status).unwrap(), Json(data))
}

const KEYS: &str = "/api/phuket/keys";

fn ok(data: Value) -> Reply {
    reply(200, json!({"success":true,"message":"","data":data}))
}

fn directory(c: &Call) -> Reply {
    match (c.method.as_str(), c.path()) {
        ("GET", "/api/user/self") => ok(json!({"id":9,"group":"default"})),
        ("GET", "/api/user/self/groups") => ok(json!({
            "default":{"ratio":1,"desc":"默认组"},"other":{"ratio":2,"desc":"其他组"}
        })),
        ("GET", "/api/user/models") => ok(json!(["gpt-a", "gpt-b"])),
        ("GET", "/api/pricing") => ok(json!([
            {"model_name":"gpt-a","enable_groups":["default","other"],"supported_endpoint_types":["openai-response"]},
            {"model_name":"gpt-b","enable_groups":["default","other"],"supported_endpoint_types":["openai-response"]}
        ])),
        _ => reply(404, json!({"success":false})),
    }
}

async fn fixture(router: impl Fn(&Call) -> Reply + Send + Sync + 'static) -> Fixture {
    let dir = tempfile::Builder::new()
        .prefix("phuket-ba81-keys-")
        .tempdir()
        .unwrap();
    let mut core = crate::Core::isolated(dir.path()).unwrap();
    let socket = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    core.base_url = format!("http://{}", socket.local_addr().unwrap());
    core.client = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap();
    let paths = Arc::new(Mutex::new(Vec::new()));
    let recorded = paths.clone();
    let router = Arc::new(router);
    let app = Router::new().fallback(move |method: Method, uri: Uri, body: Bytes| {
        let recorded = recorded.clone();
        let router = router.clone();
        async move {
            recorded.lock().push(uri.path().to_owned());
            router(&Call {
                method,
                uri,
                body: serde_json::from_slice(&body).unwrap_or_default(),
            })
        }
    });
    let task = tokio::spawn(async move { axum::serve(socket, app).await.unwrap() });
    let f = Fixture {
        core,
        paths,
        task,
        _dir: dir,
    };
    let state = test_session(&f.core, 9, 500000.);
    f.core.db.set("phuketSession", &state).unwrap();
    f
}

#[tokio::test]
async fn import_validates_group_and_model_before_one_key_request() {
    let mut value = row(7);
    value["group"] = json!("");
    value["model_limits_enabled"] = json!(true);
    value["model_limits"] = json!("gpt-b");
    let f = fixture(move |c| match (c.method.as_str(), c.path()) {
        ("GET", "/api/token/") => ok(json!({"page":1,"page_size":12,"items":[value],"total":1})),
        ("GET", "/api/token/7") => ok(value.clone()),
        ("POST", "/api/token/7/key") => ok(json!({"key":sample()})),
        _ => directory(c),
    })
    .await;
    let id = key_id(7).unwrap();
    let group = group_id("default").unwrap();
    let path = format!("{KEYS}/{id}/import-provider");
    let list = handle(&f.core, "GET", KEYS, json!({"pageSize":12}))
        .await
        .unwrap();
    assert_eq!(list["items"][0]["group_id"], group);
    assert_eq!(list["items"][0]["allowed_models"], json!(["gpt-b"]));
    assert!(!list.to_string().contains(&sample()));
    let session = Session::required(&f.core).unwrap();
    let item = inspect(&session, id).await.unwrap();
    assert_eq!(item["allowed_models"], json!(["gpt-b"]));
    assert!(
        group_key(
            &f.core,
            group_id("other").unwrap(),
            &json!({"phuketKeyId":id})
        )
        .await
        .is_err()
    );
    assert!(
        handle(
            &f.core,
            "POST",
            &path,
            json!({"appType":"codex","model":"gpt-a"})
        )
        .await
        .is_err()
    );
    assert_eq!(f.count("/api/token/7/key"), 0);
    let p = handle(
        &f.core,
        "POST",
        &path,
        json!({"appType":"codex","model":"gpt-b"}),
    )
    .await
    .unwrap();
    assert_eq!(f.count("/api/token/7/key"), 1);
    assert_eq!(p["availableModels"], json!(["gpt-b"]));
    assert_eq!(p["model"], "gpt-b");
    assert_eq!(p["isCurrent"], false);
    assert_eq!(p["baseUrl"], format!("{}/v1", f.core.base_url));
    assert!(!p.to_string().contains(&sample()));
    let saved = f.core.db.provider(p["id"].as_str().unwrap()).unwrap();
    assert!(saved["apiKey"] == format!("sk-{}", sample()));
}

#[tokio::test]
async fn create_by_difference_never_reposts_or_reveals_ambiguous_results() {
    for ambiguous in [true, false] {
        let writes = Arc::new(AtomicUsize::new(0));
        let seen = writes.clone();
        let f = fixture(move |c| match (c.method.as_str(), c.path()) {
            ("GET", "/api/token/") => {
                let rows = if seen.load(Ordering::SeqCst) == 0 {
                    vec![row(1)]
                } else if ambiguous {
                    vec![row(3), row(2), row(1)]
                } else {
                    vec![row(2), row(1)]
                };
                ok(json!({"page":1,"page_size":100,"total":rows.len(),"items":rows}))
            }
            ("POST", "/api/token/") => {
                seen.fetch_add(1, Ordering::SeqCst);
                if c.body["remain_quota"] != 5000
                    || c.body["group"] != "default"
                    || c.body.get("key").is_some()
                {
                    return reply(400, json!({"success":false}));
                }
                reply(200, json!({"success":true,"message":""}))
            }
            ("GET", "/api/token/2") => ok(row(2)),
            ("POST", "/api/token/2/key") => ok(json!({"key":sample()})),
            _ => directory(c),
        })
        .await;
        let result = handle(
            &f.core,
            "POST",
            KEYS,
            json!({
                "name":"合成测试","group_id":group_id("default").unwrap(),"quota":0.01
            }),
        )
        .await;
        assert_eq!(writes.load(Ordering::SeqCst), 1);
        assert_eq!(f.count("/api/token/1/key"), 0);
        assert_eq!(f.count("/api/token/3/key"), 0);
        if ambiguous {
            assert!(result.is_err());
            assert_eq!(f.count("/api/token/2/key"), 0);
        } else {
            let issued = result.unwrap();
            assert_eq!(issued["item"]["id"], key_id(2).unwrap());
            assert!(issued["key"] == format!("sk-{}", sample()));
            assert!(!issued["item"].to_string().contains(&sample()));
            assert_eq!(f.count("/api/token/2/key"), 1);
        }
    }
}

#[tokio::test]
async fn changes_and_deletion_use_only_the_real_token_number_and_no_key_requests() {
    let f = fixture(move |c| match (c.method.as_str(), c.path()) {
        ("GET", "/api/token/7") => ok(row(7)),
        ("GET", "/api/token/8") => {
            let mut foreign = row(8);
            foreign["user_id"] = json!(8);
            ok(foreign)
        }
        ("PUT", "/api/token/")
            if c.uri.query() == Some("status_only=true")
                && c.body == json!({"id":7,"status":2}) =>
        {
            let mut saved = row(7);
            saved["status"] = json!(2);
            ok(saved)
        }
        ("PUT", "/api/token/")
            if c.uri.query().is_none() && c.body["id"] == 7 && c.body["remain_quota"] == 10000 =>
        {
            let mut saved = row(7);
            saved["remain_quota"] = json!(10000);
            ok(saved)
        }
        ("DELETE", "/api/token/7") => reply(200, json!({"success":true})),
        _ => directory(c),
    })
    .await;
    let path = format!("{KEYS}/{}", key_id(7).unwrap());
    assert!(
        handle(&f.core, "DELETE", &format!("{KEYS}/7"), json!({}))
            .await
            .is_err()
    );
    assert_eq!(f.count("/api/token/7"), 0);
    assert!(
        handle(
            &f.core,
            "DELETE",
            &format!("{KEYS}/{}", key_id(8).unwrap()),
            json!({})
        )
        .await
        .is_err()
    );
    assert_eq!(f.count("/api/token/8"), 1);
    let changed = handle(&f.core, "PUT", &path, json!({"quota":0.02}))
        .await
        .unwrap();
    assert_eq!(changed["quota"], 0.02);
    let stopped = handle(&f.core, "PUT", &path, json!({"status":"inactive"}))
        .await
        .unwrap();
    assert_eq!(stopped["status"], "inactive");
    assert!(
        handle(&f.core, "DELETE", &path, json!({}))
            .await
            .unwrap()
            .is_null()
    );
    assert_eq!(f.count("/api/token/7/key"), 0);
}

#[tokio::test]
async fn automatic_reuse_is_unique_and_never_triggers_creation() {
    let group = group_id("default").unwrap();
    for count in [0_i64, 1, 2] {
        let f = fixture(move |c| match (c.method.as_str(), c.path()) {
            ("GET", "/api/token/") => {
                let mut rows: Vec<_> = (1..=count).rev().map(row).collect();
                let mut inactive = row(9);
                inactive["status"] = json!(2);
                rows.insert(0, inactive);
                ok(json!({"page":1,"page_size":100,"total":rows.len(),"items":rows}))
            }
            ("GET", "/api/token/1") => ok(row(1)),
            ("POST", "/api/token/1/key") => ok(json!({"key":sample()})),
            _ => directory(c),
        })
        .await;
        let result = group_key(&f.core, group, &json!({})).await;
        if count == 1 {
            assert_eq!(result.unwrap()["item"]["id"], key_id(1).unwrap());
        } else {
            assert_ne!(result.unwrap_err().status, 404);
        }
        // 整轮只有一次读取列表，绝不 POST token/ 或尝试查看另一把。
        assert_eq!(f.count("/api/token/"), 1);
        assert_eq!(f.count("/api/token/1/key"), usize::from(count == 1));
        assert_eq!(f.count("/api/token/2/key"), 0);
        assert_eq!(f.count("/api/token/9/key"), 0);
    }
}

#[tokio::test]
async fn stale_usage_or_account_stops_before_writing_or_opening() {
    let reads = AtomicUsize::new(0);
    let f = fixture(move |c| match (c.method.as_str(), c.path()) {
        ("GET", "/api/token/7") => {
            let mut t = row(7);
            if reads.fetch_add(1, Ordering::SeqCst) > 0 {
                t["used_quota"] = json!(10);
                t["remain_quota"] = json!(4990);
            }
            ok(t)
        }
        _ => directory(c),
    })
    .await;
    let id = key_id(7).unwrap();
    assert!(
        handle(
            &f.core,
            "PUT",
            &format!("{KEYS}/{id}"),
            json!({"name":"编辑"})
        )
        .await
        .is_err()
    );
    assert_eq!(f.count("/api/token/"), 0);
    let session = Session::required(&f.core).unwrap();
    let grant = checked(&session, id).await.unwrap();
    f.core
        .db
        .set("phuketSession", &test_session(&f.core, 10, 500000.))
        .unwrap();
    assert!(grant.open(&session).await.is_err());
    assert_eq!(f.count("/api/token/7/key"), 0);
}
