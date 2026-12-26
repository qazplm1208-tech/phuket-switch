use super::{Direction, arguments, records, take, tool_input};
use crate::{Error, Result};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::borrow::Cow;

/// 调用前由代理把目标模型写入 body.model。
pub fn request(direction: Direction, body: Value) -> Result<Value> {
    request_with_session(direction, body, None)
}

/// 代理已从请求头提取会话标识时使用；不接收整组 HTTP 头，也不透传未知字段。
pub fn request_with_session(
    direction: Direction,
    mut body: Value,
    header_session: Option<&str>,
) -> Result<Value> {
    if !body.is_object() {
        return Err(Error::bad("跨协议请求体必须是 JSON 对象。"));
    }
    let mut out = json!({
        "model": body["model"].as_str().unwrap_or_default(),
        "stream": body["stream"].as_bool().unwrap_or(false),
    });
    for field in ["temperature", "top_p"] {
        if !body[field].is_null() {
            out[field] = take(&mut body, field);
        }
    }
    let session = header_session.map(trim).filter(|s| !s.is_empty());
    match direction {
        Direction::OpenAiToClaude => to_claude(body, session, &mut out)?,
        Direction::ClaudeToOpenAi => to_openai(body, session, &mut out),
    }
    Ok(out)
}

fn text(value: &Value) -> Cow<'_, str> {
    if let Some(s) = value.as_str() {
        return Cow::Borrowed(s);
    }
    Cow::Owned(
        records(value)
            .filter_map(|b| b["text"].as_str())
            .collect::<Vec<_>>()
            .join("\n"),
    )
}

// 旧版按 JavaScript 的 UTF-16 码元截断。边界落在代理对中间时，散列输入是替代字符。
fn trim(s: &str) -> &str {
    s.trim_matches(|c: char| c == '\u{feff}' || (c.is_whitespace() && c != '\u{85}'))
}

fn prefix(s: &str, limit: usize) -> String {
    char::decode_utf16(trim(s).encode_utf16().take(limit))
        .map(|v| v.unwrap_or(char::REPLACEMENT_CHARACTER))
        .collect()
}

fn short_key(hash: Sha256) -> String {
    format!("ps_{}", hex::encode(&hash.finalize()[..16]))
}

/// 同一会话的后续轮次不改变缓存键。与旧客户端共用前缀长度、分隔符和散列格式。
pub fn derive_conversation_cache_key(system: &str, items: &Value) -> Option<String> {
    let system = prefix(system, 2048);
    let first = if let Some(s) = items.as_str() {
        prefix(s, 1024)
    } else {
        records(items)
            .filter(|m| m["role"] == "user")
            .map(|m| prefix(&text(&m["content"]), 1024))
            .find(|s| !s.is_empty())
            .unwrap_or_default()
    };
    if system.is_empty() && first.is_empty() {
        return None;
    }
    Some(short_key(
        Sha256::new()
            .chain_update(system)
            .chain_update([0])
            .chain_update(first),
    ))
}

fn claude_session(body: &Value, header: Option<&str>, system: &str) -> Option<String> {
    if let Some(s) = header {
        return Some(s.to_owned());
    }
    let user = trim(body["metadata"]["user_id"].as_str().unwrap_or_default());
    if user.is_empty() {
        return derive_conversation_cache_key(system, &body["messages"]);
    }
    if let Some((left, suffix)) = user.rsplit_once('_')
        && left
            .rsplit('_')
            .next()
            .is_some_and(|s| s.eq_ignore_ascii_case("session"))
        && (8..=128).contains(&suffix.len())
        && suffix
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-')
    {
        return Some(suffix.to_owned());
    }
    Some(if user.encode_utf16().count() > 128 {
        short_key(Sha256::new().chain_update(user))
    } else {
        user.to_owned()
    })
}

fn objects(value: Value) -> impl Iterator<Item = Value> {
    let values = match value {
        Value::Array(values) => values,
        _ => Vec::new(),
    };
    values.into_iter().filter(Value::is_object)
}

fn blocks(content: Value) -> impl Iterator<Item = Value> {
    match content {
        Value::String(_) => {
            let mut block = json!({"type":"text"});
            block["text"] = content;
            objects(Value::Array(vec![block]))
        }
        _ => objects(content),
    }
}

fn tool_output(value: Value) -> Value {
    match value {
        Value::String(_) => value,
        Value::Array(ref items) if items.iter().all(|b| b["type"] == "text") => {
            Value::String(text(&value).into_owned())
        }
        Value::Null => Value::String("\"\"".into()),
        other => Value::String(other.to_string()),
    }
}

fn image_url(mut source: Value) -> Option<Value> {
    match source["type"].as_str()? {
        "base64" => Some(Value::String(format!(
            "data:{};base64,{}",
            source["media_type"].as_str()?,
            source["data"].as_str()?
        ))),
        "url" if source["url"].as_str().is_some_and(|s| !s.is_empty()) => {
            Some(take(&mut source, "url"))
        }
        _ => None,
    }
}

