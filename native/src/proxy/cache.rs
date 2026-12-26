//! 仅保存有限期内的摘要和经授权的对照编号，不存消息正文或完整请求。
use super::metrics::Metrics;
use super::*;
use regex::Regex;
use sha2::{Digest, Sha256};
use std::{borrow::Cow, collections::HashSet, sync::LazyLock};

const LIFETIME: Duration = Duration::from_secs(30 * 60);
static SALT: LazyLock<[u8; 32]> = LazyLock::new(rand::random);

fn fingerprint<T: serde::Serialize + ?Sized>(v: &T) -> String {
    let mut hash = Sha256::new().chain_update(*SALT);
    let _ = serde_json::to_writer(&mut hash, v);
    hex::encode(hash.finalize())
}
pub(super) fn session(headers: &HeaderMap, body: &Value) -> Option<String> {
    let thread = ["thread_id", "thread-id", "x-thread-id", "conversation_id"]
        .into_iter()
        .map(|k| header_text(headers, k))
        .find(|id| !id.is_empty())
        .unwrap_or_default();
    let meta = &body["client_metadata"];
    let mut ids = Vec::new();
    for id in [
        routing::identity(headers),
        thread,
        s(meta, "session_id"),
        s(meta, "thread_id"),
    ]
    .into_iter()
    .map(str::trim)
    {
        if !id.is_empty() && !ids.contains(&id) {
            ids.push(id);
        }
    }
    (!ids.is_empty()).then(|| routing::digest(&ids))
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
fn comparison(input: &Value) -> Cow<'_, Value> {
    let mut result = Cow::Borrowed(input);
    for (i, v) in list(input).iter().enumerate() {
        if v["type"] == "additional_tools" && v["tools"].is_array() && v.get("id").is_some() {
            remove(&mut result.to_mut()[i], "id");
        }
    }
    result
}
fn points(input: &Value) -> Vec<Point> {
    let mut prefix = Sha256::new().chain_update(*SALT);
    let mut result = Vec::new();
    for (i, item) in list(input).iter().take(32).enumerate() {
        if item["type"] == "additional_tools" {
            let _ = serde_json::to_writer(&mut prefix, item);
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
fn marked(input: &Value) -> bool {
    list(input).iter().any(|v| {
        !v["prompt_cache_breakpoint"].is_null()
            || list(&v["content"])
                .iter()
                .any(|part| !part["prompt_cache_breakpoint"].is_null())
    })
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
    pub session: Option<String>,
    logging: bool,
    ordinal: u64,
    previous: Option<Arc<Baseline>>,
    frame: Option<Baseline>,
    track_id: bool,
    blocked: HashSet<&'static str>,
}
impl Monitor {
    pub fn new(core: &Core, session: Option<String>, logging: bool) -> Self {
        let ordinal = core.proxy.0.cache.ordinal.fetch_add(1, Ordering::Relaxed) + 1;
        Self {
            session,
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
            .session
            .as_deref()
            .and_then(|key| core.proxy.0.cache.history.lock().get(key).cloned());
        let expired = last.as_ref().is_some_and(|f| f.time.elapsed() >= LIFETIME);
        self.previous = last.filter(|f| !expired && f.ordinal < self.ordinal);
        let prev = self.previous.as_deref();
        let window = body["client_metadata"]["x-codex-window-id"]
            .as_str()
            .filter(|v| !v.is_empty() && v.len() <= 192)
            .map(fingerprint);
        let changed = prev
            .and_then(|p| p.window.as_ref())
            .zip(window.as_ref())
            .is_some_and(|(a, b)| a != b);
        let same = prev.filter(|f| !changed && f.scope == scope && f.model == model);
        let mut trace = json!({"diagnostic":"off","breakpoint":"off","signals":[],
            "continuity":if self.session.is_none(){"anonymous"}else if prev.is_some(){"same"}else if expired{"expired"}else{"first"}});
        if changed {
            signal(&mut trace, "compacted");
        }
        if let Some(key) = candidate.filter(|key| {
            self.blocked.is_empty() || same.is_some_and(|f| f.filled && f.key == fingerprint(key))
        }) {
            patch.key = true;
            body["prompt_cache_key"] = json!(key);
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
        let comparable = self.session.is_some()
            && body["previous_response_id"].is_null()
            && body["conversation"].is_null()
            && body["prompt"].is_null()
            && within_budget(body);
        let opts = &body["prompt_cache_options"];
        let client_mark = opts["mode"] == "explicit" || marked(&body["input"]);
        let comparable_input = if comparable {
            comparison(&body["input"])
        } else {
            Cow::Owned(Value::Null)
        };
        let parts = list(&comparable_input);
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
                points(&comparable_input)
            } else {
                Vec::new()
            },
            tools: if comparable {
                fingerprint(&(
                    &body["tools"],
                    parts
                        .iter()
                        .filter(|v| v["type"] == "additional_tools")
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
            compaction: None,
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
            frame.count = comparable_input.as_array().map(Vec::len);
            frame.input_hash = Some(fingerprint(&(&body["instructions"], &*comparable_input)));
            frame.request = Some(fingerprint(&(
                &frame.model,
                &body["instructions"],
                &body["input"],
                &body["tools"],
                &body["tool_choice"],
                &body["reasoning"],
                &body["text"],
                &body["parallel_tool_calls"],
                &body["service_tier"],
                &body["prompt_cache_key"],
            )));
            let compacted = parts
                .iter()
                .filter(|v| matches!(s(v, "type"), "compaction" | "context_compaction"))
                .collect::<Vec<_>>();
            if !compacted.is_empty() {
                frame.compaction = Some(fingerprint(&compacted));
                if prev.and_then(|f| f.compaction.as_ref()) != frame.compaction.as_ref() {
                    signal(&mut trace, "compacted");
                }
            }
            if let Some(f) = same {
                if let Some(hash) = &f.input_hash
                    && f.input_hash != frame.input_hash
                    && !f.count.is_some_and(|n| {
                        parts.len() > n
                            && *hash == fingerprint(&(&body["instructions"], &parts[..n]))
                    })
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
            } else if let Some(id) = same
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
            } else if let Some(f) = same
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
                json!(same.and_then(|p| p.response_id.as_ref()));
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
        if retry::has_result(v)
            || !v["response"].is_null()
            || !v["error"]["response"].is_null()
            || (stream && v["type"] != "error" && !v["error"].is_object())
        {
            return false;
        }
        rejection(v, stream).is_some_and(|option| self.pause(core, log, option))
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
        if m.failed.is_some()
            || !matches!(log["statusCode"].as_u64(), Some(200..=299))
            || m.terminal.is_some_and(|v| v != "completed")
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
        if m.terminal == Some("completed")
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
            if prev.cached.unwrap_or_default() > 0 && frame.cached == Some(0) {
                signal(&mut trace, "lost_read");
            }
        }
        log["nativeCache"] = trace;
        let Some(session) = self.session.as_deref() else {
            return;
        };
        if !self.logging && !self.track_id && frame.points.is_empty() && !frame.filled {
            return;
        }
        let store = &core.proxy.0.cache;
        let mut map = store.history.lock();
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
