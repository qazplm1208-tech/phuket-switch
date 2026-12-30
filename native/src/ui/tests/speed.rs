//! 使用隔离窗口和内存收据验证测速，不经过真实供应商。
use super::*;

const START: &str = "开始对比（标准 vs Fast）";
const KEY: &str = lab::speed::KEY;

struct Check {
    w: Window,
    calls: mpsc::Receiver<Query>,
}
impl Check {
    async fn new() -> Self {
        let mut w = super::usage_log::small_window().await;
        if std::env::var("PHUKET_QA_GLASS").as_deref() == Ok("dragon") {
            assert!(
                glass::skin(&w.state.ctx).is_some(),
                "未实际切换到白龙磨砂预览"
            );
        }
        let (tx, calls) = mpsc::channel();
        w.state.lab.speed_requests = Some(tx);
        w.state.go_tab(Page::Lab, 1);
        w.idle();
        Self { w, calls }
    }
    fn visible(&mut self) -> String {
        let viewport = Rect::from_min_size(Pos2::ZERO, self.w.size);
        texts(&self.w.idle())
            .into_iter()
            .filter(|(_, r)| viewport.contains_rect(*r))
            .map(|(name, _)| name)
            .collect::<Vec<_>>()
            .join("\n")
    }
    fn idle_calls(&self) {
        assert!(
            self.calls.try_recv().is_err(),
            "未确认不得提交，切换收据不得重测"
        );
    }
    // 走原生认证回执分发，失效的分组只补空白演示数据，避免演示目录重置测试身份。
    fn auth_reply(&mut self, auth: Value) {
        self.w
            .state
            .tx
            .send(Reply {
                key: "auth".into(),
                path: "/api/phuket/status".into(),
                generation: self.w.state.cache["auth"].generation,
                done: Ok(auth),
                success: String::new(),
                refresh: vec![],
            })
            .unwrap();
        self.w.state.drain();
        self.w.state.put("groups", json!({"groups":[]}));
        self.idle_calls();
    }
    fn confirm(&mut self) -> Query {
        self.w.press_text(START);
        self.idle_calls();
        self.w.press_text("确认");
        let call = self.calls.try_recv().expect("确认后仅派发一次");
        assert_eq!(call.path, "/api/lab/speed-compare");
        assert_eq!(call.method, "POST");
        assert!(call.params.get("fastConfig").is_none());
        assert!(self.w.state.busy(KEY));
        self.idle_calls();
        call
    }
    fn deliver(&mut self, job: &Query, done: crate::Result<Value>) {
        self.w
            .state
            .tx
            .send(Reply {
                key: job.key.clone(),
                generation: job.generation,
                path: job.path.clone(),
                done: lab::speed::metrics_only(done),
                success: job.success.clone(),
                refresh: Vec::new(),
            })
            .unwrap();
        self.w.idle();
        assert!(self.w.state.data(KEY).is_null(), "普通缓存不能保存原始回执");
        self.idle_calls();
    }
}

fn sample(job: &Query) -> Value {
    let model = &job.params["model"];
    let mut rows = vec![];
    for run in 1..=job.params["runs"].as_u64().unwrap() {
        for fast in [false, true] {
            let tier = if fast { "priority" } else { "default" };
            rows.push(json!({"run":run,"mode":if fast{"fast"}else{"standard"},
                "model":model,"effectiveModel":model,"reportedModel":model,
                "serviceTier":tier,"actualServiceTier":tier,"statusCode":200,"ok":true,"attempts":1,
                "inputTokens":2000,"cachedTokens":0,"outputTokens":180,
                "firstTokenMs":if fast{150}else{300},"latencyMs":if fast{1200}else{2400},
                "previewText":"不显示的合成回复"}));
        }
    }
    json!({"providerId":job.params["providerId"],"model":model,"finishedAt":"2026-12-29T00:00:00Z",
        "attempts":rows.len(),"samples":rows,"speedup":88.8})
}

#[tokio::test]
async fn compare_requires_confirmation_and_keeps_two_measured_models_not_the_editors_choice() {
    let mut t = Check::new().await;
    t.w.press_text(START);
    t.w.press_text("取消");
    t.w.press_text(START);
    t.w.key(Key::Escape, Modifiers::NONE);
    t.idle_calls();
    let first = t.confirm();
    assert_eq!(first.params["model"], "gpt-6.3-astra");
    t.deliver(&first, Ok(sample(&first)));
    let text = t.visible();
    assert!(text.contains("300 ms") && text.contains("150 ms") && text.contains("2.00×"));
    assert!(!text.contains("88.8") && !text.contains("合成回复"));
    t.w.press_text("gpt-6.3-astra");
    t.w.press_text("gpt-6.2-astra");
    assert!(t.visible().contains("参数已改"));
    let second = t.confirm();
    assert_eq!(second.params["model"], "gpt-6.2-astra");
    let mut data = sample(&second);
    data["samples"][1]["firstTokenMs"] = json!(612);
    t.deliver(&second, Ok(data));
    assert!(t.visible().contains("612 ms"));
    t.w.press_text("gpt-6.2-astra");
    t.w.press_text("gpt-6.3-astra");
    let old = t.visible();
    assert!(old.contains("150 ms") && !old.contains("612 ms") && !old.contains("参数已改"));
    t.w.press_text("最新");
    assert!(t.visible().contains("612 ms") && t.visible().contains("参数已改"));
    t.w.press_text("上一份");
    t.w.press_text("1");
    t.w.press_text("3");
    let old = t.visible();
    assert!(old.contains("参数已改") && old.contains("1/1") && old.contains("基础 6 次"));
    let third = t.confirm();
    let mut data = sample(&third);
    for i in [3, 5] {
        let r = &mut data["samples"][i];
        r["statusCode"] = json!(429);
        r["ok"] = json!(false);
        r["error"] = json!("合成隐私错误不回显");
    }
    data["samples"][5]["attempts"] = json!(2);
    data["samples"][5]["fallbackStatus"] = json!(503);
    data["attempts"] = json!(7);
    data["samples"].as_array_mut().unwrap().reverse();
    t.deliver(&third, Ok(data));
    let text = t.visible();
    for expected in [
        "同轮成功 1/3",
        "实际 7 次",
        "回退 1 次",
        "503",
        "429 限流",
        "3/3",
        "1/3",
    ] {
        assert!(text.contains(expected), "首屏未读到 {expected}");
    }
    assert!(!text.contains("参数已改") && !text.contains("隐私错误"));
    t.w.press_text("第 1 轮");
    t.w.press_text("第 3 轮");
    assert!(t.visible().contains("本轮未同时成功"));
    t.w.press_text("上一份");
    assert!(
        t.visible().contains("612 ms"),
        "第三种计划应保留 B 并替换较早的一轮 A"
    );
    t.w.press_text("清空两份");
    assert!(t.visible().contains("612 ms") && t.visible().contains("确认清空两份"));
    t.w.press_text("取消");
    assert!(t.visible().contains("612 ms") && t.visible().contains("最新"));
    t.w.press_text("清空两份");
    t.w.press_text("确认清空两份");
    assert!(t.visible().contains("尚未开始测试") && !t.visible().contains("上一份"));
    t.idle_calls();
    t.w.state.core.close().await;
}

