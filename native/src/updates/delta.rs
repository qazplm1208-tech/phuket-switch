//! 兼容 Electron 的外置 gzip 块表和连续区间算法，但基包只能是原生版缓存。
//! 块校验串只用于定位可复制片段，绝不代替最终整包 SHA-512。
use super::{
    Kind, Mode, Outcome, Platform,
    feed::{Feed, FileSpec, stable},
    storage::{self, Cache},
};
use flate2::read::GzDecoder;
use serde::Deserialize;
use std::{collections::HashMap, io::Read, path::PathBuf};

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
    pub base: PathBuf,
    pub operations: Vec<Operation>,
    pub map: Vec<u8>,
}
fn operations(old: &Table, new: &Table, total: u64) -> Option<Vec<Operation>> {
    if old.version != new.version {
        return None;
    }
    let mut index = HashMap::new();
    let mut pos = 0;
    for (key, &size) in old.blocks.checksums.iter().zip(&old.blocks.sizes) {
        index.entry((key, size)).or_insert(pos);
        pos += size;
    }
    let mut plan: Vec<Operation> = Vec::new();
    let mut offset = 0;
    let mut remote = 0;
    for (key, &size) in new.blocks.checksums.iter().zip(&new.blocks.sizes) {
        let local = index.get(&(key, size)).copied();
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
    if offset != total
        || remote * 10 >= total * 9
        || plan.iter().filter(|op| op.local.is_none()).count() > 96
    {
        return None;
    }
    Some(plan)
}
async fn build(
    cache: &Cache,
    feed: &Feed,
    platform: &Platform,
    version: &str,
    spec: &FileSpec,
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
    let Some(operations) = operations(&previous, &next, spec.size) else {
        return Ok(None);
    };
    Ok(Some(Plan {
        base,
        operations,
        map: bytes,
    }))
}
pub(super) async fn plan(
    cache: &Cache,
    feed: &Feed,
    platform: &Platform,
    version: &str,
    spec: &FileSpec,
) -> Outcome<Option<Plan>> {
    match build(cache, feed, platform, version, spec).await {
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
            operations(&old, &new, 8).unwrap(),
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
        assert!(operations(&old, &different, 8).is_none());
    }
}
