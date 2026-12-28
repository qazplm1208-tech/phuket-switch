//! 只在用户主动打开时读取对话标题。离开页面立即释放标题、选择票据与文字预览。
use super::*;
use thread_activity::{FORK, LIST, TEXT};

#[derive(Default)]
pub(in crate::ui) struct View {
    query: String,
    page: usize,
    source_note: String,
    reveal_list: bool,
    reveal_reply: bool,
    pub(in crate::ui) open: bool,
}

pub(super) fn busy(app: &Studio) -> bool {
    app.thread_activity.running() || [LIST, FORK, TEXT].iter().any(|key| app.busy(key))
}
fn forget_selection(app: &mut Studio) {
    app.usage.threads.source_note.clear();
    app.usage.threads.reveal_reply = false;
    app.invalidate(FORK);
    app.invalidate(TEXT);
}
fn forget_results(app: &mut Studio) {
    forget_selection(app);
    app.usage.threads.reveal_list = false;
    app.invalidate(LIST);
}
pub(super) fn clear(app: &mut Studio) {
    app.usage.threads = View::default();
    if app
        .modal
        .as_ref()
        .is_some_and(|m| matches!(m.query.key.as_str(), FORK | TEXT))
    {
        app.modal = None;
    }
    forget_results(app);
}

// 深链只提取会话编号，不打开外部应用，不把附带参数当成搜索词。
fn normalized_query(raw: &str) -> Result<String, &'static str> {
    let q = raw.trim();
    let lower = q.to_ascii_lowercase();
    let link = lower.strip_prefix("codex://threads/");
    let id = link.map_or(lower.as_str(), |v| {
        let path = v.split(['?', '#']).next().unwrap_or_default();
        path.strip_suffix('/').unwrap_or(path)
    });
    if id.len() == 36 && uuid::Uuid::try_parse(id).is_ok_and(|v| !v.is_nil() && v.to_string() == id)
    {
        return Ok(id.to_owned());
    }
    if lower.starts_with("codex:") || q.contains("://") || q == uuid::Uuid::nil().to_string() {
        return Err("链接或 ID 格式不对。请从 Codex 复制完整的 codex://threads/… 对话链接。");
    }
    if q.len() == 8 && q.bytes().all(|c| c.is_ascii_hexdigit()) {
        return Err("短 ID 只能用于核对。请粘贴完整对话链接、完整 ID 或输入标题。");
    }
    if q.chars().count() > 100 || q.chars().any(char::is_control) {
        return Err("请输入不超过 100 字的单行标题，或粘贴完整对话链接。");
    }
    Ok(q.to_owned())
}

fn open(app: &mut Studio, next: &str) {
    let Ok(query) = normalized_query(&app.usage.threads.query) else {
        return;
    };
    forget_results(app);
    let view = &mut app.usage.threads;
    view.open = true;
    view.reveal_list = true;
    view.page = if next.is_empty() { 1 } else { view.page + 1 };
    view.query = query;
    let body = json!({"search":view.query,"next":next});
    app.request(LIST, "POST", "/api/desktop/accounts/threads", body);
}

fn title(item: &Value) -> &str {
    let name = s(item, "title").trim();
    if name.is_empty() || name.strip_prefix("未命名对话 · ") == Some(s(item, "shortId")) {
        "未命名对话"
    } else {
        name
    }
}

fn identity(item: &Value) -> String {
    let time = item["updatedAt"]
        .as_i64()
        .and_then(|n| chrono::DateTime::from_timestamp(n, 0))
        .map(|t| {
            t.with_timezone(&chrono::Local)
                .format("%Y-%m-%d %H:%M:%S")
                .to_string()
        })
        .unwrap_or_else(|| "时间未知".into());
    format!("短 ID {} · {time}", s(item, "shortId"))
}

