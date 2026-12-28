//! WS 只保留最近一轮完整历史；换组时剔除原组的私有标识、推理项和不可移植文件引用。
use super::forward::resend;
use super::*;
use sha2::{Digest, Sha256};
use std::{collections::VecDeque, io::Write};

const LIMIT: usize = 32 * 1024 * 1024;

// 同一服务地址甚至同一凭据也可能被两个分组共用。聚合的续接身份还必须包含
// 客户端、供应商编号和组号，不允许换线后自动重放上一组的可见历史。
#[derive(Clone)]
pub(super) struct Binding {
    pub scope: String,
    model: String,
    local_only: bool,
}

impl Binding {
    pub fn from_plan(plan: &routing::Plan) -> Option<Self> {
        (plan.aggregated && plan.responses() && plan.len() == 1).then(|| Self {
            scope: routing::digest(&(plan.client, profile::scope(plan.provider(0)))),
            model: plan.model.clone(),
            local_only: false,
        })
    }

    pub fn remember(&self, core: &Core, id: &str, local_only: bool) {
        if !id.is_empty() {
            let key = Sha256::digest(id).into();
            core.proxy
                .0
                .response_bindings
                .lock()
                .remember(key, self, local_only);
        }
    }
}

type ResponseKey = [u8; 32];

#[derive(Default)]
pub(super) struct Bindings {
    recent: VecDeque<(ResponseKey, Binding)>,
    retired: Vec<u64>,
}

// 旧聚合 ID 被淘汰后，仍不能在退出聚合时当成普通 ID 交给默认线路。
// 首次淘汰才分配 2 MiB，使用摘要的 8 段作布隆过滤；只能触发拒绝，绝不据此选路。
const WORDS: usize = 1 << 18;
fn bits(key: &ResponseKey) -> impl Iterator<Item = (usize, u64)> + '_ {
    key.as_chunks::<4>().0.iter().map(|part| {
        let bit = u32::from_le_bytes(*part) as usize;
        ((bit >> 6) % WORDS, 1u64 << (bit & 63))
    })
}

impl Bindings {
    // HTTP 和所有 WS 共用有界索引。只记响应编号摘要、聚合模型和线路指纹；
    // 预热内容与可重放历史仍属于原来的 WS，不能通过共享索引取出。
    fn remember(&mut self, key: ResponseKey, binding: &Binding, local_only: bool) {
        if let Some((_, prior)) = self.recent.iter_mut().rev().find(|(k, _)| *k == key) {
            // 不同分组返回同一编号时，之后无法证明所属关系，双方都不能续接。
            if prior.scope != binding.scope
                || prior.model != binding.model
                || prior.local_only != local_only
            {
                prior.scope.clear();
            }
            return;
        }
        if self.recent.len() >= 1024
            && let Some((old, _)) = self.recent.pop_front()
        {
            self.retired.resize(WORDS, 0);
            for (index, mask) in bits(&old) {
                self.retired[index] |= mask;
            }
        }
        self.recent.push_back((
            key,
            Binding {
                local_only,
                ..binding.clone()
            },
        ));
    }

    pub fn previous(core: &Core, body: &mut Value) -> Result<Option<Binding>> {
        let id = s(body, "previous_response_id");
        if id.is_empty() {
            return Ok(None);
        }
        let key = Sha256::digest(id).into();
        let records = core.proxy.0.response_bindings.lock();
        if !records.retired.is_empty()
            && bits(&key).all(|(index, mask)| records.retired[index] & mask != 0)
        {
            return Err(resend());
        }
        let Some((_, prior)) = records.recent.iter().rev().find(|(k, _)| *k == key) else {
            return Ok(None);
        };
        if prior.scope.is_empty() {
            return Err(resend());
        }
        if body.get("model").is_none() {
            body["model"] = json!(prior.model);
        }
        Ok(Some(prior.clone()))
    }
}

