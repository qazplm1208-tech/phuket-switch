//! 用本机实收的 POST 和创建帧核对提交边界。握手、首选业务码和实际 HTTP 码分别断言。
use super::*;

fn rejection() -> Value {
    json!({"type":"response.failed","response":{"status":"failed","error":{
        "status":502,"code":"bad_gateway","message":"合成拒绝","retry_after_ms":0}}})
}

fn inspect(v: &Value) -> Option<&'static str> {
    retry::Evidence::responses_gateway("application/json", v.to_string().as_bytes()).block
}

#[test]
fn independent_numeric_and_symbolic_evidence_preserves_display_priority() {
    for code in [
        "rate_limit_error",
        "rate_limit_exceeded",
        "too_many_requests",
        "overloaded_error",
        "service_unavailable",
        "timeout",
        "gateway_timeout",
        "previous_response_not_found",
        "previous_response_id_not_found",
        "invalid_parameter",
        "invalid_request_error",
        "unsupported_parameter",
        "unknown_parameter",
        "unrecognized_parameter",
        "invalid_argument",
        "invalid_value",
        "INVALID_ARGUMENT",
    ] {
        for path in [
            "/response/error/code",
            "/response/error/type",
            "/response/code",
            "/code",
        ] {
            let mut v = rejection();
            match path {
                "/response/error/code" => v["response"]["error"]["code"] = json!(code),
                "/response/error/type" => v["response"]["error"]["type"] = json!(code),
                "/response/code" => v["response"]["code"] = json!(code),
                _ => v["code"] = json!(code),
            }
            assert_eq!(retry::status(&v), 502);
            assert_eq!(inspect(&v), Some("uncertain"), "{code} {path}");
            v["response"]["usage"] = json!({"output_tokens":1});
            assert_eq!(inspect(&v), Some("result"));
        }
    }
    for code in ["bad_gateway", "server_error", "custom_status_429"] {
        let mut v = rejection();
        v["response"]["error"]["code"] = json!(code);
        v["response"]["error"]["message"] = json!("429 rate_limit_error 仅为文字");
        assert_eq!(inspect(&v), None);
    }
}

#[test]
fn wrapped_response_identity_is_not_an_error_or_tracking_id() {
    for detail in [
        json!({"response_id":"resp_current"}),
        json!({"response":{"id":"resp_current"}}),
        json!({"response":{"status":"in_progress"}}),
        json!({"response":{"status":"completed"}}),
        json!({"response":{"status":"queued"}}),
        json!({"response":{"error":{"code":"rate_limit_error"}}}),
        json!({"error":{"status":"429"}}),
        json!({"error":{"type":"invalid_request_error"}}),
        json!({"error":{"response_id":"resp_current"}}),
        json!({"error":{"response":{"id":"resp_current"}}}),
    ] {
        for mut v in [
            rejection(),
            json!({"type":"error","error":{"status":502,"code":"bad_gateway"}}),
        ] {
            let error = if v["type"] == "error" {
                &mut v["error"]
            } else {
                &mut v["response"]["error"]
            };
            error
                .as_object_mut()
                .unwrap()
                .extend(detail.as_object().unwrap().clone());
            assert_eq!(inspect(&v), Some("uncertain"), "{detail}");
            v["usage"] = json!({"input_tokens":2});
            assert_eq!(inspect(&v), Some("result"));
        }
    }
    for detail in [
        json!({"id":"e","event_id":"e","request_id":"r","previous_response_id":"p"}),
        json!({"response":{"previous_response_id":"p","status":"failed"}}),
        json!({"response_id":"  ","response":{"id":"","status":"custom_state"}}),
        json!({"error":{"id":"e","event_id":"e","request_id":"r","previous_response_id":"p","code":"bad_gateway"}}),
        json!({"metadata":{"response_id":"resp_current","status":"completed"}}),
        json!({"response":{"response":{"id":"非标准字段"}}}),
    ] {
        let mut v = rejection();
        v["response"]["error"]
            .as_object_mut()
            .unwrap()
            .extend(detail.as_object().unwrap().clone());
        assert_eq!(inspect(&v), None, "{detail}");
    }
}

