//! 只使用回环模拟端；同一批已读证据必须先于缓存降级或网关恢复。
use super::*;

fn refusal() -> Value {
    json!({"type":"error","status":400,"error":{"code":"invalid_parameter","message":"不支持","param":"prompt_cache_options.comparison_response_id"}})
}

#[test]
fn 首事件按任意位置分片不遗漏同批业务或半帧() {
    let head = event(refusal()).replace('\n', "\r\n");
    let output = event(json!({"type":"response.output_text.delta","delta":"合成"}));
    for (tail, expected) in [
        ("", None),
        (":ping\n\n", None),
        (":ping", None),
        ("data: [DONE]\n\n", None),
        ("d", Some("uncertain")),
        ("event: response.created\n", Some("uncertain")),
        ("data: {", Some("uncertain")),
        ("data: {坏}\n\n", Some("uncertain")),
        (head.as_str(), Some("uncertain")),
        (output.as_str(), Some("result")),
    ] {
        let bytes = [head.as_bytes(), tail.as_bytes()].concat();
        // 末行的 CR 已是有效分隔符；在它之后抵达的 LF 不算同批。
        for split in 0..head.len() - 1 {
            let mut decoder = metrics::Sse::new(65536);
            assert!(decoder.push(&bytes[..split]).is_empty());
            let frames = decoder.push(&bytes[split..]);
            assert_eq!(retry::batch_block(&decoder, &frames), expected);
        }
    }
}

#[tokio::test]
async fn 自动参数拒绝与输出同到时不重提也不替换原答() {
    for ws in [false, true] {
        let t = Sandbox::new();
        let mock = Mock::default();
        t.main(&mock.start().await);
        t.cfg(json!({"autoRetryCount":1}));
        let root = t.start(ws).await;
        let raw =
            event(refusal()) + &event(json!({"type":"response.output_text.delta","delta":"合成"}));
        mock.push(Reply::sse(event(complete_event("resp_warm"))));
        mock.push(Reply::sse(raw.clone()));
        mock.push(Reply::sse(event(complete_event("resp_next"))));
        let body = json!({"model":MODEL,"input":"合成","stream":true});
        if ws {
            let mut client = ws_client(&root, ROUTE).await;
            ws_turn(&mut client, body.clone()).await;
            assert_eq!(ws_turn(&mut client, body).await, [refusal()]);
        } else {
            let send = || t.post(&root, body.clone()).header("session_id", "local");
            send().send().await.unwrap().bytes().await.unwrap();
            assert_eq!(send().send().await.unwrap().text().await.unwrap(), raw);
        }
        let rows = t.wait_logs(2).await;
        assert_eq!(rows[0]["retryBlocked"], "result");
        assert_eq!(rows[0]["attempts"], 1);
        {
            let seen = mock.seen.lock();
            assert_eq!(seen.len(), 2);
            assert_eq!(
                seen[1].body["prompt_cache_options"]["comparison_response_id"],
                "resp_warm"
            );
        }
        t.core.close().await;
    }
}
