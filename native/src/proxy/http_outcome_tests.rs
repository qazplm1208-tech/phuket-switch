//! 默认 HTTP 经真实本机上游验证，断言日志不影响交付、请求次数、计量及下一轮比较。
use super::*;
use std::net::Ipv4Addr;

const MODEL: &str = "gpt-6.3-astra";
const ROUTE: &str = "/v1/responses";
const DONE: &str = "data: [DONE]\n\n";

struct Local {
    service: Service,
    next: Arc<Mutex<Option<(bool, String)>>>,
    seen: Arc<Mutex<Vec<String>>>,
    server: tokio::task::JoinHandle<()>,
    _dir: tempfile::TempDir,
}
impl Local {
    async fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let mut core = Core::isolated(dir.path()).unwrap();
        core.client = reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .unwrap();
        let tcp = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
        let root = format!("http://{}", tcp.local_addr().unwrap());
        let next = Arc::new(Mutex::new(None::<(bool, String)>));
        let seen = Arc::new(Mutex::new(Vec::new()));
        let replies = next.clone();
        let received = seen.clone();
        let app = Router::new().fallback(move |req: Request| {
            let replies = replies.clone();
            let received = received.clone();
            async move {
                let bytes = axum::body::to_bytes(req.into_body(), MAX_BODY)
                    .await
                    .unwrap();
                let doc: Value = serde_json::from_slice(&bytes).unwrap();
                received
                    .lock()
                    .push(s(&doc["prompt_cache_options"], "comparison_response_id").to_owned());
                let Some((stream, body)) = replies.lock().take() else {
                    return StatusCode::IM_A_TEAPOT.into_response();
                };
                let mime = if stream {
                    "text/event-stream"
                } else {
                    "application/json"
                };
                ([(header::CONTENT_TYPE, mime)], body).into_response()
            }
        });
        let server = tokio::spawn(async move { axum::serve(tcp, app).await.unwrap() });
        for (client, protocol, model) in [
            ("codex", OPENAI, MODEL),
            ("claude", CLAUDE, "claude-test"),
            ("gemini", GOOGLE, "gemini-test"),
        ] {
            let p = core
                .db
                .create_provider(&json!({"appType":client,"protocol":protocol,"model":model,
                "baseUrl":root,"apiKey":"mock-local","name":client}))
                .unwrap();
            core.db.set_current(client, s(&p, "id")).unwrap();
        }
        let service = Service {
            stop: core.shutdown.child_token(),
            core,
        };
        Self {
            service,
            next,
            seen,
            server,
            _dir: dir,
        }
    }
    async fn send(&self, path: &str, body: Value, stream: bool, reply: &str) -> Value {
        let count = self.seen.lock().len();
        *self.next.lock() = Some((stream, reply.into()));
        let request = Request::post(path)
            .header(header::CONTENT_TYPE, "application/json")
            .header("session_id", "b29-synthetic")
            .body(Body::from(body.to_string()))
            .unwrap();
        let res = http(&self.service, request).await.unwrap();
        assert_eq!(res.status(), 200);
        let bytes = axum::body::to_bytes(res.into_body(), MAX_BODY)
            .await
            .unwrap();
        assert!(
            bytes.as_ref() == reply.as_bytes(),
            "旁路统计不得增补或改写响应"
        );
        assert_eq!(self.seen.lock().len(), count + 1);
        let db = &self.service.core.db;
        db.flush_logs().await;
        let view = db.logs(None, 1).unwrap();
        assert_eq!(view["total"], count + 1);
        let row = &view["items"][0];
        assert_eq!(row["attempts"], 1);
        assert_eq!(row["upstreamStatus"], 200);
        row.clone()
    }
    async fn responses(&self, stream: bool, reply: &str) -> Value {
        self.send(ROUTE,json!({"model":MODEL,"stream":stream,
            "input":[{"role":"developer","content":[{"type":"input_text","text":"合成".repeat(720)}]},
            {"role":"user","content":"只在本机测试"}]}),stream,reply).await
    }
}
impl Drop for Local {
    fn drop(&mut self) {
        self.service.stop.cancel();
        self.server.abort();
    }
}
fn frame(v: Value) -> String {
    format!("data: {v}\n\n")
}
fn response(id: &str, status: &str) -> Value {
    json!({"id":id,"object":"response","status":status,
        "usage":{"input_tokens":2048,"input_tokens_details":{"cached_tokens":1536},"output_tokens":6}})
}

