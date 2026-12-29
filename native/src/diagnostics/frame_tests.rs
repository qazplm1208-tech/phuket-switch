//! 检测链路只用合成收据；不运行真实代理，不访问外部服务。
use super::*;
use crate::diagnostics::{
    measure::{self, Job, Post},
    tests::{Memory, stream},
};
use std::time::Duration;

fn counted() -> Value {
    json!({"input_tokens":2048,"output_tokens":12,
        "input_tokens_details":{"cached_tokens":1536},"output_tokens_details":{"reasoning_tokens":1}})
}

fn streamed(raw: &[u8], size: usize, limit: usize) -> Metrics {
    let mut decoder = Stream::default();
    let mut stats = Metrics::new(limit);
    for part in raw.chunks(size) {
        decoder.push(part, &mut stats, 71);
    }
    decoder.finish(&mut stats, 71);
    stats
}

fn snapshot(raw: &[u8], size: usize, limit: usize) -> Metrics {
    let mut stats = Metrics::new(limit);
    let mut parser = stats.json();
    for part in raw.chunks(size) {
        parser.push(part);
    }
    stats.snapshot(parser.finish(), 71);
    stats
}

#[test]
fn large_completion_requires_closed_json_not_type_order_or_line_ending() {
    let text = "甲🙂\n\"".repeat(35000);
    let response = json!({"status":"completed","output_text":text,"usage":counted()});
    let encoded = response.to_string();
    let packets = [
        format!("data: {{\"response\":{encoded},\"type\":\"response.completed\"}}"),
        format!("data: {{\"type\":\"response.completed\",\"response\":{encoded}}}\n\n"),
        format!(
            "\u{feff}: 心跳\r\nevent: response.completed\r\ndata: {{\r\ndata: \"response\": {encoded}\r\ndata: }}\r"
        ),
    ];
    for packet in packets {
        for size in [1, 7, 4093, 16384, packet.len()] {
            let stats = streamed(packet.as_bytes(), size, 7);
            assert!(stats.terminal && stats.failure.is_none());
            assert_eq!(stats.first, Some(71));
            assert_eq!(stats.text, "甲🙂\n\"甲");
            assert_eq!(
                (stats.input(), stats.output, stats.cache_pct()),
                (Some(2048), Some(12), Some(75.0))
            );
        }
    }
}

#[test]
fn no_oversized_or_invalid_frame_can_forge_success_or_a_receipt() {
    let pad = "x".repeat(MAX_EVENT + 9);
    let opening = format!(
        "{{\"type\":\"response.completed\",\"response\":{{\"usage\":{},\"output_text\":\"{pad}",
        counted()
    );
    for tail in [
        "",
        "\"}",
        "\"}} invalid",
        "\\q\"}}",
        "\\uD800\"}}",
        "\"}}\u{000b}",
    ] {
        let raw = format!("{opening}{tail}");
        let stats = snapshot(raw.as_bytes(), 4093, 64);
        assert!(stats.failure.is_some() && stats.first.is_none() && stats.input().is_none());
        let packet = format!("event: response.completed\ndata: {raw}\n\ndata: [DONE]\n\n");
        let stats = streamed(packet.as_bytes(), 37, 64);
        assert!(stats.failure.is_some() && !stats.terminal);
        assert!(stats.first.is_none() && stats.input().is_none() && stats.text.is_empty());
    }
    let mut malformed = opening.into_bytes();
    malformed.extend_from_slice(b"\xff\"}}");
    assert!(snapshot(&malformed, 1, 32).failure.is_some());
}

#[test]
fn utf16_preview_keeps_pairs_across_segment_boundaries_and_does_not_duplicate_snapshots() {
    let raw = format!(
        r#"{{"output_text":"{}\uD83D\uDE00后","padding":"{}","usage":{}}}"#,
        "a".repeat(1022),
        "无".repeat(100000),
        counted()
    );
    let exact = snapshot(raw.as_bytes(), 7, 1024);
    assert_eq!(exact.text, format!("{}😀", "a".repeat(1022)));
    assert_eq!(snapshot(raw.as_bytes(), 1, 1023).text, "a".repeat(1022));
    let mut parser = Stream::default();
    let mut stats = Metrics::new(3);
    for (at, item) in [
        (
            9,
            json!({"type":"response.reasoning_summary_text.delta","delta":"思"}),
        ),
        (
            32,
            json!({"type":"response.output_text.delta","delta":"正文"}),
        ),
        (
            132,
            json!({"type":"response.output_text.delta","delta":"回".repeat(100000)}),
        ),
        (
            299,
            json!({"response":{"output_text":"全".repeat(100000),"usage":counted()},"type":"response.completed"}),
        ),
    ] {
        parser.push(format!("data: {item}\n\n").as_bytes(), &mut stats, at);
    }
    parser.finish(&mut stats, 350);
    assert_eq!(stats.first, Some(9));
    assert_eq!(stats.text, "思正文");
    assert_eq!(stats.decode_rate(), Some(100.0));
    assert!(stats.failure.is_none() && stats.terminal);
}

