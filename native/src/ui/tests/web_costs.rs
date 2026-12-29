//! 合成账户、用量、密钥汇总与分组成本，仅在隔离原生窗口中核对显示。

use super::*;

// 与界面共用本地查询日，合成日历不依赖某次验收时间或系统时区。
fn days_ago(n: u64) -> chrono::NaiveDate {
    chrono::Local::now().date_naive() - chrono::Days::new(n)
}

fn sample() -> Value {
    json!({"dashboard":{"stats":{
        "total_actual_cost":"8e-1","today_cost":100,"today_requests":"3e0","total_requests":-1,
        "today_tokens":"2141","total_tokens":"1.5","total_cache_read_tokens":"9e2",
        "total_input_tokens":75,"total_cache_creation_tokens":"25.00"
    },"keyUsageFallback":[{"api_key_id":1,"today_actual_cost":"0.25"},{"api_key_id":2,"today_actual_cost":null}],
    "trend":[{"date":days_ago(3).to_string(),"requests":"0","actual_cost":"0"},{"date":days_ago(2).to_string(),"requests":"3","cost":3},
        {"date":days_ago(1).to_string(),"requests":"1e0","actual_cost":"1e-12"},{"date":days_ago(0).to_string(),"requests":"2.2","actual_cost":"2.50e-1"}],
    "models":[{"model":"missing","cost":10},{"model":"zero","actual_cost":"0"},{"model":"tiny","actual_cost":"1e-12"}],
    "recentLogs":[{"model":"tiny","actual_cost":"1e-12"}]}})
}

fn seed(w: &mut Window, snapshot: &Value) {
    let account = json!({"id":42,"balance":"-1.25","total_recharged":25});
    w.state
        .put("auth", json!({"authenticated":true,"account":account}));
    w.state.put("account", account);
    w.state.put("用量.密钥名称", json!({"items":[]}));
    w.state.put("usage", snapshot.clone());
    w.state.put("分组.用量概览", snapshot.clone());
    w.state.put(
        "分组.密钥列表",
        json!({"total":1,"items":[{"id":1,"name":"示例","status":"active",
        "today_actual_cost":"0","total_actual_cost":"0.0000000001"}]}),
    );
}

fn screen(w: &mut Window) -> Vec<(String, Rect)> {
    let frame = w.idle();
    assert!(frame.platform_output.commands.iter().all(|c| !matches!(
        c,
        egui::OutputCommand::OpenUrl(_) | egui::OutputCommand::CopyText(_)
    )));
    // 右对齐文本的锚点在右端，按实际字形范围及裁剪区判断，不能从锚点再向右加一次宽度。
    fn scan(shape: &egui::Shape, clip: Rect, labels: &mut Vec<(String, Rect)>) {
        match shape {
            egui::Shape::Vec(shapes) => {
                for part in shapes {
                    scan(part, clip, labels)
                }
            }
            egui::Shape::Text(text) => {
                let rect = text.galley.rect.translate(text.pos.to_vec2());
                if !text.galley.elided && clip.expand(1.).contains_rect(rect) {
                    labels.push((text.galley.text().to_owned(), rect));
                }
            }
            _ => {}
        }
    }
    let screen = Rect::from_min_size(Pos2::ZERO, w.size);
    let mut result = Vec::new();
    for item in &frame.shapes {
        scan(&item.shape, screen.intersect(item.clip_rect), &mut result);
    }
    result
}