pub(super) fn check_binding(
    previous: Option<&Binding>,
    plan: &routing::Plan,
    expanded_warm: bool,
) -> Result<()> {
    let current = Binding::from_plan(plan);
    if previous.map(|b| &b.scope) != current.as_ref().map(|b| &b.scope)
        || previous.is_some_and(|b| b.local_only && !expanded_warm)
    {
        return Err(resend());
    }
    Ok(())
}
const PREWARM_FIELDS: [&str; 11] = [
    "instructions",
    "tools",
    "prompt_cache_key",
    "prompt_cache_retention",
    "prompt_cache_options",
    "reasoning",
    "text",
    "parallel_tool_calls",
    "tool_choice",
    "include",
    "service_tier",
];
pub(super) fn items(v: Value) -> Vec<Value> {
    match v {
        Value::Array(v) => v,
        Value::String(text) => {
            let mut message = json!({"role":"user"});
            message["content"] = Value::String(text);
            vec![message]
        }
        _ => Vec::new(),
    }
}
struct Measure(usize);
impl Write for Measure {
    fn write(&mut self, data: &[u8]) -> std::io::Result<usize> {
        self.0 += data.len();
        if self.0 > LIMIT {
            return Err(std::io::Error::other("历史超过内存上限。"));
        }
        Ok(data.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}
fn size(v: &Value) -> usize {
    let mut measure = Measure(0);
    if serde_json::to_writer(&mut measure, v).is_ok() {
        measure.0
    } else {
        LIMIT + 1
    }
}
pub(super) fn portable(v: &[Value]) -> Result<Vec<Value>> {
    let mut out = Vec::new();
    for item in v {
        if item["type"] == "reasoning" {
            continue;
        }
        if !item.is_object()
            || (!item["role"].is_string()
                && !matches!(s(item, "type"), "function_call" | "function_call_output"))
            || !item["file_id"].is_null()
            || !item["video_id"].is_null()
            || list(&item["content"])
                .iter()
                .any(|part| !part["file_id"].is_null() || !part["video_id"].is_null())
        {
            return Err(resend());
        }
        let mut visible = item.clone();
        remove(&mut visible, "id");
        remove(&mut visible, "encrypted_content");
        out.push(visible);
    }
    Ok(out)
}

pub(super) struct Last {
    pub id: String,
    pub items: Vec<Value>,
    pub bytes: usize,
}

// 旧响应只保留有限的路由信息；完整历史仍只留最近一轮。
#[derive(Default)]
pub(super) struct Affinity {
    pub prewarm: bool,
    pub identity: String,
    pub session: Option<String>,
    pub window: Option<String>,
    pub meta_session: String,
    pub meta_thread: String,
}
struct Owner {
    id: String,
    scope: Option<String>,
    affinity: Arc<Affinity>,
}
#[derive(Default)]
pub(super) struct History {
    pub last: Option<Last>,
    pub affinity: Arc<Affinity>,
    owners: VecDeque<Owner>,
    prewarms: VecDeque<(String, Value, usize)>,
    warm_bytes: usize,
}
impl History {
    pub fn prior(&self, id: &str) -> Option<&Last> {
        self.last
            .as_ref()
            .filter(|last| !id.is_empty() && last.id == id)
    }
    pub fn linked(&self, id: &str) -> Option<&Affinity> {
        self.owners
            .iter()
            .rev()
            .find(|o| o.id == id)
            .map(|o| o.affinity.as_ref())
    }
    pub fn remember(&mut self, id: &str, owner: Option<&str>) {
        if id.is_empty() || id.len() > 512 {
            return;
        }
        self.owners.retain(|o| o.id != id);
        self.owners.push_back(Owner {
            id: id.to_owned(),
            scope: owner.map(str::to_owned),
            affinity: self.affinity.clone(),
        });
        if self.owners.len() > 128 {
            self.owners.pop_front();
        }
    }
    pub fn stale(
        &self,
        id: &str,
        scope: &str,
        previous: Option<&str>,
        backup: bool,
    ) -> Result<bool> {
        if id.is_empty() {
            return Ok(false);
        }
        let owner = match self.owners.iter().rev().find(|o| o.id == id) {
            Some(o) => Some(o.scope.as_deref().ok_or_else(resend)?),
            None => previous,
        };
        let stale = owner.map_or(backup, |owner| owner != scope);
        if stale && self.prior(id).is_none() {
            return Err(resend());
        }
        Ok(stale)
    }
    pub fn warm(&mut self, id: &str, mut body: Value, bytes: usize) -> Result<()> {
        if bytes > LIMIT {
            return Err(Error::new(
                413,
                "REQUEST_TOO_LARGE",
                "预热内容超出本地历史上限。",
            ));
        }
        let mut keep = json!({});
        for k in PREWARM_FIELDS.into_iter().chain(["input"]) {
            if let Some(v) = remove(&mut body, k) {
                keep[k] = v;
            }
        }
        if keep["prompt_cache_options"].is_object() {
            remove(&mut keep["prompt_cache_options"], "prewarm");
            if keep["prompt_cache_options"]
                .as_object()
                .is_some_and(|o| o.is_empty())
            {
                remove(&mut keep, "prompt_cache_options");
            }
        }
        while self.prewarms.len() >= 8 || self.warm_bytes + bytes > LIMIT {
            let Some((_, _, size)) = self.prewarms.pop_front() else {
                break;
            };
            self.warm_bytes = self.warm_bytes.saturating_sub(size);
        }
        self.remember(id, None);
        self.prewarms.push_back((id.to_owned(), keep, bytes));
        self.warm_bytes += bytes;
        Ok(())
    }
    pub fn expand_warm(&self, body: &mut Value) -> usize {
        let id = s(body, "previous_response_id");
        let Some((_, prev, bytes)) = self.prewarms.iter().find(|(key, _, _)| key == id) else {
            return 0;
        };
        let mut input = items(prev["input"].clone());
        input.extend(items(body["input"].take()));
        body["input"] = Value::Array(input);
        remove(body, "previous_response_id");
        for k in PREWARM_FIELDS {
            if body.get(k).is_none()
                && let Some(v) = prev.get(k)
            {
                body[k] = v.clone();
            }
        }
        *bytes
    }
}

#[derive(Default)]
pub(super) struct Capture {
    input: Vec<Value>,
    output: Vec<Value>,
    text: String,
    bytes: usize,
    output_bytes: usize,
    pending_tool: bool,
    overflow: bool,
    prepend_prior: bool,
}
impl Capture {
    pub fn new(input: &Value, prior: Option<&Last>, known: bool, expanded: bool) -> Self {
        let bytes = size(input).saturating_add(if expanded {
            0
        } else {
            prior.map_or(0, |last| last.bytes)
        });
        Self {
            bytes,
            overflow: !known || bytes > LIMIT,
            prepend_prior: !expanded && prior.is_some(),
            ..Self::default()
        }
    }
    // 等上游首事件通过所有重试判断，才接收输入。超限或来源不明时连视频快照也不创建。
    pub fn accept_input(&mut self, take: impl FnOnce() -> Value) {
        if !self.overflow {
            self.input = items(take());
        }
    }
    pub fn append_tools(&mut self, response: &Value, done: &[Value], next: &Value) {
        if self.overflow {
            return;
        }
        let mut output = list(&response["output"]);
        if output.is_empty() {
            output = done;
        }
        // store=false 的新请求已带完整前缀，只追加本次新产生的工具结果。
        let input = list(&next["input"]);
        let from = input
            .iter()
            .rposition(|v| {
                !matches!(
                    s(v, "type"),
                    "video_read_call_output" | "video_metadata_call_output"
                )
            })
            .map_or(0, |i| i + 1);
        for item in output.iter().chain(&input[from..]) {
            self.bytes = self.bytes.saturating_add(size(item));
            if self.bytes > LIMIT {
                self.overflow = true;
                self.input.clear();
                break;
            }
            self.input.push(item.clone());
        }
    }
    pub fn observe(&mut self, v: &mut Value) {
        if self.overflow {
            return;
        }
        match s(v, "type") {
            "response.output_text.delta" => {
                let text = s(v, "delta");
                if self.bytes + self.text.len() + text.len() <= LIMIT {
                    self.text.push_str(text);
                } else {
                    self.overflow = true;
                }
            }
            "response.function_call_arguments.delta" => self.pending_tool = true,
            "response.output_item.done" if v["item"].is_object() => {
                self.output_bytes += size(&v["item"]);
                if self.bytes + self.output_bytes <= LIMIT {
                    self.output.push(v["item"].take());
                } else {
                    self.overflow = true;
                }
            }
            _ => (),
        }
    }
    pub fn finish(mut self, v: &mut Value, prior: &mut Option<Last>) -> Option<Last> {
        let response = v.get_mut("response")?;
        let id = s(response, "id");
        if self.overflow || id.is_empty() || id.len() > 512 {
            return None;
        }
        let id = id.to_owned();
        if !list(&response["output"]).is_empty() {
            self.output_bytes = size(&response["output"]);
            if self.bytes + self.output_bytes > LIMIT {
                return None;
            }
            self.output = items(response["output"].take());
        } else {
            if self.pending_tool
                && !self
                    .output
                    .iter()
                    .any(|item| item["type"] == "function_call")
            {
                return None;
            }
            if !self.text.is_empty() && !self.output.iter().any(|item| item["role"] == "assistant")
            {
                let mut item = json!({"role":"assistant","content":[{"type":"output_text"}]});
                item["content"][0]["text"] = Value::String(self.text);
                self.output_bytes += size(&item);
                self.output.push(item);
            }
        }
        if self.bytes + self.output_bytes > LIMIT {
            return None;
        }
        let mut history = if self.prepend_prior {
            let mut history = prior.take()?.items;
            history.append(&mut self.input);
            history
        } else {
            self.input
        };
        history.extend(self.output);
        Some(Last {
            id,
            items: history,
            bytes: self.bytes + self.output_bytes,
        })
    }
}

pub(super) fn expand(body: &mut Value, previous: &[Value]) {
    let mut full = previous.to_vec();
    full.extend(items(body["input"].take()));
    body["input"] = Value::Array(full);
    remove(body, "previous_response_id");
}

pub(super) fn next_window(headers: &HeaderMap, meta: &Value) -> Option<String> {
    let old = header_text(headers, "x-codex-window-id");
    let current = s(meta, "x-codex-window-id");
    let (identity, number) = old.split_once(':')?;
    let (next_id, next) = current.split_once(':')?;
    let valid = |s: &str| {
        s.len() <= 10
            && !s.is_empty()
            && (s == "0" || !s.starts_with('0'))
            && s.bytes().all(|b| b.is_ascii_digit())
    };
    if identity.is_empty()
        || identity.len() > 128
        || !identity
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
        || identity != next_id
        || !valid(number)
        || !valid(next)
        || next.parse::<u64>().ok()? <= number.parse::<u64>().ok()?
    {
        return None;
    }
    let mut matched = false;
    for (a, b) in [("session-id", "session_id"), ("thread-id", "thread_id")] {
        let expected = [header_text(headers, a), header_text(headers, b)]
            .into_iter()
            .find(|v| !v.is_empty())
            .unwrap_or("");
        if !expected.is_empty() && !meta[b].is_null() && meta[b] != expected {
            return None;
        }
        matched |= expected == identity && meta[b] == expected;
    }
    matched.then(|| current.to_owned())
}
