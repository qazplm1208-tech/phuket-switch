//! 回环 HTTP/1.1 的空闲回收、在途流和正常连续复用。
use super::*;

#[tokio::test]
async fn short_idle_is_enforced_before_reusing_a_connection_without_replaying() {
    let t = Sandbox::new();
    let mock = Mock::default();
    t.main(&mock.start().await);
    let root = t.start(false).await;
    for serial in 0..3 {
        mock.push(Reply::success("resp_ok").header("keep-alive", "timeout=0"));
        let response = t
            .post(
                &root,
                json!({"model":MODEL,"input":"单次请求","stream":false}),
            )
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), 200);
        assert!(response.headers().get("keep-alive").is_none());
        assert_eq!(response.json::<Value>().await.unwrap()["id"], "resp_ok");
        if serial < 2 {
            sleep(Duration::from_millis(90)).await;
        }
    }
    let rows = t.wait_logs(3).await;
    assert!(
        list(&rows)
            .iter()
            .all(|r| r["attempts"] == 1 && r["statusCode"] == 200)
    );
    {
        let seen = mock.seen.lock();
        assert_eq!(seen.len(), 3);
        assert_ne!(seen[0].peer, seen[1].peer);
        // 第二代仍使用连接池：空闲到期由底层逐连接处理，不能只换一次池。
        assert_ne!(seen[1].peer, seen[2].peer);
    }
    t.core.close().await;
}

#[tokio::test]
async fn short_idle_never_expires_an_active_sse_response() {
    let t = Sandbox::new();
    let mock = Mock::default();
    t.main(&mock.start().await);
    let root = t.start(false).await;
    let first = event(json!({"type":"response.output_text.delta","delta":"先交付"}));
    let last = event(complete_event("resp_end"));
    let (tx, rx) = tokio::sync::oneshot::channel::<()>();
    let head = first.clone();
    let tail = last.clone();
    let chunks = stream::once(async move { Ok::<_, std::io::Error>(Bytes::from(head)) }).chain(
        stream::once(async move {
            let _ = rx.await;
            Ok(Bytes::from(tail))
        }),
    );
    mock.push(Reply::sse(Body::from_stream(chunks)).header("keep-alive", "timeout=0"));
    let mut sse = t
        .post(&root, json!({"model":MODEL,"stream":true,"input":"保持流"}))
        .send()
        .await
        .unwrap();
    assert_eq!(
        timeout(Duration::from_secs(1), sse.chunk())
            .await
            .unwrap()
            .unwrap()
            .unwrap()
            .as_ref(),
        first.as_bytes()
    );
    sleep(Duration::from_millis(90)).await;
    mock.push(Reply::success("resp_next"));
    let next = t
        .post(&root, json!({"model":MODEL,"input":"并行请求"}))
        .send()
        .await
        .unwrap();
    assert_eq!(next.json::<Value>().await.unwrap()["id"], "resp_next");
    tx.send(()).unwrap();
    assert_eq!(sse.text().await.unwrap(), last);
    let rows = t.wait_logs(2).await;
    assert_eq!(mock.seen.lock().len(), 2);
    assert!(
        list(&rows)
            .iter()
            .all(|r| r["attempts"] == 1 && r["outcome"] == "completed")
    );
    t.core.close().await;
}
