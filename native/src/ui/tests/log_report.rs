//! 测试截获进程内请求并模拟内核回执，只检查 egui 的复制命令，不接触系统剪贴板。
use super::usage_log::{sample, small_window};
use super::*;

const OPEN: &str = "预览脱敏报告";
mod real;
const PATH: &str = "/api/desktop/report/selection";

struct Check {
    w: Window,
    jobs: mpsc::Receiver<Query>,
    copies: Vec<String>,
}

impl Check {
    async fn new(rows: Vec<Value>) -> Self {
        let mut w = small_window().await;
        let (tx, jobs) = mpsc::channel();
        w.state.proxy.report_requests = Some(tx);
        w.state.go_tab(Page::Proxy, 5);
        w.state
            .put("logs", json!({"items":rows,"total":rows.len()}));
        Self {
            w,
            jobs,
            copies: Vec::new(),
        }
    }

    fn frame(&mut self, events: Vec<Event>) -> egui::FullOutput {
        let frame = self.w.run(events);
        for command in &frame.platform_output.commands {
            match command {
                egui::OutputCommand::CopyText(text) => self.copies.push(text.clone()),
                egui::OutputCommand::OpenUrl(_) => panic!("报告文字不能触发外部链接"),
                _ => {}
            }
        }
        frame
    }

    fn draw(&mut self) -> egui::FullOutput {
        self.frame(vec![]);
        self.frame(vec![])
    }

    fn visible(&mut self, name: &str) -> Rect {
        let frame = self.draw();
        let rect = if name == "取消" && self.w.state.proxy.report.is_some() {
            texts(&frame)
                .into_iter()
                .rfind(|(text, _)| text == name)
                .expect("预览缺少取消")
                .1
        } else {
            label(&frame, name)
        };
        assert!(
            Rect::from_min_size(Pos2::ZERO, self.w.size).contains_rect(rect),
            "控件超出视口：{name} {rect:?}"
        );
        rect
    }

    fn click(&mut self, name: &str) {
        let pos = self.visible(name).center();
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
        self.draw();
    }

    fn escape(&mut self) {
        for pressed in [true, false] {
            self.frame(vec![Event::Key {
                key: Key::Escape,
                physical_key: Some(Key::Escape),
                pressed,
                repeat: false,
                modifiers: Modifiers::NONE,
            }]);
        }
        self.draw();
    }

    fn job(&self, scope: &str, matched: usize) -> Query {
        let job = self.jobs.try_recv().expect("未发出进程内范围请求");
        assert!(self.jobs.try_recv().is_err());
        assert_eq!(job.key, crate::ui::log_report::KEY);
        assert_eq!(job.path, PATH);
        assert_eq!(job.method, "GET");
        assert!(job.success.is_empty() && job.refresh.is_empty());
        assert_eq!(job.params.as_object().unwrap().len(), 3);
        assert_eq!(job.params["scope"], scope);
        assert_eq!(job.params["matched"], matched);
        assert_eq!(arr(&job.params["items"]).len(), matched.min(100));
        job
    }

    fn send(&self, job: &Query, done: crate::Result<Value>) {
        self.w
            .state
            .tx
            .send(Reply {
                key: job.key.clone(),
                path: job.path.clone(),
                generation: job.generation,
                success: String::new(),
                refresh: vec![],
                done,
            })
            .unwrap();
    }

    fn ready(&mut self, job: &Query) -> String {
        let answer = fixture(job);
        let body = s(&answer, "report").to_owned();
        self.send(job, Ok(answer));
        let frame = self.draw();
        assert!(
            texts(&frame).iter().any(|(s, _)| s == &body),
            "未预览完整的回执正文"
        );
        // 模拟回执没有正式的九列表，只能退回完整原文，不能另造生成时间。
        assert_eq!(
            texts(&frame)
                .iter()
                .map(|(s, _)| s.matches("生成于 ").count())
                .sum::<usize>(),
            1
        );
        assert!(!texts(&frame).iter().any(|(s, _)| s == "易读预览"));
        assert!(self.copies.is_empty());
        body
    }

