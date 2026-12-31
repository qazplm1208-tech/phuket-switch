//! 先检测工作台，在线通过后才发本地请求。网站会话、供应商密钥和本地代理占位凭据分别使用。
use super::{
    MAX_ID, array, fields,
    measure::{self, Job, Post, Sender, scrub_value},
    metrics::error,
    number, s, text,
};
use crate::cloud::newapi;
use crate::{BASE_URL, Core, Error, Result, cloud, now};
use regex::Regex;
use reqwest::header::{COOKIE, HeaderValue};
use serde_json::{Value, json};
use std::{
    collections::{HashMap, HashSet},
    sync::LazyLock,
    time::Duration,
};
use url::Url;

const PROMPT: &str = "请仅回复 OK";

fn unsupported() -> Error {
    Error::new(
        422,
        "OPENAI_ONLY",
        "工作台聊天室在线检测仅支持 OpenAI 接口的模型",
    )
}

fn key_id(params: &Value, query: bool) -> Result<i64> {
    let raw = &params["keyId"];
    raw.as_i64()
        .or_else(|| {
            let v = raw.as_str()?;
            if query && !v.starts_with('0') && v.bytes().all(|c| c.is_ascii_digit()) {
                v.parse().ok()
            } else {
                None
            }
        })
        .filter(|n| (1..=MAX_ID).contains(n))
        .ok_or_else(|| Error::bad("密钥编号必须为正整数。"))
}

fn slug(model: &str) -> bool {
    !model.is_empty()
        && model.len() <= 256
        && model.as_bytes()[0].is_ascii_alphanumeric()
        && model
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._:/@-".contains(&b))
}

fn chat_model(model: &str) -> bool {
    static EXCLUDED: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
        r"(?i)(?:^|[/:])(?:claude-|gemini-|gpt-image-|sora(?:-|$)|veo(?:-|\d|$)|kling(?:-|$)|seedance(?:-|$)|wan(?:-|\d))|(?:^|[-_/])(?:video|image)(?:[-_/]|$)"
    ).expect("工作台聊天模型筛选规则")
    });
    slug(model) && !EXCLUDED.is_match(model)
}

fn allowed(group: &Value) -> bool {
    let identity = format!("{} {}", s(group, "platform"), s(group, "name")).to_ascii_lowercase();
    group["claude_code_only"] != true
        && !matches!(group["id"].as_u64(), Some(32 | 129))
        && ![
            "生图",
            "image",
            "视频",
            "video",
            "gemini",
            "antigravity",
            "反重力",
            "anthropic",
            "claude",
        ]
        .iter()
        .any(|v| identity.contains(v))
        && group
            .get("protocol")
            .is_none_or(|p| p == "openai-responses")
}

struct Context {
    item: Value,
    key: String,
    session: Value,
    group: Value,
    media: HashSet<String>,
}

impl Context {
    fn new(mut raw: Value, groups: &Value, session: Value) -> Result<Self> {
        let item = raw
            .get_mut("item")
            .map(Value::take)
            .ok_or_else(unsupported)?;
        let summary = &item["group"];
        let id = item["group_id"]
            .as_i64()
            .or_else(|| summary["id"].as_i64())
            .filter(|id| (1..=MAX_ID).contains(id))
            .ok_or_else(unsupported)?;
        if summary["id"].as_i64().is_some_and(|other| other != id) {
            return Err(unsupported());
        }
        let full = array(&groups["groups"]).iter().find(|g| g["id"] == id);
        let group = full
            .or_else(|| summary.is_object().then_some(summary))
            .ok_or_else(unsupported)?;
        if item["status"] != "active"
            || !allowed(group)
            || (summary.is_object() && !allowed(summary))
            || full.is_some_and(|v| v["protocol"] != "openai-responses")
        {
            return Err(unsupported());
        }
        let media = array(&group["models"])
            .iter()
            .filter(|m| m["video_prices"].as_object().is_some_and(|v| !v.is_empty()))
            .filter_map(|m| m["name"].as_str().map(str::to_owned))
            .collect();
        let key = raw["key"]
            .as_str()
            .filter(|k| !k.is_empty())
            .ok_or_else(|| Error::bad("该密钥不可用于检测。"))?
            .to_owned();
        Ok(Self {
            group: group.clone(),
            item,
            key,
            session,
            media,
        })
    }

    fn secrets<'a>(&'a self, provider: &'a Value) -> [&'a str; 4] {
        [
            &self.key,
            s(&self.session, "token"),
            s(&self.session, "refreshToken"),
            s(provider, "apiKey"),
        ]
    }
}

fn login(core: &Core) -> Result<Value> {
    let session = core.db.get("phuketSession")?;
    let token = s(&session, "token").trim();
    if token.is_empty() || token.chars().any(char::is_control) {
        return Err(Error::new(401, "LOGIN_REQUIRED", "请先登录 PhuketAI。"));
    }
    if token.to_ascii_lowercase().starts_with("sk-") {
        return Err(Error::new(
            401,
            "USER_SESSION_REQUIRED",
            "请使用账号登录，不能将 API 密钥作为登录会话。",
        ));
    }
    Ok(session)
}

