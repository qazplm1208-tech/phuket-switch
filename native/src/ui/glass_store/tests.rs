use super::*;
use image::{ImageEncoder, Rgba, RgbaImage, codecs::jpeg::JpegEncoder};
use sha2::{Digest, Sha256};
use std::fs;

static SERIAL: Mutex<()> = Mutex::new(());

fn sandbox() -> (tempfile::TempDir, PathBuf) {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().canonicalize().unwrap();
    (tmp, root)
}

fn sample(w: u32, h: u32) -> Vec<u8> {
    let rgba = RgbaImage::from_fn(w, h, |x, y| {
        Rgba([x as u8, y as u8, if x > w / 2 { 255 } else { 0 }, 255])
    });
    pixels::encode(&rgba).unwrap()
}

fn pick(path: &Path) -> PendingImage {
    pick_with(|| Ok(Some(path.to_owned()))).unwrap().unwrap()
}

fn custom() -> GlassPrefs {
    GlassPrefs {
        enabled: true,
        opacity: 0.19,
        blur: 0.47,
        tint: [9, 20, 3],
        brightness: 1.42,
        accent: [50, 90, 77],
        radius: 3.5,
        focus_x: 0.82,
        focus_y: 0.1,
        wallpaper: WallpaperSource::Custom,
    }
}

#[test]
fn classic_is_default_and_images_can_cross_workers() {
    fn send_sync<T: Send + Sync>() {}
    send_sync::<Wallpaper>();
    send_sync::<PendingImage>();
    assert!(!GlassPrefs::default().enabled);
    assert_eq!(GlassPrefs::default().wallpaper, WallpaperSource::None);
    let (_tmp, data) = sandbox();
    let prefs = load_prefs(&data).unwrap();
    assert_eq!(prefs, GlassPrefs::default());
    assert_eq!(load_state(&data).unwrap(), (prefs, false));
    assert!(load_wallpaper(&data, prefs.wallpaper).unwrap().is_none());
    assert_eq!(fs::read_dir(&data).unwrap().count(), 0);
    assert_eq!(
        format!("{:x}", Sha256::digest(DRAGON)),
        "51445d3345e51c420d110ca374e8e9edb3bdfdb750755df369b5e6d5390ff9ba"
    );
}

#[test]
fn built_in_is_opt_in_and_does_not_create_a_custom_copy() {
    let (_tmp, data) = sandbox();
    let choice = GlassPrefs {
        enabled: true,
        wallpaper: WallpaperSource::Dragon,
        ..GlassPrefs::default()
    };
    let builtin = load_wallpaper(&data, choice.wallpaper).unwrap().unwrap();
    assert_eq!(builtin.sharp.dimensions(), (1586, 992));
    assert_eq!(builtin.blurred.dimensions(), (384, 240));
    assert_eq!(fs::read_dir(&data).unwrap().count(), 0);
    assert!(!apply_prefs(&data, &choice, None, false).unwrap());
    assert_eq!(load_state(&data).unwrap(), (choice, false));
    assert_eq!(load_prefs(&data).unwrap(), choice);
    assert!(
        load_wallpaper(&data, WallpaperSource::Custom)
            .unwrap()
            .is_none()
    );
    assert!(
        fs::metadata(data.join("glass-preview/appearance.v1"))
            .unwrap()
            .len()
            < 2048
    );
}

#[test]
fn concurrent_loads_keep_their_own_wallpaper_after_an_earlier_decode() {
    use std::sync::{Barrier, mpsc};
    use std::time::Duration;

    let (_a, first) = sandbox();
    let (_b, second) = sandbox();
    files::commit(&first, &custom(), Some(&sample(31, 17))).unwrap();
    files::commit(&second, &custom(), Some(&sample(19, 23))).unwrap();
    let start = Barrier::new(4);
    let (done, finished) = mpsc::channel();
    std::thread::scope(|scope| {
        // 模拟已取消预览的工作线程还没释放解码名额。新请求既不能失败，也不能并行解码。
        let previous = IMAGE_JOB.lock();
        let jobs = [
            (&first, WallpaperSource::Custom),
            (&second, WallpaperSource::Custom),
            (&first, WallpaperSource::Dragon),
        ]
        .map(|(data, source)| {
            let start = &start;
            let done = &done;
            scope.spawn(move || {
                start.wait();
                let result = load_wallpaper(data, source);
                done.send(()).unwrap();
                result.unwrap().unwrap().sharp.dimensions()
            })
        });
        start.wait();
        let early = finished.recv_timeout(Duration::from_millis(50));
        drop(previous);
        assert_eq!(early, Err(mpsc::RecvTimeoutError::Timeout));
        assert_eq!(
            jobs.map(|job| job.join().unwrap()),
            [(31, 17), (19, 23), (1586, 992)]
        );
    });
}