    fn unchanged(&mut self) {
        self.draw();
        assert!(self.copies.is_empty() && self.jobs.try_recv().is_err());
        assert!(!self.w.state.cache.contains_key("复制报告"));
    }
}

// 只递送固定列和数值状态。绝不复述模型、会话、错误或请求信息。
fn fixture(job: &Query) -> Value {
    let scope = s(&job.params, "scope");
    let title = match scope {
        "single" => "单条请求",
        "recent" => "最近记录",
        "filtered" => "当前匹配",
        _ => panic!("未知范围"),
    };
    let items = arr(&job.params["items"]);
    let n = job.params["matched"].as_u64().unwrap();
    let mut report = format!(
        "# 请求摘要 · {title}\n生成于 2026-12-29 11:46:00 UTC\n命中 {n} 条，收录 {} 条\n",
        items.len()
    );
    if n > 100 {
        report.push_str("仅含最近 100 条\n");
    }
    for (i, row) in items.iter().enumerate() {
        let status = row["statusCode"].as_u64().unwrap_or_default();
        report.push_str(&format!("| 第 {} 条 | 状态 {status} |\n", i + 1));
    }
    json!({"version":1,"scope":scope,"matched":n,"included":items.len(),"report":report})
}

#[tokio::test]
async fn filtered_report_uses_all_four_then_one_and_copies_only_the_approved_snapshot() {
    let mut rows: Vec<_> = (0..39)
        .map(|i| {
            let mut row = sample(&format!("row-{i}"));
            if ![28, 36, 37, 38].contains(&i) {
                row["conversationTag"] = json!("ca11aabb0022");
                if i != 2 {
                    row["model"] = json!("qa-cedar");
                }
            }
            row
        })
        .collect();
    for (i, status) in [(0, 503), (2, 502), (36, 429)] {
        rows[i]["statusCode"] = json!(status);
        rows[i]["outcome"] = json!("failed");
    }
    rows[36]["error"] = json!("试验错误 test-user@example.invalid");
    let mut t = Check::new(rows.clone()).await;
    t.w.state.go_tab(Page::Usage, 2);
    t.click("全部模型");
    t.click("qa-orchid");
    t.click("全部会话");
    let when = time_label(s(&rows[28], "createdAt"));
    t.click(&format!("{} · ca11aabb0011", &when[..11]));
    t.click("查看请求日志");
    let open = t.visible(OPEN);
    assert!(t.visible("清空").left() - open.right() > 45.);
    t.click(OPEN);
    t.visible("仅含当前范围内符合筛选的记录");
    let four = t.job("filtered", 4);
    assert!(four.params["items"] == json!([rows[28], rows[36], rows[37], rows[38]]));
    t.ready(&four);
    t.click("取消");
    t.click("失败或断流");
    t.click(OPEN);
    let one = t.job("filtered", 1);
    assert!(one.params["items"] == json!([rows[36]]));
    let text = t.ready(&one);
    assert!(text.contains("429"));
    for raw in [
        "502",
        "503",
        "test-user",
        "试验错误",
        "qa-orchid",
        "ca11aabb0011",
    ] {
        assert!(!text.contains(raw));
    }
    t.w.state.put("logs", json!({"items":[rows[2]],"total":1}));
    t.visible("当前匹配 · 1 条");
    t.frame(vec![Event::Copy]);
    t.unchanged();
    t.click("复制当前 1 条");
    assert!(t.copies == [text]);
    println!("原生用量 39 → 4 → 1 条 429；回执和刷新均零复制，明确确认后与预览逐字相同。");
    assert!(t.w.state.proxy.report.is_none() && t.jobs.try_recv().is_err());
    assert!(t.w.state.core.db.snapshot().unwrap().is_empty());
    t.w.state.core.close().await;
}

