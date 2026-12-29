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

/// 每次请求仅累计明确上报的各分量，不保存响应原文。旁路统计和协议转换共用同一口径。
#[derive(Default)]
pub(crate) struct Usage {
    raw: Option<u64>,
    read: Option<u64>,
    creation: Option<u64>,
    included_read: Option<u64>,
    base_output: Option<u64>,
    thoughts: Option<u64>,
    reported_total: Option<u64>,
    total_pending: bool,
    detailed: bool,
    confirmed: bool,
    read_paired: bool,
    write_paired: bool,
    pub(crate) written: Option<u64>,
}

const MAX_SAFE_COUNT: u64 = 9_007_199_254_740_991;

fn count(value: &Value) -> Option<u64> {
    value
        .as_u64()
        .or_else(|| value.as_str()?.trim().parse().ok())
        .filter(|n| *n <= MAX_SAFE_COUNT)
}

impl Usage {
    pub(crate) fn update(&mut self, u: &Value) {
        self.merge(u, false);
    }

    /// 代理和本机检测共用旁路收据，不改变协议转换时使用的原始分项。
    pub(crate) fn observe(&mut self, u: &Value) {
        self.merge(u, true);
    }

    // 修订输入时，原来同帧配对的明细不能移到新分母上。保留独立的 Messages
    // 读写分项和先于分母到达的独立读数；0/0 占位不能证明后续非空输入未命中。
    fn revise_observation(&mut self) {
        let inclusive = self.detailed || self.confirmed;
        if self.read_paired {
            self.included_read = None;
            if inclusive || self.raw == Some(0) && self.read == Some(0) {
                self.read = None;
            }
        }
        if inclusive && self.write_paired {
            self.creation = None;
            self.written = None;
        }
        self.detailed = false;
        self.read_paired = false;
        self.write_paired = false;
    }

    fn merge(&mut self, u: &Value, observing: bool) {
        if !u.is_object() {
            return;
        }
        let inputs = [
            &u["promptTokenCount"],
            &u["input_tokens"],
            &u["prompt_tokens"],
        ];
        let reported_input = inputs.into_iter().find_map(count);
        let raw = if observing && reported_input.is_none() && inputs.iter().any(|v| !v.is_null()) {
            // 显式非法分母不是省略字段，不可沿用上一帧的分母计算命中率。
            None
        } else {
            reported_input.or(self.raw)
        };
        let base = count(&u["candidatesTokenCount"])
            .or_else(|| count(&u["output_tokens"]))
            .or_else(|| count(&u["completion_tokens"]))
            .or(self.base_output);
        let thoughts = count(&u["thoughtsTokenCount"]).or(self.thoughts);
        let total = count(&u["totalTokenCount"]).or_else(|| count(&u["total_tokens"]));
        let was_closed = matches!(
            (self.input(), self.output(), self.reported_total),
            (Some(input), Some(out), Some(sum)) if input + out == sum
        );
        let changed_input = self.raw.is_some() && raw != self.raw;
        let revised = changed_input
            || (self.base_output.is_some() && self.base_output != base)
            || (self.thoughts.is_some() && self.thoughts != thoughts);
        self.base_output = base;
        self.thoughts = thoughts;
        self.reported_total = total.or(self.reported_total);
        let details = [
            &u["cachedContentTokenCount"],
            &u["input_tokens_details"]["cached_tokens"],
            &u["prompt_tokens_details"]["cached_tokens"],
            &u["prompt_cache_hit_tokens"],
        ];
        let included = details.into_iter().find_map(count);
        let separate = count(&u["cache_read_input_tokens"]);
        let creation = count(&u["cache_creation_input_tokens"]);
        let written = count(&u["input_tokens_details"]["cache_write_tokens"]).or(creation);
        if observing {
            if changed_input {
                self.revise_observation();
            }
            // 省略不覆盖已上报分项；显式零、非法读数和改报另一种别名都替换旧证据。
            if !u["cache_read_input_tokens"].is_null() || details.iter().any(|v| !v.is_null()) {
                self.included_read = None;
                self.read = None;
                self.read_paired =
                    reported_input.is_some() && (included.is_some() || separate.is_some());
            }
            if written.is_some() {
                self.write_paired = reported_input.is_some();
            }
        }
        self.raw = raw;
        self.included_read = included.or(self.included_read);
        self.read = separate.or(self.read);
        self.creation = creation.or(self.creation);
        self.written = written.or(self.written);

        // 上游总量可以先到或后到，本地相加的总量不参与判定。分量更新后不沿用过期总量。
        let exact = matches!(
            (raw, self.output(), self.reported_total),
            (Some(input), Some(out), Some(total)) if input + out == total
        );
        if total.is_some() || exact {
            self.total_pending = false;
        } else if let Some(reported) = self.reported_total {
            // 逐帧补齐占位零期间只留证据，不覆盖展示值。超过上限或已闭合快照被修订时彻底作废。
            let lower = raw.unwrap_or(0) + base.unwrap_or(0) + thoughts.unwrap_or(0);
            if lower > reported || (was_closed && revised) {
                self.reported_total = None;
                self.total_pending = false;
            } else if revised {
                self.total_pending = true;
            }
        }
        if changed_input || total.is_some() {
            self.confirmed = false;
        }
        self.confirmed |= exact && (self.read.unwrap_or(0) > 0 || self.creation.unwrap_or(0) > 0);
        self.detailed |= self.included_read.is_some()
            || u["input_tokens_details"].is_object()
            || u["prompt_tokens_details"].is_object()
            || count(&u["prompt_tokens"]).is_some()
            || count(&u["promptTokenCount"]).is_some();
    }

