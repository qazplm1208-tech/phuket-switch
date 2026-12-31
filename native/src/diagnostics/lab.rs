//! 对话测试与标准 / Fast 顺序对照，既不改全局档位，也不写入日常代理日志。
use super::{
    array, fields,
    insights::median,
    measure::{self, Job, Measurement, Post, Sender},
    official, s, text,
};
use crate::{Core, Error, Result, now};
use regex::Regex;
use reqwest::header::{HeaderName, HeaderValue, USER_AGENT};
use serde_json::{Value, json};
use std::{sync::LazyLock, time::Duration};

// 固定基准输入，保持与旧版测速样本可比。
const DEFAULT_PROMPT: &str = "Write 8 concise numbered engineering tips for reducing HTTP API latency and improving throughput. Keep each item to one concrete sentence (about 18-22 words) with no intro or summary.";

fn validate_fast(cfg: &Value) -> Result<()> {
    fields(
        cfg,
        &[
            "enabled",
            "serviceTier",
            "strategy",
            "reasoningEffort",
            "injectCodexCatalogFast",
            "fastModelMap",
            "astraOnlyProviderId",
            "vipAstraOnlyProviderId",
            "routeAstraToOnlyAstra",
            "speedMode",
            "ultraFastProviderId",
            "respectClientServiceTier",
            "catalogSpeedVariants",
            "codexContextWindow",
            "codexAutoCompactTokenLimit",
        ],
    )?;
    if !cfg["enabled"].is_boolean()
        || !cfg["injectCodexCatalogFast"].is_boolean()
        || !cfg["fastModelMap"].is_object()
        || !matches!(
            s(cfg, "serviceTier"),
            "default" | "auto" | "priority" | "fast" | "ultrafast" | "flex"
        )
        || !matches!(s(cfg, "strategy"), "tier_only" | "fast_suffix" | "hybrid")
        || (cfg.get("speedMode").is_some()
            && !matches!(s(cfg, "speedMode"), "standard" | "fast" | "ultrafast"))
        || (cfg.get("reasoningEffort").is_some()
            && !matches!(
                s(cfg, "reasoningEffort"),
                "none" | "low" | "medium" | "high" | "xhigh" | "max" | "ultra"
            ))
        || [
            "routeAstraToOnlyAstra",
            "respectClientServiceTier",
            "catalogSpeedVariants",
        ]
        .iter()
        .any(|&key| cfg.get(key).is_some_and(|v| !v.is_boolean()))
    {
        return Err(Error::bad("测速档位或模型设置无效。"));
    }
    for (key, value) in cfg["fastModelMap"].as_object().into_iter().flatten() {
        if key.is_empty()
            || key.encode_utf16().count() > 256
            || key.contains(['\n', '\r', '\0'])
            || matches!(key.as_str(), "__proto__" | "constructor" | "prototype")
        {
            return Err(Error::bad("Fast 模型映射名称无效。"));
        }
        text(value, 256)?;
    }
    for (field, limit) in [
        ("astraOnlyProviderId", 128),
        ("vipAstraOnlyProviderId", 128),
        ("ultraFastProviderId", 512),
    ] {
        if !cfg[field].is_null() {
            text(&cfg[field], limit)?;
        }
    }
    for (field, min) in [
        ("codexContextWindow", 32_000),
        ("codexAutoCompactTokenLimit", 16_000),
    ] {
        if !cfg[field].is_null()
            && cfg[field]
                .as_u64()
                .is_none_or(|v| !(min..=2_000_000).contains(&v))
        {
            return Err(Error::bad("上下文窗口或压缩阈值超出范围。"));
        }
    }
    if let (Some(limit), Some(window)) = (
        cfg["codexAutoCompactTokenLimit"].as_u64(),
        cfg["codexContextWindow"].as_u64(),
    ) && limit >= window
    {
        return Err(Error::bad("自动压缩阈值必须小于上下文窗口大小。"));
    }
    Ok(())
}