#[test]
fn save_only_excludes_the_same_data_directory_and_releases_on_drop() {
    let (tmp, first) = sandbox();
    let (_other, second) = sandbox();
    let original = GlassPrefs::default();
    let changed = GlassPrefs {
        opacity: 0.37,
        ..original
    };
    apply_prefs(&first, &original, None, false).unwrap();
    let saving = files::begin_save(&first).unwrap();
    // 同一临时目录的普通路径与规范路径必须共享占用标记，其他目录可同时提交。
    std::thread::scope(|scope| {
        let other = scope.spawn(|| apply_prefs(&second, &changed, None, false));
        assert_eq!(
            apply_prefs(tmp.path(), &changed, None, false).unwrap_err(),
            "正在保存外观，请稍后再试。"
        );
        other.join().unwrap().unwrap();
    });
    assert_eq!(load_prefs(&first).unwrap(), original);
    assert_eq!(load_prefs(&second).unwrap(), changed);
    drop(saving);
    apply_prefs(&first, &changed, None, false).unwrap();
    assert_eq!(load_prefs(&first).unwrap(), changed);
}

#[test]
fn draft_is_not_written_and_switching_sources_keeps_the_custom_copy() {
    let _guard = SERIAL.lock();
    let (_tmp, data) = sandbox();
    let src = data.join("合成原图.PNG");
    let state = data.join("glass-preview/appearance.v1");
    fs::write(&src, sample(600, 300)).unwrap();
    let first = pick(&src);
    assert_eq!(first.wallpaper.sharp.dimensions(), (600, 300));
    assert_eq!(first.wallpaper.blurred.dimensions(), (384, 192));
    assert!(!state.parent().unwrap().exists());
    let prefs = custom();
    assert_eq!(load_state(&data).unwrap(), (GlassPrefs::default(), false));
    assert!(apply_prefs(&data, &prefs, Some(&first), false).unwrap());
    assert_eq!(load_state(&data).unwrap(), (prefs, true));
    let saved = fs::read(&state).unwrap();
    assert_eq!(load_prefs(&data).unwrap(), prefs);
    fs::write(&src, sample(20, 20)).unwrap();
    let newer = pick(&src);
    assert!(pick_with(|| Ok(None)).unwrap().is_none());
    drop(newer);
    assert_eq!(load_state(&data).unwrap(), (prefs, true));
    assert_eq!(fs::read(&state).unwrap(), saved);
    fs::remove_file(&src).unwrap();
    for source in [
        WallpaperSource::Dragon,
        WallpaperSource::None,
        WallpaperSource::Custom,
    ] {
        let switched = GlassPrefs {
            wallpaper: source,
            ..prefs
        };
        assert!(apply_prefs(&data, &switched, None, false).unwrap());
        assert_eq!(load_state(&data).unwrap(), (switched, true));
        assert_eq!(load_prefs(&data).unwrap(), switched);
        let copy = load_wallpaper(&data, WallpaperSource::Custom)
            .unwrap()
            .unwrap();
        assert_eq!(copy.sharp.as_raw(), first.wallpaper.sharp.as_raw());
        assert_eq!(copy.blurred.as_raw(), first.wallpaper.blurred.as_raw());
    }
    // 经典主题仍可保留旧图。撤销移除后按原样应用，不得把旧图一并删掉。
    let classic = GlassPrefs::default();
    assert!(apply_prefs(&data, &classic, None, false).unwrap());
    assert_eq!(load_state(&data).unwrap(), (classic, true));
    assert!(apply_prefs(&data, &classic, None, false).unwrap());
    // 偏好相同但明确要求移除，不属于重复应用。
    assert!(!apply_prefs(&data, &classic, None, true).unwrap());
    assert_eq!(load_state(&data).unwrap(), (classic, false));
    assert!(
        load_wallpaper(&data, WallpaperSource::Custom)
            .unwrap()
            .is_none()
    );
    assert_eq!(fs::read_dir(state.parent().unwrap()).unwrap().count(), 1);
    assert!(fs::metadata(&state).unwrap().len() < 2048);
}

