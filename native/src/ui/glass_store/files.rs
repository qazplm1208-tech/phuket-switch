//! 一个有界文件同时保存偏好和可选的去元数据副本。只写同目录临时文件，成功后一次替换。
use super::{GlassPrefs, WallpaperSource};
use image::ImageFormat;
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeSet,
    fs::{self, File, Metadata, OpenOptions},
    io::{ErrorKind, Read, Write},
    path::{Component, Path, PathBuf},
};

const FOLDER: &str = "glass-preview";
const STATE: &str = "appearance.v1";
const MAGIC: &[u8; 8] = b"PSGLS1\r\n";
const MAX_META: usize = 2048;
pub(super) const MAX_COPY: usize = 12 * 1024 * 1024;
const MAX_SOURCE: u64 = 20 * 1024 * 1024;
const UNSAFE: &str = "仅支持本机普通文件，不能使用网络位置、链接或云端占位文件。";
const DAMAGED: &str = "本机外观文件不完整，请重新选择壁纸或明确移除自选图后再应用。";
const SAVE_FAILED: &str = "无法保存本机外观，请检查目录权限和可用空间。原设置未替换。";

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Header {
    prefs: GlassPrefs,
    custom_sha256: Option<[u8; 32]>,
}

fn linked(meta: &Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        use windows_sys::Win32::Storage::FileSystem::{
            FILE_ATTRIBUTE_OFFLINE, FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS,
            FILE_ATTRIBUTE_RECALL_ON_OPEN, FILE_ATTRIBUTE_REPARSE_POINT,
        };
        if meta.file_attributes()
            & (FILE_ATTRIBUTE_REPARSE_POINT
                | FILE_ATTRIBUTE_OFFLINE
                | FILE_ATTRIBUTE_RECALL_ON_OPEN
                | FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS)
            != 0
        {
            return true;
        }
    }
    meta.is_symlink()
}

#[cfg(windows)]
fn local_drive(path: &Path) -> bool {
    use std::path::Prefix;
    use windows_sys::Win32::Storage::FileSystem::GetDriveTypeW;
    let Some(Component::Prefix(prefix)) = path.components().next() else {
        return false;
    };
    let (Prefix::Disk(letter) | Prefix::VerbatimDisk(letter)) = prefix.kind() else {
        return false;
    };
    let root = [u16::from(letter), b':' as u16, b'\\' as u16, 0];
    // 路径必须有本机盘符，同时排除映射网络盘。
    matches!(unsafe { GetDriveTypeW(root.as_ptr()) }, 2 | 3)
}

#[cfg(target_os = "macos")]
fn local_volume(path: &Path) -> bool {
    use std::{ffi::CString, mem::MaybeUninit, os::unix::ffi::OsStrExt};
    let Ok(name) = CString::new(path.as_os_str().as_bytes()) else {
        return false;
    };
    let mut info = MaybeUninit::<libc::statfs>::uninit();
    // 系统仅在调用成功时填充文件系统信息；拒绝共享挂载点。
    unsafe {
        libc::statfs(name.as_ptr(), info.as_mut_ptr()) == 0
            && info.assume_init().f_flags & (libc::MNT_LOCAL as u32) != 0
    }
}

// macOS 的临时数据常位于 /var/folders 或 /tmp；仅接受系统的两个固定别名。
// 不对用户路径整体 canonicalize，以免普通链接或网络挂载绕过后面的逐级检查。
pub(super) fn local_path(path: &Path) -> std::borrow::Cow<'_, Path> {
    #[cfg(target_os = "macos")]
    if !path.as_os_str().as_encoded_bytes().starts_with(b"//") {
        for (alias, target) in [("/var", "private/var"), ("/tmp", "private/tmp")] {
            if let Ok(rest) = path.strip_prefix(alias)
                && let Ok(link) = fs::read_link(alias)
            {
                let real = Path::new("/").join(target);
                if link == Path::new(target) || link == real {
                    return std::borrow::Cow::Owned(real.join(rest));
                }
            }
        }
    }
    std::borrow::Cow::Borrowed(path)
}