fn image_source(url: String) -> Value {
    // 只识别完整的 data:<类型>;base64, 前缀，普通网址不做解码或网络访问。
    if url
        .get(..5)
        .is_some_and(|s| s.eq_ignore_ascii_case("data:"))
        && let Some((mime, data)) = url[5..].split_once(';')
        && !mime.is_empty()
        && !mime.contains(',')
        && data
            .get(..7)
            .is_some_and(|s| s.eq_ignore_ascii_case("base64,"))
    {
        return json!({"type":"base64","media_type":mime,"data":&data[7..]});
    }
    let mut source = json!({"type":"url"});
    source["url"] = Value::String(url);
    source
}

fn flush_message(input: &mut Vec<Value>, role: &str, content: &mut Vec<Value>) {
    if !content.is_empty() {
        let mut message = json!({"type":"message","role":role});
        message["content"] = Value::Array(std::mem::take(content));
        input.push(message);
    }
}

fn to_openai(mut body: Value, header: Option<&str>, out: &mut Value) {
    let system = text(&body["system"]);
    if let Some(key) = claude_session(&body, header, &system) {
        out["prompt_cache_key"] = Value::String(key);
    }
    if !body["system"].is_null() {
        out["instructions"] = Value::String(system.into_owned());
    }
    out["store"] = Value::Bool(false);
    if !body["max_tokens"].is_null() {
        out["max_output_tokens"] = take(&mut body, "max_tokens");
    }

    let mut input = Vec::new();
    for mut message in objects(take(&mut body, "messages")) {
        let role = match message["role"].as_str() {
            Some("assistant") => "assistant",
            Some("user") => "user",
            _ => continue,
        };
        let mut content = Vec::new();
        for mut block in blocks(take(&mut message, "content")) {
            match (role, block["type"].as_str()) {
                (_, Some("text")) => {
                    let kind = if role == "assistant" {
                        "output_text"
                    } else {
                        "input_text"
                    };
                    let mut part = json!({"type":kind});
                    part["text"] = take(&mut block, "text");
                    content.push(part);
                }
                ("user", Some("image")) => {
                    if let Some(url) = image_url(take(&mut block, "source")) {
                        let mut part = json!({"type":"input_image"});
                        part["image_url"] = url;
                        content.push(part);
                    }
                }
                ("user", Some("tool_result")) => {
                    flush_message(&mut input, role, &mut content);
                    let mut item =
                        json!({"type":"function_call_output","call_id":block["tool_use_id"]});
                    item["output"] = tool_output(take(&mut block, "content"));
                    input.push(item);
                }
                ("assistant", Some("tool_use")) => {
                    flush_message(&mut input, role, &mut content);
                    let mut item =
                        json!({"type":"function_call","call_id":block["id"],"name":block["name"]});
                    item["arguments"] = Value::String(arguments(&block["input"]));
                    input.push(item);
                }
                // 已签名的思考块不能作为普通消息重放到另一家上游。
                _ => {}
            }
        }
        flush_message(&mut input, role, &mut content);
    }
    out["input"] = Value::Array(input);

    let mut tools = Vec::new();
    for mut tool in objects(take(&mut body, "tools")) {
        if !tool["name"].is_string() || tool["input_schema"].is_null() {
            continue;
        }
        let mut def = json!({"type":"function","name":tool["name"]});
        if tool.get("description").is_some() {
            def["description"] = take(&mut tool, "description");
        }
        def["parameters"] = take(&mut tool, "input_schema");
        tools.push(def);
    }
    if !tools.is_empty() {
        out["tools"] = Value::Array(tools);
    }
    let choice = &body["tool_choice"];
    match choice.as_str().or_else(|| choice["type"].as_str()) {
        Some("tool") => out["tool_choice"] = json!({"type":"function","name":choice["name"]}),
        Some("any") => out["tool_choice"] = json!("required"),
        Some(mode @ ("auto" | "none")) => out["tool_choice"] = json!(mode),
        _ => {}
    }
    if let Some(disable) = choice["disable_parallel_tool_use"].as_bool() {
        out["parallel_tool_calls"] = Value::Bool(!disable);
    }
}

fn message_blocks(content: Value) -> Vec<Value> {
    let mut result = Vec::new();
    for mut part in blocks(content) {
        match part["type"].as_str() {
            Some("text" | "input_text" | "output_text")
                if part["text"].as_str().is_some_and(|s| !s.is_empty()) =>
            {
                let mut block = json!({"type":"text"});
                block["text"] = take(&mut part, "text");
                result.push(block);
            }
            Some("input_image") => {
                if let Value::String(url) = take(&mut part, "image_url") {
                    let mut block = json!({"type":"image"});
                    block["source"] = image_source(url);
                    result.push(block);
                }
            }
            _ => {}
        }
    }
    result
}

