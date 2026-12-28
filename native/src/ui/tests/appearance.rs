//! 在内存窗口里按中文控件名操作，不启动系统选图器，不使用真实账号。
use super::*;
use crate::ui::glass_store::{self, GlassPrefs, WallpaperSource};

async fn wait_ready(w: &mut Window) {
    tokio::time::timeout(Duration::from_secs(15), async {
        while !w.state.appearance.ready_to_capture() {
            w.idle();
            tokio::time::sleep(Duration::from_millis(8)).await;
        }
        w.idle();
    })
    .await
    .expect("外观加载未按时结束");
}

fn check_visible(w: &mut Window, title: &str) {
    let bounds = label(&w.idle(), title);
    assert!(
        Rect::from_min_size(Pos2::ZERO, w.size).contains_rect(bounds),
        "控件超出窗口：{title}"
    );
}

// 换行布局的段落包含前面控件的缩进。只点文字网格本身，不能点整个段落的中心。
fn press_link(w: &mut Window, title: &str) {
    fn find(shape: &egui::Shape, title: &str) -> Option<Rect> {
        match shape {
            egui::Shape::Text(text) if text.galley.text() == title => {
                Some(text.visual_bounding_rect())
            }
            egui::Shape::Vec(parts) => parts.iter().find_map(|part| find(part, title)),
            _ => None,
        }
    }
    let frame = w.idle();
    let point = frame
        .shapes
        .iter()
        .rev()
        .find_map(|item| {
            find(&item.shape, title)
                .map(|r| r.intersect(item.clip_rect))
                .filter(Rect::is_positive)
        })
        .unwrap_or_else(|| panic!("找不到可点击的链接：{title}"))
        .center();
    w.click(point.x, point.y);
}

fn saved(w: &Window) -> GlassPrefs {
    glass_store::load_prefs(&w.state.core.data).expect("读取隔离外观")
}

#[tokio::test]
async fn appearance_preview_cancel_apply_restore_and_keyboard() {
    let mut w = Window::open();
    w.size = vec2(920., 620.);
    wait_ready(&mut w).await;
    assert_eq!(saved(&w), GlassPrefs::default());
    assert!(glass::skin(&w.state.ctx).is_none());
    w.press_text("扩展与设置");
    w.press_text("偏好设置");
    w.press_text("外观与壁纸");
    w.press_text("磨砂玻璃");
    wait_ready(&mut w).await;
    for label in [
        "透明度",
        "模糊强度",
        "玻璃颜色",
        "强调色",
        "壁纸亮度",
        "应用",
        "取消",
    ] {
        check_visible(&mut w, label);
    }
    assert!(glass::skin(&w.state.ctx).is_some());
    assert_eq!(saved(&w), GlassPrefs::default());
    w.press_text("取消");
    assert!(glass::skin(&w.state.ctx).is_none());
    w.key(Key::Comma, Modifiers::COMMAND);
    assert!(w.state.appearance.is_open());
    w.press_text("磨砂玻璃");
    w.press_text("云上白龙守望者");
    wait_ready(&mut w).await;
    assert_eq!(saved(&w), GlassPrefs::default());
    w.press_text("应用");
    wait_ready(&mut w).await;
    assert!(!w.state.appearance.is_open());
    let stored = saved(&w);
    assert!(stored.enabled);
    assert_eq!(stored.wallpaper, WallpaperSource::Dragon);
    assert!((stored.opacity - 0.74).abs() < 0.00001);
    w.key(Key::Comma, Modifiers::COMMAND);
    w.press_text("无壁纸");
    w.key(Key::Escape, Modifiers::NONE);
    assert!(!w.state.appearance.is_open());
    assert_eq!(saved(&w), stored);
    w.key(Key::Comma, Modifiers::COMMAND);
    w.press_text("恢复默认");
    assert!(glass::skin(&w.state.ctx).is_none());
    assert_eq!(saved(&w), stored);
    w.press_text("应用");
    wait_ready(&mut w).await;
    assert_eq!(saved(&w), GlassPrefs::default());
    w.state.core.close().await;
}

fn geometry(w: &mut Window) -> Vec<(String, Rect)> {
    let frame = w.idle();
    let items = [
        "Providers",
        "客户端总览",
        "Claude Code",
        "Codex",
        "GPT Native",
        "Gemini CLI",
        "Antigravity CLI",
        "DeepSeek Harness",
        "Only Astra",
        "500K",
        "保存并同步到 Codex",
    ];
    let mut locations: Vec<_> = items
        .iter()
        .map(|title| ((*title).to_owned(), label(&frame, title)))
        .collect();
    locations.extend(
        texts(&frame)
            .into_iter()
            .filter(|(title, _)| title.contains("跨协议路由") || title.contains("接续 Codex 对话")),
    );
    assert!(locations.len() >= items.len() + 2);
    assert_eq!(locations[2].1.center().y, locations[4].1.center().y);
    assert!(locations[5].1.top() > locations[4].1.bottom());
    assert!(locations[10].1.bottom() <= w.size.y);
    locations
}

