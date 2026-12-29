use super::*;
use crate::Core;
use parking_lot::Mutex;
use serde_json::{Value, json};
use std::collections::VecDeque;

pub(super) fn isolated() -> (tempfile::TempDir, Core) {
    let manifest = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    let root = if manifest.ends_with("native") {
        manifest.parent().unwrap().join(".desktop/native")
    } else {
        manifest.to_path_buf()
    };
    std::fs::create_dir_all(&root).unwrap();
    let dir = tempfile::tempdir_in(root).unwrap();
    let mut core = Core::isolated(dir.path()).unwrap();
    core.base_url = "http://127.0.0.1:41700".into();
    (dir, core)
}

pub(super) struct Memory {
    replies: Mutex<VecDeque<reqwest::Response>>,
    pub(super) calls: Mutex<Vec<reqwest::Request>>,
}

impl Memory {
    pub(super) fn new(responses: impl IntoIterator<Item = reqwest::Response>) -> Self {
        Self {
            replies: Mutex::new(responses.into_iter().collect()),
            calls: Mutex::default(),
        }
    }
}

impl measure::Sender for Memory {
    async fn send(
        &self,
        request: reqwest::Request,
    ) -> std::result::Result<reqwest::Response, reqwest::Error> {
        self.calls.lock().push(request);
        Ok(self.replies.lock().pop_front().expect("不应额外发送请求"))
    }
}

pub(super) fn mock(status: u16, body: Value) -> reqwest::Response {
    http::Response::builder()
        .status(status)
        .header("content-type", "application/json")
        .body(body.to_string())
        .unwrap()
        .into()
}

pub(super) fn stream(raw: &str) -> reqwest::Response {
    http::Response::builder()
        .header("content-type", "text/event-stream; charset=utf-8")
        .body(raw.to_owned())
        .unwrap()
        .into()
}

pub(super) fn body(request: &reqwest::Request) -> Value {
    serde_json::from_slice(request.body().unwrap().as_bytes().unwrap()).unwrap()
}

pub(super) fn row(id: &str) -> Value {
    json!({"id":id,"createdAt":"2026-12-19T02:01:03.000Z","model":"gpt-test","effectiveModel":"gpt-test",
        "protocol":"openai-responses","appType":"codex","providerId":"供应商甲","conversationTag":"隐藏标签",
        "phuketGroupId":37,"statusCode":200,"latencyMs":2000,"streaming":true,
        "inputTokens":1000,"cachedTokens":900,"outputTokens":11})
}

pub(super) fn patch(mut base: Value, extra: Value) -> Value {
    for (k, v) in extra.as_object().unwrap() {
        base[k] = v.clone();
    }
    base
}

#[test]
fn group_health_excludes_unreported_cancelled_and_unsent() {
    let rows = [
        patch(row("1"), json!({"firstTokenMs":300})),
        patch(
            row("2"),
            json!({"providerId":"其他","firstTokenMs":100,"inputTokens":200,"cachedTokens":0}),
        ),
        patch(
            row("3"),
            json!({"ttftMs":77,"cachedTokens":null,"streaming":false}),
        ),
        patch(row("4"), json!({"statusCode":502,"outcome":"truncated"})),
        patch(
            row("5"),
            json!({"statusCode":409,"outcome":"not_sent","attempts":0}),
        ),
        patch(row("6"), json!({"statusCode":499,"outcome":"cancelled"})),
        patch(
            row("7"),
            json!({"phuketGroupId":29,"streaming":false,"cachedTokens":null}),
        ),
        patch(row("8"), json!({"inference":false})),
    ];
    let groups = health(&rows);
    assert_eq!(groups[0]["count"], 4);
    assert_eq!(groups[0]["successPct"].as_f64(), Some(75.0));
    assert_eq!(groups[0]["firstToken"], 200);
    assert_eq!(groups[0]["interrupted"], 1);
    assert_eq!(groups[0]["streams"], 3);
    assert_eq!(groups[0]["cachePct"].as_f64(), Some(75.0));
    assert_eq!(groups[0]["cancelled"], 1);
    assert!(groups[1]["cachePct"].is_null());
    assert!(groups[1]["interruptionPct"].is_null());
    assert!(groups[1]["firstToken"].is_null());
    assert_eq!(
        insights::tier_trace(
            &json!({"serviceTier":"priority","clientServiceTier":"default","actualServiceTier":"default"})
        ),
        "客户端 标准 → 发出 Fast → 上游 标准"
    );
}

