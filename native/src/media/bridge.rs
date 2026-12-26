//! 仅处理未翻译的 OpenAI Responses，保留调用者提供的原生引用及显式执行模式。
use crate::{Core, Error, Result};
use base64::{Engine, engine::general_purpose::STANDARD};
use parking_lot::Mutex;
use regex::Regex;
use reqwest::multipart::{Form, Part};
use serde_json::{Value, json};
use std::{
    collections::VecDeque,
    sync::LazyLock,
    time::{Duration, Instant},
};
use tokio::{fs::File, io::AsyncReadExt};
use tokio_util::io::ReaderStream;
use url::Url;

use super::{
    callbacks::{VideoSession, check_input, scope},
    ffmpeg::{self, Probe},
    files,
    local::{self, LocalFile, Source},
    transport::*,
};

const MAX_INLINE: usize = 50 * MIB;
const MAX_AUDIO_FILE: usize = 100 * MIB;
const MAX_DURATION: f64 = 1200.;
static PLATFORM: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new("(?i)anthropic|claude|gemini|deepseek|grok|xai|kimi|moonshot|glm|zhipu|qwen|minimax")
        .unwrap()
});
static EXCLUDED: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)(?:^|[/:_-])(?:claude|anthropic|gemini|deepseek|grok|xai|kimi|moonshot|glm|zhipu|qwen|minimax|llama|mistral|sonar|command|doubao|ernie|yi|gpt-image|sora|veo|kling|dall-e)(?:$|[/:._-])").unwrap()
});
static OPENAI: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)^(?:openai/)?(?:gpt-|chatgpt-|codex|o[134](?:-|$))|(?:^|[-_/:])(?:astra|codex)(?:[-_]|$)").unwrap()
});

pub(super) fn eligible(provider: &Value, model: &str) -> bool {
    provider["protocol"] == "openai-responses"
        && !PLATFORM.is_match(string(provider, "phuketPlatform"))
        && OPENAI.is_match(model.trim())
        && !EXCLUDED.is_match(model.trim())
}

pub(super) fn native_astra(provider: &Value, model: &str) -> bool {
    files::is_astra(model)
        && (provider["phuketGroupId"] == 155
            || (provider["phuketGroupId"].is_null()
                && files::only_astra(provider)
                && Url::parse(string(provider, "baseUrl")).is_ok_and(|url| {
                    matches!(
                        url.host_str(),
                        Some("ai.pukitcore.com" | "ai.phuketcore.com")
                    )
                })))
}

fn text_parts(input: &Value) -> Option<std::borrow::Cow<'_, str>> {
    if let Some(text) = input.as_str() {
        return Some(text.into());
    }
    let last = input.as_array()?.last()?;
    if last["role"] != "user" || (!last["type"].is_null() && last["type"] != "message") {
        return None;
    }
    let content = &last["content"];
    if let Some(text) = content.as_str() {
        return Some(text.into());
    }
    let parts = content.as_array()?;
    if parts
        .iter()
        .any(|p| matches!(string(p, "type"), "input_audio" | "input_video_reference"))
    {
        return None;
    }
    let texts: Vec<_> = parts
        .iter()
        .filter(|p| matches!(string(p, "type"), "input_text" | "text"))
        .filter_map(|p| p["text"].as_str())
        .collect();
    match texts.as_slice() {
        [] => None,
        [only] => Some((*only).into()),
        _ => Some(texts.join("\n").into()),
    }
}

fn has_server_video(input: &Value) -> bool {
    input.as_array().is_some_and(|items| {
        items.iter().any(|item| {
            item["role"] == "user"
                && item["content"].as_array().is_some_and(|parts| {
                    parts.iter().any(|p| {
                        p["type"] == "input_video_reference"
                            && (p["execution"] == "server"
                                || (p["execution"].is_null() && p["file_id"].is_string()))
                    })
                })
        })
    })
}

fn add_parts(body: &mut Value, parts: Vec<Value>) {
    if parts.is_empty() {
        return;
    }
    if body["input"].is_string() {
        let text = body["input"].take();
        body["input"] = json!([{"role":"user","content":text}]);
    }
    let Some(last) = body["input"]
        .as_array_mut()
        .and_then(|items| items.last_mut())
    else {
        return;
    };
    if last["content"].is_string() {
        let text = last["content"].take();
        last["content"] = json!([{"type":"input_text","text":text}]);
    }
    if let Some(content) = last["content"].as_array_mut() {
        content.extend(parts);
    }
}

