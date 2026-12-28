//! 仅使用内存合成回执；不运行投递器、读取真实凭条或操作系统剪贴板。
use super::*;

fn sample_code(mark: char) -> String {
    format!("FB1-{}A", mark.to_string().repeat(42))
}
fn receipt(mark: char, status: &str) -> Value {
    json!({
        "code":sample_code(mark),"state":"sent",
        "receipt":{"id":format!("CS-{}",mark.to_string().repeat(16)), "product":"switch",
            "ok":true,"status":status,"message":"合成的处理进度","updatedAt":1711111111000_i64}
    })
}

#[test]
fn pending_and_retry_require_this_code_and_a_complete_review() {
    let mut state = State::default();
    state.open("network");
    assert_eq!(state.kind, "network");
    assert_eq!(state.fields, [false; 4]);
    state.body = "合成问题".into();
    assert!(!state.can_submit());
    state.preview = Some(("预览票据".into(), "完整预览".into()));
    assert!(state.can_submit());
    state.delivered(SUBMIT, json!({"state":"pending","code":sample_code('A')}));
    assert!(!state.has_progress() && !state.revealed);
    assert_eq!(state.writer_label(), "送达待核实");
    assert!(state.preview.is_none());
    state.preview = Some(("新预览".into(), "完整预览".into()));
    assert!(!state.can_submit());
    state.failed(STATUS);
    assert!(!state.can_reopen() && !state.can_submit());
    state.delivered(
        STATUS,
        json!({"code":sample_code('A'),"state":"not_found","retryable":true}),
    );
    assert!(state.can_reopen() && !state.can_submit());
    state.pending_retry = true;
    assert!(state.can_submit());
    state.tracking = false;
    state.switch_tab();
    assert!(state.tracking && !state.pending_retry && state.preview.is_none());
    state.code = sample_code('B');
    assert!(!state.can_submit());
    state.failed(STATUS);
    state.delivered(STATUS, receipt('B', "received"));
    state.pending_retry = false;
    assert!(state.has_progress());
    assert_eq!(state.writer_label(), "未查到记录");
    state.edited();
    assert!(state.preview.is_none() && !state.can_submit());
}

#[test]
fn a_local_receipt_is_not_a_fresh_status_and_a_failed_result_needs_manual_lookup() {
    let mut state = State::default();
    state.delivered(
        SUBMIT,
        json!({"state":"known", "code":sample_code('A'), "id":format!("CS-{}", "x".repeat(16))}),
    );
    assert_eq!(state.writer_label(), "已有回执");
    assert!(!state.has_progress() && state.confirm_result("resolved").is_none());
    state.delivered(STATUS, receipt('A', "working"));
    assert!(state.confirm_result("resolved").is_some());
    state.failed(RESULT);
    state.switch_tab();
    assert_eq!(state.writer_label(), "进度待核实");
    state.switch_tab();
    assert!(state.failed_check == Some(RESULT) && !state.has_progress());
    assert!(state.confirm_result("resolved").is_none());
    assert!(state.code == sample_code('A') && !state.revealed);
    state.delivered(STATUS, receipt('A', "working"));
    assert!(state.confirm_result("resolved").is_some());
    let mut wrong_id = receipt('A', "resolved");
    wrong_id["receipt"]["id"] = json!(format!("CS-{}", "z".repeat(16)));
    state.delivered(RESULT, wrong_id);
    assert!(!state.has_progress() && state.failed_check == Some(RESULT));
}

#[test]
fn progress_authorization_is_consumed_by_the_exact_intended_response() {
    let mut state = State::default();
    state.delivered(SUBMIT, receipt('A', "received"));
    assert!(state.has_progress() && !state.revealed);
    assert!(state.confirm_result("closed").is_none());
    let intent = state
        .confirm_result("resolved")
        .expect("应允许明确标记已解决");
    assert!(
        intent["confirm"] == true
            && intent["result"] == "resolved"
            && intent["code"] == sample_code('A')
    );
    assert!(!state.has_progress() && state.confirm_result("open").is_none());
    state.delivered(RESULT, receipt('A', "open"));
    assert!(!state.has_progress() && state.failed_check == Some(RESULT));
    state.delivered(STATUS, receipt('B', "received"));
    assert!(!state.has_progress() && state.code == sample_code('A'));
    let mut foreign = receipt('A', "received");
    foreign["receipt"]["product"] = json!("studio");
    state.delivered(STATUS, foreign);
    assert!(!state.has_progress());
    state.delivered(STATUS, receipt('A', "received"));
    assert!(state.confirm_result("open").is_some());
    state.delivered(RESULT, receipt('A', "open"));
    assert!(state.has_progress() && state.confirm_result("open").is_none());
    assert!(state.confirm_result("resolved").is_some());
    state.delivered(RESULT, receipt('A', "resolved"));
    assert!(state.has_progress() && state.confirm_result("resolved").is_none());
}

fn frame(app: &mut Studio, size: Vec2, events: Vec<egui::Event>) -> Vec<(String, Rect)> {
    let ctx = app.ctx.clone();
    let out = ctx.run(
        egui::RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, size)),
            events,
            focused: true,
            ..Default::default()
        },
        |ctx| super::show(app, ctx),
    );
    fn collect(shape: &egui::Shape, labels: &mut Vec<(String, Rect)>) {
        match shape {
            egui::Shape::Text(s) => labels.push((
                s.galley.text().to_owned(),
                Rect::from_min_size(s.pos, s.galley.size()),
            )),
            egui::Shape::Vec(shapes) => shapes.iter().for_each(|shape| collect(shape, labels)),
            _ => {}
        }
    }
    let mut labels = vec![];
    for shape in &out.shapes {
        collect(&shape.shape, &mut labels);
    }
    labels
}

