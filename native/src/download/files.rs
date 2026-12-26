//! 下载、断点和解包共用的文件边界。先检查打开后的文件，再修改长度或内容。
use crate::{Error, Result};
use md5::Md5;
use parking_lot::Mutex;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::HashSet,
    fs::{self, File, OpenOptions},
    io::{self, Read, Seek, Write},
    path::{Component, Path, PathBuf},
    sync::Arc,
};
use unicode_normalization::UnicodeNormalization;

fn unsafe_name() -> Error {
    Error::bad("文件或目录名不安全。")
}

fn device(name: &str) -> bool {
    let base = name
        .split('.')
        .next()
        .unwrap_or_default()
        .trim_end_matches(' ')
        .to_ascii_uppercase();
    if matches!(
        base.as_str(),
        "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$" | "CLOCK$"
    ) {
        return true;
    }
    base.strip_prefix("COM")
        .or_else(|| base.strip_prefix("LPT"))
        .is_some_and(|s| {
            let mut chars = s.chars();
            matches!(chars.next(), Some('0'..='9' | '¹' | '²' | '³')) && chars.next().is_none()
        })
}

fn bad(c: char) -> bool {
    c.is_control() || "<>:\"/\\|?*".contains(c)
}

pub fn safe_segment(name: &str) -> Result<()> {
    if name.is_empty()
        || name.len() > 255
        || name.ends_with(['.', ' '])
        || name.chars().any(bad)
        || device(name)
    {
        return Err(unsafe_name());
    }
    Ok(())
}

pub(super) fn filename(raw: &str) -> String {
    let leaf = raw.rsplit(['/', '\\']).next().unwrap_or_default();
    let filtered = leaf.replace(bad, "_");
    let mut name = filtered.trim_matches([' ', '.']).to_owned();
    if name.len() > 200 {
        let mut boundary = 200;
        while !name.is_char_boundary(boundary) {
            boundary -= 1;
        }
        name.truncate(boundary);
        name.truncate(name.trim_end_matches([' ', '.']).len());
    }
    if name.is_empty() {
        name.push_str("download");
    }
    if device(&name) {
        name.insert(0, '_');
    }
    name
}

fn link(meta: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;
        if meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return true;
        }
    }
    meta.file_type().is_symlink()
}

fn metadata(path: &Path) -> Result<Option<fs::Metadata>> {
    match fs::symlink_metadata(path) {
        Ok(m) if link(&m) => Err(Error::bad("下载路径不能包含符号链接、连接点或重解析点。")),
        Ok(m) => Ok(Some(m)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.into()),
    }
}

/// 不通过 canonicalize 解析未知路径，避免将下载根目录的链接当作可信目录。
pub fn no_links(path: &Path) -> Result<PathBuf> {
    if path.as_os_str().is_empty() {
        return Err(unsafe_name());
    }
    #[cfg(windows)]
    if path.components().any(|c|matches!(c,Component::Prefix(p) if !matches!(p.kind(),std::path::Prefix::Disk(_)|std::path::Prefix::VerbatimDisk(_)))) {
        return Err(Error::bad("下载文件只能使用本地磁盘路径。"));
    }
    let full = std::path::absolute(path)?;
    #[cfg(target_os = "macos")]
    let full = {
        let mut full = full;
        for (alias, real) in [("/tmp", "/private/tmp"), ("/var", "/private/var")] {
            if let Ok(rest) = full.strip_prefix(alias)
                && fs::canonicalize(alias).is_ok_and(|actual| actual == Path::new(real))
            {
                full = Path::new(real).join(rest);
                break;
            }
        }
        full
    };
    let mut checked = PathBuf::new();
    for element in full.components() {
        if let Component::Normal(part) = element {
            safe_segment(part.to_str().ok_or_else(unsafe_name)?)?;
        }
        checked.push(element);
        if matches!(element, Component::Normal(_) | Component::ParentDir) {
            metadata(&checked)?;
        }
    }
    Ok(full)
}

pub fn confined(root: &Path, relative: &Path) -> Result<PathBuf> {
    let root = no_links(root)?;
    let mut out = root.clone();
    for element in relative.components() {
        match element {
            Component::Normal(name) => {
                safe_segment(name.to_str().ok_or_else(unsafe_name)?)?;
                out.push(name);
            }
            Component::CurDir => {}
            _ => return Err(Error::bad("相对下载路径不能离开指定目录。")),
        }
    }
    if out == root || !out.starts_with(&root) {
        return Err(unsafe_name());
    }
    no_links(&out)
}

pub(super) fn mkdir(path: &Path) -> Result<()> {
    let path = no_links(path)?;
    fs::create_dir_all(&path)?;
    if !no_links(&path)?.is_dir() {
        return Err(Error::bad("无法创建下载目录。"));
    }
    Ok(())
}