#[test]
fn report_whitelists_routes_aliases_and_degraded_network_details() {
    let private = "https://alice:pass@private.example:8000/v1?key=sk-private-fake 私密正文";
    let log = patch(
        row("1"),
        json!({
        "error":private,"model":private,"effectiveModel":private,"providerName":private,
        "phuketGroupName":private,"conversationTag":private,"providerId":private,"transport":"websocket",
        "upstreamTransport":"http","statusCode":502,"attempts":2,"fallbackReason":"ws_interrupted",
        "retryEvents":[{"status":503,"reason":"fast"}],"retryBlocked":"result"}),
    );
    let network = json!({"targetUrl":private,"report":private,"finishedAt":"2026-12-19T02:01:03Z",
        "routing":{"active":"proxy","config":{"mode":"auto"},"proxyId":private,"reason":private,
            "directPath":{"route":"physical","state":"ready","selectedResolver":1,"winner":2,
                "resolvers":[{"resolver":1,"entries":[2],"dnsMs":7,"name":private}],
                "endpoints":[{"id":2,"ok":true,"family":6,"latencyMs":200,"upperBound":14,"target":private}]}},
        "dns":{"kind":"virtual","detail":private},"proxy":{"configured":true,"proxyUrl":private,"label":private,
            "error":private,"ok":false,"api":[{"tlsMs":48,"ok":false,"error":private,"failedAt":"response"}]}});
    let second = patch(
        log.clone(),
        json!({"createdAt":private,"serviceTier":private,"appType":private,"outcome":private}),
    );
    let report = report::render(&[log, second], &network, &Value::Null);
    for forbidden in [
        "alice",
        "private",
        "pass",
        "https",
        "sk-",
        "私密",
        "8000",
        "隐藏标签",
        "供应商甲",
    ] {
        assert!(!report.contains(forbidden));
    }
    for expected in [
        "WS → HTTP",
        "503 Fast 回退",
        "TLS 48",
        "已有输出或用量",
        "等待响应",
        "虚拟地址",
        "入口 2",
        "合计 207 ms",
        "≤ 14 跳",
        "C1 / M1",
    ] {
        assert!(report.contains(expected), "缺少字段：{expected}");
    }
}

#[test]
fn report_distinguishes_unsent_throttle_cache_markers_and_limits_rows() {
    let mut rows = vec![
        patch(
            row("1"),
            json!({"statusCode":409,"attempts":0,"outcome":"not_sent","error":"不要输出此消息"}),
        ),
        patch(
            row("2"),
            json!({"statusCode":429,"attempts":0,"outcome":"not_sent"}),
        ),
        patch(
            row("3"),
            json!({"statusCode":429,"attempts":1,"outcome":"failed","retryAfterMs":20000}),
        ),
        patch(
            row("4"),
            json!({"statusCode":400,"nativeCache":{"diagnostic":"sent","breakpoint":"added"}}),
        ),
        patch(
            row("5"),
            json!({"statusCode":400,"nativeCache":{"diagnostic":"client","breakpoint":"off"}}),
        ),
        patch(
            row("6"),
            json!({"statusCode":422,"nativeCache":{"diagnostic":"off","breakpoint":"off"}}),
        ),
    ];
    let report = report::render(&rows, &Value::Null, &Value::Null);
    for expected in [
        "未附加缓存扩展",
        "自动对照、自动断点",
        "客户端对照",
        "→ 未发送",
        "限流等待 20000 ms",
        "旧版未发送 2",
    ] {
        assert!(report.contains(expected));
    }
    assert!(!report.contains("不要输出此消息"));
    rows.resize(110, row("x"));
    let report = report::render(&rows, &Value::Null, &Value::Null);
    assert!(report.contains("共 100 条"));
    assert_eq!(
        report.lines().filter(|l| l.starts_with("| 2026-")).count(),
        100
    );
}

