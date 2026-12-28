//! 共站 v2 合同演练。此模块只编译进测试，不提供生产传输、实时投稿或动态地址配置。
use super::online::{ISSUES, PRODUCT, new_code, read_receipt};
use super::*;
use reqwest::{Client, redirect::Policy};
#[test]
fn only_switch_progress_without_private_fields() {
    let mut row = json!({"ok":true,"product":"switch","id":"CS-abcdefghijklmnop","status":"reviewing","message":"已排查","updatedAt":1800000000000_i64,
        "issueUrl":format!("{ISSUES}12")});
    assert!(read_receipt(row.to_string().as_bytes()).is_some());
    for (key, value) in [
        ("product", json!("studio")),
        ("product", Value::Null),
        ("product", json!("other")),
        ("body", json!("未脱敏私文")),
        ("code", json!("不应出现")),
        ("id", json!("abc")),
        ("status", json!("success")),
        ("updatedAt", json!(-1)),
        (
            "issueUrl",
            json!("https://github.com/qazplm1208-tech/codex-studio/issues/1"),
        ),
        ("issueUrl", json!(format!("{ISSUES}0"))),
        ("issueUrl", json!(format!("{ISSUES}1?x=2"))),
        ("message", json!("FB1-不能带出凭码")),
    ] {
        let mut invalid = row.clone();
        invalid[key] = value;
        assert!(read_receipt(invalid.to_string().as_bytes()).is_none());
    }
    row.as_object_mut().unwrap().remove("product");
    assert!(read_receipt(row.to_string().as_bytes()).is_none());
    let query = new_code().unwrap();
    assert!(query.len() == 47 && query.starts_with("FB1-"));
}
struct Lab {
    client: Client,
    port: u16,
}
impl Lab {
    async fn call(&self, route: &str, payload: Option<Value>, expected: u16) -> Vec<u8> {
        assert!(matches!(
            route,
            "/api/feedback" | "/api/status" | "/api/result" | "/api/health"
        ));
        let url = format!("http://127.0.0.1:{}{}", self.port, route);
        let req = if let Some(payload) = payload {
            let bytes = serde_json::to_vec(&payload).unwrap();
            assert!(bytes.len() <= 24576);
            self.client
                .post(url)
                .header("content-type", "application/json; charset=utf-8")
                .header("X-Studio-Action", "1")
                .body(bytes)
        } else {
            assert_eq!(route, "/api/health");
            self.client.get(url)
        };
        let response = req.send().await.expect("本机 v2 服务未响应");
        assert_eq!(response.status().as_u16(), expected);
        assert!(
            response.headers()["content-type"]
                .to_str()
                .unwrap()
                .starts_with("application/json")
        );
        let data = response.bytes().await.unwrap();
        assert!(data.len() <= 8192);
        data.to_vec()
    }
}
#[tokio::test]
async fn shared_worker_switch_local_contract() {
    // 仅由 scripts/check-feedback-v2.mjs 用一次性的回环端口触发，常规回归不探测任何服务。
    let Ok(port) = std::env::var("PHUKET_QA_FEEDBACK_V2_PORT") else {
        return;
    };
    let port = port.parse::<u16>().expect("只接受本地端口号");
    assert!(port > 1024);
    let lab = Lab {
        client: Client::builder()
            .no_proxy()
            .redirect(Policy::none())
            .retry(reqwest::retry::never())
            .timeout(Duration::from_secs(5))
            .build()
            .unwrap(),
        port,
    };
    let health = lab.call("/api/health", None, 200).await;
    let json: Value = serde_json::from_slice(&health).unwrap();
    assert!(
        json["ok"] == true
            && json["version"] == 2
            && json["products"]
                .as_array()
                .unwrap()
                .iter()
                .any(|p| p == PRODUCT)
    );
    let dir = tempfile::tempdir().unwrap();
    let core = Core::isolated(dir.path()).unwrap();
    core.feedback.1.lock().await.port = Some(port);
    let synthetic = json!({"kind":"usage","body":"原生端联调：长响应未记录缓存。示例 qa@example.invalid","usage":true,"version":true});
    let report = Report::build(&core, Draft::parse(synthetic.clone()).unwrap()).unwrap();
    let p = handle(&core, "POST", "preview", synthetic.clone())
        .await
        .unwrap();
    assert!(
        !p["markdown"]
            .as_str()
            .unwrap()
            .contains("qa@example.invalid")
    );
    let auth = json!({"ticket":p["ticket"],"confirm":true});
    let submitted = handle(&core, "POST", "submit", auth.clone()).await.unwrap();
    assert!(submitted["state"] == "sent" && submitted["receipt"]["status"] == "received");
    let key = submitted["code"].as_str().unwrap();
    let bytes = std::fs::read(core.data.join("feedback-native/receipts.v2.enc")).unwrap();
    assert!(!bytes.windows(key.len()).any(|w| w == key.as_bytes()));
    let again = handle(&core, "POST", "preview", synthetic).await.unwrap();
    let duplicate = handle(
        &core,
        "POST",
        "submit",
        json!({"ticket":again["ticket"],"confirm":true}),
    )
    .await
    .unwrap();
    assert!(duplicate["state"] == "known" && duplicate["code"] == key);
    let progress = handle(&core, "POST", "status", json!({"code":key}))
        .await
        .unwrap();
    assert!(
        progress["receipt"]["id"] == submitted["receipt"]["id"]
            && progress["receipt"]["product"] == "switch"
    );
    let post = json!({"product":PRODUCT,"code":key,"accept":true,"kind":report.kind,"title":report.title(),"body":report.body()});
    let replay = lab.call("/api/feedback", Some(post.clone()), 200).await;
    assert!(read_receipt(&replay).is_some_and(|r| r.id == submitted["receipt"]["id"]));
    for status in ["resolved", "open"] {
        let data = handle(
            &core,
            "POST",
            "result",
            json!({"code":key,"result":status,"confirm":true}),
        )
        .await
        .unwrap();
        assert!(
            data["receipt"]["id"] == submitted["receipt"]["id"]
                && data["receipt"]["status"] == status
        );
    }
    let r = handle(&core, "POST", "status", json!({"code":key}))
        .await
        .unwrap();
    assert!(r["receipt"]["status"] == "open");
    lab.call(
        "/api/status",
        Some(json!({"product":"studio","code":key})),
        404,
    )
    .await;
    lab.call(
        "/api/result",
        Some(json!({"product":"studio","code":key,"result":"open","accept":true})),
        404,
    )
    .await;
    let mut changed = post;
    changed["product"] = json!("studio");
    lab.call("/api/feedback", Some(changed), 409).await;
    for kind in ["config", "network"] {
        let p = handle(
            &core,
            "POST",
            "preview",
            json!({"kind":kind,"body":"原生端新增分类合成样本，测试配置切换和网络。"}),
        )
        .await
        .unwrap();
        let submit = handle(
            &core,
            "POST",
            "submit",
            json!({"ticket":p["ticket"],"confirm":true}),
        )
        .await
        .unwrap();
        assert!(submit["state"] == "sent");
        let status = handle(&core, "POST", "status", json!({"code":submit["code"]}))
            .await
            .unwrap();
        assert!(submit["receipt"]["id"] == status["receipt"]["id"]);
    }
    let entries = handle(&core, "POST", "receipts", json!({})).await.unwrap();
    assert!(entries["items"].as_array().unwrap().len() == 3);
    core.close().await;
}