#[tokio::test]
async fn online_group_and_key_cards_share_amounts_without_dispatching_more_work() {
    let mut w = super::usage_log::small_window().await;
    let data = sample();
    seed(&mut w, &data);
    let epoch = w.state.data_epoch;
    for theme in ["light", "dark"] {
        w.state.apply_theme(theme);
        w.state.go_tab(Page::Usage, 0);
        let labels = screen(&mut w);
        for value in [
            "-1.25",
            "0.25",
            "0.80",
            "密钥部分汇总 · 1/2 项有值",
            "占输入 1,000（含写入）· 90%",
            "总请求 —",
            "累计词元 —",
            "账户累计实扣 0.80 点",
            "0 实扣为零",
            "— 未上报",
        ] {
            assert!(
                labels.iter().any(|(s, _)| s == value),
                "用量首屏未见：{value}。可见读数：{labels:?}"
            );
        }
        assert!(labels.iter().any(|(s, _)| s == "0") && labels.iter().any(|(s, _)| s == "—"));
        w.state.go_tab(Page::Groups, 2);
        let labels = screen(&mut w);
        for value in [
            "-1.25 点",
            "0.25 点",
            "密钥部分汇总 · 1/2 项有值",
            "缓存读取 900 · 占输入 1,000（含写入）· 90%",
        ] {
            assert!(
                labels.iter().any(|(s, _)| s == value),
                "分组首屏未见：{value}。可见读数：{labels:?}"
            );
        }
        let order: Vec<_> = labels
            .iter()
            .filter(|(name, _)| matches!(name.as_str(), "tiny" | "zero" | "missing"))
            .map(|(name, _)| name.as_str())
            .collect();
        assert_eq!(order, ["tiny", "zero", "missing"]);
        w.state.go_tab(Page::Groups, 1);
        let labels = screen(&mut w);
        assert!(
            labels
                .iter()
                .any(|(s, _)| s.contains("今日  0.00 点") && s.contains("累计  <0.00000001 点"))
        );
    }
    assert_eq!(epoch, w.state.data_epoch, "只读显示不得补查或写入");
    assert_eq!(*w.state.data("usage"), data);
    assert!(w.state.core.db.snapshot().unwrap().is_empty());
    w.state.core.close().await;
}

#[tokio::test]
async fn zero_missing_values_and_tiny_rows_are_distinct_even_without_trend_data() {
    let mut w = super::usage_log::small_window().await;
    let mut data = sample();
    data["dashboard"]["trend"] = json!([]);
    data["dashboard"]["stats"]["today_actual_cost"] = json!("0.00");
    data["dashboard"]["stats"]["total_actual_cost"] = json!("1e-12");
    data["dashboard"]["stats"]["total_cache_creation_tokens"] = Value::Null;
    seed(&mut w, &data);
    w.state.go_tab(Page::Usage, 0);
    let epoch = w.state.data_epoch;
    let labels = screen(&mut w);
    for value in [
        "0.00",
        "<0.00000001",
        "输入明细不全 · 缺写入量",
        "暂无趋势数据",
    ] {
        assert!(
            labels.iter().any(|(s, _)| s == value),
            "缺失或微量读数错误：{value}"
        );
    }
    assert!(
        !labels
            .iter()
            .any(|(s, _)| s.contains("部分汇总") || s.contains("没有网站明细"))
    );
    data["dashboard"]["stats"]["today_actual_cost"] = json!("+2");
    data["dashboard"]["keyUsageFallback"] = json!([]);
    data["dashboard"]["stats"]["total_cache_creation_tokens"] = json!(0);
    data["dashboard"]["stats"]["total_cache_read_tokens"] = json!(0);
    data["dashboard"]["stats"]["total_input_tokens"] = json!(0);
    w.state.put("usage", data);
    let labels = screen(&mut w);
    assert!(labels.iter().any(|(s, _)| s == "实扣未上报"));
    assert!(labels.iter().any(|(s, _)| s.contains("无有效输入")));
    assert_eq!(epoch, w.state.data_epoch);
    w.state.core.close().await;
}

