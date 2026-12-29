use super::*;

fn isolated() -> (tempfile::TempDir, Core) {
    let exe = std::env::current_exe().unwrap();
    let t = tempfile::tempdir_in(exe.parent().unwrap()).unwrap();
    let mut core = Core::isolated(t.path()).unwrap();
    core.client = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .no_proxy()
        .build()
        .unwrap();
    core.base_url = "http://127.0.0.1:9".to_owned();
    (t, core)
}

#[tokio::test]
async fn unconfigured_is_read_only_and_suggests_offline_rescue() {
    let (_t, core) = isolated();
    let before = core.db.get("aiAssistant").unwrap();
    let status = handle(&core, "GET", "/api/assistant/status", json!({}))
        .await
        .unwrap();
    assert_eq!(status["resolved"]["ready"], false);
    assert_eq!(status["resolved"]["wireApi"], "openai-completions");
    let result = handle(
        &core,
        "POST",
        "/api/assistant/chat",
        json!({"messages":[{"role":"user","content":"看看配置"}]}),
    )
    .await
    .unwrap();
    assert_eq!(result["errorCode"], "NO_KEY_CONFIGURED");
    assert_eq!(core.db.get("aiAssistant").unwrap(), before);
}

use axum::{
    Json, Router,
    body::to_bytes,
    extract::Request,
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
};

const FAKE: &str = "mock-assistant-credential-12345";
const CONFIG: &str = "/api/assistant/config";
const CHAT: &str = "/api/assistant/chat";
const DECIDE: &str = "/api/assistant/decision";
const RESCUE: &str = "/api/assistant/rescue";

struct Hit {
    method: axum::http::Method,
    path: String,
    url: String,
    headers: HeaderMap,
    body: Value,
}
struct Mock {
    base: String,
    hits: Arc<Mutex<Vec<Hit>>>,
    task: tokio::task::JoinHandle<()>,
}
impl Drop for Mock {
    fn drop(&mut self) {
        self.task.abort();
    }
}

async fn server(reply: impl Fn(&Hit, usize) -> Response + Send + Sync + 'static) -> Mock {
    let socket = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", socket.local_addr().unwrap());
    let hits = Arc::new(Mutex::new(Vec::new()));
    let app = Router::new().fallback({
        let hits = hits.clone();
        let reply = Arc::new(reply);
        move |req: Request| {
            let (hits, reply) = (hits.clone(), reply.clone());
            async move {
                let (parts, body) = req.into_parts();
                let raw = to_bytes(body, 8 * 1024 * 1024).await.unwrap();
                let hit = Hit {
                    method: parts.method,
                    path: parts.uri.path().to_owned(),
                    url: parts.uri.to_string(),
                    headers: parts.headers,
                    body: serde_json::from_slice(&raw).unwrap_or_default(),
                };
                let mut seen = hits.lock();
                let result = reply(&hit, seen.len());
                seen.push(hit);
                result
            }
        }
    });
    let task = tokio::spawn(async move { axum::serve(socket, app).await.unwrap() });
    Mock { base, hits, task }
}

fn provider(core: &Core, app: &str, base: &str, key: &str, model: &str) -> Value {
    let mut v = json!({"appType":app,"protocol":crate::protocol_for(app),"baseUrl":base,"apiKey":key,"model":model,
        "name":format!("测试 {app}"),"availableModels":[model]});
    if app == "deepseek-harness" {
        v["phuketGroupId"] = json!(127);
        v["phuketGroupName"] = json!("Deepseek-1017");
        v["phuketPlatform"] = json!("deepseek");
    }
    let item = core.db.create_provider(&v).unwrap();
    core.db.set_current(app, s(&item, "id")).unwrap()
}

fn simulated(core: &Core, method: &str, path: &str, params: Value) -> Result<Value> {
    let get = |k: &str| core.db.get(k);
    match (method, path) {
        ("GET", "/api/image-prompt") => Ok(
            json!({"codexNative":{"ready":false,"enabled":false},"config":{"defaultModel":"gpt-image-2","apiKey":"never-send-me"}}),
        ),
        ("POST", "/api/image-prompt/apply") => Ok(
            json!({"status":{"codexNative":{"ready":true},"config":{"defaultModel":params["defaultModel"]}},"system":{"changedPaths":["不输出路径"]}}),
        ),
        ("GET", "/api/network/direct-bypass") => Ok(json!({"config":get("directBypass")?})),
        ("PUT", "/api/network/direct-bypass") => {
            let mut config = get("directBypass")?;
            config
                .as_object_mut()
                .unwrap()
                .extend(params.as_object().unwrap().clone());
            core.db.set("directBypass", &config)?;
            Ok(json!({"config":config}))
        }
        ("GET" | "POST", "/api/network/startup-check") => {
            Ok(json!({"status":"completed","report":"模拟入口正常",
            "direct":{"ok":true,"latencyMs":32},"proxy":{"ok":false},
            "recommendation":{"title":"直连可达","summary":"模拟入口正常。","kind":"use_direct","suggestedDirectBypassEnabled":true}}))
        }
        ("GET", "/api/phuket/groups") => Ok(json!({"groups":[
            {"id":127,"name":"Deepseek-1017","protocol":"openai-responses","status":"active","platform":"deepseek","supportedAppTypes":["deepseek-harness","codex"],"models":[{"name":"deepseek-v4.1-flash"}]},
            {"id":155,"name":"Only astra","protocol":"openai-responses","status":"active","platform":"openai","supportedAppTypes":["codex"],"models":[{"name":"gpt-6.3-astra"}]},
            {"id":32,"name":"生图","protocol":null,"models":[]}
        ]})),
        ("PUT", "/api/fast-mode") => {
            let cfg = params["config"].clone();
            let mut system = json!({});
            if params["applyToCodex"] == true {
                let cur = core.db.current("codex")?.unwrap();
                system = crate::configs::apply(core, &cur, &json!({"fast":cfg}))?;
            }
            core.db.set("fastMode", &cfg)?;
            Ok(json!({"config":cfg,"system":system}))
        }
        ("POST", "/api/fast-mode/setup-astra-only" | "/api/fast-mode/setup-ultrafast") => {
            Ok(json!({"provider":{"id":"fixture"}}))
        }
        ("PUT", "/api/proxy/settings") => {
            core.db.set("proxySettings", &params)?;
            core.proxy_status()
        }
        ("POST", "/api/proxy/start") => {
            Ok(json!({"running":true,"baseUrl":"http://127.0.0.1:15722"}))
        }
        ("POST", "/api/proxy/stop") => Ok(json!({"running":false})),
        ("POST", "/api/proxy/takeover") => {
            let mut status = get("proxyTakeover")?;
            status[s(&params, "appType")] = params["enable"].clone();
            core.db.set("proxyTakeover", &status)?;
            Ok(json!({"proxy":core.proxy_status()?}))
        }
        ("POST", "/api/providers/refresh-models") => {
            Ok(json!({"updatedCount":1,"addedModels":["test"],"errors":[]}))
        }
        ("POST", "/api/providers") => core.db.create_provider(&params),
        ("PUT", path) if path.starts_with("/api/providers/") => core
            .db
            .update_provider(path.trim_start_matches("/api/providers/"), &params),
        ("POST", path) if path.ends_with("/activate") => {
            let id = path
                .trim_start_matches("/api/providers/")
                .trim_end_matches("/activate");
            let p = core.db.provider(id)?;
            let selected = core.db.set_current(s(&p, "appType"), id)?;
            Ok(
                json!({"provider":selected,"system":{"applied":true,"changedPaths":["不可暴露的配置路径"]}}),
            )
        }
        ("POST", "/api/routes/auto-populate") => Ok(json!({"addedCount":0})),
        ("PUT", "/api/routes") => {
            core.db.set("modelRoutes", &params["rules"])?;
            Ok(params["rules"].clone())
        }
        ("POST", "/api/routes/sync-codex-catalog") => Ok(json!({"applied":true})),
        ("POST", path) if path.starts_with("/api/backups/") && path.ends_with("/restore") => {
            Ok(json!({"changedPaths":["模拟文件"]}))
        }
        _ => Err(Error::missing("模拟路由未覆盖此操作。")),
    }
}