struct Options<'a> {
    provider_id: &'a str,
    model: Option<&'a str>,
    prompt: &'a str,
    runs: u64,
    max: u64,
    fast: Option<&'a Value>,
    compare: bool,
}

impl<'a> Options<'a> {
    fn parse(params: &'a Value, compare: bool) -> Result<Self> {
        fields(
            params,
            if compare {
                &[
                    "providerId",
                    "model",
                    "prompt",
                    "runs",
                    "maxOutputTokens",
                    "fastConfig",
                ]
            } else {
                &[
                    "providerId",
                    "model",
                    "prompt",
                    "maxOutputTokens",
                    "fastConfig",
                ]
            },
        )?;
        let provider_id = text(&params["providerId"], 512)?;
        let model = params.get("model").map(|v| text(v, 256)).transpose()?;
        let prompt = match params.get("prompt") {
            None if compare => DEFAULT_PROMPT,
            Some(Value::String(v)) if !v.is_empty() && v.encode_utf16().count() <= 128_000 => v,
            _ => return Err(Error::bad("测试内容应为 1 至 128000 个字符。")),
        };
        let integer = |field: &str, default: u64, max: u64| match params.get(field) {
            None => Ok(default),
            Some(value) => value
                .as_u64()
                .filter(|n| (1..=max).contains(n))
                .ok_or_else(|| Error::bad(format!("检测参数必须是 1 至 {max} 的整数。"))),
        };
        let runs = integer("runs", 1, 10)?;
        let max = integer("maxOutputTokens", if compare { 384 } else { 512 }, 32_768)?;
        let fast = params.get("fastConfig");
        if let Some(cfg) = fast {
            validate_fast(cfg)?;
        }
        Ok(Self {
            provider_id,
            model,
            prompt,
            runs,
            max,
            fast,
            compare,
        })
    }
}

fn selected_model(p: &Value, requested: Option<&str>) -> String {
    if let Some(model) = requested.or_else(|| p["model"].as_str().filter(|v| !v.is_empty())) {
        return model.to_owned();
    }
    if p["protocol"] == "gemini-native" {
        let names = array(&p["availableModels"])
            .iter()
            .filter_map(Value::as_str)
            .map(str::to_owned)
            .collect::<Vec<_>>();
        return crate::cloud::recommended(&names, "gemini-native")
            .unwrap_or_else(|| "gemini-2.5-pro".into());
    }
    p["claudeModelMap"]["defaultModel"]
        .as_str()
        .filter(|v| !v.is_empty())
        .or_else(|| p["availableModels"][0].as_str().filter(|v| !v.is_empty()))
        .unwrap_or(if p["protocol"] == "anthropic-messages" {
            "claude-sonnet-5-5"
        } else {
            "gpt-6.2-astra"
        })
        .to_owned()
}

fn reverse<'a>(cfg: &'a Value, selected: &str) -> Option<&'a str> {
    cfg["fastModelMap"]
        .as_object()?
        .iter()
        .find(|(_, v)| **v == selected)
        .map(|(k, _)| k.as_str())
}

fn supports_tier(p: &Value, cfg: &Value, model: &str) -> bool {
    static GPT: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?i)^(?:gpt-|codex|o[1-9](?:-|$))").expect("GPT 型号规则"));
    static OTHER: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?i)grok|kimi|deepseek|glm|zhipu|moonshot|qwen|gemini").expect("其他型号规则")
    });
    GPT.is_match(model)
        || cfg["fastModelMap"].get(model).is_some()
        || p["codexFastConfig"].is_object()
        || (p["appType"] == "codex"
            && !OTHER.is_match(model)
            && !OTHER.is_match(s(p, "phuketPlatform")))
}

