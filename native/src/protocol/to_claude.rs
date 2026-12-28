//! Responses 允许交错增量；Messages 客户端一次只能接收一个连续的内容块。
use super::records;
use super::response::{Usage, message_shell, stop_reason};
use super::sse::{FAILURE_MESSAGE, emit, stream_error};
use crate::Result;
use serde_json::{Value, json};
use std::collections::{HashMap, VecDeque};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Kind {
    Text,
    Thinking,
    Tool,
}

struct Segment {
    index: usize,
    output: u64,
    kind: Kind,
    block: Value,
    value: String,
    sent: usize,
    done: bool,
}

impl Segment {
    fn new(index: usize, output: u64, kind: Kind) -> Self {
        let block = match kind {
            Kind::Text => json!({"type":"text","text":""}),
            Kind::Thinking => json!({"type":"thinking","thinking":"","signature":""}),
            Kind::Tool => json!({"type":"tool_use","input":{}}),
        };
        Self {
            index,
            output,
            kind,
            block,
            value: String::new(),
            sent: 0,
            done: false,
        }
    }

    fn tool_meta(&mut self, item: &Value) {
        if self.block.is_null() {
            return;
        }
        if let Some(id) = item["call_id"].as_str() {
            self.block["id"] = json!(id);
        } else if self.block["id"].is_null()
            && let Some(id) = item["item_id"].as_str().or_else(|| item["id"].as_str())
        {
            self.block["id"] = json!(id);
        }
        if let Some(name) = item["name"].as_str() {
            self.block["name"] = json!(name);
        }
    }

    fn snapshot(&mut self, value: Option<&str>) {
        // done 与最终快照常重复已经发过的增量。只补齐尚未发出的后缀。
        if let Some(value) = value
            && value.starts_with(&self.value)
        {
            self.value.push_str(&value[self.value.len()..]);
        }
    }

    fn write(&mut self, out: &mut Vec<u8>) -> Result<()> {
        if !self.block.is_null() {
            // 某些上游在首次参数增量之后才给出工具名，先等到元数据可用。
            if self.kind == Kind::Tool && !self.done && self.block["name"].is_null() {
                return Ok(());
            }
            let mut fields = json!({"index":self.index});
            fields["content_block"] = self.block.take();
            emit(out, "content_block_start", None, fields)?;
        }
        if self.sent < self.value.len() {
            let chunk = &self.value[self.sent..];
            let delta = match self.kind {
                Kind::Text => json!({"type":"text_delta","text":chunk}),
                Kind::Thinking => json!({"type":"thinking_delta","thinking":chunk}),
                Kind::Tool => json!({"type":"input_json_delta","partial_json":chunk}),
            };
            let mut fields = json!({"index":self.index});
            fields["delta"] = delta;
            emit(out, "content_block_delta", None, fields)?;
            self.sent = self.value.len();
        }
        if self.done {
            emit(out, "content_block_stop", None, json!({"index":self.index}))?;
        }
        Ok(())
    }
}

#[derive(Default)]
pub(super) struct ToClaude {
    model: String,
    usage: Usage,
    started: bool,
    has_tool: bool,
    indices: HashMap<String, u64>,
    next_output: u64,
    keys: HashMap<(u64, u64, Kind), usize>,
    pending: VecDeque<Segment>,
}

impl ToClaude {
    pub(super) fn new(model: &str) -> Self {
        Self {
            model: model.to_owned(),
            ..Self::default()
        }
    }

    pub(super) fn failure(&self, out: &mut Vec<u8>) -> Result<()> {
        emit(
            out,
            "error",
            None,
            json!({"error":{"type":"api_error","message":FAILURE_MESSAGE}}),
        )
    }

    fn segment(&mut self, output: u64, part: u64, kind: Kind) -> Option<&mut Segment> {
        let key = (output, part, kind);
        if let Some(&index) = self.keys.get(&key) {
            // 已关闭的块只留索引去重，立即释放正文和参数。
            let first = self.keys.len() - self.pending.len();
            return self.pending.get_mut(index.checked_sub(first)?);
        }
        let index = self.keys.len();
        self.keys.insert(key, index);
        self.has_tool |= kind == Kind::Tool;
        self.pending.push_back(Segment::new(index, output, kind));
        self.pending.back_mut()
    }

    fn drain(&mut self, out: &mut Vec<u8>) -> Result<()> {
        while let Some(front) = self.pending.front_mut() {
            front.write(out)?;
            if !front.done {
                break;
            }
            self.pending.pop_front();
        }
        Ok(())
    }

    fn item_snapshot(&mut self, output: u64, item: &Value) {
        match item["type"].as_str() {
            Some("function_call") => {
                if let Some(segment) = self.segment(output, 0, Kind::Tool) {
                    segment.tool_meta(item);
                    segment.snapshot(item["arguments"].as_str());
                }
            }
            Some("message") => {
                for (part, content) in records(&item["content"]).enumerate() {
                    if matches!(content["type"].as_str(), Some("output_text" | "refusal"))
                        && let Some(segment) = self.segment(output, part as u64, Kind::Text)
                    {
                        segment.snapshot(
                            content["text"]
                                .as_str()
                                .or_else(|| content["refusal"].as_str()),
                        );
                    }
                }
            }
            Some("output_text") => {
                if let Some(segment) = self.segment(output, 0, Kind::Text) {
                    segment.snapshot(item["text"].as_str());
                }
            }
            Some("reasoning") => {
                for (part, content) in records(&item["summary"]).enumerate() {
                    if let Some(segment) = self.segment(output, part as u64, Kind::Thinking) {
                        segment.snapshot(content["text"].as_str());
                    }
                }
            }
            _ => {}
        }
    }

