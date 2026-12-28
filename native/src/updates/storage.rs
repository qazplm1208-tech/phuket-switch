//! 原生更新独立缓存。只写本模块的标准文件，不读取 Electron 缓存，不清理用户目录。
use super::{Issue, Kind, Outcome, feed::FileSpec};
use sha2::{Digest, Sha512};
use std::{
    fs::{File, Metadata, OpenOptions},
    io::{Read, Write},
    path::{Path, PathBuf},
    time::{Duration, Instant},
};
use tokio_util::sync::CancellationToken;

fn linked(m: &Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if m.file_attributes()
            & windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT
            != 0
        {
            return true;
        }
    }
    m.is_symlink()
}
pub(super) fn directory(path: &Path) -> Outcome<()> {
    let m = std::fs::symlink_metadata(path)?;
    if !m.is_dir() || linked(&m) {
        return Err(Issue::storage());
    }
    Ok(())
}
fn folder(parent: &Path, name: &str) -> Outcome<PathBuf> {
    directory(parent)?;
    let path = parent.join(name);
    let mut builder = std::fs::DirBuilder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder.recursive(false);
    if let Err(e) = builder.create(&path)
        && e.kind() != std::io::ErrorKind::AlreadyExists
    {
        return Err(Issue::storage());
    }
    directory(&path)?;
    Ok(path)
}
fn independent(file: &File) -> Outcome<u64> {
    let m = file.metadata()?;
    if linked(&m) || !m.is_file() {
        return Err(Issue::storage());
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if m.nlink() != 1 {
            return Err(Issue::storage());
        }
    }
    #[cfg(windows)]
    {
        use std::os::windows::io::AsRawHandle;
        use windows_sys::Win32::Storage::FileSystem::{
            BY_HANDLE_FILE_INFORMATION, GetFileInformationByHandle,
        };
        let mut info = BY_HANDLE_FILE_INFORMATION::default();
        // 使用已打开的同一个文件句柄检查链接数，不按路径重新查找。
        if unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut info) } == 0
            || info.nNumberOfLinks != 1
        {
            return Err(Issue::storage());
        }
    }
    Ok(m.len())
}
pub(super) fn open(path: &Path, write: bool, create: bool) -> Outcome<File> {
    directory(path.parent().ok_or(Issue::storage())?)?;
    if !create {
        let m = std::fs::symlink_metadata(path)?;
        if !m.is_file() || linked(&m) {
            return Err(Issue::storage());
        }
    }
    let mut opt = OpenOptions::new();
    opt.read(true).write(write).create_new(create);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        use windows_sys::Win32::Storage::FileSystem::{
            FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_READ,
        };
        opt.custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
            .share_mode(FILE_SHARE_READ);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opt.mode(0o600);
        #[cfg(target_os = "macos")]
        opt.custom_flags(0x100);
        #[cfg(target_os = "linux")]
        opt.custom_flags(0x20000);
    }
    let file = opt.open(path)?;
    independent(&file)?;
    Ok(file)
}
pub(super) fn size(path: &Path) -> Outcome<Option<u64>> {
    match std::fs::symlink_metadata(path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(_) => Err(Issue::storage()),
        Ok(_) => independent(&open(path, false, false)?).map(Some),
    }
}
// 状态轮询不新建目录、不占用传输锁，也不跟随缓存中的目录链接。
pub(super) fn staged(data: &Path, spec: &FileSpec) -> Outcome<PathBuf> {
    let root = data.join("native-updates");
    let stage = root.join("verified");
    directory(data)?;
    directory(&root)?;
    directory(&stage)?;
    let path = stage.join(&spec.name);
    match size(&path)? {
        None => Err(Issue::new(Kind::Missing)),
        Some(len) if len != spec.size => Err(Issue::new(Kind::Integrity)),
        _ => Ok(path),
    }
}
pub(super) fn remove(path: &Path) -> Outcome<()> {
    if size(path)?.is_some() {
        std::fs::remove_file(path)?;
    }
    Ok(())
}
pub(super) fn read(path: &Path, max: u64) -> Outcome<Vec<u8>> {
    let mut file = open(path, false, false)?.take(max + 1);
    let mut data = Vec::new();
    file.read_to_end(&mut data)?;
    if data.len() as u64 > max {
        return Err(Issue::storage());
    }
    Ok(data)
}
pub(super) fn write_once(path: &Path, data: &[u8]) -> Outcome<()> {
    let mut file = open(path, true, true)?;
    file.write_all(data)?;
    file.sync_all()?;
    Ok(())
}
pub(super) struct Cache {
    pub stage: PathBuf,
    pub part: PathBuf,
    pub package: PathBuf,
    _lock: File,
}
impl Cache {
    pub fn new(data: &Path, spec: &FileSpec) -> Outcome<Self> {
        if !data.is_absolute()
            || !spec.name.starts_with("Phuket.Switch.Native.")
            || spec.name.contains(['/', '\\', ':'])
        {
            return Err(Issue::storage());
        }
        let root = folder(data, "native-updates")?;
        let lock = root.join("transfer.lock");
        let file = open(&lock, true, size(&lock)?.is_none())?;
        file.try_lock().map_err(|_| Issue::storage())?;
        let stage = folder(&root, "verified")?;
        let resume = folder(&root, "partial")?;
        let part = resume.join(format!("{}.part", hex::encode(spec.digest)));
        let package = stage.join(&spec.name);
        Ok(Self {
            stage,
            part,
            package,
            _lock: file,
        })
    }
    pub fn clean_previous(&self) -> Outcome<()> {
        let root = self.part.parent().ok_or(Issue::storage())?;
        for entry in std::fs::read_dir(root)?.flatten() {
            if entry.path() == self.part {
                continue;
            }
            let name = entry.file_name();
            if name
                .to_str()
                .and_then(|s| s.strip_suffix(".part"))
                .is_some_and(|s| {
                    s.len() == 128
                        && s.bytes()
                            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
                })
            {
                let _ = remove(&entry.path());
            }
        }
        Ok(())
    }
}
pub(super) fn verify(path: &Path, spec: &FileSpec, cancel: &CancellationToken) -> Outcome<File> {
    let mut file = open(path, false, false)?;
    if file.metadata()?.len() != spec.size {
        return Err(Issue::new(Kind::Integrity));
    }
    let mut buffer = vec![0u8; 128 * 1024];
    let mut hash = Sha512::new();
    loop {
        if cancel.is_cancelled() {
            return Err(Issue::cancelled());
        }
        let n = file.read(&mut buffer)?;
        if n == 0 {
            break;
        }
        hash.update(&buffer[..n]);
    }
    if <[u8; 64]>::from(hash.finalize()) != spec.digest {
        return Err(Issue::new(Kind::Integrity));
    }
    Ok(file)
}
pub(super) async fn digest(
    path: &Path,
    spec: &FileSpec,
    cancel: &CancellationToken,
) -> Outcome<()> {
    let file = path.to_owned();
    let spec = spec.clone();
    let token = cancel.clone();
    tokio::task::spawn_blocking(move || verify(&file, &spec, &token).map(drop))
        .await
        .map_err(|_| Issue::storage())?
}