#[tokio::test]
async fn zero_match_never_requests_recent_without_an_explicit_choice() {
    let mut t = Check::new(vec![sample("a"), sample("b")]).await;
    t.click("文件");
    t.click(OPEN);
    t.visible("当前匹配 · 0 条");
    t.click("当前匹配 · 0 条");
    t.click("复制当前 0 条");
    t.unchanged();
    t.click("最近记录 · 2 条");
    let recent = t.job("recent", 2);
    let body = t.ready(&recent);
    t.click("当前匹配 · 0 条");
    t.send(&recent, Ok(fixture(&recent)));
    t.click("复制当前 0 条");
    t.unchanged();
    assert!(!texts(&t.draw()).iter().any(|(s, _)| s == &body));
    t.escape();
    t.unchanged();
    assert!(t.w.state.proxy.report.is_none());
    t.visible("没有符合条件的请求");
    t.w.state.core.close().await;
}

#[tokio::test]
async fn first_hundred_are_from_the_whole_match_not_the_page_and_body_scrolls() {
    let rows: Vec<_> = (0..1000).map(|i| sample(&format!("r{i}"))).collect();
    let mut t = Check::new(rows.clone()).await;
    t.w.state.apply_theme("dark");
    t.click("完成");
    t.click("下一页");
    t.click(OPEN);
    let job = t.job("filtered", 1000);
    assert!(arr(&job.params["items"]) == &rows[..100]);
    t.visible("当前匹配 · 1000 条");
    t.visible("仅含最近 100 条");
    t.click("复制当前 100 条");
    t.unchanged();
    let body = t.ready(&job);
    let before = label(&t.draw(), &body);
    let copy = t.visible("复制当前 100 条");
    t.frame(vec![
        Event::PointerMoved(pos2(490., 320.)),
        Event::MouseWheel {
            unit: egui::MouseWheelUnit::Point,
            delta: vec2(0., -5100.),
            modifiers: Modifiers::NONE,
        },
    ]);
    for _ in 0..24 {
        t.draw();
    }
    let after = label(&t.draw(), &body);
    assert!(
        after.top() < before.top() - 500. && after.bottom() < copy.top(),
        "滚动后仍看不到完整正文末尾：{before:?} → {after:?}"
    );
    assert_eq!(t.visible("复制当前 100 条"), copy);
    t.click("复制当前 100 条");
    assert!(t.copies == [body]);
    println!(
        "第 2 页预览 1000 条，实收原序前 100 条。正文前后 {before:?} → {after:?}；复制按钮 {copy:?}，磨砂={}",
        glass::skin(&t.w.state.ctx).is_some()
    );
    t.w.state.core.close().await;
}

#[tokio::test]
async fn single_uses_clicked_row_beyond_page_three_despite_duplicate_ids_and_refresh() {
    let mut rows = vec![sample("duplicate"); 56];
    rows[54]["statusCode"] = json!(429);
    rows[54]["outcome"] = json!("failed");
    rows[55]["statusCode"] = json!(502);
    rows[55]["outcome"] = json!("failed");
    let mut t = Check::new(rows.clone()).await;
    for _ in 0..3 {
        t.click("下一页");
    }
    t.visible("共 56 条 · 第 4 / 4 页");
    t.click("用量与转发详情");
    for _ in 0..12 {
        t.draw();
    }
    t.click("预览单条报告");
    let job = t.job("single", 1);
    assert!(job.params["items"] == json!([rows[54]]));
    rows.swap(54, 55);
    t.w.state.put("logs", json!({"items":rows,"total":56}));
    let text = t.ready(&job);
    assert!(text.contains("429") && !text.contains("502"));
    t.visible("单条请求 · 1 条");
    t.click("复制这 1 条");
    assert!(t.copies == [text]);
    println!("56 条同编号同时间，第 4 页单条 429 与相邻 502 换位，预览及唯一复制仍为所选请求。");
    assert!(t.w.state.core.db.snapshot().unwrap().is_empty());
    t.w.state.core.close().await;
}