fn chat_mode(cfg: &Value) -> &str {
    if cfg["respectClientServiceTier"] == true {
        return "standard";
    }
    match s(cfg, "speedMode") {
        mode @ ("standard" | "fast" | "ultrafast") => mode,
        _ if cfg["enabled"] != true => "standard",
        _ if cfg["serviceTier"] == "ultrafast" => "ultrafast",
        _ => "fast",
    }
}

fn prepare(
    provider: &Value,
    model: &str,
    opts: &Options<'_>,
    cfg: &Value,
    mode: &str,
) -> Result<Post> {
    let base = s(provider, "baseUrl");
    let key = s(provider, "apiKey");
    let prompt = opts.prompt;
    let max = opts.max;
    match s(provider, "protocol") {
        "gemini-native" => {
            let mut url = measure::base_url(base)?;
            let path = url.path().trim_end_matches('/');
            let v1 = if path
                .rsplit('/')
                .next()
                .is_some_and(|s| s.eq_ignore_ascii_case("v1beta"))
            {
                path.to_owned()
            } else {
                format!("{path}/v1beta")
            };
            let encoded = url::form_urlencoded::byte_serialize(model.as_bytes())
                .collect::<String>()
                .replace('+', "%20");
            url.set_path(&format!("{v1}/models/{encoded}:generateContent"));
            let mut post = Post::new(
                url,
                model,
                json!({"contents":[{"role":"user","parts":[{"text":prompt}]}],"generationConfig":{"maxOutputTokens":max}}),
            );
            post.bearer(key)?;
            post.secret(HeaderName::from_static("x-goog-api-key"), key)?;
            Ok(post)
        }
        "anthropic-messages" => {
            let mut post = Post::new(
                measure::v1_url(base, "messages")?,
                model,
                json!({"model":model,"max_tokens":max,
                "messages":[{"role":"user","content":prompt}]}),
            );
            post.secret(HeaderName::from_static("x-api-key"), key)?;
            post.headers
                .insert("anthropic-version", HeaderValue::from_static("2023-06-01"));
            post.headers
                .insert(USER_AGENT, HeaderValue::from_static("claude-cli/2.1.0"));
            Ok(post)
        }
        "openai-responses" => {
            let url = measure::v1_url(base, "responses")?;
            let supports =
                opts.compare || opts.fast.is_some() || supports_tier(provider, cfg, model);
            let fast = supports && mode == "fast";
            let mapped = cfg["fastModelMap"][model]
                .as_str()
                .map(str::trim)
                .filter(|v| !v.is_empty());
            let effective = if fast && cfg["strategy"] != "tier_only" {
                mapped.unwrap_or(model)
            } else {
                model
            };
            let mut body = json!({"model":effective,"input":prompt,"max_output_tokens":max,"stream":true,"store":false});
            if supports {
                body["service_tier"] = json!(match mode {
                    "fast" => "priority",
                    "ultrafast" => "ultrafast",
                    _ => "default",
                });
            }
            if official(&url) {
                measure::identity(&mut body, &url, false);
            }
            let mut post = Post::new(url, effective, body);
            post.bearer(key)?;
            if fast && cfg["strategy"] == "hybrid" {
                post.fallback = if effective != model {
                    Some(model.to_owned())
                } else if mapped.is_none() {
                    reverse(cfg, model).map(str::to_owned)
                } else {
                    None
                };
            }
            Ok(post)
        }
        _ => Err(Error::bad("该供应商不支持对话测试。")),
    }
}