#[test]
fn only_an_object_at_the_existing_message_error_path_is_evidence() {
    for inner in [
        json!({"status_code":"429"}),
        json!({"code":"service_unavailable"}),
        json!({"response_id":"resp_current"}),
        json!({"response":{"id":"resp_current"}}),
        json!({"response":{"status":"in_progress"}}),
    ] {
        let mut v = rejection();
        v["response"]["error"]["message"] = json!({"error":inner});
        assert_eq!(inspect(&v), Some("uncertain"));
        v["response"]["error"]["message"]["error"]["usage"] = json!({"input_tokens":1});
        assert_eq!(inspect(&v), Some("result"));
    }
    for message in [
        json!(r#"{"error":{"status":429}}"#),
        json!({"code":"rate_limit_error"}),
        json!({"error":{"status":502,"id":"trace","previous_response_id":"prev"}}),
    ] {
        let mut v = rejection();
        v["response"]["error"]["message"] = message;
        assert_eq!(inspect(&v), None);
    }
}

#[tokio::test]
async fn deep_gateway_signal_and_wrapped_receipt_both_block_replay() {
    for native in [true, false] {
        let t = Sandbox::new();
        let mock = Mock::default();
        t.main(&mock.start().await);
        let root = t.start(true).await;
        let mut client = ws_client(&root, ROUTE).await;
        for (i,v) in [
            json!({"type":"error","status":429,"error":{"status":429,"message":{"error":{"code":"bad_gateway"}},"retry_after_ms":0}}),
            json!({"type":"error","status":429,"error":{"status":429,"error":{"status_code":502},"retry_after_ms":0}}),
            json!({"type":"error","status":502,"error":{"status":502,"code":"bad_gateway","response":{"status":"in_progress"},"retry_after_ms":0}}),
        ].into_iter().enumerate() {
            if native{mock.ws(WsReply::Events(vec![v.clone()]))}else{mock.push(Reply::sse(event(v.clone())))}
            assert_eq!(ws_turn(&mut client,json!({"model":MODEL,"input":"合成"})).await,[v]);
            let log=&t.wait_logs(i+1).await[0];
            assert_eq!(log["retryBlocked"],"uncertain");
            assert_eq!(mock.frames.lock().len()+mock.seen.lock().len(),i+1);
        }
        drop(client);
        t.core.close().await;
    }
}

#[tokio::test]
async fn conflicting_http_codes_do_not_switch_even_with_zero_retry_budget() {
    let t = Sandbox::new();
    let mock = Mock::default();
    let url = mock.start().await;
    t.main(&url);
    t.provider(
        "codex",
        OPENAI,
        &url,
        "mock-backup",
        json!({"inFailoverQueue":true}),
        false,
    );
    t.cfg(json!({"autoRetryCount":0}));
    let root = t.start(false).await;
    let input = json!({"model":MODEL,"input":"相同合成问题"});
    for (i, (http, value)) in [
        (
            502,
            json!({"error":{"status":502,"code":"too_many_requests"}}),
        ),
        (429, json!({"status":429,"error":{"status_code":"502"}})),
        (503, json!({"type":"error","error":{"code":"bad_gateway"}})),
    ]
    .into_iter()
    .enumerate()
    {
        for stream in [false, true] {
            let body = if stream {
                event(value.clone())
            } else {
                value.to_string()
            };
            let mime = if stream {
                "text/event-stream"
            } else {
                "application/json"
            };
            mock.push(Reply::raw(http, mime, body.clone()).header("retry-after", "0"));
            let res = t.post(&root, input.clone()).send().await.unwrap();
            assert_eq!(res.status().as_u16(), http);
            assert_eq!(res.text().await.unwrap(), body);
            let n = i * 2 + 1 + usize::from(stream);
            let log = &t.wait_logs(n).await[0];
            assert_eq!(mock.seen.lock().len(), n);
            assert_eq!(log["upstreamStatus"], http);
            assert_eq!(log["statusCode"], http);
            assert_eq!(log["attempts"], 1);
            assert_eq!(log["retryBlocked"], "uncertain");
        }
    }
    // 非网关的异码只沿用既有规则，不能按正文或扩展属性扩大拦截。
    mock.push(
        Reply::json(
            429,
            json!({"error":{"status":429,"message":"502 仅是描述"},"metadata":{"status":502}}),
        )
        .header("retry-after", "0"),
    );
    mock.push(Reply::success("recovered"));
    assert_eq!(t.post(&root, input).send().await.unwrap().status(), 200);
    assert_eq!(mock.seen.lock().len(), 8);
    t.core.close().await;
}

#[tokio::test]
async fn first_non_gateway_code_cannot_hide_a_business_gateway() {
    for route in ["原生", "回退事件", "回退快照"] {
        let t = Sandbox::new();
        let mock = Mock::default();
        t.main(&mock.start().await);
        let root = t.start(true).await;
        let mut client = ws_client(&root, ROUTE).await;
        let mut cases = vec![
            json!({"type":"response.failed","status_code":429,"response":{"status":"failed","id":"resp_current","error":{"status":"502","retry_after_ms":0}}}),
            json!({"type":"error","status":429,"error":{"code":"server_error","retry_after_ms":0}}),
            json!({"type":"error","status":429,"error":{"status":429,"retry_after_ms":0},"response":{"error":{"code":"bad_gateway"}}}),
        ];
        if route == "回退快照" {
            cases.push(
                json!({"status_code":429,"response":{"status":"failed","error":{"status":502}}}),
            );
        }
        for (i, v) in cases.into_iter().enumerate() {
            match route {
                "原生" => mock.ws(WsReply::Events(vec![v.clone()])),
                "回退事件" => mock.push(Reply::sse(event(v.clone()))),
                _ => mock.push(Reply::json(200, v.clone())),
            }
            let got = ws_turn(&mut client, json!({"model":MODEL,"input":"合成"})).await;
            let expected = if v["type"].is_null() {
                json!({"type":"response.failed","response":v})
            } else {
                v
            };
            assert_eq!(got, [expected]);
            let log = &t.wait_logs(i + 1).await[0];
            assert_eq!(log["attempts"], 1);
            assert_eq!(log["statusCode"], 429);
            assert_eq!(
                log["upstreamStatus"].as_u64(),
                (route != "原生").then_some(200)
            );
            assert_eq!(log["retryBlocked"], "uncertain");
            assert_eq!(mock.frames.lock().len() + mock.seen.lock().len(), i + 1);
        }
        drop(client);
        t.core.close().await;
    }
}

#[tokio::test]
async fn injected_option_cannot_bypass_conflict_guard() {
    for status in [200, 400, 422] {
        for stream in [false, true] {
            let t = Sandbox::new();
            let mock = Mock::default();
            t.main(&mock.start().await);
            t.cfg(json!({"autoRetryCount":0}));
            let root = t.start(false).await;
            let req = || {
                t.post(&root, cache_input("synthetic", false))
                    .header("session_id", "session-synthetic")
            };
            mock.push(Reply::success("baseline"));
            req().send().await.unwrap().bytes().await.unwrap();
            let e = json!({"type":"error","status":400,"error":{"status":502,"code":"invalid_request_error","message":"unsupported parameter","param":"prompt_cache_options.comparison_response_id"}});
            let body = if stream { event(e) } else { e.to_string() };
            let mime = if stream {
                "text/event-stream"
            } else {
                "application/json"
            };
            mock.push(Reply::raw(status, mime, body.clone()));
            let answer = req().send().await.unwrap();
            assert_eq!(answer.status().as_u16(), status);
            assert_eq!(answer.text().await.unwrap(), body);
            let log = &t.wait_logs(2).await[0];
            assert_eq!(mock.seen.lock().len(), 2);
            assert_eq!(
                mock.seen.lock()[1].body["prompt_cache_options"]["comparison_response_id"],
                "baseline"
            );
            assert_eq!(log["upstreamStatus"], status);
            assert_eq!(log["retryBlocked"], "uncertain");
            assert_eq!(log["attempts"], 1);
            t.core.close().await;
        }
    }
}

#[tokio::test]
async fn missing_previous_with_conflicting_gateway_never_expands_history() {
    for path in ["原生", "回退事件", "回退拒绝"] {
        let t = Sandbox::new();
        let mock = Mock::default();
        t.main(&mock.start().await);
        t.cfg(json!({"autoRetryCount":0}));
        let root = t.start(true).await;
        let mut client = ws_client(&root, ROUTE).await;
        let error = json!({"type":"error","status":400,"error":{"status_code":502,"code":"previous_response_not_found"}});
        if path == "原生" {
            mock.ws(WsReply::Events(vec![complete_event("prior")]));
            mock.ws(WsReply::Events(vec![error]));
        } else {
            mock.push(Reply::success("prior"));
            mock.push(if path == "回退事件" {
                Reply::sse(event(error))
            } else {
                Reply::json(404, error)
            });
        }
        let first = ws_turn(&mut client, json!({"model":MODEL,"input":"首轮"})).await;
        assert_eq!(first.last().unwrap()["response"]["id"], "prior");
        let next = ws_turn(
            &mut client,
            json!({"model":MODEL,"input":"增量","previous_response_id":"prior"}),
        )
        .await;
        assert_eq!(next.last().unwrap()["type"], "error");
        let log = &t.wait_logs(2).await[0];
        assert_eq!(mock.frames.lock().len() + mock.seen.lock().len(), 2);
        assert_eq!(log["attempts"], 1);
        assert_eq!(log["retryBlocked"], "uncertain");
        assert_eq!(
            log["statusCode"],
            if path == "回退拒绝" { 404 } else { 400 }
        );
        drop(client);
        t.core.close().await;
    }
}

#[test]
fn explicit_progress_is_not_a_creation_shell_and_does_not_hide_results() {
    let last = rejection();
    let inspect_stream = |prefix: &str| {
        retry::Evidence::responses_gateway(
            "text/event-stream",
            format!("{prefix}{}", event(last.clone())).as_bytes(),
        )
    };
    for name in ["response.queued", "response.in_progress"] {
        for prefix in [
            event(json!({"type":name})),
            format!("event: {name}\ndata: {{}}\n\n"),
            event(json!({"type":"response.created"})) + &event(json!({"type":name})),
        ] {
            let decision = inspect_stream(&prefix);
            assert_eq!(decision.block, Some("uncertain"));
            assert_eq!(decision.event, last);
        }
        for value in [
            json!({"type":name,"response":{"usage":{"output_tokens":1}}}),
            json!({"type":name,"response":{"output_text":"片段"}}),
            json!({"type":name,"response":{"output":[{"type":"function_call"}]}}),
        ] {
            assert_eq!(inspect_stream(&event(value)).block, Some("result"));
        }
    }
    for prefix in [
        event(json!({"type":"response.created"})),
        event(json!({"type":"response.created","response":{"status":"in_progress","output":[]}})),
        ": 心跳\n\n".to_owned(),
    ] {
        assert_eq!(inspect_stream(&prefix).block, None);
    }
}

#[tokio::test]
async fn progress_before_http_gateway_is_not_replayed_on_direct_or_fallback() {
    for fallback in [false, true] {
        let t = Sandbox::new();
        let mock = Mock::default();
        t.main(&mock.start().await);
        let root = t.start(fallback).await;
        let input = json!({"model":MODEL,"input":"同一合成问题","stream":true});
        for (i, kind) in [
            "response.queued",
            "response.in_progress",
            "response.created",
        ]
        .into_iter()
        .enumerate()
        {
            let raw = event(json!({"type":kind})) + &event(rejection());
            mock.push(Reply::raw(502, "text/event-stream", raw.clone()).header("retry-after", "0"));
            let recovered = kind == "response.created";
            if recovered {
                mock.push(Reply::success("recovered"))
            }
            if fallback {
                let mut client = ws_client(&root, ROUTE).await;
                let last = ws_turn(&mut client, input.clone()).await.pop().unwrap();
                if recovered {
                    assert_eq!(last["response"]["id"], "recovered")
                } else {
                    assert_eq!(last["status"], 502)
                }
            } else {
                let answer = t.post(&root, input.clone()).send().await.unwrap();
                if recovered {
                    assert_eq!(answer.status(), 200)
                } else {
                    assert_eq!(answer.status(), 502);
                    assert_eq!(answer.text().await.unwrap(), raw);
                }
            }
            let row = &t.wait_logs(i + 1).await[0];
            assert_eq!(row["attempts"], if recovered { 2 } else { 1 });
            assert_eq!(row["upstreamStatus"], if recovered { 200 } else { 502 });
            if !recovered {
                assert_eq!(row["retryBlocked"], "uncertain")
            }
            assert_eq!(mock.seen.lock().len(), i + 1 + usize::from(recovered));
            assert!(mock.frames.lock().is_empty());
        }
        t.core.close().await;
    }
}

// 本地合成上游只给固定错误，不转发请求。精确错误码是未确认结果的证据，不能从消息猜。
#[test]
fn 五个不确定码仅核对既有结构化位置且不覆盖结果() {
    for code in [
        "UPSTREAM_ERROR",
        "TRUNCATED",
        "WS_UPSTREAM_INTERRUPTED",
        "INVALID_RESPONSE",
        "UPSTREAM_REDIRECT",
    ] {
        for field in ["code", "type"] {
            let mut v = json!({"error":{"message":"合成说明"}});
            v["error"][field] = json!(code);
            assert_eq!(retry::status(&v), 0);
            assert_eq!(inspect(&v), Some("uncertain"));
            for status in [429, 503] {
                assert!(
                    retry::Evidence::responses_error(
                        status,
                        "application/json",
                        v.to_string().as_bytes()
                    )
                    .block
                    .is_none()
                );
            }
            let mut nested = rejection();
            nested["response"]["error"]["error"] = v["error"].clone();
            assert_eq!(retry::status(&nested), 502);
            assert_eq!(inspect(&nested), Some("uncertain"));
            nested["response"]["usage"] = json!({"output_tokens":1});
            assert_eq!(inspect(&nested), Some("result"));
        }
        for tag in [
            code.to_ascii_lowercase(),
            format!("X_{code}"),
            format!("{code}_VENDOR"),
        ] {
            assert_eq!(
                inspect(&json!({"error":{"code":tag,"message":"明确拒绝"}})),
                None
            );
        }
        assert_eq!(
            inspect(
                &json!({"error":{"id":code,"message":code},"metadata":{"type":code},
            "previous_response_id":code,"request_id":code})
            ),
            None
        );
    }
}

#[tokio::test]
async fn 同形错误不重提并保留原始应答和失败阶段() {
    let t = Sandbox::new();
    let mock = Mock::default();
    t.provider("codex", OPENAI, &mock.start().await, "", json!({}), true);
    t.cfg(json!({"autoRetryCount":1,"failoverEnabled":false}));
    let root = t.start(true).await;
    let body = json!({"model":MODEL,"input":"本机合成"});
    let err = json!({"error":{"code":"UPSTREAM_ERROR","message":"合成说明"}});
    mock.push(Reply::json(502, err.clone()).header("retry-after", "0"));
    mock.push(Reply::success("resp_next"));
    let res = t.post(&root, body.clone()).send().await.unwrap();
    assert_eq!(res.status().as_u16(), 502);
    assert_eq!(
        res.bytes().await.unwrap().as_ref(),
        err.to_string().as_bytes()
    );
    assert_eq!(mock.seen.lock().len(), 1);
    let ws_err = json!({"type":"error","status":502,"error":{"code":"WS_UPSTREAM_INTERRUPTED","message":"合成说明"}});
    mock.ws(WsReply::Events(vec![ws_err.clone()]));
    mock.ws(WsReply::Events(vec![complete_event("resp_later")]));
    let mut client = ws_client(&root, ROUTE).await;
    assert_eq!(ws_turn(&mut client, body.clone()).await, [ws_err]);
    assert_eq!(mock.frames.lock().len(), 1);
    let rows = t.wait_logs(2).await;
    for row in list(&rows) {
        assert_eq!(row["attempts"], 1);
        assert_eq!(row["statusCode"], 502);
        assert_eq!(row["retryBlocked"], "uncertain");
    }
    assert_eq!(rows[1]["upstreamStatus"], 502);
    assert_eq!(rows[1]["failureStage"], "upstream_status");
    assert!(rows[0].get("upstreamStatus").is_none() && rows[0].get("failureStage").is_none());
    // 相同输入的下一次用户提交仍然可达。
    assert_eq!(
        t.post(&root, body).send().await.unwrap().status().as_u16(),
        200
    );
    assert_eq!(mock.seen.lock().len(), 2);
    drop(client);
    t.core.close().await;
}