#[test]
fn observer_separates_first_text_decode_cache_and_finish() {
    let input = concat!(
        "\u{feff}: 心跳\r\n\r\nevent: response.created\ndata: {}\n\n",
        "event: response.output_text.delta\r\ndata: {\r\ndata: \"delta\":\"首🙂\"}\r\n\r\n"
    );
    let mut metrics = metrics::Metrics::new(5);
    let mut decoder = metrics::Stream::default();
    for byte in input.as_bytes() {
        decoder.push(&[*byte], &mut metrics, 10);
    }
    decoder.push(
        b"data: {\"type\":\"response.output_text.delta\",\"delta\":\"abc\"}\n\n",
        &mut metrics,
        110,
    );
    let completed = json!({"type":"response.completed","response":{"output_text":"不重复",
        "usage":{"input_tokens":9,"input_tokens_details":{"cached_tokens":6},"output_tokens":12,"output_tokens_details":{"reasoning_tokens":1}}}});
    decoder.push(format!("data: {completed}").as_bytes(), &mut metrics, 220);
    decoder.finish(&mut metrics, 220);
    assert_eq!(metrics.text, "首🙂ab");
    assert_eq!(metrics.first, Some(10));
    assert_eq!(metrics.decode_rate(), Some(100.0));
    assert_eq!(metrics.cache_pct(), Some(200.0 / 3.0));
    assert!(metrics.terminal);
    let mut stats = metrics::Metrics::new(32);
    stats.observe(&json!({"type":"message_start","message":{"usage":{"input_tokens":3,"cache_read_input_tokens":5,"cache_creation_input_tokens":2}}}),"",1);
    stats.observe(
        &json!({"type":"message_delta","usage":{"output_tokens":4}}),
        "",
        2,
    );
    assert_eq!(stats.input(), Some(10));
    assert_eq!(stats.output, Some(4));
    assert_eq!(stats.cache_pct(), Some(50.0));
    assert!(stats.first.is_none());
}

#[tokio::test]
async fn routes_are_exact_reject_bad_input_and_do_not_infer_on_empty_state() {
    let (_dir, core) = isolated();
    for (method, path, params, status) in [
        ("GET", "/api/proxy/billing", json!({}), 401),
        (
            "GET",
            "/api/diagnostics/workbench-models",
            json!({"keyId":"17"}),
            401,
        ),
        (
            "GET",
            "/api/diagnostics/workbench-models",
            json!({"keyId":"017"}),
            400,
        ),
        (
            "POST",
            "/api/diagnostics/connection",
            json!({"keyId":17,"model":"gpt-test"}),
            401,
        ),
        (
            "POST",
            "/api/diagnostics/connection",
            json!({"keyId":17,"model":"错误 型号"}),
            400,
        ),
        (
            "POST",
            "/api/diagnostics/connection",
            json!({"keyId":17,"model":"ok","url":"错误"}),
            400,
        ),
        ("POST", "/api/lab/chat-test", json!({"providerId":"p"}), 400),
        ("GET", "/api/lab/chat-test", json!({}), 404),
        (
            "POST",
            "/api/lab/speed-compare",
            json!({"providerId":"p","runs":15}),
            400,
        ),
        ("POST", "/api/lab/speed-compare/extra", json!({}), 404),
        ("GET", "/api/proxy/billing", json!({"id":1}), 400),
    ] {
        assert_eq!(
            handle(&core, method, path, params)
                .await
                .unwrap_err()
                .status,
            status
        );
    }
    core.db.add_log(&row("only"), None).unwrap();
    let exported = report(&core).unwrap();
    assert!(exported.contains("共 1 条"));
    assert!(!exported.contains("供应商甲"));
    assert_eq!(core.db.logs(None, 100).unwrap()["total"], 1);
}

