//! 救急入口只接收合成回执，不连接供应商，不启动或停止服务。

use super::*;

const GLOBAL: &str = "预览最近记录与网络状态";
const DIAG: &str = "一键全面体检";
const OLD: &str = "使用旧版体检";
const PATH: &str = "/api/desktop/assistant/diagnose";
const LEGACY: &str = "/api/assistant/rescue";
const PENDING: &str = "查看待核实 1 条";
const ALL: &str = "本次全部 2 条";

struct Check {
    w: Window,
    calls: mpsc::Receiver<Query>,
    copies: Vec<String>,
}
impl Check {
    async fn open() -> Self {
        let mut w = super::usage_log::small_window().await;
        w.state.goto(Page::Assistant);
        w.state.put(
            "助手.状态",
            json!({"resolved":{"ready":true,"model":"示例","sourceLabel":"离线"}}),
        );
        w.state
            .put("助手.直连", json!({"config":{"enabled":false}}));
        let (tx, calls) = mpsc::channel();
        w.state.assistant.rescue_requests = Some(tx);
        let mut t = Self {
            w,
            calls,
            copies: vec![],
        };
        t.click("离线救急");
        t
    }
    fn frame(&mut self, events: Vec<Event>) -> egui::FullOutput {
        let out = self.w.run(events);
        for c in &out.platform_output.commands {
            match c {
                egui::OutputCommand::CopyText(s) => self.copies.push(s.clone()),
                egui::OutputCommand::OpenUrl(_) => panic!("报告不能触发外链"),
                _ => {}
            }
        }
        out
    }
    fn idle(&mut self) -> egui::FullOutput {
        self.frame(vec![]);
        self.frame(vec![])
    }
    fn text(&mut self) -> String {
        texts(&self.idle())
            .into_iter()
            .map(|(t, _)| t)
            .collect::<Vec<_>>()
            .join("\n")
    }
    fn click(&mut self, title: &str) {
        let screen = Rect::from_min_size(Pos2::ZERO, self.w.size);
        let mut pos = None;
        for _ in 0..7 {
            if let Some((_, r)) = texts(&self.idle()).into_iter().rfind(|(s, r)| {
                s == title
                    && (self.w.state.proxy.report.is_some() || r.top() > 48.)
                    && screen.contains_rect(*r)
            }) {
                pos = Some(r.center());
                break;
            }
            self.frame(vec![
                Event::PointerMoved(pos2(850., 340.)),
                Event::MouseWheel {
                    unit: egui::MouseWheelUnit::Point,
                    delta: vec2(0., -115.),
                    modifiers: Modifiers::NONE,
                },
            ]);
            for _ in 0..20 {
                self.frame(vec![]);
            }
        }
        let pos = pos.unwrap_or_else(|| panic!("未找到操作：{title}"));
        for pressed in [true, false] {
            self.frame(vec![
                Event::PointerMoved(pos),
                Event::PointerButton {
                    pos,
                    pressed,
                    button: PointerButton::Primary,
                    modifiers: Modifiers::NONE,
                },
            ]);
        }
        self.idle();
    }
    fn silent(&self) {
        assert!(
            self.copies.is_empty() && self.calls.try_recv().is_err(),
            "未确认复制或出现多余操作"
        );
    }
    fn action(&mut self, name: &str) -> Query {
        self.click(name);
        self.silent();
        assert!(self.w.state.modal.is_some());
        self.click("确认");
        let job = self.calls.try_recv().expect("确认后缺少任务");
        assert_eq!(job.method, "POST");
        self.silent();
        job
    }
    fn reply(&mut self, job: &Query, done: crate::Result<Value>) {
        self.w
            .state
            .tx
            .send(Reply {
                key: job.key.clone(),
                generation: job.generation,
                path: job.path.clone(),
                refresh: vec![],
                success: String::new(),
                done,
            })
            .unwrap();
        self.idle();
        self.silent();
    }
    fn inspect(&mut self, value: Value) {
        let job = self.action(DIAG);
        assert!(job.path == PATH && job.params == json!({}));
        self.reply(&job, Ok(value));
        assert!(self.w.state.data(assistant::RESCUE).is_null());
    }
    fn global(&mut self) -> Query {
        self.click(GLOBAL);
        let job = self.calls.try_recv().expect("只有明确选择近期报告才可读取");
        assert!(
            job.method == "GET" && job.path == "/api/desktop/report" && job.params == json!({})
        );
        self.silent();
        job
    }
    async fn close(self) {
        self.w.state.core.close().await;
    }
}

