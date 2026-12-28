//! 草稿只写入本机原生版的独立目录。导出目标由系统指定，调用方不能提供路径或文件名。
use super::{Draft, crypto};
use crate::{Core, Error, Result};
use std::{
    fs::{self, File, Metadata, OpenOptions},
    io::{ErrorKind, Read, Write},
    path::{Component, Path, PathBuf},
};
use tempfile::NamedTempFile;

const FOLDER: &str = "feedback-native";
const DRAFT: &str = "draft.v1.enc";
const LIMIT: u64 = 64 * 1024;
fn unsafe_path() -> Error {
    Error::conflict("本机反馈目录或文件不安全，请检查链接、文件类型和目录权限。")
}
fn damaged() -> Error {
    Error::conflict(
        "无法读取加密反馈草稿，原文件已保留。请使用保存时的系统用户，或明确清除后重试。",
    )
}
fn linked(info: &Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;
        if info.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return true;
        }
    }
    info.is_symlink()
}

fn local(path: &Path) -> Result<()> {
    if !path.is_absolute()
        || path.components().any(|p| {
            matches!(p, Component::ParentDir) || p.as_os_str().eq_ignore_ascii_case(".cc-switch")
        })
    {
        return Err(unsafe_path());
    }
    #[cfg(windows)]
    {
        use std::path::Prefix;
        use windows_sys::Win32::Storage::FileSystem::GetDriveTypeW;
        let Some(Component::Prefix(prefix)) = path.components().next() else {
            return Err(unsafe_path());
        };
        let (Prefix::Disk(letter) | Prefix::VerbatimDisk(letter)) = prefix.kind() else {
            return Err(unsafe_path());
        };
        let root = [u16::from(letter), b':' as u16, b'\\' as u16, 0];
        // 只允许本地固定盘或移动盘，排除映射网络盘。系统读取以零结尾的盘符根路径。
        if !matches!(unsafe { GetDriveTypeW(root.as_ptr()) }, 2 | 3) {
            return Err(unsafe_path());
        }
    }
    Ok(())
}

fn directory(path: &Path, create: bool) -> Result<bool> {
    local(path)?;
    let info = match fs::symlink_metadata(path) {
        Ok(info) => info,
        Err(e) if e.kind() == ErrorKind::NotFound && !create => return Ok(false),
        Err(e) if e.kind() == ErrorKind::NotFound => {
            let mut builder = fs::DirBuilder::new();
            builder.recursive(false);
            #[cfg(unix)]
            {
                use std::os::unix::fs::DirBuilderExt;
                builder.mode(0o700);
            }
            if let Err(e) = builder.create(path)
                && e.kind() != ErrorKind::AlreadyExists
            {
                return Err(e.into());
            }
            fs::symlink_metadata(path)?
        }
        Err(e) => return Err(e.into()),
    };
    if linked(&info) || !info.is_dir() {
        return Err(unsafe_path());
    }
    Ok(true)
}

fn folder(core: &Core, create: bool) -> Result<Option<PathBuf>> {
    if !directory(&core.data, false)? {
        return Err(unsafe_path());
    }
    let dir = core.data.join(FOLDER);
    Ok(directory(&dir, create)?.then_some(dir))
}

fn open(path: &Path, lock: bool) -> Result<Option<File>> {
    match fs::symlink_metadata(path) {
        Ok(info) if linked(&info) || !info.is_file() => return Err(unsafe_path()),
        Ok(_) => {}
        Err(e) if e.kind() == ErrorKind::NotFound && !lock => return Ok(None),
        Err(e) if e.kind() == ErrorKind::NotFound => {}
        Err(e) => return Err(e.into()),
    }
    let mut opts = OpenOptions::new();
    opts.read(true).write(lock).create(lock).truncate(false);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        use windows_sys::Win32::Storage::FileSystem::FILE_FLAG_OPEN_REPARSE_POINT;
        opts.custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    let file = opts.open(path)?;
    let info = file.metadata()?;
    if linked(&info) || !info.is_file() {
        return Err(unsafe_path());
    }
    #[cfg(windows)]
    {
        use std::os::windows::io::AsRawHandle;
        use windows_sys::Win32::Storage::FileSystem::{
            BY_HANDLE_FILE_INFORMATION, GetFileInformationByHandle,
        };
        let mut details = BY_HANDLE_FILE_INFORMATION::default();
        // 检查已打开的句柄，不能通过硬链接读取或改动其他文件。
        if unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut details) } == 0
            || details.nNumberOfLinks != 1
        {
            return Err(unsafe_path());
        }
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if info.nlink() != 1 {
            return Err(unsafe_path());
        }
    }
    Ok(Some(file))
}

