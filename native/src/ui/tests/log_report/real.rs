//! 正式进程内接口与真实 egui 输入联验。只截取回执再原样交还，不重建正文。
use super::*;

async fn open(t: &mut Check, label: &str) -> String {
    t.w.state.proxy.report_requests = None;
    let (tx, rx) = mpsc::channel();
    let original = std::mem::replace(&mut t.w.state.tx, tx);
    t.click(label);
    t.w.state.tx = original;
    let body = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            while let Ok(reply) = rx.try_recv() {
                let ours = reply.key == crate::ui::log_report::KEY;
                let text = ours.then(|| {
                    assert_eq!(reply.path, PATH);
                    let value = reply.done.as_ref().expect("真实内核未返回范围报告");
                    s(value, "report").to_string()
                });
                t.w.state.tx.send(reply).unwrap();
                if let Some(body) = text {
                    return body;
                }
            }
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
    })
    .await
    .expect("读取合成范围回执超时");
    for _ in 0..5 {
        t.draw();
    }
    t.visible("易读预览");
    t.visible("查看复制原文");
    t.unchanged();
    body
}

fn failure() -> Value {
    let mut row = sample("synthetic-record");
    row["outcome"] = json!("failed");
    row["statusCode"] = json!(429);
    row["retryAfterMs"] = json!(30000);
    row["phuketGroupId"] = json!(45);
    row["clientServiceTier"] = json!("standard");
    row["serviceTier"] = json!("priority");
    row["actualServiceTier"] = json!("default");
    row["error"] = json!("仅合成错因 demo@example.invalid");
    row["requestBody"] = json!("合成输入不可见");
    row
}

#[tokio::test]
async fn local_502_shows_one_reason_and_rejects_forged_result_cells() {
    let mut row = sample("local-502");
    row["statusCode"] = json!(502);
    row["outcome"] = json!("failed");
    row["upstreamStatus"] = json!(200);
    row["error"] = json!("合成私文：上游返回 HTTP 502");
    let mut t = Check::new(vec![row]).await;
    let frame = t.draw();
    visible_ink(&frame, t.w.size, "本机 502 · 失败");
    visible_ink(&frame, t.w.size, "上游 HTTP 200，响应异常");
    visible_ink(&frame, t.w.size, "重发前核对结果和实扣");
    assert!(!texts(&frame).iter().any(|(s, _)| s.contains("合成私文")));
    for invalid in [
        "503 失败 上游 HTTP 200，响应异常",
        "502 失败 上游 HTTP 200，响应异常\n附注",
    ] {
        t.click("预览单条报告");
        let job = t.job("single", 1);
        let mut reply =
            t.w.state
                .core
                .call("GET", PATH, job.params.clone())
                .await
                .unwrap();
        let body = s(&reply, "report");
        let cell = body.lines().last().unwrap().split(" | ").nth(5).unwrap();
        // 旧内核只有笼统的结果格；新旧回执共用相同的校验入口。
        assert!(matches!(
            cell,
            "502 失败 网关或响应异常" | "502 失败 上游 HTTP 200，响应异常"
        ));
        reply["report"] = json!(body.replace(cell, invalid));
        t.send(&job, Ok(reply));
        t.visible("返回的报告与预览范围不符或无效，未复制任何内容。");
        t.click("复制这 1 条");
        t.unchanged();
        t.escape();
    }
    let body = open(&mut t, "预览单条报告").await;
    assert!(!body.contains("合成私文") && !body.contains("上游返回 HTTP 502"));
    t.click("复制这 1 条");
    assert!(t.copies == [body]);
    t.w.state.core.close().await;
}

#[tokio::test]
async fn local_stream_evidence_is_visible_but_never_appended_to_the_report() {
    let mut row = sample("stream-502");
    row.as_object_mut().unwrap().extend(
        json!({
            "statusCode":502,"outcome":"failed","streaming":true,"upstreamStatus":200,
            "transportInterrupted":true,"terminalBeforeDisconnect":true,"retryBlocked":"result",
            "observedOutput":true,"observedToolRequest":true,"observedUsage":true,
            "error":"合成私文：工具已执行、已扣费","body":{"tool":"合成私文工具"}
        })
        .as_object()
        .unwrap()
        .clone(),
    );
    let mut t = Check::new(vec![row.clone()]).await;
    let labels = [
        "上游报完成后断开",
        "重发可能重复操作",
        "已见回复",
        "工具请求（执行未知）",
        "已报用量（实扣待核）",
    ];
    let check = |frame: &egui::FullOutput, size| {
        let mut last = None;
        for name in labels {
            let ink = visible_ink(frame, size, name);
            assert!(!last.is_some_and(|prior: Rect| prior.intersects(ink)));
            last = Some(ink);
        }
        assert!(!texts(frame).iter().any(|(s, _)| s.contains("合成私文")
            || s.contains("已扣费")
            || s.contains("工具已执行")));
    };
    check(&t.draw(), t.w.size);
    t.click("用量与转发详情");
    for _ in 0..12 {
        t.draw();
    }
    let frame = t.draw();
    visible_ink(&frame, t.w.size, "上游报完成不代表客户端已收全");
    visible_ink(&frame, t.w.size, "本次已阻止自动重放");
    let report = open(&mut t, "预览单条报告").await;
    for clue in labels {
        assert!(!report.contains(clue));
    }
    assert!(!report.contains("合成私文") && !report.contains("observed"));
    t.click("复制这 1 条");
    assert!(t.copies == [report]);
    t.copies.clear();
    t.w.state.go_tab(Page::Usage, 2);
    t.draw();
    t.frame(vec![
        Event::PointerMoved(pos2(640., 440.)),
        Event::MouseWheel {
            unit: egui::MouseWheelUnit::Point,
            delta: vec2(0., -2400.),
            modifiers: Modifiers::NONE,
        },
    ]);
    for _ in 0..20 {
        t.draw();
    }
    t.click(&format!(
        "{}\nca11aabb0011",
        time_label(s(&row, "createdAt"))
    ));
    t.visible("本次请求");
    check(&t.draw(), t.w.size);
    t.unchanged();
    t.w.state.core.close().await;
}

#[tokio::test]
async fn repeated_stream_keeps_the_warning_by_the_cause_and_the_first_token_with_the_round() {
    let mut row = sample("two-attempts");
    row.as_object_mut().unwrap().extend(json!({
        "statusCode":502,"outcome":"truncated","attempts":2,"streaming":true,"streamInterrupted":true,
        "transport":"websocket","upstreamTransport":"http","upstreamStatus":200,
        "clientServiceTier":"standard","serviceTier":"default","firstTokenMs":234,
        "observedOutput":true,"observedToolRequest":true,"observedUsage":true,
        "transportInterrupted":true,"terminalBeforeDisconnect":true,"retryBlocked":"result"
    }).as_object().unwrap().clone());
    let mut t = Check::new(vec![row.clone()]).await;
    let check = |frame: &egui::FullOutput, size| {
        let ink = |s| visible_ink(frame, size, s);
        let main = ink("末次尝试 · 上游报完成后断开");
        let risk = ink("重发可能重复操作");
        assert!(main.right() < risk.left() && (main.center().y - risk.center().y).abs() < 2.);
        for signal in ["已见回复", "工具请求（执行未知）", "已报用量（实扣待核）"]
        {
            assert!((ink(signal).center().y - main.center().y).abs() < 2.);
        }
        let wire = ink("WS → HTTP");
        for label in [
            "上游 HTTP 200",
            "客户端/发出档位 标准",
            "上游档位未知",
            "发送 2 次",
            "本轮首字 234 ms",
        ] {
            assert!((ink(label).center().y - wire.center().y).abs() < 2.);
        }
        assert!(!texts(frame).iter().any(|(s, _)| s.contains("上游 未知")));
    };
    check(&t.draw(), t.w.size);
    t.w.state.go_tab(Page::Usage, 2);
    t.draw();
    t.frame(vec![
        Event::PointerMoved(pos2(640., 440.)),
        Event::MouseWheel {
            unit: egui::MouseWheelUnit::Point,
            delta: vec2(0., -2400.),
            modifiers: Modifiers::NONE,
        },
    ]);
    for _ in 0..20 {
        t.draw();
    }
    t.click(&format!(
        "{}\nca11aabb0011",
        time_label(s(&row, "createdAt"))
    ));
    t.visible("本次请求");
    check(&t.draw(), t.w.size);
    t.unchanged();
    t.w.state.core.close().await;
}

