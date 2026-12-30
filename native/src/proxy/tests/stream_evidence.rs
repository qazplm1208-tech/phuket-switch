//! 仅使用合成帧、临时库和随机回环端口，不调用模型。
use super::*;
use std::sync::atomic::{AtomicUsize, Ordering};

const PRIVATE: &str = "SYNTHETIC-NOT-FOR-LOGGING";
const KEYS: [&str; 5] = [
    "observedOutput",
    "observedToolRequest",
    "observedUsage",
    "transportInterrupted",
    "terminalBeforeDisconnect",
];

fn evidence(row: &Value, expected: &[&str]) {
    assert!(
        !row.to_string().contains(PRIVATE),
        "日志不应含有原始事件内容"
    );
    for key in KEYS {
        if expected.contains(&key) {
            assert!(row[key] == true, "缺少正向证据 {key}");
        } else {
            assert!(row.get(key).is_none(), "不应写入 {key}");
        }
    }
}

#[tokio::test]
async fn sse_preserves_the_wire_and_distinguishes_text_tools_usage_and_placeholders() {
    let t = Sandbox::new();
    let mock = Mock::default();
    t.main(&mock.start().await);
    t.cfg(json!({"autoRetryCount":0,"failoverEnabled":false}));
    let root = t.start(false).await;
    let text = event(json!({"type":"response.output_text.delta","delta":PRIVATE}));
    let tool = event(json!({"type":"response.function_call_arguments.delta","delta":PRIVATE}));
    let usage =
        event(json!({"type":"response.in_progress","response":{"usage":{"input_tokens":3}}}));
    let full = event(complete_event("done"));
    let large = "x".repeat(320 * 1024);
    let cases: [(String, &[&str], u16); 12] = [
        (text.clone(), &["observedOutput"], 502),
        (tool.clone(), &["observedToolRequest"], 502),
        (usage.clone(), &["observedUsage"], 502),
        (
            text.clone() + &tool + &usage,
            &["observedOutput", "observedToolRequest", "observedUsage"],
            502,
        ),
        (
            event(
                json!({"type":"response.output_item.added","item":{"type":"message","role":"assistant","content":[]}}),
            ),
            &[],
            502,
        ),
        (
            event(
                json!({"type":"response.output_item.done","item":{"type":"function_call_output","output":PRIVATE}}),
            ),
            &[],
            502,
        ),
        (
            event(
                json!({"type":"response.created","response":{"tools":[{"type":"function","name":PRIVATE}]},"observedOutput":true,"observedToolRequest":true,"transportInterrupted":true}),
            ),
            &[],
            502,
        ),
        (
            event(json!({"type":"response.custom_tool_call_input.delta","delta":large})),
            &["observedToolRequest"],
            502,
        ),
        (
            event(json!({"type":"response.output_text.delta","delta":large})),
            &["observedOutput"],
            502,
        ),
        (
            format!("data: {{\"type\":\"response.output_text.delta\",\"delta\":\"{large}"),
            &[],
            502,
        ),
        (
            text.clone()
                + &event(json!({"type":"response.failed","response":{"error":{"status":502}}})),
            &[],
            502,
        ),
        (text + &tool + &usage + &full, &[], 200),
    ];
    for (index, (body, expected, code)) in cases.into_iter().enumerate() {
        mock.push(Reply::sse(body.clone()));
        let r = t
            .post(&root, json!({"model":MODEL,"input":"仅合成","stream":true}))
            .send()
            .await
            .unwrap();
        assert_eq!(r.status(), 200);
        assert!(r.bytes().await.unwrap().as_ref() == body.as_bytes());
        let rows = t.wait_logs(index + 1).await;
        assert_eq!(rows[0]["statusCode"], code);
        assert!(rows[0]["attempts"] == 1 && mock.seen.lock().len() == index + 1);
        evidence(&rows[0], expected);
    }
    t.core.db.flush_logs().await;
    let prior = t.logs();
    let reader = crate::db::Db::open(&t.core.data).unwrap();
    assert!(reader.logs(None, 100).unwrap()["items"] == prior);
    t.core.close().await;
}

