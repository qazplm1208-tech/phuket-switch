//! 本地扩展：只通过受管文件计划下发配置，检测、预览和导入不会激活客户端。
use crate::{
    Core, Error, Result,
    configs::{
        self,
        files::{Paths, Plan},
    },
};
use serde_json::{Value, json};
use std::path::Path;

mod cc;
mod download;
mod image;
mod mcp;
mod native_dl;
mod skills;
#[cfg(test)]
mod tests;

fn field<'a>(value: &'a Value, key: &str) -> &'a str {
    value[key].as_str().unwrap_or_default()
}
fn array(value: &Value) -> &[Value] {
    value.as_array().map(Vec::as_slice).unwrap_or_default()
}

use crate::configs::Secrets;

fn only(params: &Value, keys: &[&str]) -> Result<()> {
    if !params
        .as_object()
        .is_some_and(|obj| obj.keys().all(|k| keys.contains(&k.as_str())))
    {
        return Err(Error::bad("请求包含不支持的字段。"));
    }
    Ok(())
}

fn bools(p: &Value, keys: &[&str]) -> Result<()> {
    if keys
        .iter()
        .any(|k| p.get(*k).is_some_and(|v| !v.is_boolean()))
    {
        return Err(Error::bad("开关参数必须为布尔值。"));
    }
    Ok(())
}

fn target(s: &str) -> Result<&str> {
    if matches!(s, "claude" | "codex") {
        Ok(s)
    } else {
        Err(Error::bad("目标必须是 Claude 或 Codex。"))
    }
}

fn text(v: &Value, limit: usize) -> Result<&str> {
    v.as_str()
        .map(str::trim)
        .filter(|s| {
            !s.is_empty() && s.encode_utf16().count() <= limit && !s.contains(['\r', '\n', '\0'])
        })
        .ok_or_else(|| Error::bad("名称或配置值为空、过长或含有非法字符。"))
}

fn validate_prompt(mut body: Value, create: bool) -> Result<Value> {
    if create {
        only(&body, &["name", "appType", "content"])?;
        target(field(&body, "appType"))?;
    } else {
        only(&body, &["name", "content"])?;
    }
    if create || body.get("name").is_some() {
        body["name"] = json!(text(&body["name"], 512)?);
    }
    if (create || body.get("content").is_some())
        && !body["content"].as_str().is_some_and(|s| {
            !s.is_empty() && s.encode_utf16().count() <= 512 * 1024 && !s.contains('\0')
        })
    {
        return Err(Error::bad("提示词内容不能为空，最多允许 512 Ki 个字符。"));
    }
    Ok(body)
}

fn apply_prompt(core: &Core, id: &str) -> Result<Value> {
    let preset = core.db.prompt(id)?;
    let app = target(field(&preset, "appType"))?;
    let paths = Paths::new(core);
    let file = if app == "claude" {
        &paths.claude_prompt
    } else {
        &paths.codex_prompt
    };
    let mut plan = Plan::default();
    let original = plan.read(core, file)?.unwrap_or_default();
    let download = download::BLOCK.read(original)?;
    let settings = core.db.get("imagePrompt")?;
    let port = image::port(core)?;
    let mut content = field(&preset, "content").to_owned();
    if settings["enabled"] == true
        && !field(&settings, "apiKey").is_empty()
        && settings["targets"][app] == true
        && image::BLOCK.read(&content)?.is_none()
    {
        content = image::merge(&content, &configs::render_image_prompt(&settings, port))?;
    }
    if let Some(block) = download {
        content = download::BLOCK.edit(&content, Some(block))?;
    }
    if download::BLOCK
        .read(&content)?
        .is_some_and(configs::download::legacy_rule)
    {
        return Err(Error::conflict(
            "该客户端仍有旧版下载规则，请先在「AI 下载」预览并写入原生规则，再应用此预设。",
        ));
    }
    plan.put(core, file, content)?;
    plan.prompts.push(crate::db::PromptSelection {
        app: app.to_owned(),
        id: Some(id.to_owned()),
    });
    let mut reason = "应用系统提示词预设".to_owned();
    if let Some(prev) = core
        .db
        .prompts()?
        .iter()
        .find(|row| row["appType"] == app && row["enabled"] == true)
        && let Some(old) = plan.read(core, file)?.and_then(preset_body)
        && preset_body(field(prev, "content")).as_deref() == Some(&old)
    {
        let title = Secrets::collect(core, "")?
            .clean(field(prev, "name"))
            .chars()
            .filter(|ch| !ch.is_control())
            .take(40)
            .collect::<String>();
        reason = format!("应用系统提示词预设前 · {title}");
    }
    configs::commit_plan(core, app, &reason, plan)
}

/// 对比预设正文，不把自动附加的生图和下载规则算进用户的文字。
/// 标记损坏时不猜测，无法唯一匹配的快照只还原文件。
pub(crate) fn preset_body(text: &str) -> Option<String> {
    let mut body = text.trim_start_matches('\u{feff}').replace("\r\n", "\n");
    for block in [&download::BLOCK, &image::BLOCK] {
        if block.read(&body).ok()?.is_some() {
            body = block.edit(&body, None).ok()?;
        }
    }
    let clean = body.trim_end_matches('\n');
    (!clean.is_empty()).then(|| clean.to_owned())
}

struct Markers {
    start: &'static str,
    end: &'static str,
    label: &'static str,
}

