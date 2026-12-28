//! 预览专用：只处理显式选择的本机壁纸和独立外观文件，不经业务数据库、日志或本地接口。
#[path = "glass_store/files.rs"]
mod files;
#[path = "glass_store/picker.rs"]
mod picker;
#[path = "glass_store/pixels.rs"]
mod pixels;

use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(super) enum WallpaperSource {
    #[default]
    None,
    Dragon,
    Custom,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub(super) struct GlassPrefs {
    pub(super) enabled: bool,
    /// 保存不透明度；界面显示的透明度为 1 - opacity。
    pub(super) opacity: f32,
    pub(super) blur: f32,
    pub(super) tint: [u8; 3],
    pub(super) brightness: f32,
    pub(super) accent: [u8; 3],
    pub(super) radius: f32,
    pub(super) focus_x: f32,
    pub(super) focus_y: f32,
    pub(super) wallpaper: WallpaperSource,
}

impl Default for GlassPrefs {
    fn default() -> Self {
        Self {
            enabled: false,
            opacity: 0.74,
            blur: 0.68,
            tint: [238, 243, 250],
            brightness: 1.0,
            accent: [93, 97, 203],
            radius: 16.0,
            focus_x: 0.5,
            focus_y: 0.5,
            wallpaper: WallpaperSource::None,
        }
    }
}

impl GlassPrefs {
    fn validate(&self) -> Result<(), String> {
        if [self.opacity, self.blur, self.focus_x, self.focus_y]
            .iter()
            .all(|n| (0.0..=1.0).contains(n))
            && (0.0..=1.5).contains(&self.brightness)
            && (0.0..=28.0).contains(&self.radius)
        {
            Ok(())
        } else {
            Err("外观参数超出可用范围，请调整后重试。".into())
        }
    }
}

// 原图和模糊层共用裁剪坐标，拖动时只改变混合比例，不重复读盘或解码。
pub(super) struct Wallpaper {
    pub(super) sharp: image::RgbaImage,
    pub(super) blurred: image::RgbaImage,
}

pub(super) struct PendingImage {
    pub(super) wallpaper: Wallpaper,
    // 去掉来源路径与元数据，只在明确应用后写入缩放过的本机副本。
    encoded: Vec<u8>,
}

// 系统面板防重复打开；后台读图只限同时处理一张，不丢弃排在旧任务后的请求。
static PICKER_JOB: Mutex<()> = Mutex::new(());
static IMAGE_JOB: Mutex<()> = Mutex::new(());
const DRAGON: &[u8] = include_bytes!("../../assets/cloud-dragon.png");

/// 第二项表示合法文件头中存在自选副本，与当前显示的壁纸来源无关。
pub(super) fn load_state(data: &Path) -> Result<(GlassPrefs, bool), String> {
    Ok(match files::read(data)? {
        Some(stored) => (stored.prefs, stored.has_custom()),
        None => (GlassPrefs::default(), false),
    })
}

#[cfg(test)]
pub(super) fn load_prefs(data: &Path) -> Result<GlassPrefs, String> {
    load_state(data).map(|(prefs, _)| prefs)
}

pub(super) fn load_wallpaper(
    data: &Path,
    source: WallpaperSource,
) -> Result<Option<Wallpaper>, String> {
    if source == WallpaperSource::None {
        return Ok(None);
    }
    let _job = IMAGE_JOB.lock();
    let cached;
    let bytes = match source {
        WallpaperSource::None => return Ok(None),
        WallpaperSource::Dragon => DRAGON,
        WallpaperSource::Custom => {
            let Some(stored) = files::read(data)? else {
                return Ok(None);
            };
            cached = stored.image()?;
            let Some(bytes) = cached.as_deref() else {
                return Ok(None);
            };
            bytes
        }
    };
    pixels::decode(bytes, image::ImageFormat::Png).map(Some)
}

pub(super) fn pick_wallpaper() -> Result<Option<PendingImage>, String> {
    pick_with(picker::open)
}

fn pick_with(
    select: impl FnOnce() -> Result<Option<PathBuf>, String>,
) -> Result<Option<PendingImage>, String> {
    // 打开面板时不占用解码名额，面板关闭后才在工作线程等待读图。
    let selection = {
        let _picker = PICKER_JOB.try_lock().ok_or("正在处理壁纸，请稍后再试。")?;
        select()?
    };
    let Some(path) = selection else {
        return Ok(None);
    };
    let _job = IMAGE_JOB.lock();
    let (bytes, format) = files::read_source(&path)?;
    let wallpaper = pixels::decode(&bytes, format)?;
    drop(bytes);
    let encoded = pixels::encode(&wallpaper.sharp)?;
    Ok(Some(PendingImage { wallpaper, encoded }))
}

/// 仅成功时返回应用后是否保有自选副本，不代表本次是否需要写盘。
pub(super) fn apply_prefs(
    data: &Path,
    prefs: &GlassPrefs,
    pending: Option<&PendingImage>,
    remove_custom: bool,
) -> Result<bool, String> {
    prefs.validate()?;
    let custom = prefs.wallpaper == WallpaperSource::Custom;
    if (pending.is_some() && !custom) || (remove_custom && custom) {
        return Err("壁纸选择与保存操作不一致，请重新确认。".into());
    }
    let _save = files::begin_save(data)?;
    let previous = if pending.is_none()
        && !remove_custom
        && let Some(stored) = files::read(data)?
    {
        let unchanged = stored.prefs == *prefs;
        // 即使偏好未改也先校验旧副本，不能把损坏文件当成保存成功。
        let copy = stored.image()?;
        if unchanged {
            return Ok(copy.is_some());
        }
        copy
    } else {
        None
    };
    let image = pending
        .map(|p| p.encoded.as_slice())
        .or(previous.as_deref());
    if custom && image.is_none() {
        return Err("没有可用的自选壁纸，请先选择本机图片。".into());
    }
    files::commit(data, prefs, image)?;
    Ok(image.is_some())
}

#[cfg(test)]
#[path = "glass_store/tests.rs"]
mod tests;
