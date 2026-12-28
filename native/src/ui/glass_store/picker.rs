//! 原生选择器只返回本次操作的路径，不保留文件名，不调用外部脚本。
use std::path::PathBuf;

#[cfg(windows)]
pub(super) fn open() -> Result<Option<PathBuf>, String> {
    use std::{ffi::OsString, os::windows::ffi::OsStringExt};
    use windows_sys::Win32::UI::{
        Controls::Dialogs::*,
        WindowsAndMessaging::{GetForegroundWindow, GetWindowThreadProcessId},
    };

    let filter: Vec<u16> = "本机图片（PNG、JPEG）\0*.png;*.jpg;*.jpeg\0\0"
        .encode_utf16()
        .collect();
    let title: Vec<u16> = "选择本机壁纸\0".encode_utf16().collect();
    let mut path = vec![0u16; 32_768];
    let mut pid = 0;
    // 只把本进程的窗口当作所有者，切换到其他应用时不可禁用别人的窗口。
    let mut owner = unsafe { GetForegroundWindow() };
    if owner.is_null()
        || unsafe { GetWindowThreadProcessId(owner, &mut pid) } == 0
        || pid != std::process::id()
    {
        owner = std::ptr::null_mut();
    }
    let mut dialog = OPENFILENAMEW {
        lStructSize: size_of::<OPENFILENAMEW>() as u32,
        hwndOwner: owner,
        lpstrTitle: title.as_ptr(),
        lpstrFilter: filter.as_ptr(),
        nFilterIndex: 1,
        lpstrFile: path.as_mut_ptr(),
        nMaxFile: path.len() as u32,
        Flags: OFN_EXPLORER
            | OFN_FILEMUSTEXIST
            | OFN_PATHMUSTEXIST
            | OFN_HIDEREADONLY
            | OFN_DONTADDTORECENT
            | OFN_NOCHANGEDIR
            | OFN_NODEREFERENCELINKS
            | OFN_NONETWORKBUTTON,
        ..Default::default()
    };
    // 字符串与输出缓冲区在同步对话框返回前一直有效。
    if unsafe { GetOpenFileNameW(&mut dialog) } == 0 {
        return if unsafe { CommDlgExtendedError() } == 0 {
            Ok(None)
        } else {
            Err("无法打开本机图片选择器，请重试。".into())
        };
    }
    let n = path
        .iter()
        .position(|&v| v == 0)
        .ok_or("所选图片路径过长。")?;
    Ok(Some(OsString::from_wide(&path[..n]).into()))
}

#[cfg(target_os = "macos")]
pub(super) fn open() -> Result<Option<PathBuf>, String> {
    use objc2::MainThreadMarker;
    use objc2_app_kit::{NSModalResponseCancel, NSModalResponseOK, NSOpenPanel};
    use objc2_foundation::{NSArray, NSString};

    fn panel(main: MainThreadMarker) -> Result<Option<PathBuf>, String> {
        let p = NSOpenPanel::openPanel(main);
        p.setTitle(Some(&NSString::from_str("选择本机壁纸")));
        p.setAllowsMultipleSelection(false);
        p.setCanChooseDirectories(false);
        p.setCanChooseFiles(true);
        p.setCanCreateDirectories(false);
        p.setResolvesAliases(false);
        p.setAllowsOtherFileTypes(false);
        let types = NSArray::from_retained_slice(&["png", "jpg", "jpeg"].map(NSString::from_str));
        // 沿用当前 AppKit 离线依赖，在旧版 macOS 也支持扩展名筛选。文件内容另外严格校验。
        #[allow(deprecated)]
        p.setAllowedFileTypes(Some(&types));
        let result = p.runModal();
        if result == NSModalResponseCancel {
            return Ok(None);
        }
        if result != NSModalResponseOK {
            return Err("系统未能完成图片选择。".into());
        }
        let url = p.URL().ok_or("未能取得所选图片。")?;
        if !url.isFileURL()
            || url.host().is_some_and(|host| {
                let text = host.to_string();
                !text.is_empty() && !text.eq_ignore_ascii_case("localhost")
            })
        {
            return Err("只能选择本机图片。".into());
        }
        url.to_file_path()
            .map(Some)
            .ok_or_else(|| "所选图片路径无法读取。".into())
    }

    // AppKit 面板必须在主线程运行。只有面板切回主线程，读盘、解码与模糊仍由工作线程处理。
    if let Some(main) = MainThreadMarker::new() {
        return panel(main);
    }
    let mut result = Err("无法打开本机图片选择器。".into());
    dispatch2::DispatchQueue::main().exec_sync(|| {
        if let Some(main) = MainThreadMarker::new() {
            result = panel(main);
        }
    });
    result
}

#[cfg(not(any(windows, target_os = "macos")))]
pub(super) fn open() -> Result<Option<PathBuf>, String> {
    Err("此平台暂不支持原生壁纸选择器。".into())
}