fn row(app: &mut Studio, ui: &mut Ui, item: &Value, route: &str, locked: bool, ambiguous: bool) {
    let name = title(item);
    let info = identity(item);
    let ticket = s(item, "ticket");
    let reason = if item["busy"] == true {
        Some("对话正在进行，结束后请刷新。")
    } else if ambiguous {
        Some("同名且短 ID 和时间相同，请粘贴完整对话链接核对。")
    } else {
        None
    };
    ui.separator();
    let description = |ui: &mut Ui| {
        ui.add(Label::new(RichText::new(name).strong()).wrap());
        hint(ui, &info);
    };
    if let Some(message) = reason {
        description(ui);
        hint(ui, message);
        return;
    }
    let actions = |ui: &mut Ui| {
        ui.add_enabled_ui(!locked, |ui| {
            let text = button(ui, "仅文字")
                .on_hover_text("先确认，再预览可见文字。不创建分支。")
                .clicked();
            (text, primary(ui, "接续对话").clicked())
        })
        .inner
    };
    // 窄屏显式换行，避免在标题占满一行后把整组按钮挤进零宽区域。
    let width = ui.available_width();
    let (text, fork) = if width < 465. {
        description(ui);
        ui.horizontal(actions).inner
    } else {
        ui.horizontal(|ui| {
            let w = width - 192.;
            ui.allocate_ui_with_layout(vec2(w, 43.), Layout::top_down(Align::Min), |ui| {
                ui.set_width(w);
                description(ui);
            });
            actions(ui)
        })
        .inner
    };
    if !text && !fork {
        return;
    }
    forget_selection(app);
    app.usage.threads.source_note = format!("{info} · {name}");
    app.usage.threads.reveal_reply = true;
    let context = format!("{route}\n{info}\n「{name}」");
    let params = json!({"ticket":ticket,"confirm":true});
    if text {
        app.confirm(
            "预览可见文字？",
            &format!("{context}\n\n只在本机预览最近的用户文字与最终回复，最多 32,000 字。不含工具输出、推理或附件，不创建分支，也不会自动发送。复制前请核对隐私信息。"),
            TEXT, "POST", "/api/desktop/accounts/transcript", params, "", &[],
        );
    } else {
        app.confirm(
            "在当前线路接续这条对话？",
            &format!("{context}\n\n请先等原任务结束。Codex 将在本机创建带历史的新分支；相同进度会优先定位已有分支。原对话保留，之后不会自动同步。\n\n不会自动发消息。继续聊天时，历史、工具结果和附件可能发往目标线路。旧推理或附件不兼容时可改用「仅文字」。"),
            FORK, "POST", "/api/desktop/accounts/continue", params, "", &[],
        );
    }
}
pub(super) fn show(app: &mut Studio, ui: &mut Ui, blocked: Option<&str>) {
    let opened = app.usage.threads.open;
    let locked = busy(app) || blocked.is_some();
    let p = palette(ui);
    card(ui, |ui| {
        ui.horizontal_wrapped(|ui| {
            section(ui, "接续旧对话");
            right(ui, |ui| {
                if opened {
                    if ui
                        .add_enabled_ui(!busy(app), |ui| button(ui, "收起"))
                        .inner
                        .clicked()
                    {
                        clear(app);
                    }
                } else if ui
                    .add_enabled_ui(!locked && !app.launch.demo, |ui| button(ui, "选择对话"))
                    .inner
                    .clicked()
                {
                    open(app, "");
                }
            });
        });
        hint(
            ui,
            "官方订阅和 API 供应商之间可接续旧对话。原对话保留，两个分支不会自动同步。",
        );
        if app.launch.demo && !opened {
            hint(ui, "演示模式不读取本机对话，请在非演示模式下使用。");
        } else if let Some(reason) = blocked {
            hint(ui, reason);
        }
        if !app.usage.threads.open || !opened {
            thread_activity::show(app, ui);
            return;
        }
        ui.add_space(3.);
        let reveal = app.usage.threads.reveal_list && !locked;
        if reveal {
            app.usage.threads.reveal_list = false;
            if ui.clip_rect().bottom() - ui.cursor().top() < 215. {
                ui.scroll_to_cursor(Some(Align::Min));
            }
        }
        let stacked = ui.available_width() < 355.;
        let search_controls = |ui: &mut Ui| {
            let width = if stacked {
                f32::INFINITY
            } else {
                ui.available_width() - 111.
            };
            let text = TextEdit::singleline(&mut app.usage.threads.query)
                .hint_text("标题、Codex 对话链接或完整 ID")
                .desired_width(width);
            let edit = ui.add_enabled(!locked, text);
            if reveal
                && app.modal.is_none()
                && !app.feedback_box.visible
                && !app.tutorial
                && app.search.is_none()
            {
                edit.request_focus();
            }
            if edit.changed() {
                forget_results(app);
            }
            let enter =
                edit.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) && !locked;
            let clicked = ui
                .add_enabled_ui(!locked, |ui| button(ui, "查询 / 刷新"))
                .inner
                .clicked();
            (edit, clicked || enter)
        };
        let (edit, search) = if stacked {
            ui.vertical(search_controls).inner
        } else {
            ui.horizontal(search_controls).inner
        };
        if let Err(message) = normalized_query(&app.usage.threads.query) {
            // 单行输入框按回车会交出焦点。仅在提交非法条件时归还，不影响 Tab 切换。
            if search {
                edit.request_focus();
            }
            ui.colored_label(p.warn, message);
            return;
        }
        if search {
            open(app, "");
            return;
        }
        if let Some(message) = app.thread_activity.pending_hint() {
            ui.horizontal_wrapped(|ui| {
                ui.add(egui::Spinner::new().size(14.));
                hint(ui, message);
            });
        } else {
            for key in [LIST, FORK, TEXT] {
                app.feedback(ui, key);
            }
        }
        if [LIST, FORK, TEXT]
            .iter()
            .any(|key| app.error(key).is_some())
            && ui.link("反馈对话问题").clicked()
        {
            app.feedback_box.open("config");
        }
        let page = app.data(LIST);
        if !page["items"].is_array() {
            if !busy(app) && app.error(LIST).is_none() {
                hint(
                    ui,
                    "按 Enter 或点“查询 / 刷新”查看匹配项。清空后查询可返回完整列表。",
                );
            }
            return;
        }
        let route = match s(&page, "target") {
            "openai" => "来源：API 供应商 → 目标：官方订阅",
            "custom" => "来源：官方订阅 → 目标：当前 API 供应商",
            _ => {
                hint(ui, "未能确认目标线路，请刷新列表。");
                return;
            }
        };
        let route_label = ui.horizontal_wrapped(|ui| {
            ui.add(Label::new(RichText::new(route).strong()).wrap());
            hint(
                ui,
                &format!("第 {} 页 · 本机未归档主对话", app.usage.threads.page),
            );
        });
        let items = arr(&page["items"]);
        let query = &app.usage.threads.query;
        if query.len() == 36
            && uuid::Uuid::try_parse(query).is_ok()
            && !items.is_empty()
            && (items.len() != 1
                || !s(&page, "next").is_empty()
                || s(&items[0], "shortId") != &query[..8])
        {
            hint(ui, "链接没有唯一匹配的对话，请重新复制完整链接并刷新。");
            return;
        }
        if items.is_empty() {
            hint(
                ui,
                "未找到对话。请核对来源线路和当前账号；已归档的对话不在这里。未命名对话可用完整链接查找。",
            );
        } else if items.iter().any(|item| title(item) == "未命名对话") {
            hint(
                ui,
                "未命名对话请核对短 ID 和更新时间，或粘贴完整对话链接查找。",
            );
        }
        let result = app.data(FORK);
        let id = s(&result, "id");
        if !id.is_empty() && !app.busy(FORK) && app.error(FORK).is_none() {
            hint(ui, &format!("原对话 · {}", app.usage.threads.source_note));
            ui.horizontal_wrapped(|ui| {
                let status = if result["existing"] == true {
                    "已找到原先的接续分支"
                } else {
                    "已创建接续分支"
                };
                ui.label(
                    RichText::new(format!(
                        "{status} · {}",
                        id.chars().take(8).collect::<String>()
                    ))
                    .strong(),
                );
                if button(ui, "复制新对话链接").clicked() {
                    ui.ctx().copy_text(format!("codex://threads/{id}"));
                    app.notice("已复制新对话链接。");
                }
            });
            hint(
                ui,
                "请在 Codex 打开新分支。若列表未刷新，等当前任务完成后重启 Codex。",
            );
            if !s(&result, "warning").is_empty() {
                ui.colored_label(p.warn, s(&result, "warning"));
            }
        }
        let visible = app.data(TEXT);
        let text = s(&visible, "text");
        if !text.is_empty() && !app.busy(TEXT) && app.error(TEXT).is_none() {
            hint(ui, &format!("原对话 · {}", app.usage.threads.source_note));
            ui.horizontal_wrapped(|ui| {
                if button(ui, "复制文字").clicked() {
                    ui.ctx().copy_text(text.into());
                    app.notice("已复制，请在目标线路新对话中粘贴。");
                }
                if button(ui, "关闭预览").clicked() {
                    forget_selection(app);
                }
                hint(
                    ui,
                    if visible["partial"] == true {
                        "仅最近部分文字，已截断"
                    } else {
                        "仅可见文字，不含推理与工具结果"
                    },
                );
            });
            if app.data(TEXT).is_null() {
                return;
            }
            ScrollArea::vertical()
                .max_height(144.)
                .id_salt(("可见文字", &app.usage.threads.source_note))
                .show(ui, |ui| {
                    ui.add(Label::new(text).selectable(true).wrap());
                });
        }
        let reveal_reply = app.usage.threads.reveal_reply && (!id.is_empty() || !text.is_empty());
        if reveal_reply {
            app.usage.threads.reveal_reply = false;
        }
        let list = ScrollArea::vertical()
            .id_salt((
                "跨线路对话",
                app.usage.threads.page,
                &app.usage.threads.query,
            ))
            // 外层视口剩余空间不足时仍给列表保留两行操作区；内容少时按实际高度收缩。
            .min_scrolled_height(210.)
            .max_height(270.)
            .auto_shrink([false, true])
            .show(ui, |ui| {
                for item in items {
                    let ambiguous = items.iter().any(|other| {
                        other["ticket"] != item["ticket"]
                            && other["shortId"] == item["shortId"]
                            && other["updatedAt"] == item["updatedAt"]
                            && title(other) == title(item)
                    });
                    ui.push_id(s(item, "ticket"), |ui| {
                        row(app, ui, item, route, locked, ambiguous)
                    });
                }
            });
        // 回执可能把下一行挤出小窗口，只在回包时定位一次，不重置列表内部滚动。
        if reveal_reply
            && (route_label.response.rect.top() < ui.clip_rect().top()
                || list.inner_rect.bottom() > ui.clip_rect().bottom())
        {
            ui.scroll_to_rect_animation(
                route_label.response.rect,
                Some(Align::Min),
                egui::style::ScrollAnimation::none(),
            );
        }
        ui.horizontal_wrapped(|ui| {
            if app.usage.threads.page > 1
                && ui
                    .add_enabled_ui(!locked, |ui| button(ui, "回到首页"))
                    .inner
                    .clicked()
            {
                open(app, "");
            }
            let next = s(&page, "next");
            if !next.is_empty()
                && ui
                    .add_enabled_ui(!locked, |ui| button(ui, "下一页"))
                    .inner
                    .clicked()
            {
                open(app, next);
            }
        });
    });
}

#[cfg(test)]
#[test]
fn thread_search_accepts_only_the_identifier_from_a_deep_link() {
    let id = "1234abcd-1234-5678-9abc-000000000001";
    let link = format!(" CODEX://threads/{}/?from=test#section ", id.to_uppercase());
    assert_eq!(normalized_query(&link).as_deref(), Ok(id));
    assert_eq!(normalized_query(id).as_deref(), Ok(id));
    assert_eq!(normalized_query("  测试标题  ").as_deref(), Ok("测试标题"));
    assert!(normalized_query(&"测".repeat(100)).is_ok());
    assert!(normalized_query(&"测".repeat(101)).is_err());
    for value in [
        "1234abcd",
        "codex://threads/不完整",
        "https://example.invalid",
        "codex://other/123",
        "00000000-0000-0000-0000-000000000000",
    ] {
        assert!(normalized_query(value).is_err());
    }
}
