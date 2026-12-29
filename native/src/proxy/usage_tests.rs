//! 只用合成数据与回环上游；统计不得改变客户端收到的字节或触发新的提交。
use super::*;
use axum::body::Body;
use std::net::Ipv4Addr;

fn stream(wire: &str, size: usize) -> Metrics {
    let mut decoder = Sse::new(transport::MAX_DIAGNOSTIC);
    let mut m = Metrics::default();
    for chunk in wire.as_bytes().chunks(size) {
        m.frames(decoder.push(chunk), 5);
    }
    m.frames(decoder.finish(), 6);
    m
}

fn sample() -> Value {
    json!({"input_tokens":2048,"output_tokens":8,
        "input_tokens_details":{"cached_tokens":1536,"cache_write_tokens":256}})
}

#[test]
fn split_counts_need_reported_totals_not_inferred_sums() {
    let parts = [
        json!({"input_tokens":2048}),
        json!({"output_tokens":8}),
        json!({"total_tokens":2056}),
        json!({"cache_creation_input_tokens":256}),
        json!({"cache_read_input_tokens":1536}),
        json!({"cache_read_input_tokens":0}),
        json!({"input_tokens":256,"output_tokens":8}),
        json!({"output_tokens":0}),
    ];
    for (order, cached) in [
        (vec![0, 3, 1, 2], None),
        (vec![2, 1, 0, 3, 5], Some(0)),
        (vec![0, 4, 3, 1, 2], Some(1536)),
        (vec![2, 4, 1, 3, 0], Some(1536)),
        (vec![6, 3, 4], Some(1536)),
        (vec![0, 4, 3, 7, 2, 1], Some(1536)),
    ] {
        for large in [false, true] {
            let mut wire = String::new();
            for (position, &index) in order.iter().enumerate() {
                let last = position + 1 == order.len();
                let mut event = json!({"type":if last{"response.completed"}else{"response.in_progress"},"response":{"usage":parts[index]}});
                if last && large {
                    event["padding"] = json!("填".repeat(90000));
                }
                wire += &format!("data: {event}\n\n");
            }
            let m = stream(&wire, 4093);
            assert_eq!(
                (m.input, m.cached, m.written, m.tokens, m.total),
                (Some(2048), cached, Some(256), Some(8), Some(2056)),
                "{order:?}"
            );
        }
    }
}

#[test]
fn pending_totals_can_match_later_but_stale_totals_must_expire() {
    let zero = json!({"input_tokens":0,"output_tokens":0});
    let input = json!({"input_tokens":2048});
    let output = json!({"output_tokens":8});
    let total = json!({"total_tokens":2056});
    let read = json!({"cache_read_input_tokens":1536});
    let write = json!({"cache_creation_input_tokens":256});
    let full = json!({"input_tokens":2048,"output_tokens":8,"total_tokens":2056});
    for (frames, want) in [
        (
            json!([zero, total, input, output, write, read]),
            json!([2048, 1536, 8, 2056]),
        ),
        (
            json!([{"input_tokens":0,"output_tokens":0,"total_tokens":0},total,input,
            {"output_tokens":4},output,read,write]),
            json!([2048, 1536, 8, 2056]),
        ),
        (
            json!([full,read,write,{"output_tokens":10}]),
            json!([2048, 1536, 10, 2058]),
        ),
        (
            json!([full,{"output_tokens":4}]),
            json!([2048, null, 4, 2052]),
        ),
        (
            json!([{"total_tokens":100},input,output]),
            json!([2048, null, 8, 2056]),
        ),
        (
            json!([zero,total,{"total_tokens":3848},input,output,write,read]),
            json!([3840, 1536, 8, 3848]),
        ),
        (
            json!([full,{"input_tokens":2100},input,read,write]),
            json!([3840, 1536, 8, 3848]),
        ),
    ] {
        let mut m = Metrics::default();
        for usage in frames.as_array().unwrap() {
            m.observe(&json!({"usage":usage}), 1);
        }
        assert_eq!(json!([m.input, m.cached, m.tokens, m.total]), want);
    }
}