#[tokio::test]
async fn wallpaper_never_changes_grid_buttons_or_origin_at_both_sizes() {
    let mut w = Window::open();
    wait_ready(&mut w).await;
    for dark in [false, true] {
        w.state.apply_theme(if dark { "dark" } else { "light" });
        for size in [vec2(920., 620.), vec2(1280., 820.)] {
            w.size = size;
            w.state.appearance.open();
            w.idle();
            w.press_text("磨砂玻璃");
            w.press_text("无壁纸");
            w.press_text("应用");
            wait_ready(&mut w).await;
            let no_wallpaper = geometry(&mut w);
            w.state.appearance.open();
            w.idle();
            w.press_text("云上白龙守望者");
            wait_ready(&mut w).await;
            w.press_text("应用");
            wait_ready(&mut w).await;
            assert_eq!(saved(&w).wallpaper, WallpaperSource::Dragon);
            assert_eq!(
                geometry(&mut w),
                no_wallpaper,
                "切换壁纸后布局发生变化：{size:?} 深色={dark}"
            );
        }
    }
    w.state.core.close().await;
}

fn seed_saved_copy(data: &std::path::Path, source: WallpaperSource) -> (PathBuf, Vec<u8>) {
    use sha2::{Digest, Sha256};
    // 隔离目录的既有副本用应用图标模拟，不接触下载目录或系统文件选择器。
    let png = include_bytes!("../../../assets/icon.png");
    let prefs = GlassPrefs {
        wallpaper: source,
        enabled: true,
        ..Default::default()
    };
    let checksum: [u8; 32] = Sha256::digest(png).into();
    let meta = serde_json::to_vec(&json!({"prefs":prefs,"custom_sha256":checksum})).unwrap();
    let state = data.join("glass-preview/appearance.v1");
    let original = [
        b"PSGLS1\r\n".as_slice(),
        &(meta.len() as u32).to_le_bytes(),
        &meta,
        png,
    ]
    .concat();
    std::fs::create_dir_all(state.parent().unwrap()).unwrap();
    std::fs::write(&state, &original).unwrap();
    (state, original)
}

fn assert_no_restore_link(w: &mut Window) {
    assert!(
        texts(&w.idle())
            .iter()
            .all(|(text, _)| text != "使用已存的本机副本"),
        "没有本机副本时仍显示恢复入口"
    );
}

#[tokio::test]
async fn preview_saved_custom_without_using_system_picker() {
    let mut w = Window::open();
    w.size = vec2(920., 620.);
    wait_ready(&mut w).await;
    let data = &w.state.core.data;
    let (state, original) = seed_saved_copy(data, WallpaperSource::Custom);
    w.state.appearance = glass::Appearance::new(&w.state.ctx, data, false);
    wait_ready(&mut w).await;
    assert!(glass::skin(&w.state.ctx).is_some());
    let custom_layout = geometry(&mut w);
    w.key(Key::Comma, Modifiers::COMMAND);
    press_link(&mut w, "移除本机副本");
    check_visible(&mut w, "撤销移除");
    w.press_text("取消");
    assert_eq!(std::fs::read(&state).unwrap(), original);
    w.key(Key::Comma, Modifiers::COMMAND);
    w.press_text("无壁纸");
    w.press_text("应用");
    wait_ready(&mut w).await;
    assert_eq!(geometry(&mut w), custom_layout);
    assert_eq!(saved(&w).wallpaper, WallpaperSource::None);
    w.key(Key::Comma, Modifiers::COMMAND);
    check_visible(&mut w, "使用已存的本机副本");
    w.press_text("云上白龙守望者");
    wait_ready(&mut w).await;
    check_visible(&mut w, "使用已存的本机副本");
    w.press_text("取消");
    w.key(Key::Comma, Modifiers::COMMAND);
    press_link(&mut w, "使用已存的本机副本");
    wait_ready(&mut w).await;
    press_link(&mut w, "移除本机副本");
    w.press_text("应用");
    wait_ready(&mut w).await;
    assert!(
        glass_store::load_wallpaper(&w.state.core.data, WallpaperSource::Custom)
            .unwrap()
            .is_none()
    );
    w.key(Key::Comma, Modifiers::COMMAND);
    assert_no_restore_link(&mut w);
    w.press_text("取消");
    w.state.appearance = glass::Appearance::new(&w.state.ctx, &w.state.core.data, false);
    wait_ready(&mut w).await;
    w.key(Key::Comma, Modifiers::COMMAND);
    assert_no_restore_link(&mut w);
    w.press_text("取消");
    w.state.core.close().await;
}