fn video_tool(body: &mut Value, execution: &str) -> Result<()> {
    if body["tools"].is_null() {
        body["tools"] = json!([]);
    }
    let tools = body["tools"]
        .as_array_mut()
        .ok_or_else(|| Error::bad("请求的 tools 必须为数组。"))?;
    if let Some(tool) = tools.iter_mut().find(|t| t["type"] == "video_read") {
        if tool["execution"].is_null() {
            tool["execution"] = json!(execution);
        }
    } else {
        tools.push(json!({"type":"video_read","execution":execution}));
    }
    if execution == "client" && body["store"] == false {
        if body["include"].is_null() {
            body["include"] = json!([]);
        }
        if let Some(list) = body["include"].as_array_mut()
            && !list.iter().any(|s| s == "reasoning.encrypted_content")
        {
            list.push(json!("reasoning.encrypted_content"));
        }
    }
    Ok(())
}

struct CachedFile {
    scope: [u8; 32],
    source: Source,
    file_id: String,
    created: Instant,
}

// 仅缓存小型文件编号，不在进程中长期持有原始音视频或密钥。
static UPLOADS: Mutex<VecDeque<CachedFile>> = Mutex::new(VecDeque::new());

pub(super) fn invalidate(id: &str) {
    UPLOADS.lock().retain(|item| item.file_id != id);
}

async fn upload(core: &Core, provider: &Value, local: LocalFile, mime: &str) -> Result<String> {
    let settings = core.db.get("proxySettings")?;
    let source = local.source;
    let url = endpoint(provider, &settings, "/v1/files")?;
    let key = string(provider, "apiKey");
    if key.trim().is_empty() {
        return Err(Error::new(
            503,
            "NO_PROVIDER",
            "未配置该分组的密钥，不会上传本地附件。",
        ));
    }
    let scope = scope(core, provider);
    {
        let mut cache = UPLOADS.lock();
        cache.retain(|entry| entry.created.elapsed() < Duration::from_secs(900));
        if let Some(item) = cache
            .iter()
            .find(|item| item.scope == scope && item.source == source)
        {
            return Ok(item.file_id.clone());
        }
    }
    let reader = File::from_std(local.file).take(source.size);
    let stream = reqwest::Body::wrap_stream(ReaderStream::with_capacity(reader, 64 * 1024));
    let part = Part::stream_with_length(stream, source.size)
        .file_name(source.name().to_owned())
        .mime_str(mime)?;
    let form = Form::new().text("purpose", "user_data").part("file", part);
    let response = core
        .http(url.as_str())
        .await
        .post(url)
        .bearer_auth(key)
        .multipart(form)
        .timeout(timeout(&settings))
        .send()
        .await
        .map_err(network_error)?;
    let status = response.status();
    reject_redirect(status)?;
    if !status.is_success() {
        let bytes = read_limited(response, MAX_ERROR, true).await?;
        let data = serde_json::from_slice::<Value>(&bytes).unwrap_or(Value::Null);
        let detail = data["error"]["message"]
            .as_str()
            .or_else(|| data["message"].as_str())
            .map(|msg| safe(msg, &[key]).chars().take(1000).collect::<String>())
            .unwrap_or_default();
        return Err(Error::new(
            status.as_u16(),
            "UPSTREAM_ERROR",
            format!("上游文件上传失败（HTTP {}）。{detail}", status.as_u16()),
        ));
    }
    let raw = read_limited(response, MIB, false).await?;
    let data = serde_json::from_slice::<Value>(&raw).unwrap_or(Value::Null);
    let file_id = string(&data, "id").trim();
    if file_id.len() > 64 || !files::valid_id(file_id) {
        return Err(Error::upstream("上游 /v1/files 未返回有效的文件编号。"));
    }
    let mut cache = UPLOADS.lock();
    if cache.len() >= 16 {
        cache.pop_front();
    }
    cache.push_back(CachedFile {
        scope,
        source,
        file_id: file_id.to_owned(),
        created: Instant::now(),
    });
    Ok(file_id.to_owned())
}

fn video_mime(ext: &str) -> Option<&'static str> {
    Some(match ext {
        "mp4" => "video/mp4",
        "mov" => "video/quicktime",
        "mkv" => "video/x-matroska",
        "avi" => "video/x-msvideo",
        "m4v" => "video/x-m4v",
        "flv" => "video/x-flv",
        "ts" => "video/mp2t",
        "wmv" => "video/x-ms-wmv",
        "webm" => "video/webm",
        _ => return None,
    })
}

fn audio_mime(ext: &str) -> Result<&'static str> {
    Ok(match ext {
        "mp3" => "audio/mpeg",
        "wav" => "audio/wav",
        "m4a" => "audio/mp4",
        "ogg" => "audio/ogg",
        "webm" => "audio/webm",
        "pcm" => "audio/pcm",
        "flac" => "audio/flac",
        "aac" => "audio/aac",
        "opus" => "audio/opus",
        "wma" => "audio/x-ms-wma",
        _ => return Err(local::unavailable()),
    })
}

