//! 只读当前桌面内存中的目录。搜索不触发登录、拉取目录或试用模型。
use super::*;
use crate::ui::providers::find::{quality, safe};
use std::sync::Weak;

pub(super) fn listed(g: &Value) -> bool {
    g["id"].as_i64().is_some_and(|n| n > 0)
        && g["adapterCategory"] != "media_coming_soon"
        && (allowed(g) || g["adapterCategory"] == "image_prompt")
}

#[derive(Clone, Copy)]
struct Field<'a> {
    rank: u8,
    model: Option<&'a Value>,
    number: bool,
}

pub(in crate::ui) fn number(term: &str) -> Option<i64> {
    // 中文输入法可能一次送入全角井号和数字。只接受完整、正数的编号。
    term.strip_prefix(['#', '＃'])
        .unwrap_or(term)
        .chars()
        .try_fold(0i64, |n, c| {
            let digit = match c {
                '0'..='9' => c as i64 - '0' as i64,
                '０'..='９' => c as i64 - '０' as i64,
                _ => return None,
            };
            n.checked_mul(10)?.checked_add(digit)
        })
        .filter(|n| *n > 0)
}

fn metadata(group: &Value, term: &str) -> Option<(u8, bool)> {
    if let Some(id) = number(term)
        && group["id"] == id
    {
        return Some((0, true));
    }
    if term.starts_with(['#', '＃']) {
        return None;
    }
    let platform = s(group, "platform").trim();
    quality(s(group, "name").trim(), term)
        .into_iter()
        .chain(quality(platform, term).filter(|_| safe(platform, false)))
        .min()
        .map(|rank| (rank, false))
}

fn model<'a>(group: &'a Value, words: &[&str]) -> Option<Field<'a>> {
    let mut best: Option<Field<'_>> = None;
    for item in arr(&group["models"]) {
        let name = s(item, "name").trim();
        let rank = words
            .iter()
            .try_fold(0, |q, word| quality(name, word).map(|r| r.max(q)));
        if let Some(rank) = rank
            && best.is_none_or(|hit| rank < hit.rank)
            && safe(name, true)
        {
            best = Some(Field {
                rank,
                model: Some(item),
                number: false,
            });
            if rank == 0 {
                break;
            }
        }
    }
    best
}

// 广场与快捷查找共用：整词优先，也可组合「#32 image」或「组名 模型」。
// 多个词可以描述同一模型，不能靠拼接两条不相干的模型记录凑出命中。
fn matched<'a>(group: &'a Value, term: &str) -> Option<Field<'a>> {
    let header = metadata(group, term).map(|(rank, number)| Field {
        rank,
        number,
        model: None,
    });
    if header.is_some_and(|h| h.rank == 0) {
        return header;
    }
    if !term.starts_with(['#', '＃'])
        && let Some(hit) = model(group, &[term])
        && header.is_none_or(|meta| hit.rank < meta.rank)
    {
        return Some(hit);
    }
    if header.is_some() || !term.contains(char::is_whitespace) {
        return header;
    }
    let mut result = Field {
        rank: 0,
        number: false,
        model: None,
    };
    let mut pending = Vec::new();
    for word in term.split_whitespace() {
        if let Some((rank, number)) = metadata(group, word) {
            result.rank = result.rank.max(rank);
            result.number |= number;
        } else if word.starts_with(['#', '＃']) {
            return None;
        } else {
            pending.push(word);
        }
    }
    if !pending.is_empty() {
        let hit = model(group, &pending)?;
        result.rank = result.rank.max(hit.rank);
        result.model = hit.model;
    }
    Some(result)
}

pub(super) fn matches(group: &Value, term: &str) -> bool {
    term.is_empty() || (matched(group, term).is_some() && safe(s(group, "name").trim(), false))
}

#[derive(Clone, PartialEq, Eq)]
pub(in crate::ui) struct Hit {
    pub id: i64,
    pub name: String,
    pub detail: String,
    pub rank: u8,
    pub number: bool,
    term: String,
    owner: Option<u64>,
    image: bool,
}