fn current(core: &Core, previous: &Value) -> Result<Value> {
    let session = core.db.get("phuketSession")?;
    let owner = &previous["account"]["id"];
    if s(&session, "token").is_empty()
        || session["backend"] != previous["backend"]
        || owner != &session["account"]["id"]
        || (owner.as_i64().unwrap_or_default() <= 0 && previous["token"] != session["token"])
    {
        return Err(Error::new(
            409,
            "ACCOUNT_CHANGED",
            "检测期间登录账号已变更，请重试。",
        ));
    }
    Ok(session)
}

async fn context(core: &Core, id: i64, selected: Option<&str>) -> Result<Context> {
    let session = login(core)?;
    if session["backend"] == "newapi" {
        let active = cloud::Session::required(core)?;
        active.require_dashboard()?;
        let item = newapi::keys::inspect(&active, id).await?;
        let gid = item["group_id"].as_i64().ok_or_else(unsupported)?;
        let group = newapi::catalog::group(&active, gid).await?;
        newapi::keys::models_for(&group, &item, selected)?;
        if !allowed(&group) || group["protocol"] != "openai-responses" {
            return Err(unsupported());
        }
        let mut saved = current(core, &session)?;
        if selected.is_some() {
            // 仅工作台发送时使用控制台凭据；不将其写入缓存或转交推理端口。
            let access = active.dashboard_login().await?;
            saved["token"] = json!(access.access);
        }
        return Ok(Context {
            item,
            key: String::new(),
            session: saved,
            group,
            media: HashSet::new(),
        });
    }
    let (raw, groups) = tokio::try_join!(
        cloud::raw_key(core, id),
        cloud::handle(core, "GET", "/api/phuket/groups", json!({}))
    )?;
    Context::new(raw, &groups, current(core, &session)?)
}

fn model_list(ctx: &Context, data: &Value) -> Result<Value> {
    let list = data
        .as_array()
        .or_else(|| data["models"].as_array())
        .ok_or_else(|| Error::upstream("工作台没有返回有效的模型列表。"))?;
    let mut positions = HashMap::new();
    let mut models = Vec::new();
    for item in list {
        let name = item.as_str().unwrap_or(s(item, "id"));
        if !chat_model(name) || ctx.media.contains(name) {
            continue;
        }
        let option = json!({"id":name,"label":item["label"].as_str().unwrap_or(name)});
        if let Some(&index) = positions.get(name) {
            models[index] = option;
        } else {
            positions.insert(name, models.len());
            models.push(option);
        }
    }
    let mut result = Value::Array(models);
    scrub_value(&mut result, &ctx.secrets(&Value::Null));
    Ok(result)
}

pub(super) async fn models(core: &Core, params: &Value) -> Result<Value> {
    fields(params, &["keyId"])?;
    let id = key_id(params, true)?;
    let ctx = context(core, id, None).await?;
    if ctx.session["backend"] == "newapi" {
        let session = cloud::Session::required(core)?;
        let raw = newapi::keys::token_id(id)?;
        let values = session
            .panel(
                "GET",
                &format!("phuket/workbench/{raw}/models"),
                &Value::Null,
            )
            .await?;
        current(core, &ctx.session)?;
        let permitted = newapi::keys::models_for(&ctx.group, &ctx.item, None)?;
        let mut result = model_list(&ctx, &values)?;
        if let Some(list) = result.as_array_mut() {
            list.retain(|m| permitted.iter().any(|name| m["id"] == *name));
        }
        return Ok(result);
    }
    let data = cloud::remote(
        core,
        "GET",
        "workbench/models",
        &json!({"kind":"chat","key_id":id}),
    )
    .await?;
    current(core, &ctx.session)?;
    model_list(&ctx, &data)
}

fn service(core: &Core) -> Result<Url> {
    let url = measure::base_url(&core.base_url)?;
    let local = matches!(url.host_str(), Some("127.0.0.1" | "[::1]")) && url.port().is_some();
    if url.path() != "/" || (!local && url.origin().ascii_serialization() != BASE_URL) {
        return Err(Error::bad("不允许向该地址发送工作台登录凭据。"));
    }
    Ok(url)
}

fn workbench(mut url: Url, id: i64, model: &str, session: &Value) -> Result<Post> {
    let panel = session["backend"] == "newapi";
    if panel {
        let token = newapi::keys::token_id(id)?;
        url.set_path(&format!("/api/phuket/workbench/{token}/chat/completions"));
    } else {
        url.set_path("/api/v1/workbench/chat/completions");
    }
    let mut post = Post::new(
        url,
        model,
        json!({"model":model,"messages":[{"role":"user","content":PROMPT}],"stream":true,"max_tokens":32}),
    );
    if !panel {
        post.headers
            .insert("x-api-key-id", HeaderValue::from(id as u64));
        post.headers
            .insert("x-user-ui-request", HeaderValue::from_static("1"));
    }
    let token = s(session, "token");
    if let Some(cookie) = token.strip_prefix("cookie:") {
        post.secret(COOKIE, cookie)?;
    } else {
        post.bearer(token)?;
    }
    Ok(post)
}

