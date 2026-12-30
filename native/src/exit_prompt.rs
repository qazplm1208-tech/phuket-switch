//! 仅用于服务已停止、主窗口已销毁、仍有本机请求日志未保存时的退出选择。

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LogExitChoice {
    Retry,
    ConfirmLeave,
}

struct Prompt {
    title: &'static str,
    body: &'static str,
    leave: &'static str,
}

const RETRY: &str = "重试保存";
const UNSAVED: Prompt = Prompt {
    title: "Phuket Switch · 本机请求日志未保存",
    body: "服务已停止，部分本机请求日志尚未保存。\n\n请检查磁盘空间、文件占用和写入权限。\n重试只保存日志，不会重新发送请求或恢复服务。",
    leave: "放弃保存并退出…",
};
const CONFIRM: Prompt = Prompt {
    title: "Phuket Switch · 确认放弃保存并退出？",
    body: "服务已停止。现在退出会丢失尚未保存的本机请求日志，无法恢复。\n\n重试只保存日志，不会重新发送请求或恢复服务。",
    leave: "确认放弃并退出",
};

/// 由桌面主线程同步调用。只询问选择，重试保存和退出都由持有原实例的调用方执行。
pub fn log_exit_choice(allow_dialog: bool) -> LogExitChoice {
    choose(allow_dialog, picked_leave)
}

fn choose(allow_dialog: bool, mut picked_leave: impl FnMut(&Prompt) -> bool) -> LogExitChoice {
    if allow_dialog && picked_leave(&UNSAVED) && picked_leave(&CONFIRM) {
        LogExitChoice::ConfirmLeave
    } else {
        LogExitChoice::Retry
    }
}

#[cfg(windows)]
fn picked_leave(prompt: &Prompt) -> bool {
    use std::ptr::{null, null_mut};
    use windows_sys::Win32::{
        Foundation::{HWND, LPARAM, WPARAM},
        System::LibraryLoader::GetModuleHandleW,
        UI::WindowsAndMessaging::*,
    };

    unsafe extern "system" fn handle(hwnd: HWND, msg: u32, w: WPARAM, l: LPARAM) -> isize {
        let result = match msg {
            WM_INITDIALOG => return 1,
            WM_CLOSE => IDCANCEL,
            WM_COMMAND if w == IDOK as usize || w == IDCANCEL as usize => IDCANCEL,
            // 只有危险按钮自身的点击通知有效；失焦等通知的高位不为零。
            WM_COMMAND
                if w == IDYES as usize
                    && l != 0
                    && l as HWND == unsafe { GetDlgItem(hwnd, IDYES) } =>
            {
                IDYES
            }
            _ => return 0,
        };
        unsafe { EndDialog(hwnd, result as isize) };
        1
    }

    // 使用系统对话框管理器和标准控件，不依赖主窗、磁盘资源或公共控件版本。
    let wide = |s: &str| s.encode_utf16().chain([0]).collect::<Vec<_>>();
    let flags =
        WS_POPUP | WS_CAPTION | WS_SYSMENU | (DS_CENTER | DS_MODALFRAME | DS_SETFONT) as u32;
    // 标准 DLGTEMPLATE：样式、扩展样式、控件数、位置及大小、空菜单与默认类。
    let mut words = vec![
        flags as u16,
        (flags >> 16) as u16,
        0,
        0,
        3,
        0,
        0,
        288,
        100,
        0,
        0,
    ];
    words.extend(wide(prompt.title));
    words.push(9);
    words.extend(wide("MS Shell Dlg 2"));
    // 对话框单位随字体缩放；预定义的静态文字类为 0x82，按钮类为 0x80。
    for (class, id, style, rect, label) in [
        (0x82, u16::MAX, 0, [12, 10, 264, 60], prompt.body),
        (
            0x80,
            IDOK as u16,
            WS_TABSTOP | BS_DEFPUSHBUTTON as u32,
            [100, 72, 78, 18],
            RETRY,
        ),
        (
            0x80,
            IDYES as u16,
            WS_TABSTOP,
            [184, 72, 92, 18],
            prompt.leave,
        ),
    ] {
        // 每个 DLGITEMTEMPLATE 和模板首地址均须按四字节对齐。
        if words.len() % 2 != 0 {
            words.push(0);
        }
        let style = style | WS_CHILD | WS_VISIBLE;
        words.extend([style as u16, (style >> 16) as u16, 0, 0]);
        words.extend(rect);
        words.extend([id, 0xffff, class]);
        words.extend(wide(&label.replace('\n', "\r\n")));
        words.push(0);
    }
    let template: Vec<u32> = words
        .chunks(2)
        .map(|pair| u32::from(pair[0]) | (u32::from(*pair.get(1).unwrap_or(&0)) << 16))
        .collect();
    // 模板由本函数持有到同步对话框返回；不向已销毁的窗口发送消息。
    let result = unsafe {
        DialogBoxIndirectParamW(
            GetModuleHandleW(null()),
            template.as_ptr().cast(),
            null_mut(),
            Some(handle),
            0,
        )
    };
    if result != -1 && result != 0 {
        return result == IDYES as isize;
    }

    // 创建失败才用系统消息框。默认“否”，取消和接口错误也都回到重试。
    let body = format!(
        "{}\n\n是：{}\n否或取消：{}",
        prompt.body, prompt.leave, RETRY
    );
    let style = MB_ICONWARNING | MB_YESNOCANCEL | MB_DEFBUTTON2 | MB_SETFOREGROUND;
    unsafe {
        MessageBoxW(
            null_mut(),
            wide(&body).as_ptr(),
            wide(prompt.title).as_ptr(),
            style,
        ) == IDYES
    }
}

