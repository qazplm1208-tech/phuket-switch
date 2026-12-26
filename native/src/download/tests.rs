//! 所有 HTTP 样本均来自测试进程内的临时回环服务器，测试文件只写在隔离工作目录。
use super::*;
use std::{
    fs,
    io::{Cursor, Write},
    path::Path,
};
use tempfile::TempDir;

fn root() -> TempDir {
    let manifest = Path::new(env!("CARGO_MANIFEST_DIR"));
    let work = if manifest.ends_with("native") {
        manifest.parent().unwrap().join(".desktop/native")
    } else {
        manifest.to_path_buf()
    };
    fs::create_dir_all(&work).unwrap();
    tempfile::tempdir_in(work).unwrap()
}

fn args(list: &[&str]) -> Vec<String> {
    list.iter().map(|v| v.to_string()).collect()
}

#[tokio::test]
async fn cli_bounds_self_check_and_rate() {
    let result = run(args(&["--self-check"])).await.unwrap();
    assert_eq!(result["ok"], true);
    assert!(
        result["capabilities"]
            .as_array()
            .unwrap()
            .contains(&json!("parallel-chunks"))
    );
    for (input, expected) in [
        ("500K", 512000),
        ("5M", 5242880),
        ("1.5MB", 1572864),
        ("1.5 MiB", 1572864),
        ("1024", 1024),
    ] {
        assert_eq!(args::parse_rate(input).unwrap(), expected);
    }
    for raw in [
        vec!["--connections", "17"],
        vec!["--jobs", "0"],
        vec!["--max-rate", "0"],
        vec!["--retries", "21"],
        vec!["--skip-proxy", "--physical-nic"],
        vec!["--timeout", "NaN"],
        vec!["--md5", "bad"],
        vec!["-H", "Range: bytes=0-1"],
        vec!["-H", "Host: other"],
        vec!["--header", "bad: x\r\nx: y"],
        vec!["--sha256", "1234"],
        vec!["--unsupported"],
    ] {
        assert!(Options::parse(args(&raw)).is_err());
    }
    let limiter = RateLimiter::new(1024);
    let now = Instant::now();
    let mut bucket = limiter.0.lock();
    assert_eq!(bucket.reserve(256, now), Duration::ZERO);
    assert_eq!(bucket.reserve(512, now), Duration::from_millis(500));
    assert_eq!(bucket.reserve(512, now), Duration::from_secs(1));
}

#[test]
fn file_boundary_checks_and_claims() {
    let dir = root();
    for invalid in [
        "..",
        ".",
        "a:b",
        "bad/child",
        "a\\b",
        "CON",
        "prn .txt",
        "lpt¹.csv",
        "a.",
        "nul",
        "name ",
    ] {
        assert!(safe_segment(invalid).is_err());
    }
    assert!(confined(dir.path(), Path::new("../outside")).is_err());
    let claims = OutputClaims::default();
    claims.reserve(&[dir.path().join("Café")]).unwrap();
    assert!(claims.reserve(&[dir.path().join("CAFE\u{301}")]).is_err());
    assert!(claims.reserve(&[dir.path().join("café/child")]).is_err());
    let original = dir.path().join("original");
    let link = dir.path().join("link.part");
    fs::write(&original, b"intact").unwrap();
    fs::hard_link(&original, &link).unwrap();
    assert!(regular_file(&link, "w+b").is_err());
    assert_eq!(fs::read(&original).unwrap(), b"intact");
}

use axum::{
    Router,
    body::Body,
    http::{HeaderMap, Method, StatusCode, Uri},
    response::{IntoResponse, Response},
};
use md5::Md5;
use sha2::{Digest, Sha256};
use std::sync::atomic::{AtomicUsize, Ordering};

const MODIFIED: &str = "Tue, 01 Jan 2030 10:00:00 GMT";
const ETAG: &str = "\"v1\"";

fn data() -> Vec<u8> {
    (0..275000).map(|n| (n % 251) as u8).collect()
}

#[derive(Default)]
struct Origin {
    calls: Mutex<Vec<(Method, String, HeaderMap)>>,
    gets: AtomicUsize,
    redirect: Mutex<String>,
    gate: tokio::sync::Notify,
}

