//! 只在新建临时目录测试。HTTP 路由用进程内服务调用，不监听端口。
use super::*;
use std::fs;
use tempfile::TempDir;

const ROOT: &str = "/api/desktop/feedback/";
const FILE: &str = "feedback-native/draft.v1.enc";

struct Fixture {
    core: Core,
    dir: TempDir,
}
impl Fixture {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let core = Core::isolated(dir.path()).unwrap();
        Self { core, dir }
    }
    async fn call(&self, action: &str, input: Value) -> Result<Value> {
        self.core
            .call("POST", &format!("{ROOT}{action}"), input)
            .await
    }
    async fn preview(&self, input: Value) -> Value {
        self.call("preview", input).await.unwrap()
    }
}

fn form(body: &str) -> Value {
    json!({"body":body,"kind":"bug","version":false,"performance":false,"usage":false,"update":false})
}

#[tokio::test]
async fn private_routes_are_post_only_and_absent_from_http() {
    use axum::{body::Body, http::Request};
    use tower::ServiceExt;
    let f = Fixture::new();
    let router = crate::api::router(f.core.clone());
    for action in [
        "load", "save", "clear", "preview", "export", "submit", "send", "status", "result",
        "receipts", "reopen",
    ] {
        let path = format!("{ROOT}{action}");
        let request = Request::builder()
            .method("POST")
            .uri(&path)
            .header("host", "127.0.0.1")
            .header("content-type", "application/json")
            .body(Body::from("{}"))
            .unwrap();
        let response = router.clone().oneshot(request).await.unwrap();
        assert_eq!(response.status(), 404);
        assert_eq!(
            f.core
                .call("GET", &path, json!({}))
                .await
                .unwrap_err()
                .status,
            404
        );
    }
    for action in ["send", "export/", "preview?debug=true"] {
        assert_eq!(f.call(action, json!({})).await.unwrap_err().status, 404);
    }
    for action in ["load", "clear"] {
        for params in [
            Value::Null,
            json!([]),
            json!({"confirm":true}),
            json!({"path":"a"}),
        ] {
            assert_eq!(f.call(action, params).await.unwrap_err().status, 400);
        }
    }
    assert_eq!(
        f.call("load", json!({})).await.unwrap(),
        json!({"draft":null})
    );
    assert_eq!(
        f.call("clear", json!({})).await.unwrap(),
        json!({"cleared":true})
    );
    assert!(!f.core.data.join("feedback-native").exists());
    assert!(!f.core.home.join("Downloads").exists());
}

#[tokio::test]
async fn explicit_encrypted_draft_survives_reopen_and_clears_without_touching_accounts() {
    let f = Fixture::new();
    let file = f.core.data.join(FILE);
    let unrelated = f.core.data.join("codex-accounts.native.enc");
    fs::write(&unrelated, b"isolated-fixture").unwrap();
    let mut draft = form("合成标记 NEVERSAVEPLAIN\r\nqa@example.invalid 打开失败");
    draft["usage"] = json!(true);
    draft["version"] = json!(true);
    let _ = f.preview(draft.clone()).await;
    assert!(!file.exists());
    assert_eq!(
        f.call("save", draft.clone()).await.unwrap(),
        json!({"saved":true})
    );
    let protected = fs::read(&file).unwrap();
    assert!(protected.starts_with(crypto::MAGIC));
    assert!(!String::from_utf8_lossy(&protected).contains("NEVERSAVEPLAIN"));
    assert_eq!(
        f.call("load", json!({})).await.unwrap(),
        json!({"draft":draft})
    );
    let reopened = Core::isolated(f.dir.path()).unwrap();
    let loaded = reopened
        .call("POST", &format!("{ROOT}load"), json!({}))
        .await
        .unwrap();
    assert_eq!(loaded["draft"], draft);
    f.call("save", draft.clone()).await.unwrap();
    assert_ne!(fs::read(&file).unwrap(), protected);
    assert!(
        f.call("save", form(&"字".repeat(MAX_CHARS + 1)))
            .await
            .is_err()
    );
    assert_eq!(f.call("load", json!({})).await.unwrap()["draft"], draft);
    assert_eq!(
        f.call("clear", json!({})).await.unwrap(),
        json!({"cleared":true})
    );
    assert!(!file.exists());
    assert_eq!(
        f.call("load", json!({})).await.unwrap(),
        json!({"draft":null})
    );
    assert_eq!(fs::read(unrelated).unwrap(), b"isolated-fixture");
    assert!(
        fs::read_dir(file.parent().unwrap())
            .unwrap()
            .all(|entry| entry.unwrap().file_name() == "write.lock")
    );
}