#[tokio::test]
async fn damaged_image_can_be_removed_only_after_confirming_the_error() {
    let mut w = Window::open();
    w.size = vec2(920., 620.);
    wait_ready(&mut w).await;
    let data = &w.state.core.data;
    let (path, mut image) = seed_saved_copy(data, WallpaperSource::None);
    *image.last_mut().unwrap() ^= 1;
    std::fs::write(&path, &image).unwrap();
    assert!(glass_store::load_state(data).unwrap().1);
    let failure = glass_store::load_wallpaper(data, WallpaperSource::Custom)
        .err()
        .expect("损坏的图片不应通过摘要校验");
    w.state.appearance = glass::Appearance::new(&w.state.ctx, data, false);
    wait_ready(&mut w).await;
    for cancel in [true, false] {
        w.key(Key::Comma, Modifiers::COMMAND);
        press_link(&mut w, "使用已存的本机副本");
        wait_ready(&mut w).await;
        check_visible(&mut w, &failure);
        check_visible(&mut w, "取消");
        press_link(&mut w, "移除失效副本");
        check_visible(&mut w, "撤销移除");
        assert_eq!(std::fs::read(&path).unwrap(), image);
        if cancel {
            w.press_text("取消");
            assert_eq!(std::fs::read(&path).unwrap(), image);
        } else {
            w.press_text("应用");
            wait_ready(&mut w).await;
            assert!(!glass_store::load_state(&w.state.core.data).unwrap().1);
            w.key(Key::Comma, Modifiers::COMMAND);
            assert_no_restore_link(&mut w);
        }
    }
    w.state.core.close().await;
}

#[tokio::test]
async fn clean_profile_has_no_restore_link_and_transparency_does_not_change_blur() {
    let mut w = Window::open();
    w.size = vec2(920., 620.);
    wait_ready(&mut w).await;
    w.key(Key::Comma, Modifiers::COMMAND);
    w.press_text("磨砂玻璃");
    wait_ready(&mut w).await;
    assert_no_restore_link(&mut w);
    check_visible(&mut w, "取消");
    w.press_text("云上白龙守望者");
    wait_ready(&mut w).await;
    assert_no_restore_link(&mut w);
    w.press_text("无壁纸");
    let frame = w.idle();
    let start = label(&frame, "透明度");
    let end = label(&frame, "26%");
    w.click(end.left() - 32., start.center().y);
    w.press_text("应用");
    wait_ready(&mut w).await;
    let changed = saved(&w);
    assert!(changed.opacity < 0.3);
    assert_eq!(changed.blur, GlassPrefs::default().blur);
    assert_eq!(changed.brightness, 1.);
    assert_eq!(changed.tint, GlassPrefs::default().tint);
    w.state.core.close().await;
}

// 直接检查绘制后的控件边界。超椭圆的轮廓是闭合路径，圆角为零时保留普通矩形。
fn editor_button(frame: &egui::FullOutput, title: &str) -> (Rect, bool) {
    fn find(shape: &egui::Shape, at: Pos2) -> Option<(Rect, bool)> {
        let (bounds, curved) = match shape {
            egui::Shape::Path(path) if path.closed => (Rect::from_points(&path.points), true),
            egui::Shape::Rect(r) => (r.rect, r.corner_radius != CornerRadius::ZERO),
            egui::Shape::Vec(items) => return items.iter().find_map(|item| find(item, at)),
            _ => return None,
        };
        (bounds.contains(at) && (29.0..=34.).contains(&bounds.height()) && bounds.width() >= 40.)
            .then_some((bounds, curved))
    }
    let at = label(frame, title).center();
    frame
        .shapes
        .iter()
        .rev()
        .find_map(|item| find(&item.shape, at))
        .unwrap_or_else(|| panic!("未找到外观按钮轮廓：{title}"))
}

