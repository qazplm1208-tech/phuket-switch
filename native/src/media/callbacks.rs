use super::{
    ffmpeg::{self, Metadata},
    local::Source,
    transport::{MIB, cancelled, string},
};
use crate::{Core, Error, Result};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::VecDeque,
    fmt,
    io::{self, Write},
    time::UNIX_EPOCH,
};

pub const MAX_VIDEO_TOOL_ROUNDS: usize = 12;
const MAX_SOURCES: usize = 64;
const MAX_CALLS: usize = 64;
const MAX_INPUT: usize = 128 * MIB;

#[derive(Clone)]
struct Entry {
    id: String,
    source: Source,
    meta: Metadata,
}

/// 授权不存入全局 video_id 映射；只随当前请求或同一连接上的精确续接传递。
#[derive(Clone, Default)]
pub struct VideoSession {
    scope: [u8; 32],
    entries: VecDeque<Entry>,
    previous: Option<String>,
    rounds: usize,
    history: Vec<Value>,
}

impl fmt::Debug for VideoSession {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("VideoSession")
            .field("已授权视频数", &self.entries.len())
            .field("已执行轮数", &self.rounds)
            .finish_non_exhaustive()
    }
}

pub(super) fn scope(core: &Core, provider: &Value) -> [u8; 32] {
    let mut hash = Sha256::new();
    hash.update(core.data.as_os_str().as_encoded_bytes());
    for key in ["id", "baseUrl", "apiKey", "appType", "protocol"] {
        hash.update([0]);
        hash.update(string(provider, key).as_bytes());
    }
    // 同一供应商记录切换分组后，旧文件编号和本地视频授权均不可继续使用。
    hash.update([0]);
    let _ = serde_json::to_writer(&mut hash, &provider["phuketGroupId"]);
    hash.finalize().into()
}

fn is_call(item: &Value) -> bool {
    matches!(
        string(item, "type"),
        "video_metadata_call" | "video_read_call"
    ) && (item["execution"].is_null() || item["execution"] == "client")
}

fn as_items(value: Value) -> Vec<Value> {
    match value {
        Value::Array(items) => items,
        Value::String(text) => vec![json!({"role":"user","content":text})],
        _ => Vec::new(),
    }
}

