//! 一轮只读取一次供应商、模型映射和档位。重试不能改变用户选择的目标。
use super::*;
use crate::aggregation::is_alias;
use crate::protocol::{self, Direction};
use axum::http::Uri;
use percent_encoding::{NON_ALPHANUMERIC, percent_decode_str, utf8_percent_encode};
use sha2::{Digest, Sha256};
use std::{collections::HashSet, net::IpAddr};

mod aggregate;

pub(super) const SAFE_OPENAI: &[&str] = &[
    "session_id",
    "session-id",
    "thread_id",
    "thread-id",
    "x-session-id",
    "x-thread-id",
    "conversation_id",
    "x-codex-turn-state",
    "x-codex-routing-hint",
    "x-codex-window-id",
    "x-codex-installation-id",
    "x-codex-root-turn-id",
    "x-codex-beta-features",
    "x-openai-subagent",
    "x-client-request-id",
    "user-agent",
    "originator",
];
const SAFE_CLAUDE: &[&str] = &[
    "anthropic-version",
    "anthropic-beta",
    "anthropic-dangerous-direct-browser-access",
    "user-agent",
    "x-claude-code-session-id",
    "x-app",
    "x-session-id",
    "session-id",
    "session_id",
    "x-client-request-id",
];
pub(super) fn pick(headers: &HeaderMap, keys: &[&'static str]) -> HeaderMap {
    let mut out = HeaderMap::new();
    for &name in keys {
        if let Some(v) = headers
            .get(name)
            .filter(|v| !v.is_empty() && v.len() <= 8192)
        {
            out.insert(name, v.clone());
        }
    }
    out
}
pub(super) fn identity(headers: &HeaderMap) -> &str {
    [
        "session-id",
        "session_id",
        "thread-id",
        "thread_id",
        "x-session-id",
        "x-thread-id",
        "conversation_id",
        "x-claude-code-session-id",
    ]
    .into_iter()
    .map(|k| header_text(headers, k))
    .find(|v| !v.is_empty())
    .unwrap_or("")
}
pub(super) fn digest<T: serde::Serialize + ?Sized>(v: &T) -> String {
    let mut hash = Sha256::new();
    let _ = serde_json::to_writer(&mut hash, v);
    hex::encode(hash.finalize())
}
pub(super) fn scope(p: &Value) -> String {
    digest(&(
        &p["protocol"],
        s(p, "baseUrl").trim_end_matches('/'),
        &p["apiKey"],
    ))
}
pub(super) fn phuket(url: &str) -> bool {
    Url::parse(url)
        .ok()
        .is_some_and(|u| matches!(u.host_str(), Some("ai.pukitcore.com" | "ai.phuketcore.com")))
}
pub(super) fn strip_version<'a>(url: &'a str, version: &str) -> &'a str {
    let base = url.trim_end_matches('/');
    if base
        .get(base.len().saturating_sub(version.len())..)
        .is_some_and(|v| v.eq_ignore_ascii_case(version))
    {
        &base[..base.len() - version.len()]
    } else {
        base
    }
}
fn is_loop(host: &str) -> bool {
    let h = host.trim_matches(['[', ']']).trim_end_matches('.');
    h == "localhost"
        || h.ends_with(".localhost")
        || h.parse::<IpAddr>().is_ok_and(|ip| {
            let ip = ip.to_canonical();
            ip.is_loopback() || ip.is_unspecified()
        })
}
fn valid_path(path: &str) -> bool {
    let mut value = std::borrow::Cow::Borrowed(path);
    for _ in 0..4 {
        if value.contains(['\\', '?', '#', '\0', '\n', '\r'])
            || value.starts_with("//")
            || value.split('/').any(|v| matches!(v, "." | ".."))
        {
            return false;
        }
        if !value.contains('%') {
            return true;
        }
        let Ok(next) = percent_decode_str(&value).decode_utf8() else {
            return false;
        };
        if next == value {
            return false;
        }
        value = std::borrow::Cow::Owned(next.into_owned());
    }
    false
}
pub(super) fn endpoint(
    p: &Value,
    path: &str,
    query: Option<&str>,
    settings: &Value,
) -> Result<Url> {
    let invalid = || Error::bad("供应商地址或请求路径无效。");
    let base = s(p, "baseUrl");
    if base.contains('\\')
        || base.chars().any(|c| c.is_whitespace() || c.is_control())
        || !valid_path(path)
        || !(path.starts_with("/v1/") || path.starts_with("/v1beta/"))
    {
        return Err(invalid());
    }
    let version = if p["protocol"] == GOOGLE {
        "/v1beta"
    } else {
        "/v1"
    };
    let mut url = Url::parse(strip_version(base, version)).map_err(|_| invalid())?;
    if !matches!(url.scheme(), "http" | "https")
        || url.host_str().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
        || !valid_path(url.path())
    {
        return Err(invalid());
    }
    if is_loop(url.host_str().unwrap_or_default())
        && (url.port_or_known_default() == Some(port(settings)?)
            || url.port_or_known_default() == Some(15720))
    {
        return Err(Error::conflict("供应商不能指回本地代理或管理服务。"));
    }
    url.set_path(&format!("{}{path}", url.path().trim_end_matches('/')));
    // 保持原参数顺序与编码，仅丢弃可能携带调用方凭据的字段。
    if let Some(query) = query {
        let clean = query
            .split('&')
            .filter(|part| {
                let key = part.split('=').next().unwrap_or("");
                let key = percent_decode_str(key)
                    .decode_utf8_lossy()
                    .to_ascii_lowercase();
                !matches!(
                    key.as_str(),
                    "key"
                        | "api_key"
                        | "api-key"
                        | "apikey"
                        | "access_token"
                        | "token"
                        | "authorization"
                        | "x-api-key"
                        | "x-goog-api-key"
                        | "auth"
                        | "password"
                        | "secret"
                )
            })
            .collect::<Vec<_>>()
            .join("&");
        if !clean.is_empty() {
            url.set_query(Some(&clean));
        }
    }
    Ok(url)
}

