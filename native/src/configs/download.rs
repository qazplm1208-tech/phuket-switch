//! 直连下载运行时只归安装包所有。用户目录只写可辨认的小型启动器，不备份程序本体。
use super::files::{Plan, home_path};
use crate::{Core, Error, Result};
use sha2::{Digest, Sha256};
use std::path::{Component, Path, PathBuf};

pub(crate) const NAME: &str = if cfg!(windows) {
    "phuket-dl.exe"
} else {
    "phuket-dl"
};
pub(crate) const LAUNCHER: &str = if cfg!(windows) {
    "phuket-dl-native.cmd"
} else {
    "phuket-dl-native"
};
pub(crate) const START: &str = "<!-- PHUKET_SWITCH_DIRECT_DOWNLOAD_START -->";
pub(crate) const END: &str = "<!-- PHUKET_SWITCH_DIRECT_DOWNLOAD_END -->";
pub(crate) const LAUNCHER_LIMIT: u64 = 32 * 1024;
const STAMP: &str = "PHUKET_SWITCH_NATIVE_DOWNLOADER_V1";

pub(crate) fn program(core: &Core) -> PathBuf {
    core.resources.join("bin").join(NAME)
}
pub(crate) fn launcher(core: &Core) -> PathBuf {
    home_path(core, ".phuket-switch/direct-download").join(LAUNCHER)
}

pub(crate) fn legacy_file(core: &Core, path: &Path) -> bool {
    path.parent() == launcher(core).parent()
        && matches!(
            path.file_name().and_then(|s| s.to_str()),
            Some(
                "direct_download.py"
                    | "direct_torrent.py"
                    | "direct_net.py"
                    | "direct_dns.py"
                    | "phuket-dl.cmd"
                    | "phuket-dl"
            )
        )
}

pub(crate) fn available(core: &Core) -> bool {
    let file = program(core);
    if shell_path(&file).is_err() {
        return false;
    }
    for path in [&core.resources, file.parent().unwrap(), &file] {
        let Ok(meta) = std::fs::symlink_metadata(path) else {
            return false;
        };
        if meta.is_symlink() {
            return false;
        }
        #[cfg(windows)]
        {
            use std::os::windows::fs::MetadataExt;
            if meta.file_attributes() & 0x400 != 0 {
                return false;
            }
        }
        if path == file {
            if !meta.is_file() || meta.len() == 0 {
                return false;
            }
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                if meta.permissions().mode() & 0o111 == 0 {
                    return false;
                }
            }
        } else if !meta.is_dir() {
            return false;
        }
    }
    true
}

