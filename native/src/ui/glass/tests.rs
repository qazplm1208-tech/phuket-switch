//! 外观仅使用临时数据目录和合成颜色，测试不打开系统选图器。
use super::*;

#[test]
fn hex_and_cover_keep_color_ratio_and_crop_bounds() {
    assert_eq!(editor::parse_hex(" #eeF3fa "), Some([238, 243, 250]));
    assert_eq!(editor::hex([93, 97, 203]), "#5D61CB");
    for invalid in ["#ee", "GG00FF", "#11?#11", "##123456", "测试", "0000000"] {
        assert!(editor::parse_hex(invalid).is_none());
    }
    for screen in [vec2(920., 620.), vec2(1280., 820.), vec2(620., 920.)] {
        for source in [vec2(1920., 1080.), vec2(800., 1200.), screen] {
            for focus in [0., 0.5, 1.] {
                let prefs = GlassPrefs {
                    focus_x: focus,
                    focus_y: focus,
                    ..GlassPrefs::default()
                };
                let crop = render::crop(source, screen, prefs);
                assert!(crop.left() >= 0. && crop.top() >= 0.);
                assert!(crop.right() <= 1.0001 && crop.bottom() <= 1.0001);
                let shown = crop.size() * source;
                assert!((shown.x / shown.y - screen.x / screen.y).abs() < 0.0001);
                assert!((crop.width().max(crop.height()) - 1.).abs() < 0.0001);
            }
        }
    }
}

#[test]
fn stale_reply_cannot_replace_a_new_edit_or_clear_a_saved_image() {
    let ctx = egui::Context::default();
    let mut a = Appearance::default();
    a.saved.prefs.wallpaper = WallpaperSource::Custom;
    a.open();
    a.draft.as_mut().unwrap().remove = true;
    let (send, recv) = mpsc::channel();
    a.work = Some((Work::Read, recv));
    a.cancel();
    a.open();
    assert!(send.send(Err("迟到的结果".to_string())).is_err());
    a.poll(&ctx);
    let draft = a.draft.as_ref().unwrap();
    assert_eq!(draft.look.prefs.wallpaper, WallpaperSource::Custom);
    assert!(!draft.remove && draft.warning.is_none());
    let (send, recv) = mpsc::channel();
    a.work = Some((Work::Save, recv));
    a.cancel();
    assert!(a.is_open());
    send.send(Err("本机副本保存失败".to_string())).unwrap();
    a.poll(&ctx);
    assert_eq!(
        a.draft.as_ref().unwrap().warning.as_deref(),
        Some("本机副本保存失败")
    );
    assert_eq!(a.saved.prefs.wallpaper, WallpaperSource::Custom);
}

#[test]
fn cancelled_system_picker_keeps_the_current_preview() {
    let mut a = Appearance::default();
    a.open();
    let draft = a.draft.as_mut().unwrap();
    draft.look.prefs.enabled = true;
    draft.look.prefs.wallpaper = WallpaperSource::Dragon;
    let original = draft.look.prefs;
    let (send, recv) = mpsc::channel();
    a.work = Some((Work::Pick, recv));
    send.send(Ok(Reply::Picked(None))).unwrap();
    a.poll(&egui::Context::default());
    assert_eq!(a.draft.as_ref().unwrap().look.prefs, original);
    assert_eq!(a.saved.prefs, GlassPrefs::default());
}