#[cfg(windows)]
fn links(file: &File) -> Result<u64> {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Storage::FileSystem::{
        BY_HANDLE_FILE_INFORMATION, GetFileInformationByHandle,
    };
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    // 句柄由当前 File 持有；调用只填充栈上的固定大小结构体。
    if unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut info) } == 0 {
        return Err(io::Error::last_os_error().into());
    }
    Ok(info.nNumberOfLinks as u64)
}

#[cfg(unix)]
fn links(file: &File) -> Result<u64> {
    use std::os::unix::fs::MetadataExt;
    Ok(file.metadata()?.nlink())
}

fn open(path: &Path, mode: &str) -> Result<File> {
    let path = no_links(path)?;
    if metadata(&path)?.is_some_and(|v| !v.is_file()) {
        return Err(Error::bad("目标不是普通文件。"));
    }
    let mut options = OpenOptions::new();
    match mode {
        "rb" => options.read(true),
        "r+b" => options.read(true).write(true),
        "xb" => options.write(true).create_new(true),
        "w+b" | "lock" => options.read(true).write(true).create(true),
        _ => return Err(Error::bad("不支持的文件打开方式。")),
    };
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        use windows_sys::Win32::Storage::FileSystem::{
            FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_DELETE, FILE_SHARE_READ,
        };
        options.custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
        if mode == "lock" {
            options.share_mode(FILE_SHARE_READ | FILE_SHARE_DELETE);
        }
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .mode(0o600);
    }
    let file = options.open(&path)?;
    let info = file.metadata()?;
    if !info.is_file() || link(&info) || (mode != "rb" && links(&file)? != 1) {
        return Err(Error::bad("拒绝操作链接或非普通输出文件。"));
    }
    no_links(&path)?;
    if mode == "w+b" {
        file.set_len(0)?;
    }
    Ok(file)
}

pub fn regular_file(path: &Path, mode: &str) -> Result<File> {
    if mode == "lock" {
        return Err(Error::bad("不支持的文件打开方式。"));
    }
    open(path, mode)
}

pub fn atomic_write(path: &Path, data: &[u8]) -> Result<()> {
    let target = no_links(path)?;
    let dir = target.parent().ok_or_else(unsafe_name)?;
    let mut tmp = tempfile::NamedTempFile::new_in(dir)?;
    tmp.write_all(data)?;
    tmp.as_file().sync_all()?;
    no_links(&target)?;
    tmp.persist(target).map_err(|e| e.error)?;
    Ok(())
}

#[derive(Default)]
struct Names {
    leaves: HashSet<String>,
    parents: HashSet<String>,
}

#[derive(Default, Clone)]
pub struct OutputClaims(Arc<Mutex<Names>>);

pub(super) fn path_key(path: &Path) -> String {
    path.to_string_lossy()
        .nfc()
        .flat_map(char::to_uppercase)
        .collect()
}

impl OutputClaims {
    /// 保留整个批次中的目标名、断点、锁和解压目录，拒绝大小写或规范化后的重叠。
    pub fn reserve(&self, paths: &[PathBuf]) -> Result<()> {
        let mut names = Names::default();
        for path in paths {
            let path = std::path::absolute(path)?;
            if !names.leaves.insert(path_key(&path)) {
                return Err(Error::conflict("批量下载目标名称重复。"));
            }
            names.parents.extend(path.ancestors().skip(1).map(path_key));
        }
        let mut used = self.0.lock();
        if !names.leaves.is_disjoint(&names.parents)
            || !names.leaves.is_disjoint(&used.leaves)
            || !names.leaves.is_disjoint(&used.parents)
            || !names.parents.is_disjoint(&used.leaves)
        {
            return Err(Error::conflict(
                "批量下载目标、断点文件或解压目录发生重叠。",
            ));
        }
        used.leaves.extend(names.leaves);
        used.parents.extend(names.parents);
        Ok(())
    }
}

pub fn checksums(
    path: &Path,
    sha256: Option<&str>,
    md5: Option<&str>,
    report: bool,
) -> Result<Value> {
    let mut file = regular_file(path, "rb")?;
    let mut sha = (sha256.is_some() || (report && file.metadata()?.len() <= 512 * 1024 * 1024))
        .then(Sha256::new);
    let mut md = md5.map(|_| Md5::new());
    let mut result = json!({});
    if sha.is_none() && md.is_none() {
        return Ok(result);
    }
    let mut buf = vec![0u8; 1024 * 1024];
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        if let Some(h) = &mut sha {
            h.update(&buf[..n]);
        }
        if let Some(h) = &mut md {
            h.update(&buf[..n]);
        }
    }
    for (field, hash, expected) in [
        ("sha256", sha.map(|v| hex::encode(v.finalize())), sha256),
        ("md5", md.map(|v| hex::encode(v.finalize())), md5),
    ] {
        if let Some(hash) = hash {
            if expected.is_some_and(|v| !hash.eq_ignore_ascii_case(v)) {
                return Err(Error::new(
                    422,
                    "CHECKSUM_MISMATCH",
                    format!("{} 文件摘要校验不一致。", field.to_ascii_uppercase()),
                ));
            }
            result[field] = Value::String(hash);
        }
    }
    Ok(result)
}