#[test]
fn replacing_copy_is_explicit_and_cannot_overwrite_an_external_link() {
    let _guard = SERIAL.lock();
    let (_tmp, data) = sandbox();
    let src = data.join("private.png");
    let state = data.join("glass-preview/appearance.v1");
    let alias = data.join("linked.bin");
    fs::write(&src, sample(75, 90)).unwrap();
    apply_prefs(&data, &custom(), Some(&pick(&src)), false).unwrap();
    fs::write(&src, sample(180, 96)).unwrap();
    let latest = pick(&src);
    let current = || {
        load_wallpaper(&data, WallpaperSource::Custom)
            .unwrap()
            .unwrap()
            .sharp
            .dimensions()
    };
    assert_eq!(current(), (75, 90));
    assert!(apply_prefs(&data, &custom(), Some(&latest), false).unwrap());
    assert_eq!(current(), (180, 96));
    fs::hard_link(&state, &alias).unwrap();
    let old = fs::read(&alias).unwrap();
    assert!(apply_prefs(&data, &GlassPrefs::default(), None, true).is_err());
    assert!(apply_prefs(&data, &custom(), Some(&latest), false).is_err());
    assert_eq!(fs::read(&state).unwrap(), old);
    assert_eq!(fs::read(&alias).unwrap(), old);
}

#[test]
fn jpeg_rotation_applied_once_and_no_source_metadata_in_copy() {
    let _guard = SERIAL.lock();
    let (_tmp, data) = sandbox();
    let mut src = Vec::new();
    let mut encoder = JpegEncoder::new_with_quality(&mut src, 85);
    // 方向 6（顺时针 90°）和特意放在尾部的合成敏感标记。
    let exif = b"II*\0\x08\0\0\0\x01\0\x12\x01\x03\0\x01\0\0\0\x06\0\0\0\0\0\0\0SYNTHETIC_META";
    encoder.set_exif_metadata(exif.to_vec()).unwrap();
    encoder
        .write_image(&[33u8; 32 * 24 * 3], 32, 24, image::ExtendedColorType::Rgb8)
        .unwrap();
    let file = data.join("SYNTHETIC_SOURCE.JPEG");
    fs::write(&file, src).unwrap();
    let pending = pick(&file);
    assert_eq!(pending.wallpaper.sharp.dimensions(), (24, 32));
    apply_prefs(&data, &custom(), Some(&pending), false).unwrap();
    let bytes = fs::read(data.join("glass-preview/appearance.v1")).unwrap();
    for secret in [
        b"SYNTHETIC_META".as_slice(),
        b"SYNTHETIC_SOURCE",
        data.as_os_str().as_encoded_bytes(),
    ] {
        assert!(!bytes.windows(secret.len()).any(|v| v == secret));
    }
    let stored = load_wallpaper(&data, WallpaperSource::Custom)
        .unwrap()
        .unwrap();
    assert_eq!(stored.sharp.dimensions(), (24, 32));
}

#[test]
fn duplicate_picker_and_unconfirmed_combinations_never_commit() {
    let _guard = SERIAL.lock();
    let (_tmp, data) = sandbox();
    let src = data.join("test.png");
    fs::write(&src, sample(2, 1)).unwrap();
    let pending = pick_with(|| {
        assert!(pick_with(|| panic!("选择器不应重复打开")).is_err());
        // 等待用户选图时，其他窗口仍可读取本机副本。
        assert!(load_wallpaper(&data, WallpaperSource::Custom)?.is_none());
        Ok(Some(src))
    })
    .unwrap()
    .unwrap();
    assert!(apply_prefs(&data, &custom(), None, false).is_err());
    assert!(apply_prefs(&data, &custom(), Some(&pending), true).is_err());
    assert!(apply_prefs(&data, &GlassPrefs::default(), Some(&pending), false).is_err());
    for bad in [
        GlassPrefs {
            opacity: -0.01,
            ..custom()
        },
        GlassPrefs {
            blur: f32::NAN,
            ..custom()
        },
        GlassPrefs {
            radius: 28.01,
            ..custom()
        },
        GlassPrefs {
            focus_x: 1.001,
            ..custom()
        },
        GlassPrefs {
            focus_y: f32::INFINITY,
            ..custom()
        },
        GlassPrefs {
            brightness: 1.6,
            ..custom()
        },
    ] {
        assert!(apply_prefs(&data, &bad, Some(&pending), false).is_err());
    }
    assert!(!data.join("glass-preview").exists());
}

