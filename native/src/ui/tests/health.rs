//! 仅使用内存日志和原生窗口，不登录、不探活。

use super::usage_log::{sample, small_window};
use super::*;

fn row(i: usize, key: u64, name: &str) -> Value {
    let mut v = sample(&format!("row-{i}"));
    v["phuketGroupId"] = json!(key);
    v["phuketGroupName"] = json!(name);
    v["providerId"] = json!(format!("private-source-{key}"));
    v["model"] = json!(format!("model-{i}"));
    v
}

fn put(w: &mut Window, rows: &[Value]) {
    w.state
        .put("logs", json!({"items":rows,"total":rows.len()}));
}
fn labels(w: &mut Window) -> String {
    texts(&w.idle())
        .into_iter()
        .map(|(s, _)| s)
        .collect::<Vec<_>>()
        .join("\n")
}
fn click_n(w: &mut Window, name: &str, i: usize) {
    let p = texts(&w.idle())
        .into_iter()
        .filter(|(s, _)| s == name)
        .nth(i)
        .expect("没有找到指定的健康来源")
        .1
        .center();
    assert!(p.y < w.size.y);
    w.click(p.x, p.y);
}

#[tokio::test]
async fn group_and_provider_with_same_display_and_number_stay_independent_across_refresh() {
    let mut w = small_window().await;
    let mut a = row(1, 85301, "同名");
    a["statusCode"] = json!(504);
    a["outcome"] = json!("failed");
    let mut b = row(2, 85302, "同名");
    let mut provider = sample("standalone");
    provider["providerId"] = json!("85301");
    provider["providerName"] = json!("同名");
    provider["model"] = json!("independent");
    let mut file = a.clone();
    file["fileAction"] = json!("upload");
    let mut unsent = a.clone();
    unsent["attempts"] = json!(0);
    put(
        &mut w,
        &[a.clone(), b.clone(), provider.clone(), file, unsent],
    );
    let before = w.state.data_epoch;
    w.state.go_tab(Page::Monitor, 0);
    let health = labels(&mut w);
    assert!(health.contains("3 个来源 · 3 条"));
    let codes: HashSet<_> = health
        .lines()
        .filter(|s| s.starts_with("分组 [") || s.starts_with("供应商 ["))
        .collect();
    assert_eq!(codes.len(), 3);
    assert!(!health.contains("85301") && !health.contains("private-source"));
    click_n(&mut w, "同名", 0);
    let view = labels(&mut w);
    assert!(
        view.contains("健康范围 1 条 / 最近 5 条")
            && view.contains("504 · 失败")
            && view.contains("行内短码为供应商")
    );
    assert!(
        !view.contains("independent")
            && !view.contains("model-2")
            && !view.contains("private-source")
    );
    b["statusCode"] = json!(403);
    let mut replacement = row(3, 85301, "已换入口");
    replacement["providerId"] = json!("another-private-id");
    put(&mut w, &[provider.clone(), b.clone(), replacement.clone()]);
    assert!(labels(&mut w).contains("model-3") && !labels(&mut w).contains("403 ·"));
    put(&mut w, &[provider.clone(), b.clone()]);
    let view = labels(&mut w);
    assert!(
        view.contains("健康范围 0 条")
            && !view.contains("independent")
            && !view.contains("model-2")
    );
    w.press_text("返回通道监控");
    assert_eq!(w.state.page, Page::Monitor);
    click_n(&mut w, "同名", 0);
    let view = labels(&mut w);
    assert!(
        view.contains("independent")
            && !view.contains("行内短码为供应商")
            && !view.contains("model-2")
    );
    put(&mut w, &[b, replacement, provider]);
    assert!(labels(&mut w).contains("independent") && !labels(&mut w).contains("model-3"));
    assert_eq!(w.state.data_epoch, before, "定位不应触发探活或服务器请求");
    w.state.core.close().await;
}

#[tokio::test]
async fn health_includes_cancellations_and_unknown_but_reports_only_the_filtered_rows() {
    let mut w = small_window().await;
    let mut rows = vec![];
    for (i, patch) in [
        json!({"attempts":0}),
        json!({"fileAction":"upload"}),
        json!({"statusCode":499}),
        json!({"outcome":null,"statusCode":null}),
        json!({"outcome":"truncated","streamInterrupted":true}),
        json!({"firstTokenMs":0,"inputTokens":50000,"cachedTokens":1}),
        json!({"inference":false}),
    ]
    .into_iter()
    .enumerate()
    {
        let mut record = row(i, 3333, "相同组");
        record
            .as_object_mut()
            .unwrap()
            .extend(patch.as_object().unwrap().clone());
        rows.push(record);
    }
    put(&mut w, &rows);
    w.state.go_tab(Page::Monitor, 0);
    let view = labels(&mut w);
    for field in [
        "1 个来源 · 4 条",
        "50%",
        "1 / 2",
        "0 ms",
        "1 / 1",
        "<0.01% · 1 对",
        "1 / 50,000",
        "取消 1",
        "未知 1",
    ] {
        assert!(view.contains(field), "健康摘要缺失：{field}");
    }
    w.press_text("相同组");
    assert!(labels(&mut w).contains("健康范围 4 条 / 最近 7 条"));
    w.press_text("结果未知");
    assert!(labels(&mut w).contains("共 1 条") && labels(&mut w).contains("model-3"));
    w.press_text("取消");
    assert!(labels(&mut w).contains("共 1 条") && labels(&mut w).contains("model-2"));
    w.press_text("失败或断流");
    assert!(labels(&mut w).contains("共 1 条") && labels(&mut w).contains("model-4"));
    let (tx, rx) = mpsc::channel();
    w.state.proxy.report_requests = Some(tx);
    w.press_text("预览脱敏报告");
    let query = rx.try_recv().unwrap();
    assert!(
        query.params["scope"] == "filtered"
            && query.params["matched"] == 1
            && query.params["items"][0]["id"] == "row-4"
    );
    w.key(Key::Escape, Modifiers::NONE);
    w.press_text("全部状态");
    w.press_text("搜索模型、分组、会话、来源或状态码");
    w.run(vec![Event::Text("model-0".into())]);
    assert!(labels(&mut w).contains("没有符合条件的请求"));
    w.press_text("重置日志筛选");
    assert!(labels(&mut w).contains("共 4 条"));
    w.press_text("查看全部日志");
    assert!(labels(&mut w).contains("共 7 条"));
    w.press_text("返回通道监控");
    assert_eq!(w.state.page, Page::Monitor);
    w.state.core.close().await;
}