// 上游的型号是展示证据，不是任意消息、网址或本地目录。拿不准时宁可不展示。
fn reported_model<'a>(raw: &'a str, key: &str, prompt: &str) -> Option<&'a str> {
    static ID: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?i-u)^[a-z][a-z0-9]{0,30}(?:[-_][a-z0-9]{1,31}|\.[0-9]{1,8})*$")
            .expect("上游型号格式规则")
    });
    static PRIVATE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(concat!(
            r"(?i-u)(?:^|[._-])(?:sk|api[_-]?key|key|auth|authorization|token|bearer|basic|",
            r"cookie|session|secret|password|passwd|credential|login|email|account|private|",
            r"user(?:name)?|github[_-]?pat|gh[pousr]|https?|file|prompt|url|uri)(?:$|[._-])|",
            r"^(?:unknown|none|null|default|undefined|unavailable|true|false)$|[0-9]{11,}|",
            r"[a-f0-9]{8}-(?:[a-f0-9]{4}-){3}[a-f0-9]{12}"
        ))
        .expect("上游型号隐私规则")
    });
    let prompt = prompt.trim();
    (raw.len() <= 128
        && ID.is_match(raw)
        && !PRIVATE.is_match(raw)
        && !crate::aggregation::is_alias(raw)
        && !raw.eq_ignore_ascii_case(prompt)
        && (prompt.len() < 4 || !raw.contains(prompt))
        && measure::scrub(raw, &[key]) == raw)
        .then_some(raw)
}

fn result(
    measured: &Measurement,
    model: &str,
    sent: Option<&Value>,
    key: &str,
    prompt: &str,
) -> Value {
    let stats = &measured.stats;
    let ok = measured.ok();
    let rate = if ok { stats.cache_pct() } else { None };
    let mut row = json!({"model":model,"ok":ok,"attempts":measured.attempts,
        "latencyMs":measured.latency,"statusCode":measured.status,
        "cacheHitRatePct":rate});
    if measured.attempts > 0 {
        row["effectiveModel"] = json!(measured.effective);
        if let Some(tier) = sent {
            row["serviceTier"] = tier.clone();
        }
    }
    if let Some(status) = measured.fallback_status {
        row["fallbackStatus"] = json!(status);
    }
    if let Some(name) = stats
        .reported_model
        .as_deref()
        .and_then(|v| reported_model(v, key, prompt))
    {
        row["reportedModel"] = json!(name);
    }
    if let Some(tier) = &stats.tier {
        row["actualServiceTier"] = json!(tier);
    }
    if let Some(input) = stats.input() {
        row["inputTokens"] = json!(input);
    }
    if let Some(read) = stats.cached() {
        row["cachedTokens"] = json!(read);
    }
    if let Some(error) = measured.lab_error() {
        row["error"] = json!(error);
    }
    row
}

async fn execute(
    transport: &impl Sender,
    p: &Value,
    opts: &Options<'_>,
    cfg: &Value,
    timeout: Duration,
) -> Result<Value> {
    let started = now();
    let key = s(p, "apiKey");
    let selected = selected_model(p, opts.model);
    let selected = selected.as_str();
    if !opts.compare {
        let post = prepare(p, selected, opts, cfg, chat_mode(cfg))?;
        let sent = post.body.get("service_tier").cloned();
        let measurement = measure::run(transport, post, Job::Chat, timeout).await;
        let mut row = result(&measurement, selected, sent.as_ref(), key, opts.prompt);
        row["testedAt"] = json!(started);
        row["providerId"] = p["id"].clone();
        row["protocol"] = p["protocol"].clone();
        row["text"] = Value::String(measure::scrub(&measurement.stats.text, &[key]));
        if let Some(output) = measurement.stats.output {
            row["outputTokens"] = json!(output);
        }
        return Ok(row);
    }
    if p["protocol"] != "openai-responses" {
        return Err(Error::bad("速度对比需要 OpenAI Responses 供应商。"));
    }
    let model = reverse(cfg, selected).unwrap_or(selected);
    let mut samples = Vec::new();
    let mut attempts = 0u64;
    let mut timings = [Vec::new(), Vec::new()];
    // 每轮先标准、后 Fast。即使全局选择了标准或 UltraFast，对照的两档也不能改变。
    for run in 1..=opts.runs {
        for (index, mode) in ["standard", "fast"].into_iter().enumerate() {
            let post = prepare(p, model, opts, cfg, mode)?;
            let tier = post.body["service_tier"].clone();
            let measurement = measure::run(transport, post, Job::Compare, timeout).await;
            attempts += u64::from(measurement.attempts);
            let mut row = result(&measurement, model, Some(&tier), key, opts.prompt);
            let stats = &measurement.stats;
            let ms = measurement.latency;
            if measurement.ok() {
                timings[index].push(ms);
            }
            row["run"] = json!(run);
            row["mode"] = json!(mode);
            row["firstTokenMs"] = json!(stats.first);
            row["decodeTokensPerSec"] = json!(stats.decode_rate());
            row["outputTokens"] = json!(stats.output);
            row["tokensPerSec"] = json!(
                stats
                    .output
                    .filter(|_| ms > 0)
                    .map(|n| 1000.0 * n as f64 / ms as f64)
            );
            row["previewText"] = Value::String(measure::scrub(&stats.text, &[key]));
            samples.push(row);
        }
    }
    let [standard, fast] = timings.map(median);
    let speedup = standard
        .zip(fast)
        .filter(|&(_, b)| b > 0.0)
        .map(|(a, b)| a / b);
    let mut result = json!({"startedAt":started,"finishedAt":now(),"providerId":p["id"],"providerName":p["name"],
        "model":model,"attempts":attempts,"standardMedianMs":standard,"fastMedianMs":fast,"speedup":speedup});
    result["samples"] = Value::Array(samples);
    Ok(result)
}

