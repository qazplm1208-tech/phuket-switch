//! 仅管理原生版新建的账号库。原 Electron 密文只判断是否存在，不读取、不修改。
use super::{
    Host,
    profile::{Profile, changed},
};
use crate::{Core, Error, Result};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File, OpenOptions},
    io::{ErrorKind, Read, Write},
    path::{Path, PathBuf},
};
use tempfile::{Builder, NamedTempFile, TempDir};

const NAME: &str = "codex-accounts.native.enc";
const LEGACY: &str = "codex-accounts.enc";
const LIMIT: u64 = 16 * 1024 * 1024;
const MAGIC: &[u8] = b"PhuketSwitch/CodexAccounts:1\0";
pub(super) const OLD_WARNING: &str =
    "检测到旧版账号库。原版密文已原样保留，原生版无法直接读取；请通过官方登录重新添加备用账号。";
pub(super) const UNAVAILABLE: &str =
    "系统安全存储不可用，只能查看当前账号及其额度，无法保存或切换备用账号。";

fn unsafe_path() -> Error {
    Error::conflict("账号存储路径包含链接、重解析点或不受管理的文件，已停止操作。")
}
fn damaged() -> Error {
    Error::conflict(
        "无法解密已保存的原生账号库。请使用原系统用户打开 Phuket Switch，原文件未覆盖。",
    )
}

fn validate(path: &Path, folder: bool) -> Result<()> {
    if !path.is_absolute()
        || path.components().any(|c| {
            matches!(c, std::path::Component::ParentDir)
                || c.as_os_str().eq_ignore_ascii_case(".cc-switch")
        })
    {
        return Err(unsafe_path());
    }
    let metadata = match fs::symlink_metadata(path) {
        Ok(v) => v,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e.into()),
    };
    if metadata.is_symlink() || (folder && !metadata.is_dir()) || (!folder && !metadata.is_file()) {
        return Err(unsafe_path());
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if metadata.file_attributes() & 0x400 != 0 {
            return Err(unsafe_path());
        }
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if !folder && metadata.nlink() != 1 {
            return Err(unsafe_path());
        }
    }
    Ok(())
}

fn validate_file(file: &File) -> Result<()> {
    if !file.metadata()?.is_file() {
        return Err(unsafe_path());
    }
    #[cfg(windows)]
    {
        use std::os::windows::io::AsRawHandle;
        use windows_sys::Win32::Storage::FileSystem::{
            BY_HANDLE_FILE_INFORMATION, GetFileInformationByHandle,
        };
        let mut info = BY_HANDLE_FILE_INFORMATION::default();
        // 句柄在读取期间由 File 持有，系统只写入定长结构体。
        if unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut info) } == 0
            || info.nNumberOfLinks != 1
        {
            return Err(unsafe_path());
        }
    }
    Ok(())
}

fn read(path: &Path) -> Result<Option<Vec<u8>>> {
    validate(path, false)?;
    let file = match File::open(path) {
        Ok(f) => f,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e.into()),
    };
    validate_file(&file)?;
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

fn options() -> OpenOptions {
    let mut options = OpenOptions::new();
    options.write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    options
}

pub(super) fn has_legacy(core: &Core) -> bool {
    validate(&core.data, true).is_ok() && fs::symlink_metadata(core.data.join(LEGACY)).is_ok()
}

fn revision(data: &[u8]) -> [u8; 32] {
    Sha256::digest(data).into()
}

pub(super) struct Vault {
    pub items: Vec<Profile>,
    version: Option<[u8; 32]>,
}