#[cfg(target_os = "macos")]
fn picked_leave(prompt: &Prompt) -> bool {
    use objc2::{
        MainThreadMarker, msg_send,
        rc::{Retained, autoreleasepool},
        runtime::{AnyClass, AnyObject},
    };
    use objc2_app_kit::{NSApplication, NSModalResponse};
    use objc2_foundation::NSString;

    fn alert(prompt: &Prompt) -> Option<bool> {
        // 当前依赖未开启 NSAlert 的生成绑定。按 AppKit 的原型在主线程同步发送消息。
        let class = AnyClass::get(c"NSAlert")?;
        unsafe {
            let alert: Option<Retained<AnyObject>> = msg_send![class, new];
            let alert = alert?;
            let _: () = msg_send![&*alert, setMessageText: &*NSString::from_str(prompt.title)];
            let _: () = msg_send![&*alert, setInformativeText: &*NSString::from_str(prompt.body)];
            for (label, key) in [(RETRY, "\r"), (prompt.leave, "")] {
                let button: Option<Retained<AnyObject>> =
                    msg_send![&*alert, addButtonWithTitle: &*NSString::from_str(label)];
                let _: () = msg_send![&*button?, setKeyEquivalent: &*NSString::from_str(key)];
            }
            // NSAlertSecondButtonReturn；关闭、中止和其他未知响应均不是同意。
            let response: NSModalResponse = msg_send![&*alert, runModal];
            Some(response == 1001)
        }
    }

    let Some(main) = MainThreadMarker::new() else {
        return false;
    };
    autoreleasepool(|_| {
        let _app = NSApplication::sharedApplication(main);
        alert(prompt).unwrap_or_else(|| fallback(prompt))
    })
}

#[cfg(target_os = "macos")]
fn fallback(prompt: &Prompt) -> bool {
    use objc2::rc::Retained;
    use objc2_foundation::NSString;
    use std::{ffi::c_void, ptr::null};

    #[link(name = "CoreFoundation", kind = "framework")]
    unsafe extern "C" {
        fn CFUserNotificationDisplayAlert(
            timeout: f64,
            flags: usize,
            icon: *const c_void,
            sound: *const c_void,
            localization: *const c_void,
            title: *const c_void,
            body: *const c_void,
            default_button: *const c_void,
            alternate: *const c_void,
            other: *const c_void,
            response: *mut usize,
        ) -> i32;
    }

    // NSString 与 CFString 可桥接。保留所有字符串直至系统同步返回。
    let strings = [prompt.title, prompt.body, RETRY, "取消", prompt.leave].map(NSString::from_str);
    let [title, body, retry, cancel, leave] =
        strings.each_ref().map(|s| Retained::as_ptr(s).cast());
    let mut response = 0;
    let status = unsafe {
        CFUserNotificationDisplayAlert(
            0.0,
            2,
            null(),
            null(),
            null(),
            title,
            body,
            retry,
            cancel,
            leave,
            &mut response,
        )
    };
    // 默认和备用按钮都安全；必须成功且明确选择第三个按钮。
    status == 0 && response == 2
}

#[cfg(not(any(windows, target_os = "macos")))]
fn picked_leave(_: &Prompt) -> bool {
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn forbidden_never_prompts() {
        assert_eq!(log_exit_choice(false), LogExitChoice::Retry);
        assert_eq!(choose(false, |_| panic!("不应弹窗")), LogExitChoice::Retry);
    }

    #[test]
    fn only_two_explicit_choices_allow_loss() {
        for (first, second) in [(false, false), (false, true), (true, false), (true, true)] {
            let mut seen = Vec::new();
            let choice = choose(true, |p| {
                seen.push(p.leave);
                if seen.len() == 1 { first } else { second }
            });
            assert_eq!(seen[0], "放弃保存并退出…");
            assert_eq!(seen.len(), if first { 2 } else { 1 });
            if first {
                assert_eq!(seen[1], "确认放弃并退出");
            }
            assert_eq!(choice == LogExitChoice::ConfirmLeave, first && second);
        }
    }
}