struct Fixture {
    base: String,
    shared: Arc<Origin>,
    handle: tokio::task::JoinHandle<()>,
}

impl Drop for Fixture {
    fn drop(&mut self) {
        self.handle.abort();
    }
}

impl Fixture {
    async fn new() -> Self {
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
            .await
            .unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let shared = Arc::new(Origin::default());
        let state = shared.clone();
        let router = Router::new().fallback(move |method: Method, uri: Uri, headers: HeaderMap| {
            let state = state.clone();
            async move { reply(&state, method, uri, headers).await }
        });
        let handle = tokio::spawn(async move {
            axum::serve(listener, router).await.unwrap();
        });
        Self {
            base,
            shared,
            handle,
        }
    }
    fn url(&self, path: &str) -> String {
        format!("{}/{path}", self.base)
    }
    fn ranges(&self) -> Vec<String> {
        self.shared
            .calls
            .lock()
            .iter()
            .filter(|(m, _, _)| m == Method::GET)
            .map(|(_, _, h)| {
                h.get("range")
                    .and_then(|v| v.to_str().ok())
                    .unwrap_or("")
                    .to_owned()
            })
            .collect()
    }
    fn reset(&self) {
        self.shared.calls.lock().clear();
        self.shared.gets.store(0, Ordering::Relaxed);
    }
}

fn zip_bytes(name: &str) -> Vec<u8> {
    let mut zip = zip::ZipWriter::new(Cursor::new(Vec::new()));
    zip.start_file(
        name,
        zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Deflated),
    )
    .unwrap();
    zip.write_all(b"test").unwrap();
    zip.finish().unwrap().into_inner()
}

async fn reply(state: &Origin, method: Method, uri: Uri, headers: HeaderMap) -> Response {
    let path = uri.path();
    state
        .calls
        .lock()
        .push((method.clone(), path.to_owned(), headers.clone()));
    let mut body = match path {
        "/other.bin" => b"other".to_vec(),
        "/empty.bin" => Vec::new(),
        "/safe.zip" => zip_bytes("sub/file.txt"),
        "/evil.zip" => zip_bytes("../../escape.txt"),
        "/absent" => return StatusCode::NOT_FOUND.into_response(),
        "/start" => {
            return (StatusCode::TEMPORARY_REDIRECT, [("location", "/named")]).into_response();
        }
        "/cross" => {
            return (
                StatusCode::FOUND,
                [("location", state.redirect.lock().clone())],
            )
                .into_response();
        }
        "/cycle" => {
            return (StatusCode::TEMPORARY_REDIRECT, [("location", "/cycle")]).into_response();
        }
        "/named" if method == Method::HEAD => {
            return StatusCode::METHOD_NOT_ALLOWED.into_response();
        }
        _ => data(),
    };
    let mut etag = if path == "/weak.bin" {
        "W/\"weak\""
    } else {
        ETAG
    };
    let mut response = axum::http::Response::builder()
        .header("accept-ranges", "bytes")
        .header("content-type", "application/octet-stream");
    if path == "/named" {
        response = response.header(
            "content-disposition",
            "attachment; filename=old.bin; filename*=UTF-8''%2Fdir%2Fna%C3%AFve.bin",
        );
    }
    if path != "/weak.bin" {
        response = response.header("last-modified", MODIFIED);
    }
    let mut a = 0;
    let mut end = body.len();
    let is_get = method == Method::GET;
    let attempt = if is_get {
        state.gets.fetch_add(1, Ordering::Relaxed)
    } else {
        0
    };
    if path == "/transient.bin" && is_get && attempt == 0 {
        return StatusCode::TOO_MANY_REQUESTS.into_response();
    }
    if matches!(path, "/busy.bin" | "/batch-a.bin" | "/batch-b.bin") && is_get {
        state.gate.notified().await;
    }
    if path == "/change.bin" && is_get && headers.contains_key("range") {
        etag = "\"v2\"";
        body = b"replacement".repeat(37);
        end = body.len();
    } else if let Some(range) = headers.get("range")
        && path != "/ignore.bin"
    {
        let (start, stop) = range
            .to_str()
            .unwrap()
            .strip_prefix("bytes=")
            .unwrap()
            .split_once('-')
            .unwrap();
        a = start.parse().unwrap();
        if !stop.is_empty() {
            end = stop.parse::<usize>().unwrap() + 1;
        }
        if a >= end || end > body.len() {
            return StatusCode::RANGE_NOT_SATISFIABLE.into_response();
        }
        if path == "/multi.bin" && a == 3 * body.len() / 4 && attempt < 4 {
            state.gate.notified().await;
            return StatusCode::SERVICE_UNAVAILABLE.into_response();
        }
        let actual = if path == "/bad.bin" { a + 1 } else { a };
        response = response.status(206).header(
            "content-range",
            format!("bytes {actual}-{}/{}", end - 1, body.len()),
        );
    }
    response = response
        .header("etag", etag)
        .header("content-length", end - a);
    let content = if !is_get {
        Body::empty()
    } else if matches!(path, "/weak.bin" | "/short.bin")
        && attempt == 0
        && !headers.contains_key("range")
    {
        let prefix = if path == "/weak.bin" {
            vec![b'X'; 103]
        } else {
            body[..103].to_owned()
        };
        let first =
            stream::once(async move { Ok::<_, std::io::Error>(bytes::Bytes::from(prefix)) });
        let rest = stream::once(async {
            tokio::time::sleep(Duration::from_millis(20)).await;
            Err::<bytes::Bytes, _>(std::io::Error::other("模拟连接中断"))
        });
        Body::from_stream(first.chain(rest))
    } else {
        Body::from(body[a..end].to_vec())
    };
    response.body(content).unwrap()
}