#[tokio::test]
async fn tier_changes_stay_distinct_and_a_round_token_is_not_last_attempt_output() {
    let mut row = sample("earlier-token");
    row.as_object_mut().unwrap().extend(
        json!({
            "statusCode":502,"outcome":"failed","attempts":2,"firstTokenMs":88,
            "failureStage":"before_headers","retryBlocked":"uncertain",
            "clientServiceTier":"priority","serviceTier":"standard","actualServiceTier":"flex"
        })
        .as_object()
        .unwrap()
        .clone(),
    );
    let mut t = Check::new(vec![row]).await;
    let frame = t.draw();
    for name in [
        "末次尝试 · 未取到响应头，送达未知",
        "本轮首字 88 ms",
        "客户端档位 Fast",
        "本机目标档位 标准",
        "本轮上游档位 Flex",
        "尝试 2 次",
    ] {
        visible_ink(&frame, t.w.size, name);
    }
    assert!(!texts(&frame).iter().any(|(s, _)| {
        ["上游 HTTP", "已见回复", "工具请求", "已报用量"]
            .iter()
            .any(|key| s.contains(key))
    }));
    t.unchanged();
    t.w.state.core.close().await;
}

#[tokio::test]
async fn unconfirmed_gateway_uses_attempt_terms_without_rewriting_the_receipt() {
    for (stage, n, cause) in [
        ("connect_failed", 1, "未建立上游连接"),
        ("connect_failed", 2, "未建立上游连接"),
        ("before_headers", 1, "未取到响应头，送达未知"),
        ("before_headers", 2, "未取到响应头，送达未知"),
        ("old_unknown", 1, "无法确认上游状态"),
    ] {
        let mut row = json!({"id":"local","model":"qa-local","appType":"codex","inference":true,
            "transport":"websocket","upstreamTransport":"http","attempts":n,"statusCode":502,
            "failureStage":stage,"outcome":"failed","serviceTier":"priority","clientServiceTier":"priority",
            "latencyMs":848,"error":"上游返回 HTTP 502，合成反例"});
        if n > 1 {
            row["firstTokenMs"] = json!(88);
            row["inputTokens"] = json!(50);
        }
        let mut t = Check::new(vec![row.clone()]).await;
        let frame = t.draw();
        visible_ink(&frame, t.w.size, &format!("尝试 {n} 次"));
        visible_ink(&frame, t.w.size, "本机目标档位 Fast");
        assert!(texts(&frame).iter().any(|(v, _)| v.contains(cause)));
        assert!(
            !texts(&frame)
                .iter()
                .any(|(v, _)| v.starts_with("发送 ") || v.contains("发出档位"))
        );
        let body = open(&mut t, "预览单条报告").await;
        let current = t.draw();
        visible_ink(&current, t.w.size, &format!("尝试次数{n}"));
        let labels = texts(&current);
        assert!(labels.iter().any(|(v, _)| v.contains("本机目标档位 Fast")));
        // 口径说明本身以“发送次数”开头；只允许这一整句，不能误把数字标签放回去。
        let notice =
            "发送次数按尝试计，不代表送达或扣费。502 描述末次尝试，首字耗时可能来自此前的尝试。";
        assert_eq!(
            labels.iter().filter(|(text, _)| text == notice).count(),
            usize::from(body.contains(notice))
        );
        assert!(!labels.iter().any(|(v,_)| (v.starts_with("发送次数") && v!=notice) || v.contains("发出 Fast")));
        let cells = body
            .lines()
            .last()
            .unwrap()
            .trim_matches('|')
            .split('|')
            .map(str::trim)
            .collect::<Vec<_>>();
        assert_eq!(cells.len(), 9);
        assert!(cells[4].contains("发出 Fast"));
        assert_eq!(cells[6], n.to_string());
        assert_eq!(cells[8], if n == 2 { "848 / 88" } else { "848 / —" });
        t.click("查看复制原文");
        assert!(texts(&t.draw()).iter().any(|(s, _)| s == &body));
        t.click("复制这 1 条");
        assert!(t.copies == [body] && t.w.state.data("logs")["items"][0] == row);
        t.w.state.core.close().await;
    }
}

#[tokio::test]
async fn generic_gateway_attempt_is_not_model_connection_evidence() {
    for kind in ["文件", "其他"] {
        let mut row = sample("generic-failure");
        row["inference"] = json!(false);
        row["failureStage"] = json!("connect_failed");
        row["statusCode"] = json!(502);
        row["outcome"] = json!("failed");
        row["serviceTier"] = json!("standard");
        if kind == "文件" {
            row["fileAction"] = json!("content");
        }
        let mut t = Check::new(vec![row]).await;
        t.visible("尝试 1 次");
        assert!(
            !texts(&t.draw())
                .iter()
                .any(|(v, _)| v.contains("未建立上游连接"))
        );
        let raw = open(&mut t, "预览单条报告").await;
        assert!(raw.contains("502 失败 网关或响应异常") && !raw.contains("未建立上游连接"));
        let frame = t.draw();
        visible_ink(&frame, t.w.size, "尝试次数1");
        assert!(
            texts(&frame)
                .iter()
                .any(|(v, _)| v.contains("本机目标档位 标准"))
        );
        t.unchanged();
        t.w.state.core.close().await;
    }
}

#[tokio::test]
async fn model_labels_stay_with_their_safe_values() {
    let name = "qa-orchid-standard-multilingual-draft-reasoning-long-tail-south-018";
    let mut row = sample("model-names");
    row["model"] = json!(name);
    row["effectiveModel"] = json!(name);
    row["attempts"] = json!(2);
    let mut t = Check::new(vec![row.clone()]).await;
    t.click("用量与转发详情");
    let frame = t.draw();
    visible_ink(&frame, t.w.size, &format!("请求 / 本机末次选用  {name}"));
    assert_eq!(
        texts(&frame)
            .iter()
            .map(|(s, _)| s.matches(name).count())
            .sum::<usize>(),
        1
    );

    let alias = "pks-ag-north-qa-orchid-example-1324abcd1324abcd";
    let target = format!("vendor/qa-{}south-018", "long-name-".repeat(18));
    row["model"] = json!(alias);
    row["effectiveModel"] = json!(target);
    row["reportedModel"] = json!("合成响应字段不应显示");
    t.w.state.put("logs", json!({"items":[row],"total":1}));
    t.click("用量与转发详情");
    let frame = t.draw();
    for (label, value) in [("请求别名", alias), ("本机末次选用", target.as_str())] {
        let field = format!("{label}  {value}");
        let area = visible_ink(&frame, t.w.size, &field);
        let first = frame
            .shapes
            .iter()
            .find_map(|shape| match &shape.shape {
                egui::Shape::Text(text) if text.galley.text() == field => {
                    Some(text.galley.rows[0].glyphs.len())
                }
                _ => None,
            })
            .unwrap();
        assert!(
            first > label.chars().count() + 2,
            "标签不能留在前一行：{area:?}"
        );
    }
    assert!(
        !texts(&frame)
            .iter()
            .any(|(s, _)| s.contains("实际模型") || s.contains("合成响应字段"))
    );
    t.unchanged();
    t.w.state.core.close().await;
}

#[tokio::test]
async fn preset_models_and_cancelled_routes_do_not_claim_a_dispatch() {
    for (attrs, expected) in [
        (
            json!({"attempts":null,"effectiveModel":"qa-orchid","providerId":null,"outcome":null,"statusCode":null}),
            "请求模型  qa-orchid",
        ),
        (
            json!({"attempts":0,"outcome":"not_sent","effectiveModel":"qa-local"}),
            "本机目标  qa-local",
        ),
        (
            json!({"attempts":1,"outcome":"cancelled","effectiveModel":"qa-local"}),
            "本机目标  qa-local",
        ),
        (
            json!({"attempts":1,"outcome":"not_sent","effectiveModel":"qa-local"}),
            "本机目标  qa-local",
        ),
        (
            json!({"attempts":0,"model":null,"effectiveModel":null}),
            "模型  未记录",
        ),
        (
            json!({"attempts":0,"model":"qa@private.invalid","effectiveModel":"https://private.invalid/model"}),
            "模型  已隐藏",
        ),
    ] {
        let mut row = sample("preset");
        row["inference"] = json!(true);
        row["serviceTier"] = json!("priority");
        row.as_object_mut()
            .unwrap()
            .extend(attrs.as_object().unwrap().clone());
        let mut t = Check::new(vec![row]).await;
        t.click("用量与转发详情");
        let frame = t.draw();
        visible_ink(&frame, t.w.size, expected);
        assert!(!texts(&frame).iter().any(|(s, _)| {
            ["实际模型", "发出档位", "本机选用", "private.invalid"]
                .iter()
                .any(|v| s.contains(v))
                || s.starts_with("发送 ")
        }));
        t.unchanged();
        t.w.state.core.close().await;
    }
}