fn idle(app: &mut Studio, size: Vec2) -> Vec<(String, Rect)> {
    frame(app, size, vec![]);
    frame(app, size, vec![])
}

fn local_click(app: &mut Studio, size: Vec2, text: &str) {
    // 只点本地切页、选择意图与取消，不触发查询、投递或结果写入。
    assert!(
        matches!(text, "已解决" | "取消" | "返回反馈" | "提交反馈")
            || (text == "查询进度" && !app.feedback_box.tracking)
    );
    let pos = idle(app, size)
        .into_iter()
        .find(|(s, _)| s == text)
        .unwrap_or_else(|| panic!("未找到本机控件：{text}"))
        .1
        .center();
    for pressed in [true, false] {
        frame(
            app,
            size,
            vec![
                egui::Event::PointerMoved(pos),
                egui::Event::PointerButton {
                    pos,
                    button: egui::PointerButton::Primary,
                    pressed,
                    modifiers: egui::Modifiers::NONE,
                },
            ],
        );
    }
    idle(app, size);
}

#[tokio::test]
async fn receipt_failure_stays_revoked_across_tabs_and_actions_stay_visible() {
    let dir = tempfile::tempdir().unwrap();
    let cc = eframe::CreationContext::_new_kittest(egui::Context::default());
    let mut app = Studio::new(
        &cc,
        Core::isolated(dir.path()).unwrap(),
        Launch {
            isolated: true,
            demo: true,
            ..Default::default()
        },
    );
    app.launch.demo = false;
    for size in [vec2(920., 620.), vec2(1140., 760.)] {
        app.feedback_box = State::default();
        app.feedback_box.open("interface");
        assert_eq!(app.feedback_box.fields, [false; 4]);
        let editor = idle(&mut app, size);
        assert!(editor.iter().any(|(text, _)| text == "更新与安装"));
        app.feedback_box.body = "合成问题".into();
        app.cache.insert(
            PREVIEW.into(),
            Cache {
                received: true,
                value: Some(Arc::new(
                    json!({"ticket":"合成预览","markdown":"完整脱敏预览\n".repeat(50)}),
                )),
                ..Default::default()
            },
        );
        idle(&mut app, size);
        let first = idle(&mut app, size);
        for action in ["导出 Markdown", "复制预览", "提交反馈", "返回修改"] {
            let r = first
                .iter()
                .find(|(s, _)| s == action)
                .unwrap_or_else(|| {
                    let observed = first
                        .iter()
                        .map(|(s, r)| (s.chars().count(), r))
                        .collect::<Vec<_>>();
                    panic!("{size:?} 预览缺少操作：{action}；文字长度和几何范围：{observed:?}")
                })
                .1;
            assert!(r.top() > 0. && r.bottom() < size.y && r.left() > 0. && r.right() < size.x);
        }
        local_click(&mut app, size, "提交反馈");
        assert_eq!(app.feedback_box.ask, Some(SUBMIT));
        local_click(&mut app, size, "取消");
        assert!(!app.busy(SUBMIT));
        app.feedback_box
            .delivered(SUBMIT, json!({"state":"pending","code":sample_code('A')}));
        local_click(&mut app, size, "返回反馈");
        let writer = idle(&mut app, size);
        assert!(writer.iter().any(|(s, _)| s.contains("尚未确认送达")));
        assert!(
            !writer
                .iter()
                .any(|(s, _)| s.contains("未发送") || s.contains("已收到"))
        );
        local_click(&mut app, size, "查询进度");
        app.feedback_box.delivered(STATUS, receipt('A', "received"));
        local_click(&mut app, size, "已解决");
        assert_eq!(app.feedback_box.ask, Some("resolved"));
        local_click(&mut app, size, "取消");
        assert!(!app.busy(RESULT) && app.feedback_box.has_progress());
        app.feedback_box.revealed = true;
        app.cache.insert(
            STATUS.into(),
            Cache {
                received: true,
                failure: Some(crate::Error::upstream(format!(
                    "模拟 503：{}",
                    sample_code('A')
                ))),
                ..Default::default()
            },
        );
        idle(&mut app, size);
        assert!(!app.feedback_box.has_progress() && !app.feedback_box.revealed);
        local_click(&mut app, size, "返回反馈");
        local_click(&mut app, size, "查询进度");
        let after = idle(&mut app, size);
        assert!(after.iter().any(|(s, _)| s.contains("手动查询进度")));
        assert!(!after.iter().any(|(s, _)| s.contains("合成的处理进度")
            || s.contains(&sample_code('A'))
            || matches!(s.as_str(), "已解决" | "仍有问题" | "已收到")));
        assert!(app.feedback_box.code == sample_code('A') && !app.feedback_box.revealed);
        assert!(!app.busy(STATUS) && !app.busy(RESULT) && !app.busy(SUBMIT));
        app.feedback_box.delivered(STATUS, receipt('A', "received"));
        assert!(app.feedback_box.has_progress());
    }
    app.core.close().await;
}