fn local_post(url: Url, model: &str, key: &str) -> Result<Post> {
    let mut body =
        json!({"model":model,"input":PROMPT,"stream":true,"store":false,"max_output_tokens":32});
    measure::identity(&mut body, &url, true);
    let mut post = Post::new(url, model, body);
    post.bearer(key)?;
    Ok(post)
}

async fn step(transport: &impl Sender, post: Post, secrets: &[&str]) -> Value {
    let mut result = json!({"endpoint":post.url.as_str(),"model":post.model});
    let measured = measure::run(transport, post, Job::Connection, Duration::from_secs(30)).await;
    result["latencyMs"] = json!(measured.latency);
    result["firstTokenMs"] = json!(measured.stats.first);
    result["ok"] = json!(measured.stats.failure.is_none());
    if let Some(mut failure) = measured.stats.failure {
        // 先替换完整凭据，再截短。错误码、类型和成功预览也可能回显密钥。
        scrub_value(&mut failure, secrets);
        for key in [
            "message",
            "code",
            "networkCode",
            "upstreamCode",
            "upstreamType",
        ] {
            if let Some(v) = failure[key].as_str() {
                failure[key] = Value::String(v.chars().take(1024).collect());
            }
        }
        result["status"] = json!("failed");
        result["error"] = failure;
    } else {
        result["status"] = json!("passed");
        result["previewText"] = Value::String(
            measure::scrub(&measured.stats.text, secrets)
                .chars()
                .take(256)
                .collect(),
        );
    }
    result
}

// 仅用于 403 的建议，不更改账户缓存或公开字段。文本中非零不能下溢成零，
// 也不能把不同的限额与已用量舍入成同一数字后据此建议充值。
fn diagnostic_amount(value: &Value) -> Option<f64> {
    // 已通过有限数解析；比较十进制有效数字及其位置，不展开指数。符号由原数保留。
    fn decimal(text: &str) -> Option<(u64, i64)> {
        let (base, power) = text.split_once(['e', 'E']).unwrap_or((text, "0"));
        let frac = base.split_once('.').map_or(0, |(_, part)| part.len());
        let digits = base.trim_start_matches(['-', '+']).replace('.', "");
        let significant = digits.trim_end_matches('0');
        if significant.is_empty() {
            return Some((0, 0));
        }
        let power = i64::from(power.parse::<i32>().ok()?)
            + (digits.len() - significant.len()) as i64
            - frac as i64;
        Some((significant.parse().ok()?, power))
    }

    if value.as_str().is_some_and(|text| text.len() > 512) {
        return None;
    }
    let n = number(value)?;
    if value.is_f64() {
        // 原始 JSON 浮点在解码前的位数已不可知。
        return Some(n);
    }
    let raw;
    let text = if let Some(s) = value.as_str() {
        s.trim()
    } else {
        raw = value.to_string();
        &raw
    };
    (decimal(text)? == decimal(&n.to_string())?).then_some(n)
}

fn balance_check(item: &Value, account: Option<f64>) -> (bool, Value) {
    let quota = diagnostic_amount(&item["quota"]).filter(|n| *n >= 0.0);
    let used = diagnostic_amount(&item["quota_used"]).filter(|n| *n >= 0.0);
    // 只有明确上报的零限额表示不限；有限额度缺少已用量时不得判定充足或耗尽。
    let available = match quota {
        Some(0.0) => Some(true),
        Some(limit) => used.map(|n| n < limit),
        None => None,
    };
    let checked = account.is_some() && available.is_some();
    let sufficient = account.is_some_and(|n| n > 0.0) && available == Some(true);
    let balance = account.map_or_else(|| "未能核实".into(), |v| format!("{v} credits"));
    let limit = match quota {
        None => "未知".into(),
        Some(0.0) => "不限额".into(),
        Some(n) => format!(
            "{} / {n} credits",
            used.map_or_else(|| "未知".into(), |v| v.to_string())
        ),
    };
    // 非空旧字段保留兼容占位。判断与摘要只使用原始可核实读数。
    let check = json!({"checked":checked,"accountBalance":account,"keyQuota":quota.unwrap_or_default(),
        "keyQuotaUsed":used.unwrap_or_default(),"sufficient":sufficient,
        "summary":format!("账户余额：{balance}；密钥额度：{limit}")});
    (available == Some(false), check)
}

