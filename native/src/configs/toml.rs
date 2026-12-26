use super::preview;
use crate::{Error, Result};
use serde::Serialize;
use serde_json::Value;
use std::ops::Range;
use toml_edit::{Document, Item, Table};

fn invalid() -> Error {
    Error::conflict("TOML 格式无效或无法安全修改，原配置未变动。")
}

pub(crate) fn parse(text: &str) -> Result<Value> {
    toml_edit::de::from_str(text.strip_prefix('\u{feff}').unwrap_or(text)).map_err(|_| invalid())
}

fn nl(text: &str) -> &'static str {
    if text.contains("\r\n") { "\r\n" } else { "\n" }
}

struct Statement<'a> {
    path: Vec<&'a str>,
    whole: Range<usize>,
    value: Option<Range<usize>>,
}

fn whole_line(text: &str, span: Range<usize>) -> Range<usize> {
    let start = text[..span.start].rfind('\n').map_or(0, |i| i + 1);
    let end = text[span.end..]
        .find('\n')
        .map_or(text.len(), |i| span.end + i + 1);
    start..end
}

// 使用解析器的字节区间而不是逐行正则；多行字符串、数组里的伪表头不参与定位。
fn visit<'a>(
    text: &str,
    table: &'a Table,
    path: &mut Vec<&'a str>,
    all: &mut Vec<Statement<'a>>,
) -> Result<()> {
    if !path.is_empty() && !table.is_implicit() && !table.is_dotted() {
        let span = table.span().ok_or_else(invalid)?;
        all.push(Statement {
            path: path.clone(),
            whole: whole_line(text, span.start..span.start),
            value: None,
        });
    }
    for (key, item) in table.iter() {
        path.push(key);
        match item {
            Item::Value(v) => {
                let start = table
                    .key(key)
                    .and_then(toml_edit::Key::span)
                    .ok_or_else(invalid)?
                    .start;
                let value = v.span().ok_or_else(invalid)?;
                let whole = whole_line(text, start..value.end);
                all.push(Statement {
                    path: path.clone(),
                    whole,
                    value: Some(value),
                });
            }
            Item::Table(t) => visit(text, t, path, all)?,
            Item::ArrayOfTables(tables) => {
                for t in tables {
                    visit(text, t, path, all)?;
                }
            }
            Item::None => return Err(invalid()),
        }
        path.pop();
    }
    Ok(())
}

struct Edit {
    span: Range<usize>,
    replacement: String,
}

fn insert(text: &str, at: usize, lines: String) -> Edit {
    let eol = nl(text);
    let prefix = if at != 0 && !text[..at].ends_with('\n') {
        eol
    } else {
        ""
    };
    Edit {
        span: at..at,
        replacement: format!("{prefix}{lines}{eol}"),
    }
}

