use super::*;
use std::collections::BTreeSet;

mod download;
mod image;
mod local;
mod mcp;

const MCP: &str = "扩展.MCP";
pub(super) const PROMPTS: &str = "扩展.提示词";
const SKILLS: &str = "扩展.技能";
const DOWNLOAD: &str = "扩展.下载";
const IMAGES: &str = "扩展.生图";
pub(super) const BACKUPS: &str = "扩展.备份";
const IMPORT: &str = "扩展.导入来源";
const RESTORE: &str = "扩展.还原";
const PREVIEW: &str = "扩展.恢复检查";
pub(super) const RESCUE_PREVIEW: &str = "助手.恢复检查";

// 短编号用于区分同一秒内的同名快照；所有实际操作始终使用完整编号。
pub(super) fn backup_tag(id: &str) -> String {
    let tail = id.chars().rev().take(6).collect::<Vec<_>>();
    format!("#{}", tail.iter().rev().collect::<String>())
}
pub(super) fn backup_title(v: &Value) -> String {
    let reason = crate::configs::backup_reason(s(v, "reason"));
    if reason.starts_with("应用系统提示词预设前 · ") {
        reason.to_owned()
    } else {
        format!("{reason}前")
    }
}

/// 首先对将要恢复的具体快照做检查。即使选择「最近一份」，确认后也只恢复预览的编号。
pub(super) fn check_restore(app: &mut Studio, id: &str, client: &str, rescue: bool) {
    if app.launch.demo {
        app.notice("演示模式不读取或恢复真实配置。");
        return;
    }
    if !app.busy(PREVIEW) && !app.busy(RESCUE_PREVIEW) && app.modal.is_none() {
        app.request(
            if rescue { RESCUE_PREVIEW } else { PREVIEW },
            "GET",
            "/api/desktop/backups/preview",
            json!({"id":id,"appType":client}),
        );
    }
}

pub(super) fn handle_restore(app: &mut Studio) {
    for (key, rescue) in [(PREVIEW, false), (RESCUE_PREVIEW, true)] {
        let Some(value) = app.take_result(key) else {
            continue;
        };
        if (rescue && app.page != Page::Assistant)
            || (!rescue && (app.page != Page::Settings || app.tab != 1 || app.extensions.tab != 5))
        {
            continue;
        }
        let row = match value {
            Ok(v) => v,
            Err(e) => {
                app.warn(e.message);
                continue;
            }
        };
        let id = s(&row, "id");
        let explanation = format!(
            "{} · {} · {} · {}，涉及 {} 个文件。\n\n{}\n\n覆盖前会再备份当前内容，快照中原本不存在的文件将被移除。不覆盖当前 Codex 交互登录。",
            app_name(s(&row, "appType")),
            time_label(s(&row, "createdAt")),
            backup_tag(id),
            backup_title(&row),
            display(&row["fileCount"]),
            s(&row, "summary")
        );
        let params = json!({"backupId":id,"review":row["review"]});
        if rescue {
            app.confirm(
                "确认恢复这份配置？",
                &explanation,
                assistant::RESCUE,
                "POST",
                "/api/desktop/backups/rescue",
                params,
                "",
                &[],
            );
        } else {
            app.confirm(
                "确认恢复这份配置？",
                &explanation,
                RESTORE,
                "POST",
                "/api/desktop/backups/restore",
                params,
                "已恢复备份，重启对应客户端后使用新配置。",
                &[
                    BACKUPS,
                    MCP,
                    PROMPTS,
                    IMAGES,
                    DOWNLOAD,
                    "overview",
                    "status",
                    "accounts",
                    "providers",
                    "fast",
                    "settings",
                ],
            );
        }
    }
}

#[derive(Default)]
pub(super) struct State {
    pub(super) tab: usize,
    last_frame: u64,
    last_tab: usize,
    mcp: mcp::Servers,
    local: local::Local,
    download: download::Download,
    image: image::Image,
}

impl State {
    pub(super) fn clear_sensitive(&mut self) {
        self.mcp.clear_sensitive();
        self.image.clear_sensitive();
        self.download.clear_sensitive();
    }
}

pub(super) fn show(app: &mut Studio, ui: &mut Ui) {
    let frame = ui.ctx().cumulative_frame_nr();
    if frame > app.extensions.last_frame.saturating_add(1)
        || app.extensions.last_tab != app.extensions.tab
    {
        app.extensions.clear_sensitive();
        if app.extensions.tab == 5 && !app.launch.demo {
            app.invalidate(BACKUPS);
            app.invalidate(PREVIEW);
            app.extensions.local.reset_backup_page();
        }
    }
    app.extensions.last_frame = frame;
    // 标签顺序和偏好设置入口由外层统一呈现，此处只按原内部编号分发。
    app.extensions.last_tab = app.extensions.tab;
    let mut state = std::mem::take(&mut app.extensions);
    ui.push_id(("扩展页", state.tab), |ui| match state.tab {
        0 => state.mcp.show(app, ui),
        1 => state.local.presets(app, ui),
        2 => state.local.skills(app, ui),
        3 => state.download.show(app, ui),
        4 => state.image.show(app, ui),
        5 => state.local.backups(app, ui),
        6 => state.local.import(app, ui),
        _ => state.mcp.show(app, ui),
    });
    if app.page == Page::Settings && app.tab == 1 {
        app.extensions = state;
    }
}

