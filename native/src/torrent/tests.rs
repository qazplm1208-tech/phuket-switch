//! 仅使用隔离临时目录、回环 HTTP/UDP 跟踪器、DHT 和模拟 TCP 对等端。
use super::*;
use crate::download::OutputClaims;
use codec::Item::{self, Bytes, Int, List};
use parking_lot::Mutex;
use std::{
    fs,
    net::Ipv4Addr,
    path::PathBuf,
    sync::atomic::{AtomicBool, AtomicUsize, Ordering},
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream, UdpSocket},
    time::timeout,
};

const HOST: &str = "127.0.0.1";
const PL: usize = 8 * BLOCK + 53;
const LENGTHS: [usize; 3] = [PL + 71, PL - 71 + 15, PL - 15 + 1123];
const NAMES: [&str; 3] = ["one.bin", "dir/two.dat", "three.bin"];
fn fixture(private: bool) -> (Vec<u8>, Vec<u8>) {
    let data = (0..LENGTHS.iter().sum())
        .map(|n| (n % 251) as u8)
        .collect::<Vec<_>>();
    let hashes = data.chunks(PL).flat_map(hash).collect::<Vec<_>>();
    let comment = vec![b'm'; 17000];
    let files = NAMES
        .iter()
        .zip(LENGTHS)
        .map(|(name, len)| {
            Item::dict([
                (b"length", Int(len as i64)),
                (
                    b"path",
                    List(name.split('/').map(|name| Bytes(name.as_bytes())).collect()),
                ),
            ])
        })
        .collect();
    let raw = Item::dict([
        (b"name", Bytes(b"collection")),
        (b"piece length", Int(PL as i64)),
        (b"pieces", Bytes(&hashes)),
        (b"files", List(files)),
        (b"comment", Bytes(&comment)),
        (b"private", Int(private as i64)),
    ])
    .encode();
    (data, raw)
}
fn top(info: &[u8], tracker: &str) -> Vec<u8> {
    let mut raw = b"d4:info".to_vec();
    raw.extend_from_slice(info);
    if !tracker.is_empty() {
        raw.extend_from_slice(b"8:announce");
        raw.extend(Bytes(tracker.as_bytes()).encode());
    }
    raw.push(b'e');
    raw
}
fn sample() -> tempfile::TempDir {
    let exe = std::env::current_exe().unwrap();
    tempfile::tempdir_in(exe.parent().unwrap()).unwrap()
}
fn request(source: String, root: PathBuf) -> TorrentRequest {
    TorrentRequest {
        source,
        root,
        mode: "skip-proxy".into(),
        interface: String::new(),
        dns: vec![],
        info_only: false,
        select: None,
        no_dht: true,
        bootstrap: Some(vec![]),
        max_peers: 4,
        seed_time: Duration::ZERO,
        timeout: Duration::from_secs(3),
        retries: 0,
        resume: true,
        overwrite: false,
        extract: false,
        report_hash: true,
        sha256: None,
        md5: None,
        quiet: true,
        json: true,
        max_rate: None,
        rate_limiter: None,
        claims: OutputClaims::default(),
    }
}
fn packed(port: u16) -> [u8; 6] {
    let [a, b] = port.to_be_bytes();
    [127, 0, 0, 1, a, b]
}
fn u32_at(data: &[u8], i: usize) -> u32 {
    u32::from_be_bytes(data[i..i + 4].try_into().unwrap())
}

#[test]
fn codec_rejects_ambiguous_and_unbounded_input() {
    let obj = Item::dict([
        (b"\0", Bytes(b"\xff")),
        (
            b"a",
            List(vec![Int(0), Int(-9), Int(123), Item::dict([]), Bytes(b"")]),
        ),
        (b"empty", List(vec![])),
    ]);
    let raw = obj.encode();
    assert_eq!(codec::decode(&raw).unwrap(), obj);
    for invalid in [
        b"i03e".as_slice(),
        b"i-0e",
        b"i+1e",
        b"3:xy",
        b"l",
        b"d1:ai1e1:ai2ee",
        b"le0:",
        b"i9223372036854775808e",
        b"dli1eei1ee",
        b"03:abc",
    ] {
        assert!(codec::decode(invalid).is_err());
    }
    assert!(codec::decode(&[vec![b'l'; 80], vec![b'e'; 80]].concat()).is_err());
    assert!(codec::decode(&vec![b'0'; MAX_META + 1]).is_err());
    let many = [b"l".as_slice(), &b"0:".repeat(250_001), b"e"].concat();
    assert!(codec::decode(&many).is_err());
}