fn append_turn(messages: &mut Vec<Value>, role: &str, mut blocks: Vec<Value>) {
    if blocks.is_empty() {
        return;
    }
    if let Some(last) = messages.last_mut()
        && last["role"] == role
        && let Some(content) = last["content"].as_array_mut()
    {
        content.append(&mut blocks);
    } else {
        let mut message = json!({"role":role});
        message["content"] = Value::Array(blocks);
        messages.push(message);
    }
}

fn cache_last(items: &mut [Value]) {
    if let Some(last) = items.last_mut() {
        last["cache_control"] = json!({"type":"ephemeral"});
    }
}

fn to_claude(mut body: Value, header: Option<&str>, out: &mut Value) -> Result<()> {
    let mut system = Vec::new();
    let instructions = text(&body["instructions"]);
    if !instructions.is_empty() {
        system.push(instructions.into_owned());
    }
    let mut messages = Vec::new();
    let input = take(&mut body, "input");
    if input.is_string() {
        append_turn(&mut messages, "user", message_blocks(input));
    } else {
        for mut item in objects(input) {
            if matches!(item["role"].as_str(), Some("developer" | "system")) {
                let s = text(&item["content"]);
                if !s.is_empty() {
                    system.push(s.into_owned());
                }
            } else if item["type"] == "function_call" {
                let mut block = json!({"type":"tool_use","id":item["call_id"],"name":item["name"]});
                block["input"] = tool_input(take(&mut item, "arguments"), true)?;
                append_turn(&mut messages, "assistant", vec![block]);
            } else if item["type"] == "function_call_output" {
                let mut block = json!({"type":"tool_result","tool_use_id":item["call_id"]});
                let output = take(&mut item, "output");
                block["content"] = if records(&output).any(|p| match p["type"].as_str() {
                    Some("input_image") => p["image_url"].is_string(),
                    Some("text" | "input_text" | "output_text") => {
                        p["text"].as_str().is_some_and(|s| !s.is_empty())
                    }
                    _ => false,
                }) {
                    Value::Array(message_blocks(output))
                } else {
                    tool_output(output)
                };
                append_turn(&mut messages, "user", vec![block]);
            } else {
                let content = take(&mut item, "content");
                if let Some(role @ ("assistant" | "user")) = item["role"].as_str() {
                    append_turn(&mut messages, role, message_blocks(content));
                }
            }
        }
    }
    // 同角色合并后，工具结果必须排在这一轮其他内容之前，工具之间的顺序保持不变。
    for message in &mut messages {
        if message["role"] == "user"
            && let Some(content) = message["content"].as_array_mut()
        {
            content.sort_by_key(|block| block["type"] != "tool_result");
        }
    }
    if let Some(last) = messages
        .last_mut()
        .and_then(|m| m["content"].as_array_mut())
    {
        cache_last(last);
    }
    out["messages"] = Value::Array(messages);
    out["max_tokens"] = if body["max_output_tokens"].is_null() {
        json!(8192)
    } else {
        take(&mut body, "max_output_tokens")
    };
    if !system.is_empty() {
        out["system"] = json!([{"type":"text","text":system.join("\n\n"),"cache_control":{"type":"ephemeral"}}]);
    }
    if let Some(s) = body["prompt_cache_key"]
        .as_str()
        .map(trim)
        .filter(|s| !s.is_empty())
        .or(header)
    {
        out["metadata"] = json!({"user_id":s});
    }
    let mut tools = Vec::new();
    for mut tool in objects(take(&mut body, "tools")) {
        if tool["type"] != "function" || tool["name"].as_str().is_none_or(str::is_empty) {
            continue;
        }
        let mut def = json!({"name":tool["name"]});
        if tool.get("description").is_some() {
            def["description"] = take(&mut tool, "description");
        }
        def["input_schema"] = if tool["parameters"].is_null() {
            json!({"type":"object","properties":{}})
        } else {
            take(&mut tool, "parameters")
        };
        tools.push(def);
    }
    if !tools.is_empty() {
        cache_last(&mut tools);
        let choice = &body["tool_choice"];
        match choice.as_str() {
            Some(mode @ ("auto" | "none")) => out["tool_choice"] = json!({"type":mode}),
            Some("required") => out["tool_choice"] = json!({"type":"any"}),
            _ if choice["type"] == "function"
                && tools.iter().any(|t| t["name"] == choice["name"]) =>
            {
                out["tool_choice"] = json!({"type":"tool","name":choice["name"]});
            }
            _ => {}
        }
        if body["parallel_tool_calls"] == false && out["tool_choice"]["type"] != "none" {
            if out["tool_choice"].is_null() {
                out["tool_choice"] = json!({"type":"auto"});
            }
            out["tool_choice"]["disable_parallel_tool_use"] = json!(true);
        }
        out["tools"] = Value::Array(tools);
    }
    Ok(())
}