#[test]
fn unsafe_or_unbounded_sources_are_refused_without_paths() {
    let (_tmp, data) = sandbox();
    let file = data.join("SYNTHETIC_PATH.png");
    fs::write(&file, sample(16, 16)).unwrap();
    let alias = data.join("alias.png");
    fs::hard_link(&file, &alias).unwrap();
    let large = data.join("large.png");
    fs::File::create(&large)
        .unwrap()
        .set_len(20 * 1024 * 1024 + 1)
        .unwrap();
    for bad in [
        file,
        alias,
        large,
        data.join("inner/../test.jpg"),
        data.join("bad:file.png"),
        PathBuf::from("https://invalid.example/SYNTHETIC_PATH.png"),
        PathBuf::from("file:///fake.jpg"),
        PathBuf::from(r"\\invalid.example\share\bad.png"),
        PathBuf::from("local.png"),
        data.join("demo.svg"),
    ] {
        let err = files::read_source(&bad).err().unwrap();
        assert!(
            !err.contains("SYNTHETIC_PATH")
                && !err.contains("invalid.example")
                && !err.contains('\\')
        );
    }
}

#[test]
fn refuse_animation_mismatched_formats_truncation_and_extreme_dimensions() {
    use image::ImageFormat::{Jpeg, Png};
    let mut png = sample(8, 4);
    assert!(pixels::decode(&png, Jpeg).is_err());
    assert!(pixels::decode(&png[..png.len() - 1], Png).is_err());
    assert!(pixels::decode(b"<svg/>", Png).is_err());
    let mut animated = png.clone();
    let mut ac = b"\0\0\0\x08acTL\0\0\0\x02\0\0\0\0".to_vec();
    let mut crc = flate2::Crc::new();
    crc.update(&ac[4..]);
    ac.extend_from_slice(&crc.sum().to_be_bytes());
    animated.splice(33..33, ac);
    assert!(pixels::decode(&animated, Png).is_err());
    for (w, h) in [(8193u32, 1u32), (8192, 8192)] {
        png[16..20].copy_from_slice(&w.to_be_bytes());
        png[20..24].copy_from_slice(&h.to_be_bytes());
        let mut crc = flate2::Crc::new();
        crc.update(&png[12..29]);
        png[29..33].copy_from_slice(&crc.sum().to_be_bytes());
        assert!(pixels::decode(&png, Png).err().unwrap().contains("过大"));
    }
    let vertical = pixels::decode(&sample(80, 2560), Png).unwrap();
    assert_eq!(vertical.sharp.dimensions(), (64, 2048));
    assert_eq!(vertical.blurred.dimensions(), (12, 384));
}

#[test]
fn state_rejects_inconsistent_headers_instead_of_offering_a_copy() {
    let (_tmp, data) = sandbox();
    let path = data.join("glass-preview/appearance.v1");
    let prefs = GlassPrefs::default();
    // 构造无摘要却有内容、有摘要却没内容、来源要求自选却没有图的文件。
    files::commit(&data, &prefs, None).unwrap();
    let mut extra = fs::read(&path).unwrap();
    extra.push(1);
    fs::write(&path, extra).unwrap();
    assert!(load_state(&data).is_err());
    files::commit(&data, &prefs, Some(&[1])).unwrap();
    let mut missing = fs::read(&path).unwrap();
    missing.pop();
    fs::write(&path, missing).unwrap();
    assert!(load_state(&data).is_err());
    files::commit(&data, &custom(), None).unwrap();
    assert!(load_state(&data).is_err());
    assert!(!apply_prefs(&data, &prefs, None, true).unwrap());
    assert_eq!(load_state(&data).unwrap(), (prefs, false));
}

#[cfg(windows)]
#[test]
fn state_does_not_read_even_the_first_byte_of_a_saved_picture() {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Storage::FileSystem::{LockFile, UnlockFile};
    let (_tmp, data) = sandbox();
    let prefs = GlassPrefs::default();
    files::commit(&data, &prefs, Some(DRAGON)).unwrap();
    let file = fs::File::open(data.join("glass-preview/appearance.v1")).unwrap();
    let len = DRAGON.len() as u32;
    let start = file.metadata().unwrap().len() as u32 - len;
    let handle = file.as_raw_handle();
    // 只锁临时文件的图片区域；另一个句柄读该区会失败，文件头仍可读。
    assert_ne!(unsafe { LockFile(handle, start, 0, len, 0) }, 0);
    assert_eq!(load_state(&data).unwrap(), (prefs, true));
    assert!(load_wallpaper(&data, WallpaperSource::Custom).is_err());
    assert!(apply_prefs(&data, &prefs, None, false).is_err());
    assert_ne!(unsafe { UnlockFile(handle, start, 0, len, 0) }, 0);
    assert!(apply_prefs(&data, &prefs, None, false).unwrap());
}