fn claude_model(model: &str, p: &Value) -> String {
    let map = &p["claudeModelMap"];
    let lower = model.to_ascii_lowercase();
    let alias = ["opus", "sonnet", "haiku"]
        .into_iter()
        .filter_map(|k| lower.find(k).map(|i| (i, k)))
        .min();
    if let Some((_, key)) = alias
        && !s(map, key).is_empty()
    {
        return s(map, key).to_owned();
    }
    if !model.is_empty() && model != "default" {
        return model.into();
    }
    if !s(map, "defaultModel").is_empty() {
        return s(map, "defaultModel").into();
    }
    if !s(p, "model").is_empty() {
        return s(p, "model").into();
    }
    model.into()
}
fn conversation(body: &Value) -> String {
    protocol::derive_conversation_cache_key(s(body, "instructions"), &body["input"])
        .unwrap_or_default()
}
pub(super) fn attach_identity(body: &mut Value, identity: &str) {
    let session = if identity.is_empty() {
        crate::id()
    } else {
        identity.to_owned()
    };
    if !body["client_metadata"].is_object() {
        body["client_metadata"] = json!({});
    }
    for key in ["session_id", "thread_id"] {
        if s(&body["client_metadata"], key).trim().is_empty() {
            body["client_metadata"][key] = json!(session);
        }
    }
}
pub(super) fn valid_id(id: &str, limit: usize) -> bool {
    !id.is_empty()
        && id.len() <= limit
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._:-".contains(&b))
}

