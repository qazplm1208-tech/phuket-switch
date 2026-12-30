//! 只保留最后一次上游尝试中见到的正向事实。与终态、用量累计和重放保护独立。
use super::{Frame, Trace, list, s};
use crate::Error;
use serde_json::Value;

#[derive(Default)]
pub(super) struct Observed {
    output: bool,
    tool: bool,
    usage: bool,
    disconnect: bool,
    completed: bool,
    ambiguous: bool,
    message_started: bool,
    message_ended: bool,
}

fn text(v: &Value) -> bool {
    v.as_str().is_some_and(|t| !t.trim().is_empty())
}
fn named(v: &Value) -> bool {
    text(&v["name"])
}
fn positive(v: &Value) -> bool {
    matches!(v.as_u64(), Some(1..=9_007_199_254_740_991))
}

fn metered(u: &Value) -> bool {
    u.as_object().is_some_and(|m| {
        m.iter().any(|(k, n)| match k.as_str() {
            "input_tokens"
            | "output_tokens"
            | "total_tokens"
            | "prompt_tokens"
            | "completion_tokens"
            | "cache_read_input_tokens"
            | "cache_creation_input_tokens"
            | "prompt_cache_hit_tokens"
            | "promptTokenCount"
            | "candidatesTokenCount"
            | "thoughtsTokenCount"
            | "cachedContentTokenCount"
            | "totalTokenCount" => positive(n),
            "input_tokens_details" | "prompt_tokens_details" => {
                positive(&n["cached_tokens"]) || positive(&n["cache_write_tokens"])
            }
            "output_tokens_details" | "completion_tokens_details" => {
                positive(&n["reasoning_tokens"])
            }
            _ => false,
        })
    })
}

fn assistant(v: &Value) -> bool {
    v.get("role").is_none() || v["role"] == "assistant"
}

fn part(v: &Value) -> bool {
    match s(v, "type") {
        "text" | "output_text" => text(&v["text"]),
        "refusal" => text(&v["refusal"]),
        _ => false,
    }
}
impl Observed {
    fn item(&mut self, item: &Value) {
        match s(item, "type") {
            "message" if item["role"] == "assistant" => {
                self.output |= list(&item["content"]).iter().any(part);
            }
            "function_call" | "custom_tool_call" | "mcp_call" if named(item) => self.tool = true,
            "shell_call" if list(&item["action"]["commands"]).iter().any(text) => self.tool = true,
            "local_shell_call" if list(&item["action"]["command"]).iter().any(text) => {
                self.tool = true
            }
            "apply_patch_call"
                if matches!(
                    s(&item["operation"], "type"),
                    "create_file" | "delete_file" | "update_file"
                ) =>
            {
                self.tool = true
            }
            "web_search_call" | "computer_call" if text(&item["action"]["type"]) => {
                self.tool = true
            }
            "file_search_call" if list(&item["queries"]).iter().any(text) => self.tool = true,
            "code_interpreter_call" if text(&item["code"]) => self.tool = true,
            _ => {}
        }
    }

    fn chat(&mut self, v: &Value) {
        for choice in list(&v["choices"]) {
            for packet in [&choice["delta"], &choice["message"]] {
                if !packet.is_object() || !assistant(packet) {
                    continue;
                }
                self.output |= text(&packet["content"])
                    || text(&packet["refusal"])
                    || list(&packet["content"]).iter().any(part);
                let function = |x: &Value| named(x) || text(&x["arguments"]);
                self.tool |= function(&packet["function_call"])
                    || list(&packet["tool_calls"]).iter().any(|call| {
                        (call.get("type").is_none() || call["type"] == "function")
                            && function(&call["function"])
                    });
            }
        }
        for candidate in list(&v["candidates"]) {
            let content = &candidate["content"];
            if content.get("role").is_some_and(|role| role != "model") {
                continue;
            }
            for p in list(&content["parts"]) {
                if p.get("functionResponse").is_some() || p["thought"] == true {
                    continue;
                }
                self.tool |= named(&p["functionCall"]);
                self.output |= text(&p["text"]);
            }
        }
    }

