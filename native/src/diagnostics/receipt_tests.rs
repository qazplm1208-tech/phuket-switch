//! 只使用内存传输，校验实际发起的次数、收据和匿名边界，不运行外部服务。
use super::super::tests::{Memory, body, mock, patch, stream};
use super::tests::{cfg, provider};
use super::*;
use std::sync::atomic::{AtomicUsize, Ordering};

fn fast() -> Value {
    patch(
        cfg(),
        json!({"speedMode":"fast","enabled":true,"respectClientServiceTier":false}),
    )
}

async fn chat(sender: &impl Sender, provider: &Value, timeout: Duration) -> Value {
    let params = json!({"providerId":"p","prompt":"固定内容","maxOutputTokens":30});
    let opts = Options::parse(&params, false).unwrap();
    execute(sender, provider, &opts, &fast(), timeout)
        .await
        .unwrap()
}

#[tokio::test]
async fn compare_counts_every_send_and_preserves_the_fallback_identity() {
    let settings = fast();
    let params = json!({"providerId":"p","prompt":"固定内容","runs":3,"maxOutputTokens":30});
    let opts = Options::parse(&params, true).unwrap();
    let ok = || {
        mock(
            200,
            json!({"status":"completed","model":"gpt-simulated-actual","service_tier":"default",
        "usage":{"input_tokens":2048,"output_tokens":7,"input_tokens_details":{"cached_tokens":1536}},"output_text":"回答"}),
        )
    };
    let transport = Memory::new([
        ok(),
        mock(502, json!({"error":{"code":"bad_gateway"}})),
        ok(),
        ok(),
        mock(503, json!({})),
        mock(429, json!({})),
        ok(),
        mock(503, json!({})),
        ok(),
    ]);
    let result = execute(
        &transport,
        &provider(),
        &opts,
        &settings,
        Duration::from_secs(2),
    )
    .await
    .unwrap();
    let rows = array(&result["samples"]);
    assert_eq!(rows.len(), 6);
    assert_eq!(result["attempts"], 9);
    let calls = transport.calls.lock();
    assert_eq!(calls.len(), 9);
    let mut identities = std::collections::HashSet::new();
    for (i, row) in rows.iter().enumerate() {
        let fast = i % 2 == 1;
        let pos = i / 2 * 3 + usize::from(fast);
        let first = body(&calls[pos]);
        let last = body(&calls[pos + usize::from(fast)]);
        assert_eq!(row["attempts"], if fast { 2 } else { 1 });
        assert_eq!(row["model"], "gpt-6-astra");
        assert_eq!(row["effectiveModel"], last["model"]);
        assert_eq!(first["client_metadata"], last["client_metadata"]);
        let session = first["client_metadata"]["session_id"].as_str().unwrap();
        assert!(identities.insert(uuid::Uuid::parse_str(session).unwrap()));
        assert!(
            first["store"] == false
                && first["stream"] == true
                && first["input"] == "固定内容"
                && first["max_output_tokens"] == 30
        );
        if fast {
            assert_eq!(row["fallbackStatus"], if i == 1 { 502 } else { 503 });
            assert_eq!(first["model"], "gpt-6-astra-fast");
            let mut original = first;
            original["model"] = last["model"].clone();
            assert!(original == last);
        } else {
            assert!(row.get("fallbackStatus").is_none());
        }
        if i == 3 {
            assert_eq!(row["statusCode"], 429);
            assert_eq!(row["ok"], false);
            assert!(
                row["reportedModel"].is_null()
                    && row["inputTokens"].is_null()
                    && row["cacheHitRatePct"].is_null()
            );
        } else {
            assert_eq!(row["reportedModel"], "gpt-simulated-actual");
            assert_eq!(row["inputTokens"], 2048);
            assert_eq!(row["cachedTokens"], 1536);
            assert_eq!(row["outputTokens"], 7);
            assert_eq!(row["cacheHitRatePct"], 75.0);
            assert!(row["firstTokenMs"].is_number() && row["latencyMs"].is_number());
        }
    }
}