#[tokio::test]
async fn approved_body_is_the_exact_reply_and_all_nine_fields_are_readable() {
    let mut t = Check::new(vec![failure(), sample("other")]).await;
    t.click("失败或断流");
    let body = open(&mut t, OPEN).await;
    let shown = texts(&t.draw());
    let values: Vec<_> = body
        .lines()
        .last()
        .unwrap()
        .trim_matches('|')
        .split('|')
        .map(str::trim)
        .collect();
    assert_eq!(values.len(), 9);
    let names = [
        "",
        "客户端与通道",
        "会话 / 模型",
        "连接",
        "档位",
        "",
        "发送次数",
        "重试与回退",
        "总耗时 / 首字（ms）",
    ];
    for (name, value) in names.into_iter().zip(values) {
        assert!(
            shown.iter().any(|(text, rect)| text.contains(name)
                && text.contains(value)
                && Rect::from_min_size(Pos2::ZERO, t.w.size).contains_rect(*rect)),
            "单条易读预览缺少字段：{name}"
        );
    }
    let generation = body.lines().find(|s| s.starts_with("生成于 ")).unwrap();
    assert_eq!(
        shown.iter().filter(|(s, _)| s.contains("生成于 ")).count(),
        1
    );
    t.visible(generation);
    t.visible("429 失败 限流");
    t.visible("UTC");
    assert!(
        shown
            .iter()
            .any(|(s, _)| s.contains("限流等待 30000 ms（30 秒）"))
    );
    assert!(!body.contains("（30 秒）"));
    assert!(
        !shown
            .iter()
            .any(|(s, _)| matches!(s.as_str(), "到末条" | "回顶部" | "下一条异常"))
    );
    t.visible("复制当前 1 条");
    assert!(
        ![
            "qa-orchid",
            "ca11aabb0011",
            "合成错因",
            "demo@example",
            "合成输入"
        ]
        .iter()
        .any(|name| body.contains(name))
    );
    t.click("查看复制原文");
    let raw = texts(&t.draw());
    assert!(raw.iter().any(|(s, _)| s.as_bytes() == body.as_bytes()));
    assert_eq!(raw.iter().filter(|(s, _)| s.contains("生成于 ")).count(), 1);
    t.click("易读预览");
    t.visible("429 失败 限流");
    t.unchanged();
    t.w.state
        .put("logs", json!({"items":[sample("replacement")],"total":1}));
    t.click("复制当前 1 条");
    assert!(t.copies == [body]);
    println!(
        "正式接口：9 列值均在小窗可见，生成时间一处，回执、绘制原文及唯一一次确认输出逐字节相等。"
    );
    assert!(t.w.state.core.db.snapshot().unwrap().is_empty());
    t.w.state.core.close().await;
}

#[tokio::test]
async fn single_from_log_or_usage_replaces_detail_and_returns_to_the_same_row() {
    let row = failure();
    let mut t = Check::new(vec![row.clone()]).await;
    let report = open(&mut t, "预览单条报告").await;
    assert!(report.contains("单条请求"));
    t.escape();
    t.w.state.go_tab(Page::Usage, 2);
    t.draw();
    t.frame(vec![
        Event::PointerMoved(pos2(640., 440.)),
        Event::MouseWheel {
            unit: egui::MouseWheelUnit::Point,
            delta: vec2(0., -2400.),
            modifiers: Modifiers::NONE,
        },
    ]);
    for _ in 0..20 {
        t.draw();
    }
    let when = format!("{}\nca11aabb0011", time_label(s(&row, "createdAt")));
    let original = t.visible(&when);
    t.click(&when);
    t.visible("本次请求");
    let first = open(&mut t, "预览单条报告").await;
    assert!(first.contains("单条请求") && first.contains("429 失败 限流"));
    assert!(!texts(&t.draw()).iter().any(|(s, _)| s == "本次请求"));
    t.escape();
    t.visible("本次请求");
    t.unchanged();
    let again = open(&mut t, "预览单条报告").await;
    t.click("复制这 1 条");
    assert!(t.copies == [again]);
    t.visible("本次请求");
    t.click("关闭");
    assert_eq!(t.visible(&when), original);
    t.w.state.core.close().await;
}

#[tokio::test]
async fn annotated_scope_receipts_keep_exact_bytes_and_cannot_fall_back_to_raw() {
    const NOTE: &str =
        "所有时间为 UTC。代号只在本报告内有效。未包含账号、地址、密钥、对话正文及原始错误文本。";
    const EXTRA: &str =
        "发送次数按尝试计，不代表送达或扣费。502 描述末次尝试，首字耗时可能来自此前的尝试。";
    for (key, button, confirm) in [
        ("single", "预览单条报告", "复制这 1 条"),
        ("filtered", OPEN, "复制当前 1 条"),
        ("recent", OPEN, "复制最近 1 条"),
    ] {
        let mut row = sample("gateway");
        row["statusCode"] = json!(502);
        row["outcome"] = json!("failed");
        row["attempts"] = json!(2);
        row["failureStage"] = json!("before_headers");
        row["firstTokenMs"] = json!(88);
        let mut t = Check::new(vec![row]).await;
        if key == "filtered" {
            t.click("失败或断流");
        }
        for suffix in ["", EXTRA, " 后缀"] {
            t.click(button);
            let job = t.job(key, 1);
            let mut reply =
                t.w.state
                    .core
                    .call("GET", PATH, job.params.clone())
                    .await
                    .unwrap();
            let raw = s(&reply, "report")
                .replace(EXTRA, "")
                .replace(NOTE, &format!("{NOTE}{suffix}"));
            reply["report"] = json!(raw);
            t.send(&job, Ok(reply));
            if suffix == " 后缀" {
                t.visible("返回的报告与预览范围不符或无效，未复制任何内容。");
                t.click(confirm);
                t.unchanged();
                t.escape();
                continue;
            }
            t.visible("易读预览");
            t.click("查看复制原文");
            assert!(texts(&t.draw()).iter().any(|(s, _)| s == &raw));
            t.unchanged();
            t.click(confirm);
            assert!(t.copies.len() == 1 && t.copies[0].as_bytes() == raw.as_bytes());
            t.copies.clear();
        }
        t.w.state.core.close().await;
    }
}

#[tokio::test]
async fn zero_can_replace_a_recent_report_and_no_copy_survives() {
    let mut rows = vec![failure(); 127];
    rows[99]["statusCode"] = json!(502);
    rows[100]["statusCode"] = json!(503);
    let mut t = Check::new(rows).await;
    t.click("文件");
    t.click(OPEN);
    t.unchanged();
    let body = open(&mut t, "最近记录 · 127 条").await;
    assert!(body.contains("实际收录 100 条") && body.contains("仅含最近 100 条"));
    assert!(body.contains("502 失败 网关或响应异常") && !body.contains("503 失败 暂不可用"));
    let footer = t.visible("复制最近 100 条");
    t.frame(vec![
        Event::PointerMoved(pos2(470., 318.)),
        Event::MouseWheel {
            unit: egui::MouseWheelUnit::Point,
            delta: vec2(0., -32000.),
            modifiers: Modifiers::NONE,
        },
    ]);
    for _ in 0..20 {
        t.draw();
    }
    let tail = t.visible("502 失败 网关或响应异常");
    assert!(t.visible("#100").bottom() < footer.top() && tail.bottom() < footer.top());
    assert_eq!(t.visible("复制最近 100 条"), footer);
    t.visible("最近记录 · 127 条");
    t.visible("仅含最近 100 条");
    println!("正式内核 127 条仅收 100：末行 {tail:?}；确认按钮 {footer:?} 始终在视区。");
    t.click("当前匹配 · 0 条");
    t.visible("当前匹配为 0 条，未生成报告。");
    t.click("复制当前 0 条");
    assert!(!texts(&t.draw()).iter().any(|(s, _)| matches!(
        s.as_str(),
        "易读预览" | "到末条" | "回顶部" | "下一条异常"
    ) || s.contains("429 失败 限流")));
    t.unchanged();
    t.w.state.core.close().await;
}