/// 使用隔离数据库和临时回环模拟上游联调真实云端适配层；模型和账单全部为固定样本。
#[tokio::test]
async fn all_five_routes_use_isolated_local_fixtures() {
    use axum::{
        Json, Router,
        body::Bytes,
        http::{HeaderMap, StatusCode, Uri},
        response::IntoResponse,
    };
    use std::sync::Arc;
    let (_dir, mut core) = isolated();
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
        .await
        .unwrap();
    core.base_url = format!("http://{}", listener.local_addr().unwrap());
    core.client = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap();
    let calls = Arc::new(Mutex::new(Vec::<String>::new()));
    let capture = calls.clone();
    let router=Router::new().fallback(move |uri:Uri,headers:HeaderMap,raw:Bytes|{
        let calls=capture.clone();
        async move{
            let path=uri.path();
            calls.lock().push(path.to_owned());
            let body=serde_json::from_slice::<Value>(&raw).unwrap_or_default();
            if path.starts_with("/api/") {
                assert!(headers.get("authorization").is_some_and(|v|v=="Bearer fixture-session"));
                assert_eq!(headers["x-user-ui-request"],"1");
            }
            let data=match path {
                "/api/v1/keys"=>json!({"items":[{"id":17,"user_id":38,"group_id":65,"status":"active",
                    "key":"fixture-secret","name":"检测 fixture-secret","quota":10,"quota_used":2}],"total":1}),
                "/api/v1/model-plaza"=>json!([{"id":65,"platform":"openai","name":"测试","models":[
                    {"name":"gpt-test"},{"name":"movie-test","video_prices":{"base":1.0}}]}]),
                "/api/v1/groups/available"=>json!([{"id":65,"name":"测试","platform":"openai","status":"active"}]),
                "/api/v1/groups/rates"=>json!([]),
                "/api/v1/workbench/models"=>{
                    assert!(uri.query().unwrap_or_default().contains("key_id=17"));
                    json!({"models":["gpt-test","movie-test","claude-other","sora-2"]})
                }
                "/api/v1/workbench/chat/completions"=>{
                    assert_eq!(headers["x-api-key-id"],"17");
                    assert_eq!(body["max_tokens"],32);
                    return Json(json!({"choices":[{"message":{"content":"OK"}}]})).into_response();
                }
                "/v1/responses"=>{
                    assert!(!headers.contains_key("x-api-key-id"));
                    if body["model"]=="gpt-forbidden" {
                        assert!(headers.get("authorization").is_some_and(|v|v=="Bearer fixture-secret"));
                        return (StatusCode::FORBIDDEN,Json(json!({"error":{"message":"拒绝 fixture-secret"}}))).into_response();
                    }
                    assert!(headers.get("authorization").is_some_and(|v|v=="Bearer fixture-local"));
                    return ([("content-type","text/event-stream")],concat!(
                        "data: {\"type\":\"response.output_text.delta\",\"delta\":\"本地模拟\"}\n\n",
                        "data: {\"type\":\"response.completed\",\"response\":{\"usage\":{\"input_tokens\":7,\"output_tokens\":3}}}\n\n"
                    )).into_response();
                }
                "/api/v1/auth/me"=>json!({"id":38,"balance":88.5}),
                "/api/v1/usage"=>{
                    assert!(uri.query().unwrap_or_default().contains("page_size=100"));
                    json!({"items":[{"id":44,"model":"gpt-test","group_id":37,"created_at":"2026-12-19T02:01:05.500Z",
                        "input_tokens":100,"cache_read_tokens":900,"output_tokens":11,"actual_cost":0.0045,
                        "api_key":{"key":"fixture-secret"}}],"total":1})
                }
                _=>return StatusCode::NOT_FOUND.into_response()
            };
            Json(json!({"code":0,"data":data})).into_response()
        }
    });
    let task = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    core.db
        .set(
            "phuketSession",
            &json!({"account":{"id":38},"token":"fixture-session"}),
        )
        .unwrap();
    core.db.add_log(&row("only"), Some(38)).unwrap();
    let provider=core.db.create_provider(&json!({
        "appType":"codex","protocol":"openai-responses","name":"模拟测试","apiKey":"fixture-local",
        "baseUrl":format!("{}/v1",core.base_url),"model":"gpt-test"
    })).unwrap();
    let list = handle(
        &core,
        "GET",
        "/api/diagnostics/workbench-models",
        json!({"keyId":"17"}),
    )
    .await
    .unwrap();
    assert_eq!(list, json!([{"id":"gpt-test","label":"gpt-test"}]));
    let check = handle(
        &core,
        "POST",
        "/api/diagnostics/connection",
        json!({"keyId":17,"model":"gpt-forbidden"}),
    )
    .await
    .unwrap();
    assert_eq!(check["overallStatus"], "local_failed");
    assert_eq!(check["guidance"]["action"], "create_key_and_retest");
    assert_eq!(check["guidance"]["balanceCheck"]["accountBalance"], 88.5);
    assert_eq!(check["guidance"]["recreateGroupId"], 65);
    let chat = handle(
        &core,
        "POST",
        "/api/lab/chat-test",
        json!({"providerId":provider["id"],"prompt":"本地模拟"}),
    )
    .await
    .unwrap();
    assert_eq!(chat["text"], "本地模拟");
    assert_eq!(chat["inputTokens"], 7);
    let comparison = handle(
        &core,
        "POST",
        "/api/lab/speed-compare",
        json!({"providerId":provider["id"],"runs":1}),
    )
    .await
    .unwrap();
    assert_eq!(array(&comparison["samples"]).len(), 2);
    assert_eq!(comparison["samples"][1]["serviceTier"], "priority");
    let (bill, shared) = tokio::join!(
        handle(&core, "GET", "/api/proxy/billing", json!({})),
        handle(&core, "GET", "/api/proxy/billing", json!({})),
    );
    let bill = bill.unwrap();
    assert_eq!(bill, shared.unwrap());
    assert_eq!(bill["items"], json!([{"logId":"only","actualCost":0.0045}]));
    for result in [check, chat, comparison, bill] {
        assert!(!result.to_string().contains("fixture-"));
    }
    let count = |path: &str| calls.lock().iter().filter(|p| p.as_str() == path).count();
    assert_eq!(count("/api/v1/usage"), 1);
    assert_eq!(count("/api/v1/auth/me"), 1);
    assert_eq!(count("/api/v1/workbench/chat/completions"), 1);
    assert_eq!(count("/v1/responses"), 4);
    assert_eq!(core.db.logs(None, 100).unwrap()["total"], 1);
    task.abort();
    let _ = task.await;
}

