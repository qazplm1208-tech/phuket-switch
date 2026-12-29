//! 兼容 Electron 的外置 gzip 块表和连续区间算法，但基包只能是原生版缓存。
//! 原生块摘要还用于剔除损坏的本地片段，绝不代替最终整包 SHA-512。
use super::{
    Issue, Kind, Mode, Outcome, Platform,
    feed::{Feed, FileSpec, stable},
    storage::{self, Cache},
};
use base64::{Engine, engine::general_purpose::STANDARD};
use flate2::read::GzDecoder;
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    fs::File,
    io::{Read, Seek, SeekFrom},
};
use tokio_util::sync::CancellationToken;

const NATIVE_MAP: &str = "native-sha256-64k-v1";
const BLOCK_SIZE: usize = 64 * 1024;
const MAX_RANGES: usize = 96;
// 缓存局部修复至多多出 8 个区间；大面积损坏（超过 96 块）直接放弃差分。
const MAX_EXTRA_RANGES: usize = 8;
const MAX_DAMAGED: usize = 96;

#[derive(Deserialize)]
struct Map {
    version: String,
    files: Vec<Blocks>,
}
#[derive(Deserialize)]
struct Blocks {
    offset: u64,
    sizes: Vec<u64>,
    checksums: Vec<String>,
}
struct Table {
    version: String,
    blocks: Blocks,
}

fn native_digest(key: &str) -> Option<[u8; 32]> {
    let mut digest = [0; 32];
    (key.len() == 44 && STANDARD.decode_slice(key, &mut digest).ok() == Some(digest.len()))
        .then_some(digest)
}

fn parse(data: &[u8], total: u64) -> Option<Table> {
    if data.is_empty() || data.len() > 4 * 1024 * 1024 {
        return None;
    }
    let mut bytes = Vec::new();
    GzDecoder::new(data)
        .take(8 * 1024 * 1024 + 1)
        .read_to_end(&mut bytes)
        .ok()?;
    if bytes.len() > 8 * 1024 * 1024 {
        return None;
    }
    let mut map: Map = serde_json::from_slice(&bytes).ok()?;
    if map.files.len() != 1 || map.version.trim().is_empty() {
        return None;
    }
    let blocks = map.files.pop()?;
    if blocks.offset != 0
        || blocks.sizes.len() > 100_000
        || blocks.sizes.len() != blocks.checksums.len()
        || blocks.sizes.contains(&0)
        || blocks
            .sizes
            .iter()
            .try_fold(0_u64, |a, b| a.checked_add(*b))?
            != total
        || blocks
            .checksums
            .iter()
            .any(|s| s.trim().is_empty() || s.len() > 512)
    {
        return None;
    }
    if map.version == NATIVE_MAP
        && (blocks.sizes.iter().any(|&n| n > BLOCK_SIZE as u64)
            || blocks
                .checksums
                .iter()
                .any(|key| native_digest(key).is_none()))
    {
        return None;
    }
    Some(Table {
        version: map.version,
        blocks,
    })
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Operation {
    pub local: Option<u64>,
    pub start: u64,
    pub end: u64,
}
pub(super) struct Plan {
    pub base: File,
    pub operations: Vec<Operation>,
    pub map: Vec<u8>,
}
type Index<'a> = HashMap<(&'a str, u64), Source>;

struct Source {
    offset: u64,
    verified: bool,
}

fn index(old: &Table) -> Index<'_> {
    let mut index = HashMap::new();
    let mut pos = 0;
    for (key, &size) in old.blocks.checksums.iter().zip(&old.blocks.sizes) {
        index.entry((key.as_str(), size)).or_insert(Source {
            offset: pos,
            verified: false,
        });
        pos += size;
    }
    index
}

fn remote_ranges(plan: &[Operation], resume: u64) -> usize {
    plan.iter()
        .filter(|op| op.local.is_none() && op.end > resume)
        .count()
}

