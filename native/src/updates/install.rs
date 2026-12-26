//! 只在正常退出交接安装。仅明确授权且同发布者签名的正式用户安装版可以免逐版确认。
use super::{
    Issue, Kind, Mode, Outcome, Platform,
    feed::{Offer, eligible},
    storage::{self, Cache},
};
use serde_json::Value;
use std::path::{Path, PathBuf};
use tokio_util::sync::CancellationToken;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Scope {
    User,
    Machine,
}
pub(super) fn marker(exe: &Path) -> Option<Scope> {
    if !exe.file_name()?.eq_ignore_ascii_case("phuket-switch.exe") {
        return None;
    }
    let path = exe.parent()?.join("native-install.json");
    let body = storage::read(&path, 4096).ok()?;
    let value: Value =
        serde_json::from_slice(body.strip_prefix(&[0xef, 0xbb, 0xbf]).unwrap_or(&body)).ok()?;
    if value["schema"] != 1 || value["mode"] != "nsis" {
        return None;
    }
    match value["scope"].as_str()? {
        "user" => Some(Scope::User),
        "machine" => Some(Scope::Machine),
        _ => None,
    }
}
#[cfg(any(windows, test))]
const PRODUCT: &str = "Phuket Switch Native";
#[cfg(any(windows, test))]
const MANAGED_FILES: &[&str] = &[
    "phuket-switch.exe",
    "vcruntime140.dll",
    "vcruntime140_1.dll",
    "resources/bin/phuket-dl.exe",
    "resources/bin/ffmpeg.exe",
    "resources/bin/ffprobe.exe",
    "resources/bin/vcruntime140.dll",
    "resources/bin/vcruntime140_1.dll",
    "Uninstall.exe",
];

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub(super) enum Trust {
    #[default]
    Manual,
    SignedUser,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Permission {
    Explicit,
    Auto,
}

// “两个都没有签名”不是同一发布者。已签名主程序绝不接受无签名或不同发布者的包。
#[cfg(any(windows, test))]
fn signed_pair(current: Option<&[u8]>, candidate: Option<&[u8]>) -> Outcome<bool> {
    match (current, candidate) {
        (None, _) => Ok(false),
        (Some(source), Some(next)) if !source.is_empty() && source == next => Ok(true),
        _ => Err(Issue::new(Kind::Signature)),
    }
}
pub(super) fn automatic(platform: &Platform, offer: &Offer, trust: Trust) -> bool {
    trust == Trust::SignedUser
        && offer.confirmed_release
        && platform.mode == Mode::Nsis
        && !platform.mac
        && platform.arch == "x64"
        && super::feed::stable(&platform.current).is_some_and(|v| v.major >= 2)
        && validate(platform, offer).is_ok()
}
#[cfg(any(windows, test))]
fn user_layout(dir: &Path) -> bool {
    let Ok(marker) = storage::read(&dir.join("native-install.json"), 4096) else {
        return false;
    };
    let expected = format!(r#"{{"schema":1,"mode":"nsis","scope":"user","product":"{PRODUCT}"}}"#);
    // 旧文件的标记由 NSIS 按字节核对；任意额外内容都会让安装器拒绝替换。
    if marker != expected.as_bytes()
        || storage::directory(&dir.join("resources")).is_err()
        || storage::directory(&dir.join("resources/bin")).is_err()
    {
        return false;
    }
    MANAGED_FILES
        .iter()
        .all(|name| storage::size(&dir.join(name)).is_ok_and(|v| v.is_some_and(|n| n > 0)))
}
pub(super) async fn signature(path: &Path, platform: &Platform, offer: &Offer) -> Outcome<Trust> {
    if platform.mode != Mode::Nsis {
        return Ok(Trust::Manual);
    }
    let file = path.to_owned();
    let current = platform.current.clone();
    let version = offer.version.clone();
    tokio::task::spawn_blocking(move || verify_signer(&file, &current, &version))
        .await
        .map_err(|_| Issue::new(Kind::Signature))?
}
fn verify_signer(path: &Path, current: &str, version: &str) -> Outcome<Trust> {
    #[cfg(test)]
    if cfg!(test) {
        return Ok(Trust::Manual);
    }
    #[cfg(windows)]
    {
        let exe = std::env::current_exe()?;
        let scope = marker(&exe).ok_or(Issue::new(Kind::Install))?;
        let native = windows::installer_identity(path, version)?;
        let source = windows::signer(&exe)?;
        let next = windows::signer(path)?;
        let same = signed_pair(source.as_deref(), next.as_deref())?;
        if same && native && scope == Scope::User && windows::registered(&exe, current) {
            return Ok(Trust::SignedUser);
        }
    }
    #[cfg(not(windows))]
    let _ = (path, current, version);
    Ok(Trust::Manual)
}
fn validate(platform: &Platform, offer: &Offer) -> Outcome<&'static str> {
    if platform.mode != Mode::Nsis
        || !eligible(&offer.version, &platform.current)
        || offer
            .file
            .as_ref()
            .is_none_or(|f| f.name != super::setup_name(&offer.version))
    {
        return Err(Issue::manifest());
    }
    Ok("/S")
}
pub(super) async fn authorize(
    data: &Path,
    platform: &Platform,
    offer: &Offer,
    cancel: &CancellationToken,
) -> Outcome<()> {
    validate(platform, offer)?;
    let spec = offer.file.as_ref().ok_or(Issue::manifest())?;
    let cache = Cache::new(data, spec)?;
    storage::digest(&cache.package, spec, cancel).await?;
    signature(&cache.package, platform, offer).await?;
    if cancel.is_cancelled() {
        return Err(Issue::cancelled());
    }
    Ok(())
}
struct VerifiedPackage {
    cache: Cache,
    _guard: std::fs::File,
}

// 签名检查可由测试提供隔离的模拟结果，安装动作始终在此边界之外。
fn prepare_exit(
    data: &Path,
    platform: &Platform,
    offer: &Offer,
    scope: Scope,
    permission: Permission,
    still_allowed: impl Fn() -> bool,
    verify: impl FnOnce(&Path) -> Outcome<Trust>,
) -> Outcome<Option<VerifiedPackage>> {
    validate(platform, offer)?;
    if permission == Permission::Auto && (scope != Scope::User || !still_allowed()) {
        return Ok(None);
    }
    let spec = offer.file.as_ref().ok_or(Issue::manifest())?;
    let cache = Cache::new(data, spec)?;
    // 保持只读且不共享写入或删除的 Windows 句柄直至安装器成功启动。
    let guard = storage::verify(&cache.package, spec, &CancellationToken::new())?;
    let trust = verify(&cache.package)?;
    if permission == Permission::Auto && (!automatic(platform, offer, trust) || !still_allowed()) {
        return Ok(None);
    }
    storage::backup(data, &offer.version)?;
    if permission == Permission::Auto && !still_allowed() {
        return Ok(None);
    }
    Ok(Some(VerifiedPackage {
        cache,
        _guard: guard,
    }))
}
pub(super) fn handoff(
    data: PathBuf,
    platform: Platform,
    offer: Offer,
    permission: Permission,
    still_allowed: impl Fn() -> bool,
) -> Outcome<()> {
    // 隔离测试、调试版和非 Windows 平台绝不执行安装器。
    if cfg!(test) || !cfg!(windows) || cfg!(debug_assertions) {
        return Err(Issue::new(Kind::Install));
    }
    let args = validate(&platform, &offer)?;
    let exe = std::env::current_exe()?;
    let scope = marker(&exe).ok_or(Issue::new(Kind::Install))?;
    let dir = exe.parent().ok_or(Issue::new(Kind::Install))?;
    if data.canonicalize()?.starts_with(dir.canonicalize()?) {
        return Err(Issue::new(Kind::Backup));
    }
    let Some(verified) = prepare_exit(
        &data,
        &platform,
        &offer,
        scope,
        permission,
        still_allowed,
        |path| verify_signer(path, &platform.current, &offer.version),
    )?
    else {
        return Ok(());
    };
    #[cfg(windows)]
    {
        windows::launch(&verified.cache.package, dir, scope, args)
    }
    #[cfg(not(windows))]
    {
        let _ = (args, scope, verified.cache);
        Err(Issue::new(Kind::Install))
    }
}

#[cfg(windows)]
mod windows {
    use super::*;
    use std::{ffi::c_void, os::windows::ffi::OsStrExt, ptr::null_mut};
    use windows_sys::{
        Win32::{Security::Cryptography::*, UI::Shell::ShellExecuteW},
        core::GUID,
    };

    fn wide(path: &Path) -> Vec<u16> {
        path.as_os_str().encode_wide().chain([0]).collect()
    }
    // 文件名和清单之外再检查安装包内置的产品/文件版本，防止误把改名的 1.x 包交给安装器。
    pub(super) fn installer_identity(path: &Path, version: &str) -> Outcome<bool> {
        use windows_sys::Win32::Storage::FileSystem::{
            GetFileVersionInfoSizeW, GetFileVersionInfoW, VS_FIXEDFILEINFO, VerQueryValueW,
        };
        let path = wide(path);
        let len = unsafe { GetFileVersionInfoSizeW(path.as_ptr(), null_mut()) };
        if len == 0 {
            return Ok(false);
        }
        if len > 4 * 1024 * 1024 {
            return Err(Issue::manifest());
        }
        let mut data = vec![0u32; (len as usize).div_ceil(4)];
        let mut fixed = null_mut();
        let mut bytes = 0;
        // 返回的固定信息引用 data 内的资源，仅读取声明长度内的版本字段。
        let info = unsafe {
            if GetFileVersionInfoW(path.as_ptr(), 0, len, data.as_mut_ptr().cast()) == 0
                || VerQueryValueW(
                    data.as_ptr().cast(),
                    windows_sys::core::w!("\\"),
                    &mut fixed,
                    &mut bytes,
                ) == 0
                || fixed.is_null()
                || (bytes as usize) < size_of::<VS_FIXEDFILEINFO>()
            {
                return Err(Issue::manifest());
            }
            fixed.cast::<VS_FIXEDFILEINFO>().read_unaligned()
        };
        if info.dwSignature != 0xfeef04bd
            || info.dwProductVersionMS >> 16 == 1
            || info.dwFileVersionMS >> 16 == 1
        {
            return Err(Issue::manifest());
        }
        let Some(v) = super::super::feed::stable(version) else {
            return Err(Issue::manifest());
        };
        let pair = |hi: u32, lo: u32| {
            [
                u64::from(hi >> 16),
                u64::from(hi & 65535),
                u64::from(lo >> 16),
                u64::from(lo & 65535),
            ]
        };
        let expected = [v.major, v.minor, v.patch, 0];
        // windows.nsi 的 VIProductVersion 格式为主.次.修订.0。未知资源只能手动确认。
        if pair(info.dwFileVersionMS, info.dwFileVersionLS) != expected
            || pair(info.dwProductVersionMS, info.dwProductVersionLS) != expected
        {
            return Ok(false);
        }
        let query = |key: &str| -> Option<&[u16]> {
            let field: Vec<_> = key.encode_utf16().chain([0]).collect();
            let mut ptr = null_mut();
            let mut count = 0;
            // Translation 的长度单位是字节，StringFileInfo 的长度单位是 UTF-16 字符。
            if unsafe { VerQueryValueW(data.as_ptr().cast(), field.as_ptr(), &mut ptr, &mut count) }
                == 0
                || ptr.is_null()
            {
                return None;
            }
            let n = if key.starts_with(r"\VarFileInfo") {
                count as usize / 2
            } else {
                count as usize
            };
            let offset = (ptr as usize).checked_sub(data.as_ptr() as usize)?;
            if offset % 2 != 0 || n > 4096 || offset.checked_add(2 * n)? > data.len() * 4 {
                return None;
            }
            Some(unsafe { std::slice::from_raw_parts(ptr.cast::<u16>(), n) })
        };
        let Some(languages) = query(r"\VarFileInfo\Translation") else {
            return Ok(false);
        };
        let expected_name = super::super::setup_name(version);
        for pair in languages.as_chunks::<2>().0 {
            let field = |name: &str| {
                query(&format!(
                    r"\StringFileInfo\{:04x}{:04x}\{}",
                    pair[0], pair[1], name
                ))
                .and_then(|v| String::from_utf16(v).ok())
                .map(|s| s.trim_end_matches('\0').to_owned())
            };
            if field("ProductName").as_deref() == Some(PRODUCT)
                && field("OriginalFilename").as_deref() == Some(expected_name.as_str())
                && field("ProductVersion").as_deref() == Some(version)
                && field("FileVersion").as_deref() == Some(version)
            {
                return Ok(true);
            }
        }
        Ok(false)
    }

    // 与当前用户 NSIS 的固定目录、安装标记和卸载登记核对；不拿便携版或复制目录当成安装版。
    pub(super) fn registered(exe: &Path, current: &str) -> bool {
        use windows_sys::Win32::System::Registry::*;
        let Some(dir) = exe.parent() else {
            return false;
        };
        let Some(local) = dirs::data_local_dir() else {
            return false;
        };
        let expected = local.join("Programs").join(PRODUCT);
        let equivalent = |path: &Path| matches!((dir.canonicalize(),path.canonicalize()),(Ok(a),Ok(b)) if a.as_os_str().eq_ignore_ascii_case(b.as_os_str()));
        if !equivalent(&expected) || !super::user_layout(dir) {
            return false;
        }
        let key = windows_sys::core::w!(
            r"Software\Microsoft\Windows\CurrentVersion\Uninstall\Phuket.Switch.Native"
        );
        let reg = |name: &str| -> Option<String> {
            let name: Vec<u16> = name.encode_utf16().chain([0]).collect();
            let mut data = [0u16; 512];
            let mut bytes = (data.len() * 2) as u32;
            if unsafe {
                RegGetValueW(
                    HKEY_CURRENT_USER,
                    key,
                    name.as_ptr(),
                    RRF_RT_REG_SZ | RRF_SUBKEY_WOW6464KEY,
                    null_mut(),
                    data.as_mut_ptr().cast(),
                    &mut bytes,
                )
            } != 0
            {
                return None;
            }
            let s = String::from_utf16(data.get(..bytes as usize / 2)?).ok()?;
            Some(s.trim_end_matches('\0').to_owned())
        };
        if reg("Owner").as_deref() != Some("Phuket.Switch.Native.NSIS.User.1")
            || reg("DisplayVersion").as_deref() != Some(current)
            || reg("InstallLocation")
                .as_deref()
                .is_none_or(|v| !Path::new(v).is_absolute() || !equivalent(Path::new(v)))
        {
            return false;
        }
        // 安装器在实际替换前会再次核对所有文件的 SHA-256，此处先验证主程序与登记的一致性。
        let Some(hash) = reg("Hash.Main") else {
            return false;
        };
        let Ok(mut file) = storage::open(exe, false, false) else {
            return false;
        };
        use sha2::{Digest, Sha256};
        let mut sha = Sha256::new();
        std::io::copy(&mut file, &mut sha).is_ok()
            && hex::encode(sha.finalize()).eq_ignore_ascii_case(&hash)
    }
    // WinTrust 的文件校验分支。按系统 ABI 布局声明，复用已有 Win32 加密 API。
    #[repr(C)]
    struct FileInfo {
        size: u32,
        path: *const u16,
        file: *mut c_void,
        known: *mut GUID,
    }
    #[repr(C)]
    struct TrustData {
        size: u32,
        policy: *mut c_void,
        client: *mut c_void,
        ui: u32,
        revocation: u32,
        choice: u32,
        file: *mut FileInfo,
        action: u32,
        state: *mut c_void,
        reference: *mut u16,
        flags: u32,
        context: u32,
        signature: *mut c_void,
    }
    #[link(name = "wintrust")]
    unsafe extern "system" {
        fn WinVerifyTrust(window: *mut c_void, action: *mut GUID, data: *mut TrustData) -> i32;
        fn WTHelperProvDataFromStateData(state: *mut c_void) -> *mut c_void;
        fn WTHelperGetProvSignerFromChain(
            provider: *mut c_void,
            index: u32,
            counter: i32,
            counter_index: u32,
        ) -> *mut c_void;
        fn WTHelperGetProvCertFromChain(
            signer: *mut c_void,
            index: u32,
        ) -> *const ProviderCertificate;
    }
    // 只读取 CRYPT_PROVIDER_CERT 的稳定前缀。取 WinTrust 实际验证的签名者，不按显示名判断。
    #[repr(C)]
    struct ProviderCertificate {
        size: u32,
        cert: *const CERT_CONTEXT,
    }
    fn trusted_leaf(state: *mut c_void) -> Option<Vec<u8>> {
        if state.is_null() {
            return None;
        }
        unsafe {
            let provider = WTHelperProvDataFromStateData(state);
            if provider.is_null() {
                return None;
            }
            let signer = WTHelperGetProvSignerFromChain(provider, 0, 0, 0);
            if signer.is_null() {
                return None;
            }
            let leaf = WTHelperGetProvCertFromChain(signer, 0).as_ref()?;
            if (leaf.size as usize) < size_of::<ProviderCertificate>() {
                return None;
            }
            let cert = leaf.cert.as_ref()?;
            if cert.pbCertEncoded.is_null() || !(1..=1024 * 1024).contains(&cert.cbCertEncoded) {
                return None;
            }
            Some(
                std::slice::from_raw_parts(cert.pbCertEncoded, cert.cbCertEncoded as usize)
                    .to_vec(),
            )
        }
    }
    pub(super) fn signer(file: &Path) -> Outcome<Option<Vec<u8>>> {
        let path = wide(file);
        let mut guid = GUID::from_u128(0x00aac56b_cd44_11d0_8cc2_00c04fc295ee);
        let mut info = FileInfo {
            size: size_of::<FileInfo>() as u32,
            path: path.as_ptr(),
            file: null_mut(),
            known: null_mut(),
        };
        // 无 UI、仅用本地证书缓存，禁止校验过程自行访问网络。
        let mut data = TrustData {
            size: size_of::<TrustData>() as u32,
            policy: null_mut(),
            client: null_mut(),
            ui: 2,
            revocation: 0,
            choice: 1,
            file: &mut info,
            action: 1,
            state: null_mut(),
            reference: null_mut(),
            flags: 0x1000 | 0x2000,
            context: 0,
            signature: null_mut(),
        };
        let status = unsafe { WinVerifyTrust(null_mut(), &mut guid, &mut data) };
        let leaf = if status == 0 {
            trusted_leaf(data.state)
        } else {
            None
        };
        // 无论验证是否成功都释放 WinTrust 状态，关闭后只持有复制出的证书字节。
        data.action = 2;
        unsafe {
            WinVerifyTrust(null_mut(), &mut guid, &mut data);
        }
        if status as u32 == 0x800b0100 {
            return Ok(None);
        }
        let invalid = Issue::new(Kind::Signature);
        if status != 0 {
            return Err(invalid);
        }
        let leaf = leaf.ok_or(invalid)?;
        // 从已验证签名的证书取发行主体，允许同主体换证，不接受签名版降为无签名。
        let mut store = null_mut();
        let mut message = null_mut();
        // 证书和消息均由系统分配。以复制后的主体名返回，不把指针带出系统调用作用域。
        unsafe {
            if CryptQueryObject(
                CERT_QUERY_OBJECT_FILE,
                path.as_ptr().cast(),
                CERT_QUERY_CONTENT_FLAG_PKCS7_SIGNED_EMBED,
                CERT_QUERY_FORMAT_FLAG_BINARY,
                0,
                null_mut(),
                null_mut(),
                null_mut(),
                &mut store,
                &mut message,
                null_mut(),
            ) == 0
            {
                return Err(invalid);
            }
            let mut cert = null_mut();
            let mut index = 0;
            let ok = CryptMsgGetAndVerifySigner(message, 1, &store, 0, &mut cert, &mut index);
            let subject = if ok != 0
                && let Some(ctx) = cert.as_ref()
                && !ctx.pbCertEncoded.is_null()
                && ctx.cbCertEncoded as usize == leaf.len()
                && std::slice::from_raw_parts(ctx.pbCertEncoded, leaf.len()) == leaf.as_slice()
                && let Some(info) = ctx.pCertInfo.as_ref()
                && !info.Subject.pbData.is_null()
                && (1..=65536).contains(&info.Subject.cbData)
            {
                Some(
                    std::slice::from_raw_parts(info.Subject.pbData, info.Subject.cbData as usize)
                        .to_vec(),
                )
            } else {
                None
            };
            if !cert.is_null() {
                CertFreeCertificateContext(cert);
            }
            CryptMsgClose(message);
            CertCloseStore(store, 0);
            subject.map(Some).ok_or(invalid)
        }
    }
    pub(super) fn launch(package: &Path, dir: &Path, scope: Scope, args: &str) -> Outcome<()> {
        let path = wide(package);
        let cwd = wide(dir);
        let op: Vec<u16> = match scope {
            Scope::Machine => "runas",
            Scope::User => "open",
        }
        .encode_utf16()
        .chain([0])
        .collect();
        let target = dir.to_str().ok_or(Issue::new(Kind::Install))?;
        let target = target.strip_prefix(r"\\?\").unwrap_or(target);
        if target.contains(['"', '\r', '\n']) || target.as_bytes().get(1) != Some(&b':') {
            return Err(Issue::new(Kind::Install));
        }
        // NSIS 的 /D 必须是最后一个参数；目录只来自程序本身，清单不能注入参数。
        let params: Vec<u16> = format!("{args} /D={target}")
            .encode_utf16()
            .chain([0])
            .collect();
        let code = unsafe {
            ShellExecuteW(
                null_mut(),
                op.as_ptr(),
                path.as_ptr(),
                params.as_ptr(),
                cwd.as_ptr(),
                1,
            )
        } as isize;
        if code <= 32 {
            return Err(Issue::new(Kind::Install));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Core;
    use serde_json::json;
    use sha2::{Digest, Sha512};
    use std::{cell::Cell, fs};
    fn root() -> tempfile::TempDir {
        tempfile::tempdir_in(std::env::current_exe().unwrap().parent().unwrap()).unwrap()
    }
    #[test]
    fn only_valid_same_publisher_can_be_unattended() {
        assert!(!signed_pair(None, None).unwrap());
        assert!(!signed_pair(None, Some(b"publisher")).unwrap());
        assert!(signed_pair(Some(b"source"), None).is_err());
        assert!(signed_pair(Some(b"source"), Some(b"other")).is_err());
        assert!(signed_pair(Some(b""), Some(b"")).is_err());
        assert!(signed_pair(Some(b"publisher"), Some(b"publisher")).unwrap());
    }
    #[test]
    fn user_marker_matches_nsis_files_not_portable_or_machine() {
        let dir = root();
        let exe = dir.path().join("phuket-switch.exe");
        let marker_path = dir.path().join("native-install.json");
        fs::create_dir_all(dir.path().join("resources/bin")).unwrap();
        for name in MANAGED_FILES {
            fs::write(dir.path().join(name), b"fixture").unwrap();
        }
        assert!(!user_layout(dir.path()));
        fs::write(
            &marker_path,
            br#"{"schema":1,"mode":"nsis","scope":"machine","product":"Phuket Switch Native"}"#,
        )
        .unwrap();
        assert_eq!(marker(&exe), Some(Scope::Machine));
        assert!(!user_layout(dir.path()));
        fs::write(
            &marker_path,
            br#"{"schema":1,"mode":"nsis","scope":"user","product":"Phuket Switch Native"}"#,
        )
        .unwrap();
        assert_eq!(marker(&exe), Some(Scope::User));
        assert!(user_layout(dir.path()));
        fs::remove_file(dir.path().join("resources/bin/vcruntime140_1.dll")).unwrap();
        assert!(!user_layout(dir.path()));
    }
    #[test]
    fn exit_preflight_rechecks_signature_digest_backup_and_consent_without_launch() {
        let dir = root();
        let core = Core::isolated(dir.path()).unwrap();
        let data = &core.data;
        let platform = Platform {
            mode: Mode::Nsis,
            current: "2.0.0".into(),
            arch: "x64",
            mac: false,
        };
        let payload = b"simulation";
        let file = super::super::feed::FileSpec {
            name: super::super::setup_name("2.0.1"),
            size: payload.len() as u64,
            digest: Sha512::digest(payload).into(),
        };
        let candidate = Cache::new(data, &file).unwrap().package;
        fs::write(&candidate, payload).unwrap();
        let offer = Offer {
            file: Some(file),
            version: "2.0.1".into(),
            confirmed_release: true,
            state: json!({}),
        };
        let pass = |_: &Path| Ok(Trust::SignedUser);
        let check = |scope, trust| {
            prepare_exit(
                data,
                &platform,
                &offer,
                scope,
                Permission::Auto,
                || true,
                move |_| Ok(trust),
            )
        };
        assert!(check(Scope::Machine, Trust::SignedUser).unwrap().is_none());
        assert!(check(Scope::User, Trust::Manual).unwrap().is_none());
        assert!(
            prepare_exit(
                data,
                &platform,
                &offer,
                Scope::User,
                Permission::Auto,
                || true,
                |_| Err(Issue::new(Kind::Signature))
            )
            .is_err()
        );
        let backup_dir = data.join("native-update-backups");
        assert!(!backup_dir.exists());
        let calls = Cell::new(0);
        let revoke = || {
            calls.set(calls.get() + 1);
            calls.get() < 3
        };
        assert!(
            prepare_exit(
                data,
                &platform,
                &offer,
                Scope::User,
                Permission::Auto,
                revoke,
                pass
            )
            .unwrap()
            .is_none()
        );
        assert_eq!(calls.get(), 3);
        assert_eq!(fs::read_dir(&backup_dir).unwrap().count(), 1);
        assert!(check(Scope::User, Trust::SignedUser).unwrap().is_some());
        assert_eq!(fs::read_dir(&backup_dir).unwrap().count(), 2);
        fs::write(&candidate, b"SIMULATION").unwrap();
        assert!(matches!(
            check(Scope::User, Trust::SignedUser),
            Err(Issue {
                kind: Kind::Integrity,
                ..
            })
        ));
        assert_eq!(fs::read_dir(&backup_dir).unwrap().count(), 2);
        fs::write(&candidate, payload).unwrap();
        fs::remove_file(&candidate).unwrap();
        assert!(check(Scope::User, Trust::SignedUser).is_err());
    }
}