fn guidance(
    online: bool,
    status: Option<u64>,
    ctx: &Context,
    balance: Option<f64>,
) -> (bool, Value) {
    let guide = |action: &str, title: &str, steps: &[&str]| json!({"action":action,"title":title,"steps":steps});
    match status {
        Some(code @ (400 | 422)) => (
            true,
            guide(
                "contact_admin",
                &format!("请求被拒（{code}）：请核对模型和请求参数"),
                &[
                    if online {
                        "工作台也拒绝了请求，请将分组、模型和错误码反馈给管理员。"
                    } else {
                        "工作台测试已通过，请核对本地分组、模型和「本地代理 → 请求日志」中的错误码。"
                    },
                    "如果只有续聊失败，请说明是否刚切换模型、压缩上下文或添加附件。请勿附上密钥或对话正文。",
                ],
            ),
        ),
        Some(403) => {
            let (exhausted, check) = balance_check(&ctx.item, balance);
            let (contact, mut result) = if balance.is_some_and(|v| v <= 0.0) || exhausted {
                (
                    false,
                    guide(
                        "recharge",
                        "余额或密钥额度不足（403）",
                        &[
                            "请先核对账户余额、密钥限额和已用额度。",
                            "余额不足可前往「余额充值」，密钥超额请调整额度后再试。",
                        ],
                    ),
                )
            } else if check["sufficient"] != true {
                (
                    true,
                    guide(
                        "contact_admin",
                        "遇到 403：未能核实余额或密钥额度",
                        &["请先查看账户余额和当前密钥额度，或复制诊断报告反馈管理员。"],
                    ),
                )
            } else {
                let mut g = guide(
                    "create_key_and_retest",
                    "余额正常但返回 403，建议新建 API 密钥再测试",
                    &[
                        "已核验账户余额与密钥额度。",
                        "可新建同分组密钥并复测；若仍失败，请携带错误码咨询管理员。",
                    ],
                );
                g["recreateGroupId"] = ctx.group["id"].clone();
                (true, g)
            };
            result["balanceCheck"] = check;
            (contact, result)
        }
        Some(429) => (
            online,
            guide(
                "new_chat_codex_deeplink",
                "触发 429 频率或会话限制",
                &[
                    "请先等待限流窗口结束，检查并发请求。若仅当前会话受限，可新开对话。",
                    "在 Codex 中可复制当前会话的深度链接并发给新对话，供其参考历史记录。",
                ],
            ),
        ),
        _ if online => (
            true,
            guide(
                "contact_admin",
                "在线测试异常，请反馈管理员咨询",
                &[
                    "工作台检测未通过，本次已跳过本地推理。",
                    "请将错误码和脱敏后的检测结果反馈给管理员。",
                ],
            ),
        ),
        Some(502 | 503) => (
            false,
            guide(
                "check_network",
                "本地网关异常，请检查本机网络",
                &[
                    "工作台测试已通过。请优先检查本机网络和代理节点稳定性。",
                    "若在线复测也失败，请反馈管理员。",
                ],
            ),
        ),
        _ => (
            true,
            guide(
                "check_network",
                "本地连接失败：请检查网络或配置",
                &[
                    "工作台在线测试已通过，但本机请求未成功。",
                    "请核对下方错误码和本地代理设置。",
                ],
            ),
        ),
    }
}

fn report_step(lines: &mut Vec<String>, label: &str, step: &Value) {
    let status = match s(step, "status") {
        "passed" => "通过",
        "skipped" => "已跳过",
        _ => "失败",
    };
    lines.push(format!("{label}：{status}"));
    lines.push(format!("检测地址：{}", s(step, "endpoint")));
    if let Some(latency) = step["latencyMs"].as_u64() {
        lines.push(format!("耗时：{latency} ms"));
    }
    if let Some(err) = step.get("error") {
        let upstream = [s(err, "upstreamType"), s(err, "upstreamCode")]
            .into_iter()
            .filter(|v| !v.is_empty())
            .collect::<Vec<_>>()
            .join(" · ");
        lines.extend([
            format!("错误码：{}", s(err, "code")),
            format!(
                "HTTP 状态：{}",
                err["httpStatus"]
                    .as_u64()
                    .map_or_else(|| "无".into(), |v| v.to_string())
            ),
            format!("网络错误：{}", err["networkCode"].as_str().unwrap_or("无")),
            format!(
                "上游错误：{}",
                if upstream.is_empty() {
                    "无"
                } else {
                    &upstream
                }
            ),
            format!("详细信息：{}", s(err, "message")),
        ]);
    }
}

fn diagnostic_report(result: &Value) -> String {
    let mut lines = vec![
        format!("连接检测 · {}", s(result, "startedAt")),
        format!(
            "密钥：{} · 分组：{}",
            s(result, "keyName"),
            s(result, "groupName")
        ),
        format!("模型：{}", s(result, "model")),
    ];
    report_step(&mut lines, "工作台在线连接", &result["online"]);
    report_step(
        &mut lines,
        if result["local"]["target"] == "proxy" {
            "本地代理"
        } else {
            "本机直连 API"
        },
        &result["local"],
    );
    if s(result, "advice") != s(&result["guidance"], "title") {
        lines.push(s(result, "advice").to_owned());
    }
    if let Some(guide) = result.get("guidance") {
        lines.push(format!("排查建议：{}", s(guide, "title")));
        if let Some(summary) = guide["balanceCheck"]["summary"].as_str() {
            lines.push(summary.to_owned());
        }
        lines.extend(
            array(&guide["steps"])
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_owned),
        );
    }
    lines.join("\n")
}

struct Check<'a> {
    id: i64,
    model: &'a str,
    target: &'a str,
    provider: Value,
    started: String,
}