#[test]
fn unsorted_info_uses_source_bytes_and_preserves_tiers_and_web_seeds() {
    let mut info = b"d4:name5:a.bin6:lengthi1e12:piece lengthi4e6:pieces20:".to_vec();
    info.extend(hash(b"Z"));
    info.push(b'e');
    let primary = b"http://127.0.0.1:1/a";
    let alt = b"udp://127.0.0.1:2/a";
    let mut raw = b"d4:info".to_vec();
    raw.extend_from_slice(&info);
    raw.extend_from_slice(b"8:announce");
    raw.extend(Bytes(primary).encode());
    raw.extend_from_slice(b"13:announce-list");
    raw.extend(List(vec![List(vec![Bytes(alt)]), List(vec![Bytes(primary)])]).encode());
    raw.extend_from_slice(b"8:url-list7:/mirrore");
    let (obj, span) = codec::with_info(&raw).unwrap();
    assert_eq!(&raw[span.unwrap()], &info);
    assert_ne!(obj.field(b"info").unwrap().encode(), info);
    let meta = metadata::parse(&raw).unwrap();
    assert_eq!(meta.digest, hash(&info));
    assert_eq!(meta.total, 1);
    assert!(meta.valid(0, b"Z"));
    assert_eq!(
        meta.summary()["trackers"],
        json!(["udp://127.0.0.1:2/a", "http://127.0.0.1:1/a"])
    );
    assert_eq!(meta.summary()["webSeeds"], json!(["/mirror"]));
    assert_eq!(meta.files[0].name, "a.bin");
}
#[test]
fn magnet_hex_and_base32_checks() {
    let digest = [0xab; 20];
    for tag in [
        "AB".repeat(20),
        "vov2xk5lvov2xk5lvov2xk5lvov2xk5l".to_string(),
    ] {
        let uri = format!(
            "magnet:?dn=..%2Fignored&xt=urn:btih:{tag}&tr=http%3A%2F%2F127.0.0.1%3A1&tr=http%3A%2F%2F127.0.0.1%3A1&tr=udp%3A%2F%2F127.0.0.1%3A2"
        );
        let parsed = metadata::magnet(&uri).unwrap();
        assert_eq!(parsed.digest, digest);
        assert_eq!(parsed.trackers, ["http://127.0.0.1:1", "udp://127.0.0.1:2"]);
    }
    for tag in [
        "urn:btih:123",
        "urn:btmh:abc",
        "urn:btih:00000000000000000000000000000000",
    ] {
        assert!(metadata::magnet(&format!("magnet:?xt={tag}")).is_err());
    }
    assert!(
        metadata::magnet(&format!(
            "magnet:?xt=urn:btih:{}&xt=urn:btih:{}",
            "ab".repeat(20),
            "cd".repeat(20)
        ))
        .is_err()
    );
}

fn names(names: &[&[&str]]) -> Vec<u8> {
    let files = names
        .iter()
        .map(|parts| {
            Item::dict([
                (b"length", Int(0)),
                (
                    b"path",
                    List(parts.iter().map(|v| Bytes(v.as_bytes())).collect()),
                ),
            ])
        })
        .collect();
    Item::dict([
        (b"name", Bytes(b"root")),
        (b"piece length", Int(128)),
        (b"pieces", Bytes(b"")),
        (b"files", List(files)),
    ])
    .encode()
}
#[test]
fn unsafe_names_links_duplicates_and_selection() {
    for name in [
        "../escape.txt",
        "/absolute",
        "C:",
        "C:relative",
        "\\a",
        "one/two",
        ".",
        "..",
        "con.txt",
        "LPT2",
        "NUL",
        "aux .bin",
        "a\0b",
        "X\n",
        " space.",
        "",
        "stdout:alternate",
    ] {
        assert!(
            metadata::from_info(&names(&[&[name]]), vec![]).is_err(),
            "{name}"
        );
    }
    for bad in [
        names(&[&[]]),
        names(&[&["a"], &["A"]]),
        names(&[&["a"], &["a", "child"]]),
        names(&[&["é"], &["e\u{301}"]]),
    ] {
        assert!(metadata::from_info(&bad, vec![]).is_err());
    }
    let link = Item::dict([
        (b"name", Bytes(b"a")),
        (b"length", Int(0)),
        (b"piece length", Int(1)),
        (b"pieces", Bytes(b"")),
        (b"attr", Bytes(b"l")),
    ])
    .encode();
    assert!(metadata::from_info(&link, vec![]).is_err());
    let (_, raw) = fixture(false);
    let meta = metadata::from_info(&raw, vec![]).unwrap();
    assert_eq!(
        meta.select(Some("0,dir/*.dat")).unwrap(),
        vec![true, true, false]
    );
    assert_eq!(
        meta.select(Some("collection/dir/t?o.[a-h]at,thr*"))
            .unwrap(),
        vec![false, true, true]
    );
    // 通配符同时匹配完整路径：collection/three.bin 的首字符是 c。
    assert_eq!(
        meta.select(Some("[!t]*.bin")).unwrap(),
        vec![true, false, true]
    );
    assert_eq!(
        meta.select(Some("[!t]ne.bin")).unwrap(),
        vec![true, false, false]
    );
    for invalid in ["3", "-1", "1,", "*.mp3", "ONE.BIN"] {
        assert!(meta.select(Some(invalid)).is_err());
    }
}
#[test]
fn compact_ipv4_ipv6_and_invalid_records() {
    assert_eq!(
        discovery::compact(&packed(6881), 6).unwrap(),
        vec![Endpoint::new(HOST, 6881).unwrap()]
    );
    let mut raw = std::net::Ipv6Addr::LOCALHOST.octets().to_vec();
    raw.extend_from_slice(&80u16.to_be_bytes());
    assert_eq!(
        discovery::compact(&raw, 18).unwrap(),
        vec![Endpoint::new("::1", 80).unwrap()]
    );
    assert!(discovery::compact(&raw[1..], 18).is_err());
    assert!(
        discovery::compact(
            &[0, 0, 0, 0, 0, 80, 224, 0, 0, 1, 0, 80, 127, 0, 0, 1, 0, 0],
            6
        )
        .unwrap()
        .is_empty()
    );
}