fn command(path: &Path, extras: &[&str]) -> Vec<String> {
    let mut cmd = args(&[
        "--skip-proxy",
        "--json",
        "--timeout",
        "4",
        "--retries",
        "0",
        "-d",
        path.to_str().unwrap(),
    ]);
    cmd.extend(args(extras));
    cmd
}

fn seed(path: &Path, source: &str, len: usize, etag: &str) {
    let name = source.rsplit('/').next().unwrap();
    let content = data();
    fs::write(path.join(format!("{name}.part")), &content[..len]).unwrap();
    let meta = json!({"url":source,"finalUrl":source,"totalSize":content.len(),"etag":etag,"lastModified":MODIFIED,
        "chunks":[[0,content.len()-1,len]]});
    fs::write(
        path.join(format!("{name}.part.meta.json")),
        meta.to_string(),
    )
    .unwrap();
}

#[tokio::test]
async fn info_head_fallback_filename_and_redirect_privacy() {
    let temp = root();
    let out = temp.path().join("absent");
    let server = Fixture::new().await;
    let info = run(command(&out, &["--info", &server.url("start")]))
        .await
        .unwrap();
    assert_eq!(info["finalUrl"], server.url("named"));
    assert_eq!(info["acceptRanges"], true);
    assert_eq!(info["filename"], "naïve.bin");
    assert_eq!(info["totalSize"], data().len());
    assert_eq!(info["etag"], ETAG);
    assert_eq!(info["route"]["systemRoute"], true);
    assert_eq!(server.ranges(), ["bytes=0-0", "bytes=0-0"]);
    assert!(!out.exists());
    server.reset();
    assert!(
        run(command(&out, &["--info", &server.url("cycle")]))
            .await
            .is_err()
    );
    assert_eq!(server.shared.calls.lock().len(), 11);
    let redirect = Fixture::new().await;
    *server.shared.redirect.lock() = redirect.url("file.bin?signature=hidden");
    let result = run(command(
        &out,
        &[
            "-c2",
            "--min-chunk-size=1",
            "-A",
            "fixture-UA",
            "-e",
            "https://example.invalid/",
            "-H",
            "X-API-Key: fixture-private",
            "-H",
            "Cookie: sample=value",
            "-H",
            "Authorization: Bearer fake-private",
            "-H",
            "Proxy-Authorization: ignore",
            "-H",
            "X-Test: internal",
            "-H",
            "Accept: text/plain",
            &server.url("cross"),
        ],
    ))
    .await
    .unwrap();
    assert_eq!(result["ok"], true);
    assert_eq!(fs::read(out.join("file.bin")).unwrap(), data());
    for (method, _, headers) in redirect.shared.calls.lock().iter() {
        assert_eq!(headers["user-agent"], "fixture-UA");
        assert_eq!(headers["accept"], "text/plain");
        assert_eq!(headers["accept-encoding"], "identity");
        if method == Method::GET {
            assert_eq!(headers["if-range"], ETAG);
        }
        for key in [
            "authorization",
            "proxy-authorization",
            "cookie",
            "referer",
            "x-api-key",
            "x-test",
        ] {
            assert!(!headers.contains_key(key));
        }
    }
    let info = run(command(
        &out,
        &["--info", &server.url("cross?token=private")],
    ))
    .await
    .unwrap();
    assert!(!info.to_string().contains("private"));
    assert!(!info.to_string().contains("hidden"));
}