pub(super) struct Plan {
    pub cfg: Value,
    pub method: Method,
    pub headers: HeaderMap,
    pub route: String,
    query: Option<String>,
    pub model: String,
    pub client: &'static str,
    pub source: String,
    pub all: Arc<Vec<Value>>,
    candidates: Vec<usize>,
    pub local_names: Vec<String>,
    pub dsh: bool,
    pub google: bool,
    pub anthropic: bool,
    pub google_models: bool,
    pub target: Option<String>,
    pub aggregated: bool,
    pub local_catalog: Option<Value>,
    fast: Value,
    pub virtual_tier: Option<&'static str>,
    forced: Option<&'static str>,
    pub missing: Option<Error>,
}
pub(super) struct Attempt {
    pub url: Url,
    pub headers: HeaderMap,
    pub body: Value,
    pub base: String,
    pub direction: Option<Direction>,
    pub count_tokens: bool,
    pub hybrid: Option<String>,
    pub native: bool,
}
impl Plan {
    pub fn read_only(&self) -> bool {
        self.method == Method::GET || self.method == Method::HEAD
    }
    pub fn discovery(&self) -> bool {
        self.route == "/v1/models"
    }
    pub fn responses(&self) -> bool {
        self.route == "/v1/responses"
    }
    pub fn gpt(&self) -> bool {
        self.responses() || self.route == "/v1/chat/completions"
    }
    pub fn len(&self) -> usize {
        self.candidates.len()
    }
    pub fn provider(&self, i: usize) -> &Value {
        &self.all[self.candidates[i]]
    }
    pub fn timeout(&self) -> u64 {
        self.cfg["requestTimeoutMs"]
            .as_u64()
            .unwrap_or(300_000)
            .clamp(1, 1_800_000)
    }
    pub fn new(
        core: &Core,
        cfg: Value,
        method: Method,
        uri: &Uri,
        headers: HeaderMap,
        input: &Value,
    ) -> Result<Self> {
        let path = uri.path().trim_end_matches('/');
        if !valid_path(path)
            || !input.is_object()
            || input.get("model").is_some_and(|v| {
                v.as_str()
                    .is_none_or(|m| m.chars().count() > 256 || m.chars().any(char::is_control))
            })
        {
            return Err(Error::bad(
                "请求路径无效，或请求体不是包含合法模型名的 JSON 对象。",
            ));
        }
        let prefix = [
            "/deepseek-harness",
            "/claude-desktop",
            "/claude",
            "/gemini",
            "/antigravity",
        ]
        .into_iter()
        .find(|x| path.strip_prefix(x).is_some_and(|r| r.starts_with('/')))
        .unwrap_or("");
        let route = &path[prefix.len()..];
        let dsh = prefix == "/deepseek-harness";
        let desktop = prefix == "/claude-desktop";
        let google = route.starts_with("/v1beta/");
        let discovery = route == "/v1/models";
        let claude_discovery = discovery
            && !dsh
            && (desktop || prefix == "/claude" || headers.contains_key("anthropic-version"));
        let anthropic = desktop
            || claude_discovery
            || matches!(route, "/v1/messages" | "/v1/messages/count_tokens");
        let gpt = matches!(route, "/v1/responses" | "/v1/chat/completions");
        let client = if dsh {
            DSH
        } else if google {
            if prefix == "/antigravity" {
                "antigravity"
            } else {
                "gemini"
            }
        } else if desktop {
            "claude-desktop"
        } else if anthropic {
            "claude"
        } else {
            "codex"
        };
        let (raw, virtual_tier) = if !dsh && gpt {
            speed::virtual_model(s(input, "model"))
        } else {
            (s(input, "model"), None)
        };
        if virtual_tier.is_some() && (raw.is_empty() || speed::virtual_model(raw).1.is_some()) {
            return Err(Error::bad("无效的虚拟速度模型名称。"));
        }
        let mut model = if google {
            let encoded = route
                .strip_prefix("/v1beta/models/")
                .and_then(|v| v.split(['/', ':']).next())
                .unwrap_or("");
            percent_decode_str(encoded)
                .decode_utf8()
                .map_err(|_| Error::bad("模型名称编码无效。"))?
                .into_owned()
        } else {
            raw.to_owned()
        };
        if model.chars().count() > 256 || model.chars().any(char::is_control) {
            return Err(Error::bad("模型名称无效。"));
        }
        let all = core.db.snapshot()?;
        let current = |app: &str| {
            all.iter()
                .position(|p| p["appType"] == app && p["isCurrent"] == true)
        };
        let current_dsh = current(DSH);
        let current_codex = current("codex");
        let current_claude = current("claude").or_else(|| current("claude-desktop"));
        let google_models =
            discovery && dsh && current_dsh.is_some_and(|i| all[i]["protocol"] == GOOGLE);
        let source = if let Some(i) = current_dsh.filter(|_| discovery && dsh) {
            s(&all[i], "protocol")
        } else if google {
            GOOGLE
        } else if anthropic {
            CLAUDE
        } else {
            OPENAI
        };
        let principal = if anthropic && !dsh {
            current_claude
        } else {
            current(client)
        };
        let primary = principal.map_or(&Value::Null, |i| &all[i]);
        let group = core.proxy.0.catalogs.get(core, client, &all, primary)?;
        let query_model = uri.query().and_then(|query| {
            url::form_urlencoded::parse(query.as_bytes())
                .find(|(k, v)| k.eq_ignore_ascii_case("model") && (group.is_some() || is_alias(v)))
        });
        if query_model.is_some() {
            return Err(Error::bad("请通过请求体或 Gemini 模型路径选择聚合模型。"));
        }
        if let Some(group) = group {
            if virtual_tier.is_some() {
                return Err(Error::bad("聚合目录只接受完整模型标识，请勿附加速度后缀。"));
            }
            let mut plan = Self {
                cfg,
                method,
                headers,
                route: route.to_owned(),
                query: uri.query().map(str::to_owned),
                model,
                client,
                source: source.to_owned(),
                all,
                candidates: Vec::new(),
                local_names: Vec::new(),
                dsh,
                google,
                anthropic,
                google_models,
                target: None,
                aggregated: true,
                local_catalog: None,
                fast: Value::Null,
                virtual_tier: None,
                forced: None,
                missing: None,
            };
            plan.bind_aggregate(&group, principal, input)?;
            return Ok(plan);
        }
        if is_alias(&model)
            || is_alias(raw)
            || (google
                && ["generateContentRequest", "generate_content_request"]
                    .iter()
                    .any(|key| is_alias(s(&input[*key], "model"))))
        {
            return Err(Error::bad("此聚合模型已失效，请刷新目录后重新选择。"));
        }
        if prefix == "/claude" {
            return Err(Error::missing(
                "Claude 专用入口仅在该客户端启用聚合时可用。",
            ));
        }
        if route == "/v1/responses/compact" {
            return Err(Error::missing("当前线路未启用聚合压缩接口。"));
        }
        let rules = core.db.get("modelRoutes")?;
        let enabled = list(&rules)
            .iter()
            .filter_map(|r| {
                if r["enabled"] != true
                    || r["sourceClient"] != if desktop { "claude" } else { client }
                {
                    return None;
                }
                let i = all.iter().position(|p| p["id"] == r["targetProviderId"])?;
                let ok = if google || google_models {
                    dsh && all[i]["protocol"] == GOOGLE
                } else {
                    all[i]["protocol"] != GOOGLE
                        && (route != "/v1/chat/completions" || all[i]["protocol"] == OPENAI)
                };
                ok.then_some((r, i))
            })
            .collect::<Vec<_>>();
        let can_route = !discovery
            && (anthropic
                || route == "/v1/responses"
                || (dsh && (gpt || (google && !model.is_empty()))));
        let rule = if can_route {
            enabled
                .iter()
                .find(|(r, _)| r["sourceModel"] == model)
                .or_else(|| enabled.iter().find(|(r, _)| r["sourceModel"] == "*"))
                .copied()
        } else {
            None
        };
        let target = rule.map(|(r, _)| s(r, "targetModel").to_owned());
        let fast = core.db.get("fastMode")?;
        let main_index = current_codex.or_else(|| current("gpt-native"));
        let main = main_index.map(|i| &all[i]);
        let cfg_fast = current_codex
            .map(|i| &all[i]["codexFastConfig"])
            .filter(|v| v.is_object())
            .unwrap_or(&fast);
        let ultra = speed::ultra_provider(&all, current_codex, cfg_fast);
        let astra_cfg = main
            .map(|p| &p["codexFastConfig"])
            .filter(|v| v.is_object())
            .unwrap_or(&fast);
        let only = if !dsh && !anthropic && !google && (gpt || discovery) {
            crate::astra::selected(&all, main, astra_cfg)
                .and_then(|p| all.iter().position(|candidate| candidate["id"] == p["id"]))
        } else {
            None
        };
        let mut local_names = Vec::new();
        if discovery {
            if claude_discovery || dsh {
                if let Some(i) = if dsh { current_dsh } else { current_claude } {
                    if !dsh {
                        local_names.extend(
                            ["opus", "sonnet", "haiku", "defaultModel"]
                                .iter()
                                .map(|k| s(&all[i]["claudeModelMap"], k).trim())
                                .filter(|v| !v.is_empty())
                                .map(str::to_owned),
                        );
                    }
                    local_names.extend(speed::names(&all[i]));
                }
                local_names.extend(
                    enabled
                        .iter()
                        .map(|(r, _)| s(r, "sourceModel"))
                        .filter(|m| *m != "*")
                        .map(str::to_owned),
                );
            } else {
                let astra = only
                    .map(|i| {
                        speed::names(&all[i])
                            .into_iter()
                            .filter(|m| speed::astra(m))
                            .collect::<Vec<_>>()
                    })
                    .unwrap_or_default();
                local_names.extend(
                    all.iter()
                        .enumerate()
                        .filter(|(i, p)| {
                            p["isCurrent"] == true
                                && (astra_cfg["routeAstraToOnlyAstra"] != true
                                    || !crate::astra::reserved(p, astra_cfg)
                                    || main_index == Some(*i)
                                    || only == Some(*i))
                        })
                        .map(|(_, p)| p)
                        .flat_map(speed::names),
                );
                local_names.extend(astra.iter().cloned());
                local_names.extend(
                    list(&rules)
                        .iter()
                        .filter(|r| r["enabled"] == true && r["sourceModel"] != "*")
                        .map(|r| s(r, "sourceModel").to_owned()),
                );
                local_names.retain(|m| speed::virtual_model(m).1.is_none());
                if let Some(i) = current_codex
                    && core.db.get("proxyTakeover")?["codex"] == true
                    && cfg_fast["catalogSpeedVariants"] != false
                {
                    let mut base = speed::names(&all[i]);
                    if base.is_empty() {
                        base.extend(speed::FALLBACK.map(str::to_owned));
                    }
                    base.extend(astra);
                    let routed = enabled.iter().map(|(r, _)| s(r, "sourceModel")).collect();
                    local_names.extend(speed::variants(base, ultra.map(|i| &all[i]), &routed));
                }
            }
        }
        let failover = cfg["failoverEnabled"] == true;
        let mut candidates = Vec::new();
        let mut forced = virtual_tier;
        let mut missing = None;
        let queue = |protocol: &str, preferred: &str| {
            let mut pool = all
                .iter()
                .enumerate()
                .filter(|(_, p)| {
                    failover && p["inFailoverQueue"] == true && p["protocol"] == protocol
                })
                .map(|(i, _)| i)
                .collect::<Vec<_>>();
            pool.sort_by_key(|&i| !preferred.is_empty() && all[i]["appType"] != preferred);
            pool
        };
        if dsh {
            if let Some(first) = rule
                .map(|(_, i)| i)
                .or_else(|| current_dsh.filter(|&i| all[i]["protocol"] == source))
            {
                candidates.push(first);
                candidates.extend(queue(s(&all[first], "protocol"), DSH));
            }
        } else if google {
            let first = current(client)
                .or_else(|| prefix.is_empty().then(|| current("antigravity")).flatten());
            candidates.extend(first.filter(|&i| all[i]["protocol"] == GOOGLE));
            candidates.extend(queue(GOOGLE, client));
        } else if let Some((_, i)) = rule {
            candidates.push(i);
            if all[i]["protocol"] == CLAUDE {
                candidates.extend(queue(CLAUDE, ""));
            }
        } else if anthropic {
            candidates.extend(current_claude.filter(|&i| all[i]["protocol"] == CLAUDE));
            candidates.extend(
                queue(CLAUDE, "")
                    .into_iter()
                    .filter(|&i| matches!(s(&all[i], "appType"), "claude" | "claude-desktop")),
            );
        } else {
            if gpt {
                forced =
                    virtual_tier.or_else(|| Some(speed::mode(s(input, "service_tier"), cfg_fast)));
            }
            if forced == Some("ultrafast") {
                if let Some(i) = ultra {
                    candidates.push(i);
                } else {
                    missing = Some(Error::new(
                        503,
                        "ULTRAFAST_PROVIDER_MISSING",
                        "未配置 UltraFast 专属供应商，请先绑定 UltraFast 分组。",
                    ));
                }
            } else {
                let pool = all
                    .iter()
                    .enumerate()
                    .filter(|(i, p)| {
                        p["protocol"] == OPENAI
                            && matches!(s(p, "appType"), "codex" | "gpt-native")
                            && (!gpt
                                || Some(*i) == main_index
                                || (p["id"] != cfg_fast["ultraFastProviderId"]
                                    && !crate::astra::reserved(p, astra_cfg)
                                    && !speed::ultra(p)))
                    })
                    .map(|(i, _)| i)
                    .collect::<Vec<_>>();
                let native = pool
                    .iter()
                    .copied()
                    .filter(|&i| {
                        route == "/v1/responses"
                            && virtual_tier != Some("fast")
                            && !model.is_empty()
                            && all[i]["appType"] == "gpt-native"
                            && (all[i]["model"] == model
                                || list(&all[i]["availableModels"]).iter().any(|m| *m == model))
                    })
                    .min_by_key(|&i| all[i]["isCurrent"] != true);
                candidates.extend(
                    native
                        .or_else(|| current_codex.filter(|i| pool.contains(i)))
                        .or_else(|| pool.iter().copied().find(|&i| all[i]["isCurrent"] == true)),
                );
                if failover {
                    candidates.extend(
                        pool.into_iter()
                            .filter(|&i| all[i]["inFailoverQueue"] == true),
                    );
                }
                let requested = if model.is_empty() {
                    main.map(|p| s(p, "model")).unwrap_or("")
                } else {
                    &model
                };
                if gpt && astra_cfg["routeAstraToOnlyAstra"] == true && speed::astra(requested) {
                    model = requested.to_owned();
                    let vip = main.is_some_and(crate::astra::vip);
                    if !failover {
                        candidates.clear();
                    } else {
                        candidates.retain(|&i| crate::astra::vip(&all[i]) == vip);
                    }
                    if let Some(i) = only {
                        candidates.insert(0, i);
                    } else {
                        candidates.clear();
                        missing = Some(crate::astra::missing(vip));
                    }
                }
            }
        }
        let desired = target.as_deref().unwrap_or_else(|| {
            if model.is_empty() {
                candidates
                    .first()
                    .map(|&i| s(&all[i], "model"))
                    .unwrap_or("")
            } else {
                &model
            }
        });
        let mut seen = HashSet::new();
        let candidates = candidates
            .into_iter()
            .enumerate()
            .filter_map(|(idx, i)| {
                let p = &all[i];
                let key = scope(p);
                if seen.contains(&key) {
                    return None;
                }
                if idx > 0 && !discovery {
                    if core
                        .proxy
                        .0
                        .backup_cooldown
                        .active(&format!("{key}:{model}"))
                    {
                        return None;
                    }
                    let want = if p["protocol"] == CLAUDE {
                        claude_model(desired, p)
                    } else {
                        desired.to_owned()
                    };
                    let supported = list(&p["availableModels"]);
                    if !want.is_empty()
                        && !supported.is_empty()
                        && p["model"] != want
                        && !supported.iter().any(|v| *v == want)
                    {
                        return None;
                    }
                }
                seen.insert(key);
                Some(i)
            })
            .collect();
        let source = source.to_owned();
        Ok(Self {
            cfg,
            method,
            headers,
            route: route.to_owned(),
            query: uri.query().map(str::to_owned),
            model,
            client,
            source,
            all,
            candidates,
            local_names,
            dsh,
            google,
            anthropic,
            google_models,
            target,
            aggregated: false,
            local_catalog: None,
            fast,
            virtual_tier,
            forced,
            missing,
        })
    }