#[test]
fn damaged_copy_never_overwrites_previous_configuration_implicitly() {
    let _guard = SERIAL.lock();
    let (_tmp, data) = sandbox();
    let src = data.join("demo.png");
    fs::write(&src, sample(64, 64)).unwrap();
    let image = pick(&src);
    apply_prefs(&data, &custom(), Some(&image), false).unwrap();
    let path = data.join("glass-preview/appearance.v1");
    let mut corrupt = fs::read(&path).unwrap();
    *corrupt.last_mut().unwrap() ^= 1;
    fs::write(&path, &corrupt).unwrap();
    // 合法头只能说明有副本，内容损坏必须在读取或原样应用时检出。
    assert_eq!(load_state(&data).unwrap(), (custom(), true));
    assert!(load_wallpaper(&data, WallpaperSource::Custom).is_err());
    assert!(apply_prefs(&data, &custom(), None, false).is_err());
    assert!(apply_prefs(&data, &GlassPrefs::default(), None, false).is_err());
    assert_eq!(fs::read(&path).unwrap(), corrupt);
    assert!(!apply_prefs(&data, &GlassPrefs::default(), None, true).unwrap());
    assert_eq!(load_prefs(&data).unwrap(), GlassPrefs::default());
    fs::write(&path, b"bad").unwrap();
    assert!(load_prefs(&data).is_err());
}

#[cfg(windows)]
#[test]
fn failed_atomic_replace_leaves_settings_and_image_intact() {
    use std::os::windows::fs::OpenOptionsExt;
    use windows_sys::Win32::Storage::FileSystem::FILE_SHARE_READ;
    let _guard = SERIAL.lock();
    let (_tmp, data) = sandbox();
    let src = data.join("demo.png");
    fs::write(&src, sample(16, 16)).unwrap();
    let pending = pick(&src);
    apply_prefs(&data, &custom(), Some(&pending), false).unwrap();
    let path = data.join("glass-preview/appearance.v1");
    let old = fs::read(&path).unwrap();
    let held = fs::OpenOptions::new()
        .read(true)
        .share_mode(FILE_SHARE_READ)
        .open(&path)
        .unwrap();
    // 只读且禁止替换的句柄不影响原样应用；确有更改时仍要尝试原子替换。
    assert!(apply_prefs(&data, &custom(), None, false).unwrap());
    assert!(apply_prefs(&data, &GlassPrefs::default(), None, false).is_err());
    assert!(apply_prefs(&data, &GlassPrefs::default(), None, true).is_err());
    drop(held);
    assert_eq!(load_state(&data).unwrap(), (custom(), true));
    assert_eq!(old, fs::read(&path).unwrap());
    assert_eq!(fs::read_dir(path.parent().unwrap()).unwrap().count(), 1);
    apply_prefs(&data, &GlassPrefs::default(), None, true).unwrap();
    assert_eq!(load_prefs(&data).unwrap(), GlassPrefs::default());
}

#[cfg(target_os = "macos")]
#[test]
fn apple_temp_aliases_share_the_save_guard_but_child_links_stay_forbidden() {
    use std::os::unix::fs::symlink;
    for (alias, target) in [("/var", "/private/var"), ("/tmp", "/private/tmp")] {
        if fs::read_link(alias).is_ok() {
            assert_eq!(
                files::local_path(&Path::new(alias).join("example")).as_ref(),
                Path::new(target).join("example")
            );
        }
    }
    let root = tempfile::tempdir_in("/tmp").unwrap();
    let raw = root.path();
    let actual = raw.canonicalize().unwrap();
    let dir = raw.join("data");
    fs::create_dir(&dir).unwrap();
    let desired = GlassPrefs {
        enabled: true,
        ..GlassPrefs::default()
    };
    apply_prefs(&dir, &desired, None, false).unwrap();
    assert_eq!(load_prefs(&actual.join("data")).unwrap(), desired);
    let guard = files::begin_save(&actual.join("data")).unwrap();
    assert_eq!(
        apply_prefs(&dir, &desired, None, false).unwrap_err(),
        "正在保存外观，请稍后再试。"
    );
    drop(guard);
    let linked = raw.join("link");
    symlink(&dir, &linked).unwrap();
    assert!(load_state(&linked).is_err());
    assert!(apply_prefs(&linked, &desired, None, false).is_err());
    assert!(load_state(&raw.join("data/../data")).is_err());
    assert!(load_state(Path::new("//tmp/invalid")).is_err());
}