fn install_mock(core: &Core) {
    *core.assistant.0.mock.write() = Some(simulated);
}
fn chat_input() -> Value {
    json!({"messages":[{"role":"user","content":"检查配置"}],"mode":"configure"})
}
fn decision(plan: &Value, yes: bool) -> Value {
    json!({"id":plan["approval"]["id"],"approved":yes})
}
fn stream(events: Vec<Value>) -> Response {
    let frames = events
        .into_iter()
        .map(|ev| format!("event: {}\r\ndata: {ev}\r\n\r\n", s(&ev, "type")))
        .collect::<String>();
    (
        [(header::CONTENT_TYPE, "text/event-stream; charset=utf-8")],
        frames,
    )
        .into_response()
}
fn completion_call(tool: &str, args: Value) -> Value {
    json!({"id":id(),"type":"function","function":{"name":tool,"arguments":args.to_string()}})
}
fn responses_call(tool: &str, args: Value) -> Value {
    json!({"type":"function_call","name":tool,"call_id":"response-call","arguments":args.to_string()})
}
async fn custom(core: &Core, server: &Mock, wire: &str, model: &str) {
    let cfg =
        json!({"source":"custom","model":model,"baseUrl":server.base,"apiKey":FAKE,"wireApi":wire});
    let updated = handle(core, "PUT", CONFIG, cfg).await.unwrap();
    assert!(updated["resolved"]["ready"] == true);
    assert!(!updated.to_string().contains(FAKE));
}

#[tokio::test]
async fn deepseek_reads_then_confirms_once_preserving_reasoning_and_real_isolated_config() {
    let (_t, core) = isolated();
    install_mock(&core);
    let mock=server(|_,i|Json(match i{
        0=>json!({"choices":[{"message":{"content":"","reasoning_content":"模拟推理字段","tool_calls":[completion_call("inspect_workspace_state",json!({}))]}}],
            "usage":{"prompt_tokens":120,"completion_tokens":25}}),
        1=>json!({"choices":[{"message":{"content":"","tool_calls":[
            completion_call("configure_codex_options",json!({"codexContextWindow":500000,"codexAutoCompactTokenLimit":450000,"applyToCodex":true})),
            completion_call("configure_direct_bypass",json!({"enabled":true,"mode":"skip-proxy"}))]}}],
            "usage":{"prompt_tokens":240,"completion_tokens":40}}),
        _=>json!({"choices":[{"message":{"content":format!("处理完成，{FAKE} 或 sk-placeholder-abcd")}}],
            "usage":{"prompt_tokens":310,"completion_tokens":30}})
    }).into_response()).await;
    provider(
        &core,
        "codex",
        &mock.base,
        "opaque-codex-test-value",
        "gpt-6.3-astra",
    );
    provider(
        &core,
        "deepseek-harness",
        &mock.base,
        FAKE,
        "deepseek-v4.1-flash",
    );
    let status = config::status(&core).unwrap();
    assert_eq!(status["resolved"]["wireApi"], "openai-completions");
    assert!(!status.to_string().contains(FAKE));
    core.db
        .set("imagePrompt", &json!({"apiKey":"mock-images-value"}))
        .unwrap();
    core.db.set("phuketSession",&json!({"token":"mock-session-value","refreshToken":"mock-refresh-value","account":{"username":"private-name","balance":12}})).unwrap();
    let plan=handle(&core,"POST",CHAT,json!({"mode":"configure","messages":[{"role":"user",
        "content":"设置上下文：mock-session-value mock-refresh-value opaque-codex-test-value mock-images-value sk-not-real.abc-123"}]})).await.unwrap();
    assert_eq!(plan["changed"], false);
    assert!(s(&plan["approval"], "preview").contains("500000"), "{plan}");
    assert_eq!(list(&plan["steps"]).len(), 1);
    assert_eq!(core.db.get("directBypass").unwrap()["enabled"], false);
    let file = core.home.join(".codex/config.toml");
    assert!(!file.exists());
    let req = decision(&plan, true);
    let (res1, res2) = tokio::join!(
        handle(&core, "POST", DECIDE, req.clone()),
        handle(&core, "POST", DECIDE, req)
    );
    let (ok, duplicate) = if res1.is_ok() {
        (res1, res2)
    } else {
        (res2, res1)
    };
    assert_eq!(duplicate.unwrap_err().status, 409);
    let result = ok.unwrap();
    assert!(
        list(&result["steps"]).iter().all(|v| v["ok"] == true),
        "{result}"
    );
    assert_eq!(list(&result["steps"]).len(), 3);
    assert_eq!(result["changed"], true);
    assert_eq!(
        result["usage"],
        json!({"inputTokens":670,"outputTokens":95})
    );
    assert!(!result.to_string().contains(FAKE));
    assert!(s(&result, "reply").contains("[已隐藏]"));
    let config = std::fs::read_to_string(file).unwrap();
    assert!(config.contains("model_context_window = 500000"));
    assert!(config.contains("model_auto_compact_token_limit = 450000"));
    assert_eq!(core.db.get("directBypass").unwrap()["mode"], "skip-proxy");
    let hits = mock.hits.lock();
    assert_eq!(hits.len(), 3);
    assert_eq!(
        hits[1].body["messages"][2]["reasoning_content"],
        "模拟推理字段"
    );
    for hit in hits.iter() {
        assert_eq!(hit.url, "/v1/chat/completions");
        assert_eq!(hit.headers["authorization"], format!("Bearer {FAKE}"));
        let declared = list(&hit.body["tools"])
            .iter()
            .map(|v| s(&v["function"], "name"))
            .collect::<Vec<_>>();
        assert_eq!(
            declared,
            catalog::TOOLS.iter().map(|t| t.name).collect::<Vec<_>>()
        );
        for secret in [
            "mock-session-value",
            "mock-refresh-value",
            "opaque-codex-test-value",
            "mock-images-value",
            "sk-not-real.abc-123",
            "private-name",
            "never-send-me",
            FAKE,
        ] {
            assert!(
                !hit.body.to_string().contains(secret),
                "对话消息泄露了模拟凭据"
            );
        }
    }
}