#[tokio::test]
async fn changing_scope_ignores_late_and_duplicate_replies_including_identical_counts() {
    let mut t = Check::new(vec![sample("a"), sample("b")]).await;
    t.click("完成");
    t.w.state.cache.get_mut("logs").unwrap().failure = Some(crate::Error::bad("合成失败"));
    t.click(OPEN);
    t.visible("刷新失败 · 使用旧数据");
    let old = t.job("filtered", 2);
    t.click("最近记录 · 2 条");
    let recent = t.job("recent", 2);
    assert_ne!(old.generation, recent.generation);
    t.w.state.cache.get_mut("logs").unwrap().failure = None;
    t.visible("刷新失败 · 使用旧数据");
    t.visible("所有来源 · 不受当前来源和筛选限制");
    t.send(&old, Ok(fixture(&old)));
    t.visible("正在生成预览…");
    for key in [Key::K, Key::R] {
        for pressed in [true, false] {
            t.frame(vec![Event::Key {
                key,
                physical_key: Some(key),
                pressed,
                repeat: false,
                modifiers: Modifiers::COMMAND,
            }]);
        }
    }
    assert!(t.w.state.search.is_none());
    let text = t.ready(&recent);
    assert!(text.contains("最近记录"));
    t.send(&recent, Err(crate::Error::bad("迟到的回执")));
    t.unchanged();
    t.click("复制最近 2 条");
    assert!(t.copies == [text]);
    assert!(t.w.state.proxy.report_notice);
    t.w.state
        .put("auth", json!({"authenticated":true,"account":{"id":7281}}));
    t.draw();
    assert!(!t.w.state.proxy.report_notice);
    t.w.state.core.close().await;
}

#[tokio::test]
async fn pending_reports_expire_on_cancel_navigation_clear_owner_change_and_hide() {
    let mut t = Check::new(vec![sample("a")]).await;
    for step in 0..6 {
        t.click(OPEN);
        let pending = t.job("recent", 1);
        match step {
            0 => t.escape(),
            1 => t.click("取消"),
            2 => {
                t.w.state.go_tab(Page::Usage, 2);
                t.w.state.go_tab(Page::Proxy, 5);
            }
            3 => {
                t.w.state
                    .put("auth", json!({"authenticated":true,"account":{"id":9}}))
            }
            4 => t.w.state.hidden = true,
            _ => t.w.state.put("logs", json!({"items":[],"total":0})),
        }
        t.send(&pending, Ok(fixture(&pending)));
        t.draw();
        t.w.state.hidden = false;
        t.unchanged();
        assert!(
            t.w.state.proxy.report.is_none()
                && !t.w.state.cache.contains_key(crate::ui::log_report::KEY),
            "未清理过期预览：{step}"
        );
    }
    t.w.state.core.close().await;
}

#[tokio::test]
async fn invalid_or_legacy_receipts_never_use_the_old_copy_channel() {
    let mut t = Check::new(vec![sample("a")]).await;
    for (key, bad) in [
        ("version", json!(2)),
        ("scope", json!("single")),
        ("matched", json!(0)),
        ("included", json!(2)),
        ("report", json!(" ")),
        (
            "report",
            json!("最近记录 UTC https://example.invalid/不可展示"),
        ),
        ("report", json!("最近记录 UTC demo@example.invalid")),
        ("extra", json!("不可展示")),
    ] {
        t.click(OPEN);
        let job = t.job("recent", 1);
        let mut payload = fixture(&job);
        payload[key] = bad;
        t.send(&job, Ok(payload));
        t.send(&job, Ok(fixture(&job)));
        t.visible("返回的报告与预览范围不符或无效，未复制任何内容。");
        t.click("复制最近 1 条");
        t.unchanged();
        assert!(
            !texts(&t.draw())
                .iter()
                .any(|(s, _)| s.contains("不可展示") || s.contains("@example.invalid"))
        );
        t.escape();
    }
    for rejected in [
        Ok(json!("旧版全量文本")),
        Err(crate::Error::missing("旧版不支持")),
        Err(crate::Error::bad("不可展示")),
    ] {
        t.click(OPEN);
        let job = t.job("recent", 1);
        t.send(&job, rejected);
        t.click("复制最近 1 条");
        t.unchanged();
        assert!(
            !texts(&t.draw())
                .iter()
                .any(|(s, _)| s.contains("旧版全量文本") || s.contains("不可展示"))
        );
        t.escape();
    }
    t.click(OPEN);
    let lost = t.job("recent", 1);
    t.w.state.cache.remove(crate::ui::log_report::KEY);
    t.visible("暂时无法生成指定范围的报告，请关闭后重试。");
    t.send(&lost, Ok(fixture(&lost)));
    t.click("复制最近 1 条");
    t.unchanged();
    t.w.state.core.close().await;
}

