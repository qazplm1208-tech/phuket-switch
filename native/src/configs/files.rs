use super::{APPS, agy, download, live, prompt, recovery, str_field};
use crate::{Core, Error, Result, id, now};
use serde_json::{Value, json};
use std::{
    fs,
    io::{ErrorKind, Read, Write},
    path::{Component, Path, PathBuf},
};

pub(crate) const DESKTOP_ID: &str = "00000000-0000-4000-8000-000000157220";
pub(crate) const CATALOG: &str = "phuket-switch-model-catalog.json";
const MAX_BYTES: u64 = 64 * 1024 * 1024;
const DOWNLOAD_PATHS: &[&str] = &[
    ".gemini/config/plugins/phuket-direct-download/plugin.json",
    ".gemini/config/plugins/phuket-direct-download/rules/AGENTS.md",
    ".gemini/GEMINI.md",
    ".codeium/windsurf/memories/global_rules.md",
    ".config/opencode/AGENTS.md",
    ".cline/rules/phuket-direct-download.md",
];

pub(crate) struct Paths {
    pub codex: PathBuf,
    pub auth: PathBuf,
    pub catalog: PathBuf,
    pub claude: PathBuf,
    pub mcp: PathBuf,
    pub meta: PathBuf,
    pub profile: PathBuf,
    pub gemini: PathBuf,
    pub env: PathBuf,
    pub agy: PathBuf,
    pub credentials: PathBuf,
    pub patch: PathBuf,
    pub codex_prompt: PathBuf,
    pub claude_prompt: PathBuf,
    pub dsh_rules: PathBuf,
}

pub(crate) fn home_path(core: &Core, relative: &str) -> PathBuf {
    core.home
        .join(relative.replace('/', std::path::MAIN_SEPARATOR_STR))
}

pub(crate) fn native_home(core: &Core) -> bool {
    !cfg!(test)
        && std::env::var_os("PHUKET_SWITCH_USER_HOME").is_none()
        && dirs::home_dir().as_deref() == Some(core.home.as_path())
}

fn desktop_root(core: &Core) -> PathBuf {
    #[cfg(windows)]
    {
        if native_home(core)
            && let Some(dir) = dirs::data_local_dir().filter(|p| p.is_absolute())
        {
            return dir;
        }
        home_path(core, "AppData/Local")
    }
    #[cfg(target_os = "macos")]
    {
        home_path(core, "Library/Application Support")
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        home_path(core, ".config")
    }
}

impl Paths {
    pub fn new(core: &Core) -> Self {
        let at = |path| home_path(core, path);
        let desktop = desktop_root(core).join("Claude-3p").join("configLibrary");
        Self {
            codex: at(".codex/config.toml"),
            auth: at(".codex/auth.json"),
            catalog: at(".codex").join(CATALOG),
            claude: at(".claude/settings.json"),
            mcp: at(".claude.json"),
            meta: desktop.join("_meta.json"),
            profile: desktop.join(format!("{DESKTOP_ID}.json")),
            gemini: at(".gemini/settings.json"),
            env: at(".gemini/.env"),
            agy: at(".gemini/antigravity-cli/settings.json"),
            credentials: at(".dsh/.credentials.yaml"),
            patch: at(".dsh/profiles/desktop/cordis.patch.yml"),
            codex_prompt: at(".codex/AGENTS.md"),
            claude_prompt: at(".claude/CLAUDE.md"),
            dsh_rules: at(".dsh/AGENTS.md"),
        }
    }
    fn managed(&self, core: &Core, file: &Path) -> bool {
        [
            &self.codex,
            &self.auth,
            &self.catalog,
            &self.claude,
            &self.mcp,
            &self.meta,
            &self.profile,
            &self.gemini,
            &self.env,
            &self.agy,
            &self.credentials,
            &self.patch,
            &self.codex_prompt,
            &self.claude_prompt,
            &self.dsh_rules,
        ]
        .into_iter()
        .any(|p| file == p)
            || file == download::launcher(core)
            || DOWNLOAD_PATHS.iter().any(|p| home_path(core, p) == file)
    }
}

fn unsafe_path() -> Error {
    Error::conflict("配置路径不受管理，或含有链接、重解析点和受保护目录。")
}

// 从可信根向下检查。临时主目录之上可能是系统链接，不允许目标或其父目录是链接。
pub(super) fn check_path(core: &Core, path: &Path) -> Result<()> {
    if !path.is_absolute()
        || path.components().any(|part| {
            matches!(part, Component::ParentDir)
                || part.as_os_str().eq_ignore_ascii_case(".cc-switch")
        })
    {
        return Err(unsafe_path());
    }
    let root: &Path = if path.starts_with(&core.home) {
        &core.home
    } else if path.starts_with(&core.data) {
        &core.data
    } else if cfg!(windows)
        && path.starts_with(desktop_root(core).join("Claude-3p").join("configLibrary"))
    {
        path.ancestors().last().ok_or_else(unsafe_path)?
    } else {
        return Err(unsafe_path());
    };
    let mut parts = vec![root];
    parts.extend(
        path.ancestors()
            .take_while(|p| *p != root)
            .collect::<Vec<_>>()
            .into_iter()
            .rev(),
    );
    for part in parts {
        let info = match fs::symlink_metadata(part) {
            Err(err) if err.kind() == ErrorKind::NotFound => break,
            Err(err) => return Err(err.into()),
            Ok(info) => info,
        };
        if info.is_symlink()
            || (part != path && !info.is_dir())
            || (!info.is_file() && !info.is_dir())
        {
            return Err(unsafe_path());
        }
        #[cfg(windows)]
        {
            use std::os::windows::fs::MetadataExt;
            if info.file_attributes() & 0x400 != 0 {
                return Err(unsafe_path());
            }
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            if info.is_file() && info.nlink() > 1 {
                return Err(unsafe_path());
            }
        }
        if part == root
            && fs::canonicalize(part)?
                .components()
                .any(|c| c.as_os_str().eq_ignore_ascii_case(".cc-switch"))
        {
            return Err(unsafe_path());
        }
    }
    Ok(())
}