#[tokio::test]
async fn responses_sse_reject_then_approve_and_multi_round_pause() {
    let (_t, core) = isolated();
    install_mock(&core);
    let mock=server(|_,i|{
        if i<=1{
            return stream(vec![json!({"type":"response.output_item.done","item":responses_call("configure_proxy",json!({"autoRetryCount":3}))}),
                json!({"type":"response.completed","response":{"output":[],"usage":{"input_tokens":50,"output_tokens":15}}})]);
        }
        if i==2{return Json(json!({"output":[responses_call("configure_proxy",json!({"failoverEnabled":false}))]})).into_response();}
        Json(json!({"output":[{"type":"message","content":[{"type":"output_text","text":"已处理"}]}],"usage":{"input_tokens":80,"output_tokens":20}})).into_response()
    }).await;
    let p = provider(&core, "codex", &mock.base, FAKE, "gpt-6.3-astra");
    handle(
        &core,
        "PUT",
        CONFIG,
        json!({"source":"provider","providerId":p["id"]}),
    )
    .await
    .unwrap();
    let plan = handle(&core, "POST", CHAT, chat_input()).await.unwrap();
    assert!(plan["approval"].is_object(), "{plan}");
    let mut tamper = decision(&plan, true);
    tamper["args"] = json!({"autoRetryCount":4});
    assert_eq!(
        handle(&core, "POST", DECIDE, tamper)
            .await
            .unwrap_err()
            .status,
        400
    );
    let cancel = handle(&core, "POST", DECIDE, decision(&plan, false))
        .await
        .unwrap();
    assert_eq!(cancel["changed"], false);
    assert_eq!(mock.hits.lock().len(), 1);
    assert_eq!(
        handle(&core, "POST", DECIDE, decision(&plan, true))
            .await
            .unwrap_err()
            .status,
        409
    );
    let first = handle(&core, "POST", CHAT, chat_input()).await.unwrap();
    let second = handle(&core, "POST", DECIDE, decision(&first, true))
        .await
        .unwrap();
    assert_eq!(second["changed"], true);
    assert_ne!(first["approval"]["id"], second["approval"]["id"]);
    assert_eq!(core.db.get("proxySettings").unwrap()["autoRetryCount"], 3);
    assert_eq!(
        core.db.get("proxySettings").unwrap()["failoverEnabled"],
        true
    );
    let final_reply = handle(&core, "POST", DECIDE, decision(&second, true))
        .await
        .unwrap();
    assert_eq!(final_reply["reply"], "已处理");
    assert_eq!(final_reply["usage"]["inputTokens"], 130);
    assert_eq!(
        core.db.get("proxySettings").unwrap()["failoverEnabled"],
        false
    );
    let hits = mock.hits.lock();
    assert!(
        hits.iter().all(|h| h.url == "/v1/responses"
            && h.body["stream"] == true
            && h.body["store"] == false)
    );
    assert_eq!(hits[2].body["input"][2]["type"], "function_call_output");
    assert_eq!(hits[2].body["input"][2]["call_id"], "response-call");
}

#[tokio::test]
async fn anthropic_and_gemini_native_tool_history_and_auth() {
    for (wire, model) in [
        ("anthropic-messages", "claude-5"),
        ("gemini-native", "gemini-4-pro"),
    ] {
        let (_t, core) = isolated();
        install_mock(&core);
        let mock=server(move|_,i|{
            Json(match (wire,i){
                ("anthropic-messages",0)=>json!({"content":[{"type":"tool_use","id":"toolu_1","name":"list_providers","input":{}}],"usage":{"input_tokens":20,"output_tokens":8}}),
                ("anthropic-messages",_)=>json!({"content":[{"type":"text","text":"检查完成"}],"usage":{"input_tokens":30,"output_tokens":12}}),
                (_,0)=>json!({"candidates":[{"content":{"parts":[{"functionCall":{"id":"f_1","name":"list_backups","args":{}},"thoughtSignature":"opaque-signature"}]}}],"usageMetadata":{"promptTokenCount":20,"candidatesTokenCount":8}}),
                _=>json!({"candidates":[{"content":{"parts":[{"text":"不显示","thought":true},{"text":"检查完成"}]}}],"usageMetadata":{"promptTokenCount":30,"candidatesTokenCount":12}})
            }).into_response()
        }).await;
        custom(&core, &mock, wire, model).await;
        let reply = handle(&core, "POST", CHAT, chat_input()).await.unwrap();
        assert_eq!(reply["reply"], "检查完成");
        assert_eq!(reply["changed"], false);
        assert_eq!(reply["usage"], json!({"inputTokens":50,"outputTokens":20}));
        let hits = mock.hits.lock();
        assert_eq!(hits.len(), 2);
        let h = &hits[1];
        assert!(!h.url.contains(FAKE));
        assert_eq!(h.headers["authorization"], format!("Bearer {FAKE}"));
        if wire == "anthropic-messages" {
            assert_eq!(h.url, "/v1/messages");
            assert_eq!(h.headers["x-api-key"], FAKE);
            assert_eq!(h.headers["anthropic-version"], "2023-06-01");
            assert_eq!(
                h.body["messages"][2]["content"][0]["tool_use_id"],
                "toolu_1"
            );
            assert_eq!(h.body["messages"][2]["content"][0]["type"], "tool_result");
        } else {
            assert_eq!(h.url, "/v1beta/models/gemini-4-pro:generateContent");
            assert_eq!(h.headers["x-goog-api-key"], FAKE);
            assert_eq!(
                h.body["contents"][1]["parts"][0]["thoughtSignature"],
                "opaque-signature"
            );
            assert_eq!(
                h.body["contents"][2]["parts"][0]["functionResponse"]["name"],
                "list_backups"
            );
            assert_eq!(
                h.body["contents"][2]["parts"][0]["functionResponse"]["id"],
                "f_1"
            );
            let schema = h.body["tools"].to_string();
            assert!(!schema.contains("additionalProperties"));
            assert!(schema.contains("nullable"));
        }
    }
}

#[tokio::test]
async fn fallback_sse_chunks_and_failure_classification() {
    let (_t, core) = isolated();
    install_mock(&core);
    let mock=server(|_,i|match i{
        0=>StatusCode::NOT_FOUND.into_response(),
        1=>stream(vec![
            json!({"choices":[{"delta":{"reasoning_content":"模拟","tool_calls":[{"index":0,"id":"c1","function":{"name":"list_","arguments":"{"}}]}}]}),
            json!({"choices":[{"delta":{"reasoning_content":"回合","tool_calls":[{"index":0,"function":{"name":"providers","arguments":"}"}}]},"finish_reason":"tool_calls"}],"usage":{"prompt_tokens":11,"completion_tokens":3}})
        ]),
        2=>stream(vec![json!({"choices":[{"delta":{"content":"检查"}}]}),json!({"choices":[{"delta":{"content":"完成"},"finish_reason":"stop"}]})]),
        3=>(StatusCode::FORBIDDEN,Json(json!({"error":{"message":format!("Insufficient balance {FAKE}")}}))).into_response(),
        4=>StatusCode::TOO_MANY_REQUESTS.into_response(),
        5=>StatusCode::UNAUTHORIZED.into_response(),
        6=>StatusCode::SERVICE_UNAVAILABLE.into_response(),
        7=>stream(vec![json!({"type":"response.failed","response":{"error":{"message":format!("拒绝 {FAKE}")}}})]),
        8=>stream(vec![json!({"type":"response.output_item.done","item":responses_call("configure_proxy",json!({"lifecycle":"restart"}))})]),
        _=>StatusCode::NOT_FOUND.into_response()
    }).await;
    custom(&core, &mock, "auto", "gpt-6.3-astra").await;
    let result = handle(&core, "POST", CHAT, chat_input()).await.unwrap();
    assert_eq!(result["reply"], "检查完成");
    assert_eq!(result["usage"]["inputTokens"], 11);
    {
        let hits = mock.hits.lock();
        assert_eq!(hits.len(), 3);
        assert_eq!(hits[0].url, "/v1/responses");
        assert_eq!(hits[1].url, "/v1/chat/completions");
        assert_eq!(hits[2].body["messages"][2]["reasoning_content"], "模拟回合");
    }
    for code in [
        "INSUFFICIENT_BALANCE",
        "RATE_LIMITED",
        "AUTH_ERROR",
        "UPSTREAM_HTTP_503",
        "UPSTREAM_STREAM_ERROR",
        "UPSTREAM_STREAM_ERROR",
    ] {
        let res = handle(&core, "POST", CHAT, chat_input()).await.unwrap();
        assert_eq!(res["errorCode"], code, "{res}");
        assert_eq!(res["rescueSuggested"], true);
        assert!(!res.to_string().contains(FAKE));
        assert!(res["approval"].is_null());
    }
    custom(&core, &mock, "openai-responses", "gpt-6.3-astra").await;
    assert_eq!(
        handle(&core, "POST", CHAT, chat_input()).await.unwrap()["errorCode"],
        "UPSTREAM_HTTP_404"
    );
    assert_eq!(mock.hits.lock().len(), 10);
}