#[tokio::test]
async fn damaged_or_locked_draft_cannot_be_overwritten() {
    let f = Fixture::new();
    let file = f.core.data.join(FILE);
    f.call("save", form("原始反馈")).await.unwrap();
    let before = fs::read(&file).unwrap();
    {
        let lock = fs::File::options()
            .read(true)
            .write(true)
            .open(file.with_file_name("write.lock"))
            .unwrap();
        lock.lock().unwrap();
        assert!(f.call("save", form("不应写入")).await.is_err());
        assert!(f.call("clear", json!({})).await.is_err());
        assert_eq!(fs::read(&file).unwrap(), before);
    }
    let mut broken = before;
    *broken.last_mut().unwrap() ^= 1;
    for bytes in [broken, b"not-a-draft".to_vec(), vec![1; 65 * 1024]] {
        fs::write(&file, &bytes).unwrap();
        let error = f.call("load", json!({})).await.unwrap_err();
        assert!(!error.message.contains("not-a-draft"));
        assert!(f.call("save", form("不能覆盖")).await.is_err());
        assert_eq!(fs::read(&file).unwrap(), bytes);
    }
    f.call("clear", json!({})).await.unwrap();
    assert!(!file.exists());
}

#[tokio::test]
async fn preview_is_frozen_and_confirmation_is_single_use() {
    let f = Fixture::new();
    let mut draft = form("导出只含脱敏信息 qa@example.org");
    draft["usage"] = json!(true);
    let p = f.preview(draft).await;
    assert_eq!(p.as_object().unwrap().len(), 2);
    assert!(
        p["markdown"]
            .as_str()
            .unwrap()
            .contains("暂无近期模型请求记录")
    );
    assert_eq!(p["ticket"].as_str().unwrap().len(), 64);
    let request = json!({"ticket":p["ticket"],"confirm":true});
    for bad in [
        json!({"ticket":p["ticket"]}),
        json!({"ticket":p["ticket"],"confirm":"true"}),
        json!({"ticket":p["ticket"],"confirm":false}),
        json!({"ticket":"0".repeat(64),"confirm":true}),
        json!({"ticket":p["ticket"],"confirm":true,"path":"untrusted.md"}),
        json!({"ticket":p["ticket"],"confirm":true,"markdown":"替换"}),
    ] {
        assert!(f.call("export", bad).await.is_err());
    }
    assert!(!f.core.home.join("Downloads").exists());
    assert!(
        Fixture::new()
            .call("export", request.clone())
            .await
            .is_err()
    );
    f.core
        .db
        .add_log(
            &json!({"statusCode":200,"inference":true,"inputTokens":9000}),
            None,
        )
        .unwrap();
    let (one, two) = tokio::join!(
        f.call("export", request.clone()),
        f.call("export", request.clone())
    );
    assert_ne!(one.is_ok(), two.is_ok());
    let result = one.or(two).unwrap();
    let path = std::path::Path::new(result["path"].as_str().unwrap());
    assert_eq!(path.parent().unwrap(), f.core.home.join("Downloads"));
    assert_eq!(path.extension().unwrap(), "md");
    let exported = fs::read_to_string(path).unwrap();
    assert_eq!(exported, p["markdown"]);
    assert!(!exported.contains("qa@example.org") && !exported.contains("9000"));
    assert!(!exported.contains(p["ticket"].as_str().unwrap()));
    assert!(f.call("export", request).await.is_err());
    assert_eq!(fs::read_dir(path.parent().unwrap()).unwrap().count(), 1);
}

#[tokio::test]
async fn ticket_expires_and_draft_operations_invalidate_previous_previews() {
    let f = Fixture::new();
    let ticket = |p: &Value| json!({"ticket":p["ticket"],"confirm":true});
    let p = f.preview(form("最初内容")).await;
    let latest = f.preview(form("最新内容")).await;
    assert!(f.call("export", ticket(&p)).await.is_err());
    f.core.feedback.0.lock().as_mut().unwrap().at = Instant::now() - LIFETIME;
    assert!(f.call("export", ticket(&latest)).await.is_err());
    for (action, input) in [
        ("save", form("新草稿")),
        ("load", json!({})),
        ("clear", json!({})),
    ] {
        let p = f.preview(form("现有预览")).await;
        f.call(action, input).await.unwrap();
        assert!(f.call("export", ticket(&p)).await.is_err());
    }
    assert!(!f.core.home.join("Downloads").exists());
}