impl Vault {
    pub fn load(core: &Core, host: &dyn Host) -> Result<Self> {
        if !host.storage_available() {
            return Err(Error::conflict(UNAVAILABLE));
        }
        validate(&core.data, true)?;
        let Some(data) = read(&core.data.join(NAME))? else {
            return Ok(Self {
                items: Vec::new(),
                version: None,
            });
        };
        let encrypted = data
            .strip_prefix(MAGIC)
            .filter(|v| !v.is_empty())
            .ok_or_else(damaged)?;
        let raw = host.protect(encrypted, false).map_err(|_| damaged())?;
        let doc: Value = serde_json::from_slice(&raw).map_err(|_| damaged())?;
        if doc["version"] != 1 || doc["format"] != "phuket-switch-codex" {
            return Err(damaged());
        }
        let mut vault = Self {
            items: Vec::new(),
            version: Some(revision(&data)),
        };
        for entry in doc["accounts"].as_array().ok_or_else(damaged)? {
            let profile =
                Profile::parse(entry.as_str().ok_or_else(damaged)?).map_err(|_| damaged())?;
            vault.insert(profile);
        }
        Ok(vault)
    }

    pub fn insert(&mut self, profile: Profile) {
        if let Some(existing) = self.items.iter_mut().find(|entry| entry.id == profile.id) {
            *existing = profile;
        } else {
            self.items.push(profile);
        }
    }

    pub fn get(&self, id: &str) -> Result<&Profile> {
        self.items.iter().find(|p| p.id == id).ok_or_else(changed)
    }

    pub fn verify(&self, core: &Core) -> Result<()> {
        validate(&core.data, true)?;
        let actual = read(&core.data.join(NAME))?;
        if actual.as_deref().map(revision) != self.version {
            return Err(Error::conflict("备用账号库刚刚发生变化，请刷新后重试。"));
        }
        Ok(())
    }

    pub fn save(&mut self, core: &Core, host: &dyn Host) -> Result<()> {
        if !host.storage_available() {
            return Err(Error::conflict(UNAVAILABLE));
        }
        validate(&core.data, true)?;
        let lock_path = core.data.join("codex-accounts.native.lock");
        validate(&lock_path, false)?;
        let lock = options()
            .read(true)
            .create(true)
            .truncate(false)
            .open(&lock_path)?;
        validate_file(&lock)?;
        lock.try_lock()
            .map_err(|_| Error::conflict("另一个窗口正在更新备用账号，请稍后重试。"))?;
        self.verify(core)?;
        let path = core.data.join(NAME);
        if self.items.is_empty() {
            if self.version.is_some() {
                fs::remove_file(path)?;
            }
            self.version = None;
            return Ok(());
        }
        let entries: Vec<_> = self.items.iter().map(|p| p.raw.as_str()).collect();
        let data = serde_json::to_vec(
            &json!({"version":1,"format":"phuket-switch-codex","accounts":entries}),
        )?;
        if data.len() as u64 > LIMIT {
            return Err(Error::conflict("备用账号库过大，未覆盖原文件。"));
        }
        let encrypted = host.protect(&data, true)?;
        if encrypted.is_empty() || encrypted.len() + MAGIC.len() > LIMIT as usize {
            return Err(Error::conflict("系统未能安全保存账号，原文件未覆盖。"));
        }
        // 只把系统密文写入同目录临时文件，先落盘，再原子替换旧版本。
        let mut tmp = NamedTempFile::new_in(&core.data)?;
        tmp.write_all(MAGIC)?;
        tmp.write_all(&encrypted)?;
        tmp.as_file().sync_all()?;
        self.verify(core)?;
        tmp.persist(path).map_err(|e| Error::from(e.error))?;
        self.version = Some(revision(&[MAGIC, &encrypted].concat()));
        Ok(())
    }
}

/// 登录和备用账号查询都在独立的 CODEX_HOME 运行。目录所有权覆盖整个子进程生命周期。
pub(super) struct Isolated {
    dir: TempDir,
    file: PathBuf,
}

impl Isolated {
    pub fn create(core: &Core, initial: Option<&Profile>) -> Result<Self> {
        validate(&core.data, true)?;
        let dir = Builder::new()
            .prefix("codex-signin-")
            .tempdir_in(&core.data)?;
        let file = dir.path().join("auth.json");
        if let Some(profile) = initial {
            let mut auth = options().create_new(true).open(&file)?;
            auth.write_all(profile.raw.as_bytes())?;
            auth.sync_all()?;
        }
        Ok(Self { dir, file })
    }
    pub fn home(&self) -> &Path {
        self.dir.path()
    }
    pub fn profile(&self) -> Result<Profile> {
        validate(self.home(), true)?;
        let bytes = read(&self.file)?.ok_or_else(|| {
            Error::conflict("官方登录没有生成账号文件，请检查 Codex 凭据存储方式。")
        })?;
        Profile::parse(std::str::from_utf8(&bytes).map_err(|_| changed())?)
    }
    pub fn close(self) -> Result<()> {
        self.dir
            .close()
            .map_err(|_| Error::conflict("未能清理本次登录的临时目录，请检查文件占用。"))
    }
}