#[tokio::test]
async fn decisions_bound_to_core_timeout_and_config_and_cannot_trigger_unapproved_changes() {
    let (_tmp, core) = isolated();
    install_mock(&core);
    let mock=server(|_,_|Json(json!({"output":[responses_call("configure_client_provider",
        json!({"appType":"codex","baseUrl":"http://127.0.0.1:9/private-path","name":"本地模拟","apiKey":"opaque-private-test","activate":false}))]})).into_response()).await;
    custom(&core, &mock, "openai-responses", "test").await;
    let req = || handle(&core, "POST", CHAT, chat_input());
    let plan = req().await.unwrap();
    let preview = s(&plan["approval"], "preview");
    assert!(!preview.contains("private-path"));
    assert!(!preview.contains("opaque-private-test"));
    assert!(preview.contains("[已隐藏]") && preview.contains("http://127.0.0.1:9"));
    let (_other_tmp, other) = isolated();
    assert_eq!(
        handle(&other, "POST", DECIDE, decision(&plan, true))
            .await
            .unwrap_err()
            .status,
        409
    );
    core.assistant
        .0
        .pending
        .lock()
        .get_mut(s(&plan["approval"], "id"))
        .unwrap()
        .expires = Instant::now();
    assert_eq!(
        handle(&core, "POST", DECIDE, decision(&plan, true))
            .await
            .unwrap_err()
            .status,
        409
    );
    let plan = req().await.unwrap();
    custom(&core, &mock, "openai-responses", "new-model").await;
    assert_eq!(
        handle(&core, "POST", DECIDE, decision(&plan, true))
            .await
            .unwrap_err()
            .status,
        409
    );
    assert!(core.db.snapshot().unwrap().is_empty());
    let mut previews = vec![];
    for _ in 0..8 {
        previews.push(req().await.unwrap());
    }
    assert_eq!(req().await.unwrap_err().status, 409);
    for plan in previews {
        let rejected = handle(&core, "POST", DECIDE, decision(&plan, false))
            .await
            .unwrap();
        assert_eq!(rejected["changed"], false);
    }
    assert!(core.assistant.0.pending.lock().is_empty());
    assert!(core.db.snapshot().unwrap().is_empty());
}

#[tokio::test]
async fn key_binding_requires_a_decision_and_custom_credentials_are_origin_scoped() {
    let (_tmp, mut core) = isolated();
    install_mock(&core);
    let mock = server(|_, _| Json(json!({"output_text":"不应调用"})).into_response()).await;
    core.base_url = mock.base.clone();
    core.db
        .set(
            "phuketSession",
            &json!({"token":"test-login-token","account":{"id":15}}),
        )
        .unwrap();
    let plan = handle(&core, "POST", CHAT, chat_input()).await.unwrap();
    assert!(s(&plan["approval"], "preview").contains("新建"));
    assert!(mock.hits.lock().is_empty());
    let cancelled = handle(&core, "POST", DECIDE, decision(&plan, false))
        .await
        .unwrap();
    assert_eq!(cancelled["changed"], false);
    assert!(s(&core.db.get("aiAssistant").unwrap(), "apiKey").is_empty());
    let res = handle(
        &core,
        "POST",
        CHAT,
        json!({"autoBindKey":false,"messages":[{"role":"user","content":"检查"}]}),
    )
    .await
    .unwrap();
    assert_eq!(res["errorCode"], "NO_KEY_CONFIGURED");
    assert!(res.get("approval").is_none());
    let bound=handle(&core,"PUT",CONFIG,json!({"source":"phuket-group","groupId":155,"apiKey":"mock-group-key-only","model":"gpt-6.3-astra"})).await.unwrap();
    assert_eq!(bound["resolved"]["groupId"], 155);
    assert_eq!(bound["resolved"]["ready"], true);
    assert!(!bound.to_string().contains("mock-group-key-only"));
    assert_eq!(
        handle(
            &core,
            "PUT",
            CONFIG,
            json!({"source":"phuket-group","groupId":32,"apiKey":"secret-placeholder"})
        )
        .await
        .unwrap_err()
        .status,
        400
    );
    custom(&core, &mock, "auto", "new-model").await;
    let cfg = handle(
        &core,
        "PUT",
        CONFIG,
        json!({"source":"custom","model":"other-model","baseUrl":format!("{}/other",mock.base)}),
    )
    .await
    .unwrap();
    assert_eq!(cfg["resolved"]["ready"], true);
    let prev = core.db.get("aiAssistant").unwrap();
    for req in [
        json!({"source":"custom","baseUrl":"http://127.0.0.1:8"}),
        json!({"source":"custom","baseUrl":"file:///tmp/x","apiKey":"test-value"}),
        json!({"source":"custom","baseUrl":"http://a:password@127.0.0.1:9","apiKey":"test-value"}),
        json!({"source":"custom","baseUrl":"http://127.0.0.1:9?token=foo","apiKey":"test-value"}),
        json!({"source":"custom","baseUrl":mock.base,"apiKey":"bad\nvalue"}),
        json!({"source":"provider","providerId":null}),
        json!({"source":"auto-deepseek","apiKey":"not-kept","autoCreatePhuketKey":true}),
        json!({"source":"auto-deepseek","apiKey":"not-kept","phuketKeyId":42}),
        json!({"source":"auto-deepseek","foo":false}),
        json!({"source":"phuket-group","groupId":-1}),
    ] {
        assert_eq!(
            handle(&core, "PUT", CONFIG, req).await.unwrap_err().status,
            400
        );
        assert_eq!(core.db.get("aiAssistant").unwrap(), prev);
    }
    assert!(mock.hits.lock().is_empty());
}