pub(super) async fn run(core: &Core, params: &Value, compare: bool) -> Result<Value> {
    let opts = Options::parse(params, compare)?;
    let provider = core.db.provider(opts.provider_id)?;
    let preset = if let Some(cfg) = opts.fast {
        cfg.clone()
    } else if provider["codexFastConfig"].is_object() {
        provider["codexFastConfig"].clone()
    } else {
        core.db.get("fastMode")?
    };
    let timeout = core.db.get("proxySettings")?["requestTimeoutMs"]
        .as_u64()
        .unwrap_or(300_000);
    execute(
        core,
        &provider,
        &opts,
        &preset,
        Duration::from_millis(timeout),
    )
    .await
}

#[cfg(test)]
#[path = "receipt_tests.rs"]
mod receipt_tests;

#[cfg(test)]
mod tests {
    use super::super::tests::{Memory, body, mock, patch, stream};
    use super::*;

    pub(super) fn provider() -> Value {
        json!({"id":"p","name":"测试","appType":"codex","protocol":"openai-responses",
            "model":"gpt-6-astra","apiKey":"fixture-provider","baseUrl":"https://ai.pukitcore.com/v1"})
    }

    pub(super) fn cfg() -> Value {
        patch(
            crate::db::fast_defaults(),
            json!({"strategy":"hybrid","speedMode":"standard","respectClientServiceTier":true,"enabled":false}),
        )
    }