#[tokio::test]
async fn a_new_column_or_unknown_section_is_displayed_as_inert_complete_text() {
    let mut t = Check::new(vec![failure()]).await;
    for extra in [false, true] {
        t.click(OPEN);
        let job = t.job("recent", 1);
        let mut answer =
            t.w.state
                .core
                .call("GET", PATH, job.params.clone())
                .await
                .unwrap();
        let source = s(&answer, "report");
        let body = if extra {
            format!("{source}\n## [合成链接](local)\n")
        } else {
            source.replace("| 时间 |", "| 未知列 | 时间 |")
        };
        answer["report"] = json!(body);
        t.send(&job, Ok(answer));
        let rendered = texts(&t.draw());
        assert!(rendered.iter().any(|(s, _)| s == &body));
        assert!(!rendered.iter().any(|(s, _)| s == "易读预览"));
        t.escape();
        t.unchanged();
    }
    t.w.state.core.close().await;
}

#[tokio::test]
async fn completed_file_badge_finds_the_same_log_and_preserves_the_receipt() {
    let mut file = sample("file-ok");
    file["appType"] = json!("claude");
    file["inference"] = json!(false);
    file["fileAction"] = json!("list");
    let mut model = sample("ordinary");
    model["model"] = json!("文件处理模型");
    let mut t = Check::new(vec![model, file.clone()]).await;
    t.click("文件");
    t.click(OPEN);
    let job = t.job("filtered", 1);
    assert_eq!(job.params["items"], json!([file]));
    let receipt =
        t.w.state
            .core
            .call("GET", PATH, job.params.clone())
            .await
            .unwrap();
    let original = s(&receipt, "report").to_owned();
    let fields: Vec<_> = original
        .lines()
        .last()
        .unwrap()
        .trim_matches('|')
        .split('|')
        .map(str::trim)
        .collect();
    assert_eq!(fields.len(), 9);
    assert!(fields[1].starts_with("Claude Code（文件） "));
    assert_eq!(fields[5], "200 完成");
    t.send(&job, Ok(receipt));
    let frame = t.draw();
    visible_ink(&frame, t.w.size, "200 代理已读完");
    let (badge, _) = texts(&frame)
        .into_iter()
        .find(|(v, _)| v == "200 代理已读完")
        .expect("易读报告缺少文件终态");
    let word = badge.split_once(' ').unwrap().1.to_owned();
    assert_eq!(word, proxy::status(&file).0);
    t.click("查看复制原文");
    assert!(texts(&t.draw()).iter().any(|(v, _)| v == &original));
    t.unchanged();
    t.click("复制当前 1 条");
    assert!(t.copies == [original]);
    t.copies.clear();
    t.w.press_text("搜索模型、分组、会话、来源或状态码");
    t.frame(vec![Event::Text(word)]);
    t.click(OPEN);
    let again = t.job("filtered", 1);
    assert_eq!(again.params["items"], json!([file]));
    t.unchanged();
    t.w.state.core.close().await;
}

#[tokio::test]
async fn file_completion_is_not_a_model_result_or_an_abnormal_jump() {
    let mut rows = vec![sample("ordinary"); 12];
    rows[0]["model"] = json!("files:content");
    rows[0]["statusCode"] = json!(206);
    rows[1]["model"] = json!("文件");
    rows[2]["inference"] = json!(false);
    rows[4]["fileAction"] = json!("get");
    rows[4]["statusCode"] = json!(504);
    rows[8]["effectiveModel"] = json!("files:upload");
    rows[9]["fileAction"] = json!("get");
    rows[9]["outcome"] = json!("incomplete");
    let mut t = Check::new(rows).await;
    let body = open(&mut t, OPEN).await;
    assert!(body.contains(" | 206 完成 | ") && !body.contains("代理已读完"));
    t.visible("206 代理已读完");
    t.visible("200 完成");
    t.click("下一条异常");
    t.visible("第 5 / 12 条");
    t.visible("504 失败 网关超时");
    t.click("查看复制原文");
    t.click("下一条异常");
    t.click("易读预览");
    t.visible("第 10 / 12 条");
    t.visible("200 未完成");
    t.click("下一条异常");
    t.visible("第 5 / 12 条");
    t.unchanged();
    t.click("复制最近 12 条");
    assert!(t.copies == [body]);
    t.w.state.core.close().await;
}

#[tokio::test]
async fn long_report_uses_actual_rows_in_both_views_and_preserves_approved_bytes() {
    let mut rows = vec![sample("same"); 100];
    rows[1]["outcome"] = json!("cancelled");
    rows[2]["statusCode"] = Value::Null;
    rows[3]["attempts"] = json!(0);
    rows[5]["retryEvents"] = json!(vec![json!({"status":502,"reason":"continuation"}); 29]);
    rows[8] = failure();
    rows[8]["retryAfterMs"] = json!(1250);
    rows[9]["outcome"] = json!("incomplete");
    rows[35]["streamInterrupted"] = json!(true);
    rows[98]["statusCode"] = json!(504);
    rows[99]["statusCode"] = json!(502);
    let mut t = Check::new(rows).await;
    let original = open(&mut t, OPEN).await;
    let footer = t.visible("复制最近 100 条");
    t.visible("UTC");
    t.click("下一条异常");
    t.visible("#09");
    t.visible("第 9 / 100 条");
    assert!(
        texts(&t.draw())
            .iter()
            .any(|(s, _)| s.contains("限流等待 1250 ms（1.25 秒）"))
    );
    t.click("查看复制原文");
    let (_, raw) = texts(&t.draw())
        .into_iter()
        .find(|(s, _)| s == &original)
        .expect("跳转后仍应绘制同一份原文");
    assert!(raw.top() < 0.);
    t.visible("UTC");
    t.click("下一条异常");
    t.click("易读预览");
    assert!(t.visible("#10").top() < 180.);
    for goal in ["#36", "#99", "#100", "#09"] {
        t.click("下一条异常");
        t.visible(goal);
    }
    // 手动滚过第 36 条后应从实际位置继续，而不是从旧高亮的第 9 条倒回。
    t.frame(vec![
        Event::PointerMoved(pos2(550., 360.)),
        Event::MouseWheel {
            unit: egui::MouseWheelUnit::Point,
            delta: vec2(0., -3400.),
            modifiers: Modifiers::NONE,
        },
    ]);
    for _ in 0..20 {
        t.draw();
    }
    t.click("下一条异常");
    t.visible("#99");
    t.click("到末条");
    t.visible("#100");
    t.visible("第 100 / 100 条");
    t.click("查看复制原文");
    let (_, end) = texts(&t.draw())
        .into_iter()
        .find(|(s, _)| s == &original)
        .unwrap();
    assert!(end.bottom() < footer.top() && end.top() < raw.top());
    t.click("回顶部");
    let (_, start) = texts(&t.draw())
        .into_iter()
        .find(|(s, _)| s == &original)
        .unwrap();
    assert!(start.top() > t.visible("UTC").bottom());
    t.click("易读预览");
    t.visible("#01");
    // 把易读首项、原文首项分别滚到只剩后半。切换前后第一个完整标题都是第 2 条。
    for raw in [false, true] {
        let f = t.draw();
        let text = if raw { original.as_str() } else { "#01" };
        let (top, block) = f
            .shapes
            .iter()
            .find_map(|s| {
                let egui::Shape::Text(g) = &s.shape else {
                    return None;
                };
                (g.galley.text() == text).then_some((s.clip_rect.top(), g))
            })
            .expect("未找到完整报告或首个记录标题");
        let middle = if raw {
            let mut ends = block
                .galley
                .rows
                .iter()
                .filter(|r| r.ends_with_newline)
                .skip(original.lines().count() - 100 - 1);
            block.pos.y
                + (ends.next().unwrap().rect().bottom() + ends.next().unwrap().rect().bottom()) / 2.
        } else {
            (block.pos.y + label(&f, "#02").top()) / 2.
        };
        t.frame(vec![
            Event::PointerMoved(pos2(550., 360.)),
            Event::MouseWheel {
                unit: egui::MouseWheelUnit::Point,
                delta: vec2(0., top - middle),
                modifiers: Modifiers::NONE,
            },
        ]);
        for _ in 0..20 {
            t.draw();
        }
        t.visible("第 2 / 100 条");
        t.click(if raw {
            "易读预览"
        } else {
            "查看复制原文"
        });
        t.visible("第 2 / 100 条");
        t.click("回顶部");
    }
    assert_eq!(t.visible("复制最近 100 条"), footer);
    t.unchanged();
    t.click("复制最近 100 条");
    assert!(t.copies == [original]);
    println!("实际回执：变高行与相邻异常按 9 → 10 → 36 → 99 → 100 → 9 定位，原文与复制一致。");
    t.w.state.core.close().await;
}

