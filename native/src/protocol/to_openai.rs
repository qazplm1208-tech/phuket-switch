//! 把 Messages 上游的连续内容块转换为 Responses 的项目、分片和终态。
use super::response::{
    Usage, close_item, finish_response, incomplete, open_item, output_text, response_shell,
    summary_text,
};
use super::sse::{FAILURE_MESSAGE, emit, stream_error};
use crate::Result;
use serde_json::{Value, json};
use std::collections::HashMap;

#[derive(Default)]
struct Sequence(u64);

impl Sequence {
    fn send(&mut self, out: &mut Vec<u8>, kind: &str, fields: Value) -> Result<()> {
        emit(out, kind, Some(self.0), fields)?;
        self.0 += 1;
        Ok(())
    }
}

struct Block {
    index: usize,
    item: Value,
    value: String,
    closed: bool,
}

impl Block {
    fn delta(&mut self, value: &str, seq: &mut Sequence, out: &mut Vec<u8>) -> Result<()> {
        if self.closed || value.is_empty() {
            return Ok(());
        }
        self.value.push_str(value);
        let mut fields =
            json!({"item_id":self.item["id"], "output_index":self.index, "delta":value});
        let kind = match self.item["type"].as_str() {
            Some("message") => {
                fields["content_index"] = json!(0);
                "response.output_text.delta"
            }
            Some("reasoning") => {
                fields["summary_index"] = json!(0);
                "response.reasoning_summary_text.delta"
            }
            _ => "response.function_call_arguments.delta",
        };
        seq.send(out, kind, fields)
    }

    fn stop(&mut self, seq: &mut Sequence, out: &mut Vec<u8>) -> Result<()> {
        if self.closed {
            return Ok(());
        }
        self.closed = true;
        close_item(&mut self.item, std::mem::take(&mut self.value));
        let item = &self.item;
        let mut fields = json!({"item_id":item["id"], "output_index":self.index});
        match item["type"].as_str() {
            Some("message") => {
                let part = &item["content"][0];
                fields["content_index"] = json!(0);
                let mut done = fields.clone();
                done["text"] = part["text"].clone();
                seq.send(out, "response.output_text.done", done)?;
                fields["part"] = part.clone();
                seq.send(out, "response.content_part.done", fields)?;
            }
            Some("reasoning") => {
                let part = &item["summary"][0];
                fields["summary_index"] = json!(0);
                let mut done = fields.clone();
                done["text"] = part["text"].clone();
                seq.send(out, "response.reasoning_summary_text.done", done)?;
                fields["part"] = part.clone();
                seq.send(out, "response.reasoning_summary_part.done", fields)?;
            }
            _ => {
                fields["name"] = item["name"].clone();
                fields["arguments"] = item["arguments"].clone();
                seq.send(out, "response.function_call_arguments.done", fields)?;
            }
        }
        seq.send(
            out,
            "response.output_item.done",
            json!({"output_index":self.index,"item":item}),
        )
    }
}

#[derive(Default)]
pub(super) struct ToOpenAi {
    model: String,
    shell: Value,
    seq: Sequence,
    usage: Usage,
    short: bool,
    // 源索引可以稀疏，且未知块会被略过。输出必须使用连续、按到达顺序分配的索引。
    indices: HashMap<u64, usize>,
    blocks: Vec<Block>,
}

impl ToOpenAi {
    pub(super) fn new(model: &str) -> Self {
        Self {
            model: model.to_owned(),
            ..Self::default()
        }
    }

    pub(super) fn failure(&mut self, out: &mut Vec<u8>) -> Result<()> {
        let mut response = self.shell.take();
        if response.is_null() {
            response = response_shell(&self.model, None);
        }
        response["status"] = json!("failed");
        response["error"] = json!({"code":"server_error","message":FAILURE_MESSAGE});
        self.seq
            .send(out, "response.failed", json!({"response":response}))
    }