#[tokio::test]
async fn true_read_disconnect_after_success_is_distinct_from_done_or_incomplete() {
    let t = Sandbox::new();
    let mock = Mock::default();
    t.main(&mock.start().await);
    t.cfg(json!({"autoRetryCount":0,"failoverEnabled":false}));
    let root = t.start(false).await;
    for (i,(body,terminal)) in [
        (event(json!({"type":"response.completed","response":{"status":"completed","output":[]}})),true),
        ("data: [DONE]\n\n".to_owned(),false),
        (event(json!({"type":"response.completed","response":{"status":"in_progress"}})),false),
        (event(json!({"type":"response.incomplete","response":{"status":"incomplete"}})),false),
        (event(json!({"type":"response.completed","response":{"status":"completed","incomplete_details":{"reason":PRIVATE}}})),false),
    ].into_iter().enumerate(){
        let (release,ready)=tokio::sync::oneshot::channel::<()>();
        let head=Bytes::from(body.clone());
        let broken=stream::once(async move{Ok::<_,std::io::Error>(head)}).chain(stream::once(async move{
            let _=ready.await;
            Err(std::io::Error::from(std::io::ErrorKind::ConnectionReset))
        }));
        mock.push(Reply::sse(Body::from_stream(broken)));
        let mut r=t.post(&root,json!({"model":MODEL,"input":"合成","stream":true})).send().await.unwrap();
        assert_eq!(r.status(),200);
        assert!(r.chunk().await.unwrap().unwrap().as_ref()==body.as_bytes());
        release.send(()).unwrap();
        assert!(r.bytes().await.is_err());
        let rows=t.wait_logs(i+1).await;
        assert!(rows[0]["statusCode"]==502 && rows[0]["upstreamStatus"]==200);
        assert_eq!(mock.seen.lock().len(),i+1);
        if terminal {evidence(&rows[0],&["transportInterrupted","terminalBeforeDisconnect"]);}
        else {evidence(&rows[0],&["transportInterrupted"]);}
    }
    t.core.close().await;
}

#[tokio::test]
async fn native_websocket_tool_request_then_close_does_not_claim_execution_or_http() {
    let t = Sandbox::new();
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    t.main(&format!("http://{}", listener.local_addr().unwrap()));
    let seen = Arc::new(AtomicUsize::new(0));
    let counter = seen.clone();
    let api=Router::new().fallback(move |upgrade:WebSocketUpgrade|{
        let n=counter.clone();
        async move{upgrade.on_upgrade(move|mut socket|async move{
            if socket.recv().await.is_some(){
                n.fetch_add(1,Ordering::SeqCst);
                let item=json!({"type":"response.output_item.added","item":{"type":"function_call","name":PRIVATE,"arguments":PRIVATE,"call_id":PRIVATE}});
                socket.send(Message::Text(item.to_string().into())).await.unwrap();
                socket.send(Message::Close(None)).await.unwrap();
            }
        })}
    });
    let task = tokio::spawn(async move {
        axum::serve(listener, api).await.unwrap();
    });
    let root = t.start(true).await;
    let mut client = ws_client(&root, ROUTE).await;
    let events = ws_turn(&mut client, json!({"model":MODEL,"input":"合成"})).await;
    assert!(events[0]["item"]["name"] == PRIVATE);
    let rows = t.wait_logs(1).await;
    assert!(rows[0]["statusCode"] == 502 && rows[0].get("upstreamStatus").is_none());
    assert_eq!(seen.load(Ordering::SeqCst), 1);
    evidence(&rows[0], &["observedToolRequest", "transportInterrupted"]);
    drop(client);
    t.core.close().await;
    task.abort();
}

#[tokio::test]
async fn observation_resets_while_the_original_replay_guard_remains() {
    let t = Sandbox::new();
    t.main("http://127.0.0.1");
    let body = json!({"model":MODEL,"stream":true,"input":"合成"});
    let plan = t.plan(ROUTE, &body, HeaderMap::new());
    for (i, via_retry) in [false, true].into_iter().enumerate() {
        let mut trace = metrics::Trace::new(&t.core, &plan, &body, None, false, Instant::now());
        trace.attempt("http");
        trace.http_headers(200);
        for v in [
            json!({"type":"response.output_text.delta","delta":PRIVATE}),
            json!({"type":"response.function_call_arguments.delta","delta":PRIVATE}),
            json!({"type":"response.completed","response":{"status":"completed","usage":{"input_tokens":1}}}),
        ] {
            trace.upstream_event(&v);
            trace.observe(&v);
        }
        trace.disconnected();
        if via_retry {
            trace.retry("cache", 502);
        }
        trace.attempt("http");
        trace.http_headers(200);
        trace.truncated();
        let rows = t.wait_logs(i + 1).await;
        assert!(
            rows[0]["statusCode"] == 502
                && rows[0]["attempts"] == 2
                && rows[0]["retryBlocked"] == "result"
        );
        evidence(&rows[0], &[]);
    }
    t.core.close().await;
}