#[test]
fn gemini_components_merge_without_guessing_missing_counts() {
    let fields = [
        json!({"promptTokenCount":2048,"cachedContentTokenCount":1536}),
        json!({"candidatesTokenCount":5}),
        json!({"thoughtsTokenCount":3}),
        json!({"totalTokenCount":2056}),
        json!({"thoughtsTokenCount":8}),
    ];
    for (order, output) in [
        (vec![0, 1, 2, 3], Some(8)),
        (vec![0, 2, 1, 2, 3], Some(8)),
        (vec![0, 1, 3], Some(5)),
        (vec![0, 2, 3], None),
        (vec![0, 4, 3], Some(8)),
    ] {
        let mut m = Metrics::default();
        for index in order {
            m.observe(&json!({"usageMetadata":fields[index]}), 1);
        }
        assert_eq!(
            (m.input, m.cached, m.tokens, m.total),
            (Some(2048), Some(1536), output, Some(2056))
        );
    }
}

#[test]
fn counts_independent_cache_formats_and_partial_updates() {
    for (usage, cached) in [
        (sample(), Some(1536)),
        (
            json!({"input_tokens":2048,"cache_read_input_tokens":1536,"total_tokens":2056,"output_tokens":8}),
            Some(1536),
        ),
        (
            json!({"prompt_tokens":2048,"prompt_tokens_details":{"cached_tokens":1536}}),
            Some(1536),
        ),
        (
            json!({"input_tokens":256,"cache_read_input_tokens":1536,"cache_creation_input_tokens":256}),
            Some(1536),
        ),
        (
            json!({"prompt_tokens":2048,"prompt_cache_hit_tokens":1536}),
            Some(1536),
        ),
        (
            json!({"input_tokens":2048,"input_tokens_details":{"cached_tokens":1536},"cache_read_input_tokens":1536,"cache_creation_input_tokens":256}),
            Some(1536),
        ),
        (
            json!({"input_tokens":2048,"input_tokens_details":{"cached_tokens":4096}}),
            None,
        ),
        (json!({"input_tokens":2048}), None),
        (
            json!({"input_tokens":2048,"input_tokens_details":{"cached_tokens":0}}),
            Some(0),
        ),
    ] {
        let mut m = Metrics::default();
        m.observe(&json!({"usage":usage}), 1);
        m.observe(&json!({"usage":{"output_tokens":8}}), 2);
        assert_eq!(
            (m.input, m.cached, m.total),
            (Some(2048), cached, Some(2056)),
            "{usage}"
        );
    }
    let mut m = Metrics::default();
    m.observe(&json!({"usage":{"prompt_cache_hit_tokens":1024}}), 1);
    assert_eq!((m.input, m.cached), (None, Some(1024)));
    let mut m = Metrics::default();
    m.observe(&json!({"usage":{"cache_read_input_tokens":1536}}), 1);
    m.observe(&json!({"usage":sample()}), 2);
    m.observe(&json!({"type":"response.failed","response":{"usage":{"input_tokens":0,"output_tokens":0}}}),3);
    assert_eq!(
        (m.input, m.cached, m.written, m.total),
        (Some(2048), Some(1536), Some(256), Some(2056))
    );
}

#[test]
fn big_events_survive_chunk_boundaries_without_trusting_embedded_fields() {
    let text = "🙂\\\"{用量}\n".repeat(26000);
    let value = json!({"metadata":{"usage":{"input_tokens":7},"type":"response.failed"},
        "response":{"id":"resp_large","output":[{"content":[{"text":text}]}],"usage":sample(),"service_tier":"priority"},
        "type":"response.completed"});
    let wire = format!(
        ": 心跳\r\ndata: {}\r\n\r\n",
        value.to_string().replace(
            "\"type\":\"response.completed\"",
            "\r\ndata: \"ty\\u0070e\":\"response.completed\""
        )
    );
    for size in [1, 7, 4093, 65536, wire.len()] {
        let m = stream(&wire, size);
        assert_eq!((m.terminal, m.failed), (Some("completed"), None));
        assert_eq!(
            (m.input, m.cached, m.written, m.total),
            (Some(2048), Some(1536), Some(256), Some(2056))
        );
        assert!(m.output && m.generation && m.first_token.is_some());
        assert_eq!(m.tier.as_deref(), Some("priority"));
        assert_eq!(m.response_id.as_deref(), Some("resp_large"));
    }
}

