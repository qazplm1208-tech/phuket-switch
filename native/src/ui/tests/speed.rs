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
    assert!(t.visible().contains("612 ms"), "只保留最近两份");
    t.w.press_text("清空结果");
    assert!(t.visible().contains("尚未开始测试"));
    t.idle_calls();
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
        body.contains("基础 2 次") && body.contains("最多再发 1 次") && body.contains("可能计费")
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
    assert!(t.visible().contains("上次结果") && !t.visible().contains("上一份"));
    let unavailable = t.confirm();
    t.deliver(&unavailable, Err(crate::Error::bad("不应保留的错误正文")));
    let text = t.visible();
    assert!(text.contains("上次结果") && text.contains("没有可核对") && !text.contains("错误正文"));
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