#[tokio::test]
async fn refused_receipt_stays_bound_to_last_submission_until_a_new_dispatch() {
    let mut t = Check::new().await;
    let reject = |job: &Query| {
        let mut reply = sample(job);
        reply["model"] = json!("qa-foreign-unchecked");
        reply
    };
    let job = t.confirm();
    t.deliver(&job, Ok(reject(&job)));
    let previous = |t: &mut Check| {
        let text = t.visible();
        assert!(text.contains("上次提交未收录：基础型号不符。"));
        assert!(text.contains("本机预期基础型号：gpt-6.3-astra"));
        assert!(!text.contains("本机预期基础型号：gpt-6.2-astra"));
        for hidden in [
            "本次基础型号",
            "qa-foreign-unchecked",
            "历史结果",
            "请求明细",
            "上一份",
            "耗时比",
        ] {
            assert!(!text.contains(hidden), "拒收信息不能变成新计划或有效历史");
        }
        t.idle_calls();
    };
    previous(&mut t);
    let mut cfg = crate::db::fast_defaults();
    cfg["strategy"] = json!("hybrid");
    cfg["fastModelMap"] = json!({"gpt-6.2-astra":"gpt-6.3-astra"});
    t.w.state.put("fast", cfg);
    previous(&mut t);
    t.w.press_text("gpt-6.3-astra");
    t.w.press_text("gpt-6.2-astra");
    previous(&mut t);
    for esc in [true, false] {
        t.w.press_text(START);
        let modal = t.w.state.modal.as_ref().unwrap();
        assert_eq!(modal.query.params["model"], "gpt-6.2-astra");
        assert!(modal.body.contains("gpt-6.2-astra"));
        t.idle_calls();
        if esc {
            t.w.key(Key::Escape, Modifiers::NONE);
        } else {
            t.w.press_text("取消");
        }
        assert!(t.w.state.modal.is_none());
        previous(&mut t);
    }
    let next = t.confirm();
    assert_eq!(next.params["model"], "gpt-6.2-astra");
    assert!(!t.visible().contains("上次提交未收录"));
    t.deliver(&next, Ok(reject(&next)));
    let text = t.visible();
    assert!(text.contains("上次提交未收录") && text.contains("本机预期基础型号：gpt-6.2-astra"));
    assert!(!text.contains("本机预期基础型号：gpt-6.3-astra") && !text.contains("上一份"));
    t.idle_calls();
    t.w.state.core.close().await;
}

#[tokio::test]
async fn rejected_speed_advice_points_to_the_submitted_provider_after_switch_and_cancel() {
    let mut t = Check::new().await;
    let job = t.confirm();
    assert_eq!(job.params["providerId"], "demo1");
    let mut wrong = sample(&job);
    wrong["model"] = json!("qa-foreign-unchecked");
    t.deliver(&job, Ok(wrong));
    t.w.press_text("Only Astra");
    t.w.press_text("Pro 500");
    for action in ["切换后", "退出键", "取消"] {
        if action != "切换后" {
            t.w.press_text(START);
            assert!(t.w.state.modal.is_some());
            t.idle_calls();
            if action == "退出键" {
                t.w.key(Key::Escape, Modifiers::NONE);
            } else {
                t.w.press_text("取消");
            }
        }
        let text = t.visible();
        assert!(
            t.w.state.modal.is_none() && text.contains("Pro 500") && text.contains("gpt-6.2-sol")
        );
        assert!(text.contains("提交时本机预期基础型号：gpt-6.3-astra"));
        assert!(text.contains("请核对上次提交所用供应商的 Fast 型号映射。"));
        assert!(!text.contains("该供应商") && !text.contains("qa-foreign-unchecked"));
        t.idle_calls();
    }
    t.w.press_text("关闭提示");
    assert!(!t.visible().contains("上次提交"));
    t.idle_calls();
    t.w.state.core.close().await;
}

#[tokio::test]
async fn each_mismatched_lane_has_one_check_and_never_displays_an_untrusted_model() {
    let mut t = Check::new().await;
    for (lanes, reason, advice) in [
        ([true, false], "标准档发出型号不符", "标准档对应的基础型号"),
        (
            [false, true],
            "Fast 发出型号不符",
            "Fast 型号映射和回退设置",
        ),
        (
            [true, true],
            "两档发出型号均不符",
            "基础型号和 Fast 型号映射",
        ),
    ] {
        let job = t.confirm();
        let mut data = sample(&job);
        for (i, bad) in lanes.into_iter().enumerate() {
            if bad {
                data["samples"][i]["effectiveModel"] = json!("qa-untrusted-target");
                data["samples"][i]["reportedModel"] = json!("qa-untrusted-label");
            }
        }
        t.deliver(&job, Ok(data));
        let text = t.visible();
        assert!(text.contains(&format!("上次提交未收录：{reason}。")) && text.contains(advice));
        assert_eq!(text.matches("请核对").count(), 1);
        assert!(text.contains("请核对上次提交所用供应商"));
        for wrong in [
            "qa-untrusted",
            "本机预期基础型号",
            "历史结果",
            "请求明细",
            "上一份",
            "耗时比",
        ] {
            assert!(
                !text.contains(wrong),
                "不能回显错单、生成历史或补造型号证据"
            );
        }
        t.idle_calls();
    }
    t.w.press_text("关闭提示");
    assert!(!t.visible().contains("上次提交"));
    t.w.state.core.close().await;
}

#[tokio::test]
async fn changed_prompt_and_policy_neither_resubmit_nor_silently_change_a_confirmation() {
    let mut t = Check::new().await;
    let first = t.confirm();
    t.deliver(&first, Ok(sample(&first)));
    let editor = texts(&t.w.idle())
        .into_iter()
        .find(|(text, _)| text.contains("优化 HTTP"))
        .unwrap()
        .1;
    t.w.click(editor.left() + 5., editor.top() + 6.);
    t.w.run(vec![Event::Text("仅离线输入".into())]);
    assert!(t.visible().contains("参数已改"));
    t.w.press_text(START);
    let modal = t.w.state.modal.as_ref().unwrap();
    assert!(!modal.body.contains("仅离线输入"));
    assert!(!modal.body.contains("最多再发"));
    let mut policy = crate::db::fast_defaults();
    policy["strategy"] = json!("hybrid");
    policy["fastModelMap"]["gpt-6.3-astra"] = json!("gpt-6.3-astra-fast");
    t.w.state.put("fast", policy);
    t.w.press_text("确认");
    t.idle_calls();
    assert!(!t.w.state.busy(KEY));
    t.w.press_text(START);
    let body = &t.w.state.modal.as_ref().unwrap().body;
    assert!(
        body.contains("基础 2 次")
            && body.contains("最多再发 1 次")
            && body.contains("可能计费")
            && body.contains("最多另加 1 次")
            && body.contains("上限 3 次")
    );
    t.w.press_text("取消");
    t.w.state.go_tab(Page::Lab, 2);
    t.w.idle();
    t.w.state.go_tab(Page::Lab, 1);
    let text = t.visible();
    assert!(!text.contains("仅离线输入") && text.contains("参数已改") && text.contains("150 ms"));
    t.w.state.put("fast", crate::db::fast_defaults());
    assert!(!t.visible().contains("参数已改"));
    t.idle_calls();
    t.w.state.core.close().await;
}

#[tokio::test]
async fn attempts_do_not_create_billing_claims_failed_200_and_legacy_are_not_hits() {
    let mut t = Check::new().await;
    let job = t.confirm();
    let mut v = sample(&job);
    v["attempts"] = json!(3);
    let fast = &mut v["samples"][1];
    fast["ok"] = json!(false);
    fast["attempts"] = json!(2);
    fast["fallbackStatus"] = json!(502);
    fast["cachedTokens"] = json!(1500);
    fast["cacheHitRatePct"] = json!(75.0);
    fast["error"] = json!("不展示的合成错误");
    t.deliver(&job, Ok(v));
    let text = t.visible();
    for s in ["实际 3 次", "回退 1 次", "502", "200 响应内失败", "0/1"] {
        assert!(text.contains(s), "没有显示：{s}");
    }
    assert!(!text.contains("75%") && !text.contains("合成错误") && !text.contains('×'));
    let old = t.confirm();
    let mut v = sample(&old);
    v.as_object_mut().unwrap().remove("attempts");
    for row in v["samples"].as_array_mut().unwrap() {
        for key in [
            "attempts",
            "inputTokens",
            "cachedTokens",
            "reportedModel",
            "actualServiceTier",
        ] {
            row.as_object_mut().unwrap().remove(key);
        }
        row["cacheHitRatePct"] = json!(100);
    }
    t.deliver(&old, Ok(v));
    let text = t.visible();
    assert!(
        text.contains("实际次数未记录") && text.contains("未上报") && text.contains("精度不足")
    );
    assert!(!text.contains("无回退") && !text.contains("耗时比"));
    t.w.state.core.close().await;
}