#[tokio::test]
async fn strict_payload_kinds_and_unicode_limit() {
    let f = Fixture::new();
    let p = f.preview(json!({"body":"测".repeat(MAX_CHARS)})).await;
    let text = p["markdown"].as_str().unwrap();
    assert!(text.starts_with("# Phuket Switch 反馈\n\n类型：其他\n\n## 标题\n\n    "));
    assert_eq!(
        text.split_once("## 内容\n\n")
            .unwrap()
            .1
            .matches('测')
            .count(),
        MAX_CHARS
    );
    assert!(!text.contains("本机诊断"));
    for kind in [
        "bug",
        "config",
        "network",
        "usage",
        "performance",
        "interface",
        "feature",
        "other",
    ] {
        let draft = Draft::parse(json!({"body":"描述","kind":kind})).unwrap();
        let report = Report::build(&f.core, draft).unwrap();
        assert_eq!(serde_json::to_value(report.kind).unwrap(), kind);
        assert_eq!(report.body(), "描述");
    }
    for invalid in [
        json!({}),
        json!([]),
        json!({"body":123}),
        json!({"body":"   \r\n"}),
        json!({"body":"abc","kind":"style"}),
        json!({"body":"abc","usage":"true"}),
        json!({"body":"abc","update":null}),
        json!({"body":"abc","version":1}),
        json!({"body":"abc","url":"https://example.invalid","path":"private"}),
        json!({"body":"🦀".repeat(MAX_CHARS+1)}),
        form("控制\u{202e}字符"),
        form("禁止\0字符"),
        form("请查看 data:image/png;base64,AAAA"),
        form("DATA: Application/PDF;BASE64,AAAA"),
        form("![图片](https://private.example/image)"),
        form("![远程][id]"),
        form("<ImG src='https://private.example'>"),
        form("<svg><image href='local'/></svg>"),
        form("-----BEGIN OPENSSH PRIVATE KEY-----"),
        form("data:\u{200b}image/jpeg,AAA"),
    ] {
        for action in ["save", "preview"] {
            let error = f.call(action, invalid.clone()).await.unwrap_err();
            assert_eq!(error.status, 400);
            assert!(!error.message.contains("private.example"));
        }
    }
    assert!(
        f.call(
            "preview",
            json!({"body":"字".repeat(MAX_CHARS),"version":true})
        )
        .await
        .is_err()
    );
    assert!(!f.core.data.join("feedback-native").exists());
}