impl Check<'_> {
    async fn run(
        &self,
        core: &Core,
        ctx: &Context,
        transport: &impl Sender,
        proxy: &Value,
    ) -> Result<Value> {
        let model = self.model;
        let root = service(core)?;
        let secrets = ctx.secrets(&self.provider);
        let via_proxy = self.target == "proxy";
        let endpoint = if via_proxy {
            let port = proxy["settings"]["port"]
                .as_u64()
                .filter(|n| (1..=65535).contains(n))
                .ok_or_else(|| Error::bad("本地代理端口无效。"))?;
            measure::v1_url(&format!("http://127.0.0.1:{port}"), "responses")?
        } else if self.provider.is_object() {
            // 这里测试用户保存的 API 基址，保留第三方自定义路径，不将其凭据回退到官网。
            let mut url = measure::base_url(s(&self.provider, "baseUrl"))?;
            url.set_path(&format!("{}/responses", url.path().trim_end_matches('/')));
            url
        } else {
            measure::v1_url(root.as_str(), "responses")?
        };
        current(core, &ctx.session)?;
        let online = step(
            transport,
            workbench(root, self.id, model, &ctx.session)?,
            &secrets,
        )
        .await;
        current(core, &ctx.session)?;
        let mut local = json!({"status":"skipped","ok":false,"latencyMs":null,"firstTokenMs":null,
            "target":self.target,"endpoint":endpoint.as_str(),"model":model});
        if online["ok"] == true {
            if via_proxy && proxy["running"] != true {
                local["status"] = json!("failed");
                local["latencyMs"] = json!(0);
                local["error"] = error(
                    "PROXY_NOT_RUNNING",
                    "本地代理服务未启动，请先启动本地代理，或选择「本机直连 API」。",
                );
            } else {
                let granted;
                let key = if via_proxy {
                    "local-diagnostics"
                } else if self.provider.is_object() {
                    s(&self.provider, "apiKey")
                } else if ctx.session["backend"] == "newapi" {
                    let active = cloud::Session::required(core)?;
                    granted =
                        newapi::keys::diagnostic_key(&active, &ctx.item, &ctx.group, model).await?;
                    current(core, &ctx.session)?;
                    granted.as_str()
                } else {
                    &ctx.key
                };
                let mut local_secrets = secrets.to_vec();
                local_secrets.push(key);
                if let Some(raw) = key.strip_prefix("sk-") {
                    local_secrets.push(raw);
                }
                local = step(transport, local_post(endpoint, model, key)?, &local_secrets).await;
                local["target"] = json!(self.target);
            }
        }
        current(core, &ctx.session)?;
        let online_failed = online["ok"] != true;
        let overall = if online_failed {
            "online_failed"
        } else if local["ok"] != true {
            "local_failed"
        } else {
            "passed"
        };
        let mut result = json!({"startedAt":self.started,"overallStatus":overall,"keyId":self.id,
            "keyName":ctx.item["name"].as_str().filter(|v|!v.is_empty()).map(str::to_owned).unwrap_or_else(||format!("密钥 {}",self.id)),
            "groupId":ctx.group["id"],"groupName":ctx.group["name"],"model":model});
        if overall == "passed" {
            result["contactAdmin"] = json!(false);
            result["advice"] = json!("工作台在线连接与本地连接均已通过本次检测。");
        } else {
            let failure = if online_failed { &online } else { &local };
            let status = failure["error"]["httpStatus"].as_u64();
            let balance = if status == Some(403) {
                let data = cloud::remote(core, "GET", "auth/me", &Value::Null)
                    .await
                    .ok();
                data.and_then(|row| {
                    ["balance", "credits", "quota", "remain_quota"]
                        .iter()
                        .find_map(|&k| diagnostic_amount(&row[k]))
                })
            } else {
                None
            };
            let (contact, guide) = guidance(online_failed, status, ctx, balance);
            result["contactAdmin"] = json!(contact);
            result["advice"] = guide["title"].clone();
            result["guidance"] = guide;
        }
        result["finishedAt"] = json!(now());
        result["online"] = online;
        result["local"] = local;
        let session = current(core, &ctx.session)?;
        scrub_value(&mut result, &secrets);
        scrub_value(
            &mut result,
            &[s(&session, "token"), s(&session, "refreshToken")],
        );
        result["diagnosticReport"] = Value::String(diagnostic_report(&result));
        Ok(result)
    }
}

pub(super) async fn check(core: &Core, params: &Value) -> Result<Value> {
    fields(params, &["keyId", "model", "localTarget", "providerId"])?;
    let started = now();
    let id = key_id(params, false)?;
    let model = text(&params["model"], 256)?;
    if !slug(model) {
        return Err(Error::bad("工作台模型标识无效。"));
    }
    let target = match params.get("localTarget") {
        None => "direct",
        Some(v) => v
            .as_str()
            .filter(|v| matches!(*v, "direct" | "proxy"))
            .ok_or_else(|| Error::bad("请选择本机直连或本地代理。"))?,
    };
    let provider_id = params.get("providerId").map(|v| text(v, 512)).transpose()?;
    if !chat_model(model) {
        return Err(unsupported());
    }
    let ctx = context(core, id, Some(model)).await?;
    if ctx.media.contains(model) {
        return Err(unsupported());
    }
    let provider = if let Some(pid) = provider_id
        && target == "direct"
    {
        let p = core.db.provider(pid)?;
        if p["protocol"] != "openai-responses" {
            return Err(unsupported());
        }
        p
    } else {
        Value::Null
    };
    let check = Check {
        id,
        model,
        target,
        provider,
        started,
    };
    check.run(core, &ctx, core, &core.proxy_status()?).await
}

