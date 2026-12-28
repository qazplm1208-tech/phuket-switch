//! 每个数据目录只对应一个原生窗口。重复启动只发送固定的“显示”指令，
//! 不接收命令行、网址、凭据或文件，不借用用户的模型/管理端口。
use std::path::Path;
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
use std::time::Duration;
use tokio_util::sync::CancellationToken;

const SHOW: &[u8; 4] = b"SHOW";

/// 隐藏的窗口在某些平台不再接收绘制事件，仅向 egui 投递重绘无法重新打开。
/// 先通知窗口所属线程显示本应用自己的窗口，下一帧再恢复视图状态。
#[derive(Clone, Copy, Default)]
pub(super) struct Window {
    #[cfg(windows)]
    hwnd: Option<isize>,
}
impl Window {
    pub(super) fn capture(cc: &eframe::CreationContext<'_>) -> Self {
        #[cfg(windows)]
        {
            use raw_window_handle::{HasWindowHandle, RawWindowHandle};
            if let Ok(handle) = cc.window_handle()
                && let RawWindowHandle::Win32(win) = handle.as_raw()
            {
                return Self {
                    hwnd: Some(win.hwnd.get()),
                };
            }
        }
        let _ = cc;
        Self::default()
    }
    #[cfg(windows)]
    fn owned_hwnd(self) -> Option<windows_sys::Win32::Foundation::HWND> {
        use windows_sys::Win32::UI::WindowsAndMessaging::GetWindowThreadProcessId;
        let hwnd = self.hwnd? as windows_sys::Win32::Foundation::HWND;
        let mut pid = 0;
        // 退出时句柄可能已销毁或被复用，只允许通知本进程的窗口。
        let thread = unsafe { GetWindowThreadProcessId(hwnd, &mut pid) };
        (thread != 0 && pid == std::process::id()).then_some(hwnd)
    }
    #[cfg(windows)]
    pub(super) fn notify_hidden(self) -> bool {
        use windows_sys::Win32::UI::WindowsAndMessaging::{IsWindowVisible, PostMessageW, WM_NULL};
        if let Some(hwnd) = self.owned_hwnd() {
            // 隐藏时 egui 可能合并掉新的重绘请求。只唤醒消息队列，不激活窗口或要求绘制。
            unsafe {
                if IsWindowVisible(hwnd) == 0 {
                    return PostMessageW(hwnd, WM_NULL, 0, 0) != 0;
                }
            }
        }
        false
    }
    pub(super) fn show(self, ctx: &egui::Context) {
        #[cfg(windows)]
        if let Some(hwnd) = self.owned_hwnd() {
            use windows_sys::Win32::UI::WindowsAndMessaging::*;
            unsafe {
                if IsIconic(hwnd) != 0 {
                    ShowWindowAsync(hwnd, SW_RESTORE);
                } else if IsWindowVisible(hwnd) == 0 {
                    ShowWindowAsync(hwnd, SW_SHOW);
                }
            }
        }
        #[cfg(all(target_os = "macos", not(test)))]
        dispatch2::DispatchQueue::main().exec_async(|| {
            let Some(main) = objc2::MainThreadMarker::new() else {
                return;
            };
            let app = objc2_app_kit::NSApplication::sharedApplication(main);
            for window in &app.windows() {
                if window.title().to_string() == "Phuket Switch · 原生工作台" {
                    if window.isMiniaturized() {
                        window.deminiaturize(None);
                    }
                    window.makeKeyAndOrderFront(None);
                    app.activate();
                    break;
                }
            }
        });
        ctx.send_viewport_cmd(egui::ViewportCommand::Visible(true));
        ctx.request_repaint();
    }
}

// 只管理 eframe 创建的本进程主窗。没有可读的初始偏好时绝不尝试写入。
#[cfg(windows)]
pub(super) struct WindowCorners {
    handle: isize,
    initial: i32,
    last_request: i32,
}

#[cfg(windows)]
impl WindowCorners {
    fn own_window(handle: isize) -> Option<windows_sys::Win32::Foundation::HWND> {
        use windows_sys::Win32::UI::WindowsAndMessaging::GetWindowThreadProcessId;
        let hwnd = handle as windows_sys::Win32::Foundation::HWND;
        let mut pid = 0;
        // 进程号写入当前栈帧的有效变量；失效或已被复用的句柄不作处理。
        let thread = unsafe { GetWindowThreadProcessId(hwnd, &mut pid) };
        (thread != 0 && pid == std::process::id()).then_some(hwnd)
    }