#[tokio::test]
async fn concurrent_or_late_receipts_cannot_reattach_after_hiding_or_switching_accounts() {
    let mut t = Check::new().await;
    let first = t.confirm();
    t.w.press_text(START);
    assert!(t.w.state.modal.is_none());
    t.w.state.hidden = true;
    t.w.idle();
    t.w.state.hidden = false;
    t.w.idle();
    assert!(t.w.state.busy(KEY));
    t.deliver(&first, Ok(sample(&first)));
    assert!(t.visible().contains("尚未开始测试"));
    let second = t.confirm();
    t.deliver(&first, Ok(sample(&first)));
    assert!(t.w.state.busy(KEY));
    t.deliver(&second, Ok(sample(&second)));
    assert!(t.visible().contains("150 ms"));
    let third = t.confirm();
    t.w.state
        .put("auth", json!({"authenticated":true,"account":{"id":45}}));
    t.deliver(&third, Ok(sample(&third)));
    assert!(t.visible().contains("尚未开始测试"));
    t.w.press_text(START);
    t.w.state
        .put("auth", json!({"authenticated":true,"account":{"id":46}}));
    t.w.idle();
    assert!(t.w.state.modal.is_none());
    t.idle_calls();
    t.w.state.core.close().await;
}

#[tokio::test]
async fn missing_or_invalid_receipt_never_turns_an_old_result_into_a_success() {
    let mut t = Check::new().await;
    let job = t.confirm();
    t.deliver(&job, Ok(sample(&job)));
    let wrong = t.confirm();
    let mut data = sample(&wrong);
    data["providerId"] = json!("demo2");
    t.deliver(&wrong, Ok(data));
    assert!(t.visible().contains("没有可核对") && !t.visible().contains("上一份"));
    let malformed = t.confirm();
    let mut data = sample(&malformed);
    data["samples"][1]["mode"] = json!("standard");
    t.deliver(&malformed, Ok(data));
    assert!(t.visible().contains("历史结果") && !t.visible().contains("上一份"));
    let unavailable = t.confirm();
    t.deliver(&unavailable, Err(crate::Error::bad("不应保留的错误正文")));
    let text = t.visible();
    assert!(
        text.contains("历史结果")
            && text.contains("上次提交未收录：没有可核对")
            && text.contains("上次提交所用的供应商配置")
            && !text.contains("错误正文")
    );
    t.w.state.core.close().await;
}

#[tokio::test]
async fn first_base_refusal_only_identifies_a_safe_local_model_from_the_submitted_plan() {
    let mut t = Check::new().await;
    let mut cfg = crate::db::fast_defaults();
    cfg["strategy"] = json!("hybrid");
    cfg["fastModelMap"] = json!({"gpt-6.2-astra":"gpt-6.3-astra"});
    t.w.state.put("fast", cfg);
    let job = t.confirm();
    let mut wrong = sample(&job);
    wrong["model"] = json!("qa-foreign-unchecked");
    wrong["samples"][0]["reportedModel"] = json!("qa-spoofed-alias");
    // 派发后再改策略；不能从新的编辑值或这次拒绝的回包推测旧单的基础名。
    t.w.state.put("fast", crate::db::fast_defaults());
    t.deliver(&job, Ok(wrong));
    let text = t.visible();
    for label in [
        "未收录",
        "本机预期基础型号：gpt-6.2-astra",
        "请核对上次提交所用供应商的 Fast 型号映射。",
    ] {
        assert!(text.contains(label), "缺少本机核对线索：{label}");
    }
    for private in [
        "qa-foreign-unchecked",
        "qa-spoofed-alias",
        "上一份",
        "请求明细",
        "上次结果",
        "历史结果",
        "耗时比",
    ] {
        assert!(
            !text.contains(private),
            "拒绝后不得回显未核实内容或虚构历史"
        );
    }
    // 同一型号只留在别的供应商目录中，也不借用它做当前的可展示名称。
    let mut providers = (*t.w.state.data("providers")).clone();
    providers[0]["availableModels"] = json!(["gpt-6.3-astra"]);
    providers[1]["availableModels"] = json!(["gpt-6.2-astra"]);
    t.w.state.put("providers", providers);
    let gone = t.visible();
    assert!(
        gone.contains("核对上次提交所用供应商")
            && gone.contains("已隐藏或不可用")
            && !gone.contains("预期基础型号")
    );
    t.w.press_text("关闭提示");
    assert!(!t.visible().contains("核对上次提交所用供应商"));
    t.idle_calls();
    let next = t.confirm();
    t.deliver(&next, Ok(sample(&next)));
    let text = t.visible();
    assert!(text.contains("请求成功") && !text.contains("上一份") && !text.contains("未收录"));
    t.idle_calls();
    t.w.state.core.close().await;
}

#[tokio::test]
async fn unsafe_local_base_keeps_the_guidance_without_exposing_a_name() {
    let mut t = Check::new().await;
    let mut cfg = crate::db::fast_defaults();
    cfg["strategy"] = json!("hybrid");
    cfg["fastModelMap"] = json!({"private-local-name":"gpt-6.3-astra"});
    t.w.state.put("fast", cfg);
    let mut providers = (*t.w.state.data("providers")).clone();
    providers[0]["availableModels"] = json!(["gpt-6.3-astra", "private-local-name"]);
    t.w.state.put("providers", providers);
    let job = t.confirm();
    t.deliver(&job, Ok(sample(&job)));
    let text = t.visible();
    assert!(text.contains("未收录") && text.contains("核对上次提交所用供应商"));
    assert!(
        text.contains("已隐藏或不可用")
            && !text.contains("private-local-name")
            && !text.contains("预期基础型号")
    );
    t.idle_calls();
    t.w.state.core.close().await;
}

#[tokio::test]
async fn queue_keeps_only_metrics_and_paired_rounds_are_not_two_independent_medians() {
    let mut t = Check::new().await;
    t.w.press_text("1");
    t.w.press_text("3");
    let job = t.confirm();
    let mut data = sample(&job);
    data["prompt"] = json!("合成正文");
    data["providerName"] = json!("合成名称");
    data["samples"][0]["ok"] = json!(false);
    data["samples"][0]["error"] = json!("超时：合成原错误");
    data["samples"][1]["actualServiceTier"] = json!("default");
    data["samples"][5]["actualServiceTier"] = Value::Null;
    let receipt = lab::speed::metrics_only(Ok(data)).unwrap();
    assert!(!receipt.to_string().contains("合成"));
    t.deliver(&job, Ok(receipt));
    let text = t.visible();
    for expected in [
        "请求超时",
        "同轮成功 2/3",
        "第 2 轮",
        "Fast 1",
        "标准 1",
        "未上报 1",
    ] {
        assert!(text.contains(expected), "应直接读到 {expected}");
    }
    t.w.press_text("Only Astra");
    t.w.press_text("Pro 500");
    let text = t.visible();
    assert!(text.contains("参数已改") && text.contains("Only Astra") && text.contains("Pro 500"));
    t.idle_calls();
    t.w.state.core.close().await;
}

fn stamped(job: &Query, second: u8, ms: u64) -> Value {
    let mut result = sample(job);
    result["finishedAt"] = json!(format!("2026-12-29T13:27:{second:02}Z"));
    result["samples"][1]["latencyMs"] = json!(ms);
    result
}

fn displayed_time(t: &mut Check, second: u8) -> bool {
    let time = time_label(&format!("2026-12-29T13:27:{second:02}Z"));
    texts(&t.w.idle()).iter().any(|(s, _)| s.contains(&time))
}

