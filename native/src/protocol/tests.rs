use super::Direction::{ClaudeToOpenAi, OpenAiToClaude};
use super::*;

#[test]
fn claude_request_preserves_turns_images_and_tool_boundaries() {
    let body = json!({
        "model":"目标模型","system":[{"type":"text","text":"规则"},{"type":"text","text":"文风"}],
        "max_tokens":99,"temperature":0,"top_p":0.9,"stream":true,
        "metadata":{"user_id":"user_test_session_abc-12345"},
        "tools":[{"name":"lookup","description":"查找","input_schema":{"type":"object"}},{"type":"web_search"}],
        "tool_choice":{"type":"tool","name":"lookup","disable_parallel_tool_use":true},
        "messages":[
            {"role":"user","content":"之前"},
            {"role":"assistant","content":[
                {"type":"thinking","thinking":"不应回放","signature":"签名"},
                {"type":"text","text":"检查中"},
                {"type":"tool_use","id":"call_1","name":"lookup","input":{"n":1}},
                {"type":"text","text":"继续"}
            ]},
            {"role":"user","content":[
                {"type":"tool_result","tool_use_id":"call_1","content":[{"type":"text","text":"甲"},{"type":"text","text":"乙"}]},
                {"type":"image","source":{"type":"base64","media_type":"image/png","data":"YWJj"}},
                {"type":"image","source":{"type":"url","url":"https://example.invalid/image"}},
                {"type":"text","text":"下一步"}
            ]},
            {"role":"system","content":"忽略"}
        ]
    });
    let converted = request(ClaudeToOpenAi, body).unwrap();
    assert_eq!(
        converted,
        json!({
            "model":"目标模型","instructions":"规则\n文风","max_output_tokens":99,
            "temperature":0,"top_p":0.9,"stream":true,"store":false,"prompt_cache_key":"abc-12345",
            "tools":[{"type":"function","name":"lookup","description":"查找","parameters":{"type":"object"}}],
            "tool_choice":{"type":"function","name":"lookup"},"parallel_tool_calls":false,
            "input":[
                {"type":"message","role":"user","content":[{"type":"input_text","text":"之前"}]},
                {"type":"message","role":"assistant","content":[{"type":"output_text","text":"检查中"}]},
                {"type":"function_call","call_id":"call_1","name":"lookup","arguments":"{\"n\":1}"},
                {"type":"message","role":"assistant","content":[{"type":"output_text","text":"继续"}]},
                {"type":"function_call_output","call_id":"call_1","output":"甲\n乙"},
                {"type":"message","role":"user","content":[
                    {"type":"input_image","image_url":"data:image/png;base64,YWJj"},
                    {"type":"input_image","image_url":"https://example.invalid/image"},
                    {"type":"input_text","text":"下一步"}
                ]}
            ]
        })
    );
}

#[test]
fn responses_request_merges_roles_orders_results_and_marks_cache() {
    let converted = request(OpenAiToClaude, json!({
        "model":"目标模型","service_tier":"ultrafast","instructions":"开头","prompt_cache_key":" 对话 ",
        "tools":[{"type":"function","name":"lookup"},{"type":"web_search"}],"tool_choice":"required",
        "input":[
            {"role":"developer","content":[{"type":"input_text","text":"开发者"}]},
            {"role":"system","content":"规则"},
            {"role":"user","content":[{"type":"input_image","image_url":"data:image/png;base64,YWJj"}]},
            {"role":"user","content":"此前"},
            {"type":"reasoning","encrypted_content":"不应回放"},
            {"type":"message","role":"assistant","content":[{"type":"output_text","text":"检查中"}]},
            {"type":"function_call","call_id":"tool1","name":"lookup","arguments":"{\"n\":1}"},
            {"type":"function_call","call_id":"tool2","name":"lookup","arguments":{}},
            {"role":"user","content":"先说"},
            {"type":"function_call_output","call_id":"tool1","output":"已找到"},
            {"type":"function_call_output","call_id":"tool2","output":[
                {"type":"input_image","image_url":"https://example.invalid/photo"},{"type":"input_text","text":"图片"}
            ]},
            {"role":"user","content":"继续"}
        ]
    })).unwrap();
    assert_eq!(
        converted,
        json!({
            "model":"目标模型","max_tokens":8192,"stream":false,"metadata":{"user_id":"对话"},
            "system":[{"type":"text","text":"开头\n\n开发者\n\n规则","cache_control":{"type":"ephemeral"}}],
            "tools":[{"name":"lookup","input_schema":{"type":"object","properties":{}},"cache_control":{"type":"ephemeral"}}],
            "tool_choice":{"type":"any"},
            "messages":[
                {"role":"user","content":[
                    {"type":"image","source":{"type":"base64","media_type":"image/png","data":"YWJj"}},
                    {"type":"text","text":"此前"}
                ]},
                {"role":"assistant","content":[
                    {"type":"text","text":"检查中"},
                    {"type":"tool_use","id":"tool1","name":"lookup","input":{"n":1}},
                    {"type":"tool_use","id":"tool2","name":"lookup","input":{}}
                ]},
                {"role":"user","content":[
                    {"type":"tool_result","tool_use_id":"tool1","content":"已找到"},
                    {"type":"tool_result","tool_use_id":"tool2","content":[
                        {"type":"image","source":{"type":"url","url":"https://example.invalid/photo"}},
                        {"type":"text","text":"图片"}
                    ]},
                    {"type":"text","text":"先说"},
                    {"type":"text","text":"继续","cache_control":{"type":"ephemeral"}}
                ]}
            ]
        })
    );
}

