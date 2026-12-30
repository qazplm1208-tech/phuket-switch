//! 仅保存有限期内的摘要和经授权的对照编号，不存消息正文或完整请求。
use super::metrics::Metrics;
use super::*;
use regex::Regex;
use serde::{Serialize, Serializer};
use sha2::{Digest, Sha256};
use std::{collections::HashSet, sync::LazyLock};

const LIFETIME: Duration = Duration::from_secs(30 * 60);
static SALT: LazyLock<[u8; 32]> = LazyLock::new(rand::random);

fn fingerprint<T: serde::Serialize + ?Sized>(v: &T) -> String {
    let mut hash = Sha256::new().chain_update(*SALT);
    let _ = serde_json::to_writer(&mut hash, v);
    hex::encode(hash.finalize())
}
pub(super) fn session(headers: &HeaderMap, body: &Value) -> Option<String> {
    let meta = &body["client_metadata"];
    session_ids(headers, s(meta, "session_id"), s(meta, "thread_id"))
}
pub(super) fn session_ids(headers: &HeaderMap, ms: &str, mt: &str) -> Option<String> {
    let first = |keys: &[&str]| {
        keys.iter()
            .map(|k| header_text(headers, k))
            .find(|id| !id.is_empty())
            .unwrap_or_default()
    };
    let sid = first(&[
        "session-id",
        "session_id",
        "x-session-id",
        "x-claude-code-session-id",
    ]);
    let tid = first(&["thread_id", "thread-id", "x-thread-id", "conversation_id"]);
    let (ms, mt) = (ms.trim(), mt.trim());
    // 来源可变，角色不变。冲突时保留各自位置，不把两个线程折叠到共享的会话上。
    if (!sid.is_empty() && !ms.is_empty() && sid != ms)
        || (!tid.is_empty() && !mt.is_empty() && tid != mt)
    {
        return Some(routing::digest(&[sid, ms, tid, mt]));
    }
    let mut ids: Vec<_> = [sid, ms, tid, mt]
        .into_iter()
        .filter(|v| !v.is_empty())
        .collect();
    ids.dedup();
    (!ids.is_empty()).then(|| routing::digest(&ids))
}

pub(super) fn window_hash(header: &str, meta: &Value) -> Option<String> {
    let valid = |v: &&str| !v.is_empty() && v.len() <= 192;
    let h = Some(header).filter(valid);
    let m = meta["x-codex-window-id"].as_str().filter(valid);
    // 不让旧的正文遮住新请求头，反之亦然；摘要只用于本进程内比较。
    match (h, m) {
        (Some(h), Some(m)) if h != m => Some(fingerprint(&[h, m])),
        _ => h.or(m).map(fingerprint),
    }
}
pub(super) fn rejection(v: &Value, stream: bool) -> Option<&'static str> {
    static INVALID: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new("(?i)invalid|unknown|unsupported|not support|not allowed|unrecognized|not permitted|不支持|无效").unwrap()
    });
    if stream {
        let status = retry::status(v);
        if !matches!(status, 400 | 422) && !(status == 0 && retry::invalid_parameter(v)) {
            return None;
        }
    }
    let e = retry::detail(v);
    let detail = format!("{} {} {}", s(e, "type"), s(e, "code"), s(e, "message"));
    if !INVALID.is_match(&detail) {
        return None;
    }
    let param = s(e, "param").trim();
    let field = if param.is_empty() {
        detail.as_str()
    } else {
        param
    }
    .to_ascii_lowercase();
    let word = |f: &str| {
        field.match_indices(f).any(|(i, _)| {
            let after = field[i + f.len()..].bytes().next();
            after.is_none_or(|ch| !ch.is_ascii_alphanumeric() && ch != b'_')
        })
    };
    if word("prompt_cache_breakpoint") {
        return Some("breakpoints");
    }
    if word("prompt_cache_key") {
        return Some("sessionKey");
    }
    if word("comparison_response_id")
        || (word("prompt_cache_options")
            && !field.contains("prompt_cache_options.")
            && !field.contains("prompt_cache_options["))
    {
        return Some("diagnostics");
    }
    None
}