#[tokio::test]
async fn only_a_real_change_with_prior_work_needs_an_account_notice() {
    let mut t = Check::new().await;
    let account = |id| json!({"authenticated":true,"account":{"id":id}});
    for id in [41, 42] {
        t.auth_reply(account(id));
        assert!(t.visible().contains("尚未开始测试"));
    }
    let job = t.confirm();
    t.deliver(&job, Ok(sample(&job)));
    t.auth_reply(account(42));
    assert!(t.visible().contains("1200 ms"));
    t.w.press_text("清空结果");
    t.w.press_text("确认清空这份");
    t.auth_reply(account(43));
    assert!(t.visible().contains("尚未开始测试"));
    t.w.press_text(START);
    t.auth_reply(account(43));
    t.w.idle();
    assert!(t.w.state.modal.is_some());
    t.auth_reply(account(44));
    let text = t.visible();
    assert!(
        t.w.state.modal.is_none()
            && text.contains("已切换账户")
            && text.contains("刚才的测试未提交")
    );
    assert!(!text.contains("尚未开始测试") && !text.contains("1200 ms"));
    let fresh = t.confirm();
    assert!(!t.visible().contains("原账户"));
    t.deliver(&fresh, Ok(sample(&fresh)));
    t.auth_reply(json!({"authenticated":true,"account":{"id":44,"username":"合成改名"}}));
    assert!(!t.visible().contains("已切换账户"));
    let last = t.confirm();
    t.deliver(&last, Ok(sample(&last)));
    t.auth_reply(json!({"authenticated":false}));
    let text = t.visible();
    assert!(text.contains("当前未登录") && !text.contains("已切换账户"));
    assert!(!text.contains("1200 ms") && !text.contains("合成改名"));
    t.idle_calls();
    t.w.state.core.close().await;
}

#[tokio::test]
async fn previous_submission_stays_detached_for_both_reply_orders_and_an_auth_gap() {
    for order in 0..3 {
        let mut t = Check::new().await;
        t.auth_reply(json!({"authenticated":true,"account":{"id":5101}}));
        t.w.idle();
        let job = t.confirm();
        if order == 2 {
            t.auth_reply(Value::Null);
            assert!(!t.visible().contains("已切换账户"));
        }
        t.auth_reply(json!({"authenticated":true,"account":{"id":5102}}));
        // 不插入界面帧时，旧回执会在下一次绘制前到达。
        if order == 0 {
            let text = t.visible();
            assert!(text.contains("刚才的测试已提交") && text.contains("仍在等待回执"));
            t.w.press_text(START);
            assert!(t.w.state.modal.is_none());
        }
        t.deliver(&job, Ok(sample(&job)));
        let text = t.visible();
        for expected in [
            "已切换账户",
            "刚才的测试已提交",
            "不显示原账户",
            "是否终止或扣费",
            "结果和账单",
        ] {
            assert!(text.contains(expected), "提示缺项：{expected}");
        }
        for forbidden in [
            "尚未开始测试",
            "仍在等待回执",
            "1200 ms",
            "5101",
            "合成回复",
            "上一份",
        ] {
            assert!(!text.contains(forbidden));
        }
        let next = t.confirm();
        t.deliver(&job, Ok(sample(&job)));
        assert!(t.w.state.busy(KEY));
        t.deliver(&next, Ok(stamped(&next, 4, 1357)));
        let text = t.visible();
        assert!(text.contains("1357 ms") && !text.contains("原账户") && !text.contains("上一份"));
        t.idle_calls();
        t.w.state.core.close().await;
    }
}

#[tokio::test]
async fn returning_after_a_switch_never_revives_old_work_or_claims_a_first_start() {
    let account = |id| json!({"authenticated":true,"account":{"id":id}});
    let neutral = |t: &mut Check| {
        let text = t.visible();
        assert!(text.contains("本页暂无可显示的结果") && text.contains("仅限当前窗口和账户"));
        assert_eq!(
            text.matches("仍在等待回执，暂时不能开始新测试。").count(),
            usize::from(t.w.state.busy(KEY))
        );
        if !t.w.state.busy(KEY) {
            assert!(!text.contains("仍在等待"));
        }
        for old in [
            "尚未开始测试",
            "刚才的测试",
            "正在等待测速结果",
            "账单",
            "扣费",
            "原账户",
            "旧提示甲",
            "79019001",
            "79019002",
            "gpt-6.2-astra",
            "上一份",
            "上游档位",
            "请求明细",
            "没有可核对的回执",
        ] {
            assert!(!text.contains(old), "范围提示不应显示旧状态：{old}");
        }
        t.idle_calls();
    };
    for delayed in [false, true] {
        let mut t = Check::new().await;
        t.auth_reply(account(79019001));
        let a = t.confirm();
        t.deliver(&a, Ok(stamped(&a, 1, 1050)));
        t.w.press_text("gpt-6.3-astra");
        t.w.press_text("gpt-6.2-astra");
        let b = t.confirm();
        t.deliver(&b, Ok(stamped(&b, 2, 1250)));
        let edit = texts(&t.w.idle())
            .into_iter()
            .find(|(s, _)| s.contains("优化 HTTP"))
            .unwrap()
            .1;
        t.w.click(edit.left() + 4., edit.top() + 4.);
        t.w.run(vec![Event::Text("旧提示甲".into())]);
        assert!(t.visible().contains("旧提示甲"));
        let late = delayed.then(|| t.confirm());
        t.auth_reply(account(79019002));
        let notice = t.visible();
        assert!(notice.contains("已切换账户") && notice.contains("是否终止或扣费"));
        assert_eq!(notice.contains("刚才的测试已提交"), delayed);
        t.auth_reply(account(79019001));
        neutral(&mut t);
        if let Some(job) = late {
            assert!(t.w.state.busy(KEY));
            t.w.press_text(START);
            assert!(t.w.state.modal.is_none());
            t.idle_calls();
            t.deliver(&job, Ok(stamped(&job, 3, 1388)));
            assert!(!t.w.state.busy(KEY));
            neutral(&mut t);
        }
        for id in [79019001, 79019002, 79019003, 79019001] {
            t.auth_reply(account(id));
            neutral(&mut t);
        }
        let fresh = t.confirm();
        assert!(
            t.visible().contains("正在等待测速结果")
                && !s(&fresh.params, "prompt").contains("旧提示甲")
        );
        t.deliver(&fresh, Ok(stamped(&fresh, 4, 1729)));
        assert!(t.visible().contains("1729 ms") && !t.visible().contains("上一份"));
        t.w.press_text("清空结果");
        t.w.press_text("确认清空这份");
        t.auth_reply(account(79019002));
        assert!(t.visible().contains("尚未开始测试"));
        t.idle_calls();
        t.w.state.core.close().await;
    }
}

#[tokio::test]
async fn long_local_expected_model_wraps_without_a_stranded_colon_or_a_tooltip() {
    let mut t = Check::new().await;
    let name = "qa-local-reasoning-family-internal-display-version-stable-snapshot-south-2026";
    let mut cfg = crate::db::fast_defaults();
    cfg["strategy"] = json!("hybrid");
    cfg["fastModelMap"] = json!({(name):"gpt-6.3-astra"});
    t.w.state.put("fast", cfg);
    let mut providers = (*t.w.state.data("providers")).clone();
    providers[0]["availableModels"] = json!(["gpt-6.3-astra", name]);
    t.w.state.put("providers", providers);
    let job = t.confirm();
    let mut wrong = sample(&job);
    wrong["model"] = json!("qa-returned-foreign-name");
    t.deliver(&job, Ok(wrong));
    for (width, density) in [(920., 1.), (920., 1.5), (920., 2.), (1140., 1.5)] {
        t.w.size = vec2(width, 620.);
        t.w.density = Some(density);
        let frame = t.w.idle();
        let viewport = Rect::from_min_size(Pos2::ZERO, t.w.size);
        let mut shown = 0;
        for shape in &frame.shapes {
            let egui::Shape::Text(label) = &shape.shape else {
                continue;
            };
            let text = label.galley.text();
            assert!(!text.contains("qa-returned-foreign-name"));
            if !text.contains(name) && !text.contains("本机预期基础型号") {
                continue;
            }
            if text.contains(name) {
                shown += 1;
            }
            for row in &label.galley.rows {
                let rect = row.rect().translate(label.pos.to_vec2());
                assert!(
                    viewport
                        .intersect(shape.clip_rect)
                        .expand(0.5)
                        .contains_rect(rect),
                    "本机型号行超出首屏或裁剪范围"
                );
                assert!(
                    !row.text().trim_start().starts_with(['：', ':']),
                    "型号行首不能只剩冒号"
                );
            }
        }
        assert_eq!(shown, 1, "完整名称应在首屏出现一次");
        t.idle_calls();
    }
    t.w.press_text("关闭提示");
    assert!(!t.visible().contains(name));
    t.idle_calls();
    t.w.state.core.close().await;
}