#[tokio::test]
async fn redaction_masks_secrets_addresses_paths_and_neutralizes_markup() {
    let f = Fixture::new();
    let raw = r#"邮箱 first.last+test@example.invalid 手机 +86 138-0012-3456 座机 010-12345678
其他电话 +1 (415) 555-9876
位置 C:\Users\Internal Name\project\private.ini 打开失败
路径「/Users/local-user/研发 草稿/计划 3.txt」点击报错
会话 72aa10cd-192a-4d43-bfff-e01ecc99a100 查询 FB1-1234567890123456789012345678901234567890123
网址 https://u:p@example.invalid/path?api_key=privateQuery，参考 www.private.example/test
地址 192.168.10.1:8080、[2001:db8::14]:444、::1、fe80::12%eth0
密钥 sk-proj-synthetic-123456789、ghp_abcdefghijklmno、github_pat_abcdefghijk
Authorization: Bearer veryPrivateValue
cookie: first=abcd; session=hiddenCookie
{"api_key":"space secret value","access_token":"auth-fixture.1234"}
password='multi part pass'；令牌：sensitive-value
[打开](https://private.invalid/test)
<script>不会执行</script>
## 伪装标题
~~~
[本机文件](relative.txt)"#;
    let report = Report::build(&f.core, Draft::parse(form(raw)).unwrap()).unwrap();
    for safe in [report.body(), report.markdown()] {
        for private in [
            "first.last",
            "138-0012",
            "12345678",
            "555-9876",
            "Internal Name",
            "private.ini",
            "local-user",
            "计划 3",
            "72aa10cd",
            "FB1-",
            "example.invalid",
            "privateQuery",
            "www.private",
            "192.168",
            "8080",
            "2001:db8",
            "::1",
            "%eth0",
            "sk-proj",
            "ghp_",
            "github_pat",
            "veryPrivateValue",
            "hiddenCookie",
            "space secret",
            "auth-fixture",
            "multi part",
            "sensitive-value",
            "https://",
            "<script>",
            "](",
        ] {
            assert!(!safe.contains(private), "遗漏类型：{private}");
        }
        for marker in [
            "[本机路径]",
            "[邮箱]",
            "[手机号]",
            "[会话编号]",
            "[查询码]",
            "[凭据]",
            "[密钥]",
            "[网址]",
            "[IP地址]",
            "打开失败",
            "点击报错",
        ] {
            assert!(safe.contains(marker), "缺少脱敏提示：{marker}");
        }
    }
    let markdown = report.markdown();
    assert!(
        markdown
            .split_once("## 内容\n\n")
            .unwrap()
            .1
            .lines()
            .all(|s| s.starts_with("    "))
    );
    assert!(!markdown.contains("\n## 伪装标题"));
}

#[test]
fn path_cases_keep_the_problem_description() {
    for (input, expected) in [
        (
            r#"文件 "D:\我的 项目\报告 1.md" 导出失败"#,
            r#"文件 "[本机路径]" 导出失败"#,
        ),
        (
            r"打开“D:\演 练\报告 1.md”后出现空白。",
            "打开“[本机路径]”后出现空白。",
        ),
        (
            r"/Users/test/工作 目录/结果.csv，点击报错",
            "[本机路径]，点击报错",
        ),
        (r"file:///C:/demo/a.txt 弹窗不消失", "[本机路径] 弹窗不消失"),
        (
            r"D:\a\x.txt和 C:\b\y.txt 都失败。",
            "[本机路径]和 [本机路径] 都失败。",
        ),
        (r"D:\a\测试.md打开失败。", "[本机路径]打开失败。"),
        (
            r"目录 /home/alice/项目 缓存/测试 点击失效。",
            "目录 [本机路径] 点击失效。",
        ),
        (r"示例 \\files\work\dir one\a.csv。", "示例 [本机路径]。"),
        (
            r"路径 \\?\C:\Users\tester\app.json 失效",
            "路径 [本机路径] 失效",
        ),
        (
            r"路径 C:\some.folder\config.ini: 出错。",
            "路径 [本机路径]: 出错。",
        ),
        (
            r"本机 D:\Program Files (x86)\隐私\报告.pdf 切换后丢失。",
            "本机 [本机路径] 切换后丢失。",
        ),
        (
            r"导出目录「C:\Documents and Settings\测试资料」没有变化。",
            "导出目录「[本机路径]」没有变化。",
        ),
        (
            r"相对目录 ~/my folder/config.toml 加载失败",
            "相对目录 [本机路径] 加载失败",
        ),
        (r"请打开 https://example.org/help。", "请打开 [网址]。"),
    ] {
        assert_eq!(content::sanitize(input).unwrap(), expected);
    }
}

#[tokio::test]
async fn feedback_identity_and_pasted_request_are_checked_before_preview() {
    let f = Fixture::new();
    for field in [
        "账号",
        "用户名",
        "account",
        "user_id",
        "session-id",
        "thread_id",
        "prompt_cache_key",
        "previous_response_id",
        "账号名",
        "用户ID",
        "Thread ID",
        "conversationTag",
        "X-Codex-Turn-State",
    ] {
        let body = format!("{field}：“非公开 PrivateMarker”，返回 401。");
        let report = Report::build(&f.core, Draft::parse(form(&body)).unwrap()).unwrap();
        assert!(!report.title().contains("非公开"));
        assert!(!report.markdown().contains("PrivateMarker"));
        assert!(report.body().contains("返回 401"));
    }
    for value in [
        "PrivateMarker＠example.invalid",
        "resp_PrivateMarker",
        "msg_PrivateMarker",
    ] {
        assert!(!content::sanitize(value).unwrap().contains("PrivateMarker"));
    }
    for body in [
        r#"{"input":"PrivateMarker"}"#,
        r#"{"messages":[{"role":"assistant","content":"PrivateMarker"}]}"#,
        r#""role":"developer","content":"PrivateMarker""#,
        r#"{\"input\":[\"PrivateMarker\"]}"#,
        r#"{"\u0069nput":"PrivateMarker"}"#,
        r#"{"request_body":"PrivateMarker"}"#,
        r#"{"type":"response.output_text.delta","delta":"PrivateMarker"}"#,
        r#"{"contents":[{"role":"model","parts":[{"text":"PrivateMarker"}]}]}"#,
    ] {
        let e = f.call("preview", form(body)).await.unwrap_err();
        assert!(e.message.contains("原始对话或请求") && !e.message.contains("PrivateMarker"));
    }
    let escaped = r#"{\"user_id\":\"PrivateMarker\"}"#;
    let error = f.call("preview", form(escaped)).await.unwrap_err();
    assert!(error.message.contains("转义") && !error.message.contains("PrivateMarker"));
}

#[test]
fn feedback_preserves_technical_names_and_status_not_arbitrary_paths() {
    for plain in [
        "Rust 的 Report::build 和 std::fs::File 在 12:35:46 返回 409。",
        "GET /v1/models 有效，POST /v1/responses 返回 400。",
        "session_id 不应该填错；HTTP/SSE，缓存 4096/5000，版本 v1.5.13。",
        "session_expired、thread_not_found 和 previous_response_not_found。",
    ] {
        assert_eq!(content::sanitize(plain).unwrap(), plain);
    }
    for path in [
        "/v1/responses?key=PrivateMarker",
        "/v1/models/PrivateMarker",
        "/custom/PrivateMarker",
        "/v1/PrivateMarker",
        "/v1/responses#PrivateMarker",
        "/v1/responses.PrivateMarker",
        "/v1/responses.json?param=PrivateMarker",
        "/PrivateMarker",
    ] {
        let s = content::sanitize(&format!("POST {path} 返回 HTTP 401/403。")).unwrap();
        assert!(!s.contains("PrivateMarker") && s.contains("返回 HTTP 401/403"));
    }
}

#[tokio::test]
async fn reopening_frozen_feedback_does_not_bypass_current_privacy_checks() {
    let f = Fixture::new();
    for text in ["账号：PrivateMarker", r#"{"input":"PrivateMarker"}"#] {
        let old = Report {
            kind: Kind::Bug,
            text: text.into(),
            diagnostics: vec![],
        };
        let error = super::preview(&f.core, old).unwrap_err();
        assert!(!error.message.contains("PrivateMarker"));
        assert!(f.core.feedback.0.lock().is_none());
    }
    let approved = Report::build(
        &f.core,
        Draft::parse(form("账号：PrivateMarker，返回 400。")).unwrap(),
    )
    .unwrap();
    let markdown = approved.markdown();
    assert_eq!(
        super::preview(&f.core, approved).unwrap()["markdown"],
        markdown
    );
}

#[tokio::test]
async fn diagnostics_read_only_selected_fields_and_weight_actual_cache_samples() {
    let f = Fixture::new();
    for mut row in [
        json!({"statusCode":200,"outcome":"completed","firstTokenMs":201,"inputTokens":100,"outputTokens":25,"cachedTokens":50}),
        json!({"statusCode":200,"firstTokenMs":100,"inputTokens":900,"outputTokens":75,"cachedTokens":0}),
        json!({"statusCode":200,"ttftMs":98765,"inputTokens":100,"cachedTokens":null}),
        json!({"statusCode":200,"outcome":"truncated","firstTokenMs":87654,"inputTokens":10,"cachedTokens":11}),
        json!({"statusCode":502,"error":"不应披露的错误","firstTokenMs":65432}),
    ] {
        row["inference"] = json!(true);
        row["providerName"] = json!("隐私供应商");
        row["model"] = json!("私密模型编号");
        row["conversationTag"] = json!("不公开的标签");
        row["nativeCache"] = json!({"sample":"内部信息"});
        f.core.db.add_log(&row, Some(1234567)).unwrap();
    }
    let before = f.core.db.logs(None, 20).unwrap();
    let plain = f.preview(form("界面显示不完整")).await;
    assert!(!plain["markdown"].as_str().unwrap().contains("本机诊断"));
    let labels = [
        ("version", "版本环境"),
        ("performance", "首字延迟"),
        ("usage", "缓存命中率"),
        ("update", "更新状态"),
    ];
    for (flag, _) in labels {
        let mut p = form("复现内容");
        p[flag] = json!(true);
        let out = f.preview(p).await;
        for (name, label) in labels {
            assert_eq!(
                out["markdown"].as_str().unwrap().contains(label),
                name == flag
            );
        }
    }
    let draft = Draft::parse(
        json!({"body":"复现内容","version":true,"performance":true,"usage":true,"update":true}),
    )
    .unwrap();
    let report = Report::build(&f.core, draft).unwrap();
    for text in [report.markdown(), report.body()] {
        for value in [
            crate::VERSION,
            "成功 3 条，失败 2 条",
            "150.5 毫秒（2 条成功请求）",
            "输入 1110（4/5 条有读数）",
            "输出 100（2/5 条有读数）",
            "合计 1100（2/5 条有读数）",
            "缓存读取 50（2/5 条有读数）",
            "缓存命中率：5.0%（2 条成功请求加权）",
            "更新状态：尚未检查",
        ] {
            assert!(text.contains(value), "未找到预期指标：{value}");
        }
        for secret in [
            "隐私供应商",
            "私密模型编号",
            "不应披露的错误",
            "不公开的标签",
            "内部信息",
            "1234567",
            "98765",
            "87654",
            "65432",
        ] {
            assert!(!text.contains(secret));
        }
    }
    assert_eq!(f.core.db.logs(None, 20).unwrap(), before);
    assert!(!f.core.data.join("feedback-native").exists());
}

#[tokio::test]
async fn newest_twenty_model_calls_only_and_missing_usage_is_not_zero() {
    let f = Fixture::new();
    for n in 1..=24 {
        f.core.db.add_log(&json!({"inference":true,"statusCode":200,"inputTokens":n,"ttftMs":300,"attempts":1}),None).unwrap();
    }
    for row in [
        json!({"inference":false,"statusCode":500}),
        json!({"fileAction":"upload","model":"文件","statusCode":404}),
        json!({"inference":true,"statusCode":499}),
        json!({"inference":true,"outcome":"cancelled","statusCode":500}),
        json!({"inference":true,"attempts":0,"statusCode":500}),
        json!({"inference":true,"outcome":"not_sent","statusCode":429}),
    ] {
        f.core.db.add_log(&row, None).unwrap();
    }
    let draft = json!({"body":"窗口切换","performance":true,"usage":true});
    let value = f.preview(draft.clone()).await;
    let text = value["markdown"].as_str().unwrap();
    for expected in [
        "最近 20 条模型请求",
        "成功 20 条，失败 0 条",
        "输入 290",
        "首字延迟中位数：未报告",
        "输出 未报告",
        "合计 未报告",
        "缓存读取 未报告",
        "缓存命中率：未报告",
    ] {
        assert!(text.contains(expected), "缺少指标：{expected}");
    }
    f.core
        .db
        .add_log(
            &json!({"inference":true,"statusCode":200,"inputTokens":99,"cachedTokens":0}),
            None,
        )
        .unwrap();
    let zero = f.preview(draft).await;
    assert!(
        zero["markdown"]
            .as_str()
            .unwrap()
            .contains("缓存命中率：0.0%（1 条成功请求加权）")
    );
}

#[tokio::test]
async fn no_log_access_during_draft_or_unselected_preview() {
    let f = Fixture::new();
    // 仅在本次测试的临时库放入不可解析行，若误读就会报错。
    let db = rusqlite::Connection::open(f.core.data.join("phuket-switch.db")).unwrap();
    db.execute(
        "INSERT INTO proxy_logs(id,metadata) VALUES('fixture','invalid')",
        [],
    )
    .unwrap();
    drop(db);
    let mut draft = form("不读取日志");
    draft["performance"] = json!(true);
    f.call("save", draft.clone()).await.unwrap();
    assert_eq!(f.call("load", json!({})).await.unwrap()["draft"], draft);
    let err = f.call("preview", draft).await.unwrap_err();
    assert!(!err.message.contains("invalid"));
    let value = f
        .preview(json!({"body":"只读版本和更新","version":true,"update":true}))
        .await;
    assert!(
        value["markdown"]
            .as_str()
            .unwrap()
            .contains("更新状态：尚未检查")
    );
}

#[tokio::test]
async fn encrypted_storage_rejects_hardlinks_and_preserves_other_files() {
    let f = Fixture::new();
    let path = f.core.data.join(FILE);
    fs::create_dir(path.parent().unwrap()).unwrap();
    let unrelated = f.core.data.join("独立样本.txt");
    fs::write(&unrelated, b"fixture-data").unwrap();
    fs::hard_link(&unrelated, &path).unwrap();
    for (action, input) in [
        ("load", json!({})),
        ("save", form("新数据")),
        ("clear", json!({})),
    ] {
        assert!(f.call(action, input).await.is_err());
        assert_eq!(fs::read(&unrelated).unwrap(), b"fixture-data");
        assert_eq!(fs::read(&path).unwrap(), b"fixture-data");
    }
}

#[tokio::test]
async fn download_failure_uses_only_isolated_documents_and_keeps_ticket_for_retry() {
    let f = Fixture::new();
    let dl = f.core.home.join("Downloads");
    let docs = f.core.home.join("Documents");
    fs::write(&dl, b"unrelated-downloads").unwrap();
    fs::write(&docs, b"unrelated-documents").unwrap();
    let p = f.preview(form("中文内容")).await;
    let request = json!({"ticket":p["ticket"],"confirm":true});
    assert!(f.call("export", request.clone()).await.is_err());
    assert_eq!(fs::read(&docs).unwrap(), b"unrelated-documents");
    fs::remove_file(&docs).unwrap();
    let result = f.call("export", request).await.unwrap();
    let path = std::path::Path::new(result["path"].as_str().unwrap());
    assert_eq!(path.parent().unwrap(), docs);
    assert_eq!(
        fs::read(path).unwrap(),
        p["markdown"].as_str().unwrap().as_bytes()
    );
    assert_eq!(fs::read(dl).unwrap(), b"unrelated-downloads");
}

#[test]
fn pasted_log_formats_do_not_expose_network_or_credential_fragments() {
    let cases = [
        (
            r#"请求 https:\/\/edge.private.xyz\/private-zone?token=opaque"#,
            "edge.private",
        ),
        ("访问 //staging.hidden.xyz/support/tenant-a", "tenant-a"),
        ("访问 localhost:15722/api/tenant-b", "tenant-b"),
        ("访问 [2001:db8::1]:8888/PrivateMarker", "PrivateMarker"),
        (
            "访问 PrivateMarker@example.invalid/profile",
            "PrivateMarker",
        ),
        ("访问 thread_not_found_PrivateMarker", "PrivateMarker"),
        ("访问 10.10.0.42:8080/v1/tenant-c", "tenant-c"),
        ("IP:2001:db8::41", "2001:db8"),
        ("地址：[::ffff:192.0.2.1]:8080", "192.0.2.1"),
        ("邮箱：测试员@private.example", "测试员"),
        ("授权 sk_live_synthetic123456", "synthetic"),
        (
            "路径 /custom/team-a/logs/private-file.log 无法打开",
            "team-a",
        ),
        (r#"export CLIENT_SECRET="alpha beta gamma""#, "beta gamma"),
        (r#"--- TOKEN = 'internal value'"#, "internal value"),
        (
            r#"本机：%LOCALAPPDATA%\Phuket Switch\config.json，重新打开失败"#,
            "config.json",
        ),
    ];
    for (text, needle) in cases {
        assert!(
            !content::sanitize(text).unwrap().contains(needle),
            "脱敏遗漏：{needle}"
        );
    }
    for plain in [
        "task-manager 打开后卡顿",
        "Report::build 预览失败",
        "14:35:01 运行超时",
        "输入 1200，命中率 35.5%",
    ] {
        assert_eq!(content::sanitize(plain).unwrap(), plain);
    }
}

#[tokio::test]
async fn config_and_network_roundtrip_without_enabling_diagnostics() {
    let f = Fixture::new();
    for (kind, label) in [("config", "配置与切换"), ("network", "网络与代理")] {
        let mut input = form("切换后重试");
        input["kind"] = json!(kind);
        assert_eq!(
            f.call("save", input.clone()).await.unwrap(),
            json!({"saved":true})
        );
        let loaded = f.call("load", json!({})).await.unwrap();
        assert_eq!(loaded["draft"], input);
        let p = f.preview(loaded["draft"].clone()).await;
        let text = p["markdown"].as_str().unwrap();
        assert_eq!(
            text,
            format!(
                "# Phuket Switch 反馈\n\n类型：{label}\n\n## 标题\n\n    切换后重试\n\n## 内容\n\n    切换后重试\n"
            )
        );
        let output = f
            .call("export", json!({"ticket":p["ticket"],"confirm":true}))
            .await
            .unwrap();
        assert_eq!(
            fs::read_to_string(output["path"].as_str().unwrap()).unwrap(),
            text
        );
    }
}

#[tokio::test]
async fn submission_requires_current_preview_and_does_not_replay_an_unknown_attempt() {
    let f = Fixture::new();
    let p = f.preview(form("合成的配置问题")).await;
    let valid = json!({"ticket":p["ticket"],"confirm":true});
    for bad in [
        json!({"ticket":p["ticket"]}),
        json!({"ticket":p["ticket"],"confirm":false}),
        json!({"ticket":p["ticket"],"confirm":true,"url":"https://invalid.example"}),
        json!({"ticket":p["ticket"],"confirm":true,"product":"studio"}),
        json!({"ticket":p["ticket"],"confirm":true,"body":"试图替换"}),
    ] {
        assert!(f.call("submit", bad).await.is_err());
    }
    assert!(!f.core.data.join("feedback-native").exists());
    let current = f.preview(form("测试期间本机不发公网请求")).await;
    assert!(f.call("submit", valid).await.is_err());
    let r = f
        .call("submit", json!({"ticket":current["ticket"],"confirm":true}))
        .await
        .unwrap();
    assert!(r["state"] == "pending" && r["receipt"].is_null());
    let code = r["code"].as_str().unwrap();
    let bytes = fs::read(f.core.data.join("feedback-native/receipts.v2.enc")).unwrap();
    assert!(!bytes.windows(code.len()).any(|b| b == code.as_bytes()));
    assert!(!String::from_utf8_lossy(&bytes).contains("本机不发公网"));
    let mut next = form("测试期间本机不发公网请求");
    next["version"] = json!(true);
    let p = f.preview(next).await;
    let result = f
        .call("submit", json!({"ticket":p["ticket"],"confirm":true}))
        .await
        .unwrap();
    assert!(result["state"] == "pending" && result["code"] == code);
    let after = Core::isolated(f.dir.path()).unwrap();
    let list = after
        .call("POST", &format!("{ROOT}receipts"), json!({}))
        .await
        .unwrap();
    assert!(list["items"].as_array().unwrap().len() == 1 && list["items"][0]["code"] == code);
    assert!(!list.to_string().contains("本机不发公网"));
    assert!(f.call("reopen", json!({"code":code})).await.is_err());
    assert!(
        f.call(
            "result",
            json!({"code":code,"result":"open","confirm":true})
        )
        .await
        .is_err()
    );
    assert!(
        f.call("status", json!({"code":"FB1-".to_owned()+&"A".repeat(43)}))
            .await
            .is_err()
    );
    assert!(
        f.call("status", json!({"code":code,"scope":"shared"}))
            .await
            .is_err()
    );
    after.close().await;
}

#[tokio::test]
async fn lookup_404_and_explicit_retry_use_frozen_report_only_on_the_same_origin() {
    use axum::{
        Json, Router, http::HeaderMap, http::StatusCode, response::IntoResponse, routing::post,
    };
    let f = Fixture::new();
    let server = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = server.local_addr().unwrap().port();
    f.core.feedback.1.lock().await.port = Some(port);
    let sent = std::sync::Arc::new(std::sync::Mutex::new(Vec::<Value>::new()));
    let observed = sent.clone();
    let handler = move |uri: axum::http::Uri, h: HeaderMap, Json(body): Json<Value>| {
        let observed = observed.clone();
        async move {
            assert!(uri.query().is_none() && body["product"] == "switch");
            assert!(
                h.get("authorization").is_none()
                    && h.get("cookie").is_none()
                    && h.get("origin").is_none()
            );
            assert!(h["x-studio-action"] == "1" && h["cache-control"] == "no-cache, no-store");
            let mut events = observed.lock().unwrap();
            events.push(body);
            let n = events.len();
            match n{
                1=>(StatusCode::SERVICE_UNAVAILABLE,Json(json!({"error":"不显示私有内容"}))).into_response(),
                2=>(StatusCode::NOT_FOUND,Json(json!({"ok":false,"error":"本地未收件"}))).into_response(),
                3=>(StatusCode::CREATED,Json(json!({"ok":true,"product":"switch","id":"CS-0123456789ABCDEF","message":"确认收到","status":"received","updatedAt":1000}))).into_response(),
                4=>(StatusCode::OK,Json(json!({"ok":true,"product":"studio","id":"CS-0123456789ABCDEF","message":"不可展示","status":"closed","updatedAt":1002}))).into_response(),
                _=>StatusCode::INTERNAL_SERVER_ERROR.into_response()
            }
        }
    };
    let app = Router::new()
        .route("/api/feedback", post(handler.clone()))
        .route("/api/status", post(handler));
    let serve = tokio::spawn(async move { axum::serve(server, app).await.unwrap() });
    let p = f
        .preview(json!({"kind":"config","body":"切换配置时中断","version":true}))
        .await;
    let params = json!({"ticket":p["ticket"],"confirm":true});
    let first = f.call("submit", params.clone()).await.unwrap();
    assert!(first["state"] == "pending" && !first.to_string().contains("私有内容"));
    let k = &first["code"];
    let repeat = f.call("submit", params).await.unwrap();
    assert!(repeat["code"] == *k && sent.lock().unwrap().len() == 1);
    let miss = f.call("status", json!({"code":k})).await.unwrap();
    assert!(miss["retryable"] == true);
    let reopened = f.call("reopen", json!({"code":k})).await.unwrap();
    assert_eq!(p["markdown"], reopened["markdown"]);
    assert!(sent.lock().unwrap().len() == 2);
    let reply = f
        .call(
            "submit",
            json!({"ticket":reopened["ticket"],"confirm":true}),
        )
        .await
        .unwrap();
    assert!(reply["state"] == "sent" && reply["code"] == *k);
    let bad = f.call("status", json!({"code":k})).await.unwrap_err();
    assert!(!bad.message.contains("不可展示"));
    let log = sent.lock().unwrap();
    assert!(log.len() == 4 && log[0] == log[2] && log[0]["code"] == *k);
    serve.abort();
}
