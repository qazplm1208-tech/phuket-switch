//! 托盘只在有交互时投递消息，不需要高频的后台计时器。
use super::*;
use tray_icon::{
    MouseButton, MouseButtonState, TrayIcon, TrayIconBuilder, TrayIconEvent,
    menu::{CheckMenuItem, Menu, MenuEvent, MenuItem, PredefinedMenuItem},
};

pub(super) struct NativeTray {
    _icon: TrayIcon,
    #[cfg(windows)]
    pub(super) window: instance::Window,
    toggle: MenuItem,
    speeds: Vec<CheckMenuItem>,
    rx: mpsc::Receiver<String>,
    status: (bool, u64, String),
}

impl NativeTray {
    pub(super) fn new(ctx: &egui::Context, window: instance::Window) -> Option<Self> {
        let menu = Menu::new();
        let open = MenuItem::with_id("open", "显示 Phuket Switch", true, None);
        let toggle = MenuItem::with_id("proxy", "启动本地代理", true, None);
        let update = MenuItem::with_id("updates", "软件更新", true, None);
        let quit = MenuItem::with_id("quit", "退出 Phuket Switch", true, None);
        menu.append_items(&[&open, &PredefinedMenuItem::separator()])
            .ok()?;
        let speeds = [
            ("standard", "标准速度"),
            ("fast", "Fast"),
            ("ultrafast", "UltraFast"),
        ]
        .iter()
        .map(|(id, t)| CheckMenuItem::with_id(*id, *t, true, false, None))
        .collect::<Vec<_>>();
        for item in &speeds {
            menu.append(item).ok()?;
        }
        menu.append_items(&[
            &PredefinedMenuItem::separator(),
            &toggle,
            &update,
            &PredefinedMenuItem::separator(),
            &quit,
        ])
        .ok()?;
        let (tx, rx) = mpsc::channel::<String>();
        let img = image::load_from_memory(include_bytes!("../../assets/icon.png"))
            .ok()?
            .resize_exact(32, 32, image::imageops::FilterType::Triangle)
            .into_rgba8();
        let icon = TrayIconBuilder::new()
            .with_menu(Box::new(menu))
            .with_tooltip("Phuket Switch")
            .with_menu_on_left_click(cfg!(target_os = "macos"))
            .with_icon(tray_icon::Icon::from_rgba(img.into_raw(), 32, 32).ok()?)
            .build()
            .ok()?;
        let show_tx = tx.clone();
        let wake = ctx.clone();
        #[cfg(target_os = "macos")]
        let _ = (
            &show_tx,
            &wake,
            &TrayIconEvent::receiver,
            &MouseButton::Left,
            &MouseButtonState::Up,
        );
        #[cfg(not(target_os = "macos"))]
        TrayIconEvent::set_event_handler(Some(move |ev| {
            if matches!(
                ev,
                TrayIconEvent::Click {
                    button: MouseButton::Left,
                    button_state: MouseButtonState::Up,
                    ..
                }
            ) {
                let _ = show_tx.send("open".into());
                window.show(&wake);
            }
        }));
        let wake = ctx.clone();
        MenuEvent::set_event_handler(Some(move |ev: MenuEvent| {
            let _ = tx.send(ev.id.0);
            window.show(&wake);
        }));
        Some(Self {
            _icon: icon,
            #[cfg(windows)]
            window,
            toggle,
            speeds,
            rx,
            status: (false, 0, String::new()),
        })
    }
    fn update(&mut self, running: bool, port: u64, speed: &str) {
        if self.status.0 == running && self.status.1 == port && self.status.2 == speed {
            return;
        }
        self.status = (running, port, speed.into());
        self.toggle.set_text(format!(
            "{}本地代理 · :{port}",
            if running { "停止" } else { "启动" }
        ));
        for (idx, mode) in ["standard", "fast", "ultrafast"].iter().enumerate() {
            self.speeds[idx].set_checked(*mode == speed);
        }
    }
}
impl Studio {
    pub(super) fn update_tray(&mut self) {
        let status = self.data("status");
        let fast = self.data("fast");
        let Some(tray) = self.tray.as_mut() else {
            return;
        };
        tray.update(
            status["running"] == true,
            status["settings"]["port"].as_u64().unwrap_or_default(),
            s(&fast, "speedMode"),
        );
    }
    pub(super) fn tray_events(&mut self) {
        self.update_tray();
        let Some(tray) = self.tray.as_mut() else {
            return;
        };
        let events = tray.rx.try_iter().collect::<Vec<_>>();
        if events.is_empty() {
            return;
        }
        tray.status.2.clear();
        for event in events {
            self.hidden = false;
            self.ctx
                .send_viewport_cmd(egui::ViewportCommand::Visible(true));
            self.ctx
                .send_viewport_cmd(egui::ViewportCommand::Minimized(false));
            self.ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
            match event.as_str() {
                "proxy" => self.toggle_proxy(),
                "updates" => self.go_tab(Page::Settings, 2),
                "quit" => self.request_quit(),
                mode @ ("standard" | "fast" | "ultrafast") => self.change_speed(mode),
                _ => self.refresh(),
            }
        }
    }
}
