//! 快速切换与供应商页共用匹配器。只检索已有视图，不请求目录、试用模型或切换线路。
use super::*;
use connection::Source;
use groups::catalog::find::number as group_number;
use std::sync::{LazyLock, Weak};

#[cfg(test)]
thread_local! {
    // 只在隔离测试中计数，不记录查询内容或模型名称。
    pub(in crate::ui) static MODEL_VISITS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

// 数字越小越靠前。先比较命中强度，再比较名称、默认模型、可用模型与分组。
pub(in crate::ui) fn quality(text: &str, term: &str) -> Option<u8> {
    if text.is_empty() || (text.is_ascii() && (term.len() > text.len() || !term.is_ascii())) {
        return None;
    }
    folded_quality(&text.to_lowercase(), term)
}

fn folded_quality(lower: &str, term: &str) -> Option<u8> {
    if lower == term {
        Some(0)
    } else if lower.starts_with(term) {
        Some(1)
    } else {
        lower.contains(term).then_some(2)
    }
}

// 半角斜杠既可分隔中文标签，也可能是文件路径。紧凑写法只接受一处分隔，
// 多段名称要求斜杠两侧都有空格；路径根、扩展名、空段、反斜杠等仍不展示。
fn label_separators(text: &str) -> bool {
    if text.contains([':', '.', '~', '%', '\\', '#']) {
        return false;
    }
    let mut count = 0;
    for part in text.split('/') {
        let label = part.trim();
        if !label
            .chars()
            .any(|c| matches!(c, '㐀'..='䶿' | '一'..='鿿'))
            || matches!(
                label,
                "用户" | "桌面" | "文档" | "下载" | "文件夹" | "凭据" | "配置文件"
            )
        {
            return false;
        }
        count += 1;
    }
    count == 2 || text.matches(" / ").count() + 1 == count
}

fn model_segments(text: &str) -> bool {
    crate::api::model_slug(text)
        && text.split_once('/').is_some_and(|(vendor, name)| {
            !vendor.contains(['.', ':'])
                && !name.contains(['/', ':'])
                && !matches!(
                    vendor.to_ascii_lowercase().as_str(),
                    "users"
                        | "home"
                        | "etc"
                        | "tmp"
                        | "var"
                        | "private"
                        | "root"
                        | "usr"
                        | "appdata"
                        | "windows"
                        | "config"
                        | "credentials"
                        | "secrets"
                )
                && !name.rsplit_once('.').is_some_and(|(_, ext)| {
                    matches!(
                        ext.to_ascii_lowercase().as_str(),
                        "toml"
                            | "json"
                            | "yaml"
                            | "yml"
                            | "ini"
                            | "pem"
                            | "key"
                            | "log"
                            | "txt"
                            | "conf"
                    )
                })
                && crate::api::model_slug(name)
        })
}

// 字段白名单之外，拒绝错填在名称里的地址、密钥、账号和路径；不让隐藏值成为搜索侧信道。
pub(in crate::ui) fn safe(text: &str, model: bool) -> bool {
    static PRIVATE: LazyLock<regex::Regex> = LazyLock::new(|| {
        regex::Regex::new(concat!(
            r"(?i-u)://|[\\@?=&]|(?:^|\s)(?:[a-z]:|[~.]/)|\.\.|",
            r"\b(?:[a-z0-9-]+\.)+(?:com|net|org|cn|dev|io|ai|app|local|invalid|test|site|cloud)\b|",
            r"\b(?:\d{1,3}\.){3}\d{1,3}\b|\d{11,}|[a-z0-9_]{32,}|",
            r"\b[0-9a-f]{8}-(?:[0-9a-f]{4}-){3}[0-9a-f]{12}\b|",
            r"\bsk-|gh[pousr]_|github_pat_|(?:token|bearer|cookie|api[_ -]?key|password|secret|",
            r"authorization|account|email|login|user(?:name)?)[\s:=_-]|账号|帐号|邮箱|密码|密钥|令牌"
        ))
        .expect("来源隐私筛选规则无效")
    });
    !text.is_empty()
        && text.len() <= 2048
        && !text.chars().any(|c| {
            c.is_control() || matches!(c, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
        })
        && (!text.contains('/')
            || if model {
                model_segments(text)
            } else {
                label_separators(text)
            })
        && !PRIVATE.is_match(text)
        && crate::redact(text) == text
}

#[derive(Clone)]
pub(in crate::ui) struct Hit {
    pub index: usize,
    pub client: &'static str,
    pub quality: u8,
    id: String,
    name: String,
    tag: String,
    pub detail: String,
    values: [std::ops::Range<usize>; 2],
    model_fragment: Option<std::ops::Range<usize>>,
}

// 只记录命中模型内部的显示范围。取自已有匹配结果，既不把供应商词当模型词，
// 也不把查找框的原始输入、未过滤的字段或额外的模型记录带到渲染路径。
fn model_fragment(model: &str, words: &[&str]) -> Option<std::ops::Range<usize>> {
    let lower = model.to_lowercase();
    let longest = words.iter().max_by_key(|w| w.chars().count())?;
    let first = lower.find(*longest)?;
    let mut span = first..first + longest.len();
    // 支持「multilingual draft」和倒序输入。只合并原文中相邻的实际片段。
    for word in words {
        let start = lower.find(*word)?;
        let end = start + word.len();
        let separator = |s: &str| s.chars().all(|c| matches!(c, '-' | '_' | '.' | '/' | ' '));
        if end <= span.start && separator(&lower[end..span.start]) {
            span.start = start;
        } else if start >= span.end && separator(&lower[span.end..start]) {
            span.end = end;
        }
    }
    if span.start == 0 || span.end == lower.len() {
        return None;
    }
    if model.is_ascii() {
        return Some(span);
    }
    // 例如 İ 变成小写会增加字节数。用原文字符边界还原范围，不能直接截取小写偏移。
    let mut offset = 0;
    let mut begin = None;
    for (index, ch) in model.char_indices() {
        if offset == span.start {
            begin = Some(index);
        }
        offset += ch.to_lowercase().map(char::len_utf8).sum::<usize>();
        if offset == span.end {
            return Some(begin?..index + ch.len_utf8());
        }
    }
    None
}

impl Hit {
    pub(in crate::ui) fn title(&self) -> Source<'_> {
        Source::tagged(&self.name, &self.tag)
    }

    // 类型、分隔符和组号固定占位。只在两个值的内部省略，短字段用不完的宽度给长字段。
    pub(in crate::ui) fn detail_layout(
        &self,
        ui: &Ui,
        width: f32,
        font: FontId,
        ink: Color32,
        term: &str,
    ) -> Arc<egui::Galley> {
        let layout = |s: &str| ui.painter().layout_no_wrap(s.to_owned(), font.clone(), ink);
        let full = layout(&self.detail);
        if full.size().x <= width {
            return full;
        }
        let [a, b] = &self.values;
        let left = &self.detail[a.clone()];
        let right = &self.detail[b.clone()];
        let compose = |first: &str, second: &str| {
            layout(&format!(
                "{}{first}{}{second}{}",
                &self.detail[..a.start],
                &self.detail[a.end..b.start],
                &self.detail[b.end..]
            ))
        };
        let free = (width - compose("", "").size().x - 2.).max(0.);
        let left_width = layout(left)
            .size()
            .x
            .min((free * 0.5).max(free - layout(right).size().x));
        let fit =
            |s: &str, budget| Source::plain(s).matched_layout(ui, budget, font.clone(), ink, term);
        let first = fit(left, left_width);
        let second = fit(right, free - first.size().x);
        // 模型命中时模型在第一段。普通首尾已经足够辨认则保持原排版，不动第二段分组。
        if let Some(span) = &self.model_fragment
            && first.text() != left
            && (!first.text().contains(&left[span.clone()]) || first.text().ends_with('…'))
        {
            let before = &left[..span.start];
            let after = &left[span.end..];
            let boundary = ['-', '_', '.', '/', ' '];
            let prefix = before.split(boundary).next().unwrap_or_default();
            let suffix = after.rsplit(boundary).next().unwrap_or_default();
            let middle = &left[span.clone()];
            // 优先保留首段和用于区分相似 ID 的末段；空间不足时先让出首段。
            for (head, tail) in [(prefix, suffix), ("", suffix), ("", "")] {
                let lead = if head.len() < before.len() { "…" } else { "" };
                let trail = if tail.len() < after.len() { "…" } else { "" };
                let model = format!("{head}{lead}{middle}{trail}{tail}");
                let line = compose(&model, second.text());
                if line.size().x <= width {
                    return line;
                }
                if !tail.is_empty() {
                    // 同一卡宽下各系统的字形宽度不同。先收窄留白并微调字距；
                    // 让出首段后才用辅助文字字号复量，仍放不下再放弃区分尾标。
                    let bridge = self.detail[a.end..b.start].replacen("   ·   ", " · ", 1);
                    let text = format!(
                        "{}{model}{bridge}{}{}",
                        &self.detail[..a.start],
                        second.text(),
                        &self.detail[b.end..]
                    );
                    let smaller = [12., 11.5]
                        .into_iter()
                        .filter(|&s| head.is_empty() && s < font.size);
                    for size in std::iter::once(font.size).chain(smaller) {
                        let mut face = font.clone();
                        face.size = size;
                        let compact = ui.painter().layout_no_wrap(text.clone(), face.clone(), ink);
                        if compact.size().x <= width {
                            return compact;
                        }
                        let tighten =
                            (compact.size().x - width + 1.) / (text.chars().count() - 1) as f32;
                        if tighten <= 0.4 {
                            let mut job =
                                egui::text::LayoutJob::simple_singleline(text.clone(), face, ink);
                            job.sections[0].format.extra_letter_spacing = -tighten;
                            let fitted = ui.painter().layout_job(job);
                            if fitted.size().x <= width {
                                return fitted;
                            }
                        }
                    }
                }
            }
        }
        let line = compose(first.text(), second.text());
        if line.size().x <= width {
            line
        } else {
            // 极窄时连固定文字也放不下，仍不能越过卡片或右侧类别的边界。
            Source::plain(line.text()).layout(ui, width, font, ink)
        }
    }

    // 刷新、调整顺序或分页时只认原来源及其命中内容，绝不按行号或同名文字回退。
    pub(in crate::ui) fn same(&self, other: &Self) -> bool {
        self.client == other.client
            && self.id == other.id
            && self.name == other.name
            && self.detail == other.detail
    }
}

#[derive(Default)]
pub(in crate::ui) struct Matches {
    term: String,
    revisions: Vec<Weak<Value>>,
    pub rows: Arc<[Hit]>,
}

impl Matches {
    pub(in crate::ui) fn current(&self, app: &Studio) -> bool {
        let data = app.data("providers");
        let catalogs = APPS.map(|client| Source::catalog(app, client));
        self.revisions
            .iter()
            .map(Weak::as_ptr)
            .eq(std::iter::once(&data)
                .chain(catalogs.iter().flatten().copied())
                .map(Arc::as_ptr))
    }

    // 快照不变时，方向键、滚动和闪烁的光标都不重新遍历模型。弱引用不延长原始配置的寿命。
    pub(in crate::ui) fn update(&mut self, app: &Studio, term: &str) -> bool {
        if self.term == term && self.current(app) {
            return false;
        }
        let data = app.data("providers");
        let catalogs = APPS.map(|client| Source::catalog(app, client));
        self.revisions = std::iter::once(&data)
            .chain(catalogs.iter().flatten().copied())
            .map(Arc::downgrade)
            .collect();
        self.term = term.to_owned();
        if term.is_empty() {
            let changed = !self.rows.is_empty();
            self.rows = Arc::default();
            return changed;
        }

        // 建一次短码索引，避免批量搜索对每个供应商都重扫整份目录。
        let mut tags = HashMap::new();
        for (client, data) in APPS.into_iter().zip(catalogs) {
            if let Some(data) = data {
                for row in arr(&data["providers"]) {
                    let tag = s(row, "sourceTag");
                    if row["appType"] == client
                        && tag.len() == 8
                        && tag != s(row, "id")
                        && tag.bytes().all(|b| b.is_ascii_hexdigit())
                    {
                        tags.insert((client, s(row, "id"), s(row, "name")), tag);
                    }
                }
            }
        }
        let next = collect(arr(&data), term, &tags);
        // 周期轮询即使重建了 JSON，也不该让同一屏结果丢失鼠标按下状态或吞掉回车。
        let changed = self.rows.len() != next.len()
            || self
                .rows
                .iter()
                .zip(&next)
                .any(|(a, b)| !a.same(b) || a.tag != b.tag || a.quality != b.quality);
        self.rows = next.into();
        changed
    }
}

fn displayable(text: &str, id: &str, model: bool) -> bool {
    text != id && !(id.len() >= 8 && text.contains(id)) && safe(text, model)
}

// 纯数字（含全角）按完整组号解释，不能意外命中别家短码的一部分。
// 全数字短码仍可用卡片上的完整方括号形式精确查找。
fn short_code(tag: &str, word: &str) -> Option<u8> {
    if tag.is_empty() || word.len() > tag.len() + 2 {
        return None;
    }
    if let Some(code) = word.strip_prefix('[').and_then(|s| s.strip_suffix(']')) {
        return tag.eq_ignore_ascii_case(code).then_some(0);
    }
    if word
        .trim_start_matches(['#', '＃'])
        .chars()
        .all(|c| c.is_numeric())
    {
        return None;
    }
    if word.starts_with(['#', '＃']) {
        return tag.eq_ignore_ascii_case(word).then_some(0);
    }
    quality(tag, word)
}

// 先按名称、目录短码和绑定分组消去已满足的词。剩余词必须由同一个模型全部满足。
// 只保留当前供应商的待匹配词，复用缓冲区，不构造模型组合或对每个词重扫目录。
fn remaining<'a>(
    words: &[&'a str],
    name: &str,
    tag: &str,
    group: &str,
    group_id: Option<i64>,
    pending: &mut Vec<&'a str>,
) -> Option<(u8, u8)> {
    pending.clear();
    let group = group.to_lowercase();
    let mut rank = 0;
    let mut kind = 0;
    for &word in words {
        if let Some(id) = group_number(word) {
            if group_id == Some(id) {
                kind = 3;
                continue;
            }
            if word.starts_with(['#', '＃']) {
                return None;
            }
        }
        let best = [(name, 0), (&group, 3)]
            .into_iter()
            .filter_map(|(s, field)| folded_quality(s, word).map(|q| (q, field)))
            .chain(short_code(tag, word).map(|q| (q, 0)))
            .min();
        if let Some((q, field)) = best {
            rank = rank.max(q);
            kind = kind.max(field);
        } else {
            pending.push(word);
        }
    }
    Some((rank, kind))
}

fn model_quality(model: &str, words: &[&str]) -> Option<u8> {
    if model.is_empty() || words.is_empty() {
        return None;
    }
    if let [one] = words {
        return quality(model, one);
    }
    let lower = model.to_lowercase();
    words.iter().try_fold(0, |rank, word| {
        folded_quality(&lower, word).map(|q| rank.max(q))
    })
}

fn collect(rows: &[Value], term: &str, tags: &HashMap<(&str, &str, &str), &str>) -> Vec<Hit> {
    let mut ids = HashSet::new();
    let mut repeated = HashSet::new();
    let mut counts = HashMap::new();
    let mut entries = Vec::new();
    for (index, row) in rows.iter().enumerate() {
        let id = s(row, "id");
        if id.trim().is_empty() || !ids.insert(id) {
            repeated.insert(id);
            continue;
        }
        let Some(&client) = APPS.iter().find(|&&client| row["appType"] == client) else {
            continue;
        };
        let raw = s(row, "name").trim();
        let name = if displayable(raw, id, false) {
            raw
        } else {
            "自定义供应商"
        };
        let key = (client, name.to_lowercase());
        *counts.entry(key.clone()).or_insert(0usize) += 1;
        entries.push((index, row, id, name, key));
    }

    // 单词沿用原路径。超长粘贴仍按完整短语查找，不截去尾词后替用户选中别的来源。
    const MAX_WORDS: usize = 16;
    let mut words = Vec::new();
    let phrase;
    let term = if term.contains(char::is_whitespace) {
        words.extend(term.split_whitespace().take(MAX_WORDS + 1));
        if (2..=MAX_WORDS).contains(&words.len()) {
            phrase = words.join(" ");
            phrase.as_str()
        } else {
            words.clear();
            term
        }
    } else {
        term
    };
    let number = group_number(term);
    let explicit = term
        .split_whitespace()
        .filter(|w| w.starts_with(['#', '＃']))
        .find_map(group_number);
    let mut pending = Vec::with_capacity(words.len());
    let mut hits = Vec::new();
    for (index, row, id, name, key) in entries {
        if repeated.contains(id) {
            continue;
        }
        let group_id = row["phuketGroupId"].as_i64().filter(|&n| n > 0);
        if explicit.is_some() && explicit != group_id {
            continue;
        }
        let client = key.0;
        // 未加载该客户端目录时仍可区分同名来源；本地短码只用于目视核对，不含原始编号。
        let tag = if let Some(tag) = tags.get(&(client, id, name)) {
            (*tag).to_owned()
        } else if counts[&key] > 1 {
            use sha2::{Digest, Sha256};
            format!("#{}", hex::encode(&Sha256::digest(id)[..4]))
        } else {
            String::new()
        };
        let model = s(row, "model").trim();
        let group = s(row, "phuketGroupName").trim();
        let model = if displayable(model, id, true) {
            model
        } else {
            ""
        };
        let group = if displayable(group, id, false) {
            group
        } else {
            ""
        };
        let mut best = [(name, 0), (model, 1), (group, 3)]
            .into_iter()
            .filter_map(|(text, kind)| quality(text, term).map(|q| (q, kind, text)))
            .chain(short_code(&tag, term).map(|q| (q, 0, "")))
            .chain((number.is_some() && number == group_id).then_some((0, 3, group)))
            .min_by_key(|&(q, kind, _)| (q, kind));
        let mut combined = None;
        if best.is_none() && !words.is_empty() {
            let Some((rank, kind)) = remaining(&words, &key.1, &tag, group, group_id, &mut pending)
            else {
                continue;
            };
            combined = if pending.is_empty() {
                Some((rank, kind, ""))
            } else {
                model_quality(model, &pending).map(|q| (q, 1, model))
            };
        }
        for item in arr(&row["availableModels"]) {
            if best.is_some_and(|(q, kind, _)| q == 0 && kind <= 2) {
                break;
            }
            #[cfg(test)]
            MODEL_VISITS.set(MODEL_VISITS.get() + 1);
            let Some(extra) = item.as_str().map(str::trim).filter(|s| *s != model) else {
                continue;
            };
            // 每个可用模型最多访问一次；完整短语命中始终覆盖之前的拆词候选。
            if (words.is_empty() || extra.contains(' '))
                && let Some(q) = quality(extra, term)
                && best.is_none_or(|(rank, kind, _)| (q, 2) < (rank, kind))
                && displayable(extra, id, true)
            {
                best = Some((q, 2, extra));
            } else if best.is_none()
                && !words.is_empty()
                && combined.is_none_or(|(q, _, _)| q != 0)
                && let Some(q) = model_quality(extra, &pending)
                && combined.is_none_or(|(rank, _, _)| q < rank)
                && displayable(extra, id, true)
            {
                combined = Some((q, 2, extra));
            }
        }
        let split = best.is_none();
        let Some((quality, kind, text)) = best.or(combined) else {
            continue;
        };
        let default = if model.is_empty() { "未指定" } else { model };
        let model_field = if kind == 2 {
            ("可用模型 · ", text, None)
        } else {
            ("默认模型 · ", default, None)
        };
        let model_fragment = if matches!(kind, 1 | 2) {
            model_fragment(
                model_field.1,
                if split {
                    &pending
                } else {
                    std::slice::from_ref(&term)
                },
            )
        } else {
            None
        };
        let mut fields = [model_field, ("分组 · ", group, group_id)];
        if kind == 3 {
            fields.swap(0, 1);
        }
        // 生成原始全文时记下值的边界，避免把名称中的分隔符误识别成字段。
        let mut detail = String::new();
        let values = fields.map(|(label, value, number)| {
            if value.is_empty() && number.is_none() {
                return detail.len()..detail.len();
            }
            if !detail.is_empty() {
                detail.push_str("   ·   ");
            }
            detail.push_str(label);
            let start = detail.len();
            detail.push_str(value);
            let span = start..detail.len();
            if let Some(id) = number {
                if !value.is_empty() {
                    detail.push(' ');
                }
                detail.push_str(&format!("#{id}"));
            }
            span
        });
        hits.push((
            (split, quality, kind, row["isCurrent"] != true),
            Hit {
                index,
                client,
                // 快捷框会再次按等级稳定排序，组合不能挤掉整句、指令或精确编号。
                quality: if split { 2 } else { quality },
                id: id.to_owned(),
                name: name.to_owned(),
                tag,
                detail,
                values,
                model_fragment,
            },
        ));
    }
    hits.sort_by_key(|(rank, _)| *rank);
    hits.into_iter().map(|(_, hit)| hit).collect()
}