#[derive(Default)]
struct Stats {
    requests: Mutex<Vec<(usize, usize, usize)>>,
    windows: Mutex<Vec<usize>>,
    metadata: Mutex<Vec<usize>>,
    peer_ids: Mutex<Vec<Vec<u8>>>,
    bad_metadata: AtomicBool,
    corrupt: Mutex<Option<usize>>,
    uploads: AtomicUsize,
    invalid: AtomicBool,
}
struct Fixture {
    _dir: tempfile::TempDir,
    payload: Arc<Vec<u8>>,
    raw: Arc<Vec<u8>>,
    digest: Hash,
    output: PathBuf,
    source: PathBuf,
}
impl Fixture {
    fn new(private: bool) -> Self {
        let dir = sample();
        let output = dir.path().join("out");
        let source = dir.path().join("sample.torrent");
        let (payload, raw) = fixture(private);
        let digest = hash(&raw);
        Self {
            _dir: dir,
            payload: Arc::new(payload),
            raw: Arc::new(raw),
            digest,
            output,
            source,
        }
    }
    fn file(&self, url: &str) -> TorrentRequest {
        fs::write(&self.source, top(&self.raw, url)).unwrap();
        request(
            self.source.to_string_lossy().into_owned(),
            self.output.clone(),
        )
    }
    fn magnet(&self, url: &str) -> TorrentRequest {
        let mut source = format!("magnet:?xt=urn:btih:{}", hex::encode(self.digest));
        if !url.is_empty() {
            source.push_str("&tr=");
            source.push_str(
                &percent_encoding::utf8_percent_encode(url, percent_encoding::NON_ALPHANUMERIC)
                    .to_string(),
            );
        }
        request(source, self.output.clone())
    }
    fn path(&self, i: usize) -> PathBuf {
        self.output.join("collection").join(NAMES[i])
    }
    fn check(&self, result: &Value) {
        use sha2::Sha256;
        assert_eq!(result["infoHash"], hex::encode(self.digest));
        let mut data = Vec::new();
        for (i, len) in LENGTHS.into_iter().enumerate() {
            let target = self.path(i);
            let bytes = fs::read(&target).unwrap();
            let v = &result["files"][i];
            assert_eq!(Path::new(v["path"].as_str().unwrap()), target);
            assert_eq!(v["bytes"], len);
            assert_eq!(v["sha256"], hex::encode(Sha256::digest(&bytes)));
            data.extend_from_slice(&bytes);
        }
        assert_eq!(&data, self.payload.as_ref());
    }
    async fn seeder(&self, bitfield: u8, have: Option<usize>) -> (u16, Arc<Stats>) {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let stats = Arc::new(Stats::default());
        let state = stats.clone();
        let raw = self.raw.clone();
        let data = self.payload.clone();
        let digest = self.digest;
        tokio::spawn(async move {
            while let Ok((socket, _)) = listener.accept().await {
                let stats = state.clone();
                let raw = raw.clone();
                let data = data.clone();
                tokio::spawn(async move {
                    let job = serve_peer(socket, bitfield, have, digest, raw, data, stats.clone());
                    if let Ok(Err(e)) = timeout(Duration::from_secs(6), job).await
                        && !matches!(
                            e.kind(),
                            std::io::ErrorKind::UnexpectedEof
                                | std::io::ErrorKind::ConnectionReset
                                | std::io::ErrorKind::BrokenPipe
                                | std::io::ErrorKind::ConnectionAborted
                        )
                    {
                        stats.invalid.store(true, Ordering::SeqCst);
                    }
                });
            }
        });
        (port, stats)
    }
}