fn too_long() -> Error {
    Error::new(
        413,
        "AUDIO_TOO_LONG",
        "单条原生音频不能超过 20 分钟，请分段发送。",
    )
}

async fn inline_audio(local: LocalFile, mime: &str) -> Result<Value> {
    let mut url = format!("data:{mime};base64,");
    let size = local.source.size as usize;
    // 分块大小为三的倍数，只有最后一个分块需要补位，不另存一份完整音频。
    let mut file = File::from_std(local.file);
    let mut bytes = vec![0_u8; size.min(3 * 64 * 1024)];
    url.reserve_exact(size.div_ceil(3) * 4);
    let mut remaining = size;
    while remaining > 0 {
        let len = remaining.min(bytes.len());
        file.read_exact(&mut bytes[..len])
            .await
            .map_err(|_| local::unavailable())?;
        STANDARD.encode_string(&bytes[..len], &mut url);
        remaining -= len;
    }
    let mut part = json!({"type":"input_audio"});
    part["audio_url"] = Value::String(url);
    if local.source.ext == "pcm" {
        part["format"] = json!({"type":"audio/pcm","sample_rate":16000});
    }
    Ok(part)
}

struct Attachment {
    local: LocalFile,
    mime: &'static str,
    is_video: bool,
    use_files: bool,
    probe: Option<Probe>,
}

async fn inspect(core: &Core, local: LocalFile, native: bool, server: bool) -> Result<Attachment> {
    let source = &local.source;
    let ext = &source.ext;
    let mut probe = None;
    if ext == "webm" {
        let info = ffmpeg::probe(core, &source.path).await?;
        if info.video.is_none() && !info.audio {
            return Err(local::unavailable());
        }
        probe = Some(info);
    }
    if let Some(mime) = video_mime(ext)
        .filter(|_| ext != "webm" || probe.as_ref().is_some_and(|p| p.video.is_some()))
    {
        if !server {
            ffmpeg::binary(core, "ffmpeg")?;
            if probe.is_none() {
                probe = Some(ffmpeg::probe(core, &source.path).await?);
            }
            if !probe.as_ref().is_some_and(|p| p.video.is_some()) {
                return Err(local::unavailable());
            }
        }
        return Ok(Attachment {
            local,
            mime,
            is_video: true,
            use_files: server,
            probe,
        });
    }
    let mime = audio_mime(ext)?;
    if source.size > MAX_AUDIO_FILE as u64 {
        return Err(Error::new(
            413,
            "AUDIO_TOO_LARGE",
            "原生音频文件不能超过 100 MiB，请分段发送。",
        ));
    }
    let duration = if ext == "pcm" {
        Some(source.size as f64 / 32000.)
    } else if let Some(info) = &probe {
        info.duration
    } else {
        match ffmpeg::probe(core, &source.path).await {
            Ok(info) => info.duration,
            Err(e) if e.status == 499 || e.status == 504 => return Err(e),
            Err(_) => None,
        }
    };
    if duration.is_some_and(|seconds| seconds > MAX_DURATION) {
        return Err(too_long());
    }
    let use_files =
        format!("data:{mime};base64,").len() + (source.size as usize).div_ceil(3) * 4 > MAX_INLINE;
    if use_files && !native {
        return Err(Error::new(
            413,
            "AUDIO_TOO_LARGE",
            "原生音频超过 50 MiB 内联限制，请分段发送。当前分组不会自动上传或压缩。",
        ));
    }
    Ok(Attachment {
        local,
        mime,
        is_video: false,
        use_files,
        probe,
    })
}

/// 供不需要客户端视频续轮的代理使用。需要续轮时直接改用 prepare_scoped，不要重复准备。
pub async fn prepare(core: &Core, provider: &Value, body: &mut Value) -> Result<()> {
    prepare_scoped(core, provider, body, None).await.map(|_| ())
}

pub async fn prepare_scoped(
    core: &Core,
    provider: &Value,
    body: &mut Value,
    prior: Option<&VideoSession>,
) -> Result<VideoSession> {
    tokio::select! {
        biased;
        _ = core.shutdown.cancelled()=>Err(cancelled()),
        result = prepare_inner(core,provider,body,prior)=>result,
    }
}