#[tokio::test]
async fn r2_panel_keeps_complete_rows_equal_right_edges_and_square_zero() {
    let mut w = Window::open();
    wait_ready(&mut w).await;
    for (size, dark, radius) in [
        (vec2(920., 620.), true, 16.),
        (vec2(1280., 820.), false, 0.),
        (vec2(920., 620.), false, 28.),
        (vec2(1280., 820.), true, 8.),
    ] {
        w.size = size;
        w.state.apply_theme(if dark { "dark" } else { "light" });
        let prefs = GlassPrefs {
            enabled: true,
            radius,
            wallpaper: WallpaperSource::Dragon,
            ..GlassPrefs::default()
        };
        glass_store::apply_prefs(&w.state.core.data, &prefs, None, false).unwrap();
        w.state.appearance = glass::Appearance::new(&w.state.ctx, &w.state.core.data, false);
        wait_ready(&mut w).await;
        w.key(Key::Comma, Modifiers::COMMAND);
        let frame = w.idle();
        let skin = glass::skin(&w.state.ctx).unwrap();
        if radius == 0. {
            assert_eq!(
                (skin.control_radius(), skin.radius(), skin.outer_radius()),
                (0., 0., 0.)
            );
        } else {
            assert!(skin.control_radius() < skin.radius() && skin.radius() < skin.outer_radius());
        }
        let (mode, rounded) = editor_button(&frame, "磨砂玻璃");
        let (picture, pick_rounded) = editor_button(&frame, "从本机选图…");
        let (apply, apply_rounded) = editor_button(&frame, "应用");
        assert_eq!([rounded, pick_rounded, apply_rounded], [radius != 0.; 3]);
        assert!((mode.right() - picture.right()).abs() < 1.25);
        assert!((picture.right() - apply.right()).abs() < 1.25);
        assert!((picture.top() - editor_button(&frame, "无壁纸").0.top()).abs() < 1.);
        for title in [
            "裁切焦点",
            "左右",
            "上下",
            "居中",
            "壁纸亮度",
            "应用",
            "取消",
        ] {
            let text = label(&frame, title);
            assert!(text.bottom() <= size.y, "{title} 超出窗口");
            assert!(
                frame.shapes.iter().any(|entry| {
                    matches!(&entry.shape, egui::Shape::Text(g) if g.galley.text() == title
                    && entry.clip_rect.expand(0.5).contains_rect(g.visual_bounding_rect()))
                }),
                "{title} 被裁切"
            );
        }
        w.press_text("取消");
        assert!(!w.state.appearance.is_open());
    }
    w.state.core.close().await;
}

// 顺着真正的 egui 悬停计时器检查每一帧，不直接构造提示或改变动画时长。
fn tooltip_paint(frame: &egui::FullOutput, name: &str) -> Option<(u8, f32, Rect)> {
    fn scan<'a>(shape: &'a egui::Shape, entries: &mut Vec<&'a egui::Shape>) {
        if let egui::Shape::Vec(items) = shape {
            for item in items {
                scan(item, entries);
            }
        } else {
            entries.push(shape);
        }
    }
    let mut entries = Vec::new();
    for entry in &frame.shapes {
        scan(&entry.shape, &mut entries);
    }
    for (index, shape) in entries.iter().enumerate().rev() {
        let egui::Shape::Text(text) = shape else {
            continue;
        };
        let label = text.galley.text();
        if !label.starts_with(name) || !label.contains('\n') {
            continue;
        }
        let bounds = text.visual_bounding_rect();
        let (alpha, plate) = entries[..index]
            .iter()
            .rev()
            .find_map(|part| {
                let (rect, fill) = match part {
                    egui::Shape::Rect(r) if r.blur_width == 0. => (r.rect, r.fill),
                    egui::Shape::Path(path) if path.closed => {
                        (Rect::from_points(&path.points), path.fill)
                    }
                    _ => return None,
                };
                (rect.contains_rect(bounds) && fill.a() > 0).then_some((fill.a(), rect))
            })
            .expect("提示文字出现时没有可识别的底板");
        return Some((
            alpha,
            text.opacity_factor * text.fallback_color.a() as f32 / 255.,
            plate,
        ));
    }
    None
}

