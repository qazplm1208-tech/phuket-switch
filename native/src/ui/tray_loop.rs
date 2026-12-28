//! Windows 隐藏窗口收不到常规重绘。eframe 0.33 在重绘到期后会切到 Poll，
//! 等绘制回调再切回 Wait。只在收进托盘时接管等待，其他事件照常交给 eframe。
use super::{Core, Launch, REPLY_BATCH, Studio, groups};
use eframe::{EframeWinitApplication, NativeOptions, UserEvent};
use std::{
    cell::{OnceCell, RefCell},
    time::{Duration, Instant},
};
use winit::{
    application::ApplicationHandler,
    event::{DeviceEvent, DeviceId, StartCause, WindowEvent},
    event_loop::{ActiveEventLoop, ControlFlow, EventLoop},
    window::WindowId,
};

// 绘制与事件分发在同一 UI 线程，隐藏时也能收取回执，不必为此渲染一帧。
struct Root<'a>(&'a RefCell<Studio>);

impl eframe::App for Root<'_> {
    fn update(&mut self, ctx: &egui::Context, frame: &mut eframe::Frame) {
        self.0.borrow_mut().update(ctx, frame);
    }

    fn raw_input_hook(&mut self, ctx: &egui::Context, input: &mut egui::RawInput) {
        self.0.borrow_mut().raw_input_hook(ctx, input);
    }

    fn clear_color(&self, visuals: &egui::Visuals) -> [f32; 4] {
        self.0.borrow().clear_color(visuals)
    }

    fn on_exit(&mut self, gl: Option<&eframe::glow::Context>) {
        let mut studio = self.0.borrow_mut();
        studio.on_exit(gl);
        // 根状态还由事件循环借用，托盘窗口仍需在 eframe 清理阶段销毁。
        studio.tray.take();
    }
}

struct Desktop<'a> {
    app: EframeWinitApplication<'a>,
    root: &'a OnceCell<RefCell<Studio>>,
}

impl Studio {
    pub(super) fn tray_wait(&mut self, now: Instant) -> Option<ControlFlow> {
        if !self.hidden {
            return None;
        }
        // 只有隔离验收设置 quit_after；普通托盘没有定时唤醒。
        let deadline = self
            .launch
            .quit_after
            .map(|s| self.started + Duration::from_secs(s));
        if self.core.shutdown.is_cancelled() || deadline.is_some_and(|at| now >= at) {
            self.quit = true;
        }
        let count = if self.quit { 0 } else { self.drain() };
        if self.quit {
            return Some(ControlFlow::WaitUntil(now));
        }
        if count != 0 {
            groups::privacy_tick(self);
            // 代理、档位变更可能在收起后才完成。仅补取被回执失效的本地状态。
            self.load("status", "/api/proxy/status");
            self.load("fast", "/api/fast-mode");
            if !self.busy("status") && !self.busy("fast") {
                self.update_tray();
            }
            if count == REPLY_BATCH
                && let Some(tray) = &self.tray
            {
                tray.window.notify_hidden();
            }
        }
        Some(deadline.map_or(ControlFlow::Wait, ControlFlow::WaitUntil))
    }
}

impl ApplicationHandler<UserEvent> for Desktop<'_> {
    fn about_to_wait(&mut self, el: &ActiveEventLoop) {
        self.app.about_to_wait(el);
        if !el.exiting()
            && let Some(root) = self.root.get()
        {
            let mut studio = root.borrow_mut();
            if let Some(flow) = studio.tray_wait(Instant::now()) {
                // Windows 在此回调之后才检查退出码，退出时不能再无限等待。
                el.set_control_flow(flow);
                if studio.quit {
                    el.exit();
                }
            }
        }
    }

    fn new_events(&mut self, el: &ActiveEventLoop, cause: StartCause) {
        self.app.new_events(el, cause);
    }
    fn resumed(&mut self, el: &ActiveEventLoop) {
        self.app.resumed(el);
    }
    fn window_event(&mut self, el: &ActiveEventLoop, id: WindowId, e: WindowEvent) {
        self.app.window_event(el, id, e);
    }
    fn user_event(&mut self, el: &ActiveEventLoop, e: UserEvent) {
        self.app.user_event(el, e);
    }
    fn device_event(&mut self, el: &ActiveEventLoop, id: DeviceId, e: DeviceEvent) {
        self.app.device_event(el, id, e);
    }
    fn suspended(&mut self, el: &ActiveEventLoop) {
        self.app.suspended(el);
    }
    fn memory_warning(&mut self, el: &ActiveEventLoop) {
        self.app.memory_warning(el);
    }
    fn exiting(&mut self, el: &ActiveEventLoop) {
        self.app.exiting(el);
    }
}

pub(super) fn run(core: Core, launch: Launch, options: NativeOptions) -> eframe::Result {
    let event_loop = EventLoop::<UserEvent>::with_user_event().build()?;
    let root = &OnceCell::new();
    let app = eframe::create_native(
        "Phuket Switch",
        options,
        Box::new(move |cc| {
            let studio = root.get_or_init(|| RefCell::new(Studio::new(cc, core, launch)));
            Ok(Box::new(Root(studio)))
        }),
        &event_loop,
    );
    event_loop.run_app(&mut Desktop { app, root })?;
    if root.get().is_none() {
        return Err(eframe::Error::AppCreation("原生工作台初始化失败。".into()));
    }
    Ok(())
}
