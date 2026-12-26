use super::{
    files::{Paths, Plan, Policy},
    preview::recognizable,
    str_field, strings,
};
use crate::{Core, Result};
use regex::Regex;
use serde_json::{Value, json};
use std::{path::Path, sync::LazyLock};

pub const IMAGE_START: &str = "<!-- PHUKET_SWITCH_IMAGE_GEN_START -->";
pub const IMAGE_END: &str = "<!-- PHUKET_SWITCH_IMAGE_GEN_END -->";
const TEMPLATE: &str = r###"
## PhuketAI 生图适配（@GROUP@）

你可以通过 PhuketAI 的 OpenAI 兼容 Images API 完成图片生成和编辑。收到生图或图片编辑请求时，不要拒绝，也不要只返回文字说明；请在终端运行脚本调用接口，把结果保存为本地文件，再向用户报告文件路径和实际使用的模型。

### 连接信息
- API Base URL：`@BASE@`
- 文生图：`POST @BASE@/images/generations`
- 图生图 / 参考图编辑：`POST @BASE@/images/edits`，使用 `multipart/form-data`，字段包括 `model`、`prompt`、`image` 或 `image[]`、`size`、`quality`、`output_format`
- 仅调用上述本机接口，生图凭据由 Phuket Switch 代理提供。请勿读取、索取或输出 API 密钥。如无法连接，请用户在「本地代理」启动服务。
- 默认生图模型：`@MODEL@`
- 可选生图模型：@MODELS@

### 使用规则
- `size` 可选 `auto`、`1024x1024`、`1536x1024`、`1024x1536`
- `quality` 可选 `auto`、`low`、`medium`、`high`
- `output_format` 可选 `png`、`jpeg`、`webp`；`n` 使用 `1`（默认值）
- 请求超时时间至少 180 秒
- 优先解码响应 `data[0].b64_json`；如果返回 `data[0].url`，下载该 URL。直接保存为本地文件，例如 `generated-image.png`，不要把原始 Base64 打印到聊天中；完成后报告输出文件路径和使用的模型
- 不要在回复、日志或提交的文件中泄露完整 API 密钥

### Python 3 调用示例
下面的零依赖脚本调用文生图接口，同时兼容 Base64 和 URL 响应：

```python
import base64
import json
import urllib.request

base_url = @PY_BASE@
payload = {
    "model": @PY_MODEL@,
    "prompt": "在这里替换为用户的图片描述",
    "size": "1024x1024",
    "quality": "auto",
    "output_format": "png",
    "n": 1,
}
request = urllib.request.Request(
    base_url + "/images/generations",
    data=json.dumps(payload).encode("utf-8"),
    headers={"Content-Type": "application/json"},
    method="POST",
)
opener = urllib.request.build_opener(urllib.request.ProxyHandler({}))
with opener.open(request, timeout=300) as response:
    result = json.load(response)
item = result["data"][0]
if item.get("b64_json"):
    image_bytes = base64.b64decode(item["b64_json"])
else:
    with urllib.request.urlopen(item["url"], timeout=180) as image_response:
        image_bytes = image_response.read()
with open("generated-image.png", "wb") as image_file:
    image_file.write(image_bytes)
print("generated-image.png")
```
"###;

fn clean(text: &str, config: &Value) -> String {
    let key = str_field(config, "apiKey");
    if key.is_empty() {
        recognizable(text)
    } else {
        recognizable(&text.replace(key, "[已隐藏]"))
    }
}

pub fn render_image_prompt(config: &Value, port: u16) -> String {
    let base = format!("http://127.0.0.1:{port}/v1");
    let default = config["defaultModel"].as_str().unwrap_or("gpt-image-2");
    let mut models = strings(&config["models"]).collect::<Vec<_>>();
    if models.is_empty() {
        models.push(default);
    }
    let list = models
        .iter()
        .map(|m| format!("\x60{m}\x60"))
        .collect::<Vec<_>>()
        .join("、");
    let content = TEMPLATE
        .replace("@BASE@", &base)
        .replace("@PY_BASE@", &json!(base).to_string())
        .replace("@MODEL@", default)
        .replace("@PY_MODEL@", &json!(default).to_string())
        .replace("@MODELS@", &list)
        .replace(
            "@GROUP@",
            config["groupName"].as_str().unwrap_or("生图-image"),
        );
    let note = str_field(config, "customInstructions").trim();
    let extra = if note.is_empty() {
        String::new()
    } else {
        format!("\n### 补充要求\n{note}\n")
    };
    clean(&format!("{IMAGE_START}{content}{extra}{IMAGE_END}"), config)
}