// 与当前内核共享九列投影，测试只指定这次采样的时间、范围和成员。
async fn receipt(core: &Core, pending: bool) -> Value {
    let mut rows = vec![
        json!({"appType":"codex","model":"隐藏模型","createdAt":"2026-12-29T00:00:00Z",
        "statusCode":200,"streamInterrupted":true,"latencyMs":222,"outcome":"interrupted","attempts":1}),
    ];
    if !pending {
        rows.push(json!({"outcome":"completed","statusCode":200,"attempts":1,"latencyMs":333}));
    }
    let n = rows.len();
    let mut r = core
        .call(
            "GET",
            "/api/desktop/report/selection",
            json!({"scope":"filtered","matched":n,"items":rows}),
        )
        .await
        .unwrap();
    let title = if pending {
        "待核实失败"
    } else {
        "本次体检"
    };
    let body = r["report"].as_str().unwrap();
    let generated = body.lines().nth(2).unwrap();
    r["report"] = json!(body.replace("当前匹配", title).replace(
        generated,
        &format!("生成于 2026-12-29 00:00:05 UTC，版本 {VERSION}")
    ));
    r["scope"] = json!(if pending { "unresolved" } else { "inspection" });
    r
}
async fn sample(t: &Check) -> Value {
    let core = &t.w.state.core;
    json!({"ok":true,"action":"diagnose_all","summary":"不得复述的合成摘要","changed":false,"refreshTopics":[],
      "findings":[{"id":"recent-proxy-errors","title":"自由标题","detail":"合成详情不可见","severity":"warn"},
        {"id":"network-check","title":"自由标题","detail":"合成详情不可见","severity":"error"}],
      "steps":[{"tool":"run_network_check","label":"入口","ok":false,"mutated":false,"durationMs":100},
        {"tool":"diagnose_all","label":"汇总","ok":true,"mutated":false,"durationMs":103}],
      "inspection":{"version":1,"sampledAt":"2026-12-29T00:00:05.100Z","inspected":2,"pending":1,"unknown":1,
        "all":receipt(core,false).await,"unresolved":receipt(core,true).await}})
}

#[tokio::test]
async fn file_and_other_gateway_receipts_use_the_real_renderer_in_both_views() {
    for (file, interrupted) in [(true, false), (true, true), (false, false), (false, true)] {
        let mut t = Check::open().await;
        let mut row = super::usage_log::sample("non-model-gateway");
        row["inference"] = json!(false);
        row["statusCode"] = json!(502);
        row["failureStage"] = json!("connect_failed");
        row["outcome"] = json!(if interrupted { "truncated" } else { "failed" });
        if file {
            row["model"] = json!("files:content");
            row["fileAction"] = json!("content");
        }
        let result = if interrupted {
            "502 流中断 网关或响应异常"
        } else {
            "502 失败 网关或响应异常"
        };
        let channel = if file {
            "Codex（文件）"
        } else {
            "Codex（非模型或未识别）"
        };
        // 待核实子集只有 429。不能把全表中其他记录的 502 或重试链当成本行结果。
        let mut prior = super::usage_log::sample("only-retry");
        prior["outcome"] = json!("failed");
        prior["statusCode"] = json!(429);
        prior["retryEvents"] = json!([{"status":502,"reason":"retry"}]);
        prior["latencyMs"] = json!(502);
        let mut data = sample(&t).await;
        data["inspection"] = crate::diagnostics::inspection_report(
            &[row.clone(), prior],
            &[1],
            0,
            chrono::Utc::now(),
        );
        assert!(s(&data["inspection"]["all"], "report").contains(result));
        assert!(!s(&data["inspection"]["unresolved"], "report").contains("发送次数按尝试计"));
        t.inspect(data.clone());
        for (open, key, confirm) in [
            (ALL, "all", "复制本次全部 2 条"),
            (PENDING, "unresolved", "复制待核实 1 条"),
        ] {
            t.click(open);
            t.click("查看复制原文");
            let raw = s(&data["inspection"][key], "report");
            assert!(t.text().contains(raw));
            t.silent();
            t.click(confirm);
            assert!(t.copies.len() == 1 && t.copies[0].as_bytes() == raw.as_bytes());
            t.copies.clear();
        }
        let core = t.w.state.core.clone();
        core.db.add_log(&row, None).unwrap();
        let job = t.global();
        let receipt = core
            .call(&job.method, &job.path, job.params.clone())
            .await
            .unwrap();
        let body = receipt.as_str().unwrap();
        assert!(
            body.contains(channel) && body.contains(result) && !body.contains("未建立上游连接")
        );
        t.reply(&job, Ok(receipt.clone()));
        assert!(t.text().contains("易读预览"));
        t.click("查看复制原文");
        assert!(t.text().contains(body));
        t.silent();
        t.click("复制最近 1 条及网络状态");
        assert!(t.copies.len() == 1 && t.copies[0].as_bytes() == body.as_bytes());
        t.close().await;
    }
}