#[cfg(test)]
mod tests {
    use super::super::tests::{Memory, body, isolated, mock, patch, stream};
    use super::*;

    fn session() -> Value {
        json!({"account":{"id":38},"token":"fixture-session","refreshToken":"fixture-refresh"})
    }

    fn raw() -> Value {
        json!({"key":"fixture-secret","item":{"group_id":65,"name":"诊断 fixture-secret","status":"active","quota":0,"quota_used":0}})
    }

    fn group() -> Value {
        json!({"id":65,"name":"测试 GPT","protocol":"openai-responses","platform":"openai","models":[{"name":"隐藏媒体","video_prices":{"1":2}},{"name":"movie-test","video_prices":{"s":2}}]})
    }

    fn ctx() -> Context {
        Context::new(raw(), &json!({"groups":[group()]}), session()).unwrap()
    }

    fn request() -> Check<'static> {
        Check {
            id: 17,
            model: "gpt-test",
            target: "direct",
            provider: Value::Null,
            started: now(),
        }
    }

    fn online_ok() -> reqwest::Response {
        stream("data: {\"choices\":[{\"delta\":{\"content\":\"OK\"}}]}\r\n\r\ndata: [DONE]\r\n\r\n")
    }

    fn safe(v: &Value) {
        let text = v.to_string();
        for part in [
            "fixture-secret",
            "fixture-session",
            "fixture-refresh",
            "opaque-credential",
            "eyJfixture.payload.signature",
            "fixture-provider",
            "sk-private",
        ] {
            assert!(!text.contains(part), "检测结果含不应返回的凭据");
        }
    }

    #[test]
    fn model_filter_honors_group_key_media_and_deduplication() {
        for flag in [
            json!({"platform":"anthropic"}),
            json!({"platform":"gemini"}),
            json!({"claude_code_only":true}),
            json!({"protocol":"gemini-native"}),
            json!({"name":"视频"}),
            json!({"platform":"image"}),
        ] {
            let groups = json!({"groups":[patch(group(),flag)]});
            assert_eq!(
                Context::new(raw(), &groups, session())
                    .err()
                    .unwrap()
                    .status,
                422
            );
        }
        let mut inactive = raw();
        inactive["item"]["status"] = json!("inactive");
        assert_eq!(
            Context::new(inactive, &json!({"groups":[group()]}), session())
                .err()
                .unwrap()
                .status,
            422
        );
        let models=model_list(&ctx(),&json!({"models":[
            "gpt-test","deepseek-chat",{"id":"deepseek-chat","label":"深度求索"},
            "Claude-opus","gemini-3","gpt-image-2","sora-2","grok-imagine-video","movie-test","bad name"
        ]})).unwrap();
        assert_eq!(
            models,
            json!([{"id":"gpt-test","label":"gpt-test"},{"id":"deepseek-chat","label":"深度求索"}])
        );
        assert!(model_list(&ctx(), &json!({})).is_err());
    }

    #[tokio::test]
    async fn online_failure_skips_local_and_scrubs_every_field() {
        let (_dir, core) = isolated();
        core.db.set("phuketSession", &session()).unwrap();
        let transport = Memory::new([mock(
            503,
            json!({"error":{
                "type":"capacity fixture-secret","code":"busy fixture-session","message":"无容量 fixture-refresh sk-private"
            }}),
        )]);
        let result = request()
            .run(&core, &ctx(), &transport, &Value::Null)
            .await
            .unwrap();
        assert_eq!(result["overallStatus"], "online_failed");
        assert_eq!(result["contactAdmin"], true);
        assert_eq!(result["local"]["status"], "skipped");
        assert!(result["local"]["latencyMs"].is_null());
        assert_eq!(result["online"]["error"]["code"], "HTTP_503");
        assert!(s(&result, "diagnosticReport").contains("无容量"));
        assert_eq!(transport.calls.lock().len(), 1);
        safe(&result);
    }

    #[tokio::test]
    async fn workbench_and_direct_headers_are_disjoint_and_model_calls_are_single() {
        let (_dir, core) = isolated();
        core.db.set("phuketSession", &session()).unwrap();
        let transport = Memory::new([
            online_ok(),
            stream(concat!(
                "event: response.output_text.delta\ndata: {\"delta\":\"OK\"}\n\n",
                "event: response.completed\ndata: {\"response\":{\"status\":\"completed\"}}\n\n"
            )),
        ]);
        let result = request()
            .run(&core, &ctx(), &transport, &Value::Null)
            .await
            .unwrap();
        assert_eq!(result["overallStatus"], "passed");
        for key in ["online", "local"] {
            assert_eq!(result[key]["previewText"], "OK");
            assert!(result[key]["firstTokenMs"].is_number());
        }
        safe(&result);
        let calls = transport.calls.lock();
        assert_eq!(calls.len(), 2);
        assert_eq!(calls[0].url().path(), "/api/v1/workbench/chat/completions");
        assert_eq!(calls[0].headers()["x-user-ui-request"], "1");
        assert_eq!(calls[0].headers()["x-api-key-id"], "17");
        assert_eq!(
            calls[0].headers()["authorization"],
            "Bearer fixture-session"
        );
        assert_eq!(
            body(&calls[0]),
            json!({"model":"gpt-test","messages":[{"role":"user","content":"请仅回复 OK"}],"stream":true,"max_tokens":32})
        );
        assert_eq!(calls[1].url().path(), "/v1/responses");
        assert_eq!(calls[1].headers()["authorization"], "Bearer fixture-secret");
        assert!(!calls[1].headers().contains_key("x-api-key-id"));
        assert!(!calls[1].headers().contains_key("cookie"));
        assert_eq!(
            body(&calls[1]),
            json!({"model":"gpt-test","input":"请仅回复 OK","stream":true,"store":false,"max_output_tokens":32})
        );
        let post = local_post(
            Url::parse("https://ai.phuketcore.com/v1/responses").unwrap(),
            "gpt-test",
            "fixture-secret",
        )
        .unwrap();
        assert!(post.body["prompt_cache_key"].is_string());
        assert_eq!(
            post.body["prompt_cache_key"],
            post.body["client_metadata"]["session_id"]
        );
        assert_eq!(
            post.body["prompt_cache_key"],
            post.body["client_metadata"]["thread_id"]
        );
    }

    #[tokio::test]
    async fn proxy_stopped_running_and_http_failure_guidance() {
        let (_dir, core) = isolated();
        core.db.set("phuketSession", &session()).unwrap();
        let mut req = request();
        req.target = "proxy";
        let mut proxy = json!({"running":false,"settings":{"port":12345}});
        let transport = Memory::new([online_ok()]);
        let result = req.run(&core, &ctx(), &transport, &proxy).await.unwrap();
        assert_eq!(result["local"]["error"]["code"], "PROXY_NOT_RUNNING");
        assert_eq!(transport.calls.lock().len(), 1);
        proxy["running"] = json!(true);
        let transport = Memory::new([
            mock(200, json!({"choices":[{"message":{"content":"OK"}}]})),
            mock(200, json!({"output":[{"content":[{"text":"OK"}]}]})),
        ]);
        let result = req.run(&core, &ctx(), &transport, &proxy).await.unwrap();
        assert_eq!(result["overallStatus"], "passed");
        assert_eq!(result["local"]["target"], "proxy");
        assert_eq!(
            transport.calls.lock()[1].headers()["authorization"],
            "Bearer local-diagnostics"
        );
        assert_eq!(
            result["local"]["endpoint"],
            "http://127.0.0.1:12345/v1/responses"
        );
        let mut req = request();
        req.provider = json!({"baseUrl":"https://example.invalid/v1","apiKey":"fixture-provider"});
        let transport = Memory::new([
            online_ok(),
            mock(
                502,
                json!({"error":{"type":"upstream_error","code":"bad_gateway",
            "message":"详情 fixture-provider Bearer opaque-credential eyJfixture.payload.signature"}}),
            ),
        ]);
        let result = req.run(&core, &ctx(), &transport, &proxy).await.unwrap();
        safe(&result);
        assert_eq!(
            transport.calls.lock()[1].headers()["authorization"],
            "Bearer fixture-provider"
        );
        assert_eq!(result["local"]["error"]["httpStatus"], 502);
        assert_eq!(result["local"]["error"]["upstreamCode"], "bad_gateway");
        assert_eq!(result["contactAdmin"], false);
        assert_eq!(result["guidance"]["action"], "check_network");
    }

    #[tokio::test]
    async fn embedded_parameter_rejection_and_nonempty_response_required() {
        let (_dir, core) = isolated();
        core.db.set("phuketSession", &session()).unwrap();
        let transport = Memory::new([
            online_ok(),
            stream(concat!(
                "event: response.failed\n",
                "data: {\"response\":{\"status\":\"failed\",\"error\":{\"type\":\"invalid_request_error\",\"code\":\"invalid_parameter\"}}}\n\n"
            )),
        ]);
        let result = request()
            .run(&core, &ctx(), &transport, &Value::Null)
            .await
            .unwrap();
        assert_eq!(transport.calls.lock().len(), 2);
        assert_eq!(result["local"]["error"]["httpStatus"], 400);
        assert_eq!(
            result["local"]["error"]["upstreamCode"],
            "invalid_parameter"
        );
        assert_eq!(result["guidance"]["action"], "contact_admin");
        let transport = Memory::new([mock(200, json!({"choices":[]}))]);
        let result = request()
            .run(&core, &ctx(), &transport, &Value::Null)
            .await
            .unwrap();
        assert_eq!(result["online"]["error"]["code"], "INVALID_RESPONSE");
        assert_eq!(result["local"]["status"], "skipped");
    }

    #[test]
    fn balance_quota_and_distinct_online_local_actions() {
        let mut ctx = ctx();
        for (online, status, balance, quota, used, action, admin) in [
            (false, 400, None, 0.0, 0.0, "contact_admin", true),
            (true, 422, None, 0.0, 0.0, "contact_admin", true),
            (false, 403, Some(0.0), 0.0, 0.0, "recharge", false),
            (true, 403, Some(88.5), 10.0, 10.0, "recharge", false),
            (
                true,
                403,
                Some(88.5),
                10.0,
                9.5,
                "create_key_and_retest",
                true,
            ),
            (false, 403, None, 0.0, 0.0, "contact_admin", true),
            (false, 429, None, 0.0, 0.0, "new_chat_codex_deeplink", false),
            (true, 429, None, 0.0, 0.0, "new_chat_codex_deeplink", true),
            (false, 503, None, 0.0, 0.0, "check_network", false),
            (false, 500, None, 0.0, 0.0, "check_network", true),
        ] {
            ctx.item["quota"] = json!(quota);
            ctx.item["quota_used"] = json!(used);
            let (contact, guide) = guidance(online, Some(status), &ctx, balance);
            assert_eq!(contact, admin);
            assert_eq!(guide["action"], action);
            if status == 403 {
                assert_eq!(guide["balanceCheck"]["checked"], balance.is_some());
                assert_eq!(
                    guide["balanceCheck"]["sufficient"],
                    action == "create_key_and_retest"
                );
                assert_eq!(
                    guide.get("recreateGroupId").is_some(),
                    action == "create_key_and_retest"
                );
            } else {
                assert!(guide.get("balanceCheck").is_none());
            }
        }
    }

    #[test]
    fn quota_requires_reported_evidence_before_advising_key_creation_or_recharge() {
        let mut ctx = ctx();
        for (quota, used) in [
            (json!(null), json!(0)),
            (json!(2.5), json!(null)),
            (json!(-1), json!(0)),
            (json!(2.5), json!("-0.25")),
            (json!("1e-500"), json!(1)),
            (json!(2.5), json!("1e-500")),
            (json!("2.5"), json!("2.4999999999999999999")),
            (json!("9007199254740993"), json!("9007199254740992")),
            (
                json!(9_007_199_254_740_993_u64),
                json!(9_007_199_254_740_992_u64),
            ),
        ] {
            ctx.item["quota"] = quota;
            ctx.item["quota_used"] = used;
            let (_, guide) = guidance(true, Some(403), &ctx, Some(0.25));
            assert_eq!(guide["action"], "contact_admin");
            assert!(guide.get("recreateGroupId").is_none());
            let check = &guide["balanceCheck"];
            assert_eq!(check["checked"], false);
            assert_eq!(check["sufficient"], false);
            assert!(check["keyQuota"].is_number() && check["keyQuotaUsed"].is_number());
            assert!(s(check, "summary").contains("未知"));
        }
    }

    #[test]
    fn diagnostic_amount_distinguishes_real_zero_negative_values_and_small_decimals() {
        for (raw, n) in [
            (json!(0.0), 0.0),
            (json!("0.0000E-200"), 0.0),
            (json!("2.50e-1"), 0.25),
            (json!("4e-5"), 0.00004),
            (json!("000.0000400"), 0.00004),
            (json!("1e-8"), 1e-8),
            (json!("-4e-5"), -0.00004),
            (json!(-2.5), -2.5),
        ] {
            assert_eq!(diagnostic_amount(&raw), Some(n));
        }
        for v in [
            json!(null),
            json!(false),
            json!("1e-500"),
            json!("-1e-500"),
            json!("1e999"),
            json!("3点"),
        ] {
            assert!(diagnostic_amount(&v).is_none());
        }
        let mut ctx = ctx();
        for (quota, used, balance, want) in [
            (
                json!("0.0"),
                json!(null),
                Some(0.25),
                "create_key_and_retest",
            ),
            (
                json!("8e-5"),
                json!("4e-5"),
                Some(0.00004),
                "create_key_and_retest",
            ),
            (json!(2.5), json!(0), Some(0.25), "create_key_and_retest"),
            (json!("4e-5"), json!(0.00004), Some(0.25), "recharge"),
            (json!("2.50"), json!("25e-1"), None, "recharge"),
            (json!(null), json!(null), Some(-0.00004), "recharge"),
            (json!(null), json!(null), Some(0.0), "recharge"),
            (json!(2.5), json!(0), None, "contact_admin"),
        ] {
            ctx.item["quota"] = quota;
            ctx.item["quota_used"] = used;
            for online in [true, false] {
                let (_, guide) = guidance(online, Some(403), &ctx, balance);
                assert_eq!(guide["action"], want);
                assert_eq!(
                    guide["balanceCheck"]["sufficient"],
                    want == "create_key_and_retest"
                );
            }
        }
    }
}