fn writer(dir: &Path) -> Result<File> {
    let file = open(&dir.join("write.lock"), true)?.ok_or_else(unsafe_path)?;
    file.try_lock()
        .map_err(|_| Error::conflict("另一个窗口正在保存反馈草稿，请稍后重试。"))?;
    Ok(file)
}

fn encrypted(dir: &Path) -> Result<Option<Vec<u8>>> {
    let Some(file) = open(&dir.join(DRAFT), false)? else {
        return Ok(None);
    };
    if file.metadata()?.len() > LIMIT {
        return Err(damaged());
    }
    let mut bytes = Vec::new();
    file.take(LIMIT + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > LIMIT {
        return Err(damaged());
    }
    Ok(Some(bytes))
}

fn decode(data: &[u8]) -> Result<Draft> {
    let sealed = data
        .strip_prefix(crypto::MAGIC)
        .filter(|v| !v.is_empty())
        .ok_or_else(damaged)?;
    let bytes = crypto::protect(sealed, false).map_err(|_| damaged())?;
    let draft: Draft = serde_json::from_slice(&bytes).map_err(|_| damaged())?;
    super::content::validate(&draft.body).map_err(|_| damaged())?;
    Ok(draft)
}

pub(super) fn load(core: &Core) -> Result<Option<Draft>> {
    let Some(dir) = folder(core, false)? else {
        return Ok(None);
    };
    encrypted(&dir)?.as_deref().map(decode).transpose()
}

pub(super) fn save(core: &Core, draft: &Draft) -> Result<()> {
    let dir = folder(core, true)?.ok_or_else(unsafe_path)?;
    let _lock = writer(&dir)?;
    let before = encrypted(&dir)?;
    if let Some(bytes) = &before {
        // 旧密文损坏或密钥不可用时不能覆盖；只有显式清除才允许重新开始。
        decode(bytes)?;
    }
    let raw = serde_json::to_vec(draft)?;
    let sealed = crypto::protect(&raw, true)?;
    if sealed.is_empty() || sealed.len() + crypto::MAGIC.len() > LIMIT as usize {
        return Err(Error::internal("未能安全保存草稿，原文件未被覆盖。"));
    }
    let mut tmp = NamedTempFile::new_in(&dir)?;
    tmp.write_all(crypto::MAGIC)?;
    tmp.write_all(&sealed)?;
    tmp.as_file().sync_all()?;
    if folder(core, false)?.is_none() || before != encrypted(&dir)? {
        return Err(Error::conflict("本机草稿已发生变化，请重新读取后再保存。"));
    }
    tmp.persist(dir.join(DRAFT))
        .map_err(|e| Error::from(e.error))?;
    Ok(())
}

pub(super) fn clear(core: &Core) -> Result<()> {
    let Some(dir) = folder(core, false)? else {
        return Ok(());
    };
    let _lock = writer(&dir)?;
    let path = dir.join(DRAFT);
    if open(&path, false)?.is_some() {
        fs::remove_file(path)?;
    }
    Ok(())
}

fn export_to(dir: &Path, stem: &str, markdown: &str) -> Result<PathBuf> {
    local(dir)?;
    if dir.to_str().is_none() || !directory(dir.parent().ok_or_else(unsafe_path)?, false)? {
        return Err(unsafe_path());
    }
    directory(dir, true)?;
    let mut tmp = NamedTempFile::new_in(dir)?;
    tmp.write_all(markdown.as_bytes())?;
    tmp.as_file().sync_all()?;
    for index in 0..100 {
        let name = if index == 0 {
            format!("{stem}.md")
        } else {
            format!("{stem}-{index}.md")
        };
        let path = dir.join(name);
        // 由系统原子地完成“不覆盖”操作，不能先判断存在再覆盖写入。
        match tmp.persist_noclobber(&path) {
            Ok(_) => return Ok(path),
            Err(e) if e.error.kind() == ErrorKind::AlreadyExists => tmp = e.file,
            Err(e) => return Err(e.error.into()),
        }
    }
    Err(Error::conflict("同名反馈文件过多，请稍后重试。"))
}

pub(super) fn export(core: &Core, markdown: &str) -> Result<PathBuf> {
    let native = crate::configs::files::native_home(core);
    let downloads = if native {
        dirs::download_dir()
    } else {
        Some(core.home.join("Downloads"))
    };
    let stem = format!(
        "Phuket Switch 反馈-{}",
        chrono::Local::now().format("%Y%m%d-%H%M%S")
    );
    if let Some(dir) = downloads
        && let Ok(path) = export_to(&dir, &stem, markdown)
    {
        return Ok(path);
    }
    let docs = if native {
        dirs::document_dir()
    } else {
        Some(core.home.join("Documents"))
    };
    if let Some(dir) = docs
        && let Ok(path) = export_to(&dir, &stem, markdown)
    {
        return Ok(path);
    }
    Err(Error::internal(
        "无法将反馈导出到下载目录或文档目录，请检查目录权限后重试。",
    ))
}

#[cfg(test)]
#[test]
fn export_never_replaces_existing_markdown() {
    let root = tempfile::tempdir().unwrap();
    let dir = root.path().join("Downloads");
    fs::create_dir(&dir).unwrap();
    let first = dir.join("反馈.md");
    fs::write(&first, "已有内容").unwrap();
    let second = export_to(&dir, "反馈", "第一次导出").unwrap();
    let third = export_to(&dir, "反馈", "第二次导出").unwrap();
    assert_eq!(fs::read_to_string(first).unwrap(), "已有内容");
    assert_eq!(fs::read_to_string(second).unwrap(), "第一次导出");
    assert_eq!(fs::read_to_string(third).unwrap(), "第二次导出");
    assert_eq!(fs::read_dir(dir).unwrap().count(), 3);
}

// 独立于草稿的凭条簿。只持久化本地加密数据；未确认时保存上次已预览的脱敏副本，以便手动同码重试。
pub(super) fn receipts<T>(
    core: &Core,
    write: bool,
    update: impl FnOnce(Option<&[u8]>) -> Result<(T, Option<Vec<u8>>)>,
) -> Result<T> {
    const FILE: &str = "receipts.v2.enc";
    const HEADER: &[u8] = b"PhuketSwitch/FeedbackReceipts:2\0";
    const MAX: u64 = 4 * 1024 * 1024;
    let invalid =
        || Error::conflict("无法读取或安全保存加密反馈凭条。请保留原查询码，检查本机安全存储。");
    let Some(dir) = folder(core, write)? else {
        return update(None).map(|(v, _)| v);
    };
    let path = dir.join(FILE);
    let _lock = if write { Some(writer(&dir)?) } else { None };
    let read = || -> Result<Option<Vec<u8>>> {
        let Some(f) = open(&path, false)? else {
            return Ok(None);
        };
        if f.metadata()?.len() > MAX {
            return Err(invalid());
        }
        let mut buf = Vec::new();
        f.take(MAX + 1).read_to_end(&mut buf)?;
        if buf.len() as u64 > MAX {
            return Err(invalid());
        }
        Ok(Some(buf))
    };
    let prev = read()?;
    let raw = prev
        .as_deref()
        .map(|data| {
            crypto::protect(data.strip_prefix(HEADER).ok_or_else(invalid)?, false)
                .map_err(|_| invalid())
        })
        .transpose()?;
    let plain = raw
        .as_deref()
        .map(|v| v.strip_prefix(HEADER).ok_or_else(invalid))
        .transpose()?;
    let (result, next) = update(plain)?;
    if let Some(bytes) = next.filter(|b| write && plain != Some(b.as_slice())) {
        let marked = [HEADER, bytes.as_slice()].concat();
        let cipher = crypto::protect(&marked, true).map_err(|_| invalid())?;
        if cipher.is_empty()
            || (cipher.len() + HEADER.len()) as u64 > MAX
            || crypto::protect(&cipher, false).map_err(|_| invalid())? != marked
        {
            return Err(invalid());
        }
        let mut tmp = NamedTempFile::new_in(&dir)?;
        let data = [HEADER, cipher.as_slice()].concat();
        tmp.write_all(&data)?;
        tmp.as_file().sync_all()?;
        if folder(core, false)?.is_none() || read()? != prev {
            return Err(invalid());
        }
        tmp.persist(path.clone())
            .map_err(|e| Error::from(e.error))?;
        if read()?.as_ref() != Some(&data) {
            return Err(invalid());
        }
    }
    Ok(result)
}