fn edit(
    raw: &str,
    patch: impl FnOnce(&str, &[Statement<'_>]) -> Result<Vec<Edit>>,
) -> Result<String> {
    let text = raw.strip_prefix('\u{feff}').unwrap_or(raw);
    let doc = Document::parse(text).map_err(|_| invalid())?;
    let mut statements = Vec::new();
    visit(text, doc.as_table(), &mut Vec::new(), &mut statements)?;
    statements.sort_by_key(|s| s.whole.start);
    let mut edits = patch(text, &statements)?;
    edits.sort_by_key(|e| (e.span.start, e.span.end));
    let mut out = String::with_capacity(raw.len());
    if text.len() != raw.len() {
        out.push('\u{feff}');
    }
    let mut at = 0;
    for e in edits {
        out.push_str(text.get(at..e.span.start).ok_or_else(invalid)?);
        out.push_str(&e.replacement);
        at = e.span.end;
    }
    out.push_str(&text[at..]);
    Document::parse(out.strip_prefix('\u{feff}').unwrap_or(&out)).map_err(|_| invalid())?;
    Ok(out)
}

fn value_literal(v: &Value) -> Result<String> {
    if !v.is_string() && !v.is_number() && !v.is_boolean() {
        return Err(invalid());
    }
    Ok(serde_json::to_string(v)?.replace('\u{7f}', "\\u007f"))
}

fn inline(v: &Value) -> Result<String> {
    Ok(v.serialize(toml_edit::ser::ValueSerializer::new())
        .map_err(|_| invalid())?
        .to_string())
}

pub(crate) fn update(text: &str, table: &[&str], fields: &Value) -> Result<String> {
    edit(text, |text, all| {
        let mut changes = Vec::new();
        let mut added = Vec::new();
        let fields = fields.as_object().ok_or_else(invalid)?;
        if !table.is_empty()
            && let Some(range) = all
                .iter()
                .find(|s| s.path == table)
                .and_then(|s| s.value.clone())
        {
            let doc = parse(text)?;
            let mut section = table.iter().fold(&doc, |v, k| &v[*k]).clone();
            let values = section.as_object_mut().ok_or_else(invalid)?;
            for (key, val) in fields {
                if val.is_null() {
                    values.remove(key);
                } else {
                    values.insert(key.clone(), val.clone());
                }
            }
            return Ok(vec![Edit {
                span: range,
                replacement: inline(&section)?,
            }]);
        }
        for (key, val) in fields {
            let mut path = table.to_vec();
            path.push(key);
            let existing = all.iter().find(|s| s.path == path);
            match existing {
                Some(s) if s.value.is_none() => return Err(invalid()),
                Some(s) if val.is_null() => changes.push(Edit {
                    span: s.whole.clone(),
                    replacement: String::new(),
                }),
                Some(s) => changes.push(Edit {
                    span: s.value.clone().unwrap(),
                    replacement: value_literal(val)?,
                }),
                None if !val.is_null() => added.push(format!(
                    "{} = {}",
                    toml_edit::Key::new(key),
                    value_literal(val)?
                )),
                None => {}
            }
        }
        if !added.is_empty() {
            let header = all.iter().find(|s| s.path == table && s.value.is_none());
            let at = if !table.is_empty() && header.is_none() {
                if all
                    .iter()
                    .any(|s| s.path.starts_with(table) && s.value.is_some())
                {
                    for line in &mut added {
                        *line = format!("{}.{}", table.join("."), line);
                    }
                    all.iter()
                        .find(|s| s.value.is_none())
                        .map_or(text.len(), |s| s.whole.start)
                } else {
                    added.insert(0, format!("[{}]", table.join(".")));
                    text.len()
                }
            } else {
                let from = header.map_or(0, |s| s.whole.end);
                all.iter()
                    .find(|s| s.value.is_none() && s.whole.start >= from)
                    .map_or(text.len(), |s| s.whole.start)
            };
            changes.push(insert(text, at, added.join(nl(text))));
        }
        Ok(changes)
    })
}

/// 只替换受管理的子树。相邻供应商、项目、MCP、注释和换行不经重新序列化。
pub(crate) fn subtree(text: &str, path: &[&str], replacement: Option<&Value>) -> Result<String> {
    let out = edit(text, |text, all| {
        if let Some(parent) = all
            .iter()
            .find(|s| s.value.is_some() && path.starts_with(&s.path) && s.path.len() < path.len())
        {
            let doc = parse(text)?;
            let mut root = parent.path.iter().fold(&doc, |v, k| &v[*k]).clone();
            let mut target = &mut root;
            for key in &path[parent.path.len()..path.len() - 1] {
                if !target.is_object() {
                    return Err(invalid());
                }
                if target.get(*key).is_none() {
                    target[*key] = serde_json::json!({});
                }
                target = &mut target[*key];
            }
            let table = target.as_object_mut().ok_or_else(invalid)?;
            let key = *path.last().ok_or_else(invalid)?;
            if let Some(v) = replacement {
                table.insert(key.to_owned(), v.clone());
            } else {
                table.remove(key);
            }
            return Ok(vec![Edit {
                span: parent.value.clone().unwrap(),
                replacement: inline(&root)?,
            }]);
        }
        let owned: Vec<_> = all.iter().filter(|s| s.path.starts_with(path)).collect();
        let mut changes: Vec<_> = owned
            .iter()
            .map(|s| Edit {
                span: s.whole.clone(),
                replacement: String::new(),
            })
            .collect();
        if let Some(v) = replacement {
            // 明确写出表头，否则序列化器会把新子树作为行内值挂在前一张表下。
            let header = path
                .iter()
                .map(|k| toml_edit::Key::new(*k).to_string())
                .collect::<Vec<_>>()
                .join(".");
            let body = toml_edit::ser::to_string(v).map_err(|_| invalid())?;
            let block = format!("[{header}]\n{body}");
            let at = owned
                .first()
                .filter(|s| s.path == path && s.value.is_none())
                .map_or(text.len(), |s| s.whole.start);
            changes.push(insert(text, at, block.trim_end().replace('\n', nl(text))));
        }
        Ok(changes)
    })?;
    let doc = parse(&out)?;
    let result = path.iter().try_fold(&doc, |v, k| v.get(*k));
    if result != replacement {
        return Err(invalid());
    }
    Ok(out)
}

pub(crate) fn redact(text: &str) -> Result<String> {
    edit(text, |text, all| {
        let mut changes = Vec::new();
        for s in all {
            let Some(range) = &s.value else { continue };
            let raw = &text[range.clone()];
            if matches!(
                s.path.last(),
                Some(&"model_context_window" | &"model_auto_compact_token_limit")
            ) && raw.bytes().all(|b| b.is_ascii_digit() || b == b'_')
            {
                continue;
            }
            if s.path.iter().any(|part| preview::secret(part))
                || raw.contains(['{', '}'])
                || super::matches_re!(r"(?i)token|secret|api.key|password|bearer", raw)
            {
                changes.push(Edit {
                    span: range.clone(),
                    replacement: "\"[REDACTED]\"".to_owned(),
                });
            }
        }
        Ok(changes)
    })
}