impl Markers {
    fn read<'a>(&self, s: &'a str) -> Result<Option<&'a str>> {
        match (s.find(self.start), s.find(self.end)) {
            (None, None) => Ok(None),
            (Some(a), Some(b))
                if b >= a + self.start.len()
                    && s.rfind(self.start) == Some(a)
                    && s.rfind(self.end) == Some(b) =>
            {
                Ok(Some(&s[a..b + self.end.len()]))
            }
            _ => Err(Error::conflict(format!(
                "{}标记不完整、重复或顺序错误，原文件未修改。",
                self.label
            ))),
        }
    }
    fn edit(&self, s: &str, new: Option<&str>) -> Result<String> {
        let old = self.read(s)?;
        let eol = if s.contains("\r\n") { "\r\n" } else { "\n" };
        let normalized = new.map(|s| s.replace("\r\n", "\n").replace('\n', eol));
        if let Some(old) = old {
            let start = s.find(self.start).unwrap();
            let end = start + old.len();
            let tail = &s[end..];
            return match normalized {
                Some(block) => Ok(format!("{}{block}{tail}", &s[..start])),
                None => Ok(format!(
                    "{}{}",
                    &s[..start],
                    tail.strip_prefix("\r\n")
                        .or_else(|| tail.strip_prefix('\n'))
                        .unwrap_or(tail)
                )),
            };
        }
        let Some(block) = normalized else {
            return Ok(s.to_owned());
        };
        let separator = if s.is_empty() || s.ends_with('\n') {
            ""
        } else {
            eol
        };
        Ok(format!("{s}{separator}{block}{eol}"))
    }
}

fn link(meta: &std::fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if meta.file_attributes() & 0x400 != 0 {
            return true;
        }
    }
    meta.is_symlink()
}

// 只读目录（技能、CC Switch 来源、内置资源）使用独立边界，不进入可写路径白名单。
fn confined(root: &Path, file: &Path) -> Result<bool> {
    let bad = || Error::conflict("只读来源路径无效或包含链接。");
    if !root.is_absolute()
        || !file.starts_with(root)
        || file
            .components()
            .any(|c| matches!(c, std::path::Component::ParentDir))
    {
        return Err(bad());
    }
    for p in std::iter::once(root).chain(
        file.ancestors()
            .take_while(|p| *p != root)
            .collect::<Vec<_>>()
            .into_iter()
            .rev(),
    ) {
        match std::fs::symlink_metadata(p) {
            Ok(m) if link(&m) || (p != file && !m.is_dir()) => return Err(bad()),
            Ok(_) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(false),
            Err(e) => return Err(e.into()),
        }
    }
    Ok(true)
}

fn local(core: &Core, method: &str, path: &str, params: Value) -> Result<Value> {
    let parts: Vec<_> = path.split('/').collect();
    match (method, parts.as_slice()) {
        ("GET", ["", "api", "extensions", "mcp"]) => mcp::list(core),
        ("POST", ["", "api", "extensions", "mcp"]) => mcp::upsert(core, &params),
        ("DELETE", ["", "api", "extensions", "mcp", app, encoded]) => {
            let name = percent_encoding::percent_decode_str(encoded)
                .decode_utf8()
                .map_err(|_| Error::bad("MCP 名称编码错误。"))?;
            mcp::remove(core, target(app)?, &name)
        }
        ("GET", ["", "api", "extensions", "prompts"]) => Ok(Value::Array(core.db.prompts()?)),
        ("POST", ["", "api", "extensions", "prompts"]) => {
            core.db.create_prompt(&validate_prompt(params, true)?)
        }
        ("PUT", ["", "api", "extensions", "prompts", id]) if !id.is_empty() => {
            core.db.update_prompt(id, &validate_prompt(params, false)?)
        }
        ("DELETE", ["", "api", "extensions", "prompts", id]) if !id.is_empty() => {
            core.db.delete_prompt(id)?;
            Ok(Value::Null)
        }
        ("POST", ["", "api", "extensions", "prompts", id, "apply"]) if !id.is_empty() => {
            apply_prompt(core, id)
        }
        ("GET", ["", "api", "extensions", "skills"]) => skills::list(core),
        ("GET", ["", "api", "cc-switch", "detect"]) => cc::detect(core),
        ("POST", ["", "api", "cc-switch", "import"]) => cc::import(core, &params),
        _ => Err(Error::missing("未找到扩展接口。")),
    }
}

pub async fn handle(core: &Core, method: &str, path: &str, params: Value) -> Result<Value> {
    let params = if params.is_null() { json!({}) } else { params };
    if !params.is_object() {
        return Err(Error::bad("请求参数必须是对象。"));
    }
    if method == "GET"
        || method == "DELETE"
        || path.ends_with("/apply") && path.starts_with("/api/extensions/prompts/")
    {
        only(&params, &[])?;
    }
    match (method, path) {
        ("GET", "/api/image-prompt") => image::status(core),
        ("POST", "/api/image-prompt/apply") => image::apply(core, &params).await,
        ("POST", "/api/image-prompt/remove") => {
            let _guard = core.changes.lock().await;
            image::remove(core, &params)
        }
        ("GET", "/api/direct-download") => download::status(core).await,
        ("POST", "/api/direct-download/test") => native_dl::test(core, &params).await,
        ("POST", "/api/direct-download/preview-diff") => {
            download::install(core, &params, true).await
        }
        ("POST", "/api/direct-download/apply") => download::install(core, &params, false).await,
        ("POST", "/api/direct-download/remove") => download::remove(core, &params).await,
        _ => {
            let core = core.clone();
            let guard = if method != "GET" {
                Some(core.changes.clone().lock_owned().await)
            } else {
                None
            };
            let method = method.to_owned();
            let path = path.to_owned();
            tokio::task::spawn_blocking(move || {
                let _guard = guard;
                local(&core, &method, &path, params)
            })
            .await?
        }
    }
}