    fn observe(&mut self, v: &Value, projected: bool) {
        if !v.is_object() {
            self.ambiguous = true;
            return;
        }
        if v.get("role")
            .is_some_and(|r| r != "assistant" && r != "model")
        {
            return;
        }
        let kind = s(v, "type");
        let response = &v["response"];
        if self.completed || !v["error"].is_null() || !response["error"].is_null() {
            self.ambiguous = true;
        }
        match kind {
            "response.completed" => {
                // 不采用处理链推断的终态；[DONE]、单项完成和孤立状态均不足以证明成功。
                if response["status"] == "completed"
                    && response["incomplete_details"].is_null()
                    && response.get("output").is_none_or(Value::is_array)
                    && response["success"] != false
                    && response["ok"] != false
                    && (v["status"].is_null() || v["status"] == "completed")
                {
                    self.completed = true;
                    self.output |= text(&response["output_text"]);
                    for item in list(&response["output"]) {
                        self.item(item);
                    }
                } else {
                    self.ambiguous = true;
                }
            }
            "response.failed"
            | "error"
            | "response.cancelled"
            | "response.canceled"
            | "response.incomplete" => self.ambiguous = true,
            "response.created" | "response.in_progress" | "response.queued" => {
                if !response["output"].is_null() {
                    for item in list(&response["output"]) {
                        self.item(item);
                    }
                }
            }
            "response.output_text.delta" | "response.refusal.delta" => {
                self.output |= text(&v["delta"])
            }
            "response.output_text.done" => self.output |= text(&v["text"]),
            "response.refusal.done" => self.output |= text(&v["refusal"]),
            "response.content_part.added" | "response.content_part.done" => {
                self.output |= part(&v["part"])
            }
            "response.output_item.added" | "response.output_item.done" => self.item(&v["item"]),
            // 仅匹配请求方向的精确事件，不从任意后缀、参数内容、结果或工具声明推断。
            "response.code_interpreter_call_code.delta"
            | "response.function_call_arguments.delta"
            | "response.mcp_call_arguments.delta"
            | "response.custom_tool_call_input.delta" => self.tool |= text(&v["delta"]),
            "response.function_call_arguments.done" | "response.mcp_call_arguments.done" => {
                self.tool |= text(&v["arguments"])
            }
            "response.code_interpreter_call_code.done" => self.tool |= text(&v["code"]),
            "response.custom_tool_call_input.done" => self.tool |= text(&v["input"]),
            "message_start" => {
                self.message_started = v["message"]["role"] == "assistant";
                if self.message_started {
                    self.usage |= metered(&v["message"]["usage"]);
                }
            }
            "content_block_start" => {
                let block = &v["content_block"];
                self.output |= part(block);
                self.tool |=
                    matches!(s(block, "type"), "tool_use" | "server_tool_use") && named(block);
            }
            "content_block_delta" => {
                self.output |= v["delta"]["type"] == "text_delta" && text(&v["delta"]["text"]);
            }
            "message_delta" => {
                if let Some(reason) = v["delta"]["stop_reason"].as_str() {
                    self.message_ended =
                        matches!(reason, "end_turn" | "tool_use" | "stop_sequence");
                }
            }
            "message_stop" if self.message_started && self.message_ended => self.completed = true,
            "" if v.get("type").is_none()
                && (v["choices"].is_array()
                    || v["candidates"].is_array()
                    || v["usage"].is_object()
                    || v["usageMetadata"].is_object()) =>
            {
                // 大帧投影可能已丢失角色或思考标记，不凭残缺的通用结构断言可见输出。
                if !projected {
                    self.chat(v);
                }
            }
            _ => return,
        }
        self.usage |=
            metered(&v["usage"]) || metered(&response["usage"]) || metered(&v["usageMetadata"]);
    }

    pub(super) fn record(&self, row: &mut Value) {
        if row["statusCode"] != 502
            || row["streaming"] != true
            || row["inference"] != true
            || row
                .get("failureStage")
                .is_some_and(|v| v != "stream_interrupted")
        {
            return;
        }
        if self.disconnect {
            row["transportInterrupted"] = true.into();
            if self.completed && !self.ambiguous {
                row["terminalBeforeDisconnect"] = true.into();
            }
        } else if row["streamInterrupted"] != true {
            return;
        }
        if self.output {
            row["observedOutput"] = true.into();
        }
        if self.tool {
            row["observedToolRequest"] = true.into();
        }
        if self.usage {
            row["observedUsage"] = true.into();
        }
    }
}