#[test]
fn cache_key_matches_legacy_utf16_and_session_precedence() {
    let input = json!([
        {"role":"assistant","content":"忽略"},{"role":"user","content":" "},
        {"role":"user","content":[{"text":" 提问"},{"text":"第二行 "}]},{"role":"user","content":"之后"}
    ]);
    assert_eq!(
        derive_conversation_cache_key(" 规则 ", &input).as_deref(),
        Some("ps_3c95a8c04c5069fb1c1336dbac3fbde4")
    );
    assert_eq!(
        derive_conversation_cache_key("规则", &json!("提问")).as_deref(),
        Some("ps_13b10a2076d4aad1e5828c324e6a0e4f")
    );
    assert_eq!(derive_conversation_cache_key("\u{feff} ", &json!([])), None);
    let long = json!(format!("{}🙂尾巴", "a".repeat(1023)));
    assert_eq!(
        derive_conversation_cache_key("目录", &long).as_deref(),
        Some("ps_8d46eeee26f89bf807a6e4de8d150add")
    );
    for (user, expected) in [
        ("帐号_SESSION_Aa-123456".to_owned(), "Aa-123456"),
        (
            "不匹配session_12345678".to_owned(),
            "不匹配session_12345678",
        ),
        ("标".repeat(129), "ps_9008e1eed206c0572906f3869f23d3b7"),
        (String::new(), "ps_3c95a8c04c5069fb1c1336dbac3fbde4"),
    ] {
        let body =
            json!({"model":"模型","metadata":{"user_id":user},"system":"规则","messages":input});
        assert_eq!(
            request(ClaudeToOpenAi, body.clone()).unwrap()["prompt_cache_key"],
            expected
        );
        assert_eq!(
            request_with_session(ClaudeToOpenAi, body, Some(" 头部 ")).unwrap()["prompt_cache_key"],
            "头部"
        );
    }
    for (key, expected) in [(" 显式 ", "显式"), (" ", "头部")] {
        let body = json!({"model":"模型","prompt_cache_key":key,"input":"提问"});
        assert_eq!(
            request_with_session(OpenAiToClaude, body, Some(" 头部 ")).unwrap()["metadata"]["user_id"],
            expected
        );
    }
}

#[test]
fn tool_parameters_reject_nonobjects_without_reflecting_input() {
    for invalid in [
        json!("私有数据}"),
        json!("null"),
        json!("[]"),
        json!([1]),
        json!(false),
    ] {
        let item = json!({"type":"function_call","arguments":invalid});
        let client = request(OpenAiToClaude, json!({"input":[item]})).unwrap_err();
        let upstream = response(ClaudeToOpenAi, json!({"output":[item]}), "模型").unwrap_err();
        assert_eq!(client.status, 400);
        assert_eq!(upstream.status, 502);
        assert!(!format!("{client:?}{upstream:?}").contains("私有数据"));
    }
    for empty in [Value::Null, json!(""), json!({})] {
        let body = json!({"input":[{"type":"function_call","arguments":empty}]});
        assert_eq!(
            request(OpenAiToClaude, body).unwrap()["messages"][0]["content"][0]["input"],
            json!({})
        );
    }
}

#[test]
fn mapped_choices_fallbacks_and_sampling_are_explicit() {
    for (choice, expected) in [
        (
            json!("auto"),
            json!({"type":"auto","disable_parallel_tool_use":true}),
        ),
        (json!("none"), json!({"type":"none"})),
        (
            json!("required"),
            json!({"type":"any","disable_parallel_tool_use":true}),
        ),
        (
            json!({"type":"function","name":"未知"}),
            json!({"type":"auto","disable_parallel_tool_use":true}),
        ),
        (
            json!({"type":"function","name":"乙"}),
            json!({"type":"tool","name":"乙","disable_parallel_tool_use":true}),
        ),
    ] {
        let b = request(OpenAiToClaude,json!({
            "model":"甲","input":"你好","stream":true,"temperature":0,"top_p":1,"max_output_tokens":120,
            "tools":[{"type":"function","name":"甲","description":"描述","parameters":{"type":"string"}},
                {"type":"function","name":"乙"}],"tool_choice":choice,"parallel_tool_calls":false
        })).unwrap();
        assert_eq!(b["tool_choice"], expected);
        assert_eq!(
            b["tools"][0],
            json!({"name":"甲","description":"描述","input_schema":{"type":"string"}})
        );
        assert_eq!(b["tools"][1]["cache_control"], json!({"type":"ephemeral"}));
        assert_eq!(
            b["messages"],
            json!([{"role":"user","content":[{"type":"text","text":"你好","cache_control":{"type":"ephemeral"}}]}])
        );
        assert_eq!(b["max_tokens"], 120);
        assert_eq!(b["temperature"], 0);
        assert_eq!(b["top_p"], 1);
        assert_eq!(b["stream"], true);
    }
    for (choice, expected) in [
        (json!("any"), "required"),
        (json!("none"), "none"),
        (
            json!({"type":"auto","disable_parallel_tool_use":false}),
            "auto",
        ),
    ] {
        let b = request(ClaudeToOpenAi, json!({"model":"空","tool_choice":choice})).unwrap();
        assert_eq!(b["tool_choice"], expected);
        if expected == "auto" {
            assert_eq!(b["parallel_tool_calls"], true);
        }
        assert!(b.get("prompt_cache_key").is_none());
        assert_eq!(b["input"], json!([]));
    }
    let b = request(
        OpenAiToClaude,
        json!({"input":[],"tools":[{"type":"web_search"}],"tool_choice":"required"}),
    )
    .unwrap();
    assert!(b.get("tools").is_none());
    assert!(b.get("tool_choice").is_none());
    assert!(b.get("system").is_none());
    assert_eq!(request(OpenAiToClaude, json!([])).unwrap_err().status, 400);
}

