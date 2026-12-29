//! 来源标题使用同一份目录短码和字形度量，不把省略后的文字用于选择或提交。
use super::*;

pub(in crate::ui) struct Source<'a> {
    name: &'a str,
    tag: &'a str,
}

impl<'a> Source<'a> {
    pub(in crate::ui) fn plain(name: &'a str) -> Self {
        Self { name, tag: "" }
    }

    pub(in crate::ui) fn tagged(name: &'a str, tag: &'a str) -> Self {
        Self { name, tag }
    }

    pub(super) fn row(row: &'a Value) -> Self {
        Self {
            name: row["name"]
                .as_str()
                .unwrap_or_else(|| s(row, "providerName"))
                .trim(),
            tag: s(row, "sourceTag"),
        }
    }

    // 只核对该客户端已读取的本机目录，避免从别的客户端借用同名来源的短码。
    pub(in crate::ui) fn catalog(app: &'a Studio, client: &str) -> Option<&'a Arc<Value>> {
        app.cache
            .get(&key(client))
            .and_then(|cache| cache.value.as_ref())
            .filter(|data| valid(data, client))
    }

    pub(in crate::ui) fn provider(app: &'a Studio, client: &str, row: &'a Value) -> Self {
        let entry = Self::catalog(app, client).and_then(|data| {
            arr(&data["providers"]).iter().find(|p| {
                p["id"] == row["id"]
                    && p["appType"] == row["appType"]
                    && s(p, "name") == s(row, "name").trim()
            })
        });
        Self::row(entry.unwrap_or(row))
    }

    pub(in crate::ui) fn full(&self) -> String {
        if self.tag.is_empty() {
            self.name.to_owned()
        } else {
            format!("{} [{}]", self.name, self.tag)
        }
    }

    // 长名称通常保留首尾；如果省略处恰好是命中词，优先保留它、开头的身份和末尾的短码。
    pub(in crate::ui) fn matched_layout(
        &self,
        ui: &Ui,
        width: f32,
        font: FontId,
        ink: Color32,
        term: &str,
    ) -> Arc<egui::Galley> {
        let normal = self.layout(ui, width, font.clone(), ink);
        if term.is_empty() || normal.text().to_lowercase().contains(term) {
            return normal;
        }
        let Some(start) = self.name.to_lowercase().find(term) else {
            return normal;
        };
        // 大小写转换可能改变非 ASCII 字节数，边界不一致时沿用安全的首尾排版。
        let Some(matched) = self.name.get(start..start + term.len()) else {
            return normal;
        };
        if matched.to_lowercase() != term {
            return normal;
        }
        let head: String = self.name[..start].chars().take(8).collect();
        let gap = if head.len() < start { "…" } else { "" };
        let tail = if start + term.len() < self.name.len() {
            "…"
        } else {
            ""
        };
        let snippet = format!("{head}{gap}{matched}{tail}");
        Source::tagged(&snippet, self.tag).layout(ui, width, font, ink)
    }

    pub(in crate::ui) fn layout(
        &self,
        ui: &Ui,
        width: f32,
        font: FontId,
        ink: Color32,
    ) -> Arc<egui::Galley> {
        let layout = |name: &str| {
            let mut job =
                egui::text::LayoutJob::simple_singleline(name.to_owned(), font.clone(), ink);
            if !self.tag.is_empty() {
                let spacer = if name.is_empty() { "" } else { " " };
                job.append(
                    &format!("{spacer}[{}]", self.tag),
                    0.,
                    egui::TextFormat::simple(FontId::monospace(11.5), ink),
                );
            }
            ui.painter().layout_job(job)
        };
        let full = layout(self.name);
        if full.size().x <= width || self.name.is_empty() {
            return full;
        }
        // 在真实排版上量左右两端；短码与省略号先占位，名称给尾部约六成，
        // 让共同前缀很长的“……上海 / ……杭州”等仍能靠末尾辨认。
        let row = &full.rows[0];
        let n = self.name.chars().count().min(row.glyphs.len());
        let budget = width - layout("…").size().x;
        if n < 2 || budget <= 0. {
            return layout("");
        }
        let mut head = 1;
        let mut tail = n - 1;
        let end = row.x_offset(n);
        while head + 1 < tail {
            let left = row.x_offset(head);
            let right = end - row.x_offset(tail);
            let grow_head = row.x_offset(head + 1) + right <= budget;
            let grow_tail = left + end - row.x_offset(tail - 1) <= budget;
            if grow_tail && (!grow_head || right <= left * 1.45) {
                tail -= 1;
            } else if grow_head {
                head += 1;
            } else {
                break;
            }
        }
        // 拼接处字距与原文可能不同，再按当前 DPI 复量。优先留下末尾字和短码。
        let joiner = |c: char| c.is_whitespace() || matches!(c, '·' | '|' | '｜' | '/' | '-' | '—');
        loop {
            let first: String = row.glyphs[..head].iter().map(|g| g.chr).collect();
            let last: String = row.glyphs[tail..n].iter().map(|g| g.chr).collect();
            let result = layout(&format!(
                "{}…{}",
                first.trim_end_matches(joiner),
                last.trim_start_matches(joiner)
            ));
            if result.size().x <= width {
                return result;
            }
            if head > 1 {
                head -= 1;
            } else if tail + 1 < n {
                tail += 1;
            } else {
                let last = layout(&last);
                return if last.size().x <= width {
                    last
                } else {
                    layout("")
                };
            }
        }
    }
}