#[tokio::test]
async fn timeout_counts_started_calls_not_plans_and_keeps_last_http_evidence() {
    struct Stall(AtomicUsize, Option<u16>);
    impl Sender for Stall {
        async fn send(
            &self,
            _: reqwest::Request,
        ) -> std::result::Result<reqwest::Response, reqwest::Error> {
            if self.0.fetch_add(1, Ordering::Relaxed) == 0
                && let Some(status) = self.1
            {
                if status == 502 {
                    return Ok(mock(status, json!({"error":{"code":"bad_gateway"}})));
                }
                return Ok(mock(status, json!({})));
            }
            std::future::pending().await
        }
    }
    for first in [None, Some(502), Some(503)] {
        let transport = Stall(AtomicUsize::new(0), first);
        let row = chat(&transport, &provider(), Duration::from_millis(15)).await;
        let started = 1 + usize::from(first.is_some());
        assert_eq!(transport.0.load(Ordering::Relaxed), started);
        assert_eq!(row["attempts"], started);
        assert_eq!(row["ok"], false);
        assert_eq!(row["statusCode"], json!(first));
        assert_eq!(row["fallbackStatus"], json!(first));
        assert!(s(&row, "error").contains("超时"));
        assert!(row["cacheHitRatePct"].is_null() && row["reportedModel"].is_null());
    }
}

#[tokio::test]
async fn failed_receipts_keep_counts_without_crediting_successful_cache_or_replaying() {
    for ending in ["response.failed", "response.incomplete", ""] {
        let header = json!({"type":"response.created","response":{"model":"gpt-confirmed-1","status":"in_progress",
             "usage":{"input_tokens":2048,"input_tokens_details":{"cached_tokens":1536},"output_tokens":7}}});
        let mut text = format!(
            "data: {header}\n\ndata: {{\"type\":\"response.output_text.delta\",\"delta\":\"部分\"}}\n\n"
        );
        if !ending.is_empty() {
            let event = json!({"type":ending,"response":{"error":{"code":"rate_limit_exceeded","message":"不返回业务错误正文"}}});
            text += &format!("data: {event}\n\n");
        }
        let transport = Memory::new([stream(&text)]);
        let row = chat(&transport, &provider(), Duration::from_secs(1)).await;
        assert_eq!(transport.calls.lock().len(), 1);
        assert!(row["ok"] == false && row["attempts"] == 1 && row["statusCode"] == 200);
        assert!(row["fallbackStatus"].is_null() && row["cacheHitRatePct"].is_null());
        assert!(
            row["inputTokens"] == 2048 && row["cachedTokens"] == 1536 && row["outputTokens"] == 7
        );
        assert_eq!(row["text"], "部分");
        assert!(!row.to_string().contains("不返回业务错误正文"));
    }
}

#[tokio::test]
async fn paired_counts_preserve_extremes_and_revisions() {
    for (n, read, pct) in [
        (10_000_000, 0, Some(0.0)),
        (10_000_000, 1, Some(0.00001)),
        (10_000_000, 9_999_999, Some(99.99999)),
        (10_000_000, 10_000_000, Some(100.0)),
        (0, 0, None),
        (1, 2, None),
    ] {
        let transport = Memory::new([mock(
            200,
            json!({"status":"completed","output_text":"答",
            "usage":{"input_tokens":n,"input_tokens_details":{"cached_tokens":read}}}),
        )]);
        let row = chat(&transport, &provider(), Duration::from_secs(1)).await;
        assert_eq!(row["inputTokens"], n);
        assert_eq!(row["cachedTokens"], json!(pct.map(|_| read)));
        assert_eq!(row["cacheHitRatePct"].as_f64(), pct);
        assert!(row["outputTokens"].is_null() && row["reportedModel"].is_null());
    }
    let raw = concat!(
        "data: {\"type\":\"response.created\",\"response\":{\"model\":\"gpt-early\",\"usage\":{\"input_tokens\":30,\"input_tokens_details\":{\"cached_tokens\":10}}}}\n\n",
        "data: {\"type\":\"response.completed\",\"response\":{\"model\":\"gpt-final\",\"usage\":{\"input_tokens\":40,\"output_tokens\":2}}}"
    );
    let row = chat(
        &Memory::new([stream(raw)]),
        &provider(),
        Duration::from_secs(1),
    )
    .await;
    assert_eq!(row["reportedModel"], "gpt-final");
    assert!(
        row["inputTokens"] == 40
            && row["outputTokens"] == 2
            && row["cachedTokens"].is_null()
            && row["cacheHitRatePct"].is_null()
    );
}