#[tokio::test]
async fn inspection_notes_use_only_their_own_receipt_and_copy_original_bytes() {
    const NOTE: &str =
        "所有时间为 UTC。代号只在本报告内有效。未包含账号、地址、密钥、对话正文及原始错误文本。";
    const EXTRA: &str =
        "发送次数按尝试计，不代表送达或扣费。502 描述末次尝试，首字耗时可能来自此前的尝试。";
    let mut t = Check::open().await;
    for extended in [false, true] {
        let mut value = sample(&t).await;
        for key in ["all", "unresolved"] {
            let body = s(&value["inspection"][key], "report")
                .replace("200 流中断", "502 失败 网关或响应异常");
            assert!(body.contains("502 失败 网关或响应异常"));
            let note = if extended {
                format!("{NOTE}{EXTRA}")
            } else {
                NOTE.to_owned()
            };
            value["inspection"][key]["report"] = json!(body.replace(NOTE, &note));
        }
        t.inspect(value.clone());
        for (open, key, confirm) in [
            (ALL, "all", "复制本次全部 2 条"),
            (PENDING, "unresolved", "复制待核实 1 条"),
        ] {
            t.click(open);
            assert!(t.text().contains("易读预览"));
            t.click("查看复制原文");
            let raw = s(&value["inspection"][key], "report");
            assert!(t.text().contains(raw));
            t.silent();
            t.click(confirm);
            assert!(t.copies.len() == 1 && t.copies[0].as_bytes() == raw.as_bytes());
            t.copies.clear();
        }
    }
    for key in ["all", "unresolved"] {
        let mut invalid = sample(&t).await;
        let raw = s(&invalid["inspection"][key], "report").replace(NOTE, &format!("{NOTE}{EXTRA}"));
        invalid["inspection"][key]["report"] = json!(raw);
        t.inspect(invalid);
        let text = t.text();
        assert!(!text.contains(ALL) && !text.contains(PENDING));
        t.silent();
    }
    t.close().await;
}

#[tokio::test]
async fn two_receipts_are_bound_to_one_check_and_never_search_live_rows() {
    let mut t = Check::open().await;
    t.click(DIAG);
    t.click("取消");
    t.silent();
    let body = sample(&t).await;
    t.inspect(body.clone());
    let text = t.text();
    for label in [
        "异常 1 项",
        "提醒 1 项",
        "检查步骤 1/2 完成",
        "待核实 1 条",
        "证据不足 1 条",
        "2026-12-29 00:00:05 UTC",
    ] {
        assert!(text.contains(label), "缺少摘要：{label}");
    }
    assert!(!text.contains("自由标题") && !text.contains("合成详情") && !text.contains("不得复述"));
    t.w.state.put("logs", json!({"items":[],"total":0}));
    t.click("有失败请求待核实");
    assert!(t.text().contains("查看复制原文"));
    t.click("取消");
    t.silent();
    for (open, key, submit) in [
        (PENDING, "unresolved", "复制待核实 1 条"),
        (ALL, "all", "复制本次全部 2 条"),
    ] {
        t.click(open);
        t.click("查看复制原文");
        t.silent();
        t.click(submit);
        assert!(
            t.copies.len() == 1
                && t.copies[0] == body["inspection"][key]["report"].as_str().unwrap()
        );
        t.copies.clear();
        t.silent();
    }
    t.close().await;
}

#[tokio::test]
async fn global_requires_a_separate_choice_and_a_current_explicit_copy() {
    let mut t = Check::open().await;
    let core = t.w.state.core.clone();
    let read = || core.call("GET", "/api/desktop/report", json!({}));
    let empty = t.global();
    t.reply(&empty, read().await);
    assert!(t.text().contains("最近记录为 0 条"));
    t.click("复制最近记录");
    t.silent();
    t.click("取消");
    core.db.add_log(&json!({"id":"synthetic","statusCode":502,"model":"不该回显","error":"私密别名","outcome":"failed","latencyMs":128}),None).unwrap();
    let body = read().await.unwrap();
    let original = body.as_str().unwrap();
    assert!(!original.contains("私密别名") && original.contains("502 失败"));
    let old = t.global();
    t.click("取消");
    let live = t.global();
    t.reply(&old, Ok(body.clone()));
    assert!(t.w.state.busy(crate::ui::log_report::inspection::GLOBAL));
    t.reply(&live, Ok(body.clone()));
    assert!(t.text().contains("最近记录（最多 100 条）与已有网络状态"));
    assert!(
        t.w.state
            .data(crate::ui::log_report::inspection::GLOBAL)
            .is_null()
    );
    t.click("复制最近 1 条及网络状态");
    assert!(t.copies.len() == 1 && t.copies[0] == original);
    t.copies.clear();
    let wrong = t.global();
    t.reply(
        &wrong,
        Ok(json!(
            original.replace("502 失败", "插入外链 https://example.invalid")
        )),
    );
    assert!(t.text().contains("返回的报告与预览范围不符"));
    t.click("复制最近记录");
    t.silent();
    t.click("取消");
    t.close().await;
}

