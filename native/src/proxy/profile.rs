//! 原生缓存能力按供应商、实际地址、凭据、分组、模型隔离。仅主动检测接口会生成合成请求。
use super::metrics::{Metrics, Sse};
use super::*;
use regex::Regex;
use std::sync::LazyLock;

pub(super) fn eligible(p: &Value, model: &str) -> bool {
    static MODEL: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?i)^gpt-(?:5\.(?:[6-9]|[0-9]{2,})|[6-9](?:\.[0-9]+)?|[0-9]{2,}(?:\.[0-9]+)?)(?:[-_]|$)").unwrap()
    });
    static SLUG: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"^[A-Za-z0-9][A-Za-z0-9._:/@-]{0,255}$").unwrap());
    p["protocol"] == OPENAI
        && !speed::ultra(p)
        && SLUG.is_match(model)
        && MODEL.is_match(model)
        && speed::virtual_model(&model.to_ascii_lowercase())
            .1
            .is_none()
}
pub(super) fn scope(p: &Value) -> String {
    routing::digest(&(
        &p["id"],
        &p["protocol"],
        &p["phuketGroupId"],
        routing::strip_version(s(p, "baseUrl"), "/v1"),
        &p["apiKey"],
    ))
}
fn manual(p: &Value) -> bool {
    p["manual"].as_bool().unwrap_or_else(|| {
        p.get("sessionKey").is_some() && p["checkedAt"].is_null() && !p["paused"].is_array()
    })
}
fn resume(mut p: Value) -> Value {
    let ms = chrono::Utc::now().timestamp_millis();
    let mut paused = Vec::new();
    if let Some(Value::Array(options)) = remove(&mut p, "paused") {
        for option in options {
            if let Some(name @ ("diagnostics" | "breakpoints" | "sessionKey")) = option.as_str() {
                if p["resumeAt"][name].as_i64().is_some_and(|t| t <= ms) {
                    p[name] = json!(true);
                    remove(&mut p["resumeAt"], name);
                } else {
                    paused.push(option);
                }
            }
        }
        p["paused"] = Value::Array(paused);
    }
    p
}
pub(super) fn policy(core: &Core, scope: &str, model: &str) -> Result<Value> {
    let profiles = core.db.get("nativeCacheProfiles")?;
    Ok(resume(
        list(&profiles)
            .iter()
            .find(|p| p["scope"] == scope && p["model"] == model)
            .cloned()
            .unwrap_or_default(),
    ))
}
fn proof(saved: &Value, option: &str) -> bool {
    if list(&saved["paused"]).iter().any(|v| v == option) {
        return false;
    }
    if option == "diagnostics" {
        let row = &saved["comparison"];
        row["status"] == 200
            && row["problem"].is_null()
            && matches!(s(&row["diagnostic"], "type"), "cache_hit" | "cache_miss")
    } else {
        let row = &saved["marker"];
        let input = row["input"].as_u64().unwrap_or_default();
        let written = row["written"].as_u64().unwrap_or_default();
        let boundary = written.saturating_add(row["cached"].as_u64().unwrap_or_default());
        row["status"] == 200
            && row["problem"].is_null()
            && written > 0
            && boundary >= 1024
            && boundary <= input.saturating_sub(64)
    }
}
pub(super) fn enabled(p: &Value, saved: &Value, option: &str) -> bool {
    saved[option] != false
        && (!routing::phuket(s(p, "baseUrl")) || manual(saved) || proof(saved, option))
}
fn public(p: &Value, saved: Value) -> Value {
    let saved = resume(saved);
    let mut view = json!({"diagnostics":enabled(p,&saved,"diagnostics"),"breakpoints":enabled(p,&saved,"breakpoints")});
    for name in [
        "providerId",
        "model",
        "sessionKey",
        "checkedAt",
        "baseline",
        "comparison",
        "marker",
        "paused",
        "resumeAt",
    ] {
        if let Some(v) = saved.get(name) {
            view[name] = v.clone();
        }
    }
    view
}
pub(super) fn profiles(core: &Core) -> Result<Value> {
    let providers = core.db.snapshot()?;
    let scopes = providers
        .iter()
        .map(|p| (scope(p), p))
        .collect::<HashMap<_, _>>();
    Ok(Value::Array(
        list(&core.db.get("nativeCacheProfiles")?)
            .iter()
            .filter_map(|item| {
                let p = *scopes.get(s(item, "scope"))?;
                (p["id"] == item["providerId"]).then(|| public(p, item.clone()))
            })
            .collect(),
    ))
}
fn selected(core: &Core, params: &Value, setting: bool) -> Result<Value> {
    if params.as_object().is_none_or(|o| {
        o.keys().any(|k| {
            !matches!(k.as_str(), "providerId" | "model")
                && !(setting && matches!(k.as_str(), "sessionKey" | "diagnostics" | "breakpoints"))
        })
    }) || s(params, "providerId").trim().is_empty()
        || s(params, "model").trim().is_empty()
        || (setting
            && (!params["diagnostics"].is_boolean()
                || !params["breakpoints"].is_boolean()
                || params.get("sessionKey").is_some_and(|v| !v.is_boolean())))
    {
        return Err(Error::bad("缓存参数不正确，请选择供应商和模型。"));
    }
    let p = core.db.provider(s(params, "providerId"))?;
    let model = s(params, "model");
    if !eligible(&p, model) || !speed::names(&p).iter().any(|m| m == model) {
        return Err(Error::conflict(
            "请选择普通 OpenAI Responses 供应商及其可用的 GPT-5.6 或更新模型。",
        ));
    }
    Ok(p)
}
fn save(core: &Core, p: &Value, next: Value) -> Result<Value> {
    let mut rows = core.db.get("nativeCacheProfiles")?;
    let a = rows
        .as_array_mut()
        .ok_or_else(|| Error::internal("缓存能力设置损坏。"))?;
    a.retain(|item| item["providerId"] != next["providerId"] || item["model"] != next["model"]);
    a.push(next.clone());
    core.db.set("nativeCacheProfiles", &rows)?;
    Ok(public(p, next))
}
pub(super) fn set(core: &Core, params: Value) -> Result<Value> {
    let _guard = core.proxy.0.cache.profiles.lock();
    let p = selected(core, &params, true)?;
    let key = scope(&p);
    let mut next = policy(core, &key, s(&params, "model"))?;
    if !next.is_object() {
        next = json!({});
    }
    for k in ["providerId", "model", "diagnostics", "breakpoints"] {
        next[k] = params[k].clone();
    }
    next["sessionKey"] = json!(
        params["sessionKey"]
            .as_bool()
            .unwrap_or(params["diagnostics"] == true || params["breakpoints"] == true)
    );
    next["scope"] = json!(key);
    next["manual"] = json!(true);
    remove(&mut next, "paused");
    remove(&mut next, "resumeAt");
    let result = save(core, &p, next)?;
    clear_cache_monitor(core);
    Ok(result)
}
fn mark_paused(next: &mut Value, option: &str) {
    next[option] = json!(false);
    if !next["paused"].is_array() {
        next["paused"] = json!([]);
    }
    if !list(&next["paused"]).iter().any(|v| v == option) {
        next["paused"].as_array_mut().unwrap().push(json!(option));
    }
    if !next["resumeAt"].is_object() {
        next["resumeAt"] = json!({});
    }
    next["resumeAt"][option] = json!(chrono::Utc::now().timestamp_millis() + 86_400_000);
}
pub(super) fn pause(
    core: &Core,
    provider: &str,
    key: &str,
    model: &str,
    option: &str,
) -> Result<()> {
    let _guard = core.proxy.0.cache.profiles.lock();
    let p = core.db.provider(provider)?;
    if scope(&p) != key || !eligible(&p, model) {
        return Ok(());
    }
    let mut next = policy(core, key, model)?;
    if next[option] == false {
        return Ok(());
    }
    if !next.is_object() {
        next = json!({"providerId":provider,"scope":key,"model":model,"diagnostics":true,"breakpoints":true,"manual":false});
    }
    next["manual"] = json!(manual(&next));
    mark_paused(&mut next, option);
    save(core, &p, next)?;
    Ok(())
}

