//! 先验完整分片再写入所选区间。未选中文件的边界数据留在专属缓存，不创建其输出路径。
use super::{Error, Hash, MAX_META, Result, Value, json, metadata::Torrent};
use crate::download::{
    self, TorrentRequest, atomic_write, checksums, confined, no_links, regular_file,
};
use std::{
    collections::BTreeSet,
    fs,
    io::{Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
    sync::Arc,
};

pub(super) fn segment(name: &str) -> Result<&str> {
    download::safe_segment(name)?;
    Ok(name)
}
pub(super) fn cachedir(root: &Path, digest: &Hash) -> Result<PathBuf> {
    confined(
        root,
        Path::new(&format!(".phuket-bt-{}", hex::encode(digest))),
    )
}
fn limited(path: &Path, limit: usize) -> Result<Vec<u8>> {
    let file = regular_file(path, "rb")?;
    let mut data = Vec::new();
    file.take((limit + 1) as u64).read_to_end(&mut data)?;
    Ok(data)
}
pub(super) fn read_source(path: &Path) -> Result<Vec<u8>> {
    limited(path, MAX_META)
}
pub(super) fn read_cache(root: &Path, digest: &Hash) -> Result<Option<Vec<u8>>> {
    let path = confined(&cachedir(root, digest)?, Path::new("info"))?;
    if !path.try_exists()? {
        return Ok(None);
    }
    let raw = limited(&path, MAX_META)?;
    Ok((raw.len() <= MAX_META && super::hash(&raw) == *digest).then_some(raw))
}

pub(super) struct Store {
    pub meta: Arc<Torrent>,
    pub wanted: Vec<bool>,
    cache: PathBuf,
    paths: Vec<PathBuf>,
    selected: Vec<bool>,
}
struct Segment {
    file: usize,
    file_offset: u64,
    start: usize,
    end: usize,
}
impl Store {
    pub fn prepare(
        meta: Arc<Torrent>,
        request: &TorrentRequest,
        raw: Option<Vec<u8>>,
    ) -> Result<Self> {
        let selected = meta.select(request.select.as_deref())?;
        if (request.sha256.is_some() || request.md5.is_some())
            && selected.iter().filter(|v| **v).count() != 1
        {
            return Err(Error::bad("校验整文件摘要时只能选择一个种子文件。"));
        }
        let root = no_links(&request.root)?;
        let cache = cachedir(&root, &meta.digest)?;
        let mut paths = Vec::with_capacity(meta.files.len());
        let mut wanted = vec![false; meta.count()];
        let mut claims = vec![cache.clone()];
        for (i, entry) in meta.files.iter().enumerate() {
            let path = confined(&root, Path::new(&entry.name))?;
            if selected[i] {
                claims.push(path.clone());
                if request.extract {
                    claims.push(download::extract_dest(&path)?);
                }
                if entry.len > 0 {
                    let first = (entry.start / meta.piece_len as u64) as usize;
                    let last = ((entry.end() - 1) / meta.piece_len as u64) as usize;
                    wanted[first..=last].fill(true);
                }
            }
            paths.push(path);
        }
        request.claims.reserve(&claims)?;
        let state = confined(&cache, Path::new(".phuket-bt-state.json"))?;
        let digest = hex::encode(meta.digest);
        let mut owned = BTreeSet::<String>::new();
        if state.try_exists()? {
            let bytes = limited(&state, 64 * 1024 * 1024)?;
            if bytes.len() <= 64 * 1024 * 1024
                && let Ok(value) = serde_json::from_slice::<Value>(&bytes)
                && value["info_hash"] == digest
                && let Some(names) = value["files"].as_array()
                && names.iter().all(Value::is_string)
            {
                owned.extend(names.iter().filter_map(Value::as_str).map(str::to_owned));
            }
        }
        // 所有已存在的目标均先以不截断模式核验，避免发现后一个是硬链接时已创建前面的文件。
        let mut exists = vec![false; paths.len()];
        for (i, path) in paths.iter().enumerate().filter(|(i, _)| selected[*i]) {
            if path.try_exists()? {
                if !request.overwrite && !owned.contains(&meta.files[i].name) {
                    return Err(Error::conflict(
                        "目标文件已存在且不属于本次下载，如需替换请明确指定 --overwrite。",
                    ));
                }
                regular_file(path, "r+b")?;
                exists[i] = true;
            }
        }
        for (i, path) in paths.iter().enumerate().filter(|(i, _)| selected[*i]) {
            if !exists[i] {
                let parent = path.parent().ok_or_else(|| Error::bad("输出目录无效。"))?;
                fs::create_dir_all(no_links(parent)?)?;
                regular_file(path, "xb")?;
            }
            owned.insert(meta.files[i].name.clone());
        }
        fs::create_dir_all(no_links(&cache)?)?;
        atomic_write(
            &state,
            &serde_json::to_vec(&json!({"info_hash":digest,"files":owned}))?,
        )?;
        if let Some(raw) = raw {
            atomic_write(&confined(&cache, Path::new("info"))?, &raw)?;
        }
        Ok(Self {
            meta,
            cache,
            selected,
            paths,
            wanted,
        })
    }
    fn segments(&self, index: usize) -> impl Iterator<Item = Segment> + '_ {
        let first = index as u64 * self.meta.piece_len as u64;
        let last = first + self.meta.size(index) as u64;
        let file = self.meta.files.partition_point(|file| file.end() <= first);
        self.meta.files[file..]
            .iter()
            .enumerate()
            .take_while(move |(_, entry)| entry.start < last)
            .filter_map(move |(i, entry)| {
                let start = first.max(entry.start);
                let end = last.min(entry.end());
                (start < end).then(|| Segment {
                    file: file + i,
                    file_offset: start - entry.start,
                    start: (start - first) as usize,
                    end: (end - first) as usize,
                })
            })
    }
    fn boundary(&self, index: usize) -> Result<PathBuf> {
        confined(&self.cache, Path::new(&format!("boundary-{index}")))
    }
    pub fn read_verified(&self, index: usize) -> Result<Option<Vec<u8>>> {
        if self.wanted.get(index) != Some(&true) {
            return Ok(None);
        }
        let mut data = vec![0u8; self.meta.size(index)];
        for seg in self.segments(index) {
            let mut path = &self.paths[seg.file];
            let mut offset = seg.file_offset;
            let boundary;
            if !self.selected[seg.file] {
                boundary = self.boundary(index)?;
                if boundary.try_exists()? {
                    path = &boundary;
                    offset = seg.start as u64;
                }
            }
            if !path.try_exists()? {
                return Ok(None);
            }
            let mut file = regular_file(path, "rb")?;
            file.seek(SeekFrom::Start(offset))?;
            if let Err(e) = file.read_exact(&mut data[seg.start..seg.end]) {
                if e.kind() == std::io::ErrorKind::UnexpectedEof {
                    return Ok(None);
                }
                return Err(e.into());
            }
        }
        Ok(self.meta.valid(index, &data).then_some(data))
    }
    pub fn missing(&self, reuse: bool) -> Result<Vec<usize>> {
        let mut missing = Vec::new();
        for (i, wanted) in self.wanted.iter().enumerate() {
            if *wanted && (!reuse || self.read_verified(i)?.is_none()) {
                missing.push(i);
            }
        }
        Ok(missing)
    }
    pub fn commit(&self, index: usize, data: &[u8]) -> Result<bool> {
        if self.wanted.get(index) != Some(&true) || !self.meta.valid(index, data) {
            return Ok(false);
        }
        let mut boundary = false;
        for seg in self.segments(index) {
            if !self.selected[seg.file] {
                boundary = true;
                continue;
            }
            let mut file = regular_file(&self.paths[seg.file], "r+b")?;
            file.seek(SeekFrom::Start(seg.file_offset))?;
            file.write_all(&data[seg.start..seg.end])?;
        }
        if boundary {
            atomic_write(&self.boundary(index)?, data)?;
        }
        Ok(true)
    }
    pub fn complete(&self, request: &TorrentRequest) -> Result<Vec<Value>> {
        let mut out = Vec::new();
        for (index, path) in self
            .paths
            .iter()
            .enumerate()
            .filter(|(i, _)| self.selected[*i])
        {
            let size = self.meta.files[index].len;
            let file = regular_file(path, "r+b")?;
            if file.metadata()?.len() < size {
                return Err(Error::upstream("下载文件不完整，未进行解包或做种。"));
            }
            file.set_len(size)?;
            drop(file);
            let mut record = checksums(
                path,
                request.sha256.as_deref(),
                request.md5.as_deref(),
                request.report_hash,
            )?;
            record["path"] = json!(path);
            record["bytes"] = json!(size);
            out.push(record);
        }
        if request.extract {
            for (index, record) in self
                .selected
                .iter()
                .enumerate()
                .filter_map(|(i, v)| v.then_some(i))
                .zip(out.iter_mut())
            {
                record["extractedTo"] = json!(download::extract_archive(&self.paths[index])?);
            }
        }
        Ok(out)
    }
}