#[tokio::test]
async fn r3_hover_keeps_the_backplate_opaque_before_text_on_every_frame() {
    let mut w = Window::open();
    w.size = vec2(1280., 820.);
    for (glass, dark, wallpaper) in [
        (false, false, WallpaperSource::None),
        (false, true, WallpaperSource::None),
        (true, false, WallpaperSource::None),
        (true, true, WallpaperSource::None),
        (true, false, WallpaperSource::Dragon),
        (true, true, WallpaperSource::Dragon),
    ] {
        w.state.apply_theme(if dark { "dark" } else { "light" });
        let prefs = GlassPrefs {
            enabled: glass,
            wallpaper,
            ..Default::default()
        };
        glass_store::apply_prefs(&w.state.core.data, &prefs, None, false).unwrap();
        w.state.appearance = glass::Appearance::new(&w.state.ctx, &w.state.core.data, false);
        wait_ready(&mut w).await;
        for size in [vec2(920., 620.), vec2(1280., 820.)] {
            w.size = size;
            for name in [
                "Claude Code",
                "Codex",
                "Antigravity CLI",
                "DeepSeek Harness",
            ] {
                let idle = w.idle();
                let center = label(&idle, name).center();
                let neighbors: Vec<_> = [
                    "Claude Code",
                    "Codex",
                    "GPT Native",
                    "Gemini CLI",
                    "Antigravity CLI",
                    "DeepSeek Harness",
                ]
                .into_iter()
                .filter(|other| *other != name)
                .map(|other| (other, label(&idle, other)))
                .collect();
                let account = label(&idle, "账号与对话").expand2(vec2(16., 7.));
                let mut plate_bounds = Rect::NOTHING;
                w.run(vec![Event::PointerMoved(center)]);
                let mut observed = Vec::new();
                for _ in 0..80 {
                    let frame = w.run(Vec::new());
                    if let Some((alpha, text, plate)) = tooltip_paint(&frame, name) {
                        assert_eq!(alpha, 255, "{name} 提示底板透出了下方文字");
                        assert!(text >= 0.99, "{name} 字色第一帧不清楚");
                        assert!(
                            !plate.intersects(account),
                            "{name} 截断账号入口：{plate:?} 与 {account:?}"
                        );
                        assert!(plate.contains(center), "{name} 提示没有留在来源卡片");
                        for &(other, bounds) in &neighbors {
                            assert_eq!(label(&frame, other), bounds, "悬停时发生重排");
                            assert!(
                                !plate.intersects(bounds),
                                "{name} 提示遮住了邻卡标题 {other}"
                            );
                        }
                        assert!(Rect::from_min_size(Pos2::ZERO, size).contains_rect(plate));
                        plate_bounds = plate;
                        observed.push(text);
                        if observed.len() >= 10 {
                            break;
                        }
                    }
                }
                println!(
                    "悬停 {name}，窗口={size:?}，玻璃={glass}，深色={dark}，背景={wallpaper:?}，底板={plate_bounds:?}，账号入口={account:?}；底板全程不透明，文字：{observed:.2?}"
                );
                assert_eq!(observed.len(), 10);
                assert!(observed.iter().all(|&t| t >= 0.99));
                w.run(vec![Event::PointerGone]);
                assert!(tooltip_paint(&w.idle(), name).is_none());
            }
        }
    }
    w.state.core.close().await;
}

#[tokio::test]
async fn r3_slider_track_is_clipped_independently_of_the_thumb() {
    let mut w = Window::open();
    wait_ready(&mut w).await;
    for (size, dark, radius) in [
        (vec2(920., 620.), true, 28.),
        (vec2(1280., 820.), false, 28.),
        (vec2(920., 620.), false, 0.),
        (vec2(1280., 820.), true, 16.),
    ] {
        w.size = size;
        w.state.apply_theme(if dark { "dark" } else { "light" });
        let prefs = GlassPrefs {
            enabled: true,
            radius,
            ..Default::default()
        };
        glass_store::apply_prefs(&w.state.core.data, &prefs, None, false).unwrap();
        w.state.appearance = glass::Appearance::new(&w.state.ctx, &w.state.core.data, false);
        wait_ready(&mut w).await;
        w.key(Key::Comma, Modifiers::COMMAND);
        let frame = w.idle();
        let name = label(&frame, "圆角");
        let rails = frame
            .shapes
            .iter()
            .filter_map(|entry| match &entry.shape {
                egui::Shape::Rect(r)
                    if (r.rect.center().y - name.center().y).abs() < 2.
                        && (r.rect.height() - 6.).abs() < 0.1 =>
                {
                    Some(r.rect)
                }
                _ => None,
            })
            .collect::<Vec<_>>();
        assert!(rails.len() >= 2, "缺少滑轨或进度段");
        assert!(
            rails[0].expand(0.01).contains_rect(rails[1]),
            "进度段超过滑轨"
        );
        let round = frame.shapes.iter().find_map(|entry| match &entry.shape {
            egui::Shape::Circle(c) if rails[0].contains(c.center) && c.radius > 5. => Some(c),
            _ => None,
        });
        assert_eq!(round.is_some(), radius != 0.);
        println!(
            "窗口={size:?}，半径={radius}，轨道右沿={:.2}，填色右沿={:.2}，圆形把手={}",
            rails[0].right(),
            rails[1].right(),
            round.is_some()
        );
        w.press_text("取消");
    }
    w.state.core.close().await;
}
