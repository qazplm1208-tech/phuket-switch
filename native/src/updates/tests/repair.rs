//! 用真实 SHA-256 块表验证旧缓存损坏、断点和远端异常，所有请求只发给本机回环。
use super::*;
use sha2::Sha256;

// 旧包第一段比新包短一字节，防止把目标偏移误当作旧包读取位置。
const SIZES: [usize; 8] = [2, 3, 3, 3, 2, 5, 3, 2];

fn table(data: &[u8], sizes: [usize; 8]) -> Vec<u8> {
    let mut pos = 0;
    let mut keys = Vec::new();
    for size in sizes {
        keys.push(STANDARD.encode(Sha256::digest(&data[pos..pos + size])));
        pos += size;
    }
    assert_eq!(pos, data.len());
    map_bytes(json!({"version":"native-sha256-64k-v1","files":[{
        "name":"file","offset":0,"sizes":sizes,"checksums":keys
    }]}))
}

fn seed_old(core: &Core, bad: &[usize]) {
    let root = package(core).parent().unwrap().to_owned();
    fs::create_dir_all(&root).unwrap();
    let old = root.join(setup_name(&platform().current));
    let mut data = [b"!".as_slice(), &PAYLOAD[2..21], b"XX"].concat();
    let mut sizes = SIZES;
    sizes[0] = 1;
    fs::write(old.with_extension("exe.blockmap"), table(&data, sizes)).unwrap();
    for &target in bad {
        data[target - 1] ^= 1;
    }
    fs::write(old, data).unwrap();
}

fn serve(request: &Request, mode: &str) -> Reply {
    if request.path.ends_with(".blockmap") {
        let mut next = PAYLOAD.to_vec();
        if mode == "错指另一块" {
            next[2..5].copy_from_slice(&PAYLOAD[5..8]);
        }
        return Reply::new(200, table(&next, SIZES));
    }
    if !request.path.ends_with(".exe") && !request.path.ends_with("/assets/17") {
        return plain(request);
    }
    let mut response = if request.range.is_empty() || mode.starts_with("忽略范围") {
        Reply::new(200, PAYLOAD)
    } else {
        let (start, stop) = request
            .range
            .strip_prefix("bytes=")
            .unwrap()
            .split_once('-')
            .unwrap();
        Reply::partial(start.parse().unwrap(), stop.parse::<usize>().unwrap() + 1)
    };
    if mode == "持续损坏"
        || mode == "忽略范围且损坏"
        || (mode == "分段损坏" && response.code == 206)
    {
        response.content[0] ^= 1;
    }
    response
}

#[tokio::test]
async fn damaged_sources_merge_before_the_first_request() {
    for (bad, prefix, expected) in [
        (vec![], 0, vec!["bytes=0-1", "bytes=21-22"]),
        (vec![9], 0, vec!["bytes=0-1", "bytes=8-10", "bytes=21-22"]),
        (
            vec![9, 12],
            0,
            vec!["bytes=0-1", "bytes=8-12", "bytes=21-22"],
        ),
        (
            vec![5, 15],
            0,
            vec!["bytes=0-1", "bytes=5-7", "bytes=13-17", "bytes=21-22"],
        ),
        (vec![3, 20], 0, vec!["bytes=0-4", "bytes=18-22"]),
        (vec![3, 9], 9, vec!["bytes=9-10", "bytes=21-22"]),
        (vec![3], 9, vec!["bytes=21-22"]),
        ((2..21).collect(), 0, vec![""]),
    ] {
        let server = Server::listen(|r| serve(r, "正常")).await;
        let dir = temp();
        let core = server.core(dir.path(), platform());
        seed_old(&core, &bad);
        if prefix > 0 {
            seed(&core, &PAYLOAD[..prefix]);
        }
        call(&core, CHECK).await;
        assert_eq!(call(&core, DOWNLOAD).await["status"], "downloaded");
        assert_eq!(server.transfers(), expected, "损坏字节：{bad:?}");
        assert_eq!(fs::read(package(&core)).unwrap(), PAYLOAD);
        assert!(!part(&core).exists());
        assert_eq!(
            server
                .calls
                .lock()
                .iter()
                .filter(|r| r.path.ends_with(".blockmap"))
                .count(),
            1
        );
    }
}