#[tokio::test]
async fn expected_model_keeps_the_local_suffix_and_balances_only_wrapped_names() {
    for name in [
        "qa-orchid-text-worker-multilingual-draft-reasoning-original-south-018",
        "qa-local-sample-test-sample-test-sample-test-sample-test-sample-test-sample-test-south-018",
    ] {
        let mut t = Check::new().await;
        let mut cfg = crate::db::fast_defaults();
        cfg["strategy"] = json!("hybrid");
        cfg["fastModelMap"] = json!({(name):"gpt-6.3-astra"});
        t.w.state.put("fast", cfg);
        let mut providers = (*t.w.state.data("providers")).clone();
        providers[0]["availableModels"] = json!(["gpt-6.3-astra", name]);
        t.w.state.put("providers", providers);
        let job = t.confirm();
        assert_eq!(job.params["model"], "gpt-6.3-astra");
        let mut wrong = sample(&job);
        wrong["model"] = json!("qa-foreign-unchecked");
        t.deliver(&job, Ok(wrong));
        for (width, density) in [(920., 1.), (920., 1.5), (920., 2.), (1140., 1.5)] {
            t.w.size = vec2(width, 620.);
            t.w.density = Some(density);
            let frame = t.w.idle();
            let mut shown = 0;
            for shape in &frame.shapes {
                let egui::Shape::Text(t) = &shape.shape else {
                    continue;
                };
                let g = &t.galley;
                if !g.text().ends_with(name) {
                    continue;
                }
                shown += 1;
                assert!(!g.elided);
                assert_eq!(
                    g.rows.iter().map(|r| r.text()).collect::<String>(),
                    g.text()
                );
                if g.rows.len() > 1 {
                    let last = g.rows.last().unwrap();
                    assert!(last.text().ends_with("south-018"));
                    assert!(last.size.x >= g.size().x * 0.5, "末行不应只剩短尾码");
                }
            }
            assert_eq!(shown, 1);
            t.idle_calls();
        }
        t.w.state.core.close().await;
    }
}

#[tokio::test]
async fn interrupted_confirmation_never_attributes_billing_to_an_unsubmitted_test() {
    let account = |id| json!({"authenticated":true,"account":{"id":id}});
    for has_prior in [false, true] {
        let mut t = Check::new().await;
        t.auth_reply(account(41));
        assert!(t.visible().contains("尚未开始测试"));
        if has_prior {
            let first = t.confirm();
            t.deliver(&first, Ok(sample(&first)));
        }
        t.w.press_text(START);
        t.auth_reply(account(42));
        let shown = t.visible();
        assert!(t.w.state.modal.is_none() && !t.w.state.busy(KEY));
        assert!(shown.contains("刚才的测试未提交") && shown.contains("重新确认参数"));
        for hint in ["已发请求", "账单", "扣费", "已提交", "仍在等待"] {
            assert!(!shown.contains(hint));
        }
        t.auth_reply(account(41));
        let next = t.visible();
        assert_eq!(next.contains("本页暂无可显示的结果"), has_prior);
        assert_eq!(next.contains("尚未开始测试"), !has_prior);
        assert!(!next.contains("刚才的测试"));
        t.idle_calls();
        t.w.state.core.close().await;
    }
}

#[tokio::test]
async fn opening_details_reveals_the_model_evidence_once_without_resubmitting() {
    let mut t = Check::new().await;
    let job = t.confirm();
    t.deliver(&job, Ok(sample(&job)));
    let later = t.confirm();
    t.deliver(&later, Err(crate::Error::bad("仅合成错误")));
    t.w.press_text("请求明细");
    let anchor = |t: &mut Check| {
        for _ in 0..32 {
            t.w.idle();
        }
        let frame = t.w.idle();
        let screen = Rect::from_min_size(Pos2::ZERO, t.w.size);
        let mut bottom = 0.;
        for text in [
            "选择型号：",
            "基础型号：",
            "最终发出",
            "上游报告",
            "请求档位",
        ] {
            let rect = frame
                .shapes
                .iter()
                .find_map(|shape| {
                    let egui::Shape::Text(item) = &shape.shape else {
                        return None;
                    };
                    let rect = item.visual_bounding_rect();
                    (item.galley.text().contains(text)
                        && screen
                            .intersect(shape.clip_rect)
                            .expand(1.)
                            .contains_rect(rect))
                    .then_some(rect)
                })
                .unwrap_or_else(|| panic!("明细未在可见窗口中展开：{text}"));
            bottom = rect.bottom();
        }
        bottom
    };
    let before = anchor(&mut t);
    t.w.run(vec![
        Event::PointerMoved(pos2(700., 440.)),
        Event::MouseWheel {
            unit: egui::MouseWheelUnit::Point,
            delta: vec2(0., -42.),
            modifiers: Modifiers::NONE,
        },
    ]);
    assert!(anchor(&mut t) < before - 15., "手动滚动后不应被再次定位");
    t.idle_calls();
    t.w.state.core.close().await;
}

#[tokio::test]
async fn only_shortened_readings_need_a_tooltip() {
    let mut t = Check::new().await;
    let job = t.confirm();
    let mut reply = sample(&job);
    let full = "gpt-measured-family-long-snapshot-2026-12-30";
    reply["samples"][0]["reportedModel"] = json!(full);
    t.deliver(&job, Ok(reply));
    t.w.press_text("请求明细");
    for _ in 0..36 {
        t.w.idle();
    }
    let frame = t.w.idle();
    let hover = |t: &mut Check, point| {
        t.w.run(vec![Event::PointerMoved(point)]);
        for _ in 0..36 {
            t.w.idle();
        }
        texts(&t.w.idle())
    };
    let short = label(&frame, "300 ms").center();
    let labels = hover(&mut t, short);
    assert_eq!(
        labels.iter().filter(|(s, _)| s == "300 ms").count(),
        1,
        "完整读数不应重复浮显"
    );
    t.w.run(vec![Event::PointerGone]);
    let y = label(&frame, "上游报告").center().y;
    let clipped = texts(&frame)
        .into_iter()
        .find(|(s, r)| s.contains('…') && (r.center().y - y).abs() < 2.)
        .expect("长型号应在当前列截短")
        .1;
    assert!(
        hover(&mut t, clipped.center())
            .iter()
            .any(|(s, _)| s == full),
        "长型号必须仍能查看全文"
    );
    t.idle_calls();
    t.w.state.core.close().await;
}

#[tokio::test]
async fn long_failures_keep_codes_with_reasons_without_pushing_details_off_screen() {
    let mut t = Check::new().await;
    t.w.press_text("1");
    t.w.press_text("3");
    let job = t.confirm();
    let mut response = sample(&job);
    for row in response["samples"].as_array_mut().unwrap() {
        row["ok"] = json!(false);
        row["statusCode"] = json!(if row["run"] == 3 { 503 } else { 429 });
        row["latencyMs"] = json!(83);
    }
    t.deliver(&job, Ok(response));
    for width in [920., 960., 1140.] {
        t.w.size = vec2(width, 620.);
        let frame = t.w.idle();
        let lines = frame
            .shapes
            .iter()
            .filter_map(|shape| {
                let egui::Shape::Text(text) = &shape.shape else {
                    return None;
                };
                text.galley
                    .text()
                    .contains("失败 3 次：")
                    .then_some(&text.galley.rows)
            })
            .flat_map(|rows| rows.iter().map(|r| r.text()))
            .collect::<Vec<_>>();
        for clue in ["429 限流", "503 服务异常"] {
            assert_eq!(
                lines
                    .iter()
                    .map(|line| line.matches(clue).count())
                    .sum::<usize>(),
                2
            );
        }
        assert!(lines.len() <= 2 && lines.last().unwrap().ends_with("稍后再试"));
        assert!(label(&frame, "请求明细").bottom() < t.w.size.y);
        assert!(!t.visible().contains("耗时比"));
    }
    t.idle_calls();
    t.w.state.core.close().await;
}

