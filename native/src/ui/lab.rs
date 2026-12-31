use super::*;
use std::time::{Duration, Instant};

mod channels;
mod check;
pub(super) mod health;
mod runner;
pub(super) mod speed;

const AUTH: &str = "/api/phuket/status";
const PROVIDERS: &str = "/api/providers";
const GROUPS: &str = "/api/phuket/groups";
const PROBE: &str = "/api/monitors/probe-local";

#[derive(Default)]
pub(super) struct State {
    owner: Option<i64>,
    connection: check::Form,
    compare: runner::Form,
    speed: speed::History,
    #[cfg(test)]
    pub(super) speed_requests: Option<mpsc::Sender<Query>>,
    chat: runner::Form,
    monitor: channels::Monitor,
}

impl State {
    pub(super) fn return_to_health(&mut self, scope: health::Scope) {
        self.monitor.return_to_health(scope);
    }

    pub(super) fn clear_local_health(&mut self) {
        self.monitor.clear_local_health();
    }

    pub(super) fn clear_sensitive(&mut self) {
        self.connection.clear_sensitive();
    }
}

fn timed(v: &Value, suffix: &str) -> String {
    let Some(n) = v
        .as_f64()
        .or_else(|| v.as_str()?.parse().ok())
        .filter(|n| n.is_finite())
    else {
        return "—".into();
    };
    let formatted = format!("{n:.2}");
    format!(
        "{}{suffix}",
        formatted.trim_end_matches('0').trim_end_matches('.')
    )
}
fn ms(v: &Value) -> String {
    timed(v, " ms")
}
fn percent(v: &Value) -> String {
    timed(v, "%")
}

fn compact_metrics(ui: &mut Ui, items: &[(&str, String)]) {
    let palette = palette(ui);
    let value_size = if ui.available_width() < 540.0 {
        14.0
    } else {
        16.0
    };
    ui.columns(items.len(), |columns| {
        for (column, (label, value)) in columns.iter_mut().zip(items) {
            column.label(RichText::new(*label).size(12.0).color(palette.muted));
            column.label(
                RichText::new(value)
                    .size(value_size)
                    .strong()
                    .color(palette.text),
            );
        }
    });
}

// 对齐原页面的 0.72fr / 1.28fr、14 像素间距。狭窄窗口依次排列参数和结果。
fn lab_grid(ui: &mut Ui, mut render: impl FnMut(&mut Ui, bool)) {
    let width = ui.available_width();
    if width < 650.0 {
        render(ui, false);
        render(ui, true);
        return;
    }
    let left = ((width - 14.0) * 0.36).max(250.0);
    ui.horizontal_top(|ui| {
        let gap = ui.spacing().item_spacing.x;
        ui.spacing_mut().item_spacing.x = 14.0;
        for (side, w) in [(false, left), (true, width - left - 14.0)] {
            ui.allocate_ui_with_layout(vec2(w, 0.0), Layout::top_down(Align::Min), |ui| {
                ui.spacing_mut().item_spacing.x = gap;
                ui.set_width(w);
                render(ui, side);
            });
        }
    });
}

// 表头和数据行使用同组列宽，避免长型号把后面的用量、延迟列挤出窗口。
fn table_row(ui: &mut Ui, weights: &[f32], mut column: impl FnMut(&mut Ui, usize)) {
    let gap = 8.0;
    let available = (ui.available_width() - gap * (weights.len() - 1) as f32).max(1.0);
    let unit = available / weights.iter().sum::<f32>();
    ui.horizontal_top(|ui| {
        ui.spacing_mut().item_spacing.x = gap;
        for (i, w) in weights.iter().enumerate() {
            let width = (unit * w).floor();
            ui.allocate_ui_with_layout(vec2(width, 0.0), Layout::top_down(Align::Min), |ui| {
                ui.set_width(width);
                ui.spacing_mut().item_spacing.y = 2.0;
                column(ui, i);
            });
        }
    });
}

fn table_header(ui: &mut Ui, weights: &[f32], names: &[&str]) {
    table_row(ui, weights, |ui, i| {
        hint(ui, names[i]);
    });
}

fn cell(ui: &mut Ui, value: &str) {
    ui.add(Label::new(RichText::new(value).size(13.0)).truncate())
        .on_hover_text(value);
}

fn copy(app: &mut Studio, ui: &mut Ui, label: &str, content: &str) {
    if !content.is_empty() && button(ui, label).clicked() {
        ui.ctx().copy_text(content.to_owned());
        app.notice("已复制到剪贴板。");
    }
}

fn feedback(app: &mut Studio, ui: &mut Ui, key: &str) {
    app.feedback(ui, key);
    if app.error(key).is_some() && !app.busy(key) && button(ui, "重新加载").clicked() {
        app.invalidate(key);
    }
}

fn owner(app: &mut Studio, ui: &mut Ui) -> bool {
    app.load("auth", AUTH);
    let auth = app.data("auth");
    if auth.is_null() {
        feedback(app, ui, "auth");
        return false;
    }
    let logged = auth["authenticated"] == true;
    let next = logged.then(|| crate::cloud::session_owner(&auth).unwrap_or_default());
    if app.lab.owner != next {
        app.lab.owner = next;
        app.lab.connection = check::Form::default();
        app.lab.monitor.reset_cloud(app.lab.owner);
        for key in [
            "测速.连接",
            "测速.新建",
            "测速.导入",
            "测速.聊天",
            "测速.模型探测",
        ] {
            app.invalidate(key);
        }
    }
    if !logged {
        let message = if app.page == Page::Monitor {
            "登录 PhuketAI 查看实时渠道状态与 60 节点时间轴"
        } else {
            "登录 PhuketAI 以使用工作台在线 + 本地两阶段连接检测"
        };
        if login_prompt(ui, message) {
            app.go_tab(Page::Groups, 2);
        }
    }
    logged
}

pub(super) fn show(app: &mut Studio, ui: &mut Ui) {
    if app.tab > 2 {
        app.tab = 0;
    }
    if tabs(
        ui,
        &mut app.tab,
        &["连接检测", "Fast 速度对比", "协议对话测试"],
    ) {
        app.lab.clear_sensitive();
    }
    match app.tab {
        0 => {
            if owner(app, ui) {
                let mut form = std::mem::take(&mut app.lab.connection);
                form.show(app, ui);
                app.lab.connection = form;
            }
            check::guide(ui);
        }
        1 | 2 => {
            let chat = app.tab == 2;
            let mut form = if chat {
                std::mem::take(&mut app.lab.chat)
            } else {
                std::mem::take(&mut app.lab.compare)
            };
            form.show(app, ui, chat);
            if chat {
                app.lab.chat = form;
            } else {
                app.lab.compare = form;
            }
        }
        _ => {}
    }
}

pub(super) fn monitor(app: &mut Studio, ui: &mut Ui) {
    ui.horizontal(|ui| {
        section(ui, "实时通道");
        right(ui, |ui| {
            if button(ui, "连接检测").clicked() {
                app.go_tab(Page::Lab, 0);
            }
        });
    });
    ui.add_space(6.);
    let online = owner(app, ui);
    let mut monitor = std::mem::take(&mut app.lab.monitor);
    monitor.show(app, ui, online);
    app.lab.monitor = monitor;
}
