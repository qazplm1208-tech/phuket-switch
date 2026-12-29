//! 只处理已明确拒绝的 HTTP 推理响应。原始重试证据先由 Wire.peek 取得，
//! 不延长预读时间，不把本机替代错误当作上游用量。
use super::{Frame, MAX_BODY, MAX_DIAGNOSTIC, Sse, Trace, Wire, metrics, retry, routing};
use bytes::Bytes;
use metrics::JsonProbe;
use serde_json::Value;
use std::borrow::Cow;
use tokio::time::{Instant, timeout_at};

fn json_body<'a>(all: &[Value], text: &'a str) -> Option<Cow<'a, str>> {
    let mut data = serde_json::from_str::<Value>(text).ok()?;
    // 重复 JSON 键可能让解析后的值不再包含原文中的凭据，不能直接回送原文。
    if metrics::safe_error_value(all, &mut data) || metrics::safe(all, text) != text {
        Some(Cow::Owned(data.to_string()))
    } else {
        Some(Cow::Borrowed(text))
    }
}

fn events<'a>(all: &[Value], text: &'a str) -> Option<Cow<'a, str>> {
    // JSON 必须按整个事件清理，不能在引号、转义、网络分块或多条 data 行之间替换片段。
    let normalized = text
        .trim_start_matches('\u{feff}')
        .replace("\r\n", "\n")
        .replace('\r', "\n");
    let mut result = String::new();
    let mut changed = false;
    let mut seen = false;
    for event in normalized.split("\n\n") {
        let mut data = String::new();
        let mut has_data = false;
        for line in event.lines() {
            if let Some(raw) = line
                .strip_prefix("data:")
                .or_else(|| (line == "data").then_some(""))
            {
                if has_data {
                    data.push('\n');
                }
                has_data = true;
                data.push_str(raw.strip_prefix(' ').unwrap_or(raw));
            } else {
                let clean = metrics::safe(all, line);
                changed |= clean != line;
                result.push_str(&clean);
                result.push('\n');
            }
        }
        if has_data {
            result.push_str("data: ");
            if data.trim() == "[DONE]" {
                result.push_str("[DONE]");
            } else {
                let clean = json_body(all, &data)?;
                seen = true;
                changed |= matches!(clean, Cow::Owned(_));
                // 其他事件若需改写，这里也要保证每行仍以 data: 开头。
                result.push_str(&clean.replace('\n', "\ndata: "));
            }
            result.push('\n');
        }
        result.push('\n');
        if changed && result.len() > MAX_DIAGNOSTIC {
            return None;
        }
    }
    if !seen {
        return None;
    }
    Some(if changed {
        Cow::Owned(result)
    } else {
        Cow::Borrowed(text)
    })
}

fn review<'a>(all: &[Value], content_type: &str, bytes: &'a [u8]) -> Option<Cow<'a, str>> {
    let text = std::str::from_utf8(bytes).ok()?;
    if text
        .chars()
        .any(|c| c.is_control() && !matches!(c, '\r' | '\n' | '\t'))
    {
        return None;
    }
    let mime = content_type.split(';').next()?.trim();
    if mime == "text/event-stream" {
        return events(all, text);
    }
    if mime == "application/json" || mime == "text/json" || mime.ends_with("+json") {
        return json_body(all, text);
    }
    if !matches!(mime, "" | "text/plain") {
        return None;
    }
    if text.trim_start().starts_with(['{', '[']) {
        return json_body(all, text);
    }
    if text
        .lines()
        .any(|line| line.starts_with("data:") || line.starts_with("event:"))
    {
        return events(all, text);
    }
    let cleaned = metrics::safe(all, text);
    Some(if cleaned == text {
        Cow::Borrowed(text)
    } else {
        Cow::Owned(cleaned)
    })
}

pub(super) fn prepare(wire: &mut Wire, all: &[Value]) -> bool {
    if !wire.eof {
        return false;
    }
    if wire.pending.is_empty() {
        return true;
    }
    let joined: Vec<u8>;
    let bytes = if wire.pending.len() == 1 {
        wire.pending.front().unwrap().as_ref()
    } else {
        joined = wire
            .pending
            .iter()
            .flat_map(|b| b.iter().copied())
            .collect();
        &joined
    };
    let Some(clean) = review(all, &wire.content_type, bytes) else {
        return false;
    };
    if clean.len() > MAX_DIAGNOSTIC
        || all.iter().any(|provider| {
            let key = super::s(provider, "apiKey");
            !key.is_empty() && clean.contains(key)
        })
    {
        return false;
    }
    if let Cow::Owned(clean) = clean {
        wire.pending.clear();
        wire.pending.push_back(Bytes::from(clean));
    }
    true
}

// 超限不再允许交付正文或发起重试。此前普通代理仍会在交付时观察超长 JSON
// 末尾的用量；在同一个预读截止点内只保留合法投影，不拼回正文，不续期等待。
async fn observe_large(wire: &mut Wire, trace: &mut Trace, until: Instant) {
    if wire.eof || wire.failure.is_some() || Instant::now() >= until {
        return;
    }
    if !wire.sse && !wire.content_type.contains("json") {
        return;
    }
    let mut budget = MAX_BODY;
    let mut events = Sse::new(MAX_DIAGNOSTIC);
    let mut json = JsonProbe::new(0);
    while Instant::now() < until {
        let Ok(Ok(chunk)) = timeout_at(until, wire.next()).await else {
            return;
        };
        let Some(chunk) = chunk else {
            if wire.sse {
                trace.metrics.frames(events.finish(), trace.elapsed());
            } else if let Some(Frame::Large(v)) = json.finish() {
                trace.observe(&v);
            }
            return;
        };
        let Some(remaining) = budget.checked_sub(chunk.len()) else {
            return;
        };
        budget = remaining;
        for part in chunk.chunks(16 * 1024) {
            if Instant::now() >= until {
                return;
            }
            if wire.sse {
                trace.metrics.frames(events.push(part), trace.elapsed());
                if trace.metrics.failed.is_some() {
                    return;
                }
            } else {
                json.push(part);
            }
        }
    }
}

pub(super) async fn withhold(wire: &mut Wire, all: &[Value], trace: &mut Trace, until: Instant) {
    observe_large(wire, trace, until).await;
    wire.omitted_error = true;
    wire.pending.clear();
    wire.eof = true;
    // 只保留可公开的限流指示和请求编号；本机错误模板会设置正确的内容类型。
    wire.headers.retain(|name, value| {
        let Ok(text) = value.to_str() else {
            return false;
        };
        match name.as_str() {
            "retry-after" => retry::after(text).is_some(),
            "request-id" | "x-request-id" => {
                routing::valid_id(text, 256) && metrics::safe(all, text) == text
            }
            _ => false,
        }
    });
}