fn inspect(path: &Path) -> Result<Option<Metadata>, String> {
    if !path.is_absolute() || path.components().any(|c| matches!(c, Component::ParentDir)) {
        return Err(UNSAFE.into());
    }
    #[cfg(windows)]
    if !local_drive(path) {
        return Err(UNSAFE.into());
    }
    #[cfg(unix)]
    if path.as_os_str().as_encoded_bytes().starts_with(b"//") {
        return Err(UNSAFE.into());
    }
    let mut current = PathBuf::new();
    for part in path.components() {
        current.push(part);
        let Component::Normal(name) = part else {
            continue;
        };
        let text = name.to_str().ok_or(UNSAFE)?;
        if text.chars().any(char::is_control) || text.contains(':') {
            return Err(UNSAFE.into());
        }
        #[cfg(windows)]
        {
            // 设备别名即使带扩展名也不能作为图片。
            let stem = text
                .split('.')
                .next()
                .unwrap_or_default()
                .trim_end()
                .to_ascii_uppercase();
            if text.ends_with([' ', '.'])
                || matches!(
                    stem.as_str(),
                    "CON" | "NUL" | "AUX" | "PRN" | "CONIN$" | "CONOUT$"
                )
                || stem
                    .strip_prefix("COM")
                    .or_else(|| stem.strip_prefix("LPT"))
                    .is_some_and(|suffix| {
                        matches!(suffix, "¹" | "²" | "³")
                            || suffix.len() == 1 && suffix.as_bytes()[0].is_ascii_digit()
                    })
            {
                return Err(UNSAFE.into());
            }
        }
        let meta = match fs::symlink_metadata(&current) {
            Ok(m) => m,
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
            Err(_) => return Err(UNSAFE.into()),
        };
        if linked(&meta) {
            return Err(UNSAFE.into());
        }
        #[cfg(target_os = "macos")]
        if !local_volume(&current) {
            return Err(UNSAFE.into());
        }
        if current == path {
            return Ok(Some(meta));
        }
        if !meta.is_dir() {
            return Err(UNSAFE.into());
        }
    }
    Err(UNSAFE.into())
}

fn open(path: &Path) -> Result<Option<(File, u64)>, String> {
    let local = local_path(path);
    let path = local.as_ref();
    let Some(meta) = inspect(path)? else {
        return Ok(None);
    };
    if !meta.is_file() {
        return Err(UNSAFE.into());
    }
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        use windows_sys::Win32::Storage::FileSystem::{
            FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_DELETE, FILE_SHARE_READ,
        };
        options
            .share_mode(FILE_SHARE_READ | FILE_SHARE_DELETE)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    let file = options
        .open(path)
        .map_err(|_| "无法读取本机文件，请检查权限或重新选择。")?;
    let meta = file.metadata().map_err(|_| UNSAFE)?;
    if !meta.is_file() || linked(&meta) {
        return Err(UNSAFE.into());
    }
    #[cfg(windows)]
    {
        use std::os::windows::io::AsRawHandle;
        use windows_sys::Win32::Storage::FileSystem::{
            BY_HANDLE_FILE_INFORMATION, GetFileInformationByHandle,
        };
        let mut info = BY_HANDLE_FILE_INFORMATION::default();
        // 再核对已经打开的句柄，避免通过硬链接把其他文件当作外观副本。
        if unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut info) } == 0
            || info.nNumberOfLinks != 1
        {
            return Err(UNSAFE.into());
        }
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if meta.nlink() != 1 {
            return Err(UNSAFE.into());
        }
    }
    Ok(Some((file, meta.len())))
}

fn exact(file: &mut File, len: usize) -> Result<Vec<u8>, String> {
    let mut bytes = vec![0; len];
    file.read_exact(&mut bytes)
        .map_err(|_| "本机文件读取不完整，请重试。")?;
    if !matches!(file.read(&mut [0]), Ok(0)) {
        return Err("文件在读取时发生变化，请重试。".into());
    }
    Ok(bytes)
}

pub(super) fn read_source(path: &Path) -> Result<(Vec<u8>, ImageFormat), String> {
    let ext = path
        .extension()
        .and_then(|s| s.to_str())
        .unwrap_or_default();
    let format = if ext.eq_ignore_ascii_case("png") {
        ImageFormat::Png
    } else if ext.eq_ignore_ascii_case("jpg") || ext.eq_ignore_ascii_case("jpeg") {
        ImageFormat::Jpeg
    } else {
        return Err("请选择 PNG 或 JPEG 图片。".into());
    };
    let (mut file, size) = open(path)?.ok_or("未找到所选图片，请重新选择。")?;
    if !(1..=MAX_SOURCE).contains(&size) {
        return Err("图片不能为空，且不能超过 20 MiB。".into());
    }
    Ok((exact(&mut file, size as usize)?, format))
}

pub(super) struct Stored {
    pub(super) prefs: GlassPrefs,
    file: File,
    image_size: usize,
    checksum: Option<[u8; 32]>,
}