#[tokio::test]
async fn manual_scope_changes_keep_raw_mode_but_restart_at_the_first_row() {
    let mut rows = vec![failure(); 39];
    rows[..8].fill(sample("local"));
    let mut t = Check::new(rows).await;
    t.click("完成");
    let first = open(&mut t, OPEN).await;
    t.click("查看复制原文");
    assert!(texts(&t.draw()).iter().any(|(s, _)| s == &first));
    let recent = open(&mut t, "最近记录 · 39 条").await;
    t.visible("第 1 / 39 条");
    assert!(label(&t.draw(), &recent).top() > t.visible("UTC").bottom());
    t.click("到末条");
    t.visible("第 39 / 39 条");
    assert!(label(&t.draw(), &recent).top() < 0.);
    let current = open(&mut t, "当前匹配 · 8 条").await;
    t.visible("第 1 / 8 条");
    assert!(label(&t.draw(), &current).top() > t.visible("UTC").bottom());
    assert!(!texts(&t.draw()).iter().any(|(s, _)| s == &recent));
    t.click("复制当前 8 条");
    assert!(t.copies == [current]);
    t.w.state.core.close().await;
}

#[tokio::test]
async fn unavailable_or_fallback_previews_cannot_pass_on_a_raw_preference() {
    let mut t = Check::new(vec![sample("local"), failure()]).await;
    t.click("完成");
    for step in 0..4 {
        let body = open(&mut t, OPEN).await;
        t.visible("#01");
        t.click("查看复制原文");
        let (tx, rx) = mpsc::channel();
        t.w.state.proxy.report_requests = Some(tx);
        t.jobs = rx;
        t.click("最近记录 · 2 条");
        let pending = t.job("recent", 2);
        t.visible("正在生成预览…");
        assert!(!texts(&t.draw()).iter().any(|(s, _)| s == &body));
        t.click("复制最近 2 条");
        t.unchanged();
        match step {
            0 => {
                t.w.state.cache.remove(crate::ui::log_report::KEY);
                t.visible("暂时无法生成指定范围的报告，请关闭后重试。");
                t.send(&pending, Ok(fixture(&pending)));
                t.click("复制最近 2 条");
                t.unchanged();
            }
            1 => {
                t.ready(&pending);
            }
            2 => {
                t.send(&pending, Err(crate::Error::missing("旧版不支持")));
                t.visible("此版本无法生成指定范围的报告。未复制任何内容。");
            }
            _ => {
                t.w.state
                    .put("auth", json!({"authenticated":true,"account":{"id":21}}));
                t.send(&pending, Ok(fixture(&pending)));
                t.unchanged();
                assert!(t.w.state.proxy.report.is_none());
                break;
            }
        }
        open(&mut t, "当前匹配 · 1 条").await;
        t.visible("#01");
        t.click("查看复制原文");
        t.escape();
        t.unchanged();
    }
    t.w.state.core.close().await;
}

#[tokio::test]
async fn hovering_the_report_scrollbar_keeps_the_duration_column_clear() {
    let mut row = sample("local");
    row["latencyMs"] = json!(2200);
    row["firstTokenMs"] = json!(200);
    let mut t = Check::new(vec![row; 8]).await;
    let body = open(&mut t, OPEN).await;
    t.frame(vec![
        Event::PointerMoved(pos2(550., 360.)),
        Event::MouseWheel {
            unit: egui::MouseWheelUnit::Point,
            delta: vec2(0., -205.),
            modifiers: Modifiers::NONE,
        },
    ]);
    let mut before = None;
    for _ in 0..2 {
        for _ in 0..12 {
            t.draw();
        }
        let frame = t.draw();
        let timing = visible_ink(&frame, t.w.size, "总耗时 / 首字（ms）2200 / 200");
        let bar = frame
            .shapes
            .iter()
            .rev()
            .find_map(|shape| match &shape.shape {
                egui::Shape::Rect(r)
                    if r.rect.right() > t.w.size.x * 0.8
                        && (0.5..=16.).contains(&r.rect.width())
                        && r.rect.height() > 18. =>
                {
                    Some(r.rect)
                }
                _ => None,
            })
            .expect("滚动后的报告应有滑块");
        assert!(
            timing.right() + 2. <= bar.left(),
            "耗时与滑块重叠：{timing:?} / {bar:?}"
        );
        if let Some((right, width)) = before {
            assert_eq!(right, timing.right());
            assert!(bar.width() > width, "悬停应覆盖滑块展开状态");
        }
        before = Some((timing.right(), bar.width()));
        t.frame(vec![Event::PointerMoved(bar.center())]);
    }
    t.click("复制最近 8 条");
    assert!(t.copies == [body]);
    t.w.state.core.close().await;
}

#[tokio::test]
async fn no_failure_does_not_offer_a_false_jump_and_reopening_starts_fresh() {
    let mut rows = vec![sample("test"); 28];
    rows[4]["retryEvents"] = json!([{"status":502,"reason":"retry"}]);
    rows[7]["outcome"] = json!("cancelled");
    rows[8]["statusCode"] = Value::Null;
    rows[20]["outcome"] = json!("not_sent");
    let mut t = Check::new(rows).await;
    open(&mut t, OPEN).await;
    assert!(!texts(&t.draw()).iter().any(|(s, _)| s == "下一条异常"));
    t.click("到末条");
    t.visible("#28");
    t.escape();
    t.unchanged();
    open(&mut t, OPEN).await;
    t.visible("#01");
    t.escape();
    t.unchanged();
    t.w.state.core.close().await;
}

#[tokio::test]
async fn short_and_boundary_windows_keep_both_modes_index_and_confirmation_apart() {
    let mut t = Check::new(vec![failure(); 100]).await;
    let body = open(&mut t, OPEN).await;
    for width in [480., 400., 360.] {
        t.w.size = vec2(width, 500.);
        for _ in 0..4 {
            t.draw();
        }
        let frame = t.draw();
        let ink = |s: &str| visible_ink(&frame, t.w.size, s);
        assert!(!ink("Phuket Switch 故障报告").intersects(ink("生成于 ")));
        assert!(
            !ink("429 失败 限流")
                .expand(3.)
                .intersects(ink("总耗时 / 首字"))
        );
    }
    t.w.size = vec2(920., 620.);
    t.draw();
    t.click("到末条");
    for (w, h) in [
        (666., 420.),
        (665., 420.),
        (614., 414.),
        (480., 320.),
        (400., 300.),
    ] {
        t.w.size = vec2(w, h);
        for mode in ["查看复制原文", "易读预览"] {
            for _ in 0..4 {
                t.draw();
            }
            let switch = t.visible(mode);
            let index = t.visible("第 100 / 100 条");
            let cancel = t.visible("取消");
            let copy = t.visible("复制最近 100 条");
            assert!(!switch.intersects(index) && !cancel.intersects(copy));
            assert!(switch.bottom() < copy.top() && index.bottom() < copy.top());
            t.click(mode);
            t.visible("第 100 / 100 条");
            t.unchanged();
        }
    }
    t.click("复制最近 100 条");
    assert!(t.copies == [body]);
    t.w.state.core.close().await;
}