#[tokio::test]
async fn only_an_exact_missing_route_offers_the_separately_confirmed_legacy_check() {
    let mut t = Check::open().await;
    for err in [
        crate::Error::missing("其他资源不存在。"),
        crate::Error::new(404, "DOWNSTREAM", "接口不存在或方法不匹配。"),
        crate::Error::new(504, "NOT_FOUND", "接口不存在或方法不匹配。"),
        crate::Error::new(499, "CANCELLED", "已取消。"),
    ] {
        let job = t.action(DIAG);
        t.reply(&job, Err(err));
        assert!(!t.text().contains(OLD));
        t.silent();
    }
    let job = t.action(DIAG);
    t.reply(&job, Err(crate::Error::missing("接口不存在或方法不匹配。")));
    t.click(OLD);
    t.click("取消");
    t.silent();
    let fallback = t.action(OLD);
    assert!(fallback.path == LEGACY && fallback.params == json!({"action":"diagnose_all"}));
    let mut v = sample(&t).await;
    v.as_object_mut().unwrap().remove("inspection");
    t.reply(&fallback, Ok(v));
    assert!(t.text().contains("旧版体检未提供") && !t.text().contains(ALL));
    t.close().await;
}

#[tokio::test]
async fn invalid_metadata_and_wrong_receipt_never_widen_or_retry() {
    let mut t = Check::open().await;
    let good = sample(&t).await;
    for pos in 0..9 {
        let mut v = good.clone();
        let x = &mut v["inspection"];
        match pos {
            0 => x["pending"] = json!(0),
            1 => x["all"]["matched"] = json!(3),
            2 => x["unresolved"]["scope"] = json!("inspection"),
            3 => x["sampledAt"] = json!("2026-12-29T00:00:06Z"),
            4 => x["unknown"] = json!(2),
            5 => x["all"]["report"] = json!(s(&x["all"], "report").replace("222 /", "888 /")),
            6 => {
                x["unresolved"]["report"] =
                    json!(s(&x["unresolved"], "report").replace("流中断", "完成"))
            }
            7 => {
                v.as_object_mut().unwrap().remove("inspection");
            }
            _ => v["action"] = json!("restart_proxy"),
        }
        t.inspect(v);
        let text = t.text();
        assert!(!text.contains(PENDING) && !text.contains(ALL) && !text.contains(OLD));
        t.silent();
    }
    let mut unavailable = good;
    unavailable["inspection"] = Value::Null;
    unavailable["findings"][0]["id"] = json!("recent-proxy-unavailable");
    t.inspect(unavailable);
    assert!(t.text().contains("本次日志不可用") && !t.text().contains("检查 0 条"));
    t.close().await;
}

#[tokio::test]
async fn diagnostics_and_previews_cannot_cross_windows_accounts_or_cleanup() {
    let mut t = Check::open().await;
    let value = sample(&t).await;
    let old = t.action(DIAG);
    t.w.state.goto(Page::Providers);
    t.reply(&old, Ok(value.clone()));
    t.w.state.goto(Page::Assistant);
    assert!(!t.text().contains(PENDING));
    let current = t.action(DIAG);
    t.reply(&old, Ok(value.clone()));
    assert!(t.w.state.busy(assistant::RESCUE));
    t.reply(&current, Ok(value.clone()));
    t.click(ALL);
    assert!(t.w.state.proxy.report.is_some());
    t.w.state.goto(Page::Providers);
    t.idle();
    t.silent();
    assert!(t.w.state.proxy.report.is_none());
    t.w.state.goto(Page::Assistant);
    t.click(PENDING);
    t.w.state
        .put("auth", json!({"authenticated":true,"account":{"id":70}}));
    assert!(!t.text().contains(PENDING) && t.w.state.proxy.report.is_none());
    t.click("离线救急");
    t.inspect(value.clone());
    t.click(PENDING);
    t.w.state.hidden = true;
    t.idle();
    t.w.state.hidden = false;
    assert!(!t.text().contains(PENDING) && t.w.state.proxy.report.is_none());
    t.silent();
    t.close().await;
}