impl Stored {
    pub(super) fn has_custom(&self) -> bool {
        self.checksum.is_some()
    }

    pub(super) fn image(mut self) -> Result<Option<Vec<u8>>, String> {
        let Some(expected) = self.checksum else {
            return Ok(None);
        };
        let bytes = exact(&mut self.file, self.image_size)?;
        if <[u8; 32]>::from(Sha256::digest(&bytes)) != expected {
            return Err(DAMAGED.into());
        }
        Ok(Some(bytes))
    }
}

// 只解析有界头，按需在同一文件句柄上继续读图，避免跨两次打开混用不同版本。
pub(super) fn read(data: &Path) -> Result<Option<Stored>, String> {
    let Some((mut file, size)) = open(&data.join(FOLDER).join(STATE))? else {
        return Ok(None);
    };
    let mut prefix = [0u8; 12];
    file.read_exact(&mut prefix).map_err(|_| DAMAGED)?;
    let len = u32::from_le_bytes(prefix[8..].try_into().map_err(|_| DAMAGED)?) as usize;
    if &prefix[..8] != MAGIC || len > MAX_META || size < 12 + len as u64 {
        return Err(DAMAGED.into());
    }
    let image_size = size - 12 - len as u64;
    let mut json = vec![0; len];
    file.read_exact(&mut json).map_err(|_| DAMAGED)?;
    let header: Header = serde_json::from_slice(&json).map_err(|_| DAMAGED)?;
    header.prefs.validate()?;
    if image_size > MAX_COPY as u64
        || (image_size != 0) != header.custom_sha256.is_some()
        || (image_size == 0 && header.prefs.wallpaper == WallpaperSource::Custom)
    {
        return Err(DAMAGED.into());
    }
    Ok(Some(Stored {
        prefs: header.prefs,
        file,
        image_size: image_size as usize,
        checksum: header.custom_sha256,
    }))
}

// 只在登记和移除时锁住集合。目录占用期从读取旧副本一直到原子替换结束。
static SAVING: Mutex<BTreeSet<PathBuf>> = Mutex::new(BTreeSet::new());

pub(super) struct SaveJob(PathBuf);

pub(super) fn begin_save(data: &Path) -> Result<SaveJob, String> {
    let data = local_path(data);
    // 先排除网络位置和链接，再统一同一目录的不同写法。首次保存时外观子目录可能还不存在。
    inspect(&data.join(FOLDER))?;
    let key = data.canonicalize().map_err(|_| SAVE_FAILED)?;
    if !SAVING.lock().insert(key.clone()) {
        return Err("正在保存外观，请稍后再试。".into());
    }
    Ok(SaveJob(key))
}

impl Drop for SaveJob {
    fn drop(&mut self) {
        SAVING.lock().remove(&self.0);
    }
}

pub(super) fn commit(data: &Path, prefs: &GlassPrefs, image: Option<&[u8]>) -> Result<(), String> {
    let dir = local_path(data).join(FOLDER);
    if inspect(&dir)?.is_none() {
        let mut builder = fs::DirBuilder::new();
        builder.recursive(false);
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            builder.mode(0o700);
        }
        if let Err(e) = builder.create(&dir)
            && e.kind() != ErrorKind::AlreadyExists
        {
            return Err(SAVE_FAILED.into());
        }
    }
    if !inspect(&dir)?.is_some_and(|m| m.is_dir()) {
        return Err(UNSAFE.into());
    }
    let path = dir.join(STATE);
    // 即使明确选择删除或替换，也绝不接管外部链接或特殊文件。
    drop(open(&path)?);
    let header = Header {
        prefs: *prefs,
        custom_sha256: image.map(|bytes| Sha256::digest(bytes).into()),
    };
    let json = serde_json::to_vec(&header).map_err(|_| SAVE_FAILED)?;
    if json.len() > MAX_META || image.is_some_and(|b| b.len() > MAX_COPY) {
        return Err(SAVE_FAILED.into());
    }
    let mut tmp = tempfile::NamedTempFile::new_in(&dir).map_err(|_| SAVE_FAILED)?;
    let handle = tmp.as_file_mut();
    handle
        .write_all(MAGIC)
        .and_then(|_| handle.write_all(&(json.len() as u32).to_le_bytes()))
        .and_then(|_| handle.write_all(&json))
        .and_then(|_| handle.write_all(image.unwrap_or_default()))
        .and_then(|_| handle.sync_all())
        .map_err(|_| SAVE_FAILED)?;
    tmp.persist(&path).map_err(|_| SAVE_FAILED)?;
    Ok(())
}
