//! FFprobe 只读取流信息。FFmpeg 仅响应原生客户端 video_read 明确请求的时间段和模态。
use crate::{Core, Error, Result};
use base64::{Engine, engine::general_purpose::STANDARD};
use serde::Serialize;
use serde_json::{Value, json};
use std::{
    path::{Path, PathBuf},
    process::Stdio,
    time::Duration,
};
use tokio::{io::AsyncReadExt, process::Command};

use super::transport::{MIB, cancelled};

const MAX_FRAMES: usize = 48;
const MAX_WAV_BYTES: usize = 24 * MIB;
const MIN_AUDIO_SECONDS: f64 = 0.0125;
const MAX_PROBE: usize = 16 * MIB;
const TIMEOUT: Duration = Duration::from_secs(60);
const FORMATS: &str =
    "mov,mp4,m4a,3gp,3g2,mj2,matroska,webm,avi,flv,mpegts,asf,wav,ogg,flac,mp3,aac";

#[derive(Clone, Serialize)]
pub(super) struct Metadata {
    pub duration_seconds: f64,
    pub width: u32,
    pub height: u32,
    pub has_audio: bool,
    pub source_fps: f64,
}

#[derive(Default)]
pub(super) struct Probe {
    pub video: Option<Metadata>,
    pub audio: bool,
    pub duration: Option<f64>,
}

pub(super) fn binary(core: &Core, name: &str) -> Result<PathBuf> {
    let exe = format!("{name}{}", std::env::consts::EXE_SUFFIX);
    let mut dirs = Vec::new();
    if let Some(dir) = std::env::var_os("PHUKET_FFMPEG_DIR")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
    {
        dirs.push(dir.clone());
        dirs.push(dir.join("bin"));
    }
    dirs.push(core.resources.join("bin"));
    dirs.push(core.resources.join("bin").join("ffmpeg"));
    dirs.push(core.resources.join("bin").join("ffmpeg").join("bin"));
    #[cfg(all(windows, target_arch = "x86_64", debug_assertions))]
    for root in Path::new(env!("CARGO_MANIFEST_DIR")).ancestors().take(4) {
        dirs.push(root.join("vendor/ffmpeg/win-x64"));
    }
    dirs.into_iter()
        .map(|dir| dir.join(&exe))
        .find(|path| path.is_absolute() && path.is_file())
        .ok_or_else(|| {
            Error::new(
                503,
                "FFMPEG_NOT_FOUND",
                "客户端音视频读取需要随程序提供的 FFmpeg 和 FFprobe。",
            )
        })
}

fn command(core: &Core, name: &str) -> Result<Command> {
    let mut cmd = Command::new(binary(core, name)?);
    cmd.kill_on_drop(true)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .args([
            "-v",
            "error",
            "-protocol_whitelist",
            "file",
            "-format_whitelist",
            FORMATS,
        ]);
    #[cfg(windows)]
    cmd.creation_flags(0x08000000);
    Ok(cmd)
}

fn read_error() -> Error {
    Error::new(
        400,
        "MEDIA_DECODE_FAILED",
        "无法读取原始媒体，请检查文件格式及所选时间段。",
    )
}

fn timed_out() -> Error {
    Error::new(
        504,
        "MEDIA_TIMEOUT",
        "本地音视频处理超时，请缩短读取时间段。",
    )
}

fn number(v: &Value) -> Option<f64> {
    v.as_f64()
        .or_else(|| v.as_str()?.trim().parse().ok())
        .filter(|v| v.is_finite())
}

fn positive(v: &Value) -> Option<f64> {
    number(v).filter(|n| *n > 0.0)
}

fn fps(v: &Value) -> Option<f64> {
    let raw = v.as_str()?;
    let rate = if let Some((n, d)) = raw.split_once('/') {
        n.parse::<f64>().ok()? / d.parse::<f64>().ok()?
    } else {
        raw.parse().ok()?
    };
    let rate = (rate * 1000.0).round() / 1000.0;
    (rate.is_finite() && rate > 0.).then_some(rate)
}

pub(super) fn parse_probe(data: &Value) -> Probe {
    let Some(streams) = data["streams"].as_array() else {
        return Probe::default();
    };
    let audio = streams.iter().find(|s| s["codec_type"] == "audio");
    let video = streams.iter().find(|s| {
        s["codec_type"] == "video"
            && s["disposition"]["attached_pic"] != 1
            && positive(&s["width"]).is_some()
            && positive(&s["height"]).is_some()
    });
    let duration = positive(&data["format"]["duration"])
        .or_else(|| video.and_then(|s| positive(&s["duration"])))
        .or_else(|| audio.and_then(|s| positive(&s["duration"])));
    let video = video.and_then(|s| {
        let (mut width, mut height) = (
            positive(&s["width"])? as u32,
            positive(&s["height"])? as u32,
        );
        let rotation = number(&s["tags"]["rotate"])
            .filter(|r| *r != 0.)
            .or_else(|| {
                s["side_data_list"]
                    .as_array()?
                    .iter()
                    .find_map(|item| number(&item["rotation"]).filter(|r| *r != 0.))
            })
            .unwrap_or_default();
        if matches!((rotation.abs() as u32) % 360, 90 | 270) {
            std::mem::swap(&mut width, &mut height);
        }
        let source_fps = fps(&s["avg_frame_rate"])
            .or_else(|| fps(&s["r_frame_rate"]))
            .unwrap_or(30.);
        let length = duration.or_else(|| Some(positive(&s["nb_frames"])? / source_fps))?;
        let duration_seconds = (length * 1000.).round() / 1000.;
        if !duration_seconds.is_finite() || duration_seconds <= 0. {
            return None;
        }
        Some(Metadata {
            duration_seconds,
            width,
            height,
            has_audio: audio.is_some(),
            source_fps,
        })
    });
    Probe {
        video,
        duration,
        audio: audio.is_some(),
    }
}