pub(crate) fn exists(core: &Core, path: &Path) -> bool {
    check_path(core, path).is_ok() && path.exists()
}

fn read_bytes(core: &Core, file: &Path) -> Result<Option<Vec<u8>>> {
    check_path(core, file)?;
    let input = match fs::File::open(file) {
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e.into()),
        Ok(input) => input,
    };
    read_open_file(file, &input).map(Some)
}

fn read_open_file(file: &Path, input: &fs::File) -> Result<Vec<u8>> {
    let info = input.metadata()?;
    if !info.is_file() {
        return Err(unsafe_path());
    }
    #[cfg(windows)]
    {
        use std::os::windows::io::AsRawHandle;
        use windows_sys::Win32::Storage::FileSystem::{
            BY_HANDLE_FILE_INFORMATION, GetFileInformationByHandle,
        };
        let mut details = BY_HANDLE_FILE_INFORMATION::default();
        // 文件句柄在查询期间仍属于 input，系统只写入固定长度的元数据。
        if unsafe { GetFileInformationByHandle(input.as_raw_handle(), &mut details) } == 0
            || details.nNumberOfLinks > 1
        {
            return Err(unsafe_path());
        }
    }
    let limit = if file
        .file_name()
        .is_some_and(|name| name == download::LAUNCHER)
    {
        download::LAUNCHER_LIMIT
    } else if matches!(
        file.extension().and_then(|s| s.to_str()),
        Some("yaml" | "yml")
    ) {
        16 * 1024 * 1024
    } else {
        MAX_BYTES
    };
    if info.len() > limit {
        return Err(Error::conflict("配置文件过大，未修改。"));
    }
    let mut data = Vec::with_capacity(info.len() as usize);
    input.take(limit + 1).read_to_end(&mut data)?;
    if data.len() as u64 > limit {
        return Err(Error::conflict("配置文件过大，未修改。"));
    }
    Ok(data)
}

fn utf8(data: &[u8]) -> Result<&str> {
    std::str::from_utf8(data).map_err(|_| Error::conflict("配置文件不是有效的 UTF-8，未修改。"))
}

pub(crate) fn text(core: &Core, file: &Path) -> Result<Option<String>> {
    read_bytes(core, file)?
        .map(|bytes| {
            String::from_utf8(bytes)
                .map_err(|_| Error::conflict("配置文件不是有效的 UTF-8，未修改。"))
        })
        .transpose()
}

pub(crate) fn managed_text(core: &Core, file: &Path) -> Result<Option<String>> {
    if !Paths::new(core).managed(core, file) {
        return Err(unsafe_path());
    }
    text(core, file)
}

pub(crate) fn managed_bytes(core: &Core, file: &Path) -> Result<Option<Vec<u8>>> {
    if !Paths::new(core).managed(core, file) {
        return Err(unsafe_path());
    }
    read_bytes(core, file)
}

pub(crate) fn parse_json(text: Option<&str>) -> Result<Value> {
    let Some(raw) = text else {
        return Ok(json!({}));
    };
    serde_json::from_str::<Value>(raw.strip_prefix('\u{feff}').unwrap_or(raw))
        .ok()
        .filter(Value::is_object)
        .ok_or_else(|| Error::conflict("JSON 配置格式无效，未修改。"))
}

pub(crate) fn json_text(doc: &Value) -> Result<String> {
    let mut result = serde_json::to_string_pretty(doc)?;
    result.push('\n');
    Ok(result)
}

fn create_dir(core: &Core, dir: &Path, recursive: bool) -> Result<()> {
    check_path(core, dir)?;
    let mut builder = fs::DirBuilder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder.recursive(recursive).create(dir)?;
    check_path(core, dir)
}

fn save_new(core: &Core, file: &Path, content: &[u8]) -> Result<()> {
    check_path(core, file)?;
    let mut opts = fs::OpenOptions::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let mut output = opts.create_new(true).write(true).open(file)?;
    output.write_all(content)?;
    output.sync_all()?;
    Ok(())
}

fn changed() -> Error {
    Error::conflict("配置刚刚发生变化，请刷新后重试。")
}

fn replace(core: &Core, file: &Path, expected: Option<&[u8]>, next: Option<&[u8]>) -> Result<()> {
    let dir = file.parent().ok_or_else(unsafe_path)?;
    if let Some(bytes) = next {
        create_dir(core, dir, true)?;
        let mut tmp = tempfile::Builder::new()
            .prefix(".phuket-tmp-")
            .tempfile_in(dir)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = if file
                .file_name()
                .is_some_and(|name| name == download::LAUNCHER)
            {
                0o700
            } else {
                0o600
            };
            tmp.as_file()
                .set_permissions(fs::Permissions::from_mode(mode))?;
        }
        tmp.write_all(bytes)?;
        tmp.as_file().sync_all()?;
        if read_bytes(core, file)?.as_deref() != expected {
            return Err(changed());
        }
        if expected.is_some() {
            tmp.persist(file).map_err(|err| err.error)?;
        } else {
            tmp.persist_noclobber(file).map_err(|err| err.error)?;
        }
    } else {
        if read_bytes(core, file)?.as_deref() != expected {
            return Err(changed());
        }
        if expected.is_some() {
            fs::remove_file(file)?;
        }
    }
    Ok(())
}