#[tokio::test]
async fn private_stop_reasons_require_a_click() {
    for (outcome, attempts, code, title) in [
        ("cancelled", 1, 499, "取消原文 · 仅本机"),
        ("cancelled", 1, 502, "取消原文 · 仅本机"),
        ("not_sent", 0, 502, "未发送原文 · 仅本机"),
        ("failed", 0, 409, "未发送原文 · 仅本机"),
    ] {
        let mut row = sample("stop");
        row["outcome"] = json!(outcome);
        row["attempts"] = json!(attempts);
        row["statusCode"] = json!(code);
        row["retryBlocked"] = json!("result");
        row["upstreamStatus"] = json!(502);
        row["failureStage"] = json!("upstream_status");
        row["error"] = json!(
            "客户端已取消请求。\n仅合成本机普通句。Authorization: Bearer demo-f37-only\nhttps://demo.invalid/note"
        );
        let mut t = Check::new(vec![row.clone()]).await;
        let has = |frame: &egui::FullOutput, word: &str| {
            texts(frame).iter().any(|(s, _)| s.contains(word))
        };
        let point = t.visible("查看脱敏原文").center();
        for _ in 0..5 {
            assert!(!has(&t.frame(vec![Event::PointerMoved(point)]), "仅合成"));
        }
        if code == 502 {
            t.visible("无法据此确认上游故障");
            assert!(has(&t.draw(), "记录码 502"));
            assert!(!has(&t.draw(), "上游返回 HTTP 502"));
        }
        t.click("用量与转发详情");
        assert!(!has(&t.draw(), "已产生输出"));
        t.visible("本次已阻止自动重放。");
        t.click("查看脱敏原文");
        assert!(t.copies.is_empty(), "点击查看不应复制");
        let frame = t.frame(vec![Event::Copy]);
        assert!(t.copies.is_empty(), "仅查看的正文不应响应复制");
        assert!(has(&frame, title) && has(&frame, "仅合成本机普通句") && has(&frame, "[已隐藏]"));
        assert!(!has(&frame, "demo-f37") && !has(&frame, "demo.invalid"));
        t.unchanged();
        let body = open(&mut t, "预览单条报告").await;
        assert!(!has(&t.draw(), "仅合成"));
        for word in [title, "仅合成", "demo.invalid", "demo-f37", "Bearer"] {
            assert!(!body.contains(word));
        }
        t.click("复制这 1 条");
        assert!(t.copies == [body] && t.w.state.data("logs")["items"][0] == row);
        assert!(!has(&t.draw(), "仅合成"));
        t.w.state.core.close().await;
    }
}

#[tokio::test]
async fn only_exact_stop_hints_remain_inline_and_other_errors_keep_their_cause() {
    let mut t = Check::new(vec![]).await;
    for (code, text) in [
        (499, "客户端已取消请求。"),
        (499, "客户端已断开连接。"),
        (503, "当前协议没有可用的供应商。"),
        (
            503,
            "未配置 UltraFast 专属供应商，请先绑定 UltraFast 分组。",
        ),
        (503, "未配置仅 Astra 专属供应商，请先绑定 Only astra 分组。"),
        (400, "无法续接上轮响应，请使用完整上下文重新发送。"),
        (400, "此聚合模型已失效，请刷新目录后重新选择。"),
        (404, "当前线路未启用聚合压缩接口。"),
    ] {
        let mut row = sample("action");
        row["attempts"] = json!(if code == 499 { 1 } else { 0 });
        row["statusCode"] = json!(code);
        row["error"] = json!(text);
        t.w.state.put("logs", json!({"items":[row],"total":1}));
        t.visible(text);
        assert!(!texts(&t.draw()).iter().any(|(v, _)| v == "查看脱敏原文"));
        row["error"] = json!(format!("{text}合成附句"));
        t.w.state.put("logs", json!({"items":[row],"total":1}));
        t.visible("查看脱敏原文");
        assert!(!texts(&t.draw()).iter().any(|(v, _)| v.contains("合成附句")));
    }
    let mut row = sample("protocol");
    row["statusCode"] = json!(400);
    row["outcome"] = json!("failed");
    row["error"] = json!("这个接口缺少请求上下文。");
    t.w.state.put("logs", json!({"items":[row],"total":1}));
    t.visible("这个接口缺少请求上下文。");
    row["statusCode"] = json!(502);
    row["upstreamStatus"] = json!(502);
    row["failureStage"] = json!("upstream_status");
    t.w.state.put("logs", json!({"items":[row],"total":1}));
    t.visible("上游返回 HTTP 502");
    assert!(
        !texts(&t.draw())
            .iter()
            .any(|(v, _)| v == "查看脱敏原文" || v.contains("这个接口缺少"))
    );
    t.unchanged();
    t.w.state.core.close().await;
}

#[tokio::test]
async fn rate_limit_free_text_needs_a_local_click_and_cannot_follow_a_report() {
    let mut row = failure();
    row["error"] = json!(format!(
        "普通前句甲。Authorization: Bearer mock-only-77；https://test.invalid/hidden；qa@test.invalid\n{}保留尾句乙。",
        "合成说明。".repeat(55)
    ));
    let mut t = Check::new(vec![row.clone()]).await;
    let contains =
        |frame: &egui::FullOutput, word: &str| texts(frame).iter().any(|(s, _)| s.contains(word));
    t.visible("429 · 失败");
    t.visible("请求限流");
    t.visible("上游建议等待 30.00 s");
    let point = t.visible("查看脱敏原文").center();
    for _ in 0..6 {
        let frame = t.frame(vec![Event::PointerMoved(point)]);
        assert!(!contains(&frame, "普通前句甲"));
    }
    t.click("用量与转发详情");
    assert!(!contains(&t.draw(), "普通前句甲"));
    t.click("查看脱敏原文");
    let frame = t.draw();
    for visible in ["限流原文 · 仅本机", "普通前句甲", "保留尾句乙", "[已隐藏]"]
    {
        assert!(contains(&frame, visible));
    }
    for private in ["mock-only-77", "test.invalid", "/hidden", "Bearer"] {
        assert!(!contains(&frame, private));
    }
    t.unchanged();
    t.escape();
    assert!(!contains(&t.draw(), "普通前句甲"));
    t.click("查看脱敏原文");
    let report = open(&mut t, OPEN).await;
    assert!(report.contains("429 失败 限流") && report.contains("限流等待 30000 ms"));
    for marker in [
        "普通前句甲",
        "保留尾句乙",
        "限流原文 · 仅本机",
        "test.invalid",
    ] {
        assert!(!report.contains(marker) && !contains(&t.draw(), marker));
    }
    t.click("复制最近 1 条");
    assert!(t.copies == [report] && t.w.state.data("logs")["items"][0] == row);
    assert!(!contains(&t.draw(), "普通前句甲"));
    t.w.state.core.close().await;
}

#[tokio::test]
async fn limit_popup_marks_only_its_own_row_even_within_the_same_second() {
    let mut a = failure();
    a["retryAfterMs"] = Value::Null;
    a["createdAt"] = json!("2026-12-29T23:13:45Z");
    a["error"] = json!("合成甲文");
    let mut b = a.clone();
    b["createdAt"] = json!("2026-12-30T07:13:45.935+08:00");
    b["error"] = json!("合成乙文");
    let stamp = time_label(s(&a, "createdAt"));
    assert_eq!(stamp, time_label(s(&b, "createdAt")));
    let clock = stamp.split_once(' ').unwrap().1;
    let mut t = Check::new(vec![a, b]).await;
    // 两条记录同名同秒，前后点不同的入口，始终只有当前行可以直接收起。
    for (first, shown, hidden) in [
        (true, "合成甲文", "合成乙文"),
        (false, "合成乙文", "合成甲文"),
        (true, "合成甲文", "合成乙文"),
    ] {
        t.click("查看脱敏原文");
        let frame = t.draw();
        let ink = |s: &str| visible_ink(&frame, t.w.size, s);
        let active = ink("收起脱敏原文");
        let other = ink("查看脱敏原文");
        assert_eq!(active.top() < other.top(), first);
        assert!(!texts(&frame).iter().any(|(s, _)| s.contains(hidden)));
        let title = ink("限流原文 · 仅本机");
        let time = ink(clock);
        let close = ink("收起原文");
        assert!(active.right().max(other.right()) + 8. <= title.left());
        assert!(title.right() + 4. <= time.left() && time.right() + 8. <= close.left());
        assert!((time.center().y - title.center().y).abs() < 4.);
        assert!(ink(shown).top() > title.bottom());
    }
    t.click("收起脱敏原文");
    assert!(!texts(&t.draw()).iter().any(|(s, _)| s.contains("合成甲文")));
    t.unchanged();
    t.w.state.core.close().await;
}