fn operations(index: &Index<'_>, new: &Table, total: u64) -> Option<Vec<Operation>> {
    let mut plan: Vec<Operation> = Vec::new();
    let mut offset = 0;
    let mut remote = 0;
    for (key, &size) in new.blocks.checksums.iter().zip(&new.blocks.sizes) {
        let local = index.get(&(key.as_str(), size)).map(|src| src.offset);
        if local.is_none() {
            remote += size;
        }
        let end = offset + size;
        if let Some(last) = plan.last_mut()
            && last.local.map(|p| p + (last.end - last.start)) == local
        {
            last.end = end;
        } else {
            plan.push(Operation {
                local,
                start: offset,
                end,
            });
        }
        offset = end;
    }
    if offset != total || remote * 10 >= total * 9 || remote_ranges(&plan, 0) > MAX_RANGES {
        return None;
    }
    Some(plan)
}

// 先淘汰不值得做差分的计划。仅在发送第一个包体请求前核对尚需复制的原生块；
// 旧格式的校验串不一定是 SHA-256，仍按原规则匹配，最终都要过整包 SHA-512。
fn checked_operations(
    old: &Table,
    new: &Table,
    total: u64,
    resume: u64,
    base: &mut (impl Read + Seek),
    cancel: &CancellationToken,
) -> Outcome<Option<Vec<Operation>>> {
    if old.version != new.version {
        return Ok(None);
    }
    if cancel.is_cancelled() {
        return Err(Issue::cancelled());
    }
    let mut index = index(old);
    let Some(initial) = operations(&index, new, total) else {
        return Ok(None);
    };
    if new.version != NATIVE_MAP {
        return Ok(Some(initial));
    }

    let mut buffer = vec![0; BLOCK_SIZE];
    let mut end = 0;
    let mut position = None;
    let mut damaged = 0;
    for (key, &size) in new.blocks.checksums.iter().zip(&new.blocks.sizes) {
        if cancel.is_cancelled() {
            return Err(Issue::cancelled());
        }
        end += size;
        let pair = (key.as_str(), size);
        let Some(source) = index.get_mut(&pair) else {
            continue;
        };
        if end <= resume || source.verified {
            continue;
        }
        // 断点落在块中时仍验完整块；复制时只取断点之后的后缀。
        if Some(source.offset) != position {
            base.seek(SeekFrom::Start(source.offset))?;
        }
        let block = buffer
            .get_mut(..size as usize)
            .ok_or_else(Issue::manifest)?;
        if let Err(e) = base.read_exact(block) {
            if e.kind() == std::io::ErrorKind::UnexpectedEof {
                return Ok(None);
            }
            return Err(e.into());
        }
        position = Some(source.offset + size);
        if native_digest(key) == Some(Sha256::digest(block).into()) {
            source.verified = true;
        } else {
            index.remove(&pair);
            damaged += 1;
            if damaged > MAX_DAMAGED {
                return Ok(None);
            }
        }
    }
    if cancel.is_cancelled() {
        return Err(Issue::cancelled());
    }
    if damaged == 0 {
        return Ok(Some(initial));
    }
    // 删除损坏的来源后只重排一次，坏块可与原远端范围合并；不按坏块逐个发请求。
    // 断点之前已完成的请求不能计入后续的新增请求预算。
    let limit = remote_ranges(&initial, resume) + MAX_EXTRA_RANGES;
    Ok(operations(&index, new, total).filter(|ops| remote_ranges(ops, resume) <= limit))
}

