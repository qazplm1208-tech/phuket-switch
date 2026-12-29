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