#[derive(Default)]
pub(super) struct Store {
    history: Mutex<HashMap<String, Arc<Baseline>>>,
    ordinal: AtomicU64,
    floor: AtomicU64,
    pub profiles: Mutex<()>,
    pub probe: tokio::sync::Mutex<()>,
}
impl Store {
    pub fn clear(&self) {
        let mut map = self.history.lock();
        self.floor
            .store(self.ordinal.load(Ordering::Relaxed), Ordering::Relaxed);
        map.clear();
    }
}
struct Point {
    item: usize,
    part: usize,
    hash: [u8; 32],
}
struct Baseline {
    ordinal: u64,
    time: Instant,
    provider: String,
    scope: String,
    model: String,
    response_id: Option<String>,
    response_hash: Option<String>,
    reported: Option<String>,
    tier: Option<String>,
    transport: String,
    input: Option<u64>,
    cached: Option<u64>,
    key: String,
    filled: bool,
    window: Option<String>,
    context: Option<String>,
    points: Vec<Point>,
    options: String,
    tools: String,
    request: Option<String>,
    input_hash: Option<String>,
    count: Option<usize>,
    compaction: Option<String>,
}
fn within_budget(v: &Value) -> bool {
    fn count(v: &Value, remaining: &mut usize, nodes: &mut usize, level: u8) -> bool {
        if level > 40 || *nodes == 0 {
            return false;
        }
        *nodes -= 1;
        match v {
            Value::String(text) => {
                if text.len() > *remaining {
                    return false;
                }
                *remaining -= text.len();
                true
            }
            Value::Object(o) => o.values().all(|v| count(v, remaining, nodes, level + 1)),
            Value::Array(a) => a.iter().all(|v| count(v, remaining, nodes, level + 1)),
            _ => true,
        }
    }
    let mut size = 2 * 1024 * 1024;
    let mut nodes = 50_000;
    count(v, &mut size, &mut nodes, 0)
}
// 仅借用当前消息。比较时忽略工具清单的外层编号，不为删除它克隆整份历史。
struct Comparison<'a> {
    item: &'a Value,
    id: Option<&'a Value>,
}
fn comparison(item: &Value) -> Comparison<'_> {
    let id = if item["type"] == "additional_tools" && item["tools"].is_array() {
        item.get("id")
    } else {
        None
    };
    Comparison { item, id }
}
impl Serialize for Comparison<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error> {
        if self.id.is_none() {
            return self.item.serialize(serializer);
        }
        // preserve_order 下原来的 Map::remove 用末字段填补 id 的位置，不能简单跳过它。
        let mut fields = self.item.as_object().expect("带编号的工具清单").iter();
        let last = fields.next_back().expect("工具清单含编号");
        serializer.collect_map(fields.map(
            |(key, value)| {
                if key == "id" { last } else { (key, value) }
            },
        ))
    }
}