impl Hit {
    fn new(group: &Value, term: &str, auth: &Value, owner: Option<u64>) -> Option<Self> {
        let name = s(group, "name").trim();
        let hit = matched(group, term)?;
        if !safe(name, false) {
            return None;
        }
        let image = group["adapterCategory"] == "image_prompt";
        let mut detail = match hit.model {
            Some(model) => format!("目录模型 · {}", s(model, "name").trim()),
            None if image => "分组广场 · 原生生图".to_owned(),
            None => format!("分组广场 · {}", protocol_name(s(group, "protocol"))),
        };
        if group_blocked(group, auth)
            || group["operating_access"]["allowed"] == false
            || hit
                .model
                .is_some_and(|model| model["operating_access"]["allowed"] == false)
        {
            detail.push_str(" · 受限");
        } else if group["status"] == "unknown" {
            detail.push_str(" · 离线参考");
        }
        Some(Self {
            id: group["id"].as_i64()?,
            name: name.to_owned(),
            detail,
            rank: hit.rank,
            number: hit.number,
            term: term.to_owned(),
            owner,
            image,
        })
    }

    pub(super) fn still_matches(&self, group: &Value, auth: &Value) -> bool {
        Self::new(group, &self.term, auth, super::super::owner(auth)).as_ref() == Some(self)
    }

    pub(super) fn term(&self) -> &str {
        &self.term
    }
}

pub(super) fn unavailable(app: &Studio, data: &Value, auth: &Value) -> Option<&'static str> {
    if data["authenticated"] == true && auth["authenticated"] != true {
        Some("登录状态已变化，账户目录未参与查找")
    } else if app.error("groups").is_some() {
        Some("上次读取分组目录未成功")
    } else if !data["groups"].is_array() {
        Some(if app.busy("groups") {
            "分组目录正在读取"
        } else {
            "分组目录尚未读取"
        })
    } else {
        None
    }
}

#[derive(Default)]
pub(in crate::ui) struct Matches {
    directory: Weak<Value>,
    auth: Weak<Value>,
    directory_owner: Option<u64>,
    term: String,
    pub unavailable: Option<&'static str>,
    pub rows: Arc<[Hit]>,
}

impl Matches {
    pub(in crate::ui) fn current(&self, app: &Studio) -> bool {
        let groups = app.data("groups");
        let auth = app.data("auth");
        self.directory.ptr_eq(&Arc::downgrade(&groups))
            && self.auth.ptr_eq(&Arc::downgrade(&auth))
            && self.unavailable == unavailable(app, &groups, &auth)
    }

    pub(in crate::ui) fn update(&mut self, app: &Studio, term: &str) -> bool {
        let data = app.data("groups");
        let auth = app.data("auth");
        let same_directory = self.directory.ptr_eq(&Arc::downgrade(&data));
        let owner = super::super::owner(&auth);
        if !same_directory {
            self.directory_owner = owner;
        }
        // 换号后的旧账户快照不能仅因行号、名称相同而再次出现在新用户的结果中。
        let note = if data["authenticated"] == true && self.directory_owner != owner {
            Some("登录状态已变化，账户目录未参与查找")
        } else {
            unavailable(app, &data, &auth)
        };
        if self.term == term
            && self.unavailable == note
            && same_directory
            && self.auth.ptr_eq(&Arc::downgrade(&auth))
        {
            return false;
        }
        self.term = term.to_owned();
        self.unavailable = note;
        self.directory = Arc::downgrade(&data);
        self.auth = Arc::downgrade(&auth);
        let mut rows = Vec::new();
        if !term.is_empty() && note.is_none() {
            let mut seen = HashSet::new();
            let mut conflicts = HashSet::new();
            for group in arr(&data["groups"]).iter().filter(|g| listed(g)) {
                let id = group["id"].as_i64().unwrap_or_default();
                if !seen.insert(id) {
                    conflicts.insert(id);
                } else if let Some(hit) = Hit::new(group, term, &auth, owner) {
                    rows.push(hit);
                }
            }
            // 编号冲突时不把一张卡的名称绑定到另一张卡的操作上。
            rows.retain(|row| !conflicts.contains(&row.id));
        }
        if self.rows.as_ref() == rows.as_slice() {
            return false;
        }
        self.rows = rows.into();
        true
    }
}