#[test]
fn management_handler_is_send_with_borrowed_routes() {
    fn require_send<T: Send>(_: T) {}
    let (_dir, core) = isolated();
    let route = String::from("/api/lab/speed-compare");
    let method = String::from("POST");
    require_send(handle(&core, &method, &route, json!({})));
}

#[tokio::test]
async fn timeout_and_truncated_stream_do_not_submit_again() {
    use std::{
        sync::atomic::{AtomicUsize, Ordering},
        time::Duration,
    };
    struct Delayed(AtomicUsize);
    impl measure::Sender for Delayed {
        async fn send(
            &self,
            _request: reqwest::Request,
        ) -> std::result::Result<reqwest::Response, reqwest::Error> {
            self.0.fetch_add(1, Ordering::Relaxed);
            std::future::pending().await
        }
    }
    let sender = Delayed(AtomicUsize::new(0));
    let mut post = measure::Post::new(
        Url::parse("https://example.invalid/v1/responses").unwrap(),
        "model-fast",
        json!({"model":"model-fast"}),
    );
    post.fallback = Some("model".to_owned());
    let result = measure::run(
        &sender,
        post,
        measure::Job::Compare,
        Duration::from_millis(5),
    )
    .await;
    assert_eq!(sender.0.load(Ordering::Relaxed), 1);
    assert!(result.status.is_none());
    assert_eq!(result.stats.failure.unwrap()["networkCode"], "TIMEOUT");
}

#[test]
fn status_observer_tolerates_large_snapshots_but_not_empty_done_markers() {
    let mut stats = metrics::Metrics::new(128);
    let mut decoder = metrics::Stream::default();
    decoder.push(b"data: [DONE]\n\n", &mut stats, 0);
    assert!(!stats.terminal);
    let frame = format!(
        "event: response.completed\ndata: {{\"response\":{{\"output_text\":\"{}\"}}}}\n\n",
        "x".repeat(300_000)
    );
    for chunk in frame.as_bytes().chunks(4093) {
        decoder.push(chunk, &mut stats, 1);
    }
    assert!(stats.terminal);
    assert_eq!(stats.text, "x".repeat(128));
    assert_eq!(stats.first, Some(1));
    assert!(stats.input().is_none());
    assert!(stats.output.is_none());
}