pub(super) async fn probe(core: &Core, path: &Path) -> Result<Probe> {
    let mut cmd = command(core, "ffprobe")?;
    // 随 Mac arm64 分发的 FFprobe 5.0.1 只有流级列表名，5.1 才支持 stream_side_data。
    // 不用通用的 side_data=rotation；它会让 FFprobe 额外读取整片的帧和数据包。
    cmd.args([
        "-print_format",
        "json",
        "-show_entries",
        concat!(
            "format=duration:stream=codec_type,width,height,duration,avg_frame_rate,r_frame_rate,nb_frames:",
            "stream_tags=rotate:stream_disposition=attached_pic:stream_side_data_list",
        ),
    ])
    .arg(path)
    .stdout(Stdio::piped());
    let read = async {
        let mut child = cmd.spawn().map_err(|_| read_error())?;
        let mut output = Vec::new();
        child
            .stdout
            .take()
            .ok_or_else(read_error)?
            .take((MAX_PROBE + 1) as u64)
            .read_to_end(&mut output)
            .await?;
        if output.len() > MAX_PROBE || !child.wait().await?.success() {
            return Err(read_error());
        }
        let data: Value = serde_json::from_slice(&output).map_err(|_| read_error())?;
        Ok(parse_probe(&data))
    };
    tokio::select! {
        _ = core.shutdown.cancelled()=>Err(cancelled()),
        out = tokio::time::timeout(TIMEOUT,read)=>out.unwrap_or_else(|_|Err(timed_out())),
    }
}

async fn execute(core: &Core, cmd: &mut Command) -> Result<()> {
    tokio::select! {
        _ = core.shutdown.cancelled()=>Err(cancelled()),
        out = tokio::time::timeout(TIMEOUT,cmd.status())=>{
            let status = out.map_err(|_|timed_out())?.map_err(|_|read_error())?;
            if status.success() { Ok(()) } else { Err(read_error()) }
        }
    }
}

fn component(value: &Value, min: u32, max: u32) -> Result<u32> {
    number(value)
        .filter(|x| x.fract() == 0. && *x >= f64::from(min) && *x <= f64::from(max))
        .map(|x| x as u32)
        .ok_or_else(|| Error::bad("视频裁剪或缩放尺寸超出允许范围。"))
}

pub(super) fn filters(cfg: &Value, meta: &Metadata) -> Result<Vec<String>> {
    let mut filters = vec![];
    let crop = &cfg["crop"];
    if !crop.is_null() {
        let x = component(&crop["x"], 0, meta.width.saturating_sub(1))?;
        let y = component(&crop["y"], 0, meta.height.saturating_sub(1))?;
        let w = component(&crop["width"], 1, u32::MAX)?.min(meta.width - x);
        let h = component(&crop["height"], 1, u32::MAX)?.min(meta.height - y);
        filters.push(format!("crop={w}:{h}:{x}:{y}"));
    }
    let size = &cfg["size"];
    if !size.is_null() {
        let w = component(&size["width"], 1, 8192)?;
        let h = component(&size["height"], 1, 8192)?;
        filters.push(format!("scale={w}:{h}:flags=lanczos"));
    }
    Ok(filters)
}

pub(super) fn timestamps(start: f64, end: f64, count: usize) -> Vec<f64> {
    let mut times = Vec::with_capacity(count);
    if end <= start {
        return times;
    }
    for i in 0..count {
        let mut t = ((start + (end - start) * i as f64 / count as f64) * 1e6).round() / 1e6;
        let previous = times.last().copied().unwrap_or(start);
        if t >= end || (i != 0 && t <= previous) {
            t = (previous + end) / 2.;
        }
        if t >= end || (i != 0 && t <= previous) {
            break;
        }
        times.push(t.max(start));
    }
    times
}

struct Segment<'a> {
    path: &'a Path,
    dir: &'a Path,
    start: f64,
    end: f64,
}