#[tokio::test]
async fn schema_rejection_and_full_round_limit_never_accept_malformed_changing_calls() {
    let (_tmp, core) = isolated();
    install_mock(&core);
    for value in [
        json!({"messages":[]}),
        json!({"messages":[{"role":"system","content":"test"}]}),
        json!({"messages":[{"role":"user","content":" "}]}),
        json!({"messages":[{"role":"user","content":"超".repeat(32001)}]}),
        json!({"mode":"unknown","messages":[{"role":"user","content":"test"}]}),
        json!({"messages":[{"role":"user","content":"test","tool_calls":[]}]}),
    ] {
        assert_eq!(
            handle(&core, "POST", CHAT, value).await.unwrap_err().status,
            400
        );
    }
    assert_eq!(
        handle(&core, "POST", "/api/assistant/status", json!({}))
            .await
            .unwrap_err()
            .status,
        404
    );
    assert_eq!(
        handle(
            &core,
            "POST",
            DECIDE,
            json!({"id":"not-an-id","approved":true})
        )
        .await
        .unwrap_err()
        .status,
        400
    );
    let mock = server(|_, i| {
        let call = match i {
            0 => responses_call("configure_proxy", json!({"autoRetryCount":200})),
            1 => responses_call("configure_proxy", json!({"port":5})),
            2 => responses_call("restore_config_backup", json!({"backupId":"../../other"})),
            3 => responses_call("not_an_allowed_tool", json!({})),
            _ => responses_call("list_providers", json!({})),
        };
        Json(json!({"output":[call]})).into_response()
    })
    .await;
    custom(&core, &mock, "openai-responses", "demo").await;
    let before = core.db.get("proxySettings").unwrap();
    let result = handle(&core, "POST", CHAT, chat_input()).await.unwrap();
    assert!(result.get("approval").is_none());
    assert_eq!(result["changed"], false);
    assert_eq!(list(&result["steps"]).len(), 8);
    assert!(list(&result["steps"])[..4].iter().all(|v| v["ok"] == false));
    assert_eq!(mock.hits.lock().len(), 8);
    assert_eq!(core.db.get("proxySettings").unwrap(), before);
}

fn log_row(index: i64, code: i64, ws: bool) -> Value {
    let time = chrono::Utc::now() - chrono::Duration::seconds(100 - index);
    let lane = if ws { "websocket" } else { "http" };
    let mut v = json!({"id":format!("row-{index}"),"createdAt":time.to_rfc3339(),"providerId":"main","appType":"codex","protocol":"openai-responses",
        "model":"gpt-6.2-sol","effectiveModel":"gpt-6.2-sol","transport":lane,"upstreamTransport":lane,"latencyMs":3100,"statusCode":code,
        "outcome":if code==200{"completed"}else if code==499{"cancelled"}else{"failed"}});
    if code != 200 {
        v["error"] = json!("局部模拟原始故障明细");
    }
    v
}

#[test]
fn recent_failures_use_route_and_start_time_not_completion_order() {
    let status =
        json!({"settings":{"openaiWebSocket":true},"running":true,"takeover":{"codex":true}});
    let err = log_row(8, 502, true);
    let success = log_row(9, 200, false);
    let health = |rows: Vec<Value>| health::finding(&rows, &status).unwrap();
    for (k, v) in [
        ("providerId", json!("other")),
        ("effectiveModel", json!("another")),
        ("outcome", json!("incomplete")),
        ("inference", json!(false)),
    ] {
        let mut other = success.clone();
        other[k] = v;
        assert_eq!(
            health(vec![other, err.clone()])["id"],
            "recent-proxy-errors"
        );
    }
    for other in [log_row(5, 200, false), log_row(10, 499, true)] {
        assert_eq!(
            health(vec![other, err.clone()])["id"],
            "recent-proxy-errors"
        );
    }
    let issue = health(vec![err.clone(), log_row(1, 200, false)]);
    assert_eq!(issue["recommendedAction"], "switch_to_http");
    assert!(s(&issue, "detail").contains("HTTP 成功"));
    assert_eq!(
        health(vec![success.clone(), err.clone()])["id"],
        "recent-proxy-fallback"
    );
    let mut fallback = success;
    fallback["transport"] = json!("websocket");
    fallback["fallbackReason"] = json!("ws_interrupted");
    assert_eq!(
        health(vec![fallback.clone()])["id"],
        "recent-proxy-fallback"
    );
    assert_eq!(
        health(vec![log_row(12, 200, true), fallback, err.clone()])["severity"],
        "ok"
    );
    assert!(
        health(vec![log_row(11, 502, false), err.clone()])
            .get("recommendedAction")
            .is_none()
    );
    let mut old = err.clone();
    old["createdAt"] = json!((chrono::Utc::now() - chrono::Duration::minutes(35)).to_rfc3339());
    assert_eq!(health(vec![old])["id"], "recent-proxy-history");
    let mut ignored = err;
    ignored["outcome"] = json!("not_sent");
    assert!(health::finding(&[ignored], &status).is_none());
    let mut limited = log_row(99, 429, false);
    limited["retryAfterMs"] = json!(22000);
    limited["retryBlocked"] = json!(true);
    let view = health(vec![limited]);
    assert!(s(&view, "detail").contains("核对用量"));
}

#[tokio::test]
async fn offline_rescue_all_actions_do_not_send_inference_or_change_other_settings() {
    let (_tmp, core) = isolated();
    install_mock(&core);
    let mock = server(|_, _| StatusCode::INTERNAL_SERVER_ERROR.into_response()).await;
    let provider = provider(&core, "codex", &mock.base, FAKE, "gpt-6.2-sol");
    custom(&core, &mock, "openai-responses", "demo").await;
    let mut settings = core.db.get("proxySettings").unwrap();
    settings["openaiWebSocket"] = json!(true);
    core.db.set("proxySettings", &settings).unwrap();
    let run = |action: &str| handle(&core, "POST", RESCUE, json!({"action":action}));
    assert_eq!(run("switch_to_http").await.unwrap_err().status, 409);
    core.db
        .set("proxyTakeover", &json!({"codex":true}))
        .unwrap();
    core.db
        .set("phuketSession", &json!({"account":{"balance":0.0}}))
        .unwrap();
    let fast = core.db.get("fastMode").unwrap();
    core.db.add_log(&log_row(1, 200, false), None).unwrap();
    core.db.add_log(&log_row(2, 499, false), None).unwrap();
    for n in 3..=8 {
        core.db.add_log(&log_row(n, 502, true), None).unwrap();
    }
    let before = run("diagnose_all").await.unwrap();
    assert_eq!(before["changed"], false);
    let findings = list(&before["findings"]);
    for name in [
        "low-balance",
        "proxy-stopped-with-takeover",
        "network-check",
        "recent-proxy-errors",
    ] {
        assert!(findings.iter().any(|r| r["id"] == name), "{before}");
    }
    let issue = findings
        .iter()
        .find(|v| v["id"] == "recent-proxy-errors")
        .unwrap();
    assert!(s(issue, "title").contains("502 × 6"));
    assert!(!s(issue, "title").contains("499"));
    assert!(!before.to_string().contains("局部模拟原始故障明细"));
    assert!(!before.to_string().contains(FAKE));
    assert_eq!(run("run_network_check").await.unwrap()["changed"], false);
    assert_eq!(run("switch_to_http").await.unwrap()["changed"], true);
    settings["openaiWebSocket"] = json!(false);
    assert_eq!(core.db.get("proxySettings").unwrap(), settings);
    assert_eq!(run("switch_to_http").await.unwrap()["changed"], false);
    assert_eq!(core.db.current("codex").unwrap().unwrap(), provider);
    assert_eq!(core.db.get("fastMode").unwrap(), fast);
    core.db.add_log(&log_row(9, 200, false), None).unwrap();
    assert!(
        list(&run("diagnose_all").await.unwrap()["findings"])
            .iter()
            .any(|v| v["id"] == "recent-proxy-history")
    );
    assert_eq!(run("restart_proxy").await.unwrap()["ok"], true);
    for action in ["enable_direct_bypass", "disable_direct_bypass"] {
        let result = run(action).await.unwrap();
        assert_eq!(result["changed"], true);
        assert_eq!(result["steps"][1]["tool"], "recheck_network");
        assert_eq!(
            core.db.get("directBypass").unwrap()["enabled"],
            action == "enable_direct_bypass"
        );
    }
    assert_eq!(
        run("disable_broken_takeover").await.unwrap()["changed"],
        true
    );
    assert_eq!(core.db.get("proxyTakeover").unwrap()["codex"], false);
    assert_eq!(run("restore_latest_backup").await.unwrap()["ok"], false);
    core.db.add_backup(&json!({"id":"test-backup","createdAt":now(),"appType":"codex","reason":"模拟备份","files":["模拟敏感路径"]})).unwrap();
    let restored = run("restore_latest_backup").await.unwrap();
    assert_eq!(restored["changed"], true);
    assert!(
        restored["findings"][0]["detail"]
            .as_str()
            .unwrap()
            .contains("test-backup")
    );
    assert_ne!(restored["summary"], restored["findings"][0]["detail"]);
    assert!(!restored.to_string().contains("模拟敏感路径"));
    assert!(mock.hits.lock().is_empty());
}