impl Trace {
    pub(in crate::proxy) fn upstream_frames(&mut self, frames: &[Frame]) {
        if !self.enabled {
            return;
        }
        for frame in frames {
            match frame {
                Frame::Data(v) => self.evidence.observed.observe(v, false),
                Frame::Large(v) => self.evidence.observed.observe(v, true),
                Frame::Invalid => self.evidence.observed.ambiguous = true,
                Frame::Done => {}
            }
        }
    }
    pub(in crate::proxy) fn upstream_event(&mut self, v: &Value) {
        if self.enabled {
            self.evidence.observed.observe(v, false);
        }
    }
    pub(in crate::proxy) fn disconnected(&mut self) {
        self.evidence.observed.disconnect = true;
    }
    pub(in crate::proxy) fn http_read_error(&mut self, e: &Error) {
        if e.status == 502 && e.code == "UPSTREAM_ERROR" {
            self.disconnected();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    #[test]
    fn explicit_tool_events_are_not_outputs_and_tool_results_are_not_requests() {
        for event in [
            json!({"type":"response.function_call_arguments.delta","delta":"{"}),
            json!({"type":"response.function_call_arguments.done","arguments":"{}"}),
            json!({"type":"response.custom_tool_call_input.delta","delta":"x"}),
            json!({"type":"response.custom_tool_call_input.done","input":"x"}),
            json!({"type":"response.mcp_call_arguments.done","arguments":"{}"}),
            json!({"type":"response.code_interpreter_call_code.delta","delta":"x"}),
            json!({"type":"response.output_item.added","item":{"type":"function_call","name":"测试"}}),
            json!({"type":"response.output_item.done","item":{"type":"custom_tool_call","name":"测试"}}),
            json!({"type":"content_block_start","content_block":{"type":"tool_use","name":"测试"}}),
            json!({"choices":[{"delta":{"tool_calls":[{"function":{"arguments":"{"}}]}}]}),
            json!({"candidates":[{"content":{"role":"model","parts":[{"functionCall":{"name":"测试"}}]}}]}),
        ] {
            let mut m = Observed::default();
            m.observe(&event, false);
            assert!(m.tool && !m.output && !m.usage);
        }
        for event in [
            json!({"type":"response.function_call_output.delta","delta":"结果"}),
            json!({"type":"response.function_call_arguments.delta","delta":""}),
            json!({"type":"response.output_item.done","item":{"type":"function_call_output","output":"结果"}}),
            json!({"type":"response.output_item.added","item":{"type":"function","name":"声明"}}),
            json!({"type":"response.created","response":{"tools":[{"type":"function","name":"声明"}]}}),
            json!({"type":"response.reasoning_summary_text.delta","delta":"思考"}),
            json!({"type":"content_block_start","content_block":{"type":"tool_result","content":"结果"}}),
            json!({"choices":[{"message":{"role":"tool","content":"结果"}}]}),
            json!({"choices":[{"delta":{"tool_calls":[{}]}}]}),
            json!({"candidates":[{"content":{"parts":[{"functionResponse":{"name":"结果"}},{"thought":true,"text":"思考"}]}}]}),
            json!({"type":"response.output_text.delta","delta":"  "}),
            json!({"type":"response.unknown_call","name":"声明","delta":"未知"}),
            json!({"type":"response.created","response":{"usage":{"output_tokens":"1","total_tokens":0,"input_tokens":-1,"other":7}}}),
        ] {
            let mut m = Observed::default();
            m.observe(&event, false);
            assert!(!m.tool && !m.output && !m.usage && !m.completed);
        }
    }

    #[test]
    fn only_confirmed_positive_usage_and_consistent_success_are_observed() {
        for usage in [
            json!({"input_tokens":1}),
            json!({"output_tokens_details":{"reasoning_tokens":1}}),
            json!({"cachedContentTokenCount":1}),
        ] {
            let mut m = Observed::default();
            m.observe(&json!({"usage":usage}), false);
            assert!(m.usage && !m.output && !m.tool);
        }
        for (why, ok) in [
            ("end_turn", true),
            ("tool_use", true),
            ("max_tokens", false),
            ("", false),
        ] {
            let mut m = Observed::default();
            m.observe(
                &json!({"type":"message_start","message":{"role":"assistant"}}),
                false,
            );
            m.observe(
                &json!({"type":"message_delta","delta":{"stop_reason":why}}),
                false,
            );
            m.observe(&json!({"type":"message_stop"}), false);
            assert_eq!(m.completed && !m.ambiguous, ok);
        }
        for invalid in [
            json!({"type":"response.completed","response":{"status":"failed"}}),
            json!({"type":"response.completed","response":{"status":"completed","error":{}}}),
            json!({"type":"response.completed","response":{"status":"completed","output":"未知"}}),
            json!({"type":"response.completed","response":{"status":"completed","success":false}}),
            json!({"status":"completed"}),
        ] {
            let mut m = Observed::default();
            m.observe(&invalid, false);
            assert!(!m.completed || m.ambiguous);
        }
    }
}