#[tokio::test]
async fn repeating_b_preserves_a_even_on_failure_and_retesting_a_keeps_b() {
    let mut t = Check::new().await;
    t.w.press_text("1");
    t.w.press_text("3");
    let a = t.confirm();
    let mut data = stamped(&a, 1, 1000);
    for (i, n) in [4000, 1000, 3500, 3200, 1600, 2500].iter().enumerate() {
        data["samples"][i]["latencyMs"] = json!(n);
    }
    t.deliver(&a, Ok(data));
    assert!(t.visible().contains("Fast 少用 3000 ms"));
    t.w.press_text("第 1 轮");
    t.w.press_text("第 3 轮");
    let text = t.visible();
    assert!(
        text.contains("请求成功") && text.contains("0.64×") && text.contains("Fast 多用 900 ms")
    );
    t.w.press_text("gpt-6.3-astra");
    t.w.press_text("gpt-6.2-astra");
    let b = t.confirm();
    t.deliver(&b, Ok(stamped(&b, 2, 1700)));
    t.w.press_text("上一份");
    assert!(displayed_time(&mut t, 1));
    t.w.press_text(START);
    let desc = &t.w.state.modal.as_ref().unwrap().body;
    let replacement = desc.split_once("收到新结果后，将替换").unwrap().1;
    assert!(replacement.contains("最新") && replacement.contains("gpt-6.2-astra"));
    assert!(
        replacement.contains(&time_label("2026-12-29T13:27:02Z"))
            && !replacement.contains("gpt-6.3-astra")
    );
    assert!(!desc.contains("demo1") && !desc.contains("优化 HTTP") && !desc.contains("合成回复"));
    t.w.press_text("取消");
    t.idle_calls();
    assert!(displayed_time(&mut t, 1));
    let failed = t.confirm();
    assert!(
        t.visible().contains("2500 ms")
            && t.visible().contains("上一份")
            && !t.visible().contains("清空两份")
    );
    t.deliver(&failed, Err(crate::Error::bad("整单失败")));
    assert!(displayed_time(&mut t, 1));
    t.w.press_text("最新");
    assert!(displayed_time(&mut t, 2));
    let retry = t.confirm();
    let mut bad = stamped(&retry, 3, 83);
    for row in bad["samples"].as_array_mut().unwrap() {
        row["ok"] = json!(false);
        row["statusCode"] = json!(429);
    }
    t.deliver(&retry, Ok(bad));
    assert!(t.visible().contains("429 限流") && displayed_time(&mut t, 3));
    let again = t.confirm();
    t.deliver(&again, Ok(stamped(&again, 4, 1400)));
    assert!(displayed_time(&mut t, 4));
    t.w.press_text("gpt-6.2-astra");
    t.w.press_text("gpt-6.3-astra");
    let first = t.visible();
    assert!(
        first.contains("第 3 轮")
            && first.contains("1600 ms")
            && first.contains("2500 ms")
            && first.contains("0.64×")
    );
    assert!(displayed_time(&mut t, 1));
    t.w.press_text(START);
    let desc = &t.w.state.modal.as_ref().unwrap().body;
    assert!(desc.contains("替换「上一份」") && desc.contains(&time_label("2026-12-29T13:27:01Z")));
    t.w.press_text("取消");
    let again = t.confirm();
    t.deliver(&again, Ok(stamped(&again, 5, 800)));
    assert!(displayed_time(&mut t, 5));
    t.w.press_text("上一份");
    assert!(displayed_time(&mut t, 4) && t.visible().contains("1400 ms"));
    t.idle_calls();
    t.w.state.core.close().await;
}

#[tokio::test]
async fn one_plan_keeps_latest_two_readings_and_invalid_replies_keep_both() {
    let mut t = Check::new().await;
    for i in 1..=3 {
        t.w.press_text(START);
        let msg = &t.w.state.modal.as_ref().unwrap().body;
        assert_eq!(msg.contains("收到新结果后，将替换"), i == 3);
        if i == 3 {
            assert!(msg.contains(&time_label("2026-12-29T13:27:01Z")) && msg.contains("上一份"));
        }
        t.w.press_text("确认");
        let job = t.calls.try_recv().unwrap();
        t.deliver(&job, Ok(stamped(&job, i, 1100 + i as u64)));
    }
    assert!(displayed_time(&mut t, 3) && t.visible().contains("1103 ms"));
    let failed = t.confirm();
    let mut bad = stamped(&failed, 4, 1400);
    bad["samples"][1]["run"] = json!(2);
    t.deliver(&failed, Ok(bad));
    assert!(displayed_time(&mut t, 3) && t.visible().contains("没有可核对"));
    t.w.press_text("上一份");
    assert!(displayed_time(&mut t, 2) && t.visible().contains("1102 ms"));
    t.w.press_text("清空两份");
    t.w.key(Key::Escape, Modifiers::NONE);
    assert!(
        t.visible().contains("清空两份")
            && !t.visible().contains("确认清空")
            && displayed_time(&mut t, 2)
    );
    t.w.press_text("清空两份");
    t.w.press_text("最新");
    assert!(!t.visible().contains("确认清空") && displayed_time(&mut t, 3));
    t.w.press_text("清空两份");
    t.w.press_text("确认清空两份");
    t.w.state.go_tab(Page::Lab, 0);
    t.w.idle();
    t.w.state.go_tab(Page::Lab, 1);
    let empty = t.visible();
    assert!(
        empty.contains("尚未开始测试") && !empty.contains("1102 ms") && !empty.contains("上一份")
    );
    t.idle_calls();
    t.w.state.core.close().await;
}

#[tokio::test]
async fn single_clear_requires_an_intentional_second_action_and_expires_on_leave() {
    let mut t = Check::new().await;
    let job = t.confirm();
    t.deliver(&job, Ok(sample(&job)));
    let point = label(&t.w.idle(), "清空结果").center();
    t.w.click(point.x, point.y);
    assert!(t.visible().contains("确认清空这份") && t.visible().contains("1200 ms"));
    t.w.click(point.x, point.y);
    assert!(!t.visible().contains("确认清空") && t.visible().contains("1200 ms"));
    t.w.press_text("清空结果");
    t.w.state.go_tab(Page::Lab, 2);
    t.w.idle();
    t.w.state.go_tab(Page::Lab, 1);
    assert!(!t.visible().contains("确认清空") && t.visible().contains("1200 ms"));
    t.w.press_text("清空结果");
    t.w.press_text("确认清空这份");
    assert!(t.visible().contains("尚未开始测试"));
    let job = t.confirm();
    t.deliver(&job, Ok(sample(&job)));
    t.w.press_text("清空结果");
    t.w.state.hidden = true;
    t.w.idle();
    t.w.state.hidden = false;
    assert!(t.visible().contains("尚未开始测试") && !t.visible().contains("确认清空"));
    t.idle_calls();
    t.w.state.core.close().await;
}