#[tokio::test]
async fn digests_relative_output_zero_length_and_no_clobber() {
    let tmp = root();
    let dir = tmp.path();
    let server = Fixture::new().await;
    let url = server.url("one.bin");
    let sha = hex::encode(Sha256::digest(data()));
    let md5 = hex::encode(Md5::digest(data()));
    let result = run(command(
        dir,
        &[
            "-c",
            "1",
            "-o",
            "nested/ok.bin",
            "--sha256",
            &sha,
            "--md5",
            &md5,
            &url,
        ],
    ))
    .await
    .unwrap();
    assert_eq!(result["bytes"], data().len());
    assert_eq!(result["sha256"], sha);
    assert_eq!(result["md5"], md5);
    assert_eq!(fs::read(dir.join("nested/ok.bin")).unwrap(), data());
    assert_eq!(server.ranges(), [""]);
    assert!(
        run(command(dir, &["-o", "../escape.bin", &url]))
            .await
            .is_err()
    );
    assert!(
        run(command(dir, &["-o", "nested/ok.bin", &url]))
            .await
            .is_err()
    );
    let result = run(command(
        dir,
        &[
            "-f",
            "-o",
            "nested/ok.bin",
            "--sha256",
            &"0".repeat(64),
            &server.url("other.bin"),
        ],
    ))
    .await
    .unwrap_err();
    assert_eq!(result.code, "CHECKSUM_MISMATCH");
    assert_eq!(fs::read(dir.join("nested/ok.bin")).unwrap(), data());
    assert!(!dir.join("nested/ok.bin.part").exists());
    assert!(!dir.join("nested/ok.bin.part.meta.json").exists());
    assert!(!dir.join("nested/ok.bin.phuket-dl.lock").exists());
    let result = run(command(dir, &[&server.url("empty.bin")]))
        .await
        .unwrap();
    assert_eq!(result["bytes"], 0);
    assert_eq!(fs::read(dir.join("empty.bin")).unwrap().len(), 0);
}

#[tokio::test]
async fn compatible_checkpoint_validator_changes_and_orphan_prefix() {
    let tmp = root();
    let dir = tmp.path();
    let server = Fixture::new().await;
    let url = server.url("one.bin");
    seed(dir, &url, 15003, ETAG);
    run(command(dir, &[&url])).await.unwrap();
    assert_eq!(server.ranges(), ["bytes=15003-"]);
    assert_eq!(
        server.shared.calls.lock().last().unwrap().2["if-range"],
        ETAG
    );
    assert_eq!(fs::read(dir.join("one.bin")).unwrap(), data());
    assert!(!dir.join("one.bin.part.meta.json").exists());
    for (old, args) in [("\"old\"", vec!["-c1"]), (ETAG, vec!["-c1", "--no-resume"])] {
        server.reset();
        fs::remove_file(dir.join("one.bin")).unwrap();
        seed(dir, &url, 9999, old);
        let mut cmd = command(dir, &args);
        cmd.push(url.clone());
        run(cmd).await.unwrap();
        assert_eq!(server.ranges(), [""]);
    }
    fs::remove_file(dir.join("one.bin")).unwrap();
    fs::write(dir.join("one.bin.part"), &data()[..921]).unwrap();
    server.reset();
    run(command(dir, &[&url])).await.unwrap();
    assert_eq!(server.ranges(), ["bytes=0-920", "bytes=921-"]);
    assert_eq!(fs::read(dir.join("one.bin")).unwrap(), data());
    let change = server.url("change.bin");
    seed(dir, &change, 401, ETAG);
    server.reset();
    run(command(dir, &[&change])).await.unwrap();
    assert_eq!(server.ranges(), ["bytes=401-"]);
    assert_eq!(
        fs::read(dir.join("change.bin")).unwrap(),
        b"replacement".repeat(37)
    );
}

