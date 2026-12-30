//! 当轮响应凭据只阻止本次自动降级，不阻止用户再次发起独立请求。
use super::*;

#[test]
fn 回执只认协议内的本轮编号或执行状态() {
    for item in [
        json!({"response_id":"resp_here"}),
        json!({"id":"resp_here"}),
        json!({"response":{"id":"resp_here"}}),
        json!({"error":{"response_id":"resp_here"}}),
        json!({"response":{"error":{"response":{"id":"resp_here"}}}}),
        json!({"error":{"error":{"response":{"id":"resp_here"}}}}),
        json!({"message":{"error":{"response_id":"resp_here"}}}),
        json!({"error":{"message":{"error":{"response_id":"resp_here"}}}}),
        json!({"error":{"status":"in_progress"}}),
        json!({"type":"response.queued"}),
    ] {
        assert!(retry::current_response(&item));
    }
    assert!(!retry::current_response(&json!({
        "response_id":null,"request_id":"req","previous_response_id":"resp_prev",
        "headers":{"response_id":"resp_other"},"trace_id":"trace",
        "error":{"id":"event","previous_response_id":"resp_prev","message":"response_id: resp_here",
                 "error":{"id":"event"}}})));
}

#[tokio::test]
async fn 原生创建收到本轮号时只交付一次并允许用户重提() {
    let t = Sandbox::new();
    let mock = Mock::default();
    t.main(&mock.start().await);
    let err = json!({"type":"error","status":400,"response_id":"resp_current",
        "error":{"code":"invalid_parameter","param":"comparison_response_id","message":"不支持"}});
    mock.ws(WsReply::Events(vec![complete_event("resp_warm")]));
    mock.ws(WsReply::Events(vec![err.clone()]));
    mock.ws(WsReply::Events(vec![complete_event("resp_next")]));
    let root = t.start(true).await;
    let mut client = ws_client(&root, ROUTE).await;
    let body = json!({"model":MODEL,"input":"本地合成"});
    ws_turn(&mut client, body.clone()).await;
    assert_eq!(ws_turn(&mut client, body.clone()).await, [err]);
    let rows = t.wait_logs(2).await;
    assert_eq!(rows[0]["retryBlocked"], "uncertain");
    assert_eq!(rows[0]["attempts"], 1);
    assert_eq!(
        mock.frames.lock()[1]["prompt_cache_options"]["comparison_response_id"],
        "resp_warm"
    );
    assert_eq!(mock.frames.lock().len(), 2);
    assert_eq!(
        ws_turn(&mut client, body).await,
        [complete_event("resp_next")]
    );
    assert_eq!(mock.frames.lock().len(), 3);
    drop(client);
    t.core.close().await;
}

#[test]
fn 已有本轮号不能借续接提示展开历史() {
    let mut err = json!({"type":"error","status":400,"previous_response_id":"resp_old","error":{
        "id":"err","request_id":"req","code":"invalid_parameter","param":"comparison_response_id",
        "message":"unsupported parameter; previous_response_id not found"}});
    assert!(ws::missing_continuation(400, &err));
    err["response_id"] = json!("resp_now");
    assert!(!ws::missing_continuation(400, &err));
    assert!(ws::missing_continuation(
        404,
        &json!({"error":{"code":"previous_response_not_found"}})
    ));
}