struct Sample {
    result: Value,
    id: Option<String>,
    turn: Option<String>,
}
struct Probe<'a> {
    core: &'a Core,
    provider: &'a Value,
    model: &'a str,
    url: Url,
    key: String,
}
impl Probe<'_> {
    fn validate(&self) -> Result<()> {
        if scope(&self.core.db.provider(s(self.provider, "id"))?) != self.key {
            return Err(Error::conflict("检测期间供应商已变更，请重新检测。"));
        }
        Ok(())
    }
    async fn sample(
        &self,
        id: &str,
        marker: bool,
        compare: Option<&str>,
        turn: Option<&str>,
    ) -> Result<Sample> {
        self.validate()?;
        let mut prefix = json!({"type":"input_text","text":format!("缓存兼容性测试 {id}\n{}"," red green blue yellow white black orange purple".repeat(170))});
        let suffix = if marker {
            prefix["prompt_cache_breakpoint"] = json!({"mode":"explicit"});
            format!("{}\n只回答 OK。", " alpha beta gamma delta".repeat(40))
        } else {
            "只回答 OK。".to_owned()
        };
        let mut body = json!({"model":self.model,"store":false,"stream":false,"max_output_tokens":128,"prompt_cache_key":id,
            "input":[{"role":"developer","content":[prefix]},{"role":"user","content":[{"type":"input_text","text":suffix}]}]});
        if let Some(other) = compare {
            body["prompt_cache_options"] = json!({"comparison_response_id":other});
        }
        if marker {
            body["prompt_cache_options"] = json!({"mode":"explicit"});
        }
        if routing::phuket(self.url.as_str()) {
            routing::attach_identity(&mut body, id);
        }
        let mut req = self
            .core
            .http(self.url.as_str())
            .await
            .post(self.url.clone())
            .bearer_auth(s(self.provider, "apiKey"))
            .header("session_id", id)
            .header("thread_id", id)
            .header(header::CONTENT_TYPE, "application/json");
        if let Some(token) = turn {
            req = req.header("x-codex-turn-state", token);
        }
        let req = transport::payload(req, serde_json::to_vec(&body)?.into());
        let mut sample = Sample {
            result: json!({"status":0}),
            id: None,
            turn: None,
        };
        let run = async {
            let mut response = req.send().await?;
            let status = response.status().as_u16();
            sample.result["status"] = json!(status);
            let turn = header_text(response.headers(), "x-codex-turn-state");
            if !turn.is_empty() && turn.len() <= 8192 {
                sample.turn = Some(turn.to_owned());
            }
            let mut m = Metrics::default();
            let success = (200..300).contains(&status);
            let max = if success { 2 * 1024 * 1024 } else { 32 * 1024 };
            if success && transport::streaming(response.headers()) {
                let mut decoder = Sse::new(max);
                while let Some(chunk) = response.chunk().await? {
                    m.frames(decoder.push(&chunk), 0);
                    if m.terminal.is_some() {
                        break;
                    }
                }
                m.frames(decoder.finish(), 0);
            } else {
                let mut buf = Vec::new();
                while let Some(chunk) = response.chunk().await? {
                    if buf.len() + chunk.len() > max {
                        return Err(Error::upstream("检测响应过大。"));
                    }
                    buf.extend_from_slice(&chunk);
                }
                let value: Value = serde_json::from_slice(&buf).unwrap_or_default();
                if !success {
                    sample.result["problem"] = json!(if matches!(status, 400 | 422)
                        && cache::rejection(&value, false).is_some()
                    {
                        "rejected"
                    } else {
                        "http"
                    });
                    return Ok(());
                }
                m.observe(&value, 0);
            }
            if m.rejected.is_some() {
                sample.result["problem"] = json!("rejected");
            } else if m.terminal != Some("completed") {
                sample.result["problem"] = json!("incomplete");
            } else {
                for (k, v) in [
                    ("input", m.input),
                    ("cached", m.cached),
                    ("written", m.written),
                    ("output", m.tokens),
                ] {
                    if let Some(n) = v {
                        sample.result[k] = json!(n);
                    }
                }
                if let Some(t) = m.tier {
                    sample.result["tier"] = json!(t);
                }
                if let Some(d) = m.diagnostic {
                    sample.result["diagnostic"] = d;
                }
                sample.id = m.response_id;
            }
            Ok::<_, Error>(())
        };
        tokio::select! {
            _=self.core.shutdown.cancelled()=>return Err(cancelled()),
            result=tokio::time::timeout(Duration::from_secs(60),run)=>match result {
                Err(_)=>sample.result["problem"]=json!("timeout"),
                Ok(Err(e))=>sample.result["problem"]=json!(if e.status==504{"timeout"}else{"network"}),
                _=>()
            }
        }
        Ok(sample)
    }
}
pub(super) async fn check(core: &Core, params: Value) -> Result<Value> {
    let p = selected(core, &params, false)?;
    let _guard = core
        .proxy
        .0
        .cache
        .probe
        .try_lock()
        .map_err(|_| Error::conflict("已有缓存检测正在进行，请等待完成。"))?;
    let model = s(&params, "model");
    let url = routing::endpoint(&p, "/v1/responses", None, &core.db.get("proxySettings")?)?;
    let probe = Probe {
        core,
        provider: &p,
        model,
        url,
        key: scope(&p),
    };
    let id = crate::id();
    let first = probe.sample(&id, false, None, None).await?;
    let mut profile =
        json!({"providerId":p["id"],"model":model,"scope":probe.key,"baseline":first.result});
    if first.result["problem"].is_null() {
        let comparison = if let Some(response) = first.id.as_deref() {
            probe
                .sample(&id, false, Some(response), first.turn.as_deref())
                .await?
                .result
        } else {
            json!({"status":0,"problem":"no_id"})
        };
        if matches!(s(&comparison, "problem"), "" | "no_id" | "rejected")
            || matches!(comparison["status"].as_u64(), Some(400 | 422))
        {
            profile["marker"] = probe.sample(&crate::id(), true, None, None).await?.result;
        }
        profile["comparison"] = comparison;
    }
    let _guard = core.proxy.0.cache.profiles.lock();
    probe.validate()?;
    let old = policy(core, &probe.key, model)?;
    profile["checkedAt"] = json!(now());
    profile["manual"] = json!(manual(&old));
    for option in ["sessionKey", "diagnostics", "breakpoints"] {
        profile[option] = json!(old[option] != false);
        if list(&old["paused"]).iter().any(|v| v == option) {
            if option != "sessionKey" && proof(&profile, option) {
                profile[option] = json!(true);
            } else {
                mark_paused(&mut profile, option);
                if old["resumeAt"][option].is_number() {
                    profile["resumeAt"][option] = old["resumeAt"][option].clone();
                }
            }
        }
        let field = if option == "diagnostics" {
            "comparison"
        } else {
            "marker"
        };
        if option != "sessionKey"
            && profile[option] == true
            && profile[field]["problem"] == "rejected"
        {
            mark_paused(&mut profile, option);
        }
    }
    save(core, &p, profile)
}