// 只有正常退出时数据库仍被其他程序锁定，才使用这个受保护的暂存文件。
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum PendingSlot {
    Main,
    Second,
    Third,
}
impl PendingSlot {
    fn name(self) -> &'static str {
        match self {
            Self::Main => "native-pending-logs.jsonl",
            Self::Second => "native-pending-logs-2.batch",
            Self::Third => "native-pending-logs-3.batch",
        }
    }
}

// 每个位置只允许一个发布中的临时文件。占用、崩溃遗留或异物均不接管，不扫描目录。
pub(crate) fn publish_pending(
    core: &Core,
    slot: PendingSlot,
    bytes: &[u8],
    allowed: impl FnOnce() -> Result<bool>,
) -> Result<bool> {
    if bytes.len() as u64 > MAX_BYTES {
        return Err(Error::conflict("本批暂存超过文件大小限制，未写入。"));
    }
    let path = core.data.join(slot.name());
    check_path(core, &path)?;
    match fs::symlink_metadata(&path) {
        Ok(_) => return Ok(false),
        Err(e) if e.kind() == ErrorKind::NotFound => {}
        Err(e) => return Err(e.into()),
    }
    let temp = format!(".{}.part", slot.name());
    check_path(core, &core.data.join(&temp))?;
    let mut output = tempfile::Builder::new()
        .prefix(&temp)
        .rand_bytes(0)
        .tempfile_in(&core.data)?;
    output.write_all(bytes)?;
    output.as_file().sync_all()?;
    check_path(core, &path)?;
    #[cfg(test)]
    crate::db::clear_tests::cut("日志暂存即将发布");
    if !allowed()? {
        return Ok(false);
    }
    match output.persist_noclobber(path) {
        Ok(_) => Ok(true),
        Err(e) if e.error.kind() == ErrorKind::AlreadyExists => Ok(false),
        Err(e) => Err(e.error.into()),
    }
}

// 快照不持有文件锁。等数据库写锁时允许其他实例正常关闭，提交前再按同一打开的文件核验。
pub(crate) struct PendingSnapshot {
    slot: PendingSlot,
    pub bytes: Vec<u8>,
    pub stamp: [u8; 32],
}

fn pending_stamp(file: &fs::File, bytes: &[u8]) -> Result<[u8; 32]> {
    use sha2::{Digest, Sha256};
    let mut hash = Sha256::new();
    #[cfg(windows)]
    {
        use std::os::windows::io::AsRawHandle;
        use windows_sys::Win32::Storage::FileSystem::{
            BY_HANDLE_FILE_INFORMATION, FILE_ATTRIBUTE_REPARSE_POINT, GetFileInformationByHandle,
        };
        let mut info = BY_HANDLE_FILE_INFORMATION::default();
        // 句柄和输出结构在本次同步查询期间有效，不接收链接文件。
        if unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut info) } == 0
            || info.nNumberOfLinks != 1
            || info.dwFileAttributes & FILE_ATTRIBUTE_REPARSE_POINT != 0
        {
            return Err(unsafe_path());
        }
        for part in [
            info.dwVolumeSerialNumber,
            info.nFileIndexHigh,
            info.nFileIndexLow,
            info.ftCreationTime.dwHighDateTime,
            info.ftCreationTime.dwLowDateTime,
        ] {
            hash.update(part.to_le_bytes());
        }
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let info = file.metadata()?;
        if !info.is_file() || info.nlink() != 1 {
            return Err(unsafe_path());
        }
        hash.update(info.dev().to_le_bytes());
        hash.update(info.ino().to_le_bytes());
        if let Ok(time) = info.created()
            && let Ok(age) = time.duration_since(std::time::UNIX_EPOCH)
        {
            hash.update(age.as_nanos().to_le_bytes());
        }
    }
    Ok(hash.chain_update(bytes).finalize().into())
}

fn open_pending(path: &Path) -> std::io::Result<fs::File> {
    let mut opts = fs::OpenOptions::new();
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        opts.custom_flags(windows_sys::Win32::Storage::FileSystem::FILE_FLAG_OPEN_REPARSE_POINT);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    opts.read(true).open(path)
}

pub(crate) fn pending_snapshot(core: &Core) -> Result<Option<PendingSnapshot>> {
    pending_at(core, PendingSlot::Main)
}
pub(crate) fn pending_at(core: &Core, slot: PendingSlot) -> Result<Option<PendingSnapshot>> {
    let path = core.data.join(slot.name());
    check_path(core, &path)?;
    let file = match open_pending(&path) {
        Ok(file) => file,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e.into()),
    };
    let bytes = read_open_file(&path, &file)?;
    let stamp = pending_stamp(&file, &bytes)?;
    Ok(Some(PendingSnapshot { slot, bytes, stamp }))
}