async fn packet(socket: &mut TcpStream, kind: u8, data: &[u8]) -> std::io::Result<()> {
    socket.write_u32((data.len() + 1) as u32).await?;
    socket.write_u8(kind).await?;
    socket.write_all(data).await
}
fn check(valid: bool) -> std::io::Result<()> {
    if valid {
        Ok(())
    } else {
        Err(std::io::Error::other("模拟节点收到的协议不匹配"))
    }
}
async fn serve_peer(
    mut socket: TcpStream,
    bitfield: u8,
    have: Option<usize>,
    digest: Hash,
    metadata: Arc<Vec<u8>>,
    data: Arc<Vec<u8>>,
    stats: Arc<Stats>,
) -> std::io::Result<()> {
    socket.set_nodelay(true)?;
    let mut hello = [0u8; 68];
    socket.read_exact(&mut hello).await?;
    check(
        &hello[..20] == b"\x13BitTorrent protocol"
            && hello[25] & 16 != 0
            && hello[28..48] == digest
            && &hello[48..56] == b"-PS1100-",
    )?;
    stats.peer_ids.lock().push(hello[48..].to_vec());
    hello[48..].fill(0x45);
    socket.write_all(&hello).await?;
    packet(&mut socket, 5, &[bitfield]).await?;
    if let Some(i) = have {
        packet(&mut socket, 4, &(i as u32).to_be_bytes()).await?;
    }
    let mut interested = false;
    let mut pending = Vec::new();
    let mut sent = [0usize; 4];
    loop {
        let n = socket.read_u32().await? as usize;
        check((1..=65536).contains(&n))?;
        let mut packet_buf = vec![0; n];
        socket.read_exact(&mut packet_buf).await?;
        let kind = packet_buf[0];
        let raw = &packet_buf[1..];
        match kind {
            20 if raw.first() == Some(&0) => {
                let hand = codec::decode(&raw[1..]).unwrap();
                check(hand.field(b"m").unwrap().field(b"ut_metadata").unwrap() == &Int(1))?;
                let mut response = vec![0];
                response.extend(
                    Item::dict([
                        (b"m", Item::dict([(b"ut_metadata", Int(7))])),
                        (b"metadata_size", Int(metadata.len() as i64)),
                    ])
                    .encode(),
                );
                packet(&mut socket, 20, &response).await?;
            }
            20 => {
                check(raw.first() == Some(&7))?;
                let req = codec::decode(&raw[1..]).unwrap();
                check(req.field(b"msg_type").unwrap() == &Int(0))?;
                let i = req.field(b"piece").unwrap().number(0, 1).unwrap();
                stats.metadata.lock().push(i);
                let mut response = vec![1];
                response.extend(
                    Item::dict([
                        (b"msg_type", Int(1)),
                        (b"piece", Int(i as i64)),
                        (b"total_size", Int(metadata.len() as i64)),
                    ])
                    .encode(),
                );
                let offset = response.len();
                response
                    .extend_from_slice(&metadata[i * BLOCK..metadata.len().min((i + 1) * BLOCK)]);
                if i == 0 && stats.bad_metadata.load(Ordering::SeqCst) {
                    response[offset] ^= 1;
                }
                packet(&mut socket, 20, &response).await?;
            }
            2 => {
                interested = true;
                packet(&mut socket, 1, &[]).await?;
            }
            6 => {
                check(interested && raw.len() == 12)?;
                let index = u32_at(raw, 0) as usize;
                let offset = u32_at(raw, 4) as usize;
                let size = u32_at(raw, 8) as usize;
                check(index < 4 && (bitfield & (128 >> index) != 0 || Some(index) == have))?;
                let end = PL.min(data.len() - index * PL);
                check(
                    offset < end
                        && offset.is_multiple_of(BLOCK)
                        && size == (end - offset).min(BLOCK),
                )?;
                stats.requests.lock().push((index, offset, size));
                let mut response = raw[..8].to_vec();
                let start = index * PL + offset;
                response.extend_from_slice(&data[start..start + size]);
                if offset == 0 {
                    let mut corrupt = stats.corrupt.lock();
                    if *corrupt == Some(index) {
                        response[8] ^= 1;
                        *corrupt = None;
                    }
                }
                pending.push(response);
                if pending.len() == 8.min(end.div_ceil(BLOCK) - sent[index]) {
                    stats.windows.lock().push(pending.len());
                    sent[index] += pending.len();
                    for block in pending.drain(..).rev() {
                        packet(&mut socket, 7, &block).await?;
                    }
                }
            }
            5 => {
                check(!raw.is_empty() && raw[0] & 128 != 0)?;
                packet(&mut socket, 2, &[]).await?;
            }
            1 => {
                let mut req = vec![0u8; 8];
                req.extend_from_slice(&(BLOCK as u32).to_be_bytes());
                packet(&mut socket, 6, &req).await?;
            }
            7 => {
                check(raw.len() == 8 + BLOCK && raw[..8] == [0u8; 8] && raw[8..] == data[..BLOCK])?;
                stats.uploads.fetch_add(1, Ordering::SeqCst);
                return Ok(());
            }
            _ => check(false)?,
        }
    }
}
type Announces = Arc<Mutex<Vec<(Vec<u8>, u64)>>>;
async fn tracker(digest: Hash, ports: Vec<u16>, dictionary: bool) -> (String, Announces) {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    let url = format!(
        "http://{}/announce?key=fixture",
        listener.local_addr().unwrap()
    );
    let observed = Announces::default();
    let count = observed.clone();
    let app = axum::Router::new().route(
        "/announce",
        axum::routing::get(move |uri: axum::http::Uri| {
            let count = count.clone();
            let ports = ports.clone();
            async move {
                let get = |k: &str| {
                    uri.query()
                        .unwrap_or("")
                        .split('&')
                        .filter_map(|part| part.split_once('='))
                        .find(|(key, _)| *key == k)
                        .map(|(_, v)| percent_encoding::percent_decode_str(v).collect::<Vec<u8>>())
                        .unwrap_or_default()
                };
                assert_eq!(get("info_hash"), digest);
                assert_eq!(get("key"), b"fixture");
                assert_eq!(get("event"), b"started");
                assert_eq!(get("compact"), b"1");
                let peer = get("peer_id");
                assert_eq!(peer.len(), 20);
                let left = String::from_utf8(get("left"))
                    .unwrap()
                    .parse::<u64>()
                    .unwrap();
                count.lock().push((peer, left));
                let packed = ports.iter().copied().flat_map(packed).collect::<Vec<_>>();
                let peers = if dictionary {
                    List(
                        ports
                            .iter()
                            .map(|&p| {
                                Item::dict([
                                    (b"ip", Bytes(HOST.as_bytes())),
                                    (b"port", Int(p as i64)),
                                ])
                            })
                            .collect(),
                    )
                } else {
                    Bytes(&packed)
                };
                Item::dict([(b"peers", peers), (b"interval", Int(30))]).encode()
            }
        }),
    );
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    (url, observed)
}
async fn udp_tracker(digest: Hash, ports: Vec<u16>) -> (String, Arc<Mutex<Vec<u32>>>) {
    let socket = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    let url = format!("udp://{}/announce", socket.local_addr().unwrap());
    let actions = Arc::new(Mutex::new(Vec::new()));
    let state = actions.clone();
    tokio::spawn(async move {
        let mut buf = [0u8; 200];
        while let Ok((n, addr)) = socket.recv_from(&mut buf).await {
            let action = u32_at(&buf, 8);
            let mut response = buf[8..16].to_vec();
            let conn = u64::from_be_bytes(buf[..8].try_into().unwrap());
            if action == 0 {
                assert_eq!(n, 16);
                assert_eq!(conn, 0x41727101980);
                response.extend_from_slice(&123456u64.to_be_bytes());
            } else {
                assert_eq!(n, 98);
                assert_eq!(conn, 123456);
                assert_eq!(action, 1);
                assert_eq!(buf[16..36], digest);
                assert_eq!(&buf[36..44], b"-PS1100-");
                assert_eq!(u32_at(&buf, 80), 2);
                response.extend_from_slice(&[0; 12]);
                response.extend(ports.iter().copied().flat_map(packed));
            }
            state.lock().push(action);
            socket.send_to(&response, addr).await.unwrap();
        }
    });
    (url, actions)
}
type Queries = Arc<Mutex<Vec<Vec<u8>>>>;
async fn dht(digest: Hash, leaf: bool, target: u16) -> (u16, Queries) {
    let socket = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    let port = socket.local_addr().unwrap().port();
    let queries = Queries::default();
    let state = queries.clone();
    tokio::spawn(async move {
        let mut buf = [0u8; 2048];
        while let Ok((n, addr)) = socket.recv_from(&mut buf).await {
            let msg = codec::decode(&buf[..n]).unwrap();
            assert_eq!(msg.get(b"q"), Some(&Bytes(b"get_peers")));
            assert_eq!(msg.get(b"y"), Some(&Bytes(b"q")));
            let args = msg.get(b"a").unwrap();
            assert_eq!(args.get(b"info_hash"), Some(&Bytes(&digest)));
            state
                .lock()
                .push(args.field(b"id").unwrap().bytes().unwrap().to_vec());
            let address = packed(target);
            let mut nodes = vec![b'Q'; 20];
            nodes.extend_from_slice(&address);
            let record = if leaf {
                Item::dict([
                    (b"id", Bytes(&[b'Q'; 20])),
                    (b"values", List(vec![Bytes(&address)])),
                ])
            } else {
                Item::dict([(b"id", Bytes(&[b'Q'; 20])), (b"nodes", Bytes(&nodes))])
            };
            let mut response = Item::dict([
                (b"t", Bytes(msg.field(b"t").unwrap().bytes().unwrap())),
                (b"y", Bytes(b"r")),
                (b"r", record),
            ])
            .encode();
            socket.send_to(&response, addr).await.unwrap();
            response.clear();
        }
    });
    (port, queries)
}
async fn execute(request: TorrentRequest) -> Result<Value> {
    timeout(Duration::from_secs(9), run(request))
        .await
        .expect("回环测试超过限定时间")
}
fn requested(stats: &Stats) -> std::collections::BTreeSet<usize> {
    stats.requests.lock().iter().map(|&(i, _, _)| i).collect()
}