#[tokio::test]
async fn successful_repairs_and_single_probes_keep_the_prior_review_without_model_claims() {
    let mut t = Check::open().await;
    let value = sample(&t).await;
    t.inspect(value);
    for (label, action, message) in [
        ("双路测网与 DNS 检查", "run_network_check", "未验证模型回复"),
        ("重启本地代理", "restart_proxy", "模型回复仍待新请求验证"),
    ] {
        t.click(label);
        t.click("取消");
        t.silent();
        let job = t.action(label);
        assert!(job.path == LEGACY && job.params == json!({"action":action}));
        t.reply(&job,Ok(json!({"action":action,"summary":"模拟自由文本","ok":true,"changed":action=="restart_proxy","steps":[],"findings":[],"refreshTopics":[]})));
        let text = t.text();
        assert!(text.contains(message) && text.contains(PENDING) && !text.contains("模拟自由文本"));
    }
    t.silent();
    t.close().await;
}

#[tokio::test]
async fn copy_one_then_immediately_confirm_two_global_rows_is_two_exact_commands() {
    let mut t = Check::open().await;
    let mut value = sample(&t).await;
    let x = &mut value["inspection"];
    x["inspected"] = json!(1);
    x["unknown"] = json!(0);
    x["all"] = x["unresolved"].clone();
    x["all"]["scope"] = json!("inspection");
    x["all"]["report"] = json!(
        x["all"]["report"]
            .as_str()
            .unwrap()
            .replace("待核实失败", "本次体检")
    );
    let core = t.w.state.core.clone();
    core.db.add_log(&json!({"id":"sample-1","appType":"codex","model":"隐藏模型","createdAt":"2026-12-29T00:00:00Z",
        "statusCode":200,"streamInterrupted":true,"latencyMs":222,"outcome":"interrupted","attempts":1}),None).unwrap();
    let action = t.action(DIAG);
    core.db.add_log(&json!({"id":"sample-2","statusCode":502,"outcome":"failed","attempts":1,"latencyMs":102}),None).unwrap();
    t.reply(&action, Ok(value.clone()));
    let global = core
        .call("GET", "/api/desktop/report", json!({}))
        .await
        .unwrap();
    t.click(PENDING);
    t.silent();
    t.click("复制待核实 1 条");
    assert!(
        t.copies.len() == 1
            && t.copies[0]
                == value["inspection"]["unresolved"]["report"]
                    .as_str()
                    .unwrap()
    );
    assert_eq!(
        t.w.state.message.as_ref().map(|m| m.0.as_str()),
        Some("已复制待核实 1 条")
    );
    t.copies.clear();
    let job = t.global();
    t.reply(&job, Ok(global.clone()));
    assert!(
        t.w.state.message.is_none(),
        "旧成功提示应撤下，而不是仅被弹窗暂时遮住"
    );
    assert!(!t.text().contains("已复制待核实"));
    t.click("复制最近 2 条及网络状态");
    assert!(
        t.copies.len() == 1 && t.copies[0] == global.as_str().unwrap(),
        "确认后应只出现全局两条的完整原文"
    );
    t.close().await;
}

#[tokio::test]
async fn cancelling_three_after_global_39_retires_only_the_previous_copy_notice() {
    let mut t = Check::open().await;
    let mut value = sample(&t).await;
    let x = &mut value["inspection"];
    let one = x["unresolved"]["report"].as_str().unwrap();
    let line = one.lines().last().unwrap();
    let text = format!(
        "{}{}\n{}\n",
        one.replace("命中 1 条，实际收录 1 条", "命中 3 条，实际收录 3 条"),
        line,
        line
    );
    x["pending"] = json!(3);
    x["inspected"] = json!(3);
    x["unknown"] = json!(0);
    for (key, scope, title) in [
        ("all", "inspection", "本次体检"),
        ("unresolved", "unresolved", "待核实失败"),
    ] {
        x[key] = json!({"version":1,"scope":scope,"matched":3,"included":3,"report":text.replace("待核实失败",title)});
    }
    for i in 0..39 {
        t.w.state
            .core
            .db
            .add_log(
                &json!({"id":format!("mock-{i}"),"statusCode":200,"outcome":"completed"}),
                None,
            )
            .unwrap();
    }
    let global =
        t.w.state
            .core
            .call("GET", "/api/desktop/report", json!({}))
            .await
            .unwrap();
    t.inspect(value.clone());
    let first = t.global();
    t.reply(&first, Ok(global.clone()));
    t.click("复制最近 39 条及网络状态");
    assert!(t.copies.len() == 1 && t.copies[0] == global.as_str().unwrap());
    assert!(t.text().contains("已复制最近 39 条和网络状态"));
    t.copies.clear();
    t.click("查看待核实 3 条");
    t.click("取消");
    t.silent();
    assert!(t.w.state.message.is_none() && !t.text().contains("已复制"));
    t.click("查看待核实 3 条");
    t.click("复制待核实 3 条");
    assert!(
        t.copies.len() == 1
            && t.copies[0]
                == value["inspection"]["unresolved"]["report"]
                    .as_str()
                    .unwrap()
    );
    assert!(t.text().contains("已复制待核实 3 条"));
    t.copies.clear();
    t.w.state.warn("合成无关操作失败");
    t.click("查看待核实 3 条");
    t.click("取消");
    t.silent();
    assert!(t.text().contains("合成无关操作失败"));
    t.close().await;
}

