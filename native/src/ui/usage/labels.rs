//! 本机记录的展示名与筛选键分离。会话沿用代理已生成的匿名短码，不显示原始 ID。
use super::*;
use sha2::{Digest, Sha256};
use std::{cell::RefCell, sync::Weak};

pub(in crate::ui) fn code(id: &str) -> String {
    hex::encode(&Sha256::digest(id)[..4])
}

pub(in crate::ui) fn session(tag: &str) -> String {
    if tag.is_empty() {
        "未归属".into()
    } else if tag.len() == 12 && tag.bytes().all(|b| b.is_ascii_hexdigit())
        || tag.starts_with("会话")
            && tag.chars().count() <= 12
            && tag.chars().all(|c| matches!(c, '一'..='鿿'))
            && providers::find::safe(tag, false)
    {
        tag.to_owned()
    } else {
        format!("会话-{}", code(tag))
    }
}

pub(super) fn session_option(row: &Value, tag: &str) -> String {
    let label = session(tag);
    match chrono::DateTime::parse_from_rfc3339(s(row, "createdAt")) {
        Ok(time) => format!(
            "{} · {label}",
            time.with_timezone(&chrono::Local).format("%m-%d %H:%M")
        ),
        Err(_) => label,
    }
}

#[derive(Default)]
pub(in crate::ui) struct Sources {
    snapshot: Weak<Value>,
    codes: HashMap<String, String>,
    visible: [RefCell<HashSet<String>>; 2],
    log_terms: Vec<LogTerms>,
    health: bool,
}

pub(in crate::ui) struct LogTerms {
    alias: String,
    source_code: Option<String>,
    health_badge: Option<String>,
    pub(in crate::ui) terminal: &'static str,
    pub(in crate::ui) text: String,
}

// 只规范化可见短码的括号和标签前缀，不把不相邻的任意字段拼成一次命中。
pub(in crate::ui) fn log_query(raw: &str) -> String {
    let q = raw.trim().to_lowercase();
    if let Some((name, suffix)) = q.rsplit_once(char::is_whitespace) {
        let code = suffix
            .strip_prefix('[')
            .and_then(|v| v.strip_suffix(']'))
            .unwrap_or(suffix);
        let name = name.trim_end();
        if code.len() == 8 && code.bytes().all(|b| b.is_ascii_hexdigit()) && name != "会话" {
            let name = name
                .strip_prefix("供应商 ")
                .or_else(|| name.strip_prefix("分组 "))
                .unwrap_or(name);
            return format!("{} [{code}]", name.trim_start());
        }
    }
    q
}

impl LogTerms {
    pub(in crate::ui) fn exact_label(&self, query: &str) -> bool {
        let bare = query
            .strip_prefix('[')
            .and_then(|v| v.strip_suffix(']'))
            .unwrap_or(query);
        if let Some(badge) = &self.health_badge
            && (query == badge
                || bare.len() == 8 && badge.strip_suffix(']').is_some_and(|s| s.ends_with(bare)))
        {
            return true;
        }
        if let Some(code) = &self.source_code
            && (bare == code || query.ends_with(']') && self.text.lines().any(|line| line == query))
        {
            return true;
        }
        let q = query.strip_prefix("会话 ").unwrap_or(query).trim_start();
        !q.is_empty()
            && (self.alias == q
                || self.alias.strip_prefix("会话-") == Some(q)
                || self.alias.len() == 12
                    && self.alias.is_ascii()
                    && q.len() == 8
                    && self.alias.ends_with(q))
    }
}

// 旧配置有把内部编号填入显示名的记录，定位前后都不能把编号当标题。
pub(in crate::ui) fn contains_group_id(row: &Value, name: &str) -> bool {
    row["phuketGroupId"]
        .as_u64()
        .filter(|&id| id > 0)
        .is_some_and(|id| {
            let raw = id.to_string();
            name == raw
                || name.contains(&format!("#{raw}"))
                || raw.len() >= 8 && name.contains(&raw)
        })
}

impl Sources {
    // 只缓存本快照中通过隐私检查的短标签，不留错误正文或被拒绝的值。
    fn visible(&self, raw: &str, model: bool) -> bool {
        let allowed = &self.visible[usize::from(model)];
        if allowed.borrow().contains(raw) {
            return true;
        }
        if (raw.len() >= 47 && raw.to_ascii_lowercase().contains("fb1-"))
            || !providers::find::safe(raw, model)
        {
            return false;
        }
        if raw.len() <= 128 {
            allowed.borrow_mut().insert(raw.to_owned());
        }
        true
    }

