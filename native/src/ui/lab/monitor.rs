//! 新站只有分组请求汇总和质量检查。这里不套用旧站的多日可用率、对话延迟或 Ping。
use super::*;

fn verdict(raw: &str) -> &'static str {
    match raw {
        "operational" => "检测通过",
        "degraded" => "检测波动",
        "error" => "检测失败",
        _ => "暂无结论",
    }
}

fn metrics(item: &Value) -> [(&'static str, String); 3] {
    let data = &item["newapi_health"];
    [
        ("请求成功率", percent(&data["success_rate_24h"])),
        ("平均请求耗时", ms(&data["avg_latency_24h_ms"])),
        ("最近检测耗时", ms(&item["primary_latency_ms"])),
    ]
}

pub(super) fn show(monitor: &mut Monitor, app: &mut Studio, ui: &mut Ui) {
    if app.busy("auth") || app.error("auth").is_some() {
        app.feedback(ui, "auth");
        return;
    }
    let key = format!("通道.新站.{}", monitor.owner);
    let detail = format!("{key}.详情");
    // 同一数字账号也可能重新登录或跨站切换，不复用早于当前登录状态的快照。
    let auth = app.cache.get("auth").map_or(0, |c| c.generation);
    if app.cache.get(&key).is_none_or(|c| c.generation < auth) {
        app.invalidate(&key);
        app.invalidate(&detail);
        monitor.detail = None;
        monitor.cloud_due = None;
    }
    let left = countdown(ui, &mut monitor.cloud_due);
    app.load(&key, MONITORS);
    let mut refresh = left == 0 && !app.busy(&key);
    ui.separator();
    ui.horizontal_wrapped(|ui| {
        section(ui, "分组监控 · 近 24 小时");
        if toggle(ui, &mut monitor.hide_gemini, "隐藏 Gemini") {
            monitor.channel_page = 0;
        }
        hint(ui, &format!("{left}s"));
        refresh |= ui
            .add_enabled_ui(!app.busy(&key), |ui| {
                icon_button(ui, Icon::Refresh, "刷新分组监控")
            })
            .inner
            .clicked();
    });
    if refresh {
        monitor.cloud_due = Some(Instant::now() + REFRESH);
        app.reload(&key, MONITORS);
        app.invalidate(&detail);
    }
    app.feedback(ui, &key);
    if app.busy(&key) || app.error(&key).is_some() {
        return;
    }
    let data = app.data(&key);
    let groups: Vec<_> = arr(&data)
        .iter()
        .filter(|item| {
            item["newapi_health"].is_object()
                && (!monitor.hide_gemini
                    || !["name", "primary_model"]
                        .iter()
                        .any(|field| s(item, field).to_ascii_lowercase().contains("gemini")))
        })
        .collect();
    if groups.is_empty() {
        empty(ui, "暂无匹配的分组", "可调整筛选条件或刷新分组监控。");
        return;
    }
    hint(
        ui,
        "成功率按分组请求统计。检测只代表最近一次检查，缺少记录不表示故障。",
    );
    let range = page_range(ui, &mut monitor.channel_page, groups.len(), 12);
    for &item in &groups[range] {
        let Some(id) = item["id"].as_i64().filter(|&n| n > 0) else {
            continue;
        };
        ui.push_id(("新站分组", id), |ui| {
            card(ui, |ui| {
                let raw = s(item, "primary_status");
                let model = s(item, "primary_model");
                let history = arr(&item["timeline"]);
                let has_models = !model.is_empty() || !arr(&item["extra_models"]).is_empty();
                if !has_models && monitor.detail == Some(id) {
                    monitor.detail = None;
                    app.invalidate(&detail);
                }
                ui.horizontal_wrapped(|ui| {
                    ui.strong(short(s(item, "name"), 36))
                        .on_hover_text(s(item, "name"));
                    let color = status(ui, raw).1;
                    chip(ui, verdict(raw), color);
                    if has_models {
                        let open = monitor.detail == Some(id);
                        if button(ui, if open { "收起明细" } else { "模型明细" }).clicked()
                        {
                            monitor.detail = (!open).then_some(id);
                            monitor.detail_page = 0;
                            app.invalidate(&detail);
                        }
                    }
                });
                if let Some(last) = history.last() {
                    let time = time_label(s(last, "checked_at"));
                    cell(ui, &format!("{model} · {time}"));
                } else {
                    hint(ui, s(&item["newapi_health"], "state"));
                }
                compact_metrics(ui, &metrics(item));
                if monitor.detail == Some(id) {
                    details(monitor, app, ui, &detail, item, id);
                }
            });
        });
    }
}

fn details(monitor: &mut Monitor, app: &mut Studio, ui: &mut Ui, key: &str, item: &Value, id: i64) {
    ui.separator();
    // 只为主动展开的分组读取一次明细，不随分页批量请求整站快照。
    app.load(key, &format!("/api/monitors/{id}/status"));
    feedback(app, ui, key);
    let data = app.data(key);
    if data["id"] != id || app.error(key).is_some() {
        return;
    }
    let models = arr(&data["models"]);
    if models.is_empty() {
        hint(ui, "暂无模型检测记录。");
        return;
    }
    let range = page_range(ui, &mut monitor.detail_page, models.len(), 12);
    let widths = [2.2, 1.2, 1.2];
    table_header(ui, &widths, &["模型", "最近结果", "检测耗时"]);
    for row in &models[range] {
        table_row(ui, &widths, |ui, column| match column {
            0 => cell(ui, s(row, "model")),
            1 => cell(ui, verdict(s(row, "latest_status"))),
            _ => cell(ui, &ms(&row["latest_latency_ms"])),
        });
    }
    let history = arr(&item["timeline"]);
    if !history.is_empty() {
        ui.collapsing(
            format!(
                "{} · 最近 {} 条检测记录",
                short(s(item, "primary_model"), 30),
                history.len()
            ),
            |ui| {
                ScrollArea::vertical().max_height(220.0).show(ui, |ui| {
                    table_header(ui, &widths, &["检测时间", "检测结果", "检测耗时"]);
                    for row in history.iter().rev() {
                        table_row(ui, &widths, |ui, column| match column {
                            0 => cell(ui, &time_label(s(row, "checked_at"))),
                            1 => cell(ui, verdict(s(row, "status"))),
                            _ => cell(ui, &ms(&row["latency_ms"])),
                        });
                    }
                });
            },
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_samples_are_neutral_and_traffic_is_not_check_latency() {
        assert_eq!(verdict("unknown"), "暂无结论");
        assert_eq!(verdict("error"), "检测失败");
        assert!(
            metrics(&json!({"newapi_health":{}}))
                .iter()
                .all(|(_, v)| v == "—")
        );
        let item = json!({"newapi_health":{"success_rate_24h":0,"avg_latency_24h_ms":328},
            "primary_latency_ms":76,"availability_7d":99.5,"primary_ping_latency_ms":11});
        assert_eq!(
            metrics(&item).map(|(_, value)| value),
            ["0%", "328 ms", "76 ms"]
        );
    }
}