struct InputFingerprints<'a> {
    full: String,
    prefix: Option<String>,
    tool_ids: Vec<(usize, usize, &'a Value)>,
}
fn input_fingerprints(body: &Value, previous_count: Option<usize>) -> InputFingerprints<'_> {
    // 与原来的 [指令, [消息...]] 序列化字节一致；在旧消息边界只复制摘要状态。
    let mut state = Sha256::new().chain_update(*SALT).chain_update(b"[");
    let _ = serde_json::to_writer(&mut state, &body["instructions"]);
    state.update(b",");
    let mut prefix = None;
    let mut tool_ids = Vec::new();
    if let Some(items) = body["input"].as_array() {
        state.update(b"[");
        for (i, item) in items.iter().enumerate() {
            if previous_count == Some(i) {
                prefix = Some(hex::encode(state.clone().chain_update(b"]]").finalize()));
            }
            if i > 0 {
                state.update(b",");
            }
            let view = comparison(item);
            if let Some(id) = view.id {
                // 保存消息位置、原字段位置及编号的借用，足以区分原始输入；这些引用不会进入历史。
                let fields = item.as_object().expect("带编号的工具清单");
                let pos = fields
                    .keys()
                    .position(|k| k == "id")
                    .expect("工具清单含编号");
                tool_ids.push((i, pos, id));
            }
            let _ = serde_json::to_writer(&mut state, &view);
        }
        state.update(b"]");
    } else {
        let _ = serde_json::to_writer(&mut state, &body["input"]);
    }
    InputFingerprints {
        full: hex::encode(state.chain_update(b"]").finalize()),
        prefix,
        tool_ids,
    }
}
fn points(input: &Value) -> Vec<Point> {
    let mut prefix = Sha256::new().chain_update(*SALT);
    let mut result = Vec::new();
    for (i, item) in list(input).iter().take(32).enumerate() {
        if item["type"] == "additional_tools" {
            let _ = serde_json::to_writer(&mut prefix, &comparison(item));
            continue;
        }
        if !matches!(s(item, "role"), "developer" | "user")
            || !matches!(s(item, "type"), "" | "message")
            || !item["content"].is_array()
        {
            break;
        }
        let Some(obj) = item.as_object() else {
            break;
        };
        for (k, v) in obj {
            if k != "content" {
                let _ = serde_json::to_writer(&mut prefix, &(k, v));
            }
        }
        for (j, part) in list(&item["content"]).iter().enumerate() {
            if part["type"] != "input_text" || !part["text"].is_string() {
                return result;
            }
            let _ = serde_json::to_writer(&mut prefix, part);
            if s(part, "text").encode_utf16().take(1024).count() == 1024 {
                result.push(Point {
                    item: i,
                    part: j,
                    hash: prefix.clone().finalize().into(),
                });
                if result.len() >= 32 {
                    return result;
                }
            }
        }
    }
    result
}
struct InputHints {
    context: Option<String>,
    marked: bool,
    comparable: bool,
    compaction: Option<String>,
}

fn input_hints(body: &Value, identified: bool) -> InputHints {
    // 空串表示本地上下文。外置会话只留加盐摘要，无法确定范围时不与前后轮自动比较。
    let input = list(&body["input"]);
    let conversation = &body["conversation"];
    let mut context = if !body["prompt"].is_null()
        || input.len() > 50_000
        || !matches!(
            body["input"],
            Value::Null | Value::Array(_) | Value::String(_)
        ) {
        None
    } else if conversation.is_null() {
        Some(String::new())
    } else {
        conversation
            .as_str()
            .or_else(|| {
                conversation
                    .as_object()
                    .filter(|v| v.len() == 1)
                    .and_then(|_| conversation["id"].as_str())
            })
            .filter(|id| body["previous_response_id"].is_null() && routing::valid_id(id, 512))
            .map(fingerprint)
    };
    let mut marked = false;
    let mut compacted = Vec::new();
    // 与客户端断点共用一次顶层遍历，不为压缩边界再次序列化整份输入。
    for v in input {
        match s(v, "type") {
            _ if !v.is_object() => context = None,
            "item_reference" => context = None,
            "compaction" | "context_compaction" if context.is_some() => {
                if s(v, "encrypted_content").is_empty() && s(v, "id").is_empty() {
                    context = None;
                } else {
                    compacted.push(v);
                }
            }
            _ => {}
        }
        marked = marked
            || !v["prompt_cache_breakpoint"].is_null()
            || list(&v["content"])
                .iter()
                .any(|part| !part["prompt_cache_breakpoint"].is_null());
    }
    let comparable = identified
        && context.as_deref() == Some("")
        && body["previous_response_id"].is_null()
        && within_budget(body);
    if !compacted.is_empty() && !comparable {
        context = None;
    }
    InputHints {
        context,
        marked,
        comparable,
        compaction: (comparable && !compacted.is_empty()).then(|| fingerprint(&compacted)),
    }
}
fn signal(trace: &mut Value, name: &str) {
    if let Some(signals) = trace["signals"].as_array_mut()
        && !signals.iter().any(|v| v == name)
    {
        signals.push(json!(name));
    }
}