#[tokio::test]
async fn limit_popup_does_not_guess_a_clock_from_invalid_or_missing_time() {
    let mut t = Check::new(vec![]).await;
    for stamp in [json!("无效值 07:13:45"), json!("07:13:45"), Value::Null] {
        let mut row = failure();
        row["createdAt"] = stamp;
        t.w.state.put("logs", json!({"items":[row],"total":1}));
        t.click("查看脱敏原文");
        let frame = t.draw();
        let title = visible_ink(&frame, t.w.size, "限流原文 · 仅本机");
        let close = visible_ink(&frame, t.w.size, "收起原文");
        assert!(!texts(&frame).iter().any(|(s, r)| {
            r.left() > title.right()
                && r.right() < close.left()
                && (r.center().y - title.center().y).abs() < 4.
                && s.contains(':')
        }));
        t.escape();
    }
    t.unchanged();
    t.w.state.core.close().await;
}

#[tokio::test]
async fn waited_limit_popup_leaves_the_single_report_reachable_in_usage() {
    let mut row = failure();
    row["error"] = json!("合成长文，只在本机查看。\n".repeat(26));
    let mut t = Check::new(vec![row.clone()]).await;
    t.w.state.go_tab(Page::Usage, 2);
    t.draw();
    t.frame(vec![
        Event::PointerMoved(pos2(640., 440.)),
        Event::MouseWheel {
            unit: egui::MouseWheelUnit::Point,
            delta: vec2(0., -2400.),
            modifiers: Modifiers::NONE,
        },
    ]);
    for _ in 0..20 {
        t.draw();
    }
    t.click(&format!(
        "{}\nca11aabb0011",
        time_label(s(&row, "createdAt"))
    ));
    t.visible("上游建议等待 30.00 s");
    t.click("查看脱敏原文");
    let frame = t.draw();
    let close = visible_ink(&frame, t.w.size, "收起原文");
    let preview = visible_ink(&frame, t.w.size, "预览单条报告");
    assert!(close.right() + 12. <= preview.left());
    let report = open(&mut t, "预览单条报告").await;
    assert!(report.contains("429 失败 限流") && !report.contains("合成长文"));
    assert!(!texts(&t.draw()).iter().any(|(s, _)| s.contains("合成长文")));
    t.unchanged();
    t.w.state.core.close().await;
}

#[tokio::test]
async fn rate_limit_disclosure_is_bound_to_one_snapshot_and_keeps_exact_standard_reasons() {
    let mut a = failure();
    a["error"] = json!("该组每分钟请求数超限，请在 30 秒后重试。\n合成后缀甲");
    let mut b = a.clone();
    b["error"] = json!("合成后缀乙");
    let mut t = Check::new(vec![a.clone()]).await;
    let closed = |t: &mut Check| {
        assert!(!texts(&t.draw()).iter().any(|(s, _)| s.contains("合成后缀")));
        t.unchanged();
    };
    closed(&mut t);
    t.click("查看脱敏原文");
    assert!(
        texts(&t.draw())
            .iter()
            .any(|(s, _)| s.contains("合成后缀甲"))
    );
    t.w.state.put("logs", json!({"items":[b],"total":1}));
    closed(&mut t);
    let pos = t.visible("查看脱敏原文").center();
    for pressed in [true, false] {
        if !pressed {
            t.w.state.put("logs", json!({"items":[a],"total":1}));
        }
        t.frame(vec![
            Event::PointerMoved(pos),
            Event::PointerButton {
                pos,
                button: PointerButton::Primary,
                pressed,
                modifiers: Modifiers::NONE,
            },
        ]);
    }
    closed(&mut t);
    for (input, expected) in [
        (
            "该组每分钟请求数超限，请在30秒后重试。",
            "该组每分钟请求数超限。",
        ),
        ("连接等待 30 秒后中断。", "连接等待 30 秒后中断。"),
        ("上游请求限流（429）。", "上游请求限流（429）。"),
    ] {
        a["error"] = json!(input);
        t.w.state.put("logs", json!({"items":[a],"total":1}));
        t.visible(expected);
        t.visible("上游建议等待 30.00 s");
        assert!(!texts(&t.draw()).iter().any(|(s, _)| s == "查看脱敏原文"));
    }
    t.w.state.core.close().await;
}

#[tokio::test]
async fn adjacent_waited_popups_leave_both_buttons_and_the_report_in_reach() {
    let mut a = failure();
    a["error"] = json!("合成第一行的普通描述。".repeat(5));
    let mut b = a.clone();
    b["retryAfterMs"] = json!(4500);
    b["error"] = json!("合成第二行的普通描述。");
    let mut t = Check::new(vec![a, b]).await;
    t.click("查看脱敏原文");
    for (expected, offset) in [
        ("第一行", -5.),
        ("第二行", 0.),
        ("第一行", 5.),
        ("第二行", 0.),
    ] {
        for _ in 0..8 {
            t.draw();
        }
        let frame = t.draw();
        let ink = |s: &str| visible_ink(&frame, t.w.size, s);
        let label = format!("合成{expected}");
        let location = frame.shapes.iter().find_map(|shape| match &shape.shape {
            egui::Shape::Text(txt) if txt.galley.text().starts_with(&label) => {
                Some((txt.visual_bounding_rect(), shape.clip_rect))
            }
            _ => None,
        });
        assert!(location.is_some(), "点击相邻入口后缺少{expected}正文");
        let (b, clip) = location.unwrap();
        assert!(
            clip.expand(1.).contains_rect(b),
            "正文裁剪 {b:?}，可用区域 {clip:?}"
        );
        let area =
            t.w.state
                .ctx
                .memory(|m| m.layer_ids().collect::<Vec<_>>())
                .into_iter()
                .find(|l| egui::Popup::is_id_open(&t.w.state.ctx, l.id))
                .and_then(|l| t.w.state.ctx.memory(|m| m.area_rect(l.id)))
                .expect("缺少限流浮层");
        let other = ink("查看脱敏原文");
        for control in [
            other,
            ink("收起脱敏原文"),
            ink("预览单条报告"),
            ink("反馈请求问题"),
        ] {
            assert!(
                !area.intersects(control.expand(5.)),
                "浮层遮挡操作：{area:?} / {control:?}"
            );
        }
        // 点正文不能激活背后的列表；点击另一个入口本身才切换。
        let body = b.center();
        t.w.click(body.x, body.y);
        assert!(
            texts(&t.draw()).iter().any(|(s, _)| s.starts_with(&label)),
            "点击正文后不应切换记录"
        );
        t.unchanged();
        t.w.click(other.center().x, other.center().y + offset);
    }
    let close = visible_ink(&t.draw(), t.w.size, "收起原文").center();
    t.w.click(close.x, close.y);
    assert!(!egui::Popup::is_any_open(&t.w.state.ctx));
    t.unchanged();
    t.w.state.core.close().await;
}

#[tokio::test]
async fn unsent_count_is_from_the_report_not_the_original_attempts() {
    for (state, attempts, cell, label) in [
        ("not_sent", None, "0", "发出次数0"),
        ("not_sent", Some(0), "0", "发出次数0"),
        ("not_sent", Some(2), "0", "发出次数0"),
        ("cancelled", Some(0), "0", "发出次数0"),
        ("cancelled", None, "—", "尝试记录—"),
        ("cancelled", Some(2), "2", "尝试记录2"),
    ] {
        let mut row = sample("count-source");
        row["outcome"] = json!(state);
        row["statusCode"] = json!(if state == "cancelled" { 499 } else { 0 });
        if let Some(n) = attempts {
            row["attempts"] = json!(n);
        } else {
            row.as_object_mut().unwrap().remove("attempts");
        }
        let mut t = Check::new(vec![row]).await;
        let body = open(&mut t, "预览单条报告").await;
        let raw = body.lines().last().unwrap();
        assert_eq!(raw.split(" | ").nth(6), Some(cell));
        assert_eq!(raw.contains(" 未发送 |"), label.starts_with("发出次数"));
        t.visible(label);
        assert!(!texts(&t.draw()).iter().any(|(s, _)| s == "尝试记录0"));
        t.unchanged();
        t.click("复制这 1 条");
        assert!(t.copies == [body]);
        t.w.state.core.close().await;
    }
}