    fn output_index(&mut self, event: &Value, kind: &str) -> u64 {
        let id = event["item"]["id"]
            .as_str()
            .or_else(|| event["item_id"].as_str());
        let index = event["output_index"]
            .as_u64()
            .or_else(|| id.and_then(|s| self.indices.get(s).copied()))
            .unwrap_or(if kind == "response.output_item.added" {
                self.next_output
            } else {
                0
            });
        if let Some(id) = id
            && self.indices.get(id) != Some(&index)
        {
            self.indices.insert(id.to_owned(), index);
        }
        if id.is_some() || kind == "response.output_item.added" || event["output_index"].is_u64() {
            self.next_output = self.next_output.max(index.saturating_add(1));
        }
        index
    }

    fn complete(&mut self, response: &Value, short: bool, out: &mut Vec<u8>) -> Result<()> {
        for (i, item) in records(&response["output"]).enumerate() {
            let output = item["id"]
                .as_str()
                .and_then(|id| self.indices.get(id))
                .copied()
                .unwrap_or(i as u64);
            self.item_snapshot(output, item);
        }
        if let Some(text) = response["output_text"].as_str().filter(|s| !s.is_empty()) {
            if self.keys.is_empty() {
                if let Some(segment) = self.segment(0, 0, Kind::Text) {
                    segment.snapshot(Some(text));
                }
            } else if self.keys.len() == 1
                && let Some(segment) = self.pending.front_mut()
                && segment.kind == Kind::Text
            {
                segment.snapshot(Some(text));
            }
        }
        for segment in &mut self.pending {
            segment.done = true;
        }
        self.drain(out)?;
        emit(
            out,
            "message_delta",
            None,
            json!({
                "delta":{"stop_reason":stop_reason(self.has_tool, short),"stop_sequence":null},
                "usage":self.usage.message(),
            }),
        )?;
        emit(out, "message_stop", None, json!({}))
    }

    pub(super) fn convert(&mut self, event: Value, out: &mut Vec<u8>) -> Result<bool> {
        let kind = event["type"].as_str().unwrap_or_default();
        let response = &event["response"];
        if matches!(kind, "response.failed" | "response.cancelled" | "error")
            || matches!(response["status"].as_str(), Some("failed" | "cancelled"))
        {
            return Err(stream_error());
        }
        if kind == "ping" {
            return Ok(false);
        }
        self.usage.update(if response["usage"].is_object() {
            &response["usage"]
        } else {
            &event["usage"]
        });
        if !self.started {
            let message = message_shell(&self.model, response["id"].as_str(), &self.usage);
            emit(out, "message_start", None, json!({"message":message}))?;
            self.started = true;
        }
        let output = self.output_index(&event, kind);
        let part = event["content_index"]
            .as_u64()
            .or_else(|| event["summary_index"].as_u64())
            .unwrap_or_default();
        let done = kind.ends_with(".done");
        match kind {
            "response.output_item.added" | "response.output_item.done" => {
                self.item_snapshot(output, &event["item"]);
                if done {
                    for segment in &mut self.pending {
                        if segment.output == output {
                            segment.done = true;
                        }
                    }
                }
            }
            "response.content_part.added"
            | "response.content_part.done"
            | "response.reasoning_summary_part.added"
            | "response.reasoning_summary_part.done" => {
                let p = &event["part"];
                let ty = match p["type"].as_str() {
                    Some("output_text" | "refusal") => Kind::Text,
                    Some("summary_text") => Kind::Thinking,
                    _ => return Ok(false),
                };
                if let Some(segment) = self.segment(output, part, ty) {
                    segment.snapshot(p["text"].as_str().or_else(|| p["refusal"].as_str()));
                    segment.done |= done;
                }
            }
            "response.output_text.delta"
            | "response.output_text.done"
            | "response.refusal.delta"
            | "response.refusal.done"
            | "response.reasoning_summary_text.delta"
            | "response.reasoning_summary_text.done"
            | "response.function_call_arguments.delta"
            | "response.function_call_arguments.done" => {
                let ty = if kind.starts_with("response.function_call") {
                    Kind::Tool
                } else if kind.starts_with("response.reasoning") {
                    Kind::Thinking
                } else {
                    Kind::Text
                };
                if let Some(segment) = self.segment(output, part, ty) {
                    if ty == Kind::Tool {
                        segment.tool_meta(&event);
                    }
                    if done {
                        segment.snapshot(
                            ["text", "arguments", "refusal"]
                                .iter()
                                .find_map(|&k| event[k].as_str()),
                        );
                        segment.done = true;
                    } else if !segment.done
                        && let Some(delta) = event["delta"].as_str()
                    {
                        segment.value.push_str(delta);
                    }
                }
            }
            "response.completed" | "response.incomplete" => {
                let short = response["status"]
                    .as_str()
                    .map_or(kind == "response.incomplete", |s| s == "incomplete");
                self.complete(response, short, out)?;
                return Ok(true);
            }
            _ => {}
        }
        self.drain(out)?;
        Ok(false)
    }
}