async fn prepare_inner(
    core: &Core,
    provider: &Value,
    body: &mut Value,
    prior: Option<&VideoSession>,
) -> Result<VideoSession> {
    let model = body["model"]
        .as_str()
        .unwrap_or_else(|| string(provider, "model"));
    if !eligible(provider, model) {
        return Ok(VideoSession::default());
    }
    let settings = core.db.get("proxySettings")?;
    if settings["mediaBridgeEnabled"] == false {
        return Ok(VideoSession::default());
    }
    let native = native_astra(provider, model);
    let tool = body["tools"]
        .as_array()
        .and_then(|tools| tools.iter().find(|t| t["type"] == "video_read"));
    let execution = tool.and_then(|t| t["execution"].as_str());
    let server = match execution {
        Some("client") => false,
        Some("server") => true,
        _ => native || settings["videoBridgeMode"] == "server",
    };
    let mut session = VideoSession::start(
        scope(core, provider),
        body,
        prior.filter(|_| execution != Some("server")),
    );
    let mut hosted = has_server_video(&body["input"]);
    let local_files = match text_parts(&body["input"]) {
        Some(text) => local::extract(&text, &settings).await?,
        None => vec![],
    };
    if local_files.is_empty() && !hosted && session.is_empty() {
        return Ok(session);
    }
    // 先验证所有附件，避免因后一个附件违规而提前上传前一个文件。
    let mut attachments = Vec::new();
    for local in local_files {
        attachments.push(inspect(core, local, native, server).await?);
    }
    // 请求明显超限或工具声明互相冲突时，在任何原片外发之前停止。
    if attachments.iter().any(|a| a.is_video) {
        if !body["tools"].is_null() && !body["tools"].is_array() {
            return Err(Error::bad("请求的 tools 必须为数组。"));
        }
        let mut declarations = body["tools"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|t| t["type"] == "video_read");
        if let Some(tool) = declarations.next()
            && (declarations.next().is_some()
                || (!tool["execution"].is_null()
                    && !matches!(execution, Some("client" | "server"))))
        {
            return Err(Error::bad("视频工具声明重复或执行模式无效，未上传附件。"));
        }
        if server && !session.is_empty() {
            session = VideoSession::default();
        }
    }
    let inline: usize = attachments
        .iter()
        .filter(|a| !a.is_video && !a.use_files)
        .map(|a| (a.local.source.size as usize).div_ceil(3) * 4)
        .sum();
    if inline > 0 {
        super::callbacks::check_room(body, inline)?;
    }
    let mut injected = Vec::new();
    let mut client_fallback = false;
    for attachment in attachments {
        let Attachment {
            local,
            mime,
            is_video,
            use_files,
            mut probe,
        } = attachment;
        let source = local.source.clone();
        let settings = core.db.get("proxySettings")?;
        let fresh = source.reopen(&settings)?;
        if !is_video {
            let part = if use_files {
                json!({"type":"input_audio","file_id":upload(core,provider,fresh,mime).await?})
            } else {
                inline_audio(fresh, mime).await?
            };
            if !native {
                injected.push(json!({"type":"input_text","text":format!("已附加原生音频：{}（{mime}）。",source.name())}));
            }
            injected.push(part);
            continue;
        }
        if use_files && !client_fallback {
            match upload(core, provider, fresh, mime).await {
                Ok(file_id) => {
                    if !native {
                        injected.push(json!({"type":"input_text","text":format!("已附加原始视频：{}。",source.name())}));
                    }
                    injected.push(json!({"type":"input_video_reference","execution":"server","file_id":file_id}));
                    hosted = true;
                    continue;
                }
                // 只在普通分组的设置模式且文件接口明确拒绝时，允许改用原生客户端回调。
                Err(e)
                    if !native
                        && !hosted
                        && execution.is_none()
                        && matches!(e.status, 400 | 404 | 405 | 415 | 422 | 501) =>
                {
                    client_fallback = true
                }
                Err(e) => return Err(e),
            }
        }
        ffmpeg::binary(core, "ffmpeg")?;
        if probe.is_none() {
            probe = Some(ffmpeg::probe(core, &source.path).await?);
        }
        let meta = probe.and_then(|p| p.video).ok_or_else(local::unavailable)?;
        let label = format!(
            "已附加原生视频：{}（{} 秒，{}×{}）。",
            source.name(),
            meta.duration_seconds,
            meta.width,
            meta.height
        );
        let video_id = session.attach(source, meta);
        injected.push(json!({"type":"input_text","text":label}));
        injected
            .push(json!({"type":"input_video_reference","execution":"client","video_id":video_id}));
    }
    let modified = !injected.is_empty();
    add_parts(body, injected);
    if !session.is_empty() {
        video_tool(body, "client")?;
    } else if hosted {
        video_tool(body, "server")?;
    }
    if modified {
        check_input(body)?;
    }
    Ok(session)
}