// 旧的全局正文包含网络段和表后建议，不能按报告最后 N 行定位请求。
#[tokio::test]
async fn global_readable_switches_on_the_same_request_and_copies_only_the_receipt() {
    let mut t = Check::open().await;
    let core = t.w.state.core.clone();
    let mut rows = Vec::new();
    for n in (1..=27).rev() {
        let mut row = super::usage_log::sample(&format!("sample-{n}"));
        row["createdAt"] = json!(format!("2026-12-29T23:14:{n:02}Z"));
        if matches!(n, 11 | 17 | 25) {
            row["outcome"] = json!("failed");
            row["statusCode"] = json!(if n == 17 { 429 } else { 502 });
            row["attempts"] = json!(2);
            row["latencyMs"] = json!(840);
            if n != 25 {
                row["firstTokenMs"] = json!(88);
            }
            if n != 17 {
                row["failureStage"] = json!("before_headers");
            }
        }
        core.db.add_log(&row, None).unwrap();
        rows.push(row);
    }
    // 全局回执读取入库记录，另用入库前的有序快照核对整张九列表，不改写任一回执。
    rows.reverse();
    let job = t.global();
    let raw = core
        .call(&job.method, &job.path, job.params.clone())
        .await
        .unwrap();
    let recent = core
        .call(
            "GET",
            "/api/desktop/report/selection",
            json!({"scope":"recent","matched":27,"items":rows}),
        )
        .await
        .unwrap();
    let (_, table) = recent["report"]
        .as_str()
        .unwrap()
        .split_once("## 请求记录\n\n")
        .unwrap();
    let gateway = table
        .lines()
        .nth(2 + 10)
        .unwrap()
        .split(" | ")
        .nth(5)
        .unwrap();
    assert_eq!(table, global_requests(gateway));
    let body = raw.as_str().unwrap();
    let (_, records) = body.split_once("## 请求记录\n\n").unwrap();
    assert_eq!(records.split_once("\n## 排查建议\n\n").unwrap().0, table);
    check_global_window(&mut t, &job, body, gateway);
    println!("合成全局回执第 11、25 条结果格：{gateway}");
    t.close().await;
}

// 两种精确回执都走同一套窗口操作。阶段证据的生成另由内核 report_tests 逐格核对。
fn global_requests(gateway: &str) -> String {
    let mut table = String::from(
        "| 时间 | 客户端与通道 | 会话 / 模型 | 连接 | 档位 | 结果 | 发送次数 | 重试与回退 | 总耗时 / 首字（ms） |\n\
         | --- | --- | --- | --- | --- | --- | ---: | --- | ---: |\n",
    );
    for n in 1..=27 {
        let (result, attempts, timing) = match n {
            11 => (gateway, 2, "840 / 88"),
            17 => ("429 失败 限流", 2, "840 / 88"),
            25 => (gateway, 2, "840 / —"),
            _ => ("200 完成", 1, "87 / —"),
        };
        table.push_str(&format!(
            "| 2026-12-29 23:14:{n:02} | Codex P1 — | C1 / M1 | HTTP → HTTP | 未记录 | {result} | {attempts} | — | {timing} |\n"
        ));
    }
    table
}