    pub(super) fn capture(window: Window) -> Option<Self> {
        use windows_sys::Win32::Graphics::Dwm::*;
        let handle = window.hwnd?;
        let hwnd = Self::own_window(handle)?;
        let mut initial: DWM_WINDOW_CORNER_PREFERENCE = DWMWCP_DEFAULT;
        // 缓冲区与 DWM 枚举大小一致，系统不支持此属性时保留现有外窗。
        let result = unsafe {
            DwmGetWindowAttribute(
                hwnd,
                DWMWA_WINDOW_CORNER_PREFERENCE as u32,
                std::ptr::addr_of_mut!(initial).cast(),
                std::mem::size_of_val(&initial) as u32,
            )
        };
        (result >= 0).then_some(Self {
            handle,
            initial,
            last_request: initial,
        })
    }

    fn preference(initial: i32, radius: Option<f32>) -> i32 {
        use windows_sys::Win32::Graphics::Dwm::*;
        match radius {
            None => initial,
            Some(r) if r < 0.5 => DWMWCP_DONOTROUND,
            Some(r) if r <= 10. => DWMWCP_ROUNDSMALL,
            Some(_) => DWMWCP_ROUND,
        }
    }

    pub(super) fn sync(&mut self, radius: Option<f32>) {
        use windows_sys::Win32::Graphics::Dwm::*;
        let desired = Self::preference(self.initial, radius);
        if self.last_request == desired {
            return;
        }
        // 失败也记住请求档位，防止每帧重试。不改窗口透明度或命中区域。
        self.last_request = desired;
        if let Some(hwnd) = Self::own_window(self.handle) {
            // 属性只读取本次调用期间有效的枚举值，不持有 Rust 侧指针。
            unsafe {
                DwmSetWindowAttribute(
                    hwnd,
                    DWMWA_WINDOW_CORNER_PREFERENCE as u32,
                    std::ptr::addr_of!(desired).cast(),
                    std::mem::size_of_val(&desired) as u32,
                );
            }
        }
    }
}

#[cfg(all(test, windows))]
#[test]
fn window_corner_choice_respects_original_and_three_material_sizes() {
    use windows_sys::Win32::Graphics::Dwm::*;
    let choose = |r| WindowCorners::preference(DWMWCP_ROUNDSMALL, r);
    assert_eq!(choose(None), DWMWCP_ROUNDSMALL);
    assert_eq!(choose(Some(0.)), DWMWCP_DONOTROUND);
    assert_eq!(choose(Some(8.)), DWMWCP_ROUNDSMALL);
    assert_eq!(choose(Some(10.)), DWMWCP_ROUNDSMALL);
    assert_eq!(choose(Some(16.)), DWMWCP_ROUND);
    assert_eq!(choose(Some(28.)), DWMWCP_ROUND);
    assert!(WindowCorners::capture(Window::default()).is_none());
}

pub(super) fn listen(
    ctx: &egui::Context,
    window: Window,
    data: &Path,
    cancel: CancellationToken,
) -> Arc<AtomicBool> {
    let signal = Arc::new(AtomicBool::new(false));
    let flag = signal.clone();
    let ctx = ctx.clone();
    let path = data.to_owned();
    tokio::spawn(async move {
        let open = || {
            flag.store(true, Ordering::Release);
            window.show(&ctx);
        };
        let _ = platform::serve(&path, open, cancel.clone()).await;
        #[cfg(windows)]
        {
            cancel.cancelled().await;
            if !window.notify_hidden() {
                ctx.request_repaint();
            }
        }
    });
    signal
}

pub async fn wake(data: &Path) -> bool {
    if !data.is_dir() {
        return false;
    }
    for i in 0..6 {
        if i != 0 {
            tokio::time::sleep(Duration::from_millis(60)).await;
        }
        let result = tokio::time::timeout(Duration::from_millis(300), platform::send(data)).await;
        match result {
            Ok(Ok(())) => return true,
            Err(_) => return false,
            _ => {}
        }
    }
    false
}

#[cfg(windows)]
mod platform {
    use super::*;
    use sha2::{Digest, Sha256};
    use tokio::{
        io::{AsyncReadExt, AsyncWriteExt},
        net::windows::named_pipe::{ClientOptions, ServerOptions},
    };