#[test]
fn media_fragments_and_many_items_leave_a_bounded_projection() {
    let mut parser = JsonProbe::new(transport::MAX_DIAGNOSTIC);
    parser.push(br#"{"output":[{"type":"audio","data":""#);
    let media = vec![b'A'; 65_536];
    for _ in 0..256 {
        parser.push(&media);
    }
    parser.push(br#""}"#);
    let entries = r#",{"type":"message","content":[{"text":"字"}]}"#.repeat(256);
    for _ in 0..64 {
        parser.push(entries.as_bytes());
    }
    parser.push(format!("],\"usage\":{},\"status\":\"completed\"}}", sample()).as_bytes());
    let Some(Frame::Large(v)) = parser.finish() else {
        panic!("应当取得有效的用量投影");
    };
    assert_eq!(v["usage"], sample());
    assert!(v.to_string().len() < 1024);
    let mut m = Metrics::default();
    m.observe(&v, 2);
    assert!(m.output && m.first_token.is_some());
}

#[test]
fn fields_in_the_middle_and_consecutive_events_are_independent() {
    let media = "A".repeat(310_000);
    let first = json!({"delta":media,"type":"response.output_text.delta"});
    let last = json!({"before":media,"usage":{"prompt_tokens":2048,"prompt_cache_hit_tokens":1536},
        "type":"response.incomplete","after":media});
    let wire = format!("\u{feff}data: {first}\r\rdata: {last}\n\ndata: [DONE]\n\n");
    let m = stream(&wire, 1);
    assert_eq!(
        (m.terminal, m.input, m.cached),
        (Some("incomplete"), Some(2048), Some(1536))
    );
    assert!(m.generation && m.output && m.done && !m.unknown);

    let mut parser = JsonProbe::new(1024);
    parser.push(br#"{"type":"response.completed","output_text":""#);
    parser.push(media.as_bytes());
    parser.push(&[0xff, b'"', b'}']);
    assert!(matches!(parser.finish(), Some(Frame::Invalid)));
}

#[test]
fn big_event_requires_complete_json_and_preserves_failure() {
    let data = "z".repeat(360_000);
    let first = "data: {\"type\":\"response.output_text.delta\",\"delta\":\"答\"}\n\n";
    let cut = format!(
        "{first}event: response.completed\ndata: {{\"type\":\"response.completed\",\"response\":{{\"usage\":{},\"audio\":\"{data}",
        sample()
    );
    for suffix in ["", "\"}\n\ndata: [DONE]\n\n", "\"}}}\n\n", "\\q\"}}\n\n"] {
        let m = stream(&format!("{cut}{suffix}"), 1021);
        assert_eq!((m.terminal, m.input), (None, None));
        assert!(m.unknown && m.generation);
    }
    let error = json!({"response":{"error":{"message":data,"status_code":429},"usage":sample()},"type":"response.failed"});
    let m = stream(&format!("{first}data: {error}\n\ndata: [DONE]\n\n"), 257);
    assert_eq!(
        (m.terminal, m.failed, m.cached),
        (Some("failed"), Some(429), Some(1536))
    );
}

#[tokio::test]
async fn large_json_and_sse_are_delivered_once_and_logged() {
    let dir = tempfile::tempdir().unwrap();
    let mut core = Core::isolated(dir.path()).unwrap();
    core.client = reqwest::Client::builder().no_proxy().build().unwrap();
    let service = Service {
        stop: core.shutdown.child_token(),
        core: core.clone(),
    };
    let tcp = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    let url = format!("http://{}", tcp.local_addr().unwrap());
    let count = Arc::new(AtomicU64::new(0));
    let seen = count.clone();
    let next = Arc::new(Mutex::new(None::<(StatusCode, &'static str, String)>));
    let replies = next.clone();
    let app = Router::new().fallback(move || {
        seen.fetch_add(1, Ordering::Relaxed);
        let reply = replies.lock().take();
        async move {
            match reply {
                Some((status, kind, body)) => {
                    (status, [(header::CONTENT_TYPE, kind)], body).into_response()
                }
                None => StatusCode::IM_A_TEAPOT.into_response(),
            }
        }
    });
    let server = tokio::spawn(async move {
        axum::serve(tcp, app).await.unwrap();
    });
    let p = core
        .db
        .create_provider(&json!({"appType":"codex","protocol":OPENAI,
        "baseUrl":url,"apiKey":"fixture","name":"合成上游","model":"gpt-6.3-astra"}))
        .unwrap();
    core.db.set_current("codex", s(&p, "id")).unwrap();
    let data = "合成媒体".repeat(54_000);
    let value = json!({"id":"resp_big","output":[{"content":[{"text":data}]}],"status":"completed","usage":sample()});
    let error = json!({"response":{"error":{"message":data,"status":429},"usage":sample()},"type":"response.failed"});
    let mut last = String::new();
    // 超过真实投影阈值的坏代理项不能让后面的收据生效，交付给客户端的字节保持原样。
    let bad = format!(
        r#"{{"status":"completed","output_text":"{data}\uD800\u00A9","usage":{}}}"#,
        sample()
    );
    let mut cut = value.to_string();
    cut.pop();
    let cases = [
        (false, value.to_string(), 200, 200, "completed"),
        (
            true,
            format!("data: {{\"response\":{value},\"type\":\"response.completed\"}}\n\n"),
            200,
            200,
            "completed",
        ),
        (
            true,
            format!("event: response.completed\r\ndata: {{\"response\":{value}}}\r\n\r\n"),
            200,
            200,
            "completed",
        ),
        (
            true,
            format!(
                "data: {{\"sequence_number\":55,\"type\":\"response.completed\",\"response\":{value}}}"
            ),
            200,
            200,
            "completed",
        ),
        (true, format!("data: {error}\n\n"), 200, 429, "failed"),
        (
            false,
            json!({"error":{"status":502,"message":data},"usage":sample()}).to_string(),
            502,
            502,
            "failed",
        ),
        (
            true,
            format!("event: response.completed\ndata: {{\"response\":{value}"),
            200,
            502,
            "truncated",
        ),
        (false, cut, 200, 502, "truncated"),
        (
            true,
            format!(
                "data: {{\"type\":\"response.completed\",\"response\":{bad}}}\n\ndata: [DONE]\n\n"
            ),
            200,
            502,
            "truncated",
        ),
        (false, bad, 200, 502, "truncated"),
    ];
    for (index, (sse, body, wire_code, code, outcome)) in cases.into_iter().enumerate() {
        *next.lock() = Some((
            StatusCode::from_u16(wire_code).unwrap(),
            if sse {
                "text/event-stream"
            } else {
                "application/json"
            },
            body.clone(),
        ));
        let request = Request::post("/v1/responses")
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(
                json!({"model":"gpt-6.3-astra","input":"合成请求","stream":sse}).to_string(),
            ))
            .unwrap();
        let response = forward::http(&service, request).await.unwrap();
        assert_eq!(response.status(), wire_code);
        let bytes = axum::body::to_bytes(response.into_body(), MAX_BODY)
            .await
            .unwrap();
        if wire_code >= 400 {
            // 超限拒绝只交付安全错误，原有的末尾用量、状态及禁止重放断言仍需通过。
            assert!(bytes.len() < 1024);
            let safe: Value = serde_json::from_slice(&bytes).unwrap();
            assert!(s(&safe["error"], "message").contains("502"));
            assert!(!safe.to_string().contains("合成媒体"));
        } else {
            assert!(
                bytes.as_ref() == body.as_bytes(),
                "第 {index} 条响应字节不一致"
            );
        }
        core.db.flush_logs().await;
        let rows = core.db.logs(None, 100).unwrap();
        let row = &rows["items"][0];
        assert_ne!(s(row, "id"), last);
        last = s(row, "id").to_owned();
        assert_eq!(row["statusCode"], code);
        assert_eq!(row["outcome"], outcome);
        assert_eq!(row["attempts"], 1);
        assert_eq!(count.load(Ordering::Relaxed), index as u64 + 1);
        if outcome == "failed" {
            assert_eq!(row["retryBlocked"], "result");
        }
        if outcome != "truncated" {
            assert_eq!(row["inputTokens"], 2048);
            assert_eq!(row["cachedTokens"], 1536);
            assert_eq!(row["cacheHitRatePct"], 75.0);
        } else {
            assert!(row["inputTokens"].is_null() && row["cacheHitRatePct"].is_null());
            assert_eq!(row["retryBlocked"], "uncertain");
        }
        assert!(!row.to_string().contains("合成媒体"));
    }
    core.shutdown.cancel();
    server.abort();
}

#[test]
fn cache_observation_does_not_pair_prior_placeholders_with_new_input() {
    let waiting =
        json!({"input_tokens":0,"output_tokens":0,"input_tokens_details":{"cached_tokens":0}});
    let final_input = json!({"input_tokens":80000,"output_tokens":8});
    for (frames, expected) in [
        (vec![waiting.clone(), final_input.clone()], None),
        (
            vec![
                json!({"input_tokens":0,"cache_read_input_tokens":0}),
                final_input.clone(),
            ],
            None,
        ),
        (vec![sample(), final_input.clone()], None),
        (
            vec![
                waiting.clone(),
                json!({"input_tokens":80000,"prompt_cache_hit_tokens":0}),
            ],
            Some(0),
        ),
        (
            vec![
                json!({"input_tokens_details":{"cached_tokens":64000}}),
                final_input.clone(),
            ],
            Some(64000),
        ),
        (
            vec![
                waiting,
                json!({"input_tokens_details":{"cached_tokens":64000}}),
                final_input,
            ],
            Some(64000),
        ),
        (vec![sample(), json!({"output_tokens":13})], Some(1536)),
        (
            vec![sample(), json!({"cache_read_input_tokens":0})],
            Some(0),
        ),
        (
            vec![
                sample(),
                json!({"input_tokens_details":{"cached_tokens":-1}}),
            ],
            None,
        ),
    ] {
        let mut m = Metrics::default();
        for usage in frames {
            m.observe(&json!({"usage":usage}), 1);
        }
        assert_eq!(m.cached, expected);
        assert_eq!(m.counts.cache_pct().is_some(), expected.is_some());
    }
}

#[test]
fn revised_denominator_keeps_only_independent_or_pending_components() {
    let fold = |events: Vec<Value>| {
        let mut m = Metrics::default();
        for usage in events {
            m.observe(&json!({"usage":usage}), 1);
        }
        (m.input, m.cached, m.written)
    };
    let revision = json!({"input_tokens":4096});
    for first in [
        json!({"input_tokens":2048,"output_tokens":8,"total_tokens":2056,"cache_read_input_tokens":1536,"cache_creation_input_tokens":256}),
        json!({"input_tokens":2048,"output_tokens":8,"total_tokens":2056,"cache_creation_input_tokens":256}),
    ] {
        assert_eq!(
            fold(vec![first, revision.clone()]),
            (Some(4096), None, None)
        );
    }
    let independent = json!({"input_tokens":256,"cache_read_input_tokens":1536,"cache_creation_input_tokens":256});
    assert_eq!(
        fold(vec![independent.clone(), revision]),
        (Some(5888), Some(1536), Some(256))
    );
    assert_eq!(
        fold(vec![
            json!({"input_tokens":0,"input_tokens_details":{"cached_tokens":0}}),
            independent,
        ]),
        (Some(2048), Some(1536), Some(256))
    );
}

#[test]
fn projected_strings_validate_surrogate_pairs_on_both_paths() {
    for prefix in [0, 15, 16, 17, 1017, 1018, 1022, 1023, 1024, 1025, 4093] {
        for (part, valid) in [
            (r"\uD7FF\uD83e\uDd86\uE000", true),
            (r#"\\uD800\n\"\\\/\t"#, true),
            (r"\uD800\uDC00\uDBFF\uDFFF", true),
            (r"\uD800", false),
            (r"\uDF31", false),
            (r"\uD800|\uDC00", false),
            (r"\uD800\u00A9", false),
            (r"\uD800\uD800\uDC00", false),
            (r"\uD800\\uDC00", false),
            (r"\uDBFF\uDFFZ", false),
            (r"\uD80x\uDC00", false),
        ] {
            let raw = format!(
                r#"{{"output_text":"{}{part}乙🙂","usage":{}}}"#,
                "x".repeat(prefix),
                sample()
            );
            let reference = serde_json::from_str::<Value>(&raw).ok();
            assert_eq!(reference.is_some(), valid);
            for width in [1, 7, 16, 37, 1024, raw.len()] {
                for preview in [false, true] {
                    let mut parser = JsonProbe::new(32);
                    if preview {
                        parser.preview(8192);
                    }
                    for chunk in raw.as_bytes().chunks(width) {
                        parser.push(chunk);
                    }
                    match (parser.finish(), reference.as_ref()) {
                        (Some(Frame::Large(v)), Some(exact)) => {
                            assert_eq!(v["usage"], exact["usage"]);
                            if preview {
                                assert!(v == *exact);
                            }
                        }
                        (Some(Frame::Invalid), None) => {}
                        _ => panic!("代理项校验偏差：前缀 {prefix}，分块 {width}，预览 {preview}"),
                    }
                }
            }
        }
    }
}

#[test]
fn bulk_string_scan_cannot_hide_invalid_bytes_after_preview_fills() {
    for pos in 0..32 {
        // 用不同对齐覆盖每个控制字符，也覆盖引号、反斜线和无效 UTF-8。
        for bad in [pos as u8, b'"', b'\\', 0xff] {
            let mut raw = br#"{"output_text":""#.to_vec();
            raw.extend(std::iter::repeat_n(b'x', 2048 + pos));
            raw.push(bad);
            raw.extend_from_slice(br#"qqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqq","status":"completed","usage":{"input_tokens":4096}}"#);
            for width in [37, 4093] {
                for preview in [false, true] {
                    let mut parser = JsonProbe::new(16);
                    if preview {
                        parser.preview(2);
                    }
                    for chunk in raw.chunks(width) {
                        parser.push(chunk);
                    }
                    assert!(matches!(parser.finish(), Some(Frame::Invalid)));
                }
            }
        }
    }
}

#[test]
fn plain_segments_preserve_short_frames_and_bounded_utf16_prefixes() {
    let small = json!({"output_text":"短帧","usage":sample()});
    let mut q = JsonProbe::new(transport::MAX_DIAGNOSTIC);
    q.push(small.to_string().as_bytes());
    assert!(matches!(q.finish(),Some(Frame::Data(v)) if v==small));
    let text = "甲🙂".repeat(60000);
    let raw = json!({"output_text":text,"usage":sample(),"status":"completed"}).to_string();
    for size in [15, 16, 17, 37, 1023, 1024, 1025, 4093, raw.len()] {
        let mut q = JsonProbe::new(transport::MAX_DIAGNOSTIC);
        q.preview(1025);
        for part in raw.as_bytes().chunks(size) {
            q.push(part);
        }
        let Some(Frame::Large(v)) = q.finish() else {
            panic!("未得到长帧投影")
        };
        assert_eq!(v["output_text"], "甲🙂".repeat(341) + "甲");
        assert_eq!(v["usage"], sample());
    }
}