#[test]
fn cache_rates_use_reported_components_and_only_valid_denominators() {
    let measure = |usage: Value| {
        let mut stats = metrics::Metrics::default();
        stats.observe(&json!({"usage":usage}), "", 1);
        (stats.input(), stats.cache_pct())
    };
    for data in [
        json!({"prompt_tokens":2048,"prompt_cache_hit_tokens":1536}),
        json!({"prompt_tokens":"2048","prompt_tokens_details":{"cached_tokens":"1536"}}),
        json!({"input_tokens":2048,"output_tokens":8,"total_tokens":2056,"cache_read_input_tokens":1536}),
        json!({"input_tokens":2048,"input_tokens_details":{"cached_tokens":1536},
               "cache_read_input_tokens":1536,"cache_creation_input_tokens":256}),
        json!({"input_tokens":256,"cache_read_input_tokens":1536,"cache_creation_input_tokens":256}),
    ] {
        assert_eq!(measure(data), (Some(2048), Some(75.0)));
    }
    for read in [
        json!(null),
        json!(-1),
        json!(0.25),
        json!(2049),
        json!(9_007_199_254_740_992u64),
    ] {
        assert_eq!(
            measure(json!({"input_tokens":2048,"input_tokens_details":{"cached_tokens":read}})),
            (Some(2048), None)
        );
    }
    assert_eq!(
        measure(json!({"prompt_tokens":2048,"prompt_cache_hit_tokens":0})),
        (Some(2048), Some(0.0))
    );
    assert_eq!(
        measure(json!({"input_tokens":0,"input_tokens_details":{"cached_tokens":0}})),
        (Some(0), None)
    );
    assert_eq!(
        measure(json!({"input_tokens":0,"cache_read_input_tokens":2048})),
        (Some(2048), Some(100.0))
    );
    assert_eq!(
        measure(json!({"cache_read_input_tokens":2048})),
        (None, None)
    );
    assert_eq!(measure(json!({"input_tokens":2048})), (Some(2048), None));
}

#[test]
fn incremental_usage_matches_cumulative_receipts_in_any_chunking() {
    let mut wire = String::new();
    for frame in [
        json!({"type":"response.in_progress","response":{"usage":{"total_tokens":2056}}}),
        json!({"type":"response.in_progress","response":{"usage":{"cache_read_input_tokens":1536}}}),
        json!({"type":"response.output_text.delta","delta":"首字"}),
        json!({"type":"response.in_progress","response":{"usage":{"input_tokens":2048,"output_tokens":4}}}),
        json!({"type":"response.completed","response":{"usage":{"input_tokens":2048,"output_tokens":8}}}),
    ] {
        wire.push_str(&format!("data: {frame}\r\n\r\n"));
    }
    for n in [1, 7, 63, wire.len()] {
        let mut stats = metrics::Metrics::new(16);
        let mut stream = metrics::Stream::default();
        for part in wire.as_bytes().chunks(n) {
            stream.push(part, &mut stats, 13);
        }
        stream.finish(&mut stats, 15);
        assert_eq!(
            (stats.input(), stats.output, stats.cache_pct()),
            (Some(2048), Some(8), Some(75.0))
        );
        assert!(stats.terminal && stats.failure.is_none());
        assert_eq!(stats.first, Some(13));
        assert_eq!(stats.text, "首字");
    }
}

#[test]
fn gemini_and_messages_merge_output_without_adding_cumulative_snapshots() {
    for reversed in [false, true] {
        let mut events = [
            json!({"usageMetadata":{"promptTokenCount":2048,"cachedContentTokenCount":1536,"candidatesTokenCount":5}}),
            json!({"usageMetadata":{"thoughtsTokenCount":3,"totalTokenCount":2056}}),
        ];
        if reversed {
            events.reverse();
        }
        let mut stats = metrics::Metrics::default();
        for event in &events {
            stats.observe(event, "", 1);
        }
        stats.observe(&events[1], "", 2);
        assert_eq!(
            (stats.input(), stats.output, stats.cache_pct()),
            (Some(2048), Some(8), Some(75.0))
        );
    }
    let mut stats = metrics::Metrics::default();
    stats.observe(&json!({"type":"message_start","message":{"usage":{"input_tokens":256,"cache_read_input_tokens":1536,"cache_creation_input_tokens":256}}}),"",1);
    for n in [1, 3, 8, 8] {
        stats.observe(
            &json!({"type":"message_delta","usage":{"output_tokens":n}}),
            "",
            3,
        );
    }
    assert_eq!(
        (stats.input(), stats.output, stats.cache_pct()),
        (Some(2048), Some(8), Some(75.0))
    );
}