impl Segment<'_> {
    fn input(&self, core: &Core) -> Result<Command> {
        let mut cmd = command(core, "ffmpeg")?;
        cmd.args(["-nostdin", "-y", "-threads", "2", "-ss"])
            .arg(format!("{:.6}", self.start))
            .arg("-i")
            .arg(self.path)
            .arg("-t")
            .arg(format!("{:.6}", self.end - self.start));
        Ok(cmd)
    }

    async fn frames(
        &self,
        core: &Core,
        cfg: &Value,
        meta: &Metadata,
        budget: &mut usize,
    ) -> Result<Value> {
        let span = self.end - self.start;
        let fps = positive(&cfg["fps"])
            .unwrap_or(1.)
            .clamp(0.0001, 120.)
            .min(MAX_FRAMES as f64 / span);
        let spatial = filters(cfg, meta)?;
        let pattern = self.dir.join("frame_%04d.jpg");
        let mut files = Vec::new();
        for single in [false, true] {
            let mut vf = spatial.clone();
            if !single {
                vf.insert(0, format!("fps={fps:.8}:start_time=0"));
            }
            let mut cmd = self.input(core)?;
            cmd.args(["-map", "0:V:0", "-threads", "2"]);
            if !vf.is_empty() {
                cmd.arg("-vf").arg(vf.join(","));
            }
            cmd.arg("-frames:v")
                .arg(if single { 1 } else { MAX_FRAMES }.to_string())
                .args(["-q:v", "3"])
                .arg(&pattern);
            execute(core, &mut cmd).await?;
            for index in 1..=MAX_FRAMES {
                let file = self.dir.join(format!("frame_{index:04}.jpg"));
                if !file.is_file() {
                    break;
                }
                files.push(file);
            }
            if !files.is_empty() {
                break;
            }
        }
        if files.is_empty() {
            return Err(read_error());
        }
        let times = timestamps(self.start, self.end, files.len());
        let mut frames = Vec::new();
        for (file, time) in files.iter().zip(times) {
            let url = data_url(file, "image/jpeg", budget).await?;
            frames.push(json!({"timestamp_seconds":time,"image_url":url}));
        }
        Ok(Value::Array(frames))
    }

    async fn audio(&self, core: &Core, budget: &mut usize) -> Result<Value> {
        if (self.end - self.start) * 32000. > (MAX_WAV_BYTES - 128) as f64 {
            return Err(Error::bad("所选音轨超过 24 MiB，请缩短时间段。"));
        }
        let wav = self.dir.join("clip.wav");
        let mut cmd = self.input(core)?;
        cmd.args([
            "-map",
            "0:a:0",
            "-ac",
            "1",
            "-ar",
            "16000",
            "-c:a",
            "pcm_s16le",
            "-f",
            "wav",
        ])
        .arg(&wav);
        execute(core, &mut cmd).await?;
        let len = tokio::fs::metadata(&wav).await?.len();
        if !(444..=MAX_WAV_BYTES as u64).contains(&len) {
            return Err(read_error());
        }
        let url = data_url(&wav, "audio/wav", budget).await?;
        Ok(json!({"start_seconds":self.start,"audio_url":url}))
    }
}

async fn data_url(path: &Path, mime: &str, budget: &mut usize) -> Result<String> {
    let len = tokio::fs::metadata(path).await?.len() as usize;
    let mut url = format!("data:{mime};base64,");
    let size = url.len() + len.div_ceil(3) * 4;
    if size > 50 * MIB || size > *budget {
        return Err(Error::bad("视频回调数据过大，请缩短时间段或减小输出尺寸。"));
    }
    let bytes = tokio::fs::read(path).await?;
    if bytes.len() != len || len == 0 {
        return Err(read_error());
    }
    url.reserve_exact(size - url.len());
    STANDARD.encode_string(bytes, &mut url);
    *budget -= size;
    Ok(url)
}

pub(super) async fn read(
    core: &Core,
    path: &Path,
    meta: &Metadata,
    call: &Value,
    budget: &mut usize,
) -> Result<Value> {
    let invalid = || Error::bad("视频读取时间段无效，请检查起止秒数和视频时长。");
    let start = number(&call["start_seconds"]).ok_or_else(invalid)?;
    let end = number(&call["end_seconds"])
        .ok_or_else(invalid)?
        .min(meta.duration_seconds);
    if start < 0. || start >= end {
        return Err(invalid());
    }
    let wants = |kind: &str| {
        call["modalities"]
            .as_array()
            .is_some_and(|list| list.iter().any(|item| item == kind))
    };
    if !wants("frames") && !wants("audio") {
        return Err(Error::bad("视频读取必须指定画面或音频。"));
    }
    let temp = tempfile::Builder::new()
        .prefix("phuket-media-")
        .tempdir_in(super::transport::scratch_root())?;
    let segment = Segment {
        path,
        dir: temp.path(),
        start,
        end,
    };
    let mut out = json!({});
    if wants("frames") {
        out["frames"] = segment.frames(core, &call["frames"], meta, budget).await?;
    }
    if wants("audio") && meta.has_audio {
        if end - start >= MIN_AUDIO_SECONDS {
            out["audio"] = segment.audio(core, budget).await?;
        } else if !wants("frames") {
            return Err(Error::bad("音频片段不能短于 12.5 毫秒。"));
        }
    }
    Ok(out)
}
