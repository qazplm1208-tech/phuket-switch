//! 只定位并直接启动 Codex 可执行文件，不查当前工作目录、不执行脚本包装器。
use std::{
    env,
    path::{Path, PathBuf},
};

pub(super) const MISSING: &str =
    "未找到 Codex，请先安装 Codex 桌面端或官方命令行，再重新打开此页。";

pub(super) fn executable(path: &Path) -> bool {
    if !path.is_absolute()
        || path
            .components()
            .any(|part| matches!(part, std::path::Component::ParentDir))
    {
        return false;
    }
    let Ok(info) = path.metadata() else {
        return false;
    };
    if !info.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if info.permissions().mode() & 0o111 == 0 {
            return false;
        }
    }
    #[cfg(windows)]
    if !path
        .extension()
        .is_some_and(|s| s.eq_ignore_ascii_case("exe"))
    {
        return false;
    }
    true
}

fn candidates() -> Vec<PathBuf> {
    let cwd = env::current_dir()
        .ok()
        .and_then(|path| path.canonicalize().ok());
    env::split_paths(&env::var_os("PATH").unwrap_or_default())
        .filter(|dir| {
            dir.is_absolute()
                && dir
                    .canonicalize()
                    .is_ok_and(|path| Some(&path) != cwd.as_ref())
        })
        .collect()
}

#[cfg(windows)]
mod store {
    use super::*;
    use std::{ffi::OsString, os::windows::ffi::OsStringExt, ptr::null_mut};
    use windows_sys::Win32::Foundation::ERROR_INSUFFICIENT_BUFFER;

    // 按当前用户注册的商店包族定位，不依赖枚举 WindowsApps 权限或调用 PowerShell。
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetPackagesByPackageFamily(
            family: *const u16,
            count: *mut u32,
            names: *mut *mut u16,
            len: *mut u32,
            buffer: *mut u16,
        ) -> u32;
        fn GetPackagePathByFullName(name: *const u16, len: *mut u32, path: *mut u16) -> u32;
    }

    fn package_path(name: *const u16) -> Option<PathBuf> {
        let mut length = 0;
        // name 指向本次包枚举的缓冲区。第一次只查长度，第二次写入同样大小的 UTF-16 缓冲。
        let probe = unsafe { GetPackagePathByFullName(name, &mut length, null_mut()) };
        if probe != ERROR_INSUFFICIENT_BUFFER || !(2..=32768).contains(&length) {
            return None;
        }
        let mut raw = vec![0u16; length as usize];
        if unsafe { GetPackagePathByFullName(name, &mut length, raw.as_mut_ptr()) } != 0 {
            return None;
        }
        let end = raw.iter().position(|&n| n == 0)?;
        let root = PathBuf::from(OsString::from_wide(&raw[..end]));
        root.is_absolute().then_some(root)
    }

    pub(super) fn find() -> Option<PathBuf> {
        let family: Vec<u16> = "OpenAI.Codex_2p2nqsd0c76g0\0".encode_utf16().collect();
        let (mut count, mut size) = (0, 0);
        // 缓冲区尺寸由系统给出，二次查询若恰逢包更新则放弃本次结果。
        let probe = unsafe {
            GetPackagesByPackageFamily(
                family.as_ptr(),
                &mut count,
                null_mut(),
                &mut size,
                null_mut(),
            )
        };
        if probe != ERROR_INSUFFICIENT_BUFFER
            || !(1..=256).contains(&count)
            || !(1..=1024 * 1024).contains(&size)
        {
            return None;
        }
        let mut names = vec![null_mut(); count as usize];
        let mut buffer = vec![0u16; size as usize];
        // 两个向量均以系统所需的元素数分配，且在所有包路径解析完成前保持存活。
        if unsafe {
            GetPackagesByPackageFamily(
                family.as_ptr(),
                &mut count,
                names.as_mut_ptr(),
                &mut size,
                buffer.as_mut_ptr(),
            )
        } != 0
        {
            return None;
        }
        let mut roots = names
            .into_iter()
            .take(count as usize)
            .filter(|p| !p.is_null())
            .filter_map(|name| package_path(name))
            .collect::<Vec<_>>();
        roots.sort_by_cached_key(|path| {
            let parts: Vec<u64> = path
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or_default()
                .split('_')
                .nth(1)
                .unwrap_or_default()
                .split('.')
                .filter_map(|n| n.parse().ok())
                .collect();
            std::cmp::Reverse(parts)
        });
        roots
            .into_iter()
            .map(|path| path.join("app/resources/codex.exe"))
            .find(|path| executable(path))
    }
}

#[cfg(windows)]
pub(super) fn find(home: &Path) -> Option<PathBuf> {
    if let Some(desktop) = store::find() {
        return Some(desktop);
    }
    let npm = env::var_os("APPDATA")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .unwrap_or_else(|| home.join("AppData/Roaming"))
        .join("npm");
    let (platform, arch) = if cfg!(target_arch = "aarch64") {
        ("arm64", "aarch64")
    } else {
        ("x64", "x86_64")
    };
    for folder in std::iter::once(npm).chain(candidates()) {
        let root = folder.join("node_modules/@openai/codex");
        let pkg = root.join(format!("node_modules/@openai/codex-win32-{platform}"));
        for dir in [pkg, root] {
            for sub in ["bin", "codex"] {
                let binary = dir.join(format!("vendor/{arch}-pc-windows-msvc/{sub}/codex.exe"));
                if executable(&binary) {
                    return Some(binary);
                }
            }
        }
        let binary = folder.join("codex.exe");
        if executable(&binary) {
            return Some(binary);
        }
    }
    None
}

#[cfg(not(windows))]
pub(super) fn find(home: &Path) -> Option<PathBuf> {
    [
        PathBuf::from("/Applications/Codex.app/Contents/Resources/codex"),
        home.join("Applications/Codex.app/Contents/Resources/codex"),
        PathBuf::from("/Applications/ChatGPT.app/Contents/Resources/codex"),
        PathBuf::from("/opt/homebrew/bin/codex"),
        PathBuf::from("/usr/local/bin/codex"),
    ]
    .into_iter()
    .chain(candidates().into_iter().map(|path| path.join("codex")))
    .find(|p| executable(p))
}