#[tokio::test]
async fn a_new_snapshot_between_mouse_down_and_up_cannot_select_the_new_first_row() {
    let mut w = small_window().await;
    let mut a = row(1, 43123456, "43123456");
    let b = row(2, 789, "https://example.invalid/synthetic");
    a["providerName"] = json!("private-source-43123456");
    put(&mut w, &[a.clone(), b.clone()]);
    w.state.go_tab(Page::Monitor, 0);
    let shown = labels(&mut w);
    assert!(!shown.contains("43123456") && !shown.contains("example.invalid"));
    let p = label(&w.idle(), "名称已隐藏").center();
    for pressed in [true, false] {
        if !pressed {
            put(&mut w, &[b.clone(), a.clone()]);
        }
        w.run(vec![
            Event::PointerMoved(p),
            Event::PointerButton {
                pos: p,
                pressed,
                button: PointerButton::Primary,
                modifiers: Modifiers::NONE,
            },
        ]);
    }
    w.idle();
    assert_eq!(w.state.page, Page::Monitor);
    click_n(&mut w, "名称已隐藏", 1);
    assert!(labels(&mut w).contains("model-1") && !labels(&mut w).contains("43123456"));
    w.state.hidden = true;
    w.idle();
    w.state.hidden = false;
    assert!(labels(&mut w).contains("健康范围已失效"));
    w.press_text("返回通道监控");
    assert_eq!(w.state.page, Page::Monitor);
    w.state.core.close().await;
}

#[tokio::test]
async fn returning_follows_reordered_source_and_restores_the_ordinary_log_page() {
    let mut w = small_window().await;
    let mut rows = (1..=40)
        .map(|i| row(i, 90000 + i as u64, &format!("来源{i}")))
        .collect::<Vec<_>>();
    put(&mut w, &rows);
    w.state.go_tab(Page::Proxy, 5);
    w.press_text("下一页");
    w.press_text("下一页");
    assert!(labels(&mut w).contains("第 3 / 3 页"));
    w.state.go_tab(Page::Monitor, 0);
    w.press_text("下一页");
    w.press_text("来源11");
    assert!(labels(&mut w).contains("model-11"));
    rows.swap(0, 10);
    put(&mut w, &rows);
    w.press_text("返回通道监控");
    assert!(labels(&mut w).contains("第 1 / 4 页") && labels(&mut w).contains("来源11"));
    w.state.go_tab(Page::Proxy, 5);
    let normal = labels(&mut w);
    assert!(normal.contains("第 3 / 3 页") && !normal.contains("健康范围"));
    w.state.core.close().await;
}

#[tokio::test]
async fn visible_health_badges_search_without_selecting_a_private_id_or_breaking_ties() {
    let mut w = small_window().await;
    let mut a = row(1, 85301, "同名");
    a["providerId"] = json!("group:85301");
    let mut b = a.clone();
    b["model"] = json!("model-2");
    b["providerId"] = json!("other");
    let mut standalone = sample("no-group");
    // 同一段可见短码既代表组又代表无分组供应商。只有显式前缀能区分两种来源。
    standalone["providerId"] = a["providerId"].clone();
    standalone["providerName"] = json!("独立");
    let code = usage::labels::code("group:85301");
    let mut lookalike = row(3, 85302, "同名");
    lookalike["model"] = json!(format!("other-{code}"));
    let mut unsent = b.clone();
    unsent["attempts"] = json!(0);
    put(&mut w, &[a.clone(), b, standalone, lookalike, unsent]);
    let before = w.state.data_epoch;
    w.state.go_tab(Page::Monitor, 0);
    let group = format!("分组 [{code}]");
    let supplier = format!("供应商 [{code}]");
    let health = labels(&mut w);
    assert!(health.contains(&group) && health.contains(&supplier));
    click_n(&mut w, "同名", 0);
    let search = |w: &mut Window, q: &str, expected: usize| {
        w.press_text("搜索模型、分组、会话、来源或状态码");
        w.run(vec![Event::Text(q.into())]);
        let view = labels(w);
        assert!(
            view.contains(&format!("共 {expected} 条")),
            "短码检索不符：{q}，{view}"
        );
        for _ in q.chars() {
            w.key(Key::Backspace, Modifiers::NONE);
        }
    };
    assert!(labels(&mut w).contains("健康范围 2 条"));
    for q in [&code, &format!("[{}]", code.to_uppercase()), &group] {
        search(&mut w, q, 2);
    }
    search(&mut w, "85301", 0);
    w.press_text("查看全部日志");
    search(&mut w, &code, 3);
    search(&mut w, &format!("[{code}]"), 3);
    search(&mut w, &group, 2);
    search(&mut w, &supplier, 1);
    search(&mut w, "group:85301", 0);
    put(&mut w, &[a]);
    search(&mut w, &code, 1);
    assert_eq!(before, w.state.data_epoch);
    w.state.core.close().await;
}