#[tokio::test]
async fn untrusted_model_fields_are_filtered_without_using_the_request_as_a_default() {
    for value in [
        "https://example.invalid/v1",
        "a@example.invalid",
        "file:///C:/file",
        "../path",
        "home/user",
        "model\nX",
        "gpt-foo?key=value",
        "gpt-token-test",
        "Unknown",
        "default",
        "username-demo",
        "vendor.example",
        "gpt-fixture-provider",
        "fixture-provider",
        "a1b2c3d4-aaaa-bbbb-cccc-001122334455",
        "填写的自由文本",
        "",
    ] {
        let t = Memory::new([mock(
            200,
            json!({"status":"completed","model":value,"output_text":"答"}),
        )]);
        let row = chat(&t, &provider(), Duration::from_secs(1)).await;
        assert!(row.get("reportedModel").is_none());
    }
    assert!(reported_model("gpt-echo", "fixture-provider", "gpt-echo").is_none());
    assert!(reported_model(&"a".repeat(257), "fixture-provider", "固定输入").is_none());
    let data =
        json!({"status":"completed","metadata":{"model":"gpt-untrusted"},"output_text":"答"});
    let row = chat(
        &Memory::new([mock(200, data)]),
        &provider(),
        Duration::from_secs(1),
    )
    .await;
    assert!(row["reportedModel"].is_null() && row["actualServiceTier"].is_null());
}

#[tokio::test]
async fn native_receipts_follow_each_protocol() {
    for (protocol, model, reply) in [
        (
            "anthropic-messages",
            "claude-test-1",
            json!({"type":"message","model":"claude-test-1","content":[{"text":"答"}],
            "usage":{"input_tokens":2,"cache_read_input_tokens":6,"output_tokens":1}}),
        ),
        (
            "gemini-native",
            "gemini-2.5-flash",
            json!({"modelVersion":"gemini-2.5-flash","candidates":[{"content":{"parts":[{"text":"答"}]}}],
            "usageMetadata":{"promptTokenCount":8,"cachedContentTokenCount":6,"candidatesTokenCount":1}}),
        ),
    ] {
        let p = patch(provider(), json!({"model":"test-1","protocol":protocol}));
        let row = chat(&Memory::new([mock(200, reply)]), &p, Duration::from_secs(1)).await;
        assert!(
            row["attempts"] == 1
                && row["ok"] == true
                && row["model"] == "test-1"
                && row["effectiveModel"] == "test-1"
        );
        assert_eq!(row["reportedModel"], model);
        assert!(
            row["inputTokens"] == 8 && row["cachedTokens"] == 6 && row["cacheHitRatePct"] == 75.0
        );
    }
}

#[tokio::test]
async fn large_gemini_model_is_kept_for_diagnostics_only() {
    use crate::proxy::metrics::{Frame, JsonProbe};
    for field in ["modelVersion", "model_version"] {
        let body = json!({"padding":"x".repeat(300_000),
            "candidates":[{"content":{"parts":[{"text":"答复"}]},"finishReason":"STOP"}],
            (field):"gemini-2.5-pro"});
        let mut regular = JsonProbe::new(256 * 1024);
        regular.push(body.to_string().as_bytes());
        let Some(Frame::Large(info)) = regular.finish() else {
            panic!("应使用大帧投影")
        };
        assert!(info.get(field).is_none());
        let p = patch(
            provider(),
            json!({"model":"test-1","protocol":"gemini-native"}),
        );
        let row = chat(&Memory::new([mock(200, body)]), &p, Duration::from_secs(1)).await;
        assert_eq!(row["reportedModel"], "gemini-2.5-pro");
        assert_eq!(row["text"], "答复");
        assert!(
            row["inputTokens"].is_null()
                && row["cachedTokens"].is_null()
                && row["cacheHitRatePct"].is_null()
        );
    }
}

// 真正的空对象没有明确拒单证据：两种入口均保留原始 502 和映射型号。
#[tokio::test]
async fn empty_fast_gateway_is_not_a_rejection_receipt() {
    let sender = Memory::new([mock(502, json!({}))]);
    let row = chat(&sender, &provider(), Duration::from_secs(2)).await;
    assert_eq!(sender.calls.lock().len(), 1);
    let ok = mock(200, json!({"status":"completed","output_text":"合成对照"}));
    let pair = Memory::new([ok, mock(502, json!({}))]);
    let params = json!({"providerId":"p","prompt":"合成请求","runs":1,"maxOutputTokens":30});
    let opts = Options::parse(&params, true).unwrap();
    let result = execute(&pair, &provider(), &opts, &fast(), Duration::from_secs(2))
        .await
        .unwrap();
    assert_eq!(pair.calls.lock().len(), 2);
    assert_eq!(result["attempts"], 2);
    assert_eq!(result["samples"][0]["ok"], true);
    for sample in [&row, &result["samples"][1]] {
        assert_eq!(sample["statusCode"], 502);
        assert_eq!(sample["attempts"], 1);
        assert_eq!(sample["effectiveModel"], "gpt-6-astra-fast");
        assert_eq!(sample["ok"], false);
        assert!(sample.get("fallbackStatus").is_none());
        assert!(sample["cacheHitRatePct"].is_null());
    }
}