#[tokio::test]
async fn difference_requires_a_successful_comparable_positive_pair() {
    let mut t = Check::new().await;
    for test in [
        "相同",
        "零耗时",
        "缺耗时",
        "回退",
        "未上报",
        "按标准返回",
        "不同输出",
        "不同缓存",
        "缺型号",
    ] {
        let job = t.confirm();
        let mut v = stamped(&job, 1, 2400);
        let r = &mut v["samples"][1];
        match test {
            "相同" => {}
            "零耗时" => r["latencyMs"] = json!(0),
            "缺耗时" => r["latencyMs"] = Value::Null,
            "回退" => {
                r["fallbackStatus"] = json!(503);
                r["attempts"] = json!(2);
                v["attempts"] = json!(3);
            }
            "未上报" => r["actualServiceTier"] = Value::Null,
            "按标准返回" => r["actualServiceTier"] = json!("default"),
            "不同输出" => r["outputTokens"] = json!(40),
            "不同缓存" => r["cachedTokens"] = json!(75),
            _ => r["reportedModel"] = Value::Null,
        }
        t.deliver(&job, Ok(v));
        let text = t.visible();
        assert!(text.contains("请求成功") && text.contains("上游档位"));
        assert_eq!(text.contains("耗时相同"), test == "相同");
        assert_eq!(text.contains("耗时比"), test == "相同");
        assert!(!text.contains("多用") && !text.contains("少用"));
    }
    t.w.state.core.close().await;
}

#[tokio::test]
async fn prompt_only_change_warns_without_showing_either_input_and_preserves_the_draft() {
    let mut t = Check::new().await;
    t.w.press_text(START);
    let intro = &t.w.state.modal.as_ref().unwrap().body;
    assert!(
        intro.contains("基础 2 次")
            && intro.contains("不是连接数或扣费笔数")
            && intro.contains("最多保留两份")
    );
    assert!(!intro.contains("将替换"));
    t.w.key(Key::Escape, Modifiers::NONE);
    t.idle_calls();
    let first = t.confirm();
    t.deliver(&first, Ok(stamped(&first, 1, 1200)));
    for i in [2, 3] {
        let editor = texts(&t.w.idle())
            .into_iter()
            .find(|(s, _)| {
                s.contains("优化 HTTP")
                    || s.contains("不要额外")
                    || s.chars().any(|c| (0x3400..=0x3403).contains(&(c as u32)))
            })
            .expect("没有找到原生测试输入区")
            .1;
        t.w.click(editor.left() + 4., editor.top() + 4.);
        let mark = char::from_u32(0x3400 + i).unwrap();
        t.w.run(vec![Event::Text(mark.to_string())]);
        assert!(t.visible().contains("仅提示词不同"));
        t.w.press_text(START);
        t.idle_calls();
        let body = &t.w.state.modal.as_ref().unwrap().body;
        assert!(body.contains("与「最新」相比，仅提示词不同"));
        assert_eq!(body.contains("第三种条件"), i == 3);
        if i == 3 {
            assert!(
                body.contains("替换「上一份」")
                    && body.contains(&time_label("2026-12-29T13:27:01Z"))
            );
            assert!(
                body.contains("即使全部请求失败")
                    && body.contains("有效回执也会占一份并替换")
                    && body.contains("原有两份都保留")
            );
        }
        assert!(
            !texts(&t.w.idle())
                .iter()
                .any(|(s, _)| s.contains("优化 HTTP")
                    || s.contains("不要额外")
                    || s.chars().any(|c| (0x3400..=0x3403).contains(&(c as u32))))
        );
        t.w.press_text("取消");
        t.idle_calls();
        assert!(texts(&t.w.idle()).iter().any(|(s, _)| s.contains(mark)));
        let q = t.confirm();
        assert!(s(&q.params, "prompt").contains(mark));
        let mut v = stamped(&q, i as u8, 1234);
        if i == 3 {
            for row in v["samples"].as_array_mut().unwrap() {
                row["statusCode"] = json!(429);
                row["ok"] = json!(false);
            }
        }
        t.deliver(&q, Ok(v));
    }
    assert!(displayed_time(&mut t, 3) && t.visible().contains("全部请求失败，回执已保留"));
    t.w.press_text("上一份");
    assert!(displayed_time(&mut t, 2) && t.visible().contains("仅提示词不同"));
    t.w.press_text(START);
    let repeat = &t.w.state.modal.as_ref().unwrap().body;
    assert!(
        repeat.contains("与「最新」条件一致")
            && repeat.contains("替换「最新」")
            && !repeat.contains("第三种条件")
    );
    t.w.key(Key::Escape, Modifiers::NONE);
    t.idle_calls();
    assert!(displayed_time(&mut t, 2));
    t.w.state.core.close().await;
}

#[tokio::test]
async fn a_third_plan_without_a_receipt_preserves_both_even_after_viewing_the_older_one() {
    let mut t = Check::new().await;
    let first = t.confirm();
    t.deliver(&first, Ok(stamped(&first, 1, 1000)));
    t.w.press_text("gpt-6.3-astra");
    t.w.press_text("gpt-6.2-astra");
    let second = t.confirm();
    t.deliver(&second, Ok(stamped(&second, 2, 1100)));
    t.w.press_text("1");
    t.w.press_text("3");
    t.w.press_text("上一份");
    t.w.press_text(START);
    let body = &t.w.state.modal.as_ref().unwrap().body;
    assert!(
        body.contains("仅轮数不同")
            && body.contains("3 轮")
            && body.contains("基础 6 次")
            && body.contains("替换「上一份」")
            && body.contains("原有两份都保留")
    );
    t.w.key(Key::Escape, Modifiers::NONE);
    t.idle_calls();
    assert!(displayed_time(&mut t, 1));
    let last = t.confirm();
    t.deliver(&last, Err(crate::Error::bad("合成整单未获回执")));
    assert!(displayed_time(&mut t, 1) && t.visible().contains("已有结果不变"));
    t.w.press_text("最新");
    assert!(displayed_time(&mut t, 2));
    t.w.press_text(START);
    t.w.state
        .put("auth", json!({"authenticated":true,"account":{"id":125}}));
    t.w.idle();
    assert!(t.w.state.modal.is_none() && t.visible().contains("尚未开始测试"));
    t.idle_calls();
    t.w.state.core.close().await;
}

// 第三单故意错配，既不能占用任一历史槽，也不能只检查第一轮或顶层。
#[tokio::test]
async fn foreign_model_evidence_keeps_both_receipts_intact() {
    let mut t = Check::new().await;
    let first = t.confirm();
    t.deliver(&first, Ok(stamped(&first, 1, 1200)));
    t.w.press_text("gpt-6.3-astra");
    t.w.press_text("gpt-6.2-astra");
    let second = t.confirm();
    t.deliver(&second, Ok(stamped(&second, 2, 1700)));
    t.w.press_text("1");
    t.w.press_text("3");
    for (which, reason) in [
        ("整份", "基础型号"),
        ("顶层", "基础型号"),
        ("逐行", "两档发出型号"),
        ("末行基础名", "基础型号"),
        ("末行发出名", "Fast 发出型号"),
        ("标准发出名", "标准档发出型号"),
        ("逐行来源", "没有可核对"),
    ] {
        let job = t.confirm();
        let mut data = stamped(&job, 3, 470);
        let other = json!("gpt-6.3-astra");
        if matches!(which, "整份" | "顶层") {
            data["model"] = other.clone();
        }
        for (index, row) in data["samples"]
            .as_array_mut()
            .unwrap()
            .iter_mut()
            .enumerate()
        {
            row["latencyMs"] = json!(if index % 2 == 0 { 940 } else { 470 });
            if matches!(which, "整份" | "逐行")
                || (which == "末行发出名" && index == 5)
                || (which == "标准发出名" && index == 2)
            {
                row["effectiveModel"] = other.clone();
                row["reportedModel"] = other.clone();
            }
            if which == "末行基础名" && index == 5 {
                row["model"] = other.clone();
            }
            if which == "逐行来源" && index == 3 {
                row["providerId"] = json!("demo2");
            }
        }
        t.deliver(&job, Ok(data));
        let screen = t.visible();
        assert!(
            screen.contains(reason)
                && screen.contains("历史结果")
                && screen.contains("上次提交未收录")
                && !screen.contains("上次结果"),
            "错误来源未指明：{which}"
        );
        assert!(displayed_time(&mut t, 2) && screen.contains("1700 ms"));
        assert!(
            !displayed_time(&mut t, 3) && !screen.contains("940 ms") && !screen.contains("470 ms")
        );
        t.w.press_text("上一份");
        assert!(displayed_time(&mut t, 1) && t.visible().contains("1200 ms"));
        t.w.press_text("最新");
        t.idle_calls();
    }
    t.w.state.core.close().await;
}