#[tokio::test]
async fn interrupted_repair_resumes_inside_the_same_block() {
    let server = Server::listen(|r| {
        let mut response = serve(r, "正常");
        if r.range == "bytes=8-10" {
            response.content.truncate(1);
            response.wait = Duration::from_millis(50);
        }
        response
    })
    .await;
    let dir = temp();
    let core = server.core(dir.path(), platform());
    seed_old(&core, &[9]);
    call(&core, CHECK).await;
    assert_eq!(call(&core, DOWNLOAD).await["partialBytes"], 9);
    assert_eq!(fs::read(part(&core)).unwrap(), PAYLOAD[..9]);
    drop(core);
    let core = server.core(dir.path(), platform());
    call(&core, CHECK).await;
    assert_eq!(call(&core, DOWNLOAD).await["status"], "downloaded");
    assert_eq!(
        server.transfers(),
        ["bytes=0-1", "bytes=8-10", "bytes=9-10", "bytes=21-22"]
    );
    assert_eq!(fs::read(package(&core)).unwrap(), PAYLOAD);
}

#[tokio::test]
async fn only_whole_package_integrity_can_accept_repaired_bytes() {
    for (mode, success, expected) in [
        ("忽略范围", true, vec!["bytes=0-1"]),
        ("忽略范围且损坏", false, vec!["bytes=0-1"]),
        (
            "分段损坏",
            true,
            vec!["bytes=0-1", "bytes=8-10", "bytes=21-22", ""],
        ),
        (
            "持续损坏",
            false,
            vec!["bytes=0-1", "bytes=8-10", "bytes=21-22", ""],
        ),
        ("错指另一块", true, vec!["bytes=0-1", "bytes=21-22", ""]),
    ] {
        let server = Server::listen(move |r| serve(r, mode)).await;
        let dir = temp();
        let core = server.core(dir.path(), platform());
        seed_old(&core, if mode == "错指另一块" { &[] } else { &[9] });
        call(&core, CHECK).await;
        let state = call(&core, DOWNLOAD).await;
        assert_eq!(state["status"] == "downloaded", success, "{mode}: {state}");
        assert_eq!(server.transfers(), expected, "{mode}");
        assert!(!part(&core).exists());
        if success {
            assert_eq!(fs::read(package(&core)).unwrap(), PAYLOAD);
        } else {
            assert!(!package(&core).exists());
            assert!(state["error"].as_str().unwrap().contains("SHA-512"));
        }
    }
}

#[tokio::test]
async fn cancellation_during_repair_preserves_prefix_and_stops_before_next_range() {
    let server = Server::listen(|r| {
        let mut response = serve(r, "正常");
        if r.range == "bytes=9-10" {
            response.content.clear();
            response.wait = Duration::from_secs(8);
        }
        response
    })
    .await;
    let dir = temp();
    let core = server.core(dir.path(), platform());
    seed_old(&core, &[9]);
    seed(&core, &PAYLOAD[..9]);
    call(&core, CHECK).await;
    let copy = core.clone();
    let task = tokio::spawn(async move { call(&copy, DOWNLOAD).await });
    timeout(Duration::from_secs(3), async {
        while server.transfers().is_empty() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap();
    core.shutdown.cancel();
    let state = timeout(Duration::from_secs(1), task)
        .await
        .unwrap()
        .unwrap();
    assert_ne!(state["status"], "downloaded");
    assert_eq!(server.transfers(), ["bytes=9-10"]);
    assert_eq!(fs::read(part(&core)).unwrap(), PAYLOAD[..9]);
    assert!(!package(&core).exists());
}