    pub(in crate::ui) fn model<'a>(&self, raw: &'a str) -> &'a str {
        if raw.is_empty() {
            "—"
        } else if self.visible(raw, true) {
            raw
        } else {
            "模型已隐藏"
        }
    }

    fn name<'a>(&self, row: &'a Value) -> &'a str {
        let raw = s(row, "providerName").trim();
        let id = s(row, "providerId");
        if raw.is_empty() {
            "未命名供应商"
        } else if raw == id
            || id.len() >= 8 && raw.contains(id)
            || self.health && contains_group_id(row, raw)
            || !self.visible(raw, false)
        {
            "供应商已隐藏"
        } else {
            raw
        }
    }
    // 只在日志快照变更时识别同名和截短后重名；代号不取自真实编号的首尾。
    pub(super) fn collect(rows: &[Value]) -> Self {
        let mut ids = HashSet::new();
        let mut names = HashMap::new();
        let mut result = Self::default();
        for row in rows {
            let id = s(row, "providerId");
            if id.is_empty() || !ids.insert((id, s(row, "providerName"), s(row, "phuketGroupName")))
            {
                continue;
            }
            for caption in [short(result.name(row), 36), result.source_name(row)] {
                if let Some(previous) = names.insert(caption.to_lowercase(), id)
                    && previous != id
                {
                    for key in [previous, id] {
                        result.codes.entry(key.into()).or_insert_with(|| code(key));
                    }
                }
            }
        }
        result
    }
    pub(in crate::ui) fn observe(&mut self, log: &Arc<Value>) {
        let current = Arc::downgrade(log);
        if !self.snapshot.ptr_eq(&current) {
            *self = Self::collect(arr(&log["items"]));
            self.snapshot = current;
        }
    }

    // 健康范围另需防止把误填在名称中的分组编号带入日志。普通日志保留原有显示和查询。
    pub(in crate::ui) fn set_health(&mut self, health: bool) {
        if self.health != health {
            self.health = health;
            self.log_terms.clear();
        }
    }

    // 仅在本快照首次搜索时生成。别名与可搜文字取自展示层，不以隐藏字段作反查索引。
    pub(in crate::ui) fn log_terms(&mut self, log: &Arc<Value>) -> &[LogTerms] {
        self.observe(log);
        if self.log_terms.is_empty() {
            let mut aliases = HashMap::new();
            let mut badges = lab::health::Badges::default();
            self.log_terms = arr(&log["items"])
                .iter()
                .map(|row| {
                    let tag = conversation(row);
                    let alias = if tag.is_empty() && !model_request(row) {
                        String::new()
                    } else {
                        aliases
                            .entry(tag)
                            .or_insert_with(|| session(tag).to_ascii_lowercase())
                            .clone()
                    };
                    let status =
                        counter(&row["statusCode"]).map_or_else(String::new, |v| v.to_string());
                    let text = [
                        self.model(s(row, "model")),
                        self.model(s(row, "effectiveModel")),
                        self.name(row),
                        &self.provider(row, 36),
                        &self.log_source(row),
                        app_name(s(row, "appType")),
                        &status,
                        &alias,
                    ]
                    .join("\n")
                    .to_lowercase();
                    LogTerms {
                        alias,
                        source_code: self.codes.get(s(row, "providerId")).cloned(),
                        health_badge: badges.for_row(row),
                        // 终态单独按整词比较，不并入模糊文本；文件读完沿用行内标记。
                        terminal: proxy::status(row).0,
                        text,
                    }
                })
                .collect();
        }
        &self.log_terms
    }

    pub(super) fn provider(&self, row: &Value, limit: usize) -> String {
        self.with_code(row, short(self.name(row), limit))
    }

    pub(in crate::ui) fn log_source(&self, row: &Value) -> String {
        self.with_code(row, self.source_name(row))
    }

    fn source_name(&self, row: &Value) -> String {
        let group = s(row, "phuketGroupName").trim();
        let id = s(row, "providerId");
        if group.is_empty() {
            short(self.name(row), 30)
        } else if group != id
            && !(id.len() >= 8 && group.contains(id))
            && !(self.health && contains_group_id(row, group))
            && self.visible(group, false)
        {
            short(group, 30)
        } else {
            "分组已隐藏".into()
        }
    }

    fn with_code(&self, row: &Value, value: String) -> String {
        if let Some(code) = self.codes.get(s(row, "providerId")) {
            format!("{value} [{code}]")
        } else {
            value
        }
    }

    pub(super) fn filter(
        &self,
        ui: &mut Ui,
        key: &str,
        selected: &mut String,
        items: &[(String, String)],
        placeholder: &str,
    ) -> bool {
        let width = ui.available_width();
        let label = items
            .iter()
            .find(|(id, _)| id == selected)
            .map(|(_, caption)| caption.as_str())
            .unwrap_or(if selected.is_empty() {
                placeholder
            } else {
                "原选项已失效"
            });
        let gap = ui.spacing();
        let room =
            (width - 2. * gap.button_padding.x - gap.icon_width - gap.icon_spacing - 3.).max(10.);
        let font = egui::TextStyle::Button.resolve(ui.style());
        let fits = |caption: &str| {
            ui.painter()
                .layout_no_wrap(caption.into(), font.clone(), Color32::PLACEHOLDER)
                .size()
                .x
                <= room
        };
        let mut shown = connection::Source::plain(label);
        let compact;
        if key == "供应商"
            && let Some(tag) = self.codes.get(selected)
        {
            shown = connection::Source::tagged(
                label.strip_suffix(&format!(" [{tag}]")).unwrap_or(label),
                tag,
            );
        } else if key == "会话"
            && let Some((date, tag)) = label.split_once(" · ")
            && let Some(clock) = date.get(6..)
            && !fits(label)
        {
            let tail = |n: usize| {
                let start = tag.char_indices().rev().nth(n - 1).map_or(0, |(i, _)| i);
                let dots = if start > 0 { "…" } else { "" };
                format!("{clock} · {dots}{}", &tag[start..])
            };
            let six = tail(6);
            compact = if fits(&six) { six } else { tail(4) };
            shown = connection::Source::plain(&compact);
        }
        let title = shown.layout(ui, room, font, Color32::PLACEHOLDER);
        let mut changed = false;
        ComboBox::from_id_salt(key)
            .width(width)
            .truncate()
            .selected_text(title)
            .icon(combo_indicator)
            .show_ui(ui, |ui| {
                ui.set_min_width((width - 18.).max(0.));
                for (id, caption) in items {
                    changed |= ui.selectable_value(selected, id.clone(), caption).changed();
                }
            })
            .response
            .on_hover_text(label);
        changed
    }
}
