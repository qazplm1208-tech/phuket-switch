//! 只把本轮用户明确给出的绝对路径转换成受限的本地文件句柄。
use super::transport::MAX_FILE;
use crate::{Error, Result};
use regex::Regex;
use serde_json::Value;
use std::{
    collections::HashSet,
    fs::{self, File, OpenOptions},
    io::{Read, Seek},
    path::{Component, Path, PathBuf},
    sync::LazyLock,
    time::SystemTime,
};
use url::Url;

const MAX_FILES: usize = 4;
const MAX_CANDIDATES: usize = 64;
const EXT: &str = "mp3|wav|m4a|ogg|opus|flac|aac|wma|pcm|mp4|mov|mkv|avi|m4v|flv|ts|wmv|webm";
static HEADING: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?m)^##[ \t]+[^\r\n:]+:[ \t]+([^\r\n]+)\r?$").unwrap());
static CODEX_FILES: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?im)^# Files mentioned by the user:[ \t]*\r?$").unwrap());
static URI: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(&format!(r#"(?i)file:///[^\s"'\x60<>|)\]]+?\.(?:{EXT})"#)).unwrap()
});
static QUOTED: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(&format!(
        r#"(?i)["'\x60]((?:file:///|[a-z]:[\\/]|/)[^"'\x60\r\n*?<>|]+?\.(?:{EXT}))["'\x60]"#
    ))
    .unwrap()
});
static ABSOLUTE: LazyLock<Regex> = LazyLock::new(|| {
    let start = if cfg!(windows) { r"[a-z]:[\\/]" } else { r"/" };
    Regex::new(&format!(r#"(?i)({start}[^\r\n"'\x60<>|*?:]+?\.(?:{EXT}))"#)).unwrap()
});
static RESERVED: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)^(?:CON|PRN|AUX|NUL|COM[1-9¹²³]|LPT[1-9¹²³]|CONIN\$|CONOUT\$)$").unwrap()
});

pub(super) fn unavailable() -> Error {
    Error::new(
        400,
        "MEDIA_UNAVAILABLE",
        "无法打开本地音视频。请重新附加可读取的本地文件，确认它仍存在、非空且不超过 512 MiB。",
    )
}

fn denied() -> Error {
    Error::new(
        400,
        "MEDIA_NOT_AUTHORIZED",
        "附件不在指定的目录内。请在「本地代理 → 本地音视频」清除目录限制或添加所在目录。",
    )
}

#[derive(Clone, PartialEq, Eq, Hash)]
pub(super) struct Source {
    pub path: PathBuf,
    pub size: u64,
    pub modified: SystemTime,
    pub ext: String,
    identity: (u64, u64),
    canonical: PathBuf,
}

pub(super) struct LocalFile {
    pub source: Source,
    pub file: File,
}

impl Source {
    pub fn name(&self) -> &str {
        self.path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("附件")
    }

    pub fn reopen(&self, settings: &Value) -> Result<LocalFile> {
        let checked = open(&self.path, settings)?;
        if checked.source != *self {
            return Err(unavailable());
        }
        Ok(checked)
    }
}

fn extension(path: &Path) -> Option<String> {
    let ext = path.extension()?.to_str()?.to_ascii_lowercase();
    EXT.split('|').any(|s| s == ext).then_some(ext)
}

fn local_path(raw: &str) -> Option<PathBuf> {
    let raw = raw.trim().trim_matches(['"', '\'', '\x60']);
    if raw.len() > 32_768 || raw.chars().any(char::is_control) || raw.starts_with(['~']) {
        return None;
    }
    let path = if raw
        .get(..7)
        .is_some_and(|p| p.eq_ignore_ascii_case("file://"))
    {
        let url = Url::parse(raw).ok()?;
        if !raw
            .get(..8)
            .is_some_and(|s| s.eq_ignore_ascii_case("file:///"))
            || url.host().is_some()
            || !url.username().is_empty()
            || url.password().is_some()
            || url.query().is_some()
            || url.fragment().is_some()
        {
            return None;
        }
        url.to_file_path().ok()?
    } else {
        PathBuf::from(raw)
    };
    let s = path.to_str()?;
    if !path.is_absolute()
        || s.starts_with("//")
        || s.starts_with(r"\\")
        || s.chars().any(char::is_control)
        || path.components().any(|c| matches!(c, Component::ParentDir))
    {
        return None;
    }
    #[cfg(windows)]
    {
        use std::path::Prefix;
        if !matches!(path.components().next(), Some(Component::Prefix(p)) if matches!(p.kind(),Prefix::Disk(_)))
            || s[2..].contains(':')
        {
            return None;
        }
    }
    for part in path.components() {
        if let Component::Normal(seg) = part {
            let name = seg.to_str()?;
            if name.ends_with(['.', ' ']) || RESERVED.is_match(name.split('.').next()?.trim_end()) {
                return None;
            }
        }
    }
    Some(path.components().collect())
}