async fn fixed_global_window(gateway: &str) {
    let mut t = Check::open().await;
    let job = t.global();
    let table = global_requests(gateway);
    let body = format!(
        "# Phuket Switch 故障报告\n\n生成于 2026-12-30 00:00:05 UTC，版本 {VERSION}\n\n\
         仅含本机最近的请求概要，所有时间为 UTC。代号只在本报告内有效。未包含账号、地址、密钥、对话正文及原始错误文本。\n\n\
         ## 本地代理\n\n未取得代理状态\n\n\
         共 27 条。模型请求：成功 24，异常或未完成 3，取消 0，未发送 0；非模型或未识别 0 条。\n\n\
         ## 最近网络检测\n\n尚未取得网络检测结果。\n\n\
         入口可达不代表模型推理成功。导出期间没有执行新测试。\n\n\
         ## 请求记录\n\n{table}\n## 排查建议\n\n\
         - 等待限流窗口结束，检查并发请求。\n\
         - 对照通道健康度与网络检测，确认失败集中在哪个分组或连接方式。\n"
    );
    check_global_window(&mut t, &job, &body, gateway);
    let extended=body.replace("原始错误文本。","原始错误文本。发送次数按尝试计，不代表送达或扣费。502 描述末次尝试，首字耗时可能来自此前的尝试。");
    t.copies.clear();
    let job = t.global();
    check_global_window(&mut t, &job, &extended, gateway);
    t.close().await;
}

#[tokio::test]
async fn global_readable_keeps_the_legacy_gateway_cell() {
    fixed_global_window("502 失败 网关或响应异常").await;
}

#[tokio::test]
async fn global_readable_keeps_the_before_headers_cell() {
    fixed_global_window("502 失败 未取到响应头，送达未知").await;
}

fn check_global_window(t: &mut Check, job: &Query, body: &str, gateway: &str) {
    if body.contains("末次尝试") {
        assert_eq!(body.matches("原始错误文本。发送次数按尝试计，不代表送达或扣费。502 描述末次尝试，首字耗时可能来自此前的尝试。").count(),1);
    }
    t.reply(job, Ok(json!(body)));
    t.w.size = vec2(720., 540.);
    for _ in 0..8 {
        t.idle();
    }
    let text = t.text();
    for word in [
        "最近记录（最多 100 条）与已有网络状态",
        "收录 27 条",
        "最近网络检测",
        "导出期间没有执行新测试",
        "模型请求：成功 24",
        "易读预览",
        "下一条异常",
        "看建议",
    ] {
        assert!(text.contains(word), "全局摘要或操作缺少：{word}");
    }
    assert!(!text.contains(body));
    t.click("下一条异常");
    let current = t.text();
    assert!(current.contains("第 11 / 27 条") && current.contains("840 / 88"));
    assert_eq!(current.lines().filter(|s| *s == gateway).count(), 1);
    assert_eq!(
        current
            .matches("502 仅指末次尝试，首字耗时可能来自此前的尝试。")
            .count(),
        1
    );
    t.click("查看复制原文");
    for _ in 0..8 {
        t.idle();
    }
    let frame = t.idle();
    assert!(
        frame.shapes.iter().any(|s| {
            let egui::Shape::Text(raw) = &s.shape else {
                return false;
            };
            raw.galley.text() == body
                && raw.galley.rows.iter().any(|line| {
                    let row = line.rect().translate(raw.pos.to_vec2());
                    line.text().contains("23:14:11")
                        && s.clip_rect.expand(1.).contains(row.center())
                })
        }),
        "全局原文中的同一请求须在视口内"
    );
    t.click("易读预览");
    assert!(t.text().contains("第 11 / 27 条"));
    t.click("下一条异常");
    let limited = t.text();
    assert!(limited.contains("第 17 / 27 条") && limited.contains("429 失败 限流"));
    assert!(!limited.contains("502 仅指末次尝试"));
    t.click("下一条异常");
    let last = t.text();
    assert!(last.contains("第 25 / 27 条") && last.contains("840 / —"));
    assert_eq!(last.lines().filter(|s| *s == gateway).count(), 1);
    assert_eq!(last.matches("502 仅指末次尝试。").count(), 1);
    t.click("看建议");
    assert!(t.text().contains("排查建议") && t.text().contains("等待限流窗口结束"));
    t.click("查看复制原文");
    assert!(t.text().contains(body));
    t.click("易读预览");
    assert!(t.text().contains("排查建议"));
    t.click("回顶部");
    assert!(t.text().contains("最近网络检测"));
    t.silent();
    t.click("复制最近 27 条及网络状态");
    assert!(t.copies.len() == 1 && t.copies[0].as_bytes() == body.as_bytes());
}

