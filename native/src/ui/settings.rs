use super::*;
#[derive(Default)]
pub(super) struct State {
    about: bool,
}
pub(super) fn show(app: &mut Studio, ui: &mut Ui) {
    const ORDER: [usize; 7] = [0, 1, 4, 3, 2, 5, 6];
    let mut selected = if app.tab == 1 {
        ORDER
            .iter()
            .position(|n| *n == app.extensions.tab)
            .unwrap_or_default()
    } else {
        7
    };
    if tabs(
        ui,
        &mut selected,
        &[
            "MCP 服务器",
            "系统提示词",
            "生图适配",
            "AI 直连下载",
            "Skills",
            "配置备份",
            "CC-Switch 导入",
            "偏好设置",
        ],
    ) {
        app.extensions.clear_sensitive();
        if selected == 7 {
            app.tab = 0;
            app.invalidate("updates");
        } else {
            app.tab = 1;
            app.extensions.tab = ORDER[selected];
        }
    }
    if app.tab == 1 {
        extensions::show(app, ui);
    } else {
        preferences(app, ui)
    }
}
fn preferences(app: &mut Studio, ui: &mut Ui) {
    let prefs = app.data("settings");
    if prefs.is_null() {
        app.feedback(ui, "settings");
        return;
    }
    let p = palette(ui);
    // 从左下角或搜索进入时直接展示更新，不依赖异步网络卡片加载后的滚动位置。
    if app.tab == 2 {
        section(ui, "软件更新");
        updates(app, ui);
        app.feedback(ui, "写入偏好");
        if button(ui, "返回常规偏好设置").clicked() {
            app.go_tab(Page::Settings, 0);
            return;
        }
        ui.add_space(5.);
    }
    section(ui, "外观与通用设置");
    ui.add_space(9.);
    card(ui, |ui| {
        ui.horizontal(|ui| {
            ui.label(RichText::new("外观").font(heading(13.)));
            if button(ui, "外观与壁纸")
                .on_hover_text("经典 / 磨砂玻璃 · 调整颜色与壁纸（Ctrl / ⌘ + ,）")
                .clicked()
            {
                app.appearance.open();
            }
            right(ui, |ui| {
                Frame::new()
                    .fill(p.faint)
                    .corner_radius(8.)
                    .inner_margin(3.)
                    .stroke(Stroke::new(1_f32, p.border))
                    .show(ui, |ui| {
                        ui.spacing_mut().item_spacing.x = 1.;
                        ui.spacing_mut().interact_size.y = 24.;
                        for (value, label) in
                            [("dark", "深色"), ("light", "浅色"), ("system", "跟随系统")]
                        {
                            let selected = app.theme == value;
                            let b =
                                Button::new(RichText::new(label).size(12.).color(if selected {
                                    p.text
                                } else {
                                    p.secondary()
                                }))
                                .fill(if selected {
                                    p.panel
                                } else {
                                    Color32::TRANSPARENT
                                })
                                .corner_radius(6.)
                                .stroke(if selected {
                                    Stroke::new(1_f32, p.strong_border())
                                } else {
                                    Stroke::NONE
                                });
                            if ui
                                .add(b)
                                .on_hover_cursor(egui::CursorIcon::PointingHand)
                                .clicked()
                                && !selected
                            {
                                app.apply_theme(value);
                                if !app.launch.demo {
                                    app.save_pref("theme", json!(value))
                                }
                            }
                        }
                    });
            });
        });
        ui.separator();
        ui.horizontal(|ui| {
            ui.vertical(|ui| {
                ui.spacing_mut().item_spacing.y = 3.;
                ui.label(RichText::new("切换前自动备份").font(heading(13.)));
                hint(ui, "写入配置文件前创建本地备份。");
            });
            right(ui, |ui| {
                let mut checked = prefs["backupBeforeSwitch"] != false;
                if toggle(ui, &mut checked, "") {
                    app.save_pref("backupBeforeSwitch", checked.into());
                }
            });
        });
        ui.separator();
        ui.horizontal(|ui| {
            ui.label(RichText::new("默认端点").font(heading(13.)));
            right(ui, |ui| {
                ui.label(RichText::new(crate::BASE_URL).monospace());
            });
        });
    });
    network::show(app, ui);
    if app.tab != 2 {
        section(ui, "软件更新");
        updates(app, ui);
        app.feedback(ui, "写入偏好");
    }
    card(ui, |ui| {
        ui.horizontal_wrapped(|ui| {
            let (r, _) = ui.allocate_exact_size(vec2(42., 42.), Sense::hover());
            shell::logo(ui, r.center(), 36.);
            ui.vertical(|ui| {
                section(ui, "Phuket Switch");
                hint(
                    ui,
                    &format!(
                        "原生版  v{VERSION}  ·  {} {}",
                        std::env::consts::OS,
                        std::env::consts::ARCH
                    ),
                );
            });
            right(ui, |ui| {
                if button(ui, "退出程序").clicked() {
                    app.request_quit()
                }
                if button(ui, "关于").clicked() {
                    app.settings.about = !app.settings.about;
                }
            });
        });
        if app.settings.about {
            hint(
                ui,
                "桌面原生控件、SQLite 存储和模型代理共用同一进程。操作涉及本机客户端的配置文件，请先预览再切换。",
            );
            if button(ui, "打开项目主页").clicked() {
                app.open_url("https://github.com/qazplm1208-tech/phuket-switch");
            }
            if button(ui, "复制本地数据目录").clicked() {
                ui.ctx().copy_text(app.core.data.display().to_string());
                app.notice("已复制数据目录。");
            }
        }
    });
}
fn updates(app: &mut Studio, ui: &mut Ui) {
    let p = palette(ui);
    app.load("updates", "/api/desktop/updates/state");
    let result = app.data("updates");
    let prefs = app.data("settings");
    for k in ["检查更新", "下载更新"] {
        if let Some(Ok(v)) = app.take_result(k) {
            app.put("updates", v);
            app.invalidate(k);
        }
        app.feedback(ui, k);
    }
    let mode = s(&result, "mode");
    let installable = mode == "nsis";
    let preview_build = VERSION.contains('-');
    let status = s(&result, "status");
    let running = matches!(status, "checking" | "downloading")
        || app.busy("检查更新")
        || app.busy("下载更新");
    card(ui, |ui| {
        ui.horizontal_wrapped(|ui| {
            section(ui, &format!("当前版本 v{VERSION}"));
            chip(
                ui,
                match mode {
                    "nsis" => "Windows 安装版",
                    "dmg" => "macOS",
                    "portable" => "Windows 便携版",
                    _ => "本地开发版",
                },
                p.accent,
            );
            right(ui, |ui| {
                if ui
                    .add_enabled_ui(!running && !app.launch.demo, |ui| {
                        primary(
                            ui,
                            if status == "downloaded" {
                                "重新检查"
                            } else {
                                "检查更新"
                            },
                        )
                    })
                    .inner
                    .clicked()
                {
                    app.request("检查更新", "POST", "/api/desktop/updates/check", json!({}))
                }
            });
        });
        if !s(&result, "checkedAt").is_empty() {
            hint(
                ui,
                &format!("上次检查　{}", time_label(s(&result, "checkedAt"))),
            );
        }
        if !s(&result, "error").is_empty() {
            ui.colored_label(p.bad, s(&result, "error"));
            if ui.link("反馈更新问题").clicked() {
                app.feedback_box.open("interface");
            }
        }
        if !s(&result, "retryAt").is_empty() {
            hint(
                ui,
                &format!(
                    "{}将在 {} 重试。",
                    if result["retryOperation"] == "download" {
                        "更新下载"
                    } else {
                        "更新检查"
                    },
                    time_label(s(&result, "retryAt"))
                ),
            );
        }
        match status {
            "available" | "downloading" | "downloaded" | "not-available" => {
                ui.separator();
                if status == "not-available" {
                    ui.strong(if result["releaseName"].is_string() {
                        s(&result, "releaseName")
                    } else {
                        "已是当前通道的最新版本"
                    });
                } else {
                    section(ui, &format!("发现新版本 v{}", s(&result, "latestVersion")));
                }
                if status == "downloading" {
                    let progress = &result["progress"];
                    let percent = progress["percent"].as_f64().unwrap_or(0.);
                    let mb = |k: &str| progress[k].as_f64().unwrap_or(0.) / 1_000_000.;
                    ui.add(
                        egui::ProgressBar::new(percent as f32 / 100.)
                            .fill(p.primary)
                            .show_percentage(),
                    );
                    hint(
                        ui,
                        &format!(
                            "{}{}  {:.1} / {:.1} MB  ·  {:.2} MB/s",
                            if progress["resumed"] == true {
                                "断点续传 · "
                            } else {
                                ""
                            },
                            if progress["differential"] == true {
                                "差分合成"
                            } else {
                                "下载中"
                            },
                            mb("transferred"),
                            mb("total"),
                            mb("bytesPerSecond")
                        ),
                    );
                }
                let ready = s(&result, "readyVersion");
                if !ready.is_empty() && status != "downloading" {
                    let action = if app.launch.isolated {
                        "隔离工作区不执行安装。"
                    } else if result["autoInstallOnQuit"] == true {
                        "将在正常退出时自动安装。"
                    } else {
                        "确认后才会退出并安装。"
                    };
                    hint(
                        ui,
                        &format!("v{ready} 已下载并通过校验，尚未安装。{action}"),
                    );
                    if ui
                        .add_enabled_ui(!running && !app.launch.isolated, |ui| {
                            primary(ui, format!("退出并安装 v{ready}"))
                        })
                        .inner
                        .clicked()
                    {
                        app.confirm(
                            "安装已验证的新版本",
                            &format!("将安装 v{ready}。正在进行的请求会被中断，请先完成本地任务。"),
                            "应用更新",
                            "POST",
                            "/api/desktop/updates/install",
                            json!({"version":ready,"confirm":true}),
                            "已确认安装，正在退出客户端。",
                            &[],
                        )
                    }
                    app.feedback(ui, "应用更新");
                }
                if status == "available" && !running {
                    if installable {
                        let partial = result["partialBytes"].as_u64().unwrap_or_default();
                        if partial > 0 {
                            hint(ui, &format!("已保留 {:.1} MB。", partial as f64 / 1e6));
                        }
                        if primary(
                            ui,
                            if partial > 0 {
                                "继续下载"
                            } else {
                                "立即下载"
                            },
                        )
                        .clicked()
                        {
                            app.request(
                                "下载更新",
                                "POST",
                                "/api/desktop/updates/download",
                                json!({}),
                            )
                        }
                    } else if primary(ui, "下载此平台版本").clicked() {
                        let download = s(&result, "downloadUrl");
                        app.open_url(if download.is_empty() {
                            s(&result, "releaseUrl")
                        } else {
                            download
                        });
                    }
                }
                if !s(&result, "releaseNotes").is_empty() {
                    ScrollArea::vertical()
                        .id_salt("更新说明")
                        .max_height(170.)
                        .show(ui, |ui| {
                            ui.label(s(&result, "releaseNotes"));
                        });
                }
            }
            "checking" => hint(ui, "正在获取正式发布信息…"),
            _ => {}
        }
    });
    card(ui, |ui| {
        hint(
            ui,
            if preview_build {
                "当前是原生预览版。只检查正式原生更新，不接收其他预览版或 1.x 更新。"
            } else {
                "只检查正式原生更新，不接收预览版或 1.x 更新。"
            },
        );
        if app.launch.isolated {
            hint(
                ui,
                if app.launch.preview {
                    "当前为 --preview 隔离体验，启动和运行期间均不自动检查更新，退出时不安装。"
                } else {
                    "当前为隔离工作区，不自动检查更新，也不执行安装。"
                },
            );
        }
        for (key, label) in [
            ("autoCheckUpdates", "启动后及每 4 小时自动检查更新"),
            ("autoSilentUpdate", "在后台自动下载并校验"),
        ] {
            if key == "autoSilentUpdate" && !installable
                || key == "autoCheckUpdates" && app.launch.isolated
            {
                continue;
            }
            let mut flag = prefs[key] != false;
            if toggle(ui, &mut flag, label) {
                app.save_pref(key, flag.into());
            }
        }
        if installable && !app.launch.isolated && !preview_build {
            let mut flag = prefs["autoInstallSignedUpdates"] == true;
            if ui
                .add_enabled_ui(prefs["autoSilentUpdate"] == true || flag, |ui| {
                    toggle(ui, &mut flag, "正常退出时自动安装同一发布者签名的正式更新")
                })
                .inner
            {
                if flag {
                    app.confirm("允许在退出时自动安装？","仅适用于已验证同一发布者签名的 Windows 当前用户正式安装版。预览版及未签名的更新仍需逐次确认。","写入偏好","PUT","/api/settings",json!({"autoInstallSignedUpdates":true}),"已启用签名更新自动安装。",&["settings","updates"]);
                } else {
                    app.save_pref("autoInstallSignedUpdates", false.into());
                }
            }
        }
        hint(
            ui,
            if installable && app.launch.isolated {
                "手动检查发现更新后，可按偏好下载和校验。请在正式工作区安装。"
            } else if installable && preview_build {
                "支持弱网重试与断点续传。从预览版升级到正式版需要逐次确认。"
            } else if installable {
                "支持弱网重试与断点续传。自动安装还需启用后台下载，并通过同一发布者签名和当前用户安装范围校验。"
            } else {
                "便携版和 macOS 只检查更新，需要手动替换程序。不会把旧版 Electron 安装包当作原生版。"
            },
        );
        if button(ui, "GitHub 发布页").clicked() {
            app.open_url("https://github.com/qazplm1208-tech/phuket-switch/releases")
        }
    });
}