#[tokio::test]
async fn local_info_download_rehash_deleted_and_zeroed_files() {
    let f = Fixture::new(false);
    let (port, stats) = f.seeder(0xf0, None).await;
    let (url, log) = tracker(f.digest, vec![port], false).await;
    let mut req = f.file(&url);
    req.info_only = true;
    let info = execute(req).await.unwrap();
    assert_eq!(info["name"], "collection");
    assert_eq!(info["totalBytes"], f.payload.len());
    assert_eq!(info["pieceLength"], PL);
    assert_eq!(info["pieceCount"], 4);
    assert_eq!(info["trackers"], json!([url]));
    assert_eq!(info["infoHash"], hex::encode(f.digest));
    assert!(!f.output.exists());
    assert!(log.lock().is_empty());
    let result = execute(f.file(&url)).await.unwrap();
    f.check(&result);
    assert_eq!(result["reusedPieces"], 0);
    assert_eq!(result["downloadedPieces"], 4);
    assert!(stats.windows.lock().contains(&8));
    assert_eq!(stats.uploads.load(Ordering::SeqCst), 0);
    assert_eq!(
        log.lock().as_slice(),
        [(stats.peer_ids.lock()[0].clone(), f.payload.len() as u64)]
    );
    for (index, expected) in [(1, [1, 2]), (0, [0, 1])] {
        if index == 1 {
            fs::remove_file(f.path(index)).unwrap();
        } else {
            fs::write(f.path(index), vec![0u8; LENGTHS[index]]).unwrap();
        }
        stats.requests.lock().clear();
        let result = execute(f.file(&url)).await.unwrap();
        f.check(&result);
        assert_eq!(result["reusedPieces"], 2);
        assert_eq!(requested(&stats), expected.into_iter().collect());
    }
    let announces = log.lock().len();
    assert_eq!(execute(f.file(&url)).await.unwrap()["downloadedPieces"], 0);
    assert_eq!(log.lock().len(), announces);
    assert!(!stats.invalid.load(Ordering::SeqCst));
}
#[tokio::test]
async fn udp_disjoint_peers_bitfield_have_and_reverse_windows() {
    let f = Fixture::new(false);
    let (a, first) = f.seeder(0x80, Some(2)).await;
    let (b, second) = f.seeder(0x50, None).await;
    let (url, actions) = udp_tracker(f.digest, vec![a, b]).await;
    let mut req = f.file(&url);
    req.max_peers = 2;
    let result = execute(req).await.unwrap();
    f.check(&result);
    assert_eq!(*actions.lock(), [0, 1]);
    assert_eq!(requested(&first), [0, 2].into_iter().collect());
    assert_eq!(requested(&second), [1, 3].into_iter().collect());
    assert_eq!(*first.peer_ids.lock(), *second.peer_ids.lock());
    assert!(!first.invalid.load(Ordering::SeqCst) && !second.invalid.load(Ordering::SeqCst));
}
#[tokio::test]
async fn magnet_two_metadata_blocks_revalidated_cache_and_list_tracker() {
    let f = Fixture::new(false);
    let (port, stats) = f.seeder(0xf0, None).await;
    let (url, log) = tracker(f.digest, vec![port], true).await;
    f.check(&execute(f.magnet(&url)).await.unwrap());
    assert_eq!(*stats.metadata.lock(), [0, 1]);
    assert_eq!(log.lock().len(), 1);
    assert_eq!(log.lock()[0].1, 1);
    stats.requests.lock().clear();
    fs::remove_file(f.path(2)).unwrap();
    f.check(&execute(f.magnet(&url)).await.unwrap());
    assert_eq!(*stats.metadata.lock(), [0, 1]);
    assert_eq!(requested(&stats), [2, 3].into_iter().collect());
    let cached = files::cachedir(&f.output, &f.digest).unwrap().join("info");
    fs::write(cached, b"invalid").unwrap();
    let mut req = f.magnet(&url);
    req.info_only = true;
    let info = execute(req).await.unwrap();
    assert_eq!(info["infoHash"], hex::encode(f.digest));
    assert_eq!(*stats.metadata.lock(), [0, 1, 0, 1]);
    assert!(!stats.invalid.load(Ordering::SeqCst));
}
#[tokio::test]
async fn invalid_magnet_metadata_never_creates_payload_or_falls_back_to_dht() {
    let f = Fixture::new(false);
    let (port, stats) = f.seeder(0xf0, None).await;
    let (url, _) = tracker(f.digest, vec![port], false).await;
    let (node, queries) = dht(f.digest, true, port).await;
    stats.bad_metadata.store(true, Ordering::SeqCst);
    let mut req = f.magnet(&url);
    req.info_only = true;
    req.no_dht = false;
    req.bootstrap = Some(vec![(HOST.into(), node)]);
    assert!(execute(req.clone()).await.is_err());
    assert_eq!(*stats.metadata.lock(), [0, 1]);
    assert!(stats.requests.lock().is_empty());
    assert!(queries.lock().is_empty());
    assert!(!f.output.exists());
    stats.bad_metadata.store(false, Ordering::SeqCst);
    assert_eq!(
        execute(req).await.unwrap()["infoHash"],
        hex::encode(f.digest)
    );
    assert!(!f.output.exists());
    assert!(stats.requests.lock().is_empty());
    assert!(queries.lock().is_empty());
}
#[tokio::test]
async fn selective_boundary_is_verified_before_write_and_reused() {
    let f = Fixture::new(false);
    let (port, stats) = f.seeder(0xf0, None).await;
    let (url, _) = tracker(f.digest, vec![port], false).await;
    let two = f.path(1);
    fs::create_dir_all(two.parent().unwrap()).unwrap();
    let marker = vec![b'?'; LENGTHS[1]];
    fs::write(&two, &marker).unwrap();
    *stats.corrupt.lock() = Some(1);
    let mut req = f.file(&url);
    req.select = Some("1".into());
    req.overwrite = true;
    assert!(execute(req).await.is_err());
    assert!(!stats.requests.lock().is_empty());
    assert_eq!(fs::read(&two).unwrap(), marker);
    assert!(!f.path(0).exists() && !f.path(2).exists());
    stats.requests.lock().clear();
    let mut req = f.file(&url);
    req.select = Some("dir/*.dat".into());
    let result = execute(req).await.unwrap();
    assert_eq!(result["files"].as_array().unwrap().len(), 1);
    assert_eq!(
        fs::read(&two).unwrap(),
        f.payload[LENGTHS[0]..LENGTHS[0] + LENGTHS[1]]
    );
    assert_eq!(requested(&stats), [1, 2].into_iter().collect());
    assert!(!f.path(0).exists() && !f.path(2).exists());
    stats.requests.lock().clear();
    let mut req = f.file(&url);
    req.select = Some("1".into());
    assert_eq!(execute(req).await.unwrap()["reusedPieces"], 2);
    assert!(stats.requests.lock().is_empty());
    let boundary = files::cachedir(&f.output, &f.digest)
        .unwrap()
        .join("boundary-1");
    fs::write(boundary, b"bad").unwrap();
    let mut req = f.file(&url);
    req.select = Some("1".into());
    assert_eq!(execute(req).await.unwrap()["downloadedPieces"], 1);
    assert_eq!(requested(&stats), [1].into_iter().collect());
}
#[tokio::test]
async fn ownership_preflight_rejects_existing_unrelated_files_and_wrong_marker() {
    let f = Fixture::new(false);
    let (peer, stats) = f.seeder(0xf0, None).await;
    let (url, announce) = tracker(f.digest, vec![peer], false).await;
    let two = f.path(1);
    fs::create_dir_all(two.parent().unwrap()).unwrap();
    fs::write(&two, b"keep").unwrap();
    assert!(
        execute(f.file(&url))
            .await
            .unwrap_err()
            .message
            .contains("overwrite")
    );
    assert!(!f.path(0).exists() && !f.path(2).exists() && announce.lock().is_empty());
    let mut req = f.file(&url);
    req.select = Some("0".into());
    execute(req).await.unwrap();
    let mut req = f.file(&url);
    req.select = Some("1".into());
    assert!(
        execute(req)
            .await
            .unwrap_err()
            .message
            .contains("overwrite")
    );
    assert_eq!(fs::read(&two).unwrap(), b"keep");
    let mut req = f.file(&url);
    req.overwrite = true;
    f.check(&execute(req).await.unwrap());
    let state = files::cachedir(&f.output, &f.digest)
        .unwrap()
        .join(".phuket-bt-state.json");
    fs::write(
        &state,
        br#"{"info_hash":"wrong","files":["collection/one.bin"]}"#,
    )
    .unwrap();
    stats.requests.lock().clear();
    assert!(
        execute(f.file(&url))
            .await
            .unwrap_err()
            .message
            .contains("overwrite")
    );
    assert!(stats.requests.lock().is_empty());
}
#[tokio::test]
async fn rejects_hard_links_before_writing_any_files() {
    let f = Fixture::new(false);
    let sentinel = f._dir.path().join("other");
    fs::write(&sentinel, b"keep").unwrap();
    let two = f.path(1);
    fs::create_dir_all(two.parent().unwrap()).unwrap();
    fs::hard_link(&sentinel, &two).unwrap();
    let mut req = f.file("");
    req.overwrite = true;
    assert!(execute(req).await.is_err());
    assert_eq!(fs::read(&sentinel).unwrap(), b"keep");
    assert!(!f.path(0).exists() && !f.path(2).exists());
}