#[test]
fn tool_outputs_preserve_json_and_image_data_without_network() {
    let b = request(OpenAiToClaude,json!({
        "input":[
            {"type":"function_call_output","call_id":"1","output":{"n":4}},
            {"type":"function_call_output","call_id":"2","output":[{"type":"other","body":1}]},
            {"type":"function_call_output","call_id":"3","output":[{"type":"input_image","image_url":"DATA:image/webp;BASE64,YQ=="}]}
        ]
    })).unwrap();
    let content = &b["messages"][0]["content"];
    assert_eq!(content[0]["content"], r#"{"n":4}"#);
    assert_eq!(content[1]["content"], r#"[{"type":"other","body":1}]"#);
    assert_eq!(
        content[2]["content"],
        json!([{"type":"image","source":{"type":"base64","media_type":"image/webp","data":"YQ=="}}])
    );
    assert_eq!(content[2]["cache_control"], json!({"type":"ephemeral"}));
    let b = request(
        ClaudeToOpenAi,
        json!({
            "messages":[{"role":"user","content":[
                {"type":"tool_result","tool_use_id":"甲","content":{"a":"返回值"}},
                {"type":"tool_result","tool_use_id":"乙","content":"字面文本"}
            ]}]
        }),
    )
    .unwrap();
    assert_eq!(b["input"][0]["output"], r#"{"a":"返回值"}"#);
    assert_eq!(b["input"][1]["output"], "字面文本");
}

#[test]
fn messages_reply_returns_alias_cached_usage_and_complete_items() {
    let raw = json!({
        "id":"msg_x","model":"隐藏的模型","content":[
            {"type":"thinking","thinking":"计划","signature":"不重放"},
            {"type":"text","text":"一"},{"type":"text","text":"二"},
            {"type":"tool_use","id":"tool2","name":"lookup","input":{"n":2}}
        ],"stop_reason":"tool_use","usage":{"input_tokens":3,"cache_read_input_tokens":5,"cache_creation_input_tokens":2,"output_tokens":4}
    });
    let reply = response(OpenAiToClaude, raw, "别名").unwrap();
    assert_eq!(reply["id"], "resp_msg_x");
    assert_eq!(reply["object"], "response");
    assert_eq!(reply["model"], "别名");
    assert_eq!(reply["status"], "completed");
    assert_eq!(reply["output_text"], "一二");
    assert_eq!(
        reply["output"][0],
        json!({"id":"rs_resp_msg_x_0","type":"reasoning","summary":[{"type":"summary_text","text":"计划"}]})
    );
    assert_eq!(
        reply["output"][1],
        json!({"id":"msg_resp_msg_x_1","type":"message","role":"assistant","status":"completed","content":[{"type":"output_text","text":"一","annotations":[]}]})
    );
    assert_eq!(
        reply["output"][3],
        json!({"id":"fc_resp_msg_x_3","type":"function_call","call_id":"tool2","name":"lookup","status":"completed","arguments":"{\"n\":2}"})
    );
    assert_eq!(
        reply["usage"],
        json!({
            "input_tokens":10,"input_tokens_details":{"cached_tokens":5},"output_tokens":4,
            "output_tokens_details":{"reasoning_tokens":0},"total_tokens":14
        })
    );
    for reason in ["max_tokens", "model_context_window_exceeded"] {
        let r = response(
            OpenAiToClaude,
            json!({"id":"resp_same","content":[],"stop_reason":reason}),
            "别名",
        )
        .unwrap();
        assert_eq!(r["id"], "resp_same");
        assert_eq!(r["status"], "incomplete");
        assert_eq!(
            r["incomplete_details"],
            json!({"reason":"max_output_tokens"})
        );
        assert_eq!(r["usage"]["total_tokens"], 0);
    }
}

#[test]
fn responses_reply_maps_reasoning_refusals_tool_ids_and_stop_reasons() {
    let body = json!({"id":"resp_123","status":"incomplete","output":[
        {"type":"reasoning","summary":[{"type":"summary_text","text":"概要"}]},
        {"type":"message","content":[{"type":"output_text","text":"答复"},{"type":"refusal","refusal":"拒绝"}]},
        {"type":"output_text","text":"补充"},
        {"type":"function_call","id":"fc_2","call_id":"call_2","name":"lookup","arguments":"{\"n\":2}"},
        {"type":"function_call","id":"fc_3","name":"empty","arguments":""}
    ],"usage":{"input_tokens":9,"input_tokens_details":{"cached_tokens":6},"output_tokens":4}});
    let r = response(ClaudeToOpenAi, body, "模型别名").unwrap();
    assert_eq!(
        r,
        json!({
            "id":"msg_resp_123","role":"assistant","model":"模型别名","type":"message",
            "stop_sequence":null,"stop_reason":"tool_use","usage":{"input_tokens":3,"cache_read_input_tokens":6,"output_tokens":4},
            "content":[
                {"type":"thinking","thinking":"概要","signature":""},
                {"type":"text","text":"答复"},{"type":"text","text":"拒绝"},{"type":"text","text":"补充"},
                {"type":"tool_use","id":"call_2","name":"lookup","input":{"n":2}},
                {"type":"tool_use","id":"fc_3","name":"empty","input":{}}
            ]
        })
    );
    let r = response(
        ClaudeToOpenAi,
        json!({"id":"msg_x","status":"incomplete","output_text":"仅文本"}),
        "模型",
    )
    .unwrap();
    assert_eq!(r["id"], "msg_x");
    assert_eq!(r["content"], json!([{"type":"text","text":"仅文本"}]));
    assert_eq!(r["stop_reason"], "max_tokens");
    assert_eq!(
        response(ClaudeToOpenAi, json!({"output":[]}), "模型").unwrap()["stop_reason"],
        "end_turn"
    );
    for (direction, body) in [
        (ClaudeToOpenAi, json!({"status":"failed","output":[]})),
        (ClaudeToOpenAi, json!({})),
        (OpenAiToClaude, json!({"content":"不是数组"})),
        (
            OpenAiToClaude,
            json!({"type":"error","error":{"message":"私有错误"}}),
        ),
    ] {
        let e = response(direction, body, "模型").unwrap_err();
        assert_eq!(e.status, 502);
        assert!(!e.message.contains("私有错误"));
    }
}

fn frame(event: &Value) -> String {
    format!("data: {event}\n\n")
}

fn wire(events: &[Value]) -> String {
    events.iter().map(frame).collect()
}

fn decode(bytes: &[u8]) -> Vec<Value> {
    let text = std::str::from_utf8(bytes).unwrap();
    assert!(text.is_empty() || text.ends_with("\n\n"));
    text.split_terminator("\n\n")
        .map(|frame| {
            let (event, data) = frame.split_once("\ndata: ").unwrap();
            let parsed: Value = serde_json::from_str(data).unwrap();
            assert_eq!(event.strip_prefix("event: ").unwrap(), parsed["type"]);
            parsed
        })
        .collect()
}

fn translate(direction: Direction, input: &[u8], size: usize, failed: bool) -> Vec<Value> {
    let mut translator = Translator::new(direction, "模型");
    let mut result = Vec::new();
    for chunk in input.chunks(size) {
        result.extend(decode(&translator.push(chunk).unwrap()));
    }
    result.extend(decode(&translator.finish().unwrap()));
    assert!(translator.is_finished());
    assert_eq!(translator.is_failed(), failed);
    assert!(translator.finish().unwrap().is_empty());
    assert!(translator.push(b"data: {}\n\n").unwrap().is_empty());
    if direction == OpenAiToClaude {
        for (i, event) in result.iter().enumerate() {
            assert_eq!(event["sequence_number"], i as u64);
        }
    }
    result
}

fn kinds(events: &[Value]) -> Vec<&str> {
    events
        .iter()
        .map(|item| item["type"].as_str().unwrap())
        .collect()
}

#[test]
fn cache_read_is_split_once_and_missing_read_is_not_zero() {
    for (details, read) in [
        (json!({"cached_tokens":1536}), Some(1536)),
        (json!({"cached_tokens":0}), Some(0)),
        (json!({"cached_tokens":3000}), None),
        (json!({}), None),
    ] {
        let usage = json!({"input_tokens":2048,"input_tokens_details":details,"output_tokens":8});
        let msg = response(ClaudeToOpenAi, json!({"output":[],"usage":usage}), "别名").unwrap();
        let u = &msg["usage"];
        assert_eq!(u["cache_read_input_tokens"].as_u64(), read);
        assert_eq!(u["input_tokens"], 2048 - read.unwrap_or_default());
        let back = response(OpenAiToClaude, msg, "别名").unwrap();
        assert_eq!(back["usage"]["input_tokens"], 2048);
        assert_eq!(
            back["usage"].get("input_tokens_details").is_some(),
            read.is_some()
        );
        assert_eq!(
            back["usage"]["input_tokens_details"]["cached_tokens"].as_u64(),
            read
        );
        assert_eq!(back["usage"]["total_tokens"], 2056);
    }
    let events = wire(&[
        json!({"type":"response.created","response":{"usage":{"input_tokens":2048}}}),
        json!({"type":"response.completed","response":{"usage":{"input_tokens_details":{"cached_tokens":1536},"output_tokens":8}}}),
    ]);
    let frames = translate(ClaudeToOpenAi, events.as_bytes(), 3, false);
    let delta = frames
        .iter()
        .find(|v| v["type"] == "message_delta")
        .unwrap();
    assert_eq!(
        delta["usage"],
        json!({"input_tokens":512,"cache_read_input_tokens":1536,"output_tokens":8})
    );
}

#[test]
fn completed_usage_omits_unknown_cached_tokens_instead_of_sending_an_empty_object() {
    for read in [None, Some(0), Some(9)] {
        let mut usage = json!({"input_tokens":4,"output_tokens":0});
        if let Some(n) = read {
            usage["cache_read_input_tokens"] = json!(n);
        }
        let events = wire(&[
            json!({"type":"message_start","message":{"id":"msg_1","content":[],"usage":usage}}),
            json!({"type":"content_block_start","index":0,"content_block":{"type":"text","text":""}}),
            json!({"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"完成"}}),
            json!({"type":"content_block_stop","index":0}),
            json!({"type":"message_delta","delta":{"stop_reason":"end_turn"},"usage":{"output_tokens":2}}),
            json!({"type":"message_stop"}),
        ]);
        let frames = translate(OpenAiToClaude, events.as_bytes(), 3, false);
        let done = frames.last().unwrap();
        assert_eq!(done["type"], "response.completed");
        let result = &done["response"]["usage"];
        assert_eq!(result["total_tokens"], 6 + read.unwrap_or_default());
        let expected = read.map(|n| json!({"cached_tokens":n}));
        assert_eq!(result.get("input_tokens_details"), expected.as_ref());
    }
}

#[test]
fn split_response_usage_reaches_the_final_message_without_extra_fields() {
    let counts = json!({"input_tokens":2048,"output_tokens":8,
        "cache_read_input_tokens":1536,"cache_creation_input_tokens":256});
    for (first, last) in [
        (counts, json!({"total_tokens":2056})),
        (
            json!({"output_tokens":8,"total_tokens":2056}),
            json!({"input_tokens":2048,"cache_read_input_tokens":1536}),
        ),
        (
            json!({"input_tokens":2048,"output_tokens":8}),
            json!({"input_tokens_details":{"cached_tokens":1536}}),
        ),
        (
            json!({"input_tokens":2048,"cache_read_input_tokens":1536,"total_tokens":2056}),
            json!({"output_tokens":8}),
        ),
    ] {
        let events = wire(&[
            json!({"type":"response.created","response":{"usage":first}}),
            json!({"type":"response.completed","response":{"usage":last},"padding":"填".repeat(90000)}),
        ]);
        let frames = translate(ClaudeToOpenAi, events.as_bytes(), 4093, false);
        let delta = frames
            .iter()
            .find(|event| event["type"] == "message_delta")
            .unwrap();
        assert_eq!(
            delta["usage"],
            json!({"input_tokens":512,"cache_read_input_tokens":1536,"output_tokens":8})
        );
    }
    let events = wire(&[
        json!({"type":"message_start","message":{"id":"msg_1","content":[],"usage":{"input_tokens":256,"cache_read_input_tokens":1536}}}),
        json!({"type":"message_delta","usage":{"output_tokens":8}}),
        json!({"type":"message_stop","usage":{"cache_creation_input_tokens":256}}),
    ]);
    let frames = translate(OpenAiToClaude, events.as_bytes(), 3, false);
    let last = &frames.last().unwrap()["response"]["usage"];
    assert_eq!(
        last,
        &json!({"input_tokens":2048,"input_tokens_details":{"cached_tokens":1536},
        "output_tokens":8,"output_tokens_details":{"reasoning_tokens":0},"total_tokens":2056})
    );
}

#[test]
fn messages_stream_is_incremental_and_matches_snapshot() {
    let source = [
        json!({"type":"message_start","message":{"id":"msg_1","content":[],
            "usage":{"input_tokens":3,"cache_read_input_tokens":5,"cache_creation_input_tokens":2,"output_tokens":1}}}),
        json!({"type":"content_block_start","index":2,"content_block":{"type":"thinking","thinking":"计"}}),
        json!({"type":"content_block_delta","index":2,"delta":{"type":"thinking_delta","thinking":"划"}}),
        json!({"type":"content_block_delta","index":2,"delta":{"type":"signature_delta","signature":"私有签名"}}),
        json!({"type":"content_block_stop","index":2}),
        json!({"type":"content_block_start","index":5,"content_block":{"type":"text","text":""}}),
        json!({"type":"content_block_delta","index":5,"delta":{"type":"text_delta","text":"你好🙂"}}),
        json!({"type":"content_block_stop","index":5}),
        json!({"type":"content_block_stop","index":5}),
        json!({"type":"content_block_start","index":7,"content_block":{"type":"tool_use","id":"call_7","name":"lookup","input":{}}}),
        json!({"type":"content_block_delta","index":7,"delta":{"type":"input_json_delta","partial_json":"{\"n\":"}}),
        json!({"type":"content_block_delta","index":7,"delta":{"type":"input_json_delta","partial_json":"2}"}}),
        json!({"type":"message_delta","delta":{"stop_reason":"tool_use"},"usage":{"output_tokens":4}}),
        json!({"type":"message_stop"}),
    ];
    let bytes = wire(&source);
    let events = translate(OpenAiToClaude, bytes.as_bytes(), 1, false);
    assert_eq!(
        kinds(&events),
        [
            "response.created",
            "response.in_progress",
            "response.output_item.added",
            "response.reasoning_summary_part.added",
            "response.reasoning_summary_text.delta",
            "response.reasoning_summary_text.delta",
            "response.reasoning_summary_text.done",
            "response.reasoning_summary_part.done",
            "response.output_item.done",
            "response.output_item.added",
            "response.content_part.added",
            "response.output_text.delta",
            "response.output_text.done",
            "response.content_part.done",
            "response.output_item.done",
            "response.output_item.added",
            "response.function_call_arguments.delta",
            "response.function_call_arguments.delta",
            "response.function_call_arguments.done",
            "response.output_item.done",
            "response.completed",
        ]
    );
    assert_eq!(events[2]["item"]["summary"], json!([]));
    assert_eq!(events[4]["delta"], "计");
    assert_eq!(events[5]["delta"], "划");
    assert_eq!(events[6]["text"], "计划");
    assert_eq!(events[8]["output_index"], 0);
    assert_eq!(events[9]["item"]["status"], "in_progress");
    assert_eq!(events[11]["delta"], "你好🙂");
    assert_eq!(events[11]["item_id"], events[14]["item"]["id"]);
    assert_eq!(events[15]["item"]["arguments"], "");
    assert_eq!(events[16]["delta"], "{\"n\":");
    assert_eq!(events[18]["arguments"], r#"{"n":2}"#);
    assert_eq!(events[18]["name"], "lookup");
    let final_response = &events.last().unwrap()["response"];
    assert_eq!(final_response["id"], "resp_msg_1");
    assert_eq!(final_response["usage"]["total_tokens"], 14);
    assert_eq!(
        final_response["usage"]["input_tokens_details"]["cached_tokens"],
        5
    );
    assert_eq!(
        final_response["output"],
        json!([events[8]["item"], events[14]["item"], events[19]["item"]])
    );
    let mut snapshot = response(OpenAiToClaude,json!({
        "id":"msg_1","content":[
            {"type":"thinking","thinking":"计划"},{"type":"text","text":"你好🙂"},
            {"type":"tool_use","name":"lookup","id":"call_7","input":{"n":2}}
        ],"stop_reason":"tool_use","usage":{"input_tokens":3,"cache_read_input_tokens":5,"cache_creation_input_tokens":2,"output_tokens":4}
    }),"模型").unwrap();
    snapshot["created_at"] = final_response["created_at"].clone();
    assert_eq!(final_response, &snapshot);

    let mut live = Translator::new(OpenAiToClaude, "模型");
    let prefix = live.push(wire(&source[..7]).as_bytes()).unwrap();
    assert_eq!(decode(&prefix).last().unwrap()["delta"], "你好🙂");
    assert!(!live.is_finished());
    let rest = live.push(wire(&source[7..]).as_bytes()).unwrap();
    assert_eq!(decode(&rest).last().unwrap()["type"], "response.completed");
    assert!(live.is_finished());
}

#[test]
fn messages_initial_content_empty_tools_and_incomplete_turns() {
    let input = wire(&[
        json!({"type":"message_start","message":{"id":"resp_fixed","content":[
            {"type":"redacted_thinking","data":"私有内容"},
            {"type":"text","text":"初始内容"},
            {"type":"tool_use","id":"a","name":"甲","input":{"foo":"值"}},
            {"type":"tool_use","id":"b","name":"乙","input":{}}
        ]}}),
        json!({"type":"message_delta","delta":{"stop_reason":"model_context_window_exceeded"}}),
        json!({"type":"message_stop"}),
    ]);
    let events = translate(OpenAiToClaude, input.as_bytes(), 37, false);
    let last = events.last().unwrap();
    assert_eq!(last["type"], "response.incomplete");
    assert_eq!(
        last["response"]["incomplete_details"]["reason"],
        "max_output_tokens"
    );
    assert_eq!(last["response"]["id"], "resp_fixed");
    assert_eq!(last["response"]["output_text"], "初始内容");
    assert_eq!(
        last["response"]["output"][1]["arguments"],
        r#"{"foo":"值"}"#
    );
    assert_eq!(last["response"]["output"][2]["arguments"], "{}");
    assert!(!json!(events).to_string().contains("私有内容"));
}

#[test]
fn responses_stream_preserves_interleaved_tools_without_replay() {
    let mut live = Translator::new(ClaudeToOpenAi, "模型");
    let first = wire(&[
        json!({"type":"response.created","response":{"id":"resp_x","usage":{"input_tokens":12}}}),
        json!({"type":"response.output_item.added","output_index":0,"item":{"type":"function_call","id":"fc_1","call_id":"call_1","name":"甲","arguments":""}}),
        json!({"type":"response.function_call_arguments.delta","item_id":"fc_1","delta":"{\"a\":"}),
    ]);
    let lead = decode(&live.push(first.as_bytes()).unwrap());
    assert_eq!(
        kinds(&lead),
        [
            "message_start",
            "content_block_start",
            "content_block_delta"
        ]
    );
    assert_eq!(lead[0]["message"]["id"], "msg_resp_x");
    assert_eq!(
        lead[0]["message"]["usage"],
        json!({"input_tokens":12,"output_tokens":0})
    );
    assert_eq!(
        lead[1]["content_block"],
        json!({"type":"tool_use","id":"call_1","name":"甲","input":{}})
    );
    assert_eq!(
        lead[2]["delta"],
        json!({"type":"input_json_delta","partial_json":"{\"a\":"})
    );
    let second = wire(&[
        json!({"type":"response.output_item.added","item":{"type":"function_call","id":"fc_2","call_id":"call_2","name":"乙"}}),
        json!({"type":"response.function_call_arguments.delta","item_id":"fc_2","delta":"{\"b\":"}),
        json!({"type":"response.function_call_arguments.done","item_id":"fc_2","arguments":"{\"b\":2}"}),
        json!({"type":"response.output_item.done","item":{"type":"function_call","id":"fc_2","call_id":"call_2","name":"乙","arguments":"{\"b\":2}"}}),
    ]);
    assert!(live.push(second.as_bytes()).unwrap().is_empty());
    let rest = wire(&[
        json!({"type":"response.function_call_arguments.done","item_id":"fc_1","arguments":"{\"a\":1}"}),
        json!({"type":"response.output_item.done","item":{"type":"function_call","id":"fc_1","call_id":"call_1","name":"甲","arguments":"{\"a\":1}"}}),
        json!({"type":"response.completed","response":{"status":"completed","usage":{"output_tokens":8},"output":[
            {"type":"function_call","id":"fc_1","call_id":"call_1","name":"甲","arguments":"{\"a\":1}"},
            {"type":"function_call","id":"fc_2","call_id":"call_2","name":"乙","arguments":"{\"b\":2}"}
        ]}}),
    ]);
    let tail = decode(&live.push(rest.as_bytes()).unwrap());
    assert_eq!(
        kinds(&tail),
        [
            "content_block_delta",
            "content_block_stop",
            "content_block_start",
            "content_block_delta",
            "content_block_stop",
            "message_delta",
            "message_stop"
        ]
    );
    assert_eq!(tail[0]["delta"]["partial_json"], "1}");
    assert_eq!(tail[1]["index"], 0);
    assert_eq!(tail[2]["index"], 1);
    assert_eq!(
        tail[2]["content_block"],
        json!({"type":"tool_use","id":"call_2","name":"乙","input":{}})
    );
    assert_eq!(tail[3]["delta"]["partial_json"], r#"{"b":2}"#);
    assert_eq!(tail[5]["delta"]["stop_reason"], "tool_use");
    assert_eq!(
        tail[5]["usage"],
        json!({"input_tokens":12,"output_tokens":8})
    );
    assert!(live.finish().unwrap().is_empty());
    let combined = first + &second + &rest;
    let expected = [lead, tail].concat();
    for size in [1, 2, 3, 5, 9, 17, 1024, combined.len()] {
        assert_eq!(
            translate(ClaudeToOpenAi, combined.as_bytes(), size, false),
            expected
        );
    }
}

#[test]
fn responses_summary_refusal_done_and_snapshots_only_fill_missing_suffixes() {
    let input = wire(&[
        json!({"type":"response.created","response":{"id":"resp_1"}}),
        json!({"type":"response.reasoning_summary_part.added","output_index":0,"summary_index":0,"part":{"type":"summary_text","text":""}}),
        json!({"type":"response.reasoning_summary_text.delta","output_index":0,"delta":"结"}),
        json!({"type":"response.reasoning_summary_text.done","output_index":0,"text":"结论"}),
        json!({"type":"response.reasoning_summary_part.done","output_index":0,"part":{"type":"summary_text","text":"结论"}}),
        json!({"type":"response.content_part.added","output_index":1,"content_index":0,"part":{"type":"output_text","text":"文"}}),
        json!({"type":"response.output_text.delta","output_index":1,"delta":"本"}),
        json!({"type":"response.output_text.done","output_index":1,"text":"文本"}),
        json!({"type":"response.content_part.done","output_index":1,"part":{"type":"output_text","text":"文本"}}),
        json!({"type":"response.refusal.delta","output_index":1,"content_index":1,"delta":"拒"}),
        json!({"type":"response.refusal.done","output_index":1,"content_index":1,"refusal":"拒绝"}),
        json!({"type":"response.incomplete","response":{"usage":{"input_tokens":6,"output_tokens":5},"output":[
            {"type":"reasoning","summary":[{"type":"summary_text","text":"结论"}]},
            {"type":"message","content":[{"type":"output_text","text":"文本"},{"type":"refusal","refusal":"拒绝"}]}
        ]}}),
    ]);
    let translated = translate(ClaudeToOpenAi, input.as_bytes(), 2, false);
    assert_eq!(
        translated[1]["content_block"],
        json!({"type":"thinking","thinking":"","signature":""})
    );
    let deltas: Vec<_> = translated
        .iter()
        .filter(|e| e["type"] == "content_block_delta")
        .map(|e| &e["delta"])
        .collect();
    assert_eq!(
        json!(deltas),
        json!([
            {"type":"thinking_delta","thinking":"结"},{"type":"thinking_delta","thinking":"论"},
            {"type":"text_delta","text":"文"},{"type":"text_delta","text":"本"},
            {"type":"text_delta","text":"拒"},{"type":"text_delta","text":"绝"}
        ])
    );
    assert_eq!(
        translated
            .iter()
            .filter(|e| e["type"] == "content_block_stop")
            .count(),
        3
    );
    assert_eq!(
        translated[translated.len() - 2]["delta"]["stop_reason"],
        "max_tokens"
    );
}

#[test]
fn responses_terminal_only_snapshot_makes_complete_content() {
    let input = frame(
        &json!({"type":"response.completed","response":{"id":"resp_1","output":[
        {"type":"reasoning","summary":[{"type":"summary_text","text":"摘要"}]},
        {"type":"message","content":[{"type":"output_text","text":"文本"}]},
        {"type":"function_call","id":"fc","call_id":"tool","name":"lookup","arguments":"{\"n\":2}"}
    ],"usage":{"input_tokens":9,"output_tokens":4}}}),
    );
    let events = translate(ClaudeToOpenAi, input.as_bytes(), input.len(), false);
    assert_eq!(events[2]["delta"]["thinking"], "摘要");
    assert_eq!(events[5]["delta"]["text"], "文本");
    assert_eq!(events[7]["content_block"]["id"], "tool");
    assert_eq!(events[8]["delta"]["partial_json"], r#"{"n":2}"#);
    assert_eq!(events[10]["delta"]["stop_reason"], "tool_use");
    assert_eq!(events[11]["type"], "message_stop");
    let input = frame(&json!({"type":"response.completed","response":{"output_text":"纯文本"}}));
    let events = translate(ClaudeToOpenAi, input.as_bytes(), 7, false);
    assert_eq!(events[2]["delta"]["text"], "纯文本");
    assert_eq!(events[4]["delta"]["stop_reason"], "end_turn");
}

#[test]
fn sse_utf8_crlf_multiline_comments_and_unterminated_last_frame() {
    let input = concat!(
        "\u{feff}: 心跳\r\n\r\nid: 1\revent: message_start\r",
        "data: {\"message\":\rdata: {\"id\":\"msg_多字节\",\"content\":[]}}\r\r",
        "event: content_block_start\r\ndata:{\"index\":0,\r\ndata:\"content_block\":{\"type\":\"text\",\"text\":\"中🙂文\"}}\r\n\r\n",
        "data: [DONE]\n\n: 心跳\n\n",
        "event: 错误事件名\ndata: {\"type\":\"message_stop\"}"
    );
    for size in [1, 2, 3, 4, 13, 23, input.len()] {
        let events = translate(OpenAiToClaude, input.as_bytes(), size, false);
        assert_eq!(events[0]["response"]["id"], "resp_msg_多字节");
        assert_eq!(events.last().unwrap()["type"], "response.completed");
        assert_eq!(events.last().unwrap()["response"]["output_text"], "中🙂文");
    }
    let mut translator = Translator::new(ClaudeToOpenAi, "模型");
    assert!(translator.push(b": comment\r").unwrap().is_empty());
    assert!(translator.push(b"\n\r\n").unwrap().is_empty());
    assert!(
        translator
            .push(b"event: response.completed\ndata: {\"response\":{}}\n")
            .unwrap()
            .is_empty()
    );
    assert_eq!(
        kinds(&decode(&translator.finish().unwrap())),
        ["message_start", "message_delta", "message_stop"]
    );
}

#[test]
fn sse_failure_is_sanitized_terminal_and_never_fakes_success() {
    for (direction, fail, success) in [
        (OpenAiToClaude, "response.failed", "response.completed"),
        (ClaudeToOpenAi, "error", "message_stop"),
    ] {
        let error = json!({"type":"error","error":{"message":"不可外泄的上游错误"}});
        let prefix = if direction == OpenAiToClaude {
            frame(&json!({"type":"message_start","message":{"id":"msg_fixture"}}))
        } else {
            frame(&json!({"type":"response.created","response":{"id":"resp_fixture"}}))
        };
        for input in [
            String::new(),
            "data: [DONE]\n\n".to_string(),
            prefix.clone(),
            prefix.clone() + "data: []\n\n",
            prefix.clone() + "data: {不可外泄}\n\n",
            prefix.clone() + &frame(&error) + &frame(&json!({"type":"response.completed"})),
        ] {
            let events = translate(direction, input.as_bytes(), 31, true);
            assert_eq!(events.last().unwrap()["type"], fail);
            assert_eq!(events.iter().filter(|e| e["type"] == fail).count(), 1);
            assert!(!events.iter().any(|e| e["type"] == success));
            assert!(!json!(events).to_string().contains("不可外泄"));
        }
        let events = translate(direction, b"data: {\"invalid\":\"\xff\"}\n\n", 1, true);
        assert_eq!(events.last().unwrap()["type"], fail);
    }
    for bad in [
        json!({"type":"message_start","message":1}),
        json!({"type":"content_block_start","content_block":false}),
    ] {
        assert_eq!(
            translate(OpenAiToClaude, frame(&bad).as_bytes(), 1, true)
                .last()
                .unwrap()["type"],
            "response.failed"
        );
    }
    let failed = frame(
        &json!({"type":"response.failed","response":{"status":"failed","error":{"message":"不可外泄"}}}),
    );
    let events = translate(ClaudeToOpenAi, failed.as_bytes(), 1, true);
    assert_eq!(kinds(&events), ["error"]);
    assert_eq!(events[0]["error"]["type"], "api_error");
    assert!(!json!(events).to_string().contains("不可外泄"));
}

#[test]
fn duplicate_block_index_fails_once_and_preserves_earlier_deltas() {
    let block = json!({"type":"content_block_start","index":0,"content_block":{"type":"text","text":"已交付"}});
    let input = wire(&[block.clone(), block, json!({"type":"message_stop"})]);
    let events = translate(OpenAiToClaude, input.as_bytes(), input.len(), true);
    assert_eq!(events.last().unwrap()["type"], "response.failed");
    assert_eq!(events.iter().filter(|e| e["delta"] == "已交付").count(), 1);
    assert!(!events.iter().any(|e| e["type"] == "response.completed"));
}

#[test]
fn first_terminal_event_ends_even_with_trailing_garbage_in_same_chunk() {
    let input = concat!(
        "event: response.incomplete\ndata: {\"response\":{\"output_text\":\"末尾\"}}\n\n",
        "data: [DONE]\n\ndata: {损坏}\n\ndata: {\"type\":\"response.failed\"}\n\n"
    );
    let events = translate(ClaudeToOpenAi, input.as_bytes(), input.len(), false);
    assert_eq!(
        kinds(&events),
        [
            "message_start",
            "content_block_start",
            "content_block_delta",
            "content_block_stop",
            "message_delta",
            "message_stop"
        ]
    );
    assert_eq!(events[4]["delta"]["stop_reason"], "max_tokens");
}

#[test]
fn event_size_limit_resets_between_frames_but_not_chunks() {
    let mut translator = Translator::new(ClaudeToOpenAi, "模型");
    let line = format!(":{}\n", "x".repeat(1024 * 1024));
    for _ in 0..17 {
        assert!(translator.push(line.as_bytes()).unwrap().is_empty());
        assert!(translator.push(b"\n").unwrap().is_empty());
    }
    assert!(!translator.is_finished());
    for _ in 0..15 {
        assert!(translator.push(line.as_bytes()).unwrap().is_empty());
    }
    assert_eq!(
        kinds(&decode(&translator.push(line.as_bytes()).unwrap())),
        ["error"]
    );
    assert!(translator.is_failed());
    assert!(translator.finish().unwrap().is_empty());
}