#[tokio::test]
async fn stopped_cards_use_the_recorded_terminal_without_inventing_an_error() {
    for (state, code, attempts, text) in [
        ("cancelled", 499, 1, "499 已取消"),
        ("cancelled", 502, 2, "502 已取消"),
        ("cancelled", 429, 1, "429 已取消"),
        ("not_sent", 502, 0, "502 未发送"),
    ] {
        let mut row = sample("stop-card");
        row["outcome"] = json!(state);
        row["attempts"] = json!(attempts);
        row["statusCode"] = json!(code);
        row["clientServiceTier"] = json!("standard");
        row["serviceTier"] = json!("priority");
        let mut t = Check::new(vec![row]).await;
        let body = open(&mut t, "预览单条报告").await;
        t.visible(text);
        if state == "not_sent" {
            t.visible("发出次数0");
        } else {
            t.visible(&format!("尝试记录{attempts}"));
        }
        let labels = texts(&t.draw());
        assert!(!labels.iter().any(|(v, _)| v.starts_with("发送次数")
            || v.starts_with("502 仅指末次")
            || v.contains("网关或响应异常")
            || v.contains("客户端断开")));
        if state == "cancelled" {
            assert!(
                body.contains("发出 Fast")
                    && labels.iter().any(|(v, _)| v.contains("本机目标档位 Fast"))
            );
        } else {
            assert!(body.contains("未发出") && labels.iter().any(|(v, _)| v.contains("未发出")));
            assert!(!labels.iter().any(|(v, _)| v.contains("本机目标档位 Fast")));
        }
        t.click("查看复制原文");
        assert!(texts(&t.draw()).iter().any(|(v, _)| v == &body));
        t.unchanged();
        t.click("复制这 1 条");
        assert!(t.copies == [body]);
        t.w.state.core.close().await;
    }
}

#[tokio::test]
async fn attempt_guidance_stays_with_legacy_and_scrolled_gateway_rows() {
    const EXTRA: &str =
        "发送次数按尝试计，不代表送达或扣费。502 描述末次尝试，首字耗时可能来自此前的尝试。";
    let mut last = sample("last-gateway");
    last["statusCode"] = json!(502);
    last["outcome"] = json!("failed");
    last["attempts"] = json!(2);
    last["failureStage"] = json!("before_headers");
    last["serviceTier"] = json!("priority");
    last["firstTokenMs"] = json!(88);
    for (count, legacy) in [(2, false), (2, true), (12, false)] {
        let mut rows = vec![sample("ok"); count - 1];
        rows.push(last.clone());
        let mut t = Check::new(rows).await;
        t.click(OPEN);
        let job = t.job("recent", count);
        let mut receipt =
            t.w.state
                .core
                .call("GET", PATH, job.params.clone())
                .await
                .unwrap();
        let mut original = s(&receipt, "report").to_owned();
        assert!(original.contains(EXTRA));
        if legacy {
            original = original.replace(EXTRA, "");
            receipt["report"] = json!(original);
        }
        t.send(&job, Ok(receipt));
        for _ in 0..8 {
            t.draw();
        }
        let frame = t.draw();
        let labels = texts(&frame);
        assert_eq!(
            labels
                .iter()
                .any(|(v, _)| v == "原文“发出”指目标档位，不代表送达。"),
            !legacy
        );
        if count == 2 && !legacy {
            visible_ink(&frame, t.w.size, EXTRA);
            visible_ink(&frame, t.w.size, "502 失败 未取到响应头，送达未知");
            assert!(!labels.iter().any(|(v, _)| v.starts_with("502 仅指末次")));
        } else {
            if count > 2 {
                t.click("下一条异常");
                t.visible("第 12 / 12 条");
            }
            visible_ink(
                &t.draw(),
                t.w.size,
                "502 仅指末次尝试，首字耗时可能来自此前的尝试。",
            );
        }
        t.click("查看复制原文");
        assert!(texts(&t.draw()).iter().any(|(v, _)| v == &original));
        t.unchanged();
        t.click(&format!("复制最近 {count} 条"));
        assert!(t.copies == [original]);
        t.w.state.core.close().await;
    }
}

#[tokio::test]
async fn three_cards_deduplicate_only_when_the_explanation_fits_with_them() {
    let mut last = sample("third-gateway");
    last["statusCode"] = json!(502);
    last["outcome"] = json!("failed");
    last["attempts"] = json!(2);
    last["failureStage"] = json!("before_headers");
    last["firstTokenMs"] = json!(88);
    let mut t = Check::new(vec![sample("one"), sample("two"), last]).await;
    let body = open(&mut t, OPEN).await;
    for (width, height) in [(920., 620.), (1140., 760.), (615., 414.), (920., 620.)] {
        t.w.size = vec2(width, height);
        for _ in 0..8 {
            t.draw();
        }
        if width < 700. {
            t.click("到末条");
            t.visible("第 3 / 3 条");
            visible_ink(
                &t.draw(),
                t.w.size,
                "502 仅指末次尝试，首字耗时可能来自此前的尝试。",
            );
        } else {
            let screen = t.w.size;
            let frame = t.draw();
            let title = texts(&frame)
                .into_iter()
                .find(|(s, _)| s.starts_with("发送次数按尝试计"))
                .unwrap()
                .0;
            visible_ink(&frame, screen, &title);
            visible_ink(&frame, screen, "502 失败 未取到响应头，送达未知");
            assert!(
                !texts(&frame)
                    .iter()
                    .any(|(s, _)| s.starts_with("502 仅指末次"))
            );
        }
        t.unchanged();
    }
    t.click("查看复制原文");
    assert!(texts(&t.draw()).iter().any(|(s, _)| s == &body));
    t.click("易读预览");
    t.unchanged();
    t.click("复制最近 3 条");
    assert!(t.copies == [body]);
    t.w.state.core.close().await;
}

#[tokio::test]
async fn long_limit_text_scrolls_to_the_end_and_leaving_the_page_hides_it() {
    let mut row = failure();
    row["error"] = json!(format!(
        "仅在本机查看。\n{}保留最后一句。",
        "模拟说明一行。\n".repeat(36)
    ));
    let mut t = Check::new(vec![row]).await;
    t.click("查看脱敏原文");
    let locate = |frame: &egui::FullOutput| {
        frame.shapes.iter().find_map(|shape| {
            let egui::Shape::Text(text) = &shape.shape else {
                return None;
            };
            text.galley
                .text()
                .ends_with("保留最后一句。")
                .then(|| (shape.clip_rect, text.visual_bounding_rect()))
        })
    };
    // 在不悬停正文时也要看到滑块。滚到底后滑块随正文移动，不遮字。
    let at_rest = |t: &mut Check| {
        t.frame(vec![Event::PointerMoved(pos2(90., 90.))]);
        for _ in 0..18 {
            t.draw();
        }
        let frame = t.draw();
        let (clip, text) = locate(&frame).expect("缺少原文结尾");
        let close = visible_ink(&frame, t.w.size, "收起原文");
        let mut parts = frame.shapes.iter().filter_map(|shape| match &shape.shape {
            egui::Shape::Rect(r)
                if r.fill.a() > 32
                    && (2.0..=8.).contains(&r.rect.width())
                    && (r.rect.right() - close.right()).abs() < 5.
                    && r.rect.height() > 12.
                    && clip.expand(4.).contains_rect(r.rect) =>
            {
                Some(r.rect)
            }
            _ => None,
        });
        let rail = parts.next().expect("长原文缺少常显轨道");
        let thumb = parts.next().expect("长原文缺少常显滑块");
        assert!(rail.expand(0.5).contains_rect(thumb) && thumb.height() < rail.height());
        assert!(text.right() + 6. <= rail.left());
        (clip, text, rail, thumb)
    };
    let (clip, text, rail, first) = at_rest(&mut t);
    assert!((rail.top() - first.top()).abs() < 1.);
    assert!(text.bottom() > clip.bottom());
    t.frame(vec![
        Event::PointerMoved(pos2(text.center().x, clip.center().y)),
        Event::MouseWheel {
            unit: egui::MouseWheelUnit::Point,
            delta: vec2(0., -1800.),
            modifiers: Modifiers::NONE,
        },
    ]);
    for _ in 0..25 {
        t.draw();
    }
    let (clip, text, end_rail, last) = at_rest(&mut t);
    assert_eq!(rail, end_rail);
    assert!(last.top() > first.top() && (last.bottom() - rail.bottom()).abs() < 1.);
    assert!(text.top() < clip.top() && text.bottom() <= clip.bottom() + 1.);
    t.w.state.hidden = true;
    t.draw();
    t.w.state.hidden = false;
    assert!(locate(&t.draw()).is_none());
    t.unchanged();
    t.w.state.core.close().await;
}