#[tokio::test]
async fn bad_piece_retry_and_seed_has_hard_deadline() {
    let f = Fixture::new(false);
    let (peer, stats) = f.seeder(0xf0, None).await;
    let (url, _) = tracker(f.digest, vec![peer], false).await;
    *stats.corrupt.lock() = Some(0);
    let mut req = f.file(&url);
    req.retries = 1;
    req.seed_time = Duration::from_millis(350);
    f.check(&execute(req).await.unwrap());
    assert_eq!(
        stats
            .requests
            .lock()
            .iter()
            .filter(|(i, offset, _)| *i == 0 && *offset == 0)
            .count(),
        2
    );
    let uploads = stats.uploads.load(Ordering::SeqCst);
    assert!(uploads > 0);
    let connections = stats.peer_ids.lock().len();
    tokio::time::sleep(Duration::from_millis(150)).await;
    assert_eq!(stats.uploads.load(Ordering::SeqCst), uploads);
    assert_eq!(stats.peer_ids.lock().len(), connections);
    assert!(!stats.invalid.load(Ordering::SeqCst));
}
#[tokio::test]
async fn iterative_dht_only_queries_selected_bootstrap_and_closest_node() {
    let f = Fixture::new(false);
    let (peer, stats) = f.seeder(0xf0, None).await;
    let (url, _) = tracker(f.digest, vec![], false).await;
    let (leaf, last) = dht(f.digest, true, peer).await;
    let (root, first) = dht(f.digest, false, leaf).await;
    let mut req = f.file(&url);
    req.no_dht = false;
    req.bootstrap = Some(vec![(HOST.to_owned(), root)]);
    f.check(&execute(req).await.unwrap());
    assert_eq!(first.lock().len(), 1);
    assert_eq!(first.lock()[0].len(), 20);
    assert_eq!(*first.lock(), *last.lock());
    assert!(!stats.invalid.load(Ordering::SeqCst));
}
#[tokio::test]
async fn private_magnet_and_torrent_never_disclose_hash_to_dht() {
    let f = Fixture::new(true);
    let (peer, stats) = f.seeder(0xf0, None).await;
    let (url, announce) = tracker(f.digest, vec![peer], false).await;
    let (node, queries) = dht(f.digest, true, peer).await;
    let enable = |mut req: TorrentRequest| {
        req.no_dht = false;
        req.bootstrap = Some(vec![(HOST.into(), node)]);
        req
    };
    f.check(&execute(enable(f.magnet(&url))).await.unwrap());
    assert!(queries.lock().is_empty());
    assert_eq!(announce.lock().len(), 1);
    let error = execute(enable(f.magnet(""))).await.unwrap_err();
    assert!(error.message.contains("私有"));
    assert!(queries.lock().is_empty());
    fs::remove_file(f.path(1)).unwrap();
    assert!(execute(enable(f.file(""))).await.is_err());
    assert!(queries.lock().is_empty());
    f.check(&execute(enable(f.file(&url))).await.unwrap());
    assert!(queries.lock().is_empty());
    assert!(!stats.invalid.load(Ordering::SeqCst));
}
#[tokio::test]
async fn public_trackerless_magnet_uses_one_explicit_dht_lookup() {
    let f = Fixture::new(false);
    let (peer, stats) = f.seeder(0xf0, None).await;
    let (node, queries) = dht(f.digest, true, peer).await;
    assert!(execute(f.magnet("")).await.is_err());
    assert!(queries.lock().is_empty());
    let mut req = f.magnet("");
    req.no_dht = false;
    req.bootstrap = Some(vec![(HOST.into(), node)]);
    f.check(&execute(req).await.unwrap());
    assert_eq!(queries.lock().len(), 1);
    assert_eq!(*stats.metadata.lock(), [0, 1]);
}
#[tokio::test]
async fn selection_checksums_resume_switch_and_shared_claims() {
    use sha2::Sha256;
    let f = Fixture::new(false);
    let (peer, stats) = f.seeder(0xf0, None).await;
    let (url, log) = tracker(f.digest, vec![peer], false).await;
    let mut req = f.file(&url);
    req.sha256 = Some("0".repeat(64));
    assert!(execute(req).await.is_err());
    assert!(log.lock().is_empty());
    let mut req = f.file(&url);
    req.select = Some("0".into());
    req.sha256 = Some(hex::encode(Sha256::digest(&f.payload[..LENGTHS[0]])));
    req.md5 = Some(hex::encode(md5::Md5::digest(&f.payload[..LENGTHS[0]])));
    let same = req.clone();
    let result = execute(req).await.unwrap();
    assert_eq!(result["files"][0]["md5"], same.md5.as_deref().unwrap());
    assert!(execute(same).await.is_err());
    stats.requests.lock().clear();
    let mut req = f.file(&url);
    req.select = Some("0".into());
    req.resume = false;
    assert_eq!(execute(req).await.unwrap()["downloadedPieces"], 2);
    assert_eq!(requested(&stats), [0, 1].into_iter().collect());
    let mut req = f.file(&url);
    req.select = Some("0".into());
    req.sha256 = Some("0".repeat(64));
    assert_eq!(execute(req).await.unwrap_err().code, "CHECKSUM_MISMATCH");
}
#[tokio::test]
async fn metadata_only_needs_no_network_or_output_and_invalid_config_is_rejected() {
    let f = Fixture::new(false);
    let mut req = f.file("http://127.0.0.1:1/a");
    req.info_only = true;
    req.mode = "physical-nic".into();
    req.interface = "不存在的测试网卡".into();
    let info = execute(req.clone()).await.unwrap();
    assert_eq!(info["pieceCount"], 4);
    assert!(!f.output.exists());
    req.info_only = false;
    req.max_peers = 65;
    assert!(execute(req.clone()).await.is_err());
    req.max_peers = 1;
    req.seed_time = Duration::from_secs(86401);
    assert!(execute(req.clone()).await.is_err());
    req.seed_time = Duration::ZERO;
    req.source = "http://127.0.0.1:1/source.torrent".into();
    assert!(execute(req).await.is_err());
    assert!(!f.output.exists());
}
#[tokio::test]
async fn zero_length_files_and_selected_batch_conflict() {
    let f = Fixture::new(false);
    fs::write(&f.source, top(&names(&[&["first"], &["second"]]), "")).unwrap();
    let mut req = request(f.source.to_string_lossy().into_owned(), f.output.clone());
    req.select = Some("0".into());
    let res = execute(req).await.unwrap();
    assert_eq!(res["downloadedPieces"], 0);
    assert_eq!(fs::metadata(f.output.join("root/first")).unwrap().len(), 0);
    assert!(!f.output.join("root/second").exists());
    let req = request(f.source.to_string_lossy().into_owned(), f.output.clone());
    req.claims
        .reserve(&[f.output.join("root/second/subitem")])
        .unwrap();
    assert!(execute(req).await.is_err());
    assert!(!f.output.join("root/second").exists());
}
#[tokio::test]
async fn command_line_plain_torrent_and_magnet_dispatch() {
    let f = Fixture::new(false);
    let (peer, _) = f.seeder(0xf0, None).await;
    let (url, _) = tracker(f.digest, vec![peer], false).await;
    let source = f.file(&url).source;
    let run = |flags: &[&str], source: String| {
        let mut args = vec![
            "--json".to_string(),
            "--skip-proxy".to_string(),
            "--no-dht".to_string(),
            "--retries".to_string(),
            "0".to_string(),
            "-d".to_string(),
            f.output.to_string_lossy().into_owned(),
        ];
        args.extend(flags.iter().map(|v| v.to_string()));
        args.push(source);
        crate::download::run(args)
    };
    let info = run(&["--bt-info"], source).await.unwrap();
    assert_eq!(info["infoHash"], hex::encode(f.digest));
    assert!(!f.output.exists());
    let result = run(&["--bt-select", "1"], f.magnet(&url).source)
        .await
        .unwrap();
    assert_eq!(result["files"].as_array().unwrap().len(), 1);
    assert!(f.path(1).is_file());
    assert!(!f.path(0).exists() && !f.path(2).exists());
}

