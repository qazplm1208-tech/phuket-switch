//! OpenAI Responses 与 Claude Messages 的双向协议转换。
//! 只处理协议体；上游模型、速度档位、请求头和重试策略由代理决定。

mod request;
mod response;
mod sse;
mod to_claude;
mod to_openai;

use crate::{Error, Result};
use serde_json::{Value, json};

pub use request::{derive_conversation_cache_key, request, request_with_session};
pub(crate) use response::Usage;
pub use response::response;
pub use sse::Translator;

/// 始终以客户端发出的请求为准。响应和流式事件使用同一个方向，自动反向转换。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Direction {
    OpenAiToClaude,
    ClaudeToOpenAi,
}

fn records(value: &Value) -> impl Iterator<Item = &Value> {
    value
        .as_array()
        .into_iter()
        .flatten()
        .filter(|v| v.is_object())
}

fn take(value: &mut Value, key: &str) -> Value {
    value.get_mut(key).map(Value::take).unwrap_or_default()
}

fn tool_input(value: Value, from_client: bool) -> Result<Value> {
    let parsed = match value {
        Value::Null => Some(json!({})),
        Value::String(s) if s.is_empty() => Some(json!({})),
        Value::String(s) => serde_json::from_str(&s).ok(),
        other => Some(other),
    };
    // 参数中可能包含私有数据，不能把解析器的错误或原文回传给客户端。
    parsed.filter(Value::is_object).ok_or_else(|| {
        if from_client {
            Error::bad("工具参数必须是有效的 JSON 对象。")
        } else {
            Error::upstream("上游返回的工具参数不是有效的 JSON 对象。")
        }
    })
}

fn arguments(input: &Value) -> String {
    if input.is_null() {
        "{}".into()
    } else {
        input.to_string()
    }
}

#[cfg(test)]
mod tests;