fn inside(base: &Path, path: &Path) -> bool {
    if base.parent().is_none() {
        return false;
    }
    #[cfg(windows)]
    let (base, path) = (
        PathBuf::from(base.as_os_str().to_string_lossy().to_lowercase()),
        PathBuf::from(path.as_os_str().to_string_lossy().to_lowercase()),
    );
    #[cfg(windows)]
    {
        path.starts_with(&base) && path != base
    }
    #[cfg(not(windows))]
    {
        path.starts_with(base) && path != base
    }
}

fn reparse(meta: &fs::Metadata) -> bool {
    if meta.is_symlink() {
        return true;
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;
        if meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return true;
        }
    }
    false
}

#[cfg(windows)]
fn drive_is_local(path: &Path) -> bool {
    use windows_sys::Win32::Storage::FileSystem::GetDriveTypeW;
    let Some(drive) = path.to_str().and_then(|s| s.as_bytes().first()) else {
        return false;
    };
    let root = [u16::from(*drive), b':' as u16, b'\\' as u16, 0];
    // 仅本地可移动盘、固定盘、光盘和内存盘。排除映射网络驱动器。
    matches!(unsafe { GetDriveTypeW(root.as_ptr()) }, 2 | 3 | 5 | 6)
}

#[cfg(windows)]
fn identity(file: &File, canonical: &Path) -> Result<(u64, u64)> {
    use std::{
        ffi::OsString,
        os::windows::{ffi::OsStringExt, io::AsRawHandle},
    };
    use windows_sys::Win32::Storage::FileSystem::{
        BY_HANDLE_FILE_INFORMATION, GetFileInformationByHandle, GetFinalPathNameByHandleW,
    };
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    let mut name = vec![0u16; 32768];
    // 读取已打开句柄的真实路径和卷内编号，避免路径检查和打开文件之间发生替换。
    let handle = file.as_raw_handle();
    let len = unsafe { GetFinalPathNameByHandleW(handle, name.as_mut_ptr(), name.len() as u32, 0) }
        as usize;
    if len == 0
        || len >= name.len()
        || OsString::from_wide(&name[..len]) != canonical
        || unsafe { GetFileInformationByHandle(handle, &mut info) } == 0
    {
        return Err(unavailable());
    }
    Ok((
        u64::from(info.dwVolumeSerialNumber),
        (u64::from(info.nFileIndexHigh) << 32) | u64::from(info.nFileIndexLow),
    ))
}

#[cfg(unix)]
fn identity(file: &File, canonical: &Path) -> Result<(u64, u64)> {
    use std::os::unix::fs::MetadataExt;
    let current = fs::metadata(canonical).map_err(|_| unavailable())?;
    let handle = file.metadata().map_err(|_| unavailable())?;
    if (current.dev(), current.ino()) != (handle.dev(), handle.ino()) {
        return Err(unavailable());
    }
    Ok((handle.dev(), handle.ino()))
}

fn looks_like_transport_stream(file: &mut File) -> bool {
    let mut sample = [0_u8; 768];
    let Ok(n) = file.read(&mut sample) else {
        return false;
    };
    if file.rewind().is_err() {
        return false;
    }
    (n >= 376 && sample[0] == 0x47 && sample[188] == 0x47)
        || (n >= 388 && sample[4] == 0x47 && sample[196] == 0x47)
        || (n >= 188
            && sample[0] == 0x47
            && sample[..n].iter().any(|b| matches!(b, 0..=8 | 14..=31)))
}