#[test]
fn tracker_dictionary_and_ipv6_share_one_validated_reply() {
    let mut v6 = std::net::Ipv6Addr::LOCALHOST.octets().to_vec();
    v6.extend_from_slice(&6881u16.to_be_bytes());
    let reply = Item::dict([
        (
            b"peers",
            List(vec![Item::dict([
                (b"ip", Bytes(b"127.0.0.1")),
                (b"port", Int(8080)),
            ])]),
        ),
        (b"peers6", Bytes(&v6)),
    ])
    .encode();
    assert_eq!(
        discovery::tracker_payload(&reply).unwrap(),
        vec![
            Endpoint::new(HOST, 8080).unwrap(),
            Endpoint::new("::1", 6881).unwrap()
        ]
    );
    let rejected = Item::dict([(b"failure reason", Bytes(b"private"))]).encode();
    assert!(discovery::tracker_payload(&rejected).is_err());
    assert!(discovery::tracker_payload(&vec![b'0'; 1024 * 1024 + 1]).is_err());
}
#[tokio::test]
async fn shared_rate_limiter_applies_to_parallel_peers() {
    let f = Fixture::new(false);
    let (a, _) = f.seeder(0xa0, None).await;
    let (b, _) = f.seeder(0x50, None).await;
    let (url, _) = tracker(f.digest, vec![a, b], false).await;
    let mut req = f.file(&url);
    req.rate_limiter = Some(RateLimiter::new(512 * 1024));
    let start = std::time::Instant::now();
    f.check(&execute(req).await.unwrap());
    // 约 385 KiB，减去 64 KiB 初始突发，512 KiB/s 的批次限速不应按每个节点分别计算。
    assert!(start.elapsed() >= Duration::from_millis(550));
}
#[tokio::test]
async fn archive_only_extracted_after_successful_whole_file_checksum() {
    let mut f = Fixture::new(false);
    let text = b"local test";
    let mut header = tar::Header::new_gnu();
    header.set_size(text.len() as u64);
    header.set_mode(0o600);
    header.set_cksum();
    let mut archive = tar::Builder::new(vec![]);
    archive
        .append_data(&mut header, "inside.txt", &text[..])
        .unwrap();
    let bytes = archive.into_inner().unwrap();
    let info = Item::dict([
        (b"name", Bytes(b"bundle.tar")),
        (b"length", Int(bytes.len() as i64)),
        (b"piece length", Int(PL as i64)),
        (b"pieces", Bytes(&hash(&bytes))),
    ])
    .encode();
    f.digest = hash(&info);
    f.payload = Arc::new(bytes);
    f.raw = Arc::new(info);
    let (peer, _) = f.seeder(0x80, None).await;
    let (url, _) = tracker(f.digest, vec![peer], false).await;
    let mut wrong = f.file(&url);
    wrong.extract = true;
    wrong.sha256 = Some("0".repeat(64));
    assert_eq!(execute(wrong).await.unwrap_err().code, "CHECKSUM_MISMATCH");
    assert!(!f.output.join("bundle").exists());
    let mut req = f.file(&url);
    req.extract = true;
    req.sha256 = Some(hex::encode(sha2::Sha256::digest(&*f.payload)));
    let result = execute(req).await.unwrap();
    assert_eq!(result["downloadedPieces"], 0);
    let path = Path::new(result["files"][0]["extractedTo"].as_str().unwrap());
    assert_eq!(path, f.output.join("bundle"));
    assert_eq!(fs::read(path.join("inside.txt")).unwrap(), text);
}
#[tokio::test]
async fn mismatched_udp_transaction_never_reaches_peer() {
    let f = Fixture::new(false);
    let (port, stats) = f.seeder(0xf0, None).await;
    let socket = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    let url = format!("udp://{}/announce", socket.local_addr().unwrap());
    let invalid = tokio::spawn(async move {
        let mut buf = [0u8; 128];
        let (n, from) = socket.recv_from(&mut buf).await.unwrap();
        assert_eq!(n, 16);
        let mut response = buf[8..16].to_vec();
        response[7] ^= 1;
        response.extend_from_slice(&[0; 8]);
        response.extend_from_slice(&packed(port));
        socket.send_to(&response, from).await.unwrap();
    });
    assert!(execute(f.file(&url)).await.is_err());
    invalid.await.unwrap();
    assert!(stats.peer_ids.lock().is_empty());
}