#[tokio::test]
async fn global_unknown_sections_never_fall_back_to_raw_or_cross_cancel() {
    let mut t = Check::open().await;
    let core = t.w.state.core.clone();
    core.db
        .add_log(&super::usage_log::sample("only"), None)
        .unwrap();
    let reply = core
        .call("GET", "/api/desktop/report", json!({}))
        .await
        .unwrap();
    let body = reply.as_str().unwrap();
    for bad in [
        body.replace("版本 ", "版本 未知"),
        body.replace("## 最近网络检测", "## 未知章节"),
        body.replace("总耗时 / 首字", "错误列"),
        format!("{body}追加信息\n"),
    ] {
        let job = t.global();
        t.reply(&job, Ok(json!(bad)));
        let screen = t.text();
        assert!(
            screen.contains("范围不符或无效")
                && !screen.contains("查看复制原文")
                && !screen.contains("追加信息")
        );
        t.click("复制最近记录");
        t.silent();
        t.click("取消");
    }
    let job = t.global();
    t.reply(&job, Ok(reply.clone()));
    t.click("查看复制原文");
    assert!(t.text().contains(body));
    t.click("取消");
    t.silent();
    let fresh = t.global();
    t.reply(&fresh, Ok(reply.clone()));
    assert!(!t.text().contains(body) && t.text().contains("最近网络检测"));
    t.w.state
        .put("auth", json!({"authenticated":true,"account":{"id":26}}));
    t.idle();
    t.silent();
    assert!(t.w.state.proxy.report.is_none());
    t.close().await;
}

#[tokio::test]
async fn global_cached_network_anchor_survives_repeated_switches() {
    let mut t = Check::open().await;
    let core = t.w.state.core.clone();
    for i in 0..12 {
        core.db
            .add_log(&super::usage_log::sample(&format!("local-{i}")), None)
            .unwrap();
    }
    // 只给已生成的本机正文补上固定的缓存段，不调用检测动作。
    let receipt = core
        .call("GET", "/api/desktop/report", json!({}))
        .await
        .unwrap();
    let net = "选路模式 自动择优，当前出口 已有代理。应用直连可能仍经过系统隧道。\n\n完成时间 2026-12-30 01:23:45，DNS 虚拟地址，存在隧道迹象\n\n- 应用直连未通过，状态 502，耗时 305 ms\n  - API 1 新连接，状态 502，建连 111，TLS 171，等待 432 ms，失败阶段 等待响应\n- 已有代理未测或未配置\n- 物理网卡已缓存 腾讯 DNSPod 的入口 1，首次响应合计 155 ms。\n  - 腾讯 DNSPod · 解析 22 ms · 入口 1 · IPv6 · API 133 ms · 合计 155 ms · 6 跳 · 已选";
    // 未测时内核也可能提供仅有选路状态的快照，不能假定该段只有“尚未取得”一句。
    let raw = receipt.as_str().unwrap();
    let (_, rest) = raw.split_once("## 最近网络检测\n\n").unwrap();
    let (old, _) = rest.split_once("\n\n入口可达不代表模型推理成功。").unwrap();
    let body = raw.replacen(old, net, 1);
    assert!(body.contains(net));
    let job = t.global();
    t.reply(&job, Ok(json!(body)));
    t.w.size = vec2(720., 540.);
    let settle = |t: &mut Check| {
        for _ in 0..14 {
            t.idle();
        }
        t.idle()
    };
    let anchor = |frame: &egui::FullOutput| {
        frame
            .shapes
            .iter()
            .find_map(|s| {
                let egui::Shape::Text(text) = &s.shape else {
                    return None;
                };
                (text.galley.text().contains("应用直连未通过") && text.galley.text().len() < 160)
                    .then(|| text.visual_bounding_rect().top() - s.clip_rect.top())
            })
            .expect("缺少已核对的直连摘要")
    };
    let y = anchor(&settle(&mut t));
    t.frame(vec![
        Event::PointerMoved(pos2(350., 270.)),
        Event::MouseWheel {
            unit: egui::MouseWheelUnit::Point,
            delta: vec2(0., -y),
            modifiers: Modifiers::NONE,
        },
    ]);
    let before = anchor(&settle(&mut t));
    for _ in 0..3 {
        t.click("查看复制原文");
        assert!(texts(&settle(&mut t)).iter().any(|(s, _)| s == &body));
        t.click("易读预览");
        let after = anchor(&settle(&mut t));
        assert!(
            (after - before).abs() < 5.,
            "切换后网络段位置漂移：{before} → {after}"
        );
    }
    let text = t.text();
    assert!(text.contains("6 跳 · 已选") && text.contains("失败阶段 等待响应"));
    assert!(
        !text.contains("下一条异常"),
        "网络状态码不能作为请求异常跳转"
    );
    t.click("取消");
    t.silent();
    t.close().await;
}