#[derive(Default)]
pub(super) struct Patch {
    key: bool,
    compare: bool,
    had_options: bool,
    point: Option<(usize, usize)>,
}
impl Patch {
    pub fn any(&self) -> bool {
        self.key || self.compare || self.point.is_some()
    }
    // 对原对象打补丁后序列化并撤销，避免为重试、视频和历史重复克隆大请求。
    pub fn restore(self, body: &mut Value) {
        if self.key {
            remove(body, "prompt_cache_key");
        }
        if self.compare {
            if self.had_options {
                remove(&mut body["prompt_cache_options"], "comparison_response_id");
            } else {
                remove(body, "prompt_cache_options");
            }
        }
        if let Some((i, j)) = self.point {
            remove(
                &mut body["input"][i]["content"][j],
                "prompt_cache_breakpoint",
            );
        }
    }
}
pub(super) struct Monitor {
    session: Option<String>,
    pub history_key: Option<String>,
    pub window: Option<String>,
    logging: bool,
    ordinal: u64,
    previous: Option<Arc<Baseline>>,
    frame: Option<Baseline>,
    track_id: bool,
    blocked: HashSet<&'static str>,
}
impl Monitor {
    pub fn new(core: &Core, session: Option<String>, logging: bool, client: &str) -> Self {
        let ordinal = core.proxy.0.cache.ordinal.fetch_add(1, Ordering::Relaxed) + 1;
        Self {
            // 固定入口仅参与本地历史和日志归属，不能改变上游使用的会话指纹。
            history_key: session.as_ref().map(|id| format!("{client}:{id}")),
            session,
            window: None,
            logging,
            ordinal,
            previous: None,
            frame: None,
            track_id: false,
            blocked: HashSet::new(),
        }
    }
    pub fn reset(&mut self) {
        self.previous = None;
        self.frame = None;
        self.track_id = false;
    }
    pub fn prepare(
        &mut self,
        core: &Core,
        p: &Value,
        body: &mut Value,
        log: &mut Value,
        switched: bool,
        allow: bool,
    ) -> Patch {
        self.reset();
        remove(log, "nativeCache");
        let mut patch = Patch::default();
        if switched
            && body["prompt_cache_options"]
                .get("comparison_response_id")
                .is_some()
        {
            remove(&mut body["prompt_cache_options"], "comparison_response_id");
            if body["prompt_cache_options"]
                .as_object()
                .is_some_and(|o| o.is_empty())
            {
                remove(body, "prompt_cache_options");
            }
        }
        let model = s(body, "model").to_owned();
        if model.is_empty()
            || body["generate"] == false
            || body["prompt_cache_options"]["prewarm"] == true
        {
            return patch;
        }
        let scope = profile::scope(p);
        let enabled = allow
            && !switched
            && body["service_tier"] != "ultrafast"
            && profile::eligible(p, &model);
        let policy = if enabled && self.session.is_some() {
            profile::policy(core, &scope, &model).unwrap_or_else(
                |_| json!({"diagnostics":false,"breakpoints":false,"sessionKey":false}),
            )
        } else {
            Value::Null
        };
        let diagnostic = enabled
            && !self.blocked.contains("diagnostics")
            && profile::enabled(p, &policy, "diagnostics");
        let breakpoint = enabled
            && !self.blocked.contains("breakpoints")
            && profile::enabled(p, &policy, "breakpoints");
        let candidate = if enabled
            && speed::astra(&model)
            && speed::only_astra(p)
            && routing::phuket(s(p, "baseUrl"))
            && policy["sessionKey"] != false
            && !self.blocked.contains("sessionKey")
            && body.get("prompt_cache_key").is_none()
        {
            self.session.as_ref().map(|session| {
                format!(
                    "ps_{}",
                    &routing::digest(&(
                        "ps-astra-v1",
                        &p["id"],
                        &p["phuketGroupId"],
                        &model,
                        &log["appType"],
                        session
                    ))[..32]
                )
            })
        } else {
            None
        };
        if !self.logging
            && !diagnostic
            && !breakpoint
            && candidate.is_none()
            && self.blocked.is_empty()
        {
            return patch;
        }
        let last = self
            .history_key
            .as_deref()
            .and_then(|key| core.proxy.0.cache.history.lock().get(key).cloned());
        let expired = last.as_ref().is_some_and(|f| f.time.elapsed() >= LIFETIME);
        let prior = last.filter(|f| !expired && f.ordinal < self.ordinal);
        let window = self
            .window
            .clone()
            .or_else(|| window_hash("", &body["client_metadata"]));
        let changed = prior.as_deref().is_some_and(|p| p.window != window);
        let route = prior
            .as_deref()
            .is_some_and(|f| !changed && f.scope == scope && f.model == model);
        // 已接受的会话键仍按原线路判断，不随自动诊断的范围变化。
        if let Some(key) = candidate.filter(|key| {
            self.blocked.is_empty()
                || route
                    && prior
                        .as_deref()
                        .is_some_and(|f| f.filled && f.key == fingerprint(key))
        }) {
            patch.key = true;
            body["prompt_cache_key"] = json!(key);
        }
        let mut hints = input_hints(body, self.session.is_some());
        self.previous = prior.filter(|p| hints.context.is_some() && p.context == hints.context);
        let prev = self.previous.as_deref();
        let same = prev.filter(|_| route);
        // 续接只携带增量，未重发压缩项不表示换窗。主动提交压缩项时不能继承旧摘要。
        if let Some(f) = same
            && f.response_id.is_some()
            && f.response_id.as_deref() == body["previous_response_id"].as_str()
        {
            hints.compaction.clone_from(&f.compaction);
        }
        let changed_compaction =
            prev.and_then(|p| p.compaction.as_ref()) != hints.compaction.as_ref();
        let reusable = same.filter(|_| !changed_compaction);
        let mut trace = json!({"diagnostic":"off","breakpoint":"off","signals":[],
            "continuity":if self.session.is_none(){"anonymous"}else if prev.is_some(){"same"}else if expired{"expired"}else{"first"}});
        if changed || changed_compaction {
            signal(&mut trace, "compacted");
        }
        if patch.key {
            trace["sessionKey"] = json!("added");
        } else if body.get("prompt_cache_key").is_some() {
            trace["sessionKey"] = json!("client");
        }
        if self.blocked.contains("sessionKey") {
            trace["sessionKey"] = json!("rejected");
        }
        if let Some(f) = prev {
            if let Some(hash) = &f.response_hash
                && let Some(id) = body["previous_response_id"].as_str()
            {
                if *hash == fingerprint(id) {
                    trace["continuity"] = json!("linked");
                } else {
                    trace["continuity"] = json!("branch");
                    signal(&mut trace, "branch");
                }
            }
            if f.scope != scope {
                signal(&mut trace, "provider");
            }
            if f.model != model {
                signal(&mut trace, "model");
            }
        }
        let comparable = hints.comparable;
        let opts = &body["prompt_cache_options"];
        let client_mark = opts["mode"] == "explicit" || hints.marked;
        let input = &body["input"];
        let mut frame = Baseline {
            ordinal: self.ordinal,
            time: Instant::now(),
            provider: s(p, "id").to_owned(),
            scope,
            model,
            window,
            key: fingerprint(&body["prompt_cache_key"]),
            filled: patch.key,
            points: if breakpoint && comparable && !client_mark {
                points(input)
            } else {
                Vec::new()
            },
            tools: if comparable {
                fingerprint(&(
                    &body["tools"],
                    list(input)
                        .iter()
                        .filter(|v| v["type"] == "additional_tools")
                        .map(comparison)
                        .collect::<Vec<_>>(),
                ))
            } else {
                String::new()
            },
            options: String::new(),
            reported: None,
            response_id: None,
            response_hash: None,
            tier: None,
            transport: String::new(),
            input: None,
            cached: None,
            request: None,
            input_hash: None,
            count: None,
            compaction: hints.compaction,
            context: hints.context,
        };
        if !frame.points.is_empty() {
            frame.options = fingerprint(&(
                &body["instructions"],
                &body["tool_choice"],
                &body["parallel_tool_calls"],
                &body["text"],
                &body["reasoning"],
                &body["service_tier"],
            ));
        }
        if self.logging && comparable {
            frame.count = input.as_array().map(Vec::len);
            let hashes = input_fingerprints(body, same.and_then(|f| f.count));
            // 输入和工具摘要已包含指令、比较视图和顶层工具。计量对照还必须区分原始编号。
            frame.request = Some(fingerprint(&(
                &frame.model,
                &hashes.full,
                &hashes.tool_ids,
                &frame.tools,
                &body["tool_choice"],
                &body["reasoning"],
                &body["text"],
                &body["parallel_tool_calls"],
                &body["service_tier"],
                &body["prompt_cache_key"],
            )));
            frame.input_hash = Some(hashes.full);
            if let Some(f) = same {
                if f.input_hash.is_some()
                    && f.input_hash != frame.input_hash
                    && f.input_hash != hashes.prefix
                {
                    signal(&mut trace, "prefix");
                }
                if !f.tools.is_empty() && f.tools != frame.tools {
                    signal(&mut trace, "tools");
                }
            }
        }
        if same.is_some_and(|p| p.key != frame.key) {
            signal(&mut trace, "cache_key");
        }
        self.track_id = self.session.is_some() && diagnostic;
        let options_ok = body.get("prompt_cache_options").is_none() || opts.is_object();
        if opts.get("comparison_response_id").is_some() {
            trace["diagnostic"] = json!("client");
        } else if diagnostic && self.blocked.is_empty() {
            if self.session.is_none() {
                trace["diagnostic"] = json!("anonymous");
            } else if let Some(id) = reusable
                .filter(|p| p.key == frame.key)
                .and_then(|p| p.response_id.as_ref())
                && options_ok
                && (body["previous_response_id"].is_null() || body["previous_response_id"] == *id)
            {
                patch.compare = true;
                patch.had_options = opts.is_object();
                trace["diagnostic"] = json!("sent");
            } else {
                trace["diagnostic"] = json!("baseline");
            }
        }
        if client_mark {
            trace["breakpoint"] = json!("client");
        } else if breakpoint && self.blocked.is_empty() {
            if self.session.is_none()
                || frame.points.is_empty()
                || !options_ok
                || !matches!(s(opts, "mode"), "" | "implicit")
                || !matches!(s(opts, "ttl"), "" | "30m")
            {
                trace["breakpoint"] = json!("skipped");
            } else if let Some(f) = reusable
                && f.input.unwrap_or_default() >= 1024
                && f.tools == frame.tools
                && f.key == frame.key
                && f.options == frame.options
                && let Some(point) = frame
                    .points
                    .iter()
                    .rev()
                    .find(|pt| f.points.iter().any(|prev| prev.hash == pt.hash))
            {
                patch.point = Some((point.item, point.part));
                trace["breakpoint"] = json!("added");
            } else {
                trace["breakpoint"] = json!("waiting");
            }
        }
        if self.blocked.contains("diagnostics") {
            trace["diagnostic"] = json!("rejected");
        }
        if self.blocked.contains("breakpoints") {
            trace["breakpoint"] = json!("rejected");
        }
        if patch.compare {
            body["prompt_cache_options"]["comparison_response_id"] =
                json!(reusable.and_then(|p| p.response_id.as_ref()));
        }
        if let Some((i, j)) = patch.point {
            body["input"][i]["content"][j]["prompt_cache_breakpoint"] = json!({"mode":"explicit"});
        }
        log["nativeCache"] = trace;
        self.frame = Some(frame);
        patch
    }
    fn pause(&mut self, core: &Core, log: &mut Value, option: &'static str) -> bool {
        let Some(frame) = &self.frame else {
            return false;
        };
        let (key, expected) = match option {
            "diagnostics" => ("diagnostic", "sent"),
            "breakpoints" => ("breakpoint", "added"),
            "sessionKey" => ("sessionKey", "added"),
            _ => return false,
        };
        if log["nativeCache"][key] != expected || !self.blocked.insert(option) {
            return false;
        }
        let _ = profile::pause(core, &frame.provider, &frame.scope, &frame.model, option);
        log["nativeCache"][key] = json!("rejected");
        self.blocked.len() == 1
    }
    pub fn reject(&mut self, core: &Core, log: &mut Value, v: &Value, stream: bool) -> bool {
        if retry::has_result(v) || (stream && v["type"] != "error" && !v["error"].is_object()) {
            return false;
        }
        let Some(option) = rejection(v, stream) else {
            return false;
        };
        if retry::current_response(v) {
            log["retryBlocked"] = json!("uncertain");
            return false;
        }
        v["response"].is_null() && v["error"]["response"].is_null() && self.pause(core, log, option)
    }
    pub fn finish(&mut self, core: &Core, log: &mut Value, m: &Metrics) {
        if !log["nativeCache"].is_object() {
            return;
        }
        if let Some(option) = m.rejected {
            self.pause(core, log, option);
        }
        let Some(mut frame) = self.frame.take() else {
            return;
        };
        let mut trace = std::mem::take(&mut log["nativeCache"]);
        if let Some(d) = &m.diagnostic {
            trace["result"] = d.clone();
        }
        if let Some(n) = m.written {
            trace["writeTokens"] = json!(n);
        }
        if log["failoverCount"].as_u64().unwrap_or_default() > 0 {
            signal(&mut trace, "failover");
        }
        if s(log, "fallbackReason").starts_with("ws_") {
            signal(&mut trace, "ws_fallback");
        }
        if let Some(tier) = &m.tier
            && let Some(requested) = log["serviceTier"].as_str()
            && tier != requested
            && !(tier == "fast" && requested == "priority")
        {
            signal(&mut trace, "tier_mismatch");
        }
        if !m.cache_complete()
            || !matches!(log["statusCode"].as_u64(), Some(200..=299))
            || !matches!(s(log, "outcome"), "" | "completed")
        {
            log["nativeCache"] = trace;
            return;
        }
        frame.input = m.input;
        frame.cached = m.cached;
        frame.transport = s(log, "upstreamTransport").to_owned();
        frame.tier = m.tier.clone();
        frame.reported = m.model.clone();
        frame.time = Instant::now();
        if frame.context.is_some()
            && let Some(id) = &m.response_id
        {
            if self.track_id {
                frame.response_id = Some(id.clone());
            }
            if self.logging {
                frame.response_hash = Some(fingerprint(id));
            }
        }
        if let Some(prev) = self.previous.as_ref() {
            if let Some(t) = &prev.tier {
                trace["previousTier"] = json!(t);
            }
            if !prev.transport.is_empty() {
                trace["previousTransport"] = json!(prev.transport);
            }
            if let Some(n) = prev.input {
                trace["previousInput"] = json!(n);
            }
            if let Some(n) = prev.cached {
                trace["previousCached"] = json!(n);
            }
            if prev.tier.is_some() && frame.tier.is_some() && prev.tier != frame.tier {
                signal(&mut trace, "tier");
            }
            if prev.transport != frame.transport {
                signal(&mut trace, "transport");
            }
            if prev.reported.is_some()
                && frame.reported.is_some()
                && prev.reported != frame.reported
            {
                signal(&mut trace, "model");
            }
            if frame.request.is_some()
                && prev.request == frame.request
                && prev.input.unwrap_or_default() > 0
                && frame.input.unwrap_or_default() > 0
                && frame.input != prev.input
            {
                signal(&mut trace, "metering");
            }
            // 旁路只比较两份有效收据。0/0 占位、孤立读数和同一响应的重复上报都不证明丢失。
            let previous_hit = matches!(
                (prev.input, prev.cached),
                (Some(input), Some(read)) if read > 0 && read <= input
            );
            let missed = frame.input.is_some_and(|n| n > 0) && frame.cached == Some(0);
            let repeated =
                frame.response_hash.is_some() && frame.response_hash == prev.response_hash;
            if previous_hit && missed && !repeated {
                signal(&mut trace, "lost_read");
            }
        }
        log["nativeCache"] = trace;
        let Some(session) = self.history_key.as_deref() else {
            return;
        };
        let store = &core.proxy.0.cache;
        let mut map = store.history.lock();
        // 仅开启断点时，跨到无可标记输入的已完成轮次也要隔开旧断点。
        if !self.logging
            && !self.track_id
            && frame.points.is_empty()
            && !frame.filled
            && !map.contains_key(session)
        {
            return;
        }
        if store.floor.load(Ordering::Relaxed) >= self.ordinal
            || map.get(session).is_some_and(|f| f.ordinal > self.ordinal)
        {
            return;
        }
        if map.len() >= 512 && !map.contains_key(session) {
            map.retain(|_, f| f.time.elapsed() < LIFETIME);
            if map.len() >= 512
                && let Some(key) = map
                    .iter()
                    .min_by_key(|(_, f)| f.time)
                    .map(|(k, _)| k.clone())
            {
                map.remove(&key);
            }
        }
        map.insert(session.to_owned(), Arc::new(frame));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn comparison_and_all_prefixes_keep_original_json_bytes() {
        let body = json!({"instructions":"含转义\n与表情🧭","input":[
            {"id":"首","type":"additional_tools","tools":[{"id":"内部"}],"role":"developer"},
            {"type":"additional_tools","id":null,"role":"developer","tools":[]},
            {"type":"additional_tools","tools":[],"id":"末"},
            {"type":"additional_tools","tools":{},"id":"类型不符应保留"},
            {"type":"additional_tools","tools":[]},
            {"type":"function_call_output","id":"原编号","output":"换行\n及引号\""},
            {"role":"user","content":[{"type":"input_text","text":"继续"}]}
        ]});
        // 仅在测试中复用旧版的克隆删除法，逐字节核对投影、完整摘要和所有可追加边界。
        let mut old = list(&body["input"]).to_vec();
        for (item, raw) in old.iter_mut().zip(list(&body["input"])) {
            if item["type"] == "additional_tools" && item["tools"].is_array() {
                remove(item, "id");
            }
            assert_eq!(
                serde_json::to_vec(&comparison(raw)).unwrap(),
                serde_json::to_vec(item).unwrap()
            );
        }
        for n in 0..=old.len() {
            let hashes = input_fingerprints(&body, Some(n));
            assert_eq!(hashes.full, fingerprint(&(&body["instructions"], &old)));
            assert_eq!(
                hashes.prefix,
                (n < old.len()).then(|| fingerprint(&(&body["instructions"], &old[..n])))
            );
            assert_eq!(hashes.tool_ids.len(), 3);
        }
        for input in [json!([]), json!(null), json!("普通字符串")] {
            let hashes = input_fingerprints(&json!({"input":input}), Some(0)).full;
            assert_eq!(hashes, fingerprint(&(Value::Null, &input)));
        }
    }
}