pub(crate) fn shell_path(path: &Path) -> Result<&str> {
    if !path.is_absolute() || path.components().any(|c| matches!(c, Component::ParentDir)) {
        return Err(Error::bad("下载器路径必须是绝对路径。"));
    }
    let s = path
        .to_str()
        .ok_or_else(|| Error::bad("无法将下载器路径表示为文本。"))?;
    #[cfg(windows)]
    let s = s.strip_prefix(r"\\?\").unwrap_or(s);
    if s.chars().any(char::is_control)
        || s.contains('"')
        || cfg!(windows) && (s.starts_with(r"\\") || s.starts_with("//"))
    {
        return Err(Error::bad("下载器路径不是有效的本地路径。"));
    }
    Ok(s)
}

pub(crate) fn command(path: &str, win: bool) -> Result<String> {
    if path.chars().any(char::is_control) || path.contains('"') {
        return Err(Error::bad("启动器路径包含非法字符。"));
    }
    let mut out = String::from(if win { "& \"" } else { "\"" });
    for ch in path.chars() {
        if win && matches!(ch, '\x60' | '$' | '\u{2018}'..='\u{201e}') {
            out.push('\x60');
        } else if !win && matches!(ch, '\x60' | '$' | '\\') {
            out.push('\\');
        }
        out.push(ch);
    }
    out.push('"');
    Ok(out)
}

pub(crate) fn render(executable: &str, win: bool) -> Result<String> {
    if executable.chars().any(char::is_control)
        || executable.contains('"')
        || if win {
            let bytes = executable.as_bytes();
            bytes.len() < 3
                || !bytes[0].is_ascii_alphabetic()
                || bytes[1] != b':'
                || !matches!(bytes[2], b'\\' | b'/')
                || !executable
                    .rsplit(['\\', '/'])
                    .next()
                    .is_some_and(|s| s.eq_ignore_ascii_case("phuket-dl.exe"))
                || executable.split(['\\', '/']).any(|s| s == "..")
        } else {
            !executable.starts_with('/')
                || !executable.ends_with("/phuket-dl")
                || executable.split('/').any(|s| s == "..")
        }
    {
        return Err(Error::bad(
            "原生下载器路径必须指向随包提供的 phuket-dl 程序。",
        ));
    }
    let (prefix, body) = if win {
        let exe = executable.replace('%', "%%");
        let mut body = "setlocal DisableDelayedExpansion\r\n".to_owned();
        // 批处理按当前控制台代码页读取。仅在路径非 ASCII 时短暂切换，退出前还原。
        if !exe.is_ascii() {
            body.push_str("for /f \"tokens=2 delims=:\" %%C in ('chcp') do set \"PHUKET_OLD_CP=%%C\"\r\nchcp 65001 >nul\r\n");
        }
        body.push_str(&format!(
            "\"{exe}\" %*\r\nset \"PHUKET_RESULT=%errorlevel%\"\r\n"
        ));
        if !exe.is_ascii() {
            body.push_str("if defined PHUKET_OLD_CP chcp %PHUKET_OLD_CP% >nul\r\n");
        }
        body.push_str("exit /b %PHUKET_RESULT%\r\n");
        ("@echo off\r\nrem ", body)
    } else {
        (
            "#!/bin/sh\n# ",
            format!("exec '{}' \"$@\"\n", executable.replace('\'', "'\\''")),
        )
    };
    let checksum = hex::encode(Sha256::digest(body.as_bytes()));
    let eol = if win { "\r\n" } else { "\n" };
    let source = format!("{prefix}{STAMP} {checksum}{eol}{body}");
    if source.len() as u64 > LAUNCHER_LIMIT {
        return Err(Error::bad("原生下载器路径过长。"));
    }
    Ok(source)
}

pub(crate) fn content(core: &Core) -> Result<String> {
    render(shell_path(&program(core))?, cfg!(windows))
}

pub(crate) fn owned(raw: &str) -> bool {
    let (prefix, eol) = if cfg!(windows) {
        ("@echo off\r\nrem ", "\r\n")
    } else {
        ("#!/bin/sh\n# ", "\n")
    };
    let Some((digest, body)) = raw
        .strip_prefix(prefix)
        .and_then(|s| s.strip_prefix(STAMP))
        .and_then(|s| s.strip_prefix(' '))
        .and_then(|s| s.split_once(eol))
    else {
        return false;
    };
    digest == hex::encode(Sha256::digest(body.as_bytes()))
}

pub(crate) fn guard(
    core: &Core,
    path: &Path,
    before: Option<&[u8]>,
    after: Option<&[u8]>,
) -> Result<()> {
    if path != launcher(core) {
        return Ok(());
    }
    if before.is_some_and(|bytes| !std::str::from_utf8(bytes).is_ok_and(owned)) {
        return Err(Error::conflict(
            "原生启动器已被修改或同名文件不属于本程序，未覆盖或删除。",
        ));
    }
    if let Some(bytes) = after
        && bytes != content(core)?.as_bytes()
    {
        return Err(Error::conflict("启动器内容与当前安装位置不一致，未写入。"));
    }
    Ok(())
}

pub(crate) fn legacy_rule(block: &str) -> bool {
    let lower = block.to_ascii_lowercase();
    lower.contains("direct_download.py")
        || lower.contains("direct_torrent.py")
        || lower.contains("phuket-dl.cmd")
}

// 还原 1.x 备份时，保留用户正文和原参数，只升级受管片段中的旧命令。绝不从备份执行旧脚本。
pub(super) fn restore(core: &Core, plan: &mut Plan) -> Result<()> {
    let target = launcher(core);
    let mut need_launcher = false;
    let mut migrated = false;
    for entry in &mut plan.entries {
        let Some(Some(bytes)) = entry.next.as_mut() else {
            continue;
        };
        if entry.file == target {
            if !std::str::from_utf8(bytes).is_ok_and(owned) {
                return Err(Error::conflict("备份中的原生启动器无法识别，未还原。"));
            }
            need_launcher = true;
            continue;
        }
        if entry
            .file
            .extension()
            .is_none_or(|s| !s.eq_ignore_ascii_case("md"))
        {
            continue;
        }
        let source = std::str::from_utf8(bytes)
            .map_err(|_| Error::conflict("备份中的规则文件不是有效文本。"))?;
        let Some((before, after_start)) = source.split_once(START) else {
            continue;
        };
        let Some((block, after)) = after_start.split_once(END) else {
            continue;
        };
        if !legacy_rule(block) {
            continue;
        }
        if block.contains(START) || after.contains(START) || after.contains(END) {
            return Err(Error::conflict("备份中存在重复的下载规则，未还原。"));
        }
        let cmd = command(shell_path(&target)?, cfg!(windows))?;
        let mut updated = String::new();
        for line in block.split_inclusive('\n') {
            if legacy_rule(line) {
                let offset = line
                    .find(" --physical-nic")
                    .or_else(|| line.find(" --system-route"))
                    .ok_or_else(|| Error::conflict("无法安全迁移旧下载命令，未还原。"))?;
                updated.push_str(&cmd);
                updated.push_str(&line[offset..]);
            } else {
                updated.push_str(line);
            }
        }
        if legacy_rule(&updated) || !updated.contains(&cmd) {
            return Err(Error::conflict("备份中含有无法安全迁移的旧下载命令。"));
        }
        *bytes = format!("{before}{START}{updated}{END}{after}").into_bytes();
        migrated = true;
        need_launcher = true;
    }
    if need_launcher {
        if !available(core) {
            return Err(Error::conflict(
                "此备份需要原生下载器，请检查安装包内的 phuket-dl。",
            ));
        }
        plan.put(core, &target, content(core)?)?;
    }
    if migrated {
        plan.warnings
            .push("旧版下载命令已改用随包原生下载器，保留原下载参数。");
    }
    Ok(())
}