#[test]
fn exact_tool_permissions_and_schema_are_locked() {
    let read = [
        "inspect_workspace_state",
        "list_providers",
        "list_phuket_groups",
        "inspect_recent_errors",
        "list_backups",
        "test_provider_connection",
        "run_network_diagnosis",
    ];
    let changes = [
        "configure_client_provider",
        "configure_codex_options",
        "configure_proxy",
        "configure_direct_bypass",
        "configure_cross_protocol_routes",
        "configure_codex_image_gen",
        "refresh_provider_models",
        "repair_proxy_or_takeover",
        "failover_to_healthy_provider",
        "restore_config_backup",
    ];
    assert_eq!(catalog::TOOLS.len(), read.len() + changes.len());
    for name in read.into_iter().chain(changes) {
        let spec = catalog::tool(name).unwrap();
        assert_eq!(spec.read_only, read.contains(&name));
        assert!(spec.validate(&json!({"notInSchema":1})).is_err());
        assert_eq!(spec.schema["additionalProperties"], false);
    }
}

#[tokio::test]
async fn all_tool_paths_use_redacted_results_and_readonly_probes_do_not_write() {
    let (_tmp, core) = isolated();
    install_mock(&core);
    let mock =
        server(|_, _| Json(json!({"object":"list","data":[{"id":"mock-only"}]})).into_response())
            .await;
    let cur = provider(&core, "codex", &mock.base, FAKE, "gpt-6.2-sol");
    core.db.add_backup(&json!({"id":"testbk","appType":"codex","createdAt":now(),"reason":"测试备份","files":["隐私路径"]})).unwrap();
    core.db.add_log(&log_row(8, 502, true), None).unwrap();
    let mut progress = Progress::default();
    for (tool, args) in [
        ("inspect_workspace_state", json!({})),
        ("list_providers", json!({"appType":"codex"})),
        ("list_phuket_groups", json!({"client":"codex"})),
        ("list_backups", json!({"appType":"codex"})),
        ("inspect_recent_errors", json!({"limit":8})),
        ("test_provider_connection", json!({"providerId":cur["id"]})),
        ("run_network_diagnosis", json!({})),
    ] {
        let (result, note) = tools::execute(&core, tool, &args, None, &mut progress)
            .await
            .unwrap();
        assert!(!note.is_empty());
        assert!(!progress.changed);
        for marker in ["隐私路径", "局部模拟原始故障明细", FAKE, "never-send-me"] {
            assert!(!result.to_string().contains(marker));
        }
        if tool == "test_provider_connection" {
            assert_eq!(result["modelsCount"], 1);
        }
        if tool == "list_backups" {
            assert_eq!(result["count"], 1);
        }
        if tool == "list_phuket_groups" {
            assert_eq!(result["count"], 2);
        }
    }
    assert_eq!(core.db.provider(s(&cur, "id")).unwrap(), cur);
    assert_eq!(mock.hits.lock().len(), 1);
    let changed = vec![
        (
            "configure_client_provider",
            json!({"appType":"codex","name":"新名字","providerId":cur["id"],"activate":false}),
        ),
        (
            "configure_codex_options",
            json!({"setupOnlyAstra":true,"setupUltraFast":true,"applyToCodex":false,"speedMode":"fast","codexContextWindow":null}),
        ),
        (
            "configure_proxy",
            json!({"autoRetryCount":4,"takeover":{"codex":true}}),
        ),
        (
            "configure_direct_bypass",
            json!({"enabled":true,"mode":"skip-proxy"}),
        ),
        (
            "configure_cross_protocol_routes",
            json!({"autoPopulate":"all","syncCodexCatalog":true,
            "upsertRule":{"sourceClient":"claude","sourceModel":"source-test","targetProviderId":cur["id"],"targetModel":"gpt-test"}}),
        ),
        (
            "configure_codex_image_gen",
            json!({"codexNative":true,"defaultModel":"gpt-image-2"}),
        ),
        ("refresh_provider_models", json!({"providerId":cur["id"]})),
        (
            "repair_proxy_or_takeover",
            json!({"strategy":"disable_takeover","appType":"codex"}),
        ),
        ("failover_to_healthy_provider", json!({"appType":"codex"})),
        ("restore_config_backup", json!({"latestForApp":"codex"})),
    ];
    for (tool, args) in changed {
        let before = progress.mutations;
        let (result, note) = tools::execute(&core, tool, &args, None, &mut progress)
            .await
            .unwrap();
        assert!(progress.mutations > before, "{tool}: {note}");
        assert!(!result.to_string().contains(FAKE));
        assert!(!result.to_string().contains("不可暴露的配置路径"));
    }
    assert_eq!(
        core.db.get("modelRoutes").unwrap()[0]["sourceClient"],
        "claude"
    );
    assert_eq!(core.db.get("proxySettings").unwrap()["autoRetryCount"], 4);
    assert_eq!(mock.hits.lock().len(), 2);
    assert!(
        mock.hits
            .lock()
            .iter()
            .all(|h| h.url == "/v1/models" && h.body.is_null())
    );
}