async fn build(
    cache: &Cache,
    feed: &Feed,
    platform: &Platform,
    version: &str,
    spec: &FileSpec,
    resume: u64,
    cancel: &CancellationToken,
) -> Outcome<Option<Plan>> {
    if platform.mode != Mode::Nsis || stable(&platform.current).is_none_or(|v| v.major < 2) {
        return Ok(None);
    }
    let old = super::setup_name(&platform.current);
    let base = cache.stage.join(&old);
    let Some(size @ 1..=1_073_741_824) = storage::size(&base)? else {
        return Ok(None);
    };
    let local = cache.stage.join(format!("{old}.blockmap"));
    let previous = match storage::size(&local)? {
        Some(n) if n <= 4 * 1024 * 1024 => parse(&storage::read(&local, n)?, size),
        _ => None,
    };
    let previous = match previous {
        Some(table) => table,
        None => {
            feed.blockmap(&platform.current, |bytes| parse(bytes, size))
                .await?
                .0
        }
    };
    let (next, bytes) = feed
        .blockmap(version, |bytes| {
            parse(bytes, spec.size).filter(|map| map.version == previous.version)
        })
        .await?;
    let total = spec.size;
    let token = cancel.clone();
    // 每次计划至多一个阻塞任务。沿用受保护的同一只读句柄，校验和复制之间不重开路径。
    tokio::task::spawn_blocking(move || {
        let mut file = storage::open(&base, false, false)?;
        if file.metadata()?.len() != size {
            return Ok(None);
        }
        let operations = checked_operations(&previous, &next, total, resume, &mut file, &token)?;
        Ok(operations.map(|operations| Plan {
            base: file,
            operations,
            map: bytes,
        }))
    })
    .await
    .map_err(|_| Issue::storage())?
}
pub(super) async fn plan(
    cache: &Cache,
    feed: &Feed,
    platform: &Platform,
    version: &str,
    spec: &FileSpec,
    resume: u64,
    cancel: &CancellationToken,
) -> Outcome<Option<Plan>> {
    match build(cache, feed, platform, version, spec, resume, cancel).await {
        Err(e) if e.retry.is_zero() && !matches!(e.kind, Kind::Storage | Kind::Cancelled) => {
            Ok(None)
        }
        other => other,
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    fn encoded(value: serde_json::Value) -> Vec<u8> {
        use std::io::Write;
        let mut encoder = flate2::write::GzEncoder::new(Vec::new(), Default::default());
        encoder.write_all(value.to_string().as_bytes()).unwrap();
        encoder.finish().unwrap()
    }
    #[test]
    fn blockmap_bounds_and_coalescing() {
        let map = |checks: Vec<&str>, sizes: Vec<u64>| {
            encoded(json!({"version":"2","files":[{"offset":0,"sizes":sizes,"checksums":checks}]}))
        };
        let old = parse(&map(vec!["a", "b", "c", "d"], vec![2, 2, 2, 2]), 8).unwrap();
        let new = parse(&map(vec!["c", "d", "x", "y"], vec![2, 2, 2, 2]), 8).unwrap();
        assert_eq!(
            operations(&index(&old), &new, 8).unwrap(),
            [
                Operation {
                    local: Some(4),
                    start: 0,
                    end: 4
                },
                Operation {
                    local: None,
                    start: 4,
                    end: 8
                }
            ]
        );
        assert!(parse("错误".as_bytes(), 1).is_none());
        for invalid in [
            map(vec!["a"], vec![0]),
            map(vec!["a"], vec![2, 6]),
            map(vec![""], vec![8]),
            map(vec!["a", "b"], vec![u64::MAX, 9]),
        ] {
            assert!(parse(&invalid, 8).is_none());
        }
        let different = parse(&map(vec!["a"], vec![8]), 8).unwrap();
        assert!(operations(&index(&old), &different, 8).is_none());
    }

    fn native(data: &[u8]) -> Table {
        let keys = data
            .iter()
            .map(|n| STANDARD.encode(Sha256::digest([*n])))
            .collect::<Vec<_>>();
        let map = encoded(json!({"version":NATIVE_MAP,"files":[{"offset":0,
                     "sizes":vec![1; data.len()],"checksums":keys}]}));
        parse(&map, data.len() as u64).unwrap()
    }

    #[test]
    fn native_map_rejects_oversized_blocks_and_non_sha256_keys() {
        let single = |size: u64, key: &str| {
            let map = encoded(json!({"version":NATIVE_MAP,"files":[{"offset":0,
                         "sizes":[size],"checksums":[key]}]}));
            parse(&map, size)
        };
        let hash = STANDARD.encode([0; 32]);
        assert!(single(BLOCK_SIZE as u64, &hash).is_some());
        assert!(single(BLOCK_SIZE as u64 + 1, &hash).is_none());
        assert!(single(1 << 30, &hash).is_none());
        assert!(single(1, &"!".repeat(44)).is_none());
        assert!(single(1, &STANDARD.encode([0; 31])).is_none());
        assert!(single(1, &STANDARD.encode([0; 33])).is_none());
    }

    #[test]
    fn repair_keeps_byte_range_and_fragmentation_budgets() {
        let bytes: Vec<u8> = (0..200).collect();
        let old = native(&bytes);
        let run = |target: &[u8], bad: Vec<usize>| {
            let mut data = bytes.clone();
            for at in bad {
                data[at] ^= 1;
            }
            checked_operations(
                &old,
                &native(target),
                target.len() as u64,
                0,
                &mut std::io::Cursor::new(data),
                &CancellationToken::new(),
            )
            .unwrap()
        };
        let alternating = |count| (0..count).flat_map(|n| [n as u8, 255]).collect::<Vec<_>>();
        assert_eq!(
            remote_ranges(&run(&alternating(96), vec![]).unwrap(), 0),
            96
        );
        assert!(run(&alternating(97), vec![]).is_none());
        let sparse = |n| (0..n).map(|n| n * 2 + 1).collect::<Vec<_>>();
        assert_eq!(remote_ranges(&run(&bytes, sparse(8)).unwrap(), 0), 8);
        assert!(run(&bytes, sparse(9)).is_none());
        assert_eq!(
            remote_ranges(&run(&bytes, (0..96).collect()).unwrap(), 0),
            1
        );
        assert!(run(&bytes, (0..97).collect()).is_none());
        let mut ninety = [255; 10];
        ninety[..2].copy_from_slice(&[0, 1]);
        assert!(run(&ninety, vec![]).is_some());
        assert!(run(&ninety, vec![0]).is_none());
    }

    #[test]
    fn skipped_requests_never_expand_the_remaining_repair_budget() {
        // 坏来源 0 同时出现在前缀和后缀。重排会合并已完成的十个旧区间；
        // 不能借此给断点之后的九个新请求放行。
        for n in [8, 9] {
            let mut data = [255, 0].repeat(10);
            let resume = data.len() as u64;
            data.extend([1, 0].repeat(n));
            data.push(1);
            let result = checked_operations(
                &native(&[0, 1]),
                &native(&data),
                data.len() as u64,
                resume,
                &mut std::io::Cursor::new([9, 1]),
                &CancellationToken::new(),
            )
            .unwrap();
            assert_eq!(result.is_some(), n == 8);
        }
    }

    #[test]
    fn verification_skips_prefix_remote_and_duplicate_sources_and_stops_on_cancel() {
        struct Reader {
            input: std::io::Cursor<Vec<u8>>,
            reads: Vec<u64>,
            stop: Option<CancellationToken>,
        }
        impl Seek for Reader {
            fn seek(&mut self, pos: SeekFrom) -> std::io::Result<u64> {
                self.input.seek(pos)
            }
        }
        impl Read for Reader {
            fn read(&mut self, data: &mut [u8]) -> std::io::Result<usize> {
                self.reads.push(self.input.position());
                if let Some(token) = self.stop.take() {
                    token.cancel();
                }
                self.input.read(data)
            }
        }
        let mut reader = Reader {
            input: std::io::Cursor::new(vec![10, 20, 30]),
            reads: Vec::new(),
            stop: None,
        };
        let old = native(&[10, 20, 30]);
        let new = native(&[10, 40, 30, 30, 20]);
        let cancel = CancellationToken::new();
        let plan = checked_operations(&old, &new, 5, 1, &mut reader, &cancel)
            .unwrap()
            .unwrap();
        assert_eq!(reader.reads, [2, 1]);
        assert_eq!(remote_ranges(&plan, 1), 1);
        reader.reads.clear();
        reader.stop = Some(cancel.clone());
        assert!(matches!(
            checked_operations(&old, &new, 5, 0, &mut reader, &cancel),
            Err(Issue {
                kind: Kind::Cancelled,
                ..
            })
        ));
        assert_eq!(reader.reads, [0]);
    }
}