#[tokio::test]
async fn single_click_cannot_finish_on_a_replacement_row() {
    let first = sample("duplicate");
    let mut second = first.clone();
    second["statusCode"] = json!(502);
    second["outcome"] = json!("failed");
    let mut t = Check::new(vec![first.clone(), second.clone()]).await;
    t.click("用量与转发详情");
    for _ in 0..12 {
        t.draw();
    }
    let pos = t.visible("预览单条报告").center();
    for pressed in [true, false] {
        if !pressed {
            t.w.state
                .put("logs", json!({"items":[second,first],"total":2}));
        }
        t.frame(vec![
            Event::PointerMoved(pos),
            Event::PointerButton {
                pos,
                pressed,
                button: PointerButton::Primary,
                modifiers: Modifiers::NONE,
            },
        ]);
    }
    t.unchanged();
    assert!(t.w.state.proxy.report.is_none());
    t.w.state.core.close().await;
}

#[tokio::test]
async fn recent_cap_and_bad_input_do_not_silently_change_scope() {
    let mut t = Check::new(vec![]).await;
    t.click(OPEN);
    t.unchanged();
    assert!(t.w.state.proxy.report.is_none());
    for n in [100, 101] {
        let rows = vec![sample("same"); n];
        t.w.state.put("logs", json!({"items":rows,"total":n}));
        t.click(OPEN);
        let job = t.job("recent", n);
        t.ready(&job);
        t.visible(if n > 100 {
            "仅含最近 100 条"
        } else {
            "收录 100 条"
        });
        t.escape();
        t.unchanged();
    }
    t.w.state.put("logs", json!({"items":[null],"total":1}));
    t.click(OPEN);
    t.visible("返回的报告与预览范围不符或无效，未复制任何内容。");
    t.unchanged();
    t.w.state.core.close().await;
}

#[tokio::test]
async fn reopening_the_same_scope_rejects_the_previous_snapshot_even_with_equal_counts() {
    let mut t = Check::new(vec![sample("duplicate")]).await;
    t.click(OPEN);
    let first = t.job("recent", 1);
    t.escape();
    let mut replacement = sample("duplicate");
    replacement["statusCode"] = json!(429);
    replacement["outcome"] = json!("failed");
    t.w.state
        .put("logs", json!({"items":[replacement],"total":1}));
    t.click(OPEN);
    let current = t.job("recent", 1);
    t.send(&first, Ok(fixture(&first)));
    t.visible("正在生成预览…");
    t.unchanged();
    let approved = t.ready(&current);
    assert!(approved.contains("429") && !approved.contains("状态 200"));
    t.w.state.invalidate("logs");
    assert!(t.w.state.proxy.report.is_none());
    t.unchanged();
    t.w.state.core.close().await;
}

// 右对齐标签的原点可能在文字右侧。用同帧真实字形和裁剪框核验，不从原点往右推宽度。
fn visible_ink(frame: &egui::FullOutput, size: Vec2, name: &str) -> Rect {
    frame
        .shapes
        .iter()
        .find_map(|shape| {
            let egui::Shape::Text(text) = &shape.shape else {
                return None;
            };
            let area = text.visual_bounding_rect();
            (text.galley.text().starts_with(name)
                && !text.galley.elided
                && shape.clip_rect.expand(1.).contains_rect(area)
                && Rect::from_min_size(Pos2::ZERO, size).contains_rect(area))
            .then_some(area)
        })
        .unwrap_or_else(|| panic!("预览文字不可见：{name}"))
}