#[cfg(windows)]
pub(super) fn system_protect(data: &[u8], encrypt: bool) -> Result<Vec<u8>> {
    use std::ptr::{null, null_mut};
    use windows_sys::Win32::{
        Foundation::LocalFree,
        Security::Cryptography::{
            CRYPT_INTEGER_BLOB, CRYPTPROTECT_UI_FORBIDDEN, CryptProtectData, CryptUnprotectData,
        },
    };
    let input = CRYPT_INTEGER_BLOB {
        cbData: u32::try_from(data.len()).map_err(|_| damaged())?,
        pbData: data.as_ptr().cast_mut(),
    };
    let mut output = CRYPT_INTEGER_BLOB::default();
    // 不设置本机级标志：密文受当前系统用户的 DPAPI 保护。密文仅用于本程序的独立账号库。
    // 输入借用切片在同步调用期间一直有效；系统分配的输出用 LocalFree 释放一次。
    let ok = unsafe {
        if encrypt {
            CryptProtectData(
                &input,
                null(),
                null(),
                null(),
                null(),
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut output,
            )
        } else {
            CryptUnprotectData(
                &input,
                null_mut(),
                null(),
                null(),
                null(),
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut output,
            )
        }
    };
    if ok == 0 || output.pbData.is_null() {
        return Err(Error::conflict(UNAVAILABLE));
    }
    // 系统已按 cbData 分配缓冲区，拷贝完成后清除解密缓冲并释放。
    unsafe {
        let bytes = std::slice::from_raw_parts_mut(output.pbData, output.cbData as usize);
        let result = bytes.to_vec();
        if !encrypt {
            for b in bytes {
                std::ptr::write_volatile(b, 0);
            }
        }
        LocalFree(output.pbData.cast());
        Ok(result)
    }
}

#[cfg(any(test, target_os = "macos"))]
mod envelope;
#[cfg(target_os = "macos")]
pub(super) fn system_protect(data: &[u8], encrypt: bool) -> Result<Vec<u8>> {
    use security_framework::os::macos::keychain::SecKeychain;
    use security_framework_sys::base::{errSecDuplicateItem, errSecItemNotFound};
    use zeroize::Zeroizing;
    const SERVICE: &str = "com.phuketcore.switch.native.codex";
    const ACCOUNT: &str = "Phuket Switch Native · 备用登录 v1";
    let unavailable = || Error::conflict(UNAVAILABLE);
    let chain = SecKeychain::default().map_err(|_| unavailable())?;
    let read = || {
        chain
            .find_generic_password(SERVICE, ACCOUNT)
            .map(|(secret, _)| Zeroizing::new(secret.as_ref().to_owned()))
    };
    // 只在首次保存时创建本程序专用的钥匙串条目。缺少旧条目或授权被拒绝时绝不重置账号库。
    let key = match read() {
        Ok(v) => v,
        Err(err) if encrypt && err.code() == errSecItemNotFound => {
            let generated = envelope::new_key()?;
            match chain.add_generic_password(SERVICE, ACCOUNT, generated.as_ref()) {
                Ok(()) => generated,
                Err(err) if err.code() == errSecDuplicateItem => {
                    read().map_err(|_| unavailable())?
                }
                _ => return Err(unavailable()),
            }
        }
        _ => return Err(unavailable()),
    };
    envelope::protect(data, encrypt, &key)
}
#[cfg(not(any(windows, target_os = "macos")))]
pub(super) fn system_protect(_data: &[u8], _encrypt: bool) -> Result<Vec<u8>> {
    Err(Error::conflict(UNAVAILABLE))
}