#[tokio::test]
async fn microbalance_quota_and_an_absent_day_survive_the_small_window_roundtrip() {
    let mut w = super::usage_log::small_window().await;
    let mut data = sample();
    data["dashboard"]["trend"] = json!([
        {"date":days_ago(6).to_string(),"requests":2,"actual_cost":1},
        {"date":days_ago(5).to_string(),"requests":1,"actual_cost":0},
        {"date":days_ago(3).to_string(),"requests":3,"actual_cost":0.5},
        {"date":days_ago(2).to_string(),"requests":1}
    ]);
    seed(&mut w, &data);
    w.state.put(
        "account",
        json!({"id":42,"balance":"4e-5","total_recharged":0.00004}),
    );
    w.state.put("分组.密钥列表",json!({"items":[{"id":1,"name":"小额","quota":2.5,"quota_used":"0.00004","today_actual_cost":0,"total_actual_cost":0}],"total":1}));
    let epoch = w.state.data_epoch;
    w.state.go_tab(Page::Groups, 2);
    let labels = screen(&mut w);
    assert!(labels.iter().any(|(s, _)| s == "0.00004 点 · 充值"));
    assert_eq!(labels.iter().filter(|(s, _)| s == "0.00004 点").count(), 2);
    assert!(labels.iter().any(|(s, _)| s == "缺 1 天"));
    let x = |ago| {
        let day = days_ago(ago).format("%m-%d").to_string();
        labels.iter().find(|(s, _)| s == &day).unwrap().1.center().x
    };
    assert!((x(4) - (x(5) + x(3)) / 2.).abs() < 1.5);
    assert!((x(3) - x(5)) > 1.9 * (x(2) - x(3)));
    w.state.go_tab(Page::Usage, 0);
    let labels = screen(&mut w);
    for expected in [
        "0.00004",
        "累计充值 0.00004",
        "缺 1 天",
        "缺",
        "— 未上报",
        "0 实扣为零",
    ] {
        assert!(
            labels.iter().any(|(s, _)| s == expected),
            "用量首屏未见：{expected}。可见项：{labels:?}"
        );
    }
    for width in [920., 1440.] {
        w.size.x = width;
        w.state.go_tab(Page::Groups, 1);
        let labels = screen(&mut w);
        assert!(
            labels.iter().any(|(s, _)| s.contains("0.00004 / 2.5")),
            "额度读数不全：{labels:?}"
        );
    }
    assert_eq!(w.state.data_epoch, epoch);
    assert_eq!(*w.state.data("usage"), data);
    assert!(w.state.core.db.snapshot().unwrap().is_empty());
    w.state.core.close().await;
}

#[tokio::test]
async fn both_trends_explain_outside_rows_repeated_days_and_partial_coverage() {
    let mut w = super::usage_log::small_window().await;
    let mut data = sample();
    let row = |n, value| json!({"date":days_ago(n).to_string(),"requests":1,"actual_cost":value});
    let week: Vec<Value> = (0..7).rev().map(|n| row(n, 0.23)).collect();
    let mut outside = week.clone();
    outside[0] = row(7, 999.);
    let mut duplicate = week.clone();
    duplicate.insert(2, row(5, 0.30));
    for (rows, expected) in [
        (outside, "范围外 1 条未绘制"),
        (duplicate, "范围内 8 条 · 同日多条未合并"),
        (week[1..6].to_vec(), "实际返回 5 天"),
        (vec![row(8, 999.)], "没有可绘制的范围内记录。"),
    ] {
        data["dashboard"]["trend"] = json!(rows);
        seed(&mut w, &data);
        let before = w.state.data_epoch;
        for (page, tab) in [(Page::Groups, 2), (Page::Usage, 0)] {
            w.state.go_tab(page, tab);
            let labels = screen(&mut w);
            assert!(
                labels.iter().any(|(s, _)| s.contains(expected)),
                "趋势说明不完整：{expected} {labels:?}"
            );
            if rows.len() == 8 && page == Page::Groups {
                assert!(
                    labels.iter().any(|(s, _)| s == "#1") && labels.iter().any(|(s, _)| s == "#8")
                );
            }
            if rows.len() == 7 {
                assert!(
                    labels
                        .iter()
                        .any(|(s, _)| s.starts_with("查询 ") && s.contains("返回 "))
                );
            }
        }
        assert_eq!(w.state.data_epoch, before);
        assert_eq!(*w.state.data("usage"), data);
        assert_eq!(*w.state.data("分组.用量概览"), data);
    }
    assert!(w.state.core.db.snapshot().unwrap().is_empty());
    w.state.core.close().await;
}