// 按实际序列化长度约束续轮，计数时不另建一个大 JSON 缓冲区。
struct Remaining(usize);
impl Write for Remaining {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        self.0 = self
            .0
            .checked_sub(data.len())
            .ok_or_else(|| io::Error::other("请求过大"))?;
        Ok(data.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

pub(super) fn check_input(body: &Value) -> Result<()> {
    check_room(body, 0)
}

pub(super) fn check_room(body: &Value, additional: usize) -> Result<()> {
    serde_json::to_writer(Remaining(MAX_INPUT.saturating_sub(additional)), body).map_err(|_| {
        Error::new(
            413,
            "MEDIA_TOO_LARGE",
            "原生媒体请求超过 128 MiB，请减少附件或缩短读取时间段。",
        )
    })
}

impl VideoSession {
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub(super) fn start(scope: [u8; 32], body: &Value, prior: Option<&Self>) -> Self {
        let mut result = Self {
            scope,
            ..Self::default()
        };
        if let Some(prev) = prior
            && prev.scope == scope
            && prev.previous.is_some()
            && prev.previous.as_deref() == body["previous_response_id"].as_str()
        {
            result.entries = prev.entries.clone();
        }
        result
    }

    pub(super) fn attach(&mut self, source: Source, meta: Metadata) -> String {
        let millis = source
            .modified
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis();
        let digest = Sha256::digest(
            format!(
                "{}\0{}\0{}",
                source.path.to_string_lossy(),
                millis,
                source.size
            )
            .as_bytes(),
        );
        let id = format!("vid_{}", hex::encode(&digest[..12]));
        self.entries.retain(|item| item.id != id);
        if self.entries.len() == MAX_SOURCES {
            self.entries.pop_front();
        }
        self.entries.push_back(Entry {
            id: id.clone(),
            source,
            meta,
        });
        id
    }

    async fn execute(&self, core: &Core, call: &Value, budget: &mut usize) -> Result<Value> {
        let video_id = string(call, "video_id");
        let Some(entry) = self.entries.iter().find(|entry| entry.id == video_id) else {
            return Ok(json!("未找到本轮授权的视频。"));
        };
        let settings = core.db.get("proxySettings")?;
        let source = entry.source.clone();
        let Ok(guard) = tokio::task::spawn_blocking(move || source.reopen(&settings)).await? else {
            return Ok(json!("视频授权已撤销或原文件已变更。"));
        };
        let output = if call["type"] == "video_metadata_call" {
            serde_json::to_value(&entry.meta)?
        } else {
            match ffmpeg::read(core, &guard.source.path, &entry.meta, call, budget).await {
                Ok(data) => data,
                Err(e) if e.status == 499 => return Err(e),
                Err(e) => Value::String(e.message.chars().take(2000).collect()),
            }
        };
        // 处理期间用户可能关掉读取、收紧目录或替换文件。交付前再次核对。
        let settings = core.db.get("proxySettings")?;
        let ok =
            tokio::task::spawn_blocking(move || guard.source.reopen(&settings).is_ok()).await?;
        Ok(if ok {
            output
        } else {
            json!("视频授权已撤销或原文件已变更。")
        })
    }

    /// 仅在完整的一轮成功响应后调用。返回 true 时 body 是下一轮请求，仍需由代理发送。
    /// done 为 SSE/WS 的 output_item.done.item；非流式 JSON 传空切片。
    pub async fn advance(
        &mut self,
        core: &Core,
        body: &mut Value,
        response: &Value,
        done: &[Value],
    ) -> Result<bool> {
        if self.is_empty() {
            return Ok(false);
        }
        if core.shutdown.is_cancelled() {
            return Err(cancelled());
        }
        if !response.is_object()
            || !response["error"].is_null()
            || response["status"]
                .as_str()
                .is_some_and(|s| s != "completed")
            || matches!(
                string(response, "type"),
                "error" | "response.failed" | "response.incomplete"
            )
        {
            self.history.clear();
            self.previous = None;
            return Ok(false);
        }
        let output = response["output"]
            .as_array()
            .filter(|items| !items.is_empty())
            .map(Vec::as_slice)
            .unwrap_or(done);
        let calls: Vec<_> = output
            .iter()
            .filter(|item| is_call(item))
            .take(MAX_CALLS + 1)
            .collect();
        let response_id = response["id"].as_str().filter(|s| !s.is_empty());
        if calls.is_empty() {
            self.previous = response_id.map(str::to_owned);
            self.history.clear();
            return Ok(false);
        }
        if self.rounds + 1 >= MAX_VIDEO_TOOL_ROUNDS || calls.len() > MAX_CALLS {
            return Err(Error::upstream(
                "原生视频读取超出最大回调轮数或单轮调用次数。",
            ));
        }
        self.rounds += 1;
        self.previous = None;
        let mut budget = 64 * MIB;
        let mut tools = Vec::with_capacity(calls.len());
        for call in calls {
            let output = self.execute(core, call, &mut budget).await?;
            let mut result = json!({
                "type":format!("{}_output",string(call,"type")), "call_id":string(call,"call_id"), "execution":"client"
            });
            if call["type"] == "video_read_call" {
                result["status"] = json!("completed");
            }
            result["output"] = output;
            tools.push(result);
        }
        if core.shutdown.is_cancelled() {
            return Err(cancelled());
        }
        let mut history = std::mem::take(&mut self.history);
        history.extend(as_items(body["input"].take()));
        history.extend_from_slice(output);
        if let Some(id) = response_id.filter(|_| body["store"] != false) {
            // 有服务端状态时只发工具结果，保留本轮上下文以应对后续响应没有编号。
            self.history = history;
            body["previous_response_id"] = Value::String(id.to_owned());
            body["input"] = Value::Array(tools);
            if serde_json::to_writer(Remaining(MAX_INPUT), &self.history).is_err() {
                return Err(Error::new(
                    413,
                    "MEDIA_TOO_LARGE",
                    "原生视频回调累计上下文超过 128 MiB。",
                ));
            }
        } else {
            if let Some(obj) = body.as_object_mut() {
                obj.remove("previous_response_id");
            }
            history.extend(tools);
            body["input"] = Value::Array(history);
        }
        check_input(body)?;
        Ok(true)
    }
}