// 固定只处理本程序的暂存文件。Windows 保持同一文件句柄直到数据库给出提交结果，
// 提交被拒绝时撤销删除标记，保留原件、权限和文件身份，无需把日志另存一份。
#[cfg(windows)]
fn mark_pending(file: &fs::File, delete: bool) -> std::io::Result<()> {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_DISPOSITION_INFO, FileDispositionInfo, SetFileInformationByHandle,
    };
    let info = FILE_DISPOSITION_INFO { DeleteFile: delete };
    // 句柄由 file 持有，结构体在同步调用期间有效，传入的是该结构体的实际字节数。
    if unsafe {
        SetFileInformationByHandle(
            file.as_raw_handle(),
            FileDispositionInfo,
            std::ptr::from_ref(&info).cast(),
            std::mem::size_of_val(&info) as u32,
        )
    } == 0
    {
        return Err(std::io::Error::last_os_error());
    }
    Ok(())
}

// 接受原始提交错误，先撤销删除，再进行错误转换、脱敏和提示格式化。
#[cfg(test)]
pub(crate) fn clear_pending_logs<E: Into<Error>>(
    core: &Core,
    before: Option<&[u8]>,
    commit: impl FnOnce() -> std::result::Result<(), E>,
) -> Result<()> {
    clear_pending_checked(core, PendingSlot::Main, before, None, commit, |_| Ok(()))
}

pub(crate) fn clear_pending_snapshot<E: Into<Error>>(
    core: &Core,
    before: Option<&PendingSnapshot>,
    commit: impl FnOnce() -> std::result::Result<(), E>,
    restored: impl FnOnce([u8; 32]) -> Result<()>,
) -> Result<()> {
    clear_pending_checked(
        core,
        before.map_or(PendingSlot::Main, |f| f.slot),
        before.map(|f| f.bytes.as_slice()),
        before.map(|f| f.stamp),
        commit,
        restored,
    )
}

fn clear_pending_checked<E: Into<Error>>(
    core: &Core,
    slot: PendingSlot,
    before: Option<&[u8]>,
    stamp: Option<[u8; 32]>,
    commit: impl FnOnce() -> std::result::Result<(), E>,
    restored: impl FnOnce([u8; 32]) -> Result<()>,
) -> Result<()> {
    let Some(bytes) = before else {
        // 等待写锁时新出现的文件不属于本轮清空。
        if pending_at(core, slot)?.is_some() {
            return Err(changed());
        }
        return commit().map_err(Into::into);
    };

    #[cfg(windows)]
    let file = {
        use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
        use windows_sys::Win32::Storage::FileSystem::{
            DELETE, FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_OPEN_REPARSE_POINT, FILE_GENERIC_READ,
        };
        let path = core.data.join(slot.name());
        check_path(core, &path)?;
        let file = fs::OpenOptions::new()
            .read(true)
            .access_mode(FILE_GENERIC_READ | DELETE)
            .share_mode(0)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
            .open(&path)
            .map_err(|e| {
                if e.kind() == ErrorKind::NotFound {
                    changed()
                } else {
                    e.into()
                }
            })?;
        if file.metadata()?.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return Err(unsafe_path());
        }
        if read_open_file(&path, &file)? != bytes
            || stamp.is_some() && Some(pending_stamp(&file, bytes)?) != stamp
        {
            return Err(changed());
        }
        mark_pending(&file, true)?;
        file
    };
    #[cfg(unix)]
    let original = {
        use std::os::unix::fs::MetadataExt;
        let path = core.data.join(slot.name());
        check_path(core, &path)?;
        let file = open_pending(&path)?;
        if read_open_file(&path, &file)? != bytes
            || stamp.is_some() && Some(pending_stamp(&file, bytes)?) != stamp
        {
            return Err(changed());
        }
        let opened = file.metadata()?;
        let named = fs::symlink_metadata(&path)?;
        if (opened.dev(), opened.ino(), 1) != (named.dev(), named.ino(), named.nlink()) {
            return Err(changed());
        }
        fs::remove_file(path)?;
        file
    };
    #[cfg(test)]
    crate::db::clear_tests::cut("已标记");

    let Err(error) = commit() else {
        #[cfg(test)]
        crate::db::clear_tests::cut("清空已提交");
        return Ok(());
    };
    #[cfg(test)]
    crate::db::clear_tests::cut("提交被拒");
    #[cfg(windows)]
    {
        let _ = restored;
        if mark_pending(&file, false).is_ok() {
            #[cfg(test)]
            crate::db::clear_tests::cut("已撤销");
            drop(file);
            return Err(error.into());
        }
        drop(file);
        // 不能用继承目录权限的新文件冒充原件。合格记录仍由尚未提交清空的数据库保护。
        Err(Error::conflict(
            "未能撤销暂存日志的删除标记，未重建权限不同的文件。请重新打开并核查日志。",
        ))
    }
    // 非 Windows 或撤销标记也失败时，只能在原位置仍为空时复原，绝不替换新文件或异物。
    #[cfg(not(windows))]
    {
        let path = core.data.join(slot.name());
        let restore = || -> Result<()> {
            check_path(core, &path)?;
            if path.try_exists()? {
                return Err(changed());
            }
            let mut tmp = tempfile::Builder::new()
                .prefix(".phuket-tmp-")
                .tempfile_in(&core.data)?;
            tmp.write_all(bytes)?;
            #[cfg(target_os = "macos")]
            {
                use std::os::fd::AsRawFd;
                // 两个描述符由本作用域持有。仅复制原文件的权限、归属和访问控制，不按目录默认值放宽。
                if unsafe {
                    libc::fcopyfile(
                        original.as_raw_fd(),
                        tmp.as_file().as_raw_fd(),
                        std::ptr::null_mut(),
                        libc::COPYFILE_SECURITY,
                    )
                } != 0
                {
                    return Err(std::io::Error::last_os_error().into());
                }
            }
            #[cfg(all(unix, not(target_os = "macos")))]
            tmp.as_file()
                .set_permissions(original.metadata()?.permissions())?;
            tmp.as_file().sync_all()?;
            if stamp.is_some() {
                // 先在同库重绑，再以不覆盖方式发布；中间退出时原路径仍空，可从隔离表恢复。
                restored(pending_stamp(tmp.as_file(), bytes)?)?;
            }
            tmp.persist_noclobber(&path).map_err(|e| e.error)?;
            #[cfg(test)]
            crate::db::clear_tests::cut("已撤销");
            Ok(())
        };
        restore().map_err(|_| {
            Error::conflict(
                "数据库未能提交清空，暂存日志也未能还原。未覆盖其他文件，请核对数据目录。",
            )
        })?;
        Err(error.into())
    }
}

