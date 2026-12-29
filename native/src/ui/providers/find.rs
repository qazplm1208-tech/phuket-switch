//! 快速切换与供应商页共用匹配器。只检索已有视图，不请求目录、试用模型或切换线路。
use super::*;
use connection::Source;
use std::sync::{LazyLock, Weak};

// 数字越小越靠前。先比较命中强度，再比较名称、默认模型、可用模型与分组。
pub(in crate::ui) fn quality(text: &str, term: &str) -> Option<u8> {
    if text.is_empty() || (text.is_ascii() && !term.is_ascii()) {
        return None;
    }
    let lower = text.to_lowercase();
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
}

impl Hit {
    pub(in crate::ui) fn title(&self) -> Source<'_> {
        Source::tagged(&self.name, &self.tag)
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

    let number = term
        .strip_prefix('#')
        .unwrap_or(term)
        .parse::<u64>()
        .ok()
        .filter(|&n| n > 0);
    let mut hits = Vec::new();
    for (index, row, id, name, key) in entries {
        if repeated.contains(id) {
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
        let group_id = row["phuketGroupId"].as_u64().filter(|&n| n > 0);
        let mut best = [(name, 0), (&tag, 0), (model, 1), (group, 3)]
            .into_iter()
            .filter_map(|(text, kind)| quality(text, term).map(|q| (q, kind, text)))
            .chain((number.is_some() && number == group_id).then_some((0, 3, group)))
            .min_by_key(|&(q, kind, _)| (q, kind));
        for item in arr(&row["availableModels"]) {
            if best.is_some_and(|(q, kind, _)| q == 0 && kind <= 2) {
                break;
            }
            if let Some(extra) = item.as_str().map(str::trim)
                && extra != model
                && let Some(q) = quality(extra, term)
                && best.is_none_or(|(rank, kind, _)| (q, 2) < (rank, kind))
                && displayable(extra, id, true)
            {
                best = Some((q, 2, extra));
            }
        }
        let Some((quality, kind, text)) = best else {
            continue;
        };
        let group = match group_id {
            Some(id) if group.is_empty() => format!("#{id}"),
            Some(id) => format!("{group} #{id}"),
            None => group.to_owned(),
        };
        let default = if model.is_empty() { "未指定" } else { model };
        let mut detail = match kind {
            2 => format!("可用模型 · {text}"),
            3 => format!("分组 · {group}"),
            _ => format!("默认模型 · {default}"),
        };
        if kind == 3 {
            detail.push_str(&format!("   ·   默认模型 · {default}"));
        } else if !group.is_empty() {
            detail.push_str(&format!("   ·   分组 · {group}"));
        }
        hits.push((
            (quality, kind, row["isCurrent"] != true),
            Hit {
                index,
                client,
                quality,
                id: id.to_owned(),
                name: name.to_owned(),
                tag,
                detail,
            },
        ));
    }
    hits.sort_by_key(|(rank, _)| *rank);
    hits.into_iter().map(|(_, hit)| hit).collect()
}