    pub fn prepare(&self, index: usize, mut body: Value) -> Result<Attempt> {
        let p = self.provider(index);
        let to_claude = p["protocol"] == CLAUDE;
        let direction =
            (self.target.is_some() && p["protocol"] != self.source).then_some(if to_claude {
                Direction::OpenAiToClaude
            } else {
                Direction::ClaudeToOpenAi
            });
        let count_tokens = direction.is_some() && self.route == "/v1/messages/count_tokens";
        let base = self.target.clone().unwrap_or_else(|| {
            if !self.google && self.model.is_empty() {
                s(p, "model").to_owned()
            } else {
                self.model.clone()
            }
        });
        if is_alias(&base) {
            return Err(Error::bad("供应商目标不能是本地聚合别名。"));
        }
        let cfg = if p["codexFastConfig"].is_object() {
            &p["codexFastConfig"]
        } else {
            &self.fast
        };
        let routed = if self.target.is_some() && index == 0 {
            base.clone()
        } else {
            claude_model(&base, p)
        };
        let header_id = identity(&self.headers);
        let mut hybrid = None;
        let mut translated_identity = String::new();
        if !count_tokens {
            if let Some(direction) = direction {
                translated_identity = if to_claude {
                    let id = s(&body, "prompt_cache_key").trim();
                    if id.is_empty() {
                        header_id.to_owned()
                    } else {
                        id.to_owned()
                    }
                } else {
                    String::new()
                };
                body["model"] = json!(if to_claude { &routed } else { &base });
                body = protocol::request_with_session(
                    direction,
                    body,
                    (!header_id.is_empty()).then_some(header_id),
                )?;
                if to_claude {
                    body["model"] = json!(routed);
                } else {
                    body["model"] = json!(base);
                    if !self.aggregated {
                        hybrid =
                            speed::rewrite(&mut body, p, cfg, None, self.virtual_tier.is_some());
                    }
                }
            } else if self.aggregated {
                self.apply_aggregate(&mut body, &base)?;
            } else if self.dsh {
                if self.target.is_some() && !self.google {
                    body["model"] = json!(base);
                }
            } else if self.gpt() {
                if !base.is_empty() {
                    body["model"] = json!(base);
                }
                hybrid =
                    speed::rewrite(&mut body, p, cfg, self.forced, self.virtual_tier.is_some());
            } else if self.anthropic && !self.read_only() {
                body["model"] = json!(if self.target.is_some() {
                    routed
                } else {
                    claude_model(&self.model, p)
                });
            }
        }
        if !count_tokens && (is_alias(s(&body, "model")) || hybrid.as_deref().is_some_and(is_alias))
        {
            return Err(Error::bad("映射后的模型不能是本地聚合别名。"));
        }
        let path = if self.google_models {
            "/v1beta/models".to_owned()
        } else if direction.is_some() {
            if to_claude {
                "/v1/messages".into()
            } else {
                "/v1/responses".into()
            }
        } else if self.google && self.target.is_some() {
            let old = self
                .route
                .strip_prefix("/v1beta/models/")
                .and_then(|v| v.split(['/', ':']).next())
                .unwrap_or("");
            let new = utf8_percent_encode(&base, NON_ALPHANUMERIC)
                .to_string()
                .replace("%2D", "-")
                .replace("%2E", ".")
                .replace("%5F", "_");
            self.route.replacen(
                &format!("/v1beta/models/{old}"),
                &format!("/v1beta/models/{new}"),
                1,
            )
        } else {
            self.route.clone()
        };
        let query = if direction.is_some() && !self.responses() {
            None
        } else {
            self.query.as_deref()
        };
        let url = endpoint(p, &path, query, &self.cfg)?;
        let native =
            self.responses() && !self.read_only() && direction.is_none() && p["protocol"] == OPENAI;
        let metadata = &body["client_metadata"];
        let thread = s(metadata, "thread_id");
        let thread_id = if index == 0
            && native
            && speed::only_astra(p)
            && speed::astra(&base)
            && phuket(url.as_str())
            && valid_id(thread, 128)
        {
            thread
        } else {
            ""
        };
        let stable = [
            s(&body, "prompt_cache_key"),
            &translated_identity,
            header_id,
            s(metadata, "session_id"),
            thread_id,
        ]
        .into_iter()
        .map(str::trim)
        .find(|v| !v.is_empty())
        .map(str::to_owned)
        .unwrap_or_else(|| {
            if !self.read_only() && !to_claude && (self.responses() || direction.is_some()) {
                conversation(&body)
            } else {
                String::new()
            }
        });
        if !self.read_only() && !to_claude && path.ends_with("/responses") && phuket(url.as_str()) {
            attach_identity(&mut body, &stable);
        }
        let mut headers = if to_claude {
            if direction.is_some() {
                let mut h = HeaderMap::new();
                put_header(&mut h, "user-agent", "claude-cli/2.1.0 (external, cli)");
                put_header(&mut h, "x-claude-code-session-id", &stable);
                h
            } else {
                pick(&self.headers, SAFE_CLAUDE)
            }
        } else if p["protocol"] == GOOGLE {
            HeaderMap::new()
        } else {
            pick(&self.headers, SAFE_OPENAI)
        };
        let key = s(p, "apiKey");
        let credential = |v: &str| -> Result<HeaderValue> {
            let mut h = HeaderValue::from_str(v).map_err(|_| Error::bad("供应商凭据格式无效。"))?;
            h.set_sensitive(true);
            Ok(h)
        };
        if to_claude {
            headers.insert("x-api-key", credential(key)?);
            if !headers.contains_key("anthropic-version") {
                put_header(&mut headers, "anthropic-version", "2023-06-01");
            }
        } else {
            headers.insert(header::AUTHORIZATION, credential(&format!("Bearer {key}"))?);
            if p["protocol"] == GOOGLE {
                headers.insert("x-goog-api-key", credential(key)?);
            } else if (self.responses() || direction.is_some())
                && !headers.contains_key("session_id")
                && !headers.contains_key("session-id")
            {
                put_header(&mut headers, "session_id", &stable);
            }
        }
        if index > 0 || self.aggregated {
            headers.remove("x-codex-turn-state");
            headers.remove("x-codex-routing-hint");
        }
        if !self.read_only() {
            put_header(&mut headers, "content-type", "application/json");
        }
        let accept = if direction.is_some() {
            if body["stream"] == true {
                "text/event-stream"
            } else {
                "application/json"
            }
        } else {
            header_text(&self.headers, "accept")
        };
        put_header(&mut headers, "accept", accept);
        Ok(Attempt {
            url,
            headers,
            body,
            base,
            direction,
            count_tokens,
            hybrid,
            native,
        })
    }

