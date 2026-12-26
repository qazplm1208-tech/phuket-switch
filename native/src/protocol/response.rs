use super::{Direction, arguments, records, take, tool_input};
use crate::{Error, Result, id};
use serde_json::{Value, json};
use std::time::{SystemTime, UNIX_EPOCH};

/// 把上游响应还原为客户端原协议；model 是客户端请求的别名，不是路由后的模型。
pub fn response(direction: Direction, body: Value, model: &str) -> Result<Value> {
    if !body.is_object()
        || body["status"] == "failed"
        || body["type"] == "error"
        || body["error"].is_object()
    {
        return Err(Error::upstream("上游返回了无效的模型响应。"));
    }
    match direction {
        Direction::OpenAiToClaude => to_openai(body, model),
        Direction::ClaudeToOpenAi => to_claude(body, model),
    }
}

fn wire_id(prefix: &str, source: Option<&str>) -> String {
    match source.filter(|s| !s.is_empty()) {
        Some(s) if s.strip_prefix(prefix).is_some_and(|v| v.starts_with('_')) => s.to_owned(),
        Some(s) => format!("{prefix}_{s}"),
        None => format!("{prefix}_{}", id()),
    }
}

/// Messages 的输入、缓存读取和缓存写入分别计数；增量帧可能只更新输出计数。
#[derive(Default)]
pub(super) struct Usage {
    input: u64,
    read: u64,
    write: u64,
    output: u64,
}

impl Usage {
    pub(super) fn update(&mut self, usage: &Value) {
        for (field, current) in [
            ("input_tokens", &mut self.input),
            ("cache_read_input_tokens", &mut self.read),
            ("cache_creation_input_tokens", &mut self.write),
            ("output_tokens", &mut self.output),
        ] {
            if let Some(n) = usage[field].as_u64() {
                *current = n;
            }
        }
    }

    pub(super) fn message(&self) -> Value {
        // Responses 的 input_tokens 已包含缓存，不重复加算。
        json!({"input_tokens":self.input,"output_tokens":self.output})
    }

    fn responses(&self) -> Value {
        let input = self
            .input
            .saturating_add(self.read)
            .saturating_add(self.write);
        json!({
            "input_tokens":input, "input_tokens_details":{"cached_tokens":self.read},
            "output_tokens":self.output, "output_tokens_details":{"reasoning_tokens":0},
            "total_tokens":input.saturating_add(self.output),
        })
    }
}

pub(super) fn stop_reason(has_tool: bool, incomplete: bool) -> &'static str {
    if has_tool {
        "tool_use"
    } else if incomplete {
        "max_tokens"
    } else {
        "end_turn"
    }
}

pub(super) fn message_shell(model: &str, source: Option<&str>, usage: &Usage) -> Value {
    json!({
        "id":wire_id("msg", source), "type":"message", "role":"assistant", "model":model,
        "content":[], "stop_reason":null, "stop_sequence":null, "usage":usage.message(),
    })
}

fn to_claude(mut body: Value, model: &str) -> Result<Value> {
    if !body["output"].is_array() && !body["output_text"].is_string() {
        return Err(Error::upstream("上游 Responses 响应缺少输出。"));
    }
    let mut usage = Usage::default();
    usage.update(&body["usage"]);
    let mut message = message_shell(model, body["id"].as_str(), &usage);
    let mut content = Vec::new();
    if let Some(output) = body["output"].as_array_mut() {
        for item in output {
            match item["type"].as_str() {
                Some("message") => {
                    for part in records(&item["content"]) {
                        if matches!(part["type"].as_str(), Some("output_text" | "refusal")) {
                            let text = part["text"]
                                .as_str()
                                .or_else(|| part["refusal"].as_str())
                                .unwrap_or_default();
                            content.push(json!({"type":"text","text":text}));
                        }
                    }
                }
                Some("output_text") => content.push(json!({"type":"text","text":item["text"]})),
                Some("function_call") => {
                    let call_id = item["call_id"].as_str().or_else(|| item["id"].as_str());
                    let mut tool = json!({"type":"tool_use","id":call_id,"name":item["name"]});
                    tool["input"] = tool_input(take(item, "arguments"), false)?;
                    content.push(tool);
                }
                Some("reasoning") => {
                    for summary in records(&item["summary"]) {
                        content.push(
                            json!({"type":"thinking","thinking":summary["text"],"signature":""}),
                        );
                    }
                }
                _ => {}
            }
        }
    }
    if content.is_empty() && body["output_text"].as_str().is_some_and(|s| !s.is_empty()) {
        content.push(json!({"type":"text","text":body["output_text"]}));
    }
    let has_tool = content.iter().any(|b| b["type"] == "tool_use");
    message["stop_reason"] = json!(stop_reason(has_tool, body["status"] == "incomplete"));
    message["content"] = Value::Array(content);
    Ok(message)
}