fn choices(values: &[(&str, &str)]) -> Vec<(String, String)> {
    values
        .iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect()
}

fn selected(ui: &mut Ui, chosen: &mut BTreeSet<String>, key: &str, label: &str) -> bool {
    let mut on = chosen.contains(key);
    if ui.checkbox(&mut on, label).changed() {
        if on {
            chosen.insert(key.to_owned());
        } else {
            chosen.remove(key);
        }
        return true;
    }
    false
}

fn multiline(ui: &mut Ui, value: &mut String, hint: &str, rows: usize, limit: usize) {
    ui.add(
        TextEdit::multiline(value)
            .hint_text(hint)
            .desired_rows(rows)
            .desired_width(f32::INFINITY)
            .char_limit(limit),
    );
}

fn copy(ui: &mut Ui, label: &str, text: &str) {
    if button(ui, label).clicked() {
        ui.ctx().copy_text(text.to_owned());
    }
}

fn preview(ui: &mut Ui, id: impl std::hash::Hash, content: &str, height: f32) {
    let color = palette(ui);
    Frame::new()
        .fill(color.bg)
        .corner_radius(7.)
        .inner_margin(10.)
        .show(ui, |ui| {
            ui.set_min_width(ui.available_width().max(1.));
            ScrollArea::vertical()
                .max_height(height)
                .id_salt(id)
                .auto_shrink([false, true])
                .show(ui, |ui| {
                    let visible = if content.len() > 65536 {
                        short(content, 30000)
                    } else {
                        content.to_owned()
                    };
                    ui.add(
                        Label::new(RichText::new(visible).size(13.).color(color.text))
                            .wrap()
                            .selectable(true),
                    );
                    if content.chars().take(30001).count() > 30000 && content.len() > 65536 {
                        hint(ui, "预览仅显示开头部分，复制时将使用完整内容。");
                    }
                });
        });
}

fn summary(ui: &mut Ui, system: &Value) {
    if !system.is_object() {
        return;
    }
    let changed = arr(&system["changedPaths"]);
    if system["applied"] == true {
        ui.horizontal_wrapped(|ui| {
            chip(
                ui,
                &format!("已变更 {} 个文件", changed.len()),
                palette(ui).good,
            );
            if system["backupId"].is_string() {
                hint(ui, "已生成可还原的配置备份。");
            }
        });
        if !changed.is_empty() {
            ui.collapsing("查看本次写入路径", |ui| {
                for file in changed {
                    hint(ui, &display(file));
                }
            });
        }
    } else {
        hint(ui, "当前文件已符合所选设置，没有重复写入。");
    }
    warnings(ui, system);
}

fn warnings(ui: &mut Ui, value: &Value) {
    for text in arr(&value["warnings"]).iter().filter_map(Value::as_str) {
        ui.colored_label(palette(ui).warn, text);
    }
}

fn header(app: &mut Studio, ui: &mut Ui, key: &str, path: &str, title: &str) -> Arc<Value> {
    page_header(app, ui, key, path, title, "").0
}

fn page_header(
    app: &mut Studio,
    ui: &mut Ui,
    key: &str,
    path: &str,
    title: &str,
    action: &str,
) -> (Arc<Value>, bool) {
    app.load(key, path);
    let data = app.data(key);
    let mut clicked = false;
    ui.horizontal(|ui| {
        section(ui, title);
        if let Some(list) = data.as_array() {
            chip(ui, &list.len().to_string(), palette(ui).muted);
        }
        right(ui, |ui| {
            if !action.is_empty() {
                clicked = primary(ui, action).clicked();
            }
            let label = if key == IMPORT {
                "重新检测"
            } else {
                "刷新"
            };
            if icon_button(ui, Icon::Refresh, label).clicked() {
                app.reload(key, path);
            }
        });
    });
    app.feedback(ui, key);
    (data, clicked)
}

fn route(s: &str) -> String {
    percent_encoding::utf8_percent_encode(s, percent_encoding::NON_ALPHANUMERIC).to_string()
}

#[derive(Default)]
struct Search {
    term: String,
    page: usize,
}
impl Search {
    fn input(&mut self, ui: &mut Ui, placeholder: &str) -> String {
        if filter(ui, &mut self.term, placeholder).changed() {
            self.page = 0;
        }
        self.term.trim().to_lowercase()
    }
    fn range(&mut self, ui: &mut Ui, count: usize) -> std::ops::Range<usize> {
        const PER: usize = 12;
        let pages = count.div_ceil(PER).max(1);
        self.page = self.page.min(pages - 1);
        if count > PER {
            ui.horizontal_wrapped(|ui| {
                hint(
                    ui,
                    &format!("共 {count} 项 · 第 {} / {pages} 页", self.page + 1),
                );
                if ui
                    .add_enabled_ui(self.page > 0, |ui| button(ui, "上一页"))
                    .inner
                    .clicked()
                {
                    self.page -= 1;
                }
                if ui
                    .add_enabled_ui(self.page + 1 < pages, |ui| button(ui, "下一页"))
                    .inner
                    .clicked()
                {
                    self.page += 1;
                }
            });
        }
        let start = self.page * PER;
        start..(start + PER).min(count)
    }
}