fn open(path: &Path, settings: &Value) -> Result<LocalFile> {
    if settings["mediaBridgeEnabled"] == false {
        return Err(denied());
    }
    let ext = extension(path).ok_or_else(unavailable)?;
    #[cfg(windows)]
    if !drive_is_local(path) {
        return Err(unavailable());
    }
    // 从盘符逐级检查，不能跟随中间的链接或目录联接到其他目录、设备或远程共享。
    let mut current = PathBuf::new();
    for c in path.components() {
        current.push(c);
        if matches!(c, Component::Normal(_)) {
            let meta = fs::symlink_metadata(&current).map_err(|_| unavailable())?;
            if reparse(&meta) {
                return Err(unavailable());
            }
            if current == path
                && (!meta.is_file() || meta.len() == 0 || meta.len() > MAX_FILE as u64)
            {
                return Err(unavailable());
            }
        }
    }
    let canonical = fs::canonicalize(path).map_err(|_| unavailable())?;
    let roots = &settings["mediaAllowedRoots"];
    if !roots.is_null() {
        let list = roots.as_array().ok_or_else(denied)?;
        if !list.is_empty()
            && !list
                .iter()
                .filter_map(Value::as_str)
                .filter_map(local_path)
                .any(|base| {
                    inside(&base, path)
                        && fs::canonicalize(&base).is_ok_and(|dir| inside(&dir, &canonical))
                })
        {
            return Err(denied());
        }
    }
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        use windows_sys::Win32::Storage::FileSystem::{
            FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_READ,
        };
        options
            .share_mode(FILE_SHARE_READ)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
    }
    let mut file = options.open(path).map_err(|_| unavailable())?;
    let meta = file.metadata().map_err(|_| unavailable())?;
    if !meta.is_file() || reparse(&meta) || !(1..=MAX_FILE as u64).contains(&meta.len()) {
        return Err(unavailable());
    }
    let identity = identity(&file, &canonical)?;
    // 扩展名 .ts 也可能是程序源码，不能仅凭后缀作为视频上传。
    if ext == "ts" && !looks_like_transport_stream(&mut file) {
        return Err(unavailable());
    }
    let source = Source {
        path: path.to_path_buf(),
        size: meta.len(),
        modified: meta.modified().map_err(|_| unavailable())?,
        ext,
        identity,
        canonical,
    };
    Ok(LocalFile { source, file })
}

fn boundaries(text: &str, start: usize, end: usize) -> bool {
    let before = &text[..start];
    let after = &text[end..];
    if before
        .chars()
        .next_back()
        .is_some_and(|c| c.is_ascii_alphanumeric() || "_/\\.%?&".contains(c))
    {
        return false;
    }
    if before
        .rsplit([' ', '\n', '\t', '"', '\'', '\x60', '(', '['])
        .next()
        .is_some_and(|word| word.contains("://"))
    {
        return false;
    }
    let mut chars = after.chars();
    let Some(c) = chars.next() else { return true };
    !c.is_ascii_alphanumeric()
        && !"_/\\?%#:".contains(c)
        && !(c == '.'
            && chars
                .next()
                .is_some_and(|next| next.is_ascii_alphanumeric() || next == '_'))
}

fn candidates(text: &str) -> (Vec<PathBuf>, bool) {
    let mut paths = Vec::new();
    let mut explicit = false;
    let has_heading = CODEX_FILES.is_match(text);
    let mut seen = HashSet::new();
    let mut add = |raw: &str| {
        if paths.len() == MAX_CANDIDATES {
            return false;
        }
        if let Some(path) = local_path(raw).filter(|p| extension(p).is_some()) {
            let mut key = path.to_string_lossy().into_owned();
            if cfg!(windows) {
                key = key.to_lowercase();
            }
            if seen.insert(key) {
                paths.push(path);
            }
        }
        true
    };
    for item in HEADING.captures_iter(text) {
        let raw = item[1].trim();
        explicit |= has_heading && extension(Path::new(raw)).is_some_and(|ext| ext != "ts");
        if !add(raw) {
            break;
        }
    }
    for item in URI.find_iter(text) {
        if boundaries(text, item.start(), item.end()) && !add(item.as_str()) {
            break;
        }
    }
    for item in QUOTED.captures_iter(text) {
        let quoted = item[0].as_bytes();
        if quoted[0] == quoted[quoted.len() - 1] && !add(&item[1]) {
            break;
        }
    }
    for item in ABSOLUTE.find_iter(text) {
        if boundaries(text, item.start(), item.end()) && !add(item.as_str()) {
            break;
        }
    }
    (paths, explicit)
}

pub(super) async fn extract(text: &str, settings: &Value) -> Result<Vec<LocalFile>> {
    if !text.contains('.')
        || [
            "# AGENTS.md instructions",
            "<INSTRUCTIONS>",
            "<environment_context>",
            "<turn_aborted>",
        ]
        .iter()
        .any(|marker| text.contains(marker))
    {
        return Ok(Vec::new());
    }
    let (paths, explicit) = candidates(text);
    if paths.is_empty() && !explicit {
        return Ok(Vec::new());
    }
    let settings = settings.clone();
    tokio::task::spawn_blocking(move || {
        let mut result = Vec::new();
        let mut restricted = false;
        for path in paths {
            match open(&path, &settings) {
                Ok(file) => result.push(file),
                Err(e) => restricted |= e.code == "MEDIA_NOT_AUTHORIZED",
            }
            if result.len() == MAX_FILES {
                break;
            }
        }
        if explicit && result.is_empty() {
            return Err(if restricted { denied() } else { unavailable() });
        }
        Ok(result)
    })
    .await?
}