#[tokio::test]
async fn health_confirmation_uses_the_visible_namespace_and_never_sends_the_badge() {
    let mut group = sample("group-row");
    group["phuketGroupId"] = json!(9201);
    group["phuketGroupName"] = json!("同名");
    let mut provider = sample("provider-row");
    provider["providerId"] = json!("9201");
    provider["providerName"] = json!("同名");
    let group_code = usage::labels::code("group:9201");
    let provider_code = usage::labels::code("9201");
    let rows = vec![group, provider];
    for (i, tag) in [
        format!("分组 [{group_code}]"),
        format!("供应商 [{provider_code}]"),
    ]
    .iter()
    .enumerate()
    {
        let mut t = Check::new(rows.clone()).await;
        t.w.state.go_tab(Page::Monitor, 0);
        t.click(&format!("{tag} · 1 条"));
        t.click(OPEN);
        let current = t.job("filtered", 1);
        assert_eq!(current.params["items"][0], rows[i]);
        t.ready(&current);
        let frame = t.draw();
        let ink = |name: &str| visible_ink(&frame, t.w.size, name);
        let mark = ink(tag);
        let copy = ink("复制当前 1 条");
        assert!(
            mark.right() < copy.left() && (mark.center().y - copy.center().y).abs() < 3.,
            "来源或复制按钮错位：{mark:?}，{copy:?}"
        );
        t.click("最近记录 · 2 条");
        let recent = t.job("recent", 2);
        assert_eq!(recent.params["items"], json!(rows));
        t.ready(&recent);
        t.visible("所有来源 · 不受当前来源和筛选限制");
        t.visible(&format!("不限于{tag}"));
        t.escape();
        t.click("文件");
        t.click(OPEN);
        t.visible(tag);
        t.click("复制当前 0 条");
        t.unchanged();
        t.escape();
        t.click("全部状态");
        t.w.state.cache.get_mut("logs").unwrap().failure = Some(crate::Error::bad("合成刷新失败"));
        t.click("预览单条报告");
        let single = t.job("single", 1);
        assert_eq!(single.params["items"][0], rows[i]);
        let body = t.ready(&single);
        t.w.state
            .put("logs", json!({"items":[rows[1-i]],"total":1}));
        t.visible("刷新失败 · 使用旧数据");
        t.visible(tag);
        assert!(!body.contains(&group_code) && !body.contains(&provider_code));
        t.unchanged();
        if i == 0 {
            t.click("复制这 1 条");
            assert!(t.copies == [body]);
        } else {
            t.w.state
                .put("auth", json!({"authenticated":true,"account":{"id":222}}));
            t.unchanged();
            assert!(
                t.w.state.proxy.report.is_none() && !texts(&t.draw()).iter().any(|(s, _)| s == tag)
            );
        }
        t.w.state.core.close().await;
    }
}

#[tokio::test]
async fn a_press_on_the_previous_report_cannot_confirm_its_replacement() {
    let mut t = Check::new(vec![sample("original")]).await;
    t.click("预览单条报告");
    let first = t.job("single", 1);
    let before = t.ready(&first);
    let pos = t.visible("复制这 1 条").center();
    let press = |pressed| {
        vec![
            Event::PointerMoved(pos),
            Event::PointerButton {
                pos,
                button: PointerButton::Primary,
                pressed,
                modifiers: Modifiers::NONE,
            },
        ]
    };
    t.frame(press(true));
    let mut row = sample("replacement");
    row["statusCode"] = json!(502);
    t.w.state.put("logs", json!({"items":[row],"total":1}));
    crate::ui::log_report::single(&mut t.w.state, &row);
    let next = t.job("single", 1);
    let after = t.ready(&next);
    assert_ne!(before, after);
    assert!(t.visible("复制这 1 条").contains(pos));
    t.frame(press(false));
    t.unchanged();
    t.click("复制这 1 条");
    assert!(t.copies == [after]);
    t.w.state.core.close().await;
}