    #[tokio::test]
    async fn compare_forces_standard_then_fast_reuses_identity_on_hybrid_fallback() {
        let settings = cfg();
        let params =
            json!({"providerId":"p","runs":2,"model":"gpt-6-astra-fast","fastConfig":settings});
        let opts = Options::parse(&params, true).unwrap();
        let ok = || {
            stream(concat!(
                ": 心跳\r\n\r\nevent: response.created\ndata: {}\n\n",
                "data: {\"type\":\"response.output_text.delta\",\"delta\":\"内容\"}\n\n",
                "data: {\"type\":\"response.completed\",\"response\":{\"service_tier\":\"default\",\"usage\":{\"input_tokens\":2,\"input_tokens_details\":{\"cached_tokens\":1},\"output_tokens\":3}}}\n\n"
            ))
        };
        let transport = Memory::new([ok(), mock(503, json!({"error":"测试"})), ok(), ok(), ok()]);
        let comparison = execute(
            &transport,
            &provider(),
            &opts,
            &settings,
            Duration::from_secs(2),
        )
        .await
        .unwrap();
        assert_eq!(comparison["model"], "gpt-6-astra");
        let samples = array(&comparison["samples"]);
        assert_eq!(samples.len(), 4);
        for (i, sample) in samples.iter().enumerate() {
            assert_eq!(sample["mode"], if i % 2 == 0 { "standard" } else { "fast" });
            assert_eq!(sample["run"], (i / 2 + 1) as u64);
            assert_eq!(sample["ok"], true);
            assert_eq!(sample["actualServiceTier"], "default");
            assert_eq!(sample["outputTokens"], 3);
            assert_eq!(sample["previewText"], "内容");
            assert_eq!(sample["cacheHitRatePct"].as_f64(), Some(50.0));
            assert!(sample["firstTokenMs"].is_number());
            assert!(sample["decodeTokensPerSec"].is_null());
        }
        assert_eq!(samples[1]["effectiveModel"], "gpt-6-astra");
        assert_eq!(samples[3]["effectiveModel"], "gpt-6-astra-fast");
        let calls = transport.calls.lock();
        let bodies = calls.iter().map(body).collect::<Vec<_>>();
        assert_eq!(bodies.len(), 5);
        for (i, b) in bodies.iter().enumerate() {
            let fast = matches!(i, 1 | 2 | 4);
            assert_eq!(b["service_tier"], if fast { "priority" } else { "default" });
            assert_eq!(
                b["model"],
                if matches!(i, 1 | 4) {
                    "gpt-6-astra-fast"
                } else {
                    "gpt-6-astra"
                }
            );
            assert_eq!(b["stream"], true);
            assert_eq!(b["store"], false);
            assert_eq!(b["max_output_tokens"], 384);
            assert!(b.get("reasoning").is_none());
            assert!(b["input"].as_str().unwrap().len() > 80);
            assert_eq!(calls[i].url().path(), "/v1/responses");
            assert!(calls[i].headers()["authorization"].is_sensitive());
            assert_eq!(
                b["client_metadata"]["thread_id"],
                b["client_metadata"]["session_id"]
            );
        }
        assert_eq!(bodies[1]["client_metadata"], bodies[2]["client_metadata"]);
        assert_ne!(bodies[0]["client_metadata"], bodies[1]["client_metadata"]);
    }

    #[tokio::test]
    async fn chat_uses_protocol_specific_headers_models_and_usage() {
        let data = json!({"providerId":"p","prompt":"测试","maxOutputTokens":32});
        let opts = Options::parse(&data, false).unwrap();
        let fixtures = [
            (
                json!({"protocol":"anthropic-messages","model":"claude-test"}),
                json!({"content":[{"type":"text","text":"答复"}],"usage":{"input_tokens":4,"output_tokens":6}}),
            ),
            (
                json!({"protocol":"gemini-native","model":null,"availableModels":["gemini-2.5-flash","gemini-2.5-pro"],"baseUrl":"https://example.invalid/v1beta"}),
                json!({"candidates":[{"content":{"parts":[{"text":"答"},{"text":"复"}]}}],"usageMetadata":{"promptTokenCount":4,"candidatesTokenCount":5,"thoughtsTokenCount":1}}),
            ),
            (
                json!({"model":"kimi-k3","baseUrl":"https://example.invalid/v1"}),
                json!({"output_text":"答复","usage":{"input_tokens":4,"output_tokens":6}}),
            ),
        ];
        for (changes, reply) in fixtures {
            let p = patch(provider(), changes);
            let transport = Memory::new([mock(200, reply)]);
            let result = execute(&transport, &p, &opts, &cfg(), Duration::from_secs(1))
                .await
                .unwrap();
            assert_eq!(result["text"], "答复");
            assert_eq!(result["inputTokens"], 4);
            assert_eq!(result["outputTokens"], 6);
            assert!(result.get("serviceTier").is_none());
            let calls = transport.calls.lock();
            let call = &calls[0];
            let request = body(call);
            assert!(request.get("client_metadata").is_none());
            match s(&p, "protocol") {
                "anthropic-messages" => {
                    assert_eq!(call.url().path(), "/v1/messages");
                    assert_eq!(call.headers()["user-agent"], "claude-cli/2.1.0");
                    assert!(call.headers()["x-api-key"].is_sensitive());
                    assert!(!call.headers().contains_key("authorization"));
                    assert_eq!(request["max_tokens"], 32);
                }
                "gemini-native" => {
                    assert_eq!(
                        call.url().path(),
                        "/v1beta/models/gemini-2.5-pro:generateContent"
                    );
                    assert!(call.headers()["x-goog-api-key"].is_sensitive());
                    assert_eq!(request["contents"][0]["parts"][0]["text"], "测试");
                    assert_eq!(request["generationConfig"]["maxOutputTokens"], 32);
                }
                _ => {
                    assert_eq!(call.url().path(), "/v1/responses");
                    assert!(request.get("service_tier").is_none());
                }
            }
        }
    }