#[test]
fn large_snapshot_is_bounded_but_preserves_order_and_never_invents_usage() {
    let raw=json!({"metadata":{"type":"response.failed","usage":counted(),"padding":"a".repeat(1024*1024)},
        "status":"completed","output":[{"content":[{"text":"甲"},{"text":"乙"}]},{"content":[{"text":"丙"}]}]}).to_string();
    let stats = snapshot(raw.as_bytes(), 4093, 32);
    assert_eq!(stats.text, "甲乙丙");
    assert_eq!(stats.first, Some(71));
    assert!(stats.input().is_none() && stats.output.is_none() && stats.cache_pct().is_none());
    assert!(stats.failure.is_none());
}

#[tokio::test]
async fn explicit_error_or_missing_terminal_never_replays_on_any_diagnostic_entry() {
    let delta =
        "data: {\"type\":\"response.output_text.delta\",\"delta\":\"完成 response.completed\"}\n\n";
    let bad = format!(
        "event: response.completed\ndata: {{\"type\":\"response.completed\",\"padding\":\"{}\"}} trailing\n\n",
        "x".repeat(MAX_EVENT + 1)
    );
    for suffix in [
        "",
        "data: [DONE]\n\n",
        &bad,
        "data: {\"type\":\"response.incomplete\"}\n\n",
        "data: {\"type\":\"response.completed\",\"response\":{\"status\":\"in_progress\"}}\n\n",
        "data: {\"type\":\"response.completed\",\"response\":{\"error\":{\"code\":\"rate_limit_exceeded\"}}}\n\n",
        "event: error\ndata: {\"type\":\"response.completed\"}\n\n",
        "data: {\"type\":\"response.completed\"}\n\ndata: {\"坏\":]}\n\n",
        "data: {\"type\":\"response.failed\"}\n\ndata: [DONE]\n\n",
    ] {
        for job in [Job::Chat, Job::Connection, Job::Compare] {
            let sender = Memory::new([stream(&format!("{delta}{suffix}"))]);
            let mut post = Post::new(
                url::Url::parse("http://127.0.0.1:1/v1/responses").unwrap(),
                "mock",
                json!({}),
            );
            post.fallback = Some("alternate".to_owned());
            let result = measure::run(&sender, post, job, Duration::from_secs(2)).await;
            assert!(result.stats.failure.is_some());
            assert!(result.stats.first.is_some());
            assert_eq!(sender.calls.lock().len(), 1);
        }
    }
}

#[test]
fn compatible_terminal_and_business_failure_survive_projection() {
    for packet in [
        "data: {\"choices\":[{\"delta\":{\"content\":\"答\"}}]}\n\ndata: [DONE]",
        "event: content_block_delta\ndata: {\"delta\":{\"text\":\"答\"}}\n\nevent: message_stop\ndata: {}",
        "data: {\"candidates\":[{\"content\":{\"parts\":[{\"text\":\"答\"}]},\"finishReason\":\"STOP\"}]}",
    ] {
        let state = streamed(packet.as_bytes(), 1, 128);
        assert!(state.terminal && state.failure.is_none());
        assert_eq!(state.text, "答");
    }
    for error in [
        json!({"error":"拒".repeat(100000)}),
        json!({"response":{"success":false}}),
        json!({"status_code":429}),
        json!({"choices":[{"finish_reason":"length"}]}),
        json!({"candidates":[{"finishReason":"MAX_TOKENS"}]}),
    ] {
        let mut item = error;
        item["padding"] = json!("x".repeat(MAX_EVENT + 1));
        item["output_text"] = json!("表面正常");
        assert!(
            snapshot(item.to_string().as_bytes(), 4093, 64)
                .failure
                .is_some()
        );
    }
}