#[tokio::test]
async fn fast_gateway_uses_responses_evidence_without_returning_private_details() {
    let rejection = json!({"error":{"code":"bad_gateway","message":"仅合成错误上下文"}});
    let denial =
        json!({"type":"response.failed","response":{"status":"failed","error":rejection["error"]}});
    let raw = |s: String| {
        http::Response::builder()
            .status(502)
            .header("content-type", "text/event-stream")
            .body(s)
            .unwrap()
            .into()
    };
    let event = |v: Value| format!("data: {v}\n\n");
    for response in [
        mock(
            502,
            json!({"error":rejection["error"],"usage":{"output_tokens":1}}),
        ),
        mock(
            502,
            json!({"error":rejection["error"],"output":[{"type":"function_call","name":"only_local"}]}),
        ),
        mock(
            502,
            json!({"error":{"code":"bad_gateway","response_id":"resp_assigned"}}),
        ),
        mock(
            502,
            json!({"error":{"status":502,"code":"rate_limit_error"}}),
        ),
        raw(event(json!({"type":"response.in_progress"})) + &event(denial.clone())),
        raw(event(denial.clone())
            + &event(json!({"type":"response.completed","response":{"usage":{"input_tokens":1}}}))),
        raw(
            event(json!({"type":"response.output_text.delta","delta":"仅合成错误上下文"}))
                + &event(denial.clone()),
        ),
    ] {
        let sender = Memory::new([response]);
        let receipt = chat(&sender, &provider(), Duration::from_secs(2)).await;
        assert_eq!(sender.calls.lock().len(), 1);
        assert_eq!(receipt["attempts"], 1);
        assert_eq!(receipt["statusCode"], 502);
        assert_eq!(receipt["ok"], false);
        assert!(!receipt.to_string().contains("仅合成错误上下文"));
        assert!(receipt.get("fallbackStatus").is_none());
    }
    // 不把前轮引用或追踪号当作已分配的本轮响应编号；第二次也失败时不再降级。
    let sender = Memory::new([
        mock(
            502,
            json!({"previous_response_id":"resp_prior","request_id":"req_prior","error":rejection["error"]}),
        ),
        mock(502, rejection),
    ]);
    let receipt = chat(&sender, &provider(), Duration::from_secs(2)).await;
    assert_eq!(sender.calls.lock().len(), 2);
    assert_eq!(receipt["attempts"], 2);
    assert_eq!(receipt["fallbackStatus"], 502);
    assert_eq!(receipt["statusCode"], 502);
    assert_eq!(receipt["ok"], false);
    assert!(!receipt.to_string().contains("仅合成错误上下文"));
}

#[tokio::test]
async fn fast_requires_eof_within_the_read_and_attempt_budget() {
    use futures_util::{StreamExt, stream};
    let start = || Ok::<_, std::io::Error>(br#"{"error":{"code":"bad_gateway"}}"#.to_vec());
    let raw = |b: reqwest::Body| {
        http::Response::builder()
            .status(502)
            .header("content-type", "Application/JSON; charset=utf-8")
            .body(b)
            .unwrap()
            .into()
    };
    let failure = std::io::Error::from(std::io::ErrorKind::UnexpectedEof);
    let broken = stream::iter([start(), Err(failure)]);
    let oversized = stream::iter([start(), Ok(vec![b' '; 256 * 1024])]);
    let stalled = stream::iter([start()]).chain(stream::pending());
    for (body, budget) in [
        (reqwest::Body::wrap_stream(broken), Duration::from_secs(2)),
        (
            reqwest::Body::wrap_stream(oversized),
            Duration::from_secs(2),
        ),
        (
            reqwest::Body::wrap_stream(stalled),
            Duration::from_millis(30),
        ),
    ] {
        let sender = Memory::new([raw(body)]);
        let row = chat(&sender, &provider(), budget).await;
        assert_eq!(sender.calls.lock().len(), 1);
        assert_eq!(row["attempts"], 1);
        assert_eq!(row["statusCode"], 502);
        assert_eq!(row["ok"], false);
        assert!(row.get("fallbackStatus").is_none());
    }
}