#[tokio::test]
async fn http_unfinished_snapshots_and_contradictions_are_not_completed_turns() {
    let local = Local::new().await;
    let good = response("last-ok", "completed");
    local.responses(false, &good.to_string()).await;
    let text = frame(json!({"type":"response.output_text.delta","delta":"已交付"}));
    let waiting = response("not-ready", "in_progress");
    let progress = frame(json!({"type":"response.in_progress","response":waiting}));
    let conflict = frame(json!({"type":"response.completed","response":waiting}));
    let mut big = waiting.clone();
    big["output_text"] = json!("大".repeat(100000));
    for (stream, wire, expect) in [
        (true, text.clone() + &progress + DONE, "incomplete"),
        (true, conflict, "incomplete"),
        (
            true,
            text.clone() + &progress + &frame(json!({"usage":waiting["usage"]})) + DONE,
            "incomplete",
        ),
        (false, waiting.to_string(), "incomplete"),
        (false, response("queue", "queued").to_string(), "incomplete"),
        (
            false,
            response("cancel", "cancelled").to_string(),
            "cancelled",
        ),
        (
            false,
            json!({"status":"completed","response":waiting}).to_string(),
            "incomplete",
        ),
        (
            true,
            frame(json!({"type":"response.completed","response":response("cancel","cancelled")}))
                + DONE,
            "cancelled",
        ),
        (
            true,
            frame(json!({"type":"response.completed","response":response("partial","incomplete")}))
                + DONE,
            "incomplete",
        ),
        (
            true,
            frame(json!({"type":"response.completed","response":big})) + DONE,
            "incomplete",
        ),
        (false, big.to_string(), "incomplete"),
    ] {
        let row = local.responses(stream, &wire).await;
        assert_eq!(row["statusCode"], 200);
        assert_eq!(row["outcome"], expect);
        assert!(row["streamInterrupted"].is_null() && row["failureStage"].is_null());
        assert_eq!(row["inputTokens"], 2048);
        assert_eq!(row["cachedTokens"], 1536);
        let health = crate::diagnostics::health(&[row]);
        assert_eq!(health[0]["completed"], 0);
        assert_eq!(health[0]["cachePairs"], 0);
        // 上一轮不可靠时，不能替换既有比较基线。
        local.responses(false, &good.to_string()).await;
        assert_eq!(local.seen.lock().last().unwrap(), "last-ok");
    }
}

#[tokio::test]
async fn real_terminal_and_output_after_opening_progress_still_win() {
    let local = Local::new().await;
    let progress =
        frame(json!({"type":"response.in_progress","response":response("p","in_progress")}));
    let text = frame(json!({"type":"response.output_text.delta","delta":"合成"}));
    let tool = frame(
        json!({"type":"response.output_item.done","item":{"type":"function_call","name":"demo","call_id":"call_local","arguments":"{}"}}),
    );
    let confirm =
        frame(json!({"type":"response.completed","response":response("finished","completed")}));
    let false_end =
        frame(json!({"type":"response.completed","response":response("pending","in_progress")}));
    for wire in [
        progress.clone() + &text + DONE,
        progress.clone() + &tool + DONE,
        text.clone() + &progress + &confirm,
        false_end + &confirm + DONE,
        confirm.clone() + &progress + DONE,
        frame(json!({"type":"response.completed","response":{"id":"no-status"}})),
    ] {
        let row = local.responses(true, &wire).await;
        assert_eq!(row["statusCode"], 200);
        assert_eq!(row["outcome"], "completed");
    }
    for wire in [DONE.to_owned(), text.clone(), text + &progress] {
        let row = local.responses(true, &wire).await;
        assert_eq!(row["statusCode"], 502);
        assert_eq!(row["outcome"], "truncated");
    }
    let failed = frame(
        json!({"type":"response.failed","response":{"status":"failed","error":{"status":429}}}),
    );
    let row = local.responses(true, &failed).await;
    assert_eq!(row["statusCode"], 429);
    assert_eq!(row["outcome"], "failed");
}

#[tokio::test]
async fn unrelated_chat_claude_and_gemini_streams_keep_their_own_endings() {
    let local = Local::new().await;
    let chat =
        frame(json!({"object":"chat.completion.chunk","choices":[{"delta":{"content":"本机"}}]}))
            + DONE;
    let messages =
        json!({"model":MODEL,"messages":[{"role":"user","content":"合成"}],"stream":true});
    let row = local
        .send("/v1/chat/completions", messages, true, &chat)
        .await;
    assert_eq!(row["outcome"], "completed");
    let claude =
        frame(json!({"type":"content_block_delta","delta":{"type":"text_delta","text":"本机"}}))
            + &frame(json!({"type":"message_stop"}));
    let row = local
        .send(
            "/v1/messages",
            json!({"model":"claude-test","max_tokens":8,"stream":true,
        "messages":[{"role":"user","content":"合成"}]}),
            true,
            &claude,
        )
        .await;
    assert_eq!(row["outcome"], "completed");
    let gemini = frame(
        json!({"candidates":[{"content":{"parts":[{"text":"本机"}]},"finishReason":"STOP"}]}),
    );
    let row = local
        .send(
            "/gemini/v1beta/models/gemini-test:streamGenerateContent?alt=sse",
            json!({"contents":[{"parts":[{"text":"合成"}]}]}),
            true,
            &gemini,
        )
        .await;
    assert_eq!(row["statusCode"], 200);
    assert!(row["outcome"].is_null() && row["streamInterrupted"].is_null());
}

#[tokio::test]
async fn contradictory_id_cannot_be_reused_for_a_later_unidentified_success() {
    let local = Local::new().await;
    let contradiction = frame(
        json!({"type":"response.completed","response":response("provisional","in_progress")}),
    );
    let end = frame(
        json!({"type":"response.completed","response":{"status":"completed","output_text":"实际完成"}}),
    );
    let first = local.responses(true, &(contradiction + &end + DONE)).await;
    assert_eq!(first["outcome"], "completed");
    local
        .responses(false, &response("follow", "completed").to_string())
        .await;
    assert!(local.seen.lock().last().unwrap().is_empty());
}