#[cfg(windows)]
fn alive(pid: u32) -> bool {
    use windows_sys::Win32::{
        Foundation::{CloseHandle, ERROR_INVALID_PARAMETER, GetLastError, STILL_ACTIVE},
        System::Threading::{GetExitCodeProcess, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION},
    };
    // 仅判断旧版锁文件中记录的进程是否退出；没有查询权限时按仍运行处理。
    unsafe {
        let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if process.is_null() {
            return GetLastError() != ERROR_INVALID_PARAMETER;
        }
        let mut code = 0;
        let active = GetExitCodeProcess(process, &mut code) == 0 || code == STILL_ACTIVE as u32;
        CloseHandle(process);
        active
    }
}

#[cfg(unix)]
fn alive(pid: u32) -> bool {
    // 信号 0 仅查询进程状态，不发送信号。
    if pid > i32::MAX as u32 {
        return false;
    }
    unsafe {
        libc::kill(pid as i32, 0) == 0
            || io::Error::last_os_error().raw_os_error() != Some(libc::ESRCH)
    }
}

pub(super) struct Lock {
    path: PathBuf,
    _file: File,
}

impl Lock {
    pub fn acquire(path: &Path) -> Result<Self> {
        let busy = || Error::conflict("该目标已有下载任务正在进行。");
        let mut file = open(path, "lock").map_err(|e| {
            if e.code == "INTERNAL_ERROR" || e.code == "ACCESS_DENIED" {
                busy()
            } else {
                e
            }
        })?;
        #[cfg(unix)]
        file.try_lock().map_err(|_| busy())?;
        let mut raw = String::new();
        (&file).take(64).read_to_string(&mut raw)?;
        if !raw.trim().is_empty() {
            let pid = raw
                .trim()
                .parse::<u32>()
                .ok()
                .filter(|v| *v > 0)
                .ok_or_else(busy)?;
            if alive(pid) {
                return Err(busy());
            }
        }
        file.rewind()?;
        file.set_len(0)?;
        write!(&mut file, "{}", std::process::id())?;
        file.flush()?;
        Ok(Self {
            path: path.to_path_buf(),
            _file: file,
        })
    }
}

impl Drop for Lock {
    fn drop(&mut self) {
        if no_links(&self.path).is_ok() {
            let _ = fs::remove_file(&self.path);
        }
    }
}

pub(super) fn remove_file(path: &Path) -> Result<()> {
    if metadata(&no_links(path)?)?.is_some() {
        fs::remove_file(path)?;
    }
    Ok(())
}

#[cfg(windows)]
fn rename_new(from: &Path, to: &Path) -> io::Result<()> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::{MOVEFILE_WRITE_THROUGH, MoveFileExW};
    let wide = |path: &Path| {
        path.as_os_str()
            .encode_wide()
            .chain([0])
            .collect::<Vec<_>>()
    };
    let (a, b) = (wide(from), wide(to));
    // 不指定替换标记。即使其他程序在下载中途创建同名文件，发布也不能覆盖它。
    if unsafe { MoveFileExW(a.as_ptr(), b.as_ptr(), MOVEFILE_WRITE_THROUGH) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

#[cfg(target_os = "linux")]
fn rename_new(from: &Path, to: &Path) -> io::Result<()> {
    use std::os::unix::ffi::OsStrExt;
    let a = std::ffi::CString::new(from.as_os_str().as_bytes())?;
    let b = std::ffi::CString::new(to.as_os_str().as_bytes())?;
    // RENAME_NOREPLACE 在内核中原子检查目标是否存在。
    if unsafe {
        libc::renameat2(
            libc::AT_FDCWD,
            a.as_ptr(),
            libc::AT_FDCWD,
            b.as_ptr(),
            libc::RENAME_NOREPLACE,
        )
    } != 0
    {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

#[cfg(target_os = "macos")]
fn rename_new(from: &Path, to: &Path) -> io::Result<()> {
    use std::os::unix::ffi::OsStrExt;
    let a = std::ffi::CString::new(from.as_os_str().as_bytes())?;
    let b = std::ffi::CString::new(to.as_os_str().as_bytes())?;
    // RENAME_EXCL 对文件和目录均拒绝覆盖。
    if unsafe { libc::renamex_np(a.as_ptr(), b.as_ptr(), libc::RENAME_EXCL) } != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

#[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
fn rename_new(from: &Path, to: &Path) -> io::Result<()> {
    fs::hard_link(from, to)?;
    fs::remove_file(from)
}

pub(super) fn publish(from: &Path, to: &Path, overwrite: bool) -> Result<()> {
    let from = no_links(from)?;
    let to = no_links(to)?;
    if overwrite {
        fs::rename(from, to)?;
    } else {
        rename_new(&from, &to).map_err(|e| {
            if e.kind() == io::ErrorKind::AlreadyExists {
                Error::conflict("目标已存在，请另选文件名或显式指定 --overwrite。")
            } else {
                e.into()
            }
        })?;
    }
    Ok(())
}