    fn name(data: &Path) -> std::io::Result<String> {
        use std::os::windows::ffi::OsStrExt;
        let key: Vec<_> = data
            .canonicalize()?
            .as_os_str()
            .encode_wide()
            .flat_map(u16::to_le_bytes)
            .collect();
        Ok(format!(
            r"\\.\pipe\PhuketSwitch.Native.{}",
            hex::encode(&Sha256::digest(&key)[..20])
        ))
    }
    pub async fn serve(
        data: &Path,
        open: impl Fn(),
        cancel: CancellationToken,
    ) -> std::io::Result<()> {
        let mut pipe = ServerOptions::new()
            .reject_remote_clients(true)
            .first_pipe_instance(true)
            .max_instances(1)
            .create(name(data)?)?;
        loop {
            tokio::select! {_=cancel.cancelled()=>return Ok(()),result=pipe.connect()=>result?}
            let mut buf = [0; 4];
            let command =
                tokio::time::timeout(Duration::from_millis(500), pipe.read_exact(&mut buf)).await;
            if matches!(command, Ok(Ok(_))) && &buf == SHOW {
                open();
                let _ = pipe.write_all(b"1").await;
                // 等对端确认已读，不在 DisconnectNamedPipe 时抛弃尚未到达的回执。
                let _ = tokio::time::timeout(Duration::from_millis(250), pipe.read_u8()).await;
            }
            let _ = pipe.disconnect();
        }
    }
    pub async fn send(data: &Path) -> std::io::Result<()> {
        let mut pipe = ClientOptions::new().open(name(data)?)?;
        pipe.write_all(SHOW).await?;
        if pipe.read_u8().await? != b'1' {
            return Err(std::io::ErrorKind::InvalidData.into());
        }
        let _ = pipe.write_all(b".").await;
        Ok(())
    }
}

#[cfg(unix)]
mod platform {
    use super::*;
    use std::os::unix::fs::{FileTypeExt, PermissionsExt};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::{UnixListener, UnixStream};

    pub async fn serve(
        data: &Path,
        open: impl Fn(),
        cancel: CancellationToken,
    ) -> std::io::Result<()> {
        let path = data.join("native-window.sock");
        // 调用方已经持有目录独占锁，只清理本应用留下的本地套接字。
        if let Ok(st) = path.symlink_metadata()
            && st.file_type().is_socket()
        {
            std::fs::remove_file(&path)?;
        }
        let listener = UnixListener::bind(&path)?;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600))?;
        loop {
            let (mut stream, _) =
                tokio::select! {_=cancel.cancelled()=>break,v=listener.accept()=>v?};
            let mut buf = [0; 4];
            if matches!(
                tokio::time::timeout(Duration::from_millis(300), stream.read_exact(&mut buf)).await,
                Ok(Ok(_))
            ) && &buf == SHOW
            {
                open();
                let _ = stream.write_all(b"1").await;
            }
        }
        let _ = std::fs::remove_file(path);
        Ok(())
    }
    pub async fn send(data: &Path) -> std::io::Result<()> {
        let mut stream = UnixStream::connect(data.join("native-window.sock")).await?;
        stream.write_all(SHOW).await?;
        if stream.read_u8().await? != b'1' {
            return Err(std::io::ErrorKind::InvalidData.into());
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn window_signal_is_scoped_to_its_profile() {
        #[cfg(not(unix))]
        let root =
            tempfile::tempdir_in(std::env::current_exe().unwrap().parent().unwrap()).unwrap();
        // Darwin 的套接字路径有长度上限，不将 Cargo 的长目标目录用作该项测试前缀。
        #[cfg(unix)]
        let root = tempfile::tempdir_in("/tmp").unwrap();
        #[cfg(unix)]
        let separate = tempfile::tempdir_in("/tmp").unwrap();
        #[cfg(not(unix))]
        let separate =
            tempfile::tempdir_in(std::env::current_exe().unwrap().parent().unwrap()).unwrap();
        let cancel = CancellationToken::new();
        let flag = listen(
            &egui::Context::default(),
            Window::default(),
            root.path(),
            cancel.clone(),
        );
        assert!(wake(root.path()).await);
        assert!(flag.swap(false, Ordering::AcqRel));
        assert!(platform::send(separate.path()).await.is_err());
        assert!(!flag.load(Ordering::Acquire));
        assert!(wake(root.path()).await);
        assert!(flag.load(Ordering::Acquire));
        cancel.cancel();
    }
}