pub(crate) struct Entry {
    pub file: PathBuf,
    pub before: Option<Vec<u8>>,
    // 外层 None 表示只读依赖（例如交互登录）；内层 None 表示还原时删除文件。
    pub next: Option<Option<Vec<u8>>>,
}

impl Entry {
    pub(crate) fn differs(&self) -> bool {
        self.next.as_ref().is_some_and(|v| v != &self.before)
    }

    pub fn before_text(&self) -> Result<Option<&str>> {
        self.before.as_deref().map(utf8).transpose()
    }
    pub fn after_text(&self) -> Result<Option<&str>> {
        self.next
            .as_ref()
            .and_then(|v| v.as_deref())
            .map(utf8)
            .transpose()
    }
}

#[derive(Default)]
pub(crate) struct Plan {
    pub entries: Vec<Entry>,
    pub agy: Option<Value>,
    pub download: Option<Value>,
    pub state: Vec<(&'static str, Value)>,
    pub toggle: Option<(String, Option<String>)>,
    // None 不改变当前成员；空数组明确清除。首次接管不能复活旧的聚合组。
    pub members: Option<Vec<String>>,
    pub claude_menu: Option<Value>,
    pub claude_discovery: Option<Value>,
    // 一次刷新可同时影响多个客户端。每端仅记录聚合临时覆盖的模型字段。
    pub model_defaults: std::collections::BTreeMap<String, Value>,
    pub expected: Option<std::sync::Arc<Vec<Value>>>,
    pub restored: Option<String>,
    pub snapshot_together: bool,
    pub restored_provider: Option<crate::db::RestoredProvider>,
    pub prompts: Vec<crate::db::PromptSelection>,
    pub warnings: Vec<&'static str>,
    #[cfg(test)]
    pub fail_at: Option<usize>,
}

#[derive(Default)]
pub(crate) struct Policy {
    pub force: bool,
    pub skip_auth: bool,
    pub skip_backup: bool,
}

impl Plan {
    pub fn stage(&mut self, core: &Core, file: &Path, content: Option<Vec<u8>>) -> Result<()> {
        if !Paths::new(core).managed(core, file) {
            return Err(unsafe_path());
        }
        let entry = self.entry(core, file)?;
        if entry.next.is_some() {
            return Err(Error::bad("配置文件重复。"));
        }
        entry.next = Some(content);
        Ok(())
    }
    fn entry(&mut self, core: &Core, file: &Path) -> Result<&mut Entry> {
        if let Some(pos) = self.entries.iter().position(|e| e.file == file) {
            return Ok(&mut self.entries[pos]);
        }
        self.entries.push(Entry {
            file: file.to_owned(),
            before: read_bytes(core, file)?,
            next: None,
        });
        Ok(self.entries.last_mut().unwrap())
    }
    // 预检使用还原后的完整视图：快照中的目标值加上本次不会覆盖的原文件。
    // 同时把后者纳入提交时的并发变更校验。
    pub(super) fn projected(&mut self, core: &Core, file: &Path) -> Result<Option<&str>> {
        let e = self.entry(core, file)?;
        if e.next.is_some() {
            e.after_text()
        } else {
            e.before_text()
        }
    }
    pub fn read(&mut self, core: &Core, file: &Path) -> Result<Option<&str>> {
        self.entry(core, file)?.before_text()
    }
    pub fn json(&mut self, core: &Core, file: &Path) -> Result<Value> {
        parse_json(self.read(core, file)?)
    }
    pub fn put(&mut self, core: &Core, file: &Path, content: String) -> Result<()> {
        self.entry(core, file)?.next = Some(Some(content.into_bytes()));
        Ok(())
    }
    pub fn put_json(&mut self, core: &Core, file: &Path, value: &Value) -> Result<()> {
        self.put(core, file, json_text(value)?)
    }
    pub fn targets(&self) -> impl Iterator<Item = &Entry> {
        self.entries.iter().filter(|e| e.next.is_some())
    }
    pub fn commit(mut self, core: &Core, app: &str, reason: &str, policy: Policy) -> Result<Value> {
        let paths = Paths::new(core);
        if !APPS.contains(&crate::canonical(app)) {
            return Err(Error::bad("不支持的客户端。"));
        }
        for e in &mut self.entries {
            if let Some(next) = &mut e.next {
                if !paths.managed(core, &e.file) {
                    return Err(unsafe_path());
                }
                download::guard(core, &e.file, e.before.as_deref(), next.as_deref())?;
                if e.file == paths.auth
                    && !policy.skip_auth
                    && let Some(bytes) = e.before.as_ref()
                    && let Ok(doc) = parse_json(Some(utf8(bytes)?))
                    && super::official::interactive(&doc)
                {
                    return Err(Error::conflict(
                        "当前 Codex 登录必须通过账号模块切换，不会覆盖或备份登录凭据。",
                    ));
                }
                if let Some(bytes) = next {
                    prompt::sanitize(core, &paths, &e.file, bytes)?;
                    if bytes.len() as u64 > MAX_BYTES {
                        return Err(Error::conflict("配置文件过大，未修改。"));
                    }
                }
            }
            if read_bytes(core, &e.file)? != e.before {
                return Err(changed());
            }
        }
        let mut warnings = std::mem::take(&mut self.warnings);
        let previous_agy = if let Some(target) = &self.agy {
            warnings.push(agy::note());
            self.state
                .push(("antigravityModelBindings", target["bindings"].clone()));
            let mut prev = json!({"bindings":core.db.get("antigravityModelBindings")?});
            if let Some(env) = agy::read(core)? {
                prev["env"] = env;
            }
            Some(prev)
        } else {
            None
        };
        let env_changed =
            self.agy
                .as_ref()
                .zip(previous_agy.as_ref())
                .is_some_and(|(next, old)| {
                    old["env"].is_object() && next["env"].is_object() && old["env"] != next["env"]
                });
        let previous_download = if let Some(download) = &self.download {
            let current = core.db.get("directDownload")?;
            self.state.push(("directDownload", download.clone()));
            Some(json!({"config":current}))
        } else {
            None
        };
        let download_changed = self
            .download
            .as_ref()
            .zip(previous_download.as_ref())
            .is_some_and(|(next, old)| next != &old["config"]);
        // 仅在有实际变更时连同本次写入计划中的关联文件一起快照。否则先切换同密钥
        // 的 A→B，再切换不同密钥的 C 后恢复 A，可能把 A 的地址与 C 的认证文件拼在一起。
        let whole = self.snapshot_together && self.targets().any(Entry::differs);
        let originals: Vec<_> = self
            .targets()
            .filter(|e| e.differs() || whole || policy.force || env_changed)
            .collect();
        let applied = !originals.is_empty() || env_changed || download_changed;
        let saved: Vec<_> = originals
            .into_iter()
            .filter(|e| !policy.skip_auth || e.file != paths.auth)
            .collect();
        let backup = if (policy.force || !policy.skip_backup)
            && (!saved.is_empty() || env_changed || download_changed)
        {
            Some(snapshot(
                core,
                app,
                reason,
                &saved,
                previous_agy.as_ref(),
                previous_download.as_ref(),
            )?)
        } else {
            None
        };
        let mut written: Vec<usize> = Vec::new();
        let mut writing_env = false;
        let commit = (|| -> Result<()> {
            for (index, entry) in self.entries.iter().enumerate() {
                if entry.differs() {
                    #[cfg(test)]
                    if self.fail_at == Some(written.len()) {
                        return Err(Error::internal("模拟写入失败。"));
                    }
                    replace(
                        core,
                        &entry.file,
                        entry.before.as_deref(),
                        entry.next.as_ref().unwrap().as_deref(),
                    )?;
                    written.push(index);
                } else if read_bytes(core, &entry.file)? != entry.before {
                    return Err(changed());
                }
            }
            if env_changed {
                writing_env = true;
                agy::write(core, &self.agy.as_ref().unwrap()["env"])?;
            }
            if self.toggle.is_some()
                || self.restored.is_some()
                || self.members.is_some()
                || self.claude_menu.is_some()
                || self.claude_discovery.is_some()
                || !self.model_defaults.is_empty()
            {
                let mut flags = core.db.get("proxyTakeover")?;
                let mut originals = core.db.get("proxyOriginalConfigs")?;
                if !flags.is_object() || !originals.is_object() {
                    return Err(Error::conflict("接管状态无效。"));
                }
                if let Some(id) = self.restored.as_deref() {
                    live::reconcile(core, &self, id, &mut flags, &mut originals)?;
                }
                if let Some((client, provider)) = &self.toggle {
                    flags[client] = json!(provider.is_some());
                    if let Some(provider) = provider {
                        originals[client] = json!({"providerId":provider,"backupId":backup});
                    } else {
                        originals.as_object_mut().unwrap().remove(client);
                    }
                }
                if self.toggle.is_some() || self.members.is_some() {
                    let client = crate::canonical(app);
                    let mut groups = core.db.get("connectionAggregates")?;
                    let group = groups
                        .as_object_mut()
                        .ok_or_else(|| Error::conflict("聚合状态无效。"))?;
                    if flags[client] == true
                        && let Some(ids) = self.members.as_ref().filter(|v| !v.is_empty())
                    {
                        group.insert(client.to_owned(), json!(ids));
                    } else {
                        group.remove(client);
                    }
                    self.state.push(("connectionAggregates", groups));
                }
                let update_menu = self.claude_menu.is_some()
                    || self.claude_discovery.is_some()
                    || (app == "claude" && self.members.is_some());
                if update_menu
                    && let Some(entry) = originals.get_mut("claude").and_then(Value::as_object_mut)
                {
                    if let Some(saved) = self.claude_discovery.take() {
                        entry.insert("aggregateDiscovery".to_owned(), saved);
                    } else if self.members.is_some() {
                        entry.remove("aggregateDiscovery");
                    }
                    if let Some(menu) = self.claude_menu.take() {
                        entry.insert("aggregateMenu".to_owned(), menu);
                    } else if self.members.is_some() {
                        entry.remove("aggregateMenu");
                    }
                }
                if self.members.is_some()
                    && let Some(entry) = originals
                        .get_mut(crate::canonical(app))
                        .and_then(Value::as_object_mut)
                {
                    entry.remove("aggregateDefaults");
                }
                for (client, saved) in &self.model_defaults {
                    if let Some(entry) = originals.get_mut(client).and_then(Value::as_object_mut) {
                        entry.insert("aggregateDefaults".to_owned(), saved.clone());
                    }
                }
                if self.toggle.is_some()
                    || self.restored.is_some()
                    || update_menu
                    || self.members.is_some()
                    || !self.model_defaults.is_empty()
                {
                    self.state.push(("proxyOriginalConfigs", originals));
                    self.state.push(("proxyTakeover", flags));
                }
            }
            if let Some(expected) = &self.expected
                && *core.db.snapshot()? != **expected
            {
                return Err(Error::conflict("供应商已变化，请刷新后重新确认。"));
            }
            if !self.state.is_empty()
                || self.restored_provider.is_some()
                || !self.prompts.is_empty()
            {
                let items: Vec<_> = self.state.iter().map(|(k, v)| (*k, v)).collect();
                core.db
                    .commit_config(&items, self.restored_provider.as_ref(), &self.prompts)?;
            }
            Ok(())
        })();
        if let Err(err) = commit {
            let mut failed = false;
            for index in written.into_iter().rev() {
                let e = &self.entries[index];
                failed |= replace(
                    core,
                    &e.file,
                    e.next.as_ref().unwrap().as_deref(),
                    e.before.as_deref(),
                )
                .is_err();
            }
            if writing_env {
                failed |= agy::write(core, &previous_agy.as_ref().unwrap()["env"]).is_err();
            }
            if failed {
                return Err(Error::conflict(
                    "写入失败，部分配置已被外部修改或无法回滚，请核对配置和备份。",
                ));
            }
            return Err(err);
        }
        let changed_paths: Vec<_> = written.iter().map(|&i| &self.entries[i].file).collect();
        let mut result = json!({"applied":applied,"backupId":backup,"changedPaths":changed_paths});
        if !warnings.is_empty() {
            result["warnings"] = json!(warnings);
        }
        Ok(result)
    }
}

fn snapshot(
    core: &Core,
    app: &str,
    reason: &str,
    entries: &[&Entry],
    agy: Option<&Value>,
    download: Option<&Value>,
) -> Result<String> {
    let created = now();
    let uid = format!("{}-{}", created.replace([':', '.'], "-"), id());
    let root = core.data.join("backups");
    let dir = root.join(&uid);
    create_dir(core, &root, true)?;
    create_dir(core, &dir, false)?;
    let paths = Paths::new(core);
    let result = (|| -> Result<()> {
        let mut manifest = Vec::new();
        for (index, entry) in entries.iter().enumerate() {
            if let Some(bytes) = &entry.before {
                let file = dir.join(format!("{index}.original"));
                if entry
                    .file
                    .extension()
                    .is_some_and(|s| s.eq_ignore_ascii_case("md"))
                {
                    let mut clean = bytes.clone();
                    prompt::sanitize(core, &paths, &entry.file, &mut clean)?;
                    save_new(core, &file, &clean)?;
                } else {
                    save_new(core, &file, bytes)?;
                }
            }
            manifest.push(json!({"path":entry.file,"existed":entry.before.is_some()}));
        }
        let route = recovery::snapshot(core, app, &paths, entries)?;
        for (name, value) in [
            ("workbench.json", route.as_ref()),
            ("antigravity.json", agy),
            ("direct-download.json", download),
        ] {
            if let Some(value) = value {
                save_new(core, &dir.join(name), json_text(value)?.as_bytes())?;
            }
        }
        save_new(
            core,
            &dir.join("manifest.json"),
            json_text(&json!(manifest))?.as_bytes(),
        )?;
        core.db.add_backup(
            &json!({"id":uid,"appType":app,"createdAt":created,"reason":reason,
            "files":entries.iter().map(|e| &e.file).collect::<Vec<_>>() }),
        )?;
        Ok(())
    })();
    if let Err(err) = result {
        if check_path(core, &dir).is_ok() {
            let _ = fs::remove_dir_all(&dir);
        }
        return Err(err);
    }
    Ok(uid)
}

pub(crate) fn valid_id(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 240
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
        && !super::matches_re!(r"(?i)^(?:_meta|con|prn|aux|nul|com[1-9]|lpt[1-9])$", s)
}

fn bad_backup() -> Error {
    Error::conflict("备份目录、清单或内容不完整，未还原。")
}

pub(crate) fn backup_plan(core: &Core, uid: &str) -> Result<(String, Plan)> {
    if !valid_id(uid) {
        return Err(Error::bad("无效的备份编号。"));
    }
    let entry = core
        .db
        .backups(Some(uid))?
        .into_iter()
        .next()
        .ok_or_else(|| Error::missing("没有找到该备份。"))?;
    let app = str_field(&entry, "appType");
    if entry["id"] != uid || !APPS.contains(&crate::canonical(app)) {
        return Err(bad_backup());
    }
    let dir = core.data.join("backups").join(uid);
    let files = entry["files"].as_array().ok_or_else(bad_backup)?;
    let manifest: Vec<Value> = serde_json::from_slice(
        &read_bytes(core, &dir.join("manifest.json"))?.ok_or_else(bad_backup)?,
    )
    .map_err(|_| bad_backup())?;
    if manifest.len() != files.len() {
        return Err(bad_backup());
    }
    let paths = Paths::new(core);
    let mut plan = Plan {
        restored: Some(uid.to_owned()),
        ..Plan::default()
    };
    let mut skipped_legacy = false;
    for (index, item) in manifest.iter().enumerate() {
        let path = Path::new(item["path"].as_str().ok_or_else(bad_backup)?);
        let existed = item["existed"].as_bool().ok_or_else(bad_backup)?;
        if item["path"] != files[index] {
            return Err(bad_backup());
        }
        if download::legacy_file(core, path) {
            skipped_legacy = true;
            continue;
        }
        if !paths.managed(core, path) || plan.entries.iter().any(|e| e.file == path) {
            return Err(bad_backup());
        }
        let value = if existed {
            Some(read_bytes(core, &dir.join(format!("{index}.original")))?.ok_or_else(bad_backup)?)
        } else {
            None
        };
        let field = plan.entry(core, path)?;
        if path == paths.auth
            && (super::official::interactive(&parse_json(field.before_text()?)?)
                || super::official::interactive(&parse_json(
                    value.as_deref().map(utf8).transpose()?,
                )?))
        {
            return Err(Error::conflict(
                "备份包含 auth.json。为保留当前 Codex 登录状态，未恢复此备份。",
            ));
        }
        field.next = Some(value);
    }
    if app == "antigravity" {
        let extra = parse_json(text(core, &dir.join("antigravity.json"))?.as_deref())?;
        if !extra["bindings"]
            .as_object()
            .is_some_and(|v| v.values().all(Value::is_string))
            || extra.get("env").is_some_and(|env| !agy::valid(env))
        {
            return Err(bad_backup());
        }
        plan.agy = Some(extra);
    }
    if let Some(extra) = text(core, &dir.join("direct-download.json"))? {
        let mut data = parse_json(Some(&extra))?;
        let mut cfg = data["config"].take();
        validate_download(&mut cfg)?;
        plan.download = Some(cfg);
    }
    if skipped_legacy {
        plan.warnings
            .push("旧版下载工具保留原状，未还原或删除旧脚本。");
    }
    download::restore(core, &mut plan)?;
    Ok((app.to_owned(), plan))
}

// 兼容尚未加入 DeepSeek Harness 的旧下载规则快照，仅接受旧版既定字段。
pub(crate) fn validate_download(cfg: &mut Value) -> Result<()> {
    const TARGETS: [&str; 8] = [
        "codex",
        "claude-code",
        "gemini-cli",
        "antigravity",
        "deepseek-harness",
        "windsurf",
        "opencode",
        "cline",
    ];
    let targets = cfg
        .get_mut("targets")
        .and_then(Value::as_object_mut)
        .ok_or_else(bad_backup)?;
    targets.entry("deepseek-harness").or_insert(json!(false));
    if targets.len() != TARGETS.len()
        || !TARGETS
            .iter()
            .all(|k| targets.get(*k).is_some_and(Value::is_boolean))
        || !["enabled", "resume", "enableTorrent"]
            .iter()
            .all(|k| cfg[*k].is_boolean())
        || !matches!(
            str_field(cfg, "mode"),
            "follow-bypass" | "physical-nic" | "skip-proxy"
        )
        || !cfg["interfaceName"]
            .as_str()
            .is_some_and(|s| s.chars().count() <= 128 && !s.chars().any(char::is_control))
        || !cfg["dnsServers"].as_array().is_some_and(|v| {
            v.len() <= 4
                && v.iter().all(|s| {
                    s.as_str()
                        .is_some_and(|s| s.parse::<std::net::IpAddr>().is_ok())
                })
        })
        || !matches!(cfg["connections"].as_u64(), Some(1..=16))
        || !matches!(cfg["retries"].as_u64(), Some(0..=20))
        || !cfg["maxRate"].as_str().is_some_and(|s| {
            s.len() <= 32
                && (s.is_empty()
                    || (super::matches_re!(r"(?i)^\d+(\.\d+)?[KMG]?(i?B)?$", s)
                        && s.bytes().any(|v| (b'1'..=b'9').contains(&v))))
        })
        || cfg.get("customInstructions").is_some_and(|s| {
            !s.as_str().is_some_and(|s| {
                s.chars().count() <= 2000
                    && !super::matches_re!(
                        r"(?i)PHUKET_SWITCH_|[\x00-\x08\x0b\x0c\x0e-\x1f\x7f]",
                        s
                    )
            })
        })
        || cfg.get("updatedAt").is_some_and(|v| {
            v.as_str()
                .and_then(|s| chrono::DateTime::parse_from_rfc3339(s).ok())
                .is_none()
        })
        || cfg.as_object().unwrap().keys().any(|k| {
            !matches!(
                k.as_str(),
                "enabled"
                    | "resume"
                    | "enableTorrent"
                    | "targets"
                    | "mode"
                    | "interfaceName"
                    | "dnsServers"
                    | "connections"
                    | "retries"
                    | "maxRate"
                    | "customInstructions"
                    | "updatedAt"
            )
        })
    {
        return Err(bad_backup());
    }
    Ok(())
}