#[tokio::test]
async fn ignored_range_restarts_only_after_parallel_writers_finish() {
    let tmp = root();
    let dir = tmp.path();
    let server = Fixture::new().await;
    let source = server.url("ignore.bin");
    seed(dir, &source, 777, ETAG);
    run(command(dir, &[&source])).await.unwrap();
    assert_eq!(server.ranges(), ["bytes=777-"]);
    assert_eq!(fs::read(dir.join("ignore.bin")).unwrap(), data());
    server.reset();
    run(command(
        dir,
        &["-f", "-c4", "--min-chunk-size", "1", &source],
    ))
    .await
    .unwrap();
    let ranges = server.ranges();
    assert!(ranges.iter().any(|v| v.starts_with("bytes=")));
    assert!(ranges.last().unwrap().is_empty());
    assert_eq!(fs::read(dir.join("ignore.bin")).unwrap(), data());
    server.reset();
    assert!(
        run(command(
            dir,
            &["-c4", "--min-chunk-size", "1", &server.url("bad.bin")]
        ))
        .await
        .is_err()
    );
    assert!(!dir.join("bad.bin").exists());
}

#[tokio::test]
async fn interrupted_parallel_resume_sends_only_unfinished_segment() {
    let tmp = root();
    let dir = tmp.path();
    let server = Fixture::new().await;
    let source = server.url("multi.bin");
    let command = command(dir, &["-c", "4", "--min-chunk-size", "1024", &source]);
    let checkpoint = dir.join("multi.bin.part.meta.json");
    let observe = async {
        tokio::time::timeout(Duration::from_secs(3), async {
            loop {
                if let Ok(raw) = fs::read(&checkpoint)
                    && let Ok(meta) = serde_json::from_slice::<Value>(&raw)
                    && meta["chunks"].as_array().is_some_and(|parts| {
                        parts.len() == 4
                            && parts[..3].iter().all(|p| p[2] == 68750)
                            && parts[3][2] == 0
                    })
                {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
        assert_eq!(server.ranges().len(), 4);
        assert!(!dir.join("multi.bin").exists());
        server.shared.gate.notify_one();
    };
    let (first, ()) = tokio::join!(run(command.clone()), observe);
    assert!(first.is_err());
    server.shared.calls.lock().clear();
    run(command).await.unwrap();
    assert_eq!(server.ranges(), ["bytes=206250-274999"]);
    assert_eq!(fs::read(dir.join("multi.bin")).unwrap(), data());
    assert!(!checkpoint.exists());
}

#[tokio::test]
async fn retry_offset_and_weak_validators_do_not_splice_unknown_bytes() {
    let tmp = root();
    let dir = tmp.path();
    let server = Fixture::new().await;
    for (name, expected) in [
        ("short.bin", vec!["", "bytes=103-"]),
        ("weak.bin", vec!["", ""]),
        ("transient.bin", vec!["", ""]),
    ] {
        server.reset();
        run(command(dir, &["-c1", "--retries=1", &server.url(name)]))
            .await
            .unwrap();
        assert_eq!(server.ranges(), expected);
        assert_eq!(fs::read(dir.join(name)).unwrap(), data());
    }
    server.reset();
    let sha = hex::encode(Sha256::digest(data()));
    run(command(
        dir,
        &[
            "-f",
            "-c3",
            "--min-chunk-size=1",
            "--retries=1",
            "--sha256",
            &sha,
            &server.url("weak.bin"),
        ],
    ))
    .await
    .unwrap();
    assert!(server.ranges().iter().all(|v| v.starts_with("bytes=")));
    assert!(
        server
            .shared
            .calls
            .lock()
            .iter()
            .all(|(_, _, h)| !h.contains_key("if-range"))
    );
    assert_eq!(fs::read(dir.join("weak.bin")).unwrap(), data());
}

#[tokio::test]
async fn locked_destination_and_concurrent_creator_keep_existing_file() {
    let tmp = root();
    let dir = tmp.path();
    let server = Fixture::new().await;
    let source = server.url("busy.bin");
    let lock = dir.join("busy.bin.phuket-dl.lock");
    let concurrent = async {
        tokio::time::timeout(Duration::from_secs(2), async {
            while server.shared.gets.load(Ordering::Relaxed) == 0 {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .unwrap();
        assert_eq!(
            fs::read_to_string(&lock).unwrap(),
            std::process::id().to_string()
        );
        let second = run(command(dir, &["-c1", "-f", &source]))
            .await
            .unwrap_err();
        assert_eq!(second.status, 409);
        fs::write(dir.join("busy.bin"), b"mine").unwrap();
        server.shared.gate.notify_one();
    };
    let (first, ()) = tokio::join!(run(command(dir, &["-c1", &source])), concurrent);
    assert!(first.is_err());
    assert_eq!(server.ranges(), [""]);
    assert_eq!(fs::read(dir.join("busy.bin")).unwrap(), b"mine");
    assert!(!lock.exists());
}

#[tokio::test]
async fn batch_preserves_order_handles_bom_and_conflicts() {
    let tmp = root();
    let dir = tmp.path();
    let server = Fixture::new().await;
    let inputs = dir.join("targets.txt");
    fs::write(
        &inputs,
        format!(
            "\u{feff}# 示例\r\n\n{}\r\n  # 注释\n{}\n{}\n",
            server.url("one.bin"),
            server.url("other.bin"),
            server.url("absent")
        ),
    )
    .unwrap();
    let batch = run(command(
        dir,
        &["-j2", "-c1", "-i", inputs.to_str().unwrap()],
    ))
    .await
    .unwrap();
    assert_eq!(batch["ok"], false);
    assert_eq!(batch["results"][0]["bytes"], data().len());
    assert_eq!(batch["results"][1]["bytes"], 5);
    assert_eq!(batch["results"][2]["ok"], false);
    assert_eq!(fs::read(dir.join("other.bin")).unwrap(), b"other");
    assert!(!dir.join("absent").exists());
    let url = server.url("same.bin");
    let collision = run(command(dir, &["-f", "-c1", &url, &url])).await.unwrap();
    assert_eq!(collision["ok"], false);
    assert_eq!(
        collision["results"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|r| r["ok"] == true)
            .count(),
        1
    );
    assert!(
        run(command(dir, &["-o", "out.bin", &url, &url]))
            .await
            .is_err()
    );
}

fn tar_bytes(link: bool) -> Vec<u8> {
    let mut archive = tar::Builder::new(Vec::new());
    let mut header = tar::Header::new_gnu();
    header.set_mode(0o644);
    if link {
        header.set_entry_type(tar::EntryType::Symlink);
        header.set_link_name("../../outside").unwrap();
        header.set_size(0);
        header.set_cksum();
        archive
            .append_data(&mut header, "bad-link", std::io::empty())
            .unwrap();
    } else {
        header.set_size(1);
        header.set_cksum();
        archive
            .append_data(&mut header, "./sub/b.txt", &b"z"[..])
            .unwrap();
    }
    archive.into_inner().unwrap()
}

#[test]
fn tar_gzip_bzip_xz_and_links() {
    let tmp = root();
    let dir = tmp.path();
    let tar = tar_bytes(false);
    let mut gzip = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
    gzip.write_all(&tar).unwrap();
    let gzip = gzip.finish().unwrap();
    let mut bz = bzip2::write::BzEncoder::new(Vec::new(), bzip2::Compression::fast());
    bz.write_all(&tar).unwrap();
    // 旧版 tarfile 创建的 ./sub/b.txt 单字节样本，生产依赖仅启用 XZ 解码。
    let xz = hex::decode(concat!(
        "fd377a585a000004e6d6b4460200210110000000a8708e86e027ff005e5d00170bcae7b95d0433e5",
        "ac4123a743f2696eb2cda8b19049d4b16e588f73fcc3441ac5f4aa54109e9afe8c595ae15e27e1b5",
        "1ca86392a6fbf5c6a42bf010fe292e9b3f9e9d346808bf0a9e399c897479db73136947573744b30d",
        "86f6ad0e0000000076a9be7a975981b700017a80500000004a450713b1c467fb020000000004595a"
    ))
    .unwrap();
    for (i, (suffix, encoded)) in [
        ("tar", tar),
        ("tar.gz", gzip.clone()),
        ("tgz", gzip),
        ("tar.bz2", bz.finish().unwrap()),
        ("tar.xz", xz),
    ]
    .into_iter()
    .enumerate()
    {
        let path = dir.join(format!("fixture-{i}.{suffix}"));
        fs::write(&path, encoded).unwrap();
        let dest = extract_archive(&path).unwrap();
        assert_eq!(fs::read(dest.join("sub/b.txt")).unwrap(), b"z");
        assert_eq!(extract_archive(&path).unwrap_err().status, 409);
    }
    let path = dir.join("bad.tar");
    fs::write(&path, tar_bytes(true)).unwrap();
    assert!(extract_archive(&path).is_err());
    assert!(!dir.join("bad").exists());
}

#[tokio::test]
async fn staged_zip_extraction_refuses_traversal_links_and_special_names() {
    let tmp = root();
    let dir = tmp.path();
    let server = Fixture::new().await;
    let result = run(command(dir, &["--extract", &server.url("safe.zip")]))
        .await
        .unwrap();
    assert_eq!(
        Path::new(result["extractedTo"].as_str().unwrap()),
        dir.join("safe")
    );
    assert_eq!(fs::read(dir.join("safe/sub/file.txt")).unwrap(), b"test");
    assert!(
        run(command(dir, &["--extract", &server.url("evil.zip")]))
            .await
            .is_err()
    );
    assert!(!dir.join("evil").exists());
    assert!(!dir.join("escape.txt").exists());
    let path = dir.join("bad.zip");
    for name in ["/abs", "a\\b", "sub/../b.txt", "x:alt", "aux.txt"] {
        fs::write(&path, zip_bytes(name)).unwrap();
        assert!(extract_archive(&path).is_err());
        assert!(!dir.join("bad").exists());
    }
    let mut zip = zip::ZipWriter::new(Cursor::new(Vec::new()));
    zip.add_symlink(
        "link",
        "../outside",
        zip::write::SimpleFileOptions::default(),
    )
    .unwrap();
    fs::write(&path, zip.finish().unwrap().into_inner()).unwrap();
    assert!(extract_archive(&path).is_err());
    assert!(fs::read_dir(dir).unwrap().all(|e| {
        !e.unwrap()
            .file_name()
            .to_string_lossy()
            .starts_with(".phuket-unpack-")
    }));
}

#[tokio::test]
async fn explicit_targets_only_and_no_physical_fallback() {
    let tmp = root();
    let dir = tmp.path();
    let server = Fixture::new().await;
    let invalid = [
        "file:///C:/not-downloadable",
        "ftp://example.invalid/file",
        "https://a:b@example.invalid/file",
        "https://example.invalid:0/path",
        "https://example.invalid/secret input",
        "http://host\\bad",
    ];
    for source in invalid {
        let error = run(command(dir, &[source])).await.unwrap_err();
        assert!(!error.message.contains(source));
    }
    let mut opts = Options::parse(args(&[
        "--skip-proxy",
        "--bt-select=1,*.bin",
        "--no-dht",
        "--max-peers=12",
        "--seed-time=2.5",
        "--dns",
        "192.0.2.1,2001:db8::1",
        "--dht-bootstrap=[::1]:6789",
        "--",
        "local.torrent",
        "magnet:?xt=fixture",
    ]))
    .unwrap();
    assert_eq!(opts.task.dns.len(), 2);
    assert_eq!(opts.task.seed_time, Duration::from_millis(2500));
    assert_eq!(opts.task.bootstrap, Some(vec![("::1".to_owned(), 6789)]));
    assert!(
        opts.targets()
            .unwrap()
            .iter()
            .all(|v| matches!(v, args::Target::Torrent(_)))
    );
    assert!(
        run(args(&[
            "--physical-nic",
            "--interface=fixture-does-not-exist",
            "--info",
            &server.url("one.bin")
        ]))
        .await
        .is_err()
    );
    assert!(server.shared.calls.lock().is_empty());
}

#[test]
fn stale_pid_and_linked_parent_are_guarded() {
    let tmp = root();
    let dir = tmp.path();
    let lock = dir.join("sample.lock");
    fs::write(&lock, b"4294967294").unwrap();
    let guard = files::Lock::acquire(&lock).unwrap();
    assert!(files::Lock::acquire(&lock).is_err());
    drop(guard);
    assert!(!lock.exists());
    let other = dir.join("other");
    let alias = dir.join("alias");
    fs::create_dir(&other).unwrap();
    #[cfg(windows)]
    let linked = std::os::windows::fs::symlink_dir(&other, &alias);
    #[cfg(unix)]
    let linked = std::os::unix::fs::symlink(&other, &alias);
    if linked.is_ok() {
        assert!(confined(dir, Path::new("alias/escape.bin")).is_err());
        assert!(regular_file(&alias.join("escape.bin"), "w+b").is_err());
        assert!(!other.join("escape.bin").exists());
    }
}

#[test]
fn cli_dispatch_future_is_send() {
    fn check<T: Send>(_: T) {}
    check(run(args(&["--self-check"])));
}

#[tokio::test]
async fn two_batch_jobs_can_read_concurrently_without_exposing_signed_urls() {
    let temp = root();
    let dir = temp.path();
    let server = Fixture::new().await;
    let a = server.url("batch-a.bin?token=private-token");
    let b = server.url("batch-b.bin?signature=private-signature");
    let wait_for_both = async {
        tokio::time::timeout(Duration::from_secs(3), async {
            while server.shared.gets.load(Ordering::Relaxed) < 2 {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .unwrap();
        for name in ["batch-a.bin", "batch-b.bin"] {
            let contents = fs::read_to_string(dir.join(format!("{name}.part.meta.json"))).unwrap();
            assert!(contents.contains("sourceHash"));
            assert!(!contents.contains("private-"));
            assert!(!contents.contains("token="));
            assert!(!contents.contains("signature="));
        }
        server.shared.gate.notify_waiters();
    };
    let (batch, ()) = tokio::join!(
        run(command(
            dir,
            &[
                "-c1",
                "-j2",
                "-H",
                "Authorization: Bearer private-header",
                &a,
                &b
            ]
        )),
        wait_for_both
    );
    let batch = batch.unwrap();
    assert_eq!(batch["ok"], true);
    assert!(!batch.to_string().contains("private-"));
    for (i, name) in ["batch-a.bin", "batch-b.bin"].iter().enumerate() {
        assert_eq!(
            Path::new(batch["results"][i]["path"].as_str().unwrap()),
            dir.join(name)
        );
        assert_eq!(fs::read(dir.join(name)).unwrap(), data());
    }
}

#[tokio::test]
async fn local_torrent_metadata_dispatch_does_not_bind_or_start_download() {
    let temp = root();
    let metadata = temp.path().join("local.torrent");
    let out = temp.path().join("no-output");
    let mut raw = b"d4:infod4:name5:a.bin6:lengthi1e12:piece lengthi4e6:pieces20:".to_vec();
    raw.extend(sha1::Sha1::digest(b"Z"));
    raw.extend(b"ee");
    fs::write(&metadata, raw).unwrap();
    let info = run(args(&[
        "--physical-nic",
        "--interface",
        "不存在的网卡",
        "--bt-info",
        "--json",
        "-d",
        out.to_str().unwrap(),
        metadata.to_str().unwrap(),
    ]))
    .await
    .unwrap();
    assert_eq!(info["ok"], true);
    assert_eq!(info["files"][0]["path"], "a.bin");
    assert_eq!(info["totalBytes"], 1);
    assert!(!out.exists());
}