// 这两项从真实管理路由进入，只隔离上游服务和文件目录。
#[tokio::test]
async fn full_management_routes_and_real_files() {
    let (_tmp, core) = isolated();
    let mock=server(|_,i|{
        match i {
            0=>Json(json!({"choices":[{"message":{"role":"assistant","tool_calls":[completion_call("list_providers",json!({"appType":"codex"}))]}}]})).into_response(),
            1=>Json(json!({"choices":[{"message":{"role":"assistant","tool_calls":[
                completion_call("configure_codex_options",json!({"codexContextWindow":500000,"codexAutoCompactTokenLimit":450000,"applyToCodex":true})),
                completion_call("configure_proxy",json!({"autoRetryCount":4,"failoverEnabled":false})),
                completion_call("configure_cross_protocol_routes",json!({"autoPopulate":"claude"}))
            ]}}]})).into_response(),
            _=>Json(json!({"choices":[{"message":{"content":"联调完成。"}}]})).into_response()
        }
    }).await;
    assert!(core.assistant.0.mock.read().is_none());
    let status = core
        .call("GET", "/api/assistant/status", json!({}))
        .await
        .unwrap();
    assert_eq!(status["resolved"]["ready"], false);
    let p=core.call("POST","/api/providers",json!({
        "appType":"codex","protocol":"openai-responses","name":"联调供应商","apiKey":"integration-test-codex",
        "baseUrl":format!("{}/v1",mock.base),"model":"gpt-6.2-sol","availableModels":["gpt-6.2-sol","gpt-6.3-astra"]
    })).await.unwrap();
    let activated = core
        .call(
            "POST",
            &format!("/api/providers/{}/activate", s(&p, "id")),
            json!({"applyToSystem":false}),
        )
        .await
        .unwrap();
    assert_eq!(activated["provider"]["isCurrent"], true);
    let saved=core.call("PUT",CONFIG,json!({"source":"custom","baseUrl":mock.base,"wireApi":"openai-completions","model":"mock-local","apiKey":FAKE})).await.unwrap();
    assert_eq!(saved["resolved"]["ready"], true);
    assert!(!saved.to_string().contains(FAKE));
    let before = core.db.get("proxySettings").unwrap();
    let file = core.home.join(".codex/config.toml");
    let plan = core.call("POST", CHAT, chat_input()).await.unwrap();
    assert_eq!(plan["steps"][0]["tool"], "list_providers", "{plan}");
    assert_eq!(plan["changed"], false);
    assert!(plan["approval"]["id"].is_string());
    assert!(!file.exists());
    assert_eq!(before, core.db.get("proxySettings").unwrap());
    assert_eq!(mock.hits.lock().len(), 2);
    let outcome = core
        .call("POST", DECIDE, decision(&plan, true))
        .await
        .unwrap();
    assert_eq!(outcome["reply"], "联调完成。");
    assert_eq!(outcome["changed"], true);
    assert!(
        list(&outcome["steps"])
            .iter()
            .all(|step| step["ok"] == true),
        "{outcome}"
    );
    assert_eq!(
        core.call("POST", DECIDE, decision(&plan, true))
            .await
            .unwrap_err()
            .status,
        409
    );
    let config = std::fs::read_to_string(file).unwrap();
    assert!(config.contains("model_context_window = 500000"));
    assert!(config.contains("model_auto_compact_token_limit = 450000"));
    let mut settings = core.db.get("proxySettings").unwrap();
    assert_eq!(settings["autoRetryCount"], 4);
    assert_eq!(settings["failoverEnabled"], false);
    assert_eq!(
        list(&core.call("GET", "/api/routes", json!({})).await.unwrap()).len(),
        2
    );
    settings["openaiWebSocket"] = json!(true);
    core.db
        .set("proxyTakeover", &json!({"codex":true}))
        .unwrap();
    core.call("PUT", "/api/proxy/settings", settings.clone())
        .await
        .unwrap();
    let switched = core
        .call("POST", RESCUE, json!({"action":"switch_to_http"}))
        .await
        .unwrap();
    assert_eq!(switched["changed"], true);
    settings["openaiWebSocket"] = json!(false);
    assert_eq!(core.db.get("proxySettings").unwrap(), settings);
    assert_eq!(
        core.call("POST", RESCUE, json!({"action":"switch_to_http"}))
            .await
            .unwrap()["changed"],
        false
    );
    assert_eq!(core.proxy_status().unwrap()["running"], false);
    let hits = mock.hits.lock();
    assert_eq!(hits.len(), 3);
    for hit in hits.iter() {
        assert_eq!(hit.url, "/v1/chat/completions");
        assert!(!hit.body.to_string().contains("integration-test-codex"));
        assert!(!hit.body.to_string().contains(FAKE));
    }
}

#[tokio::test]
async fn real_group_binding_reuses_or_creates_only_after_approval() {
    for reuse in [true, false] {
        let (_tmp, mut core) = isolated();
        let mock=server(move|hit,_|{
            let data=match hit.path.as_str(){
                "/api/v1/model-plaza"=>json!({"groups":[{"id":127,"name":"Deepseek-1017","platform":"deepseek","status":"active","models":[{"name":"deepseek-v4.1-flash"}]}]}),
                "/api/v1/groups/available"=>json!([{"id":127,"name":"Deepseek-1017","platform":"deepseek","status":"active"}]),
                "/api/v1/groups/rates"=>json!({"rates":[]}),
                "/api/v1/keys" if hit.method=="POST"=>json!({"item":{"id":77,"group_id":hit.body["group_id"],"user_id":8,"name":"本地新建模拟","status":"active"},"key":FAKE}),
                "/api/v1/keys" if reuse=>json!({"items":[{"id":16,"status":"active","group_id":127,"user_id":8,"name":"复用模拟","key":FAKE}],"total":1}),
                "/api/v1/keys"=>json!({"items":[],"total":0}),
                "/v1/chat/completions"=>return Json(json!({"choices":[{"message":{"content":"完成本地联调"}}]})).into_response(),
                _=>return StatusCode::NOT_FOUND.into_response()
            };
            Json(json!({"code":0,"data":data})).into_response()
        }).await;
        core.base_url = mock.base.clone();
        core.db
            .set(
                "phuketSession",
                &json!({"token":"simulated-user-login","account":{"id":8,"allowed_groups":null}}),
            )
            .unwrap();
        let first = core.call("POST", CHAT, chat_input()).await.unwrap();
        assert!(first["approval"]["id"].is_string());
        assert!(mock.hits.lock().is_empty());
        let cancel = core
            .call("POST", DECIDE, decision(&first, false))
            .await
            .unwrap();
        assert_eq!(cancel["changed"], false);
        assert!(mock.hits.lock().is_empty());
        let plan = core.call("POST", CHAT, chat_input()).await.unwrap();
        let result = core
            .call("POST", DECIDE, decision(&plan, true))
            .await
            .unwrap();
        assert_eq!(result["steps"][0]["tool"], "auto_bind_key");
        assert_eq!(result["changed"], true, "{result}");
        assert_eq!(result["reply"], "完成本地联调");
        let cfg = core
            .call("GET", "/api/assistant/status", json!({}))
            .await
            .unwrap();
        assert_eq!(cfg["config"]["keyId"], if reuse { 16 } else { 77 });
        assert_eq!(cfg["resolved"]["ready"], true);
        assert!(!cfg.to_string().contains(FAKE));
        assert!(!result.to_string().contains(FAKE));
        let hits = mock.hits.lock();
        // 云端路由会追加时区参数。按方法和路径计数，不能将查询串错误地算作路径。
        let created: Vec<_> = hits
            .iter()
            .filter(|h| h.method == "POST" && h.path == "/api/v1/keys")
            .collect();
        assert_eq!(created.len(), usize::from(!reuse));
        if let Some(request) = created.first() {
            assert_eq!(request.body["group_id"], 127);
            assert_eq!(request.body["name"], "phuket-switch-assistant-127");
        }
        assert_eq!(
            hits.iter()
                .filter(|h| h.method == "GET" && h.path == "/api/v1/keys")
                .count(),
            1
        );
        assert_eq!(
            hits.iter()
                .filter(|h| h.method == "POST" && h.path == "/v1/chat/completions")
                .count(),
            1
        );
        assert_eq!(
            hits.last().unwrap().headers["authorization"],
            format!("Bearer {FAKE}")
        );
        assert!(
            hits.iter()
                .all(|h| !h.url.contains(FAKE)
                    && !h.body.to_string().contains("simulated-user-login"))
        );
    }
}