    pub fn models(&self, mut upstream: Value) -> Value {
        let mut out = serde_json::Map::new();
        let mut add = |id: &str, fields: Option<Value>| {
            if id.is_empty() || is_alias(id) || (fields.is_none() && out.contains_key(id)) {
                return;
            }
            let mut row = json!({"id":id,"object":"model","owned_by":"phuket-switch","created":0,
                "type":"model","display_name":id,"created_at":"1970-01-01T00:00:00Z"});
            if let Some(Value::Object(extra)) = fields {
                row.as_object_mut().unwrap().extend(extra);
            }
            out.insert(id.to_owned(), row);
        };
        if self.google_models {
            for m in list(&upstream["models"]) {
                add(s(m, "name").trim_start_matches("models/"), None);
            }
            upstream = Value::Null;
        } else if let Some(Value::Array(rows)) = remove(&mut upstream, "data") {
            for row in rows {
                let id = s(&row, "id").to_owned();
                add(&id, Some(row));
            }
        }
        for m in &self.local_names {
            add(m, None);
        }
        let rows = out.into_values().collect::<Vec<_>>();
        if !upstream.is_object() {
            upstream = json!({});
        }
        upstream["object"] = json!("list");
        upstream["first_id"] = json!(rows.first().map(|m| &m["id"]));
        upstream["last_id"] = json!(rows.last().map(|m| &m["id"]));
        if upstream["has_more"].is_null() {
            upstream["has_more"] = json!(false);
        }
        upstream["data"] = Value::Array(rows);
        upstream
    }
}