    #[tokio::test]
    async fn failed_or_truncated_stream_never_retried_and_error_hidden() {
        let settings = patch(
            cfg(),
            json!({"enabled":true,"speedMode":"fast","respectClientServiceTier":false}),
        );
        let data = json!({"providerId":"p","prompt":"测试","fastConfig":settings});
        let opts = Options::parse(&data, false).unwrap();
        for reply in [
            stream("data: {\"type\":\"response.output_text.delta\",\"delta\":\"半段\"}\n\n"),
            stream(
                "event: response.failed\ndata: {\"response\":{\"error\":{\"status_code\":503,\"message\":\"私密错误\"}}}\n\n",
            ),
            mock(429, json!({"error":"私密错误"})),
        ] {
            let transport = Memory::new([reply]);
            let result = execute(
                &transport,
                &provider(),
                &opts,
                &settings,
                Duration::from_secs(1),
            )
            .await
            .unwrap();
            assert_eq!(result["ok"], false);
            assert!(!result.to_string().contains("私密错误"));
            assert_eq!(transport.calls.lock().len(), 1);
        }
    }

    #[test]
    fn rejects_invalid_options_before_submitting() {
        let params = json!({"providerId":"测试","prompt":"你好"});
        for extra in [
            json!({"prompt":""}),
            json!({"runs":11}),
            json!({"runs":0}),
            json!({"model":"a\nb"}),
            json!({"baseUrl":"https://example.invalid"}),
            json!({"maxOutputTokens":32769}),
            json!({"fastConfig":{"enabled":true}}),
            json!({"fastConfig":patch(cfg(),json!({"codexContextWindow":32768,"codexAutoCompactTokenLimit":32768}))}),
        ] {
            assert!(Options::parse(&patch(params.clone(), extra), true).is_err());
        }
        assert!(
            Options::parse(&json!({"providerId":"p","prompt":"测试","runs":1}), false).is_err()
        );
        for mode in ["standard", "fast", "ultrafast"] {
            let preset = patch(
                cfg(),
                json!({"speedMode":mode,"respectClientServiceTier":false,"reasoningEffort":"ultra"}),
            );
            let explicit = patch(params.clone(), json!({"fastConfig":preset}));
            let opts = Options::parse(&explicit, false).unwrap();
            let post = prepare(
                &provider(),
                "gpt-6-astra",
                &opts,
                &preset,
                chat_mode(&preset),
            )
            .unwrap();
            assert_eq!(
                post.body["service_tier"],
                match mode {
                    "standard" => "default",
                    "fast" => "priority",
                    _ => "ultrafast",
                }
            );
            assert!(post.body.get("reasoning").is_none());
        }
    }
}