    fn start(&mut self, source: u64, block: &mut Value, out: &mut Vec<u8>) -> Result<()> {
        if self.indices.contains_key(&source) {
            return Err(stream_error());
        }
        let index = self.blocks.len();
        let id = self.shell["id"].as_str().unwrap_or_default();
        let Some((item, initial)) = open_item(block, &format!("{id}_{index}")) else {
            return Ok(());
        };
        self.indices.insert(source, index);
        self.seq.send(
            out,
            "response.output_item.added",
            json!({"output_index":index,"item":item}),
        )?;
        match item["type"].as_str() {
            Some("message") => self.seq.send(
                out,
                "response.content_part.added",
                json!({
                    "item_id":item["id"], "output_index":index, "content_index":0,
                    "part":output_text(String::new()),
                }),
            )?,
            Some("reasoning") => self.seq.send(
                out,
                "response.reasoning_summary_part.added",
                json!({
                    "item_id":item["id"], "output_index":index, "summary_index":0,
                    "part":summary_text(String::new()),
                }),
            )?,
            _ => {}
        }
        let mut block = Block {
            index,
            item,
            value: String::new(),
            closed: false,
        };
        block.delta(&initial, &mut self.seq, out)?;
        self.blocks.push(block);
        Ok(())
    }

    pub(super) fn convert(&mut self, mut event: Value, out: &mut Vec<u8>) -> Result<bool> {
        if event["type"] == "ping" {
            return Ok(false);
        }
        if self.shell.is_null() {
            self.shell = response_shell(&self.model, event["message"]["id"].as_str());
            self.seq
                .send(out, "response.created", json!({"response":self.shell}))?;
            self.seq
                .send(out, "response.in_progress", json!({"response":self.shell}))?;
        }
        let source = event["index"].as_u64().unwrap_or_default();
        // 部分兼容服务会在结束帧才补上分项，不能只读取起始帧及 message_delta。
        self.usage.update(if event["message"]["usage"].is_object() {
            &event["message"]["usage"]
        } else {
            &event["usage"]
        });
        match event["type"].as_str() {
            Some("message_start") => {
                let message = event
                    .get_mut("message")
                    .filter(|v| v.is_object())
                    .ok_or_else(stream_error)?;
                self.short = incomplete(&message["stop_reason"]);
                if let Some(blocks) = message.get_mut("content").and_then(Value::as_array_mut) {
                    for (i, block) in blocks.iter_mut().filter(|v| v.is_object()).enumerate() {
                        self.start(i as u64, block, out)?;
                    }
                }
            }
            Some("content_block_start") => {
                let block = event
                    .get_mut("content_block")
                    .filter(|v| v.is_object())
                    .ok_or_else(stream_error)?;
                self.start(source, block, out)?;
            }
            Some("content_block_delta") => {
                if let Some(&index) = self.indices.get(&source) {
                    let delta = &event["delta"];
                    if let Some(s) = ["text", "thinking", "partial_json"]
                        .iter()
                        .find_map(|&k| delta[k].as_str())
                    {
                        self.blocks[index].delta(s, &mut self.seq, out)?;
                    }
                }
            }
            Some("content_block_stop") => {
                if let Some(&index) = self.indices.get(&source) {
                    self.blocks[index].stop(&mut self.seq, out)?;
                }
            }
            Some("message_delta") => {
                if !event["delta"]["stop_reason"].is_null() {
                    self.short = incomplete(&event["delta"]["stop_reason"]);
                }
            }
            Some("message_stop") => {
                for block in &mut self.blocks {
                    block.stop(&mut self.seq, out)?;
                }
                let output = self.blocks.drain(..).map(|b| b.item).collect();
                let mut fields = json!({});
                fields["response"] =
                    finish_response(self.shell.take(), output, &self.usage, self.short);
                let kind = if self.short {
                    "response.incomplete"
                } else {
                    "response.completed"
                };
                self.seq.send(out, kind, fields)?;
                return Ok(true);
            }
            Some("error") => return Err(stream_error()),
            _ => {}
        }
        Ok(false)
    }
}