#[tokio::test]
async fn http_management_router_checks_origin_and_one_shot_decision_body() {
    use axum::body::Body;
    use tower::ServiceExt;
    async fn http(core: &Core, method: &str, path: &str, body: Value, expect: u16) -> Value {
        let req = Request::builder()
            .method(method)
            .uri(path)
            .header(header::HOST, "127.0.0.1:15720")
            .header(header::CONTENT_TYPE, "application/json")
            .body(if method == "GET" {
                Body::empty()
            } else {
                Body::from(body.to_string())
            })
            .unwrap();
        let res = crate::api::router(core.clone()).oneshot(req).await.unwrap();
        assert_eq!(res.status(), expect);
        assert_eq!(res.headers()[header::CACHE_CONTROL], "no-store");
        let bytes = to_bytes(res.into_body(), 2 * 1024 * 1024).await.unwrap();
        let data: Value = serde_json::from_slice(&bytes).unwrap();
        assert!(!data.to_string().contains(FAKE));
        data
    }
    let (_temp, core) = isolated();
    let mock = server(|_, index| {
        if index == 0 {
            Json(json!({"output":[responses_call("configure_proxy",json!({"autoRetryCount":5}))]}))
                .into_response()
        } else {
            Json(json!({"output_text":"已调整"})).into_response()
        }
    })
    .await;
    let status = http(&core, "GET", "/api/assistant/status", Value::Null, 200).await;
    assert_eq!(status["resolved"]["ready"], false);
    http(
        &core,
        "PUT",
        CONFIG,
        json!({"source":"custom","baseUrl":mock.base,"model":"gpt-6.3-astra","apiKey":FAKE}),
        200,
    )
    .await;
    let plan = http(&core, "POST", CHAT, chat_input(), 200).await;
    assert!(plan["approval"]["id"].is_string());
    let data = decision(&plan, true);
    let attack = Request::builder()
        .method("POST")
        .uri(DECIDE)
        .header(header::HOST, "127.0.0.1:15720")
        .header(header::ORIGIN, "https://example.invalid")
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(data.to_string()))
        .unwrap();
    let denied = crate::api::router(core.clone())
        .oneshot(attack)
        .await
        .unwrap();
    assert_eq!(denied.status(), 403);
    assert_eq!(core.db.get("proxySettings").unwrap()["autoRetryCount"], 2);
    let approved = http(&core, "POST", DECIDE, data.clone(), 200).await;
    assert_eq!(approved["changed"], true);
    assert_eq!(core.db.get("proxySettings").unwrap()["autoRetryCount"], 5);
    http(&core, "POST", DECIDE, data, 409).await;
    let rescue = http(
        &core,
        "POST",
        RESCUE,
        json!({"action":"switch_to_http"}),
        200,
    )
    .await;
    assert_eq!(rescue["changed"], false);
    assert_eq!(mock.hits.lock().len(), 2);
}

#[tokio::test]
async fn restore_approval_is_bound_to_the_reviewed_backup_even_if_a_newer_one_arrives() {
    let (_dir, core) = isolated();
    let mock=server(|_,i|{
        if i==0 {
            Json(json!({"output":[responses_call("restore_config_backup",json!({"latestForApp":"codex"}))]})).into_response()
        }else{
            Json(json!({"output_text":"恢复完成"})).into_response()
        }
    }).await;
    custom(&core, &mock, "openai-responses", "demo").await;
    let f = core.home.join(".codex/AGENTS.md");
    let write = |t: &str| {
        crate::configs::commit_files(
            &core,
            "codex",
            "测试快照",
            vec![(f.clone(), Some(t.as_bytes().to_vec()))],
        )
        .unwrap()
    };
    write("保留版本");
    let revision = write("原版");
    let proposed = handle(&core, "POST", CHAT, chat_input()).await.unwrap();
    assert!(
        s(&proposed["approval"], "preview").contains("不切换工作台线路"),
        "{proposed}"
    );
    assert!(s(&proposed["approval"], "preview").contains(s(&revision, "backupId")));
    write("确认之前的另一份修改");
    let response = handle(&core, "POST", DECIDE, decision(&proposed, true))
        .await
        .unwrap();
    assert_eq!(response["changed"], true, "{response}");
    assert_eq!(std::fs::read_to_string(f).unwrap(), "保留版本");
    assert!(!response.to_string().contains("保留版本"));
}

#[tokio::test]
async fn route_review_shows_selected_group_and_blocks_switch_before_approval() {
    let (_dir, core) = isolated();
    let mock=server(|_,i|{
        if i==0 {
            Json(json!({"output":[responses_call("configure_cross_protocol_routes",json!({"autoPopulate":"claude"}))]})).into_response()
        }else{
            Json(json!({"output_text":"检查回执。"})).into_response()
        }
    }).await;
    custom(&core, &mock, "openai-responses", "demo").await;
    let old = provider(
        &core,
        "codex",
        "http://127.0.0.1:1/v1",
        "fixture-secret-1",
        "lab-alpha",
    );
    let selected = provider(
        &core,
        "codex",
        "http://127.0.0.1:2/v1",
        "fixture-secret-2",
        "lab-alpha",
    );
    core.db
        .update_provider(s(&selected, "id"), &json!({"name":"当前分组"}))
        .unwrap();
    let plan = handle(&core, "POST", CHAT, chat_input()).await.unwrap();
    let text = s(&plan["approval"], "preview");
    assert!(text.contains("lab-alpha → 当前分组") && text.contains("同名模型"));
    assert!(!text.contains("fixture-secret"));
    core.db.set_current("codex", s(&old, "id")).unwrap();
    let result = handle(&core, "POST", DECIDE, decision(&plan, true))
        .await
        .unwrap();
    assert_eq!(result["changed"], false);
    assert_eq!(result["steps"][0]["ok"], false);
    assert_eq!(core.db.get("modelRoutes").unwrap(), json!([]));
    assert!(
        !mock
            .hits
            .lock()
            .last()
            .unwrap()
            .body
            .to_string()
            .contains("当前分组")
    );
}

#[test]
fn b4a_local_configuration_is_not_assistant_output() {
    let marker = crate::id().replace('-', "");
    let secrets = privacy::Secrets::default();
    let inputs = json!({
        "command":format!(r"C:\Users\中文 用户 {marker}\工具.exe"),
        "args":[format!("/Users/中文 用户 {marker}/配置.json")],
        "url":format!("https://example.invalid/mcp?download={marker}"),
        "note":format!("Authorization: Bearer {marker}")
    });
    assert!(!secrets.clean(inputs.clone()).to_string().contains(&marker));
    assert!(!secrets.preview(&inputs).contains(&marker));
}