    pub(crate) fn input(&self) -> Option<u64> {
        let raw = self.raw?;
        if self.detailed || self.confirmed {
            return Some(raw);
        }
        // Messages 的独立读写分项不在裸输入内。
        let n = raw + self.read.unwrap_or(0) + self.creation.unwrap_or(0);
        (n <= MAX_SAFE_COUNT).then_some(n)
    }

    pub(crate) fn cached(&self) -> Option<u64> {
        self.included_read
            .or(self.read)
            .filter(|&n| self.input().is_none_or(|v| n <= v))
    }

    pub(crate) fn cache_pct(&self) -> Option<f64> {
        let input = self.input().filter(|&n| n > 0)?;
        let read = self.cached()?;
        Some((1000.0 * read as f64 / input as f64).round() / 10.0)
    }

    pub(crate) fn output(&self) -> Option<u64> {
        if let Some(base) = self.base_output {
            let n = base + self.thoughts.unwrap_or(0);
            return (n <= MAX_SAFE_COUNT).then_some(n);
        }
        // Gemini 只有思考读数时须能和明确总量核对，不用总量差额猜测任何分项。
        let thoughts = self.thoughts?;
        (self.raw? + thoughts == self.reported_total?).then_some(thoughts)
    }

    pub(crate) fn total(&self) -> Option<u64> {
        self.reported_total
            .filter(|_| !self.total_pending)
            .or_else(|| {
                let n = self.input()? + self.output()?;
                (n <= MAX_SAFE_COUNT).then_some(n)
            })
    }

    pub(super) fn message(&self) -> Value {
        // 只从包含读缓存的输入中拆分可信读数，不为写入量添加新的协议字段。
        let mut usage = json!({"input_tokens":self.raw.unwrap_or_default(),"output_tokens":self.output().unwrap_or_default()});
        if let (Some(input), Some(read)) = (self.raw, self.cached())
            && (self.detailed || self.confirmed || read == 0)
            && read <= input
        {
            usage["input_tokens"] = json!(input - read);
            usage["cache_read_input_tokens"] = json!(read);
        }
        usage
    }

    fn responses(&self) -> Value {
        let input = self.input().unwrap_or_default();
        let output = self.output().unwrap_or_default();
        // Codex 一旦读到明细对象就会要求 cached_tokens。未上报时省略整个对象，
        // 避免完成帧反序列化失败后重连，同时保留“未知”和“确实为零”的区别。
        let mut usage = json!({
            "input_tokens":input,
            "output_tokens":output, "output_tokens_details":{"reasoning_tokens":0},
            "total_tokens":self.total().unwrap_or(input + output),
        });
        if let Some(read) = self.cached().filter(|&n| n <= input) {
            usage["input_tokens_details"] = json!({"cached_tokens":read});
        }
        usage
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
