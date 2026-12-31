//! 同一站点、不同合成凭据：按回环上游实际收到的请求验证分组选路。
use super::*;

fn bind_ordinary_only(t: &Sandbox, url: &str) -> Value {
    let vip = t.provider(
        "codex",
        OPENAI,
        url,
        "mock-vip-main",
        json!({"phuketGroupId":142,"phuketGroupName":"VIP专属分组 Pro 500"}),
        true,
    );
    let ordinary = t.provider(
        "codex",
        OPENAI,
        url,
        "mock-ordinary-only",
        json!({"phuketGroupId":155,"inFailoverQueue":true}),
        false,
    );
    let mut fast = t.core.db.get("fastMode").unwrap();
    fast["speedMode"] = json!("standard");
    fast["routeAstraToOnlyAstra"] = json!(true);
    fast["astraOnlyProviderId"] = ordinary["id"].clone();
    t.core.db.set("fastMode", &fast).unwrap();
    vip
}

#[tokio::test]
async fn http_and_ws_follow_current_group_without_crossing_only_astra_routes() {
    let t = Sandbox::new();
    let mock = Mock::default();
    let url = mock.start().await;
    let vip = bind_ordinary_only(&t, &url);
    let ordinary = t.provider("codex", OPENAI, &url, "mock-main", json!({}), false);
    t.provider(
        "codex",
        OPENAI,
        &url,
        "mock-vip-only",
        json!({"phuketGroupName":"VIP Only Astra","inFailoverQueue":true}),
        false,
    );
    let root = t.start(true).await;
    let mut client = ws_client(&root, ROUTE).await;
    for (main, main_key, only_key) in [
        (&vip, "mock-vip-main", "mock-vip-only"),
        (&ordinary, "mock-main", "mock-ordinary-only"),
    ] {
        let main_id = s(main, "id");
        t.core.db.set_current("codex", main_id).unwrap();
        for (model, base, tier, key) in [
            (MODEL, MODEL, "default", only_key),
            ("gpt-6.3-astra--fast", MODEL, "priority", only_key),
            ("gpt-6.2-sol", "gpt-6.2-sol", "default", main_key),
        ] {
            let id = format!("http-{main_id}-{model}");
            mock.push(Reply::success(&id));
            let res = t
                .post(&root, json!({"model":model,"input":"分组验证"}))
                .send()
                .await
                .unwrap();
            assert_eq!(res.status(), 200);
            assert_eq!(res.json::<Value>().await.unwrap()["id"], id);
            let mut seen = mock.seen.lock();
            assert_eq!(seen.len(), 1, "每次请求只能转发一次");
            let req = seen.pop().unwrap();
            assert_eq!(req.headers["authorization"], format!("Bearer {key}"));
            assert_eq!(req.body["model"], base);
            assert_eq!(req.body["service_tier"], tier);
        }

        // 保持下游连接，切换主线后不能沿用上一分组的上游握手。
        let id = format!("ws-{main_id}");
        mock.ws(WsReply::Events(vec![complete_event(&id)]));
        let events = ws_turn(&mut client, json!({"model":MODEL,"input":"换线验证"})).await;
        assert_eq!(events.last().unwrap()["response"]["id"], id);
        let mut upgrades = mock.upgrades.lock();
        assert_eq!(upgrades.len(), 1);
        let headers = upgrades.pop().unwrap();
        assert_eq!(headers["authorization"], format!("Bearer {only_key}"));
    }
    assert_eq!(mock.frames.lock().len(), 2);
    assert!(mock.seen.lock().is_empty());
    drop(client);
    stop(&t.core).await.unwrap();
}

#[tokio::test]
async fn missing_vip_only_astra_rejects_before_any_upstream_request() {
    const CODE: &str = "VIP_ASTRA_ONLY_PROVIDER_MISSING";
    let t = Sandbox::new();
    let mock = Mock::default();
    bind_ordinary_only(&t, &mock.start().await);
    let root = t.start(true).await;
    for model in [MODEL, "gpt-6.3-astra--fast"] {
        let res = t
            .post(&root, json!({"model":model,"input":"缺少专线"}))
            .send()
            .await
            .unwrap();
        assert_eq!(res.status(), 503);
        let body = res.json::<Value>().await.unwrap();
        assert_eq!(body["error"]["code"], CODE);
        let message = s(&body["error"], "message");
        assert!(message.contains("VIP") && message.contains("Astra"));
        assert!(message.contains("配置") || message.contains("绑定"));
    }
    let mut client = ws_client(&root, ROUTE).await;
    let events = ws_turn(&mut client, json!({"model":MODEL,"input":"缺少专线"})).await;
    assert_eq!(events.len(), 1);
    assert_eq!(events[0]["status"], 503);
    assert_eq!(events[0]["error"]["code"], CODE);
    assert!(mock.seen.lock().is_empty());
    assert!(mock.upgrades.lock().is_empty());
    assert!(mock.frames.lock().is_empty());
    drop(client);
    stop(&t.core).await.unwrap();
}