pub(super) fn response_shell(model: &str, source: Option<&str>) -> Value {
    let created = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    json!({
        "id":wire_id("resp", source), "object":"response", "created_at":created,
        "status":"in_progress", "model":model, "error":null, "incomplete_details":null,
        "output":[], "output_text":"", "usage":null,
    })
}

pub(super) fn output_text(text: String) -> Value {
    let mut part = json!({"type":"output_text","annotations":[]});
    part["text"] = Value::String(text);
    part
}

pub(super) fn summary_text(text: String) -> Value {
    let mut part = json!({"type":"summary_text"});
    part["text"] = Value::String(text);
    part
}

/// 流式与非流式共用同一份项目骨架、标识和终态，避免工具序号与最终快照不一致。
pub(super) fn open_item(block: &mut Value, item_id: &str) -> Option<(Value, String)> {
    let (item, field) = match block["type"].as_str()? {
        "text" => (
            json!({
                "id":wire_id("msg", Some(item_id)), "type":"message", "role":"assistant",
                "status":"in_progress", "content":[],
            }),
            "text",
        ),
        "thinking" => (
            json!({
                "id":wire_id("rs", Some(item_id)), "type":"reasoning", "summary":[],
            }),
            "thinking",
        ),
        "tool_use" => {
            let item = json!({
                "id":wire_id("fc", Some(item_id)), "type":"function_call", "status":"in_progress",
                "call_id":block["id"], "name":block["name"], "arguments":"",
            });
            // 流中空对象是占位符；实际参数随后从 input_json_delta 到达。
            let initial = if block["input"].as_object().is_some_and(|v| !v.is_empty()) {
                arguments(&block["input"])
            } else {
                String::new()
            };
            return Some((item, initial));
        }
        _ => return None,
    };
    let initial = match take(block, field) {
        Value::String(s) => s,
        _ => String::new(),
    };
    Some((item, initial))
}

pub(super) fn close_item(item: &mut Value, value: String) {
    match item["type"].as_str() {
        Some("message") => item["content"] = Value::Array(vec![output_text(value)]),
        Some("reasoning") => item["summary"] = Value::Array(vec![summary_text(value)]),
        Some("function_call") => {
            item["arguments"] = Value::String(if value.is_empty() { "{}".into() } else { value });
        }
        _ => {}
    }
    if item.get("status").is_some() {
        item["status"] = json!("completed");
    }
}

pub(super) fn incomplete(reason: &Value) -> bool {
    matches!(
        reason.as_str(),
        Some("max_tokens" | "model_context_window_exceeded")
    )
}

pub(super) fn finish_response(
    mut shell: Value,
    output: Vec<Value>,
    usage: &Usage,
    short: bool,
) -> Value {
    let mut combined = String::new();
    for part in output.iter().flat_map(|item| records(&item["content"])) {
        if let Some(text) = part["text"].as_str() {
            combined.push_str(text);
        }
    }
    shell["status"] = json!(if short { "incomplete" } else { "completed" });
    if short {
        shell["incomplete_details"] = json!({"reason":"max_output_tokens"});
    }
    shell["output"] = Value::Array(output);
    shell["output_text"] = Value::String(combined);
    shell["usage"] = usage.responses();
    shell
}

fn to_openai(mut body: Value, model: &str) -> Result<Value> {
    let mut usage = Usage::default();
    usage.update(&body["usage"]);
    let shell = response_shell(model, body["id"].as_str());
    let id = shell["id"].as_str().unwrap_or_default();
    let content = body["content"]
        .as_array_mut()
        .ok_or_else(|| Error::upstream("上游 Messages 响应缺少内容块。"))?;
    let mut output = Vec::new();
    for (index, block) in content.iter_mut().filter(|b| b.is_object()).enumerate() {
        if let Some((mut item, value)) = open_item(block, &format!("{id}_{index}")) {
            close_item(&mut item, value);
            output.push(item);
        }
    }
    Ok(finish_response(
        shell,
        output,
        &usage,
        incomplete(&body["stop_reason"]),
    ))
}