#[tokio::test]
async fn mapped_names_bind_at_submission_and_only_equal_evidence_gets_a_ratio() {
    let mut t = Check::new().await;
    for (i, strategy) in ["tier_only", "fast_suffix", "hybrid", "hybrid"]
        .into_iter()
        .enumerate()
    {
        let mut cfg = crate::db::fast_defaults();
        cfg["strategy"] = json!(strategy);
        cfg["fastModelMap"] = json!({"gpt-base":"gpt-6.3-astra"});
        t.w.state.put("fast", cfg);
        let job = t.confirm();
        assert_eq!(job.params["model"], "gpt-6.3-astra");
        // 修改正在编辑的映射，不得影响已发出的这单。
        if i == 3 {
            t.w.state.put("fast", crate::db::fast_defaults());
        }
        let mut data = stamped(&job, 1 + i as u8, 1200);
        data["model"] = json!("gpt-base");
        for row in data["samples"].as_array_mut().unwrap() {
            row["model"] = json!("gpt-base");
            if i == 0 || i == 2 || row["mode"] == "standard" {
                row["effectiveModel"] = json!("gpt-base");
                row["reportedModel"] = json!("gpt-base");
            }
        }
        if i == 2 {
            data["attempts"] = json!(3);
            data["samples"][1]["attempts"] = json!(2);
            data["samples"][1]["fallbackStatus"] = json!(503);
        }
        t.deliver(&job, Ok(data));
        let screen = t.visible();
        assert!(displayed_time(&mut t, 1 + i as u8));
        for label in ["发出型号", "gpt-base", "2400 ms", "1200 ms"] {
            assert!(screen.contains(label), "映射回执缺少 {label}，用例 {i}");
        }
        assert_eq!(screen.contains("2.00×"), i == 0);
        assert_eq!(screen.contains("映射后两档发出型号不同"), i == 1 || i == 3);
        assert_eq!(screen.contains("耗时含回退"), i == 2);
        assert_eq!(screen.contains("少用"), i == 0);
        t.idle_calls();
    }
    t.w.state.core.close().await;
}

#[tokio::test]
async fn upstream_aliases_and_missing_proof_are_not_a_different_order_or_a_speedup() {
    let mut t = Check::new().await;
    for (i, reason) in [
        "两档上游自报型号不同",
        "上游自报与发出型号不同",
        "上游型号未报告",
        "发出型号未记录",
        "本轮未同时成功",
    ]
    .into_iter()
    .enumerate()
    {
        let job = t.confirm();
        let mut data = stamped(&job, i as u8 + 1, 1170);
        for row in data["samples"].as_array_mut().unwrap() {
            match i {
                0 if row["mode"] == "fast" => row["reportedModel"] = json!("gpt-alias"),
                1 => row["reportedModel"] = json!("gpt-alias"),
                2 => row["reportedModel"] = json!("private-forbidden"),
                3 => {
                    row.as_object_mut().unwrap().remove("effectiveModel");
                    row.as_object_mut().unwrap().remove("model");
                }
                4 => {
                    row["ok"] = json!(false);
                    row["statusCode"] = json!(429);
                    row.as_object_mut().unwrap().remove("reportedModel");
                }
                _ => {}
            }
        }
        if i == 3 {
            data.as_object_mut().unwrap().remove("model");
        }
        t.deliver(&job, Ok(data));
        let screen = t.visible();
        assert!(
            screen.contains(reason) && displayed_time(&mut t, i as u8 + 1),
            "缺少说明：{reason}"
        );
        assert!(!screen.contains("未收录") && !screen.contains("没有可核对"));
        for wrong in [
            "耗时比",
            "少用",
            "多用",
            "耗时相同",
            "private-forbidden",
            "gpt-alias",
        ] {
            assert!(!screen.contains(wrong), "不应在摘要显示 {wrong}");
        }
        if i == 4 {
            assert!(screen.contains("全部请求失败，回执已保留"));
        }
    }
    t.idle_calls();
    t.w.state.core.close().await;
}

#[test]
fn speed_queue_keeps_base_identity_but_not_free_text_or_forged_fields() {
    let raw = json!({"providerId":"demo1","providerName":"原始名称","model":"gpt-base","samples":[{
        "model":"gpt-base","effectiveModel":"gpt-fast","reportedModel":"private-synthetic",
        "prompt":"原始短句","previewText":"原始回答","error":"原始错误","account":"合成实名"
    }]});
    let clean = lab::speed::metrics_only(Ok(raw.clone())).unwrap();
    assert_eq!(clean["samples"][0]["model"], "gpt-base");
    assert_eq!(clean["samples"][0]["effectiveModel"], "gpt-fast");
    for hidden in ["原始", "private-synthetic", "合成实名"] {
        assert!(!clean.to_string().contains(hidden));
    }
    for field in ["model", "effectiveModel"] {
        for forged in [
            json!({"name":"原始名称"}),
            json!("https://example.invalid/test"),
            json!("someone@example.invalid"),
        ] {
            let mut wrong = raw.clone();
            wrong["samples"][0][field] = forged;
            assert!(lab::speed::metrics_only(Ok(wrong)).is_err());
        }
    }
}

#[tokio::test]
async fn requested_tier_and_both_values_fit_the_settled_first_view() {
    for (width, height, density) in [
        (920., 620., 1.),
        (920., 620., 1.25),
        (920., 620., 1.5),
        (920., 620., 2.),
        (960., 620., 1.5),
        (1140., 760., 1.5),
    ] {
        let mut t = Check::new().await;
        t.w.size = vec2(width, height);
        t.w.density = Some(density);
        let job = t.confirm();
        t.deliver(&job, Ok(sample(&job)));
        t.w.press_text("请求明细");
        let measure = |t: &mut Check| {
            for _ in 0..36 {
                t.w.idle();
            }
            let viewport = Rect::from_min_size(Pos2::ZERO, t.w.size);
            let frame = t.w.idle();
            let mut cells = Vec::new();
            for shape in &frame.shapes {
                let egui::Shape::Text(label) = &shape.shape else {
                    continue;
                };
                let clip = viewport.intersect(shape.clip_rect);
                for line in &label.galley.rows {
                    let rect = line.rect().translate(label.pos.to_vec2());
                    cells.push((line.text(), rect, clip));
                }
            }
            // 审核排版行盒，而不是只看中心点或凭控件名称判断可见。
            let mut y = 0.;
            for key in [
                "请求明细",
                "选择型号：",
                "基础型号：",
                "最终发出",
                "上游报告",
                "请求档位",
            ] {
                let (_, rect, clip) = cells
                    .iter()
                    .find(|(text, rect, _)| text.starts_with(key) && rect.center().y > y)
                    .expect("明细行缺失");
                assert!(
                    clip.expand(0.5).contains_rect(*rect),
                    "{width}×{height}，倍率 {density}，{key} 被裁切：{rect:?} / {clip:?}"
                );
                y = rect.center().y;
            }
            for value in ["标准", "Fast"] {
                assert!(
                    cells.iter().any(|(text, rect, clip)| text == value
                        && (rect.center().y - y).abs() < 2.
                        && clip.expand(0.5).contains_rect(*rect)),
                    "请求档位未完整显示：{value}"
                );
            }
            for (text, rect, clip) in &cells {
                if text == "上游档位" && rect.center().y > y && rect.top() < clip.bottom() {
                    assert!(
                        clip.expand(0.5).contains_rect(*rect),
                        "不能把截断转移到下一行"
                    );
                }
            }
            y
        };
        let first = measure(&mut t);
        assert!(
            (first - measure(&mut t)).abs() < 0.5,
            "停留时不应发生二次定位"
        );
        t.idle_calls();
        t.w.state.core.close().await;
    }
}