// SQLite 在线备份包括 WAL 中已提交的修改。写完并做完整性检查后才公布，失败不启动安装器。
pub(super) fn backup(data: &Path, version: &str) -> Outcome<PathBuf> {
    if super::feed::stable(version).is_none() {
        return Err(Issue::new(Kind::Backup));
    }
    snapshot(data, version)
}
pub(super) fn migration_snapshot(data: &Path) -> Outcome<PathBuf> {
    snapshot(data, "native-migration")
}
fn snapshot(data: &Path, version: &str) -> Outcome<PathBuf> {
    use rusqlite::{
        Connection, OpenFlags,
        backup::{Backup, StepResult},
    };
    let work = || -> Outcome<PathBuf> {
        directory(data)?;
        let source = data.join("phuket-switch.db");
        // 正在使用的 SQLite 主库本身有读写句柄，不能按只读安装包的独占写入规则打开。
        let meta = std::fs::symlink_metadata(&source)?;
        if linked(&meta) || !meta.is_file() || independent(&File::open(&source)?)? == 0 {
            return Err(Issue::storage());
        }
        let backup = folder(data, "native-update-backups")?;
        let temp = tempfile::Builder::new()
            .prefix("snapshot-")
            .tempfile_in(&backup)?
            .into_temp_path();
        let db = Connection::open_with_flags(&source, OpenFlags::SQLITE_OPEN_READ_ONLY)
            .map_err(|_| Issue::storage())?;
        let mut copy = Connection::open_with_flags(&temp, OpenFlags::SQLITE_OPEN_READ_WRITE)
            .map_err(|_| Issue::storage())?;
        {
            let backup = Backup::new(&db, &mut copy).map_err(|_| Issue::storage())?;
            let start = Instant::now();
            loop {
                match backup.step(1024).map_err(|_| Issue::storage())? {
                    StepResult::Done => break,
                    StepResult::More => {}
                    _ => std::thread::sleep(Duration::from_millis(15)),
                }
                if start.elapsed() > Duration::from_secs(60) {
                    return Err(Issue::storage());
                }
            }
        }
        copy.execute_batch("PRAGMA trusted_schema=OFF; PRAGMA journal_mode=DELETE;")
            .map_err(|_| Issue::storage())?;
        let check: String = copy
            .query_row("PRAGMA quick_check(1)", [], |r| r.get(0))
            .map_err(|_| Issue::storage())?;
        if check != "ok" {
            return Err(Issue::storage());
        }
        drop(copy);
        open(&temp, true, false)?.sync_all()?;
        let output = backup.join(format!("before-{version}-{}.sqlite3", crate::id()));
        temp.persist_noclobber(&output)
            .map_err(|_| Issue::storage())?;
        Ok(output)
    };
    work().map_err(|_| Issue::new(Kind::Backup))
}