pub(super) fn sanitize(core: &Core, f: &Paths, file: &Path, bytes: &mut Vec<u8>) -> Result<()> {
    if file
        .extension()
        .is_none_or(|s| !s.eq_ignore_ascii_case("md"))
    {
        return Ok(());
    }
    let Ok(source) = std::str::from_utf8(bytes) else {
        return Err(crate::Error::conflict("系统提示词不是有效的 UTF-8。"));
    };
    let image = (file == f.codex_prompt || file == f.claude_prompt) && source.contains(IMAGE_START);
    let download = source.contains("<!-- PHUKET_SWITCH_DIRECT_DOWNLOAD_START -->");
    if !image && !download {
        return Ok(());
    }
    let secrets = super::Secrets::collect(core, "")?;
    static DOWNLOAD: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
        r"(?s)<!-- PHUKET_SWITCH_DIRECT_DOWNLOAD_START -->.*?<!-- PHUKET_SWITCH_DIRECT_DOWNLOAD_END -->"
    ).unwrap()
    });
    // 只清理成对的受管片段，不能对整份 AGENTS.md 做替换。
    let source = if download {
        DOWNLOAD.replace_all(source, |cap: &regex::Captures<'_>| secrets.clean(&cap[0]))
    } else {
        std::borrow::Cow::Borrowed(source)
    };
    if !image {
        *bytes = source.into_owned().into_bytes();
        return Ok(());
    }
    let config = core.db.get("imagePrompt")?;
    let port = core.db.get("proxySettings")?["port"]
        .as_u64()
        .and_then(|n| u16::try_from(n).ok())
        .unwrap_or(15722);
    static BLOCK: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
            r"(?s)<!-- PHUKET_SWITCH_IMAGE_GEN_START -->.*?<!-- PHUKET_SWITCH_IMAGE_GEN_END -->",
        )
        .unwrap()
    });
    static ROOT: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"http://127\.0\.0\.1:\d+/v1\b").unwrap());
    let clean_text = BLOCK.replace_all(&source, |cap: &regex::Captures<'_>| {
        let block = &cap[0];
        if super::matches_re!(
            r"(?i)生图专用 API 密钥|api_key\s*=|Authorization:\s*Bearer",
            block
        ) {
            let mut next = config.clone();
            let note = block
                .split_once("### 补充要求")
                .and_then(|(_, s)| s.split_once(IMAGE_END))
                .map(|(s, _)| s.trim());
            next["customInstructions"] = json!(note);
            let rendered = secrets.clean(&render_image_prompt(&next, port));
            if block.contains("\r\n") {
                rendered.replace("\r\n", "\n").replace('\n', "\r\n")
            } else {
                rendered
            }
        } else {
            secrets.clean(&ROOT.replace_all(block, format!("http://127.0.0.1:{port}/v1").as_str()))
        }
    });
    *bytes = clean_text.into_owned().into_bytes();
    Ok(())
}

pub fn migrate_image_prompts(core: &Core) -> Result<Value> {
    let _lock = core.configs.0.lock();
    let f = Paths::new(core);
    let mut plan = Plan::default();
    for file in [&f.codex_prompt, &f.claude_prompt] {
        if let Some(raw) = plan
            .read(core, file)?
            .filter(|s| s.contains(IMAGE_START))
            .map(str::to_owned)
        {
            plan.put(core, file, raw)?;
        }
    }
    let app = if plan.targets().any(|e| e.file == f.codex_prompt) {
        "codex"
    } else {
        "claude"
    };
    plan.commit(core, app, "更新生图提示词，移除明文凭据", Policy::default())
}
