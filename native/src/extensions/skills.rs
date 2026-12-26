use super::{confined, link};
use crate::{Core, Result};
use serde_json::{Value, json};
use std::{fs, io::Read, path::Path};

fn info(source: &str) -> (String, String) {
    let text = source.trim_start_matches('\u{feff}').replace("\r\n", "\n");
    let Some(header) = text
        .strip_prefix("---\n")
        .and_then(|t| t.split_once("\n---"))
        .map(|(head, _)| head)
    else {
        return (String::new(), String::new());
    };
    let lines: Vec<_> = header.lines().collect();
    let get = |key: &str| {
        for (n, line) in lines.iter().enumerate() {
            if let Some(value) = line.strip_prefix(key) {
                let s = value.trim();
                return match s {
                    "|" | ">" | "|+" | "|-" | ">+" | ">-" => lines[n + 1..]
                        .iter()
                        .take_while(|s| s.starts_with([' ', '\t']))
                        .flat_map(|s| s.split_whitespace())
                        .collect::<Vec<_>>()
                        .join(" "),
                    _ => s
                        .strip_prefix('"')
                        .and_then(|v| v.strip_suffix('"'))
                        .or_else(|| s.strip_prefix('\'').and_then(|v| v.strip_suffix('\'')))
                        .unwrap_or(s)
                        .to_owned(),
                };
            }
        }
        String::new()
    };
    (get("name:"), get("description:"))
}

fn scan(base: &Path, dir: &Path, source: &str, depth: usize, items: &mut Vec<Value>) -> Result<()> {
    if depth > 3 {
        return Ok(());
    }
    let mut entries = fs::read_dir(dir)?.collect::<std::io::Result<Vec<_>>>()?;
    entries.sort_by_key(|e| e.file_name());
    for entry in entries {
        let path = entry.path();
        let name = entry.file_name().to_string_lossy().into_owned();
        let meta = fs::symlink_metadata(&path)?;
        if name == ".git" || !meta.is_dir() || link(&meta) {
            continue;
        }
        let skill = path.join("SKILL.md");
        let file = match fs::symlink_metadata(&skill) {
            Ok(info) if info.is_file() && !link(&info) && info.len() <= 1024 * 1024 => skill,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                if name.starts_with('.') || source == "cc-switch" {
                    scan(base, &path, source, depth + 1, items)?;
                }
                continue;
            }
            _ => continue,
        };
        if !confined(base, &file)? {
            continue;
        }
        let mut bytes = Vec::new();
        fs::File::open(file)?
            .take(1024 * 1024 + 1)
            .read_to_end(&mut bytes)?;
        if bytes.len() > 1024 * 1024 {
            continue;
        }
        let content = crate::configs::recognizable(&String::from_utf8_lossy(&bytes));
        let (title, description) = info(&content);
        let apps = if source == "cc-switch" {
            json!(["claude", "codex"])
        } else {
            json!([source])
        };
        let relative = path.strip_prefix(base).unwrap().to_string_lossy();
        items.push(
            json!({"id":format!("{source}:{relative}"),"name":if title.is_empty(){name}else{title},
            "description":description,"appTypes":apps,"content":content,"enabled":true}),
        );
    }
    Ok(())
}

pub(super) fn list(core: &Core) -> Result<Value> {
    let mut items = Vec::new();
    for source in ["claude", "codex", "cc-switch"] {
        let base = core.home.join(format!(".{source}")).join("skills");
        if confined(&core.home, &base)? && base.is_dir() {
            scan(&base, &base, source, 0, &mut items)?;
        }
    }
    Ok(Value::Array(items))
}
