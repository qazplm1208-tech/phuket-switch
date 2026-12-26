//! 归档只解出普通文件与目录。先写入同级私有空目录，全部校验通过后再发布。
use super::{
    confined,
    files::{mkdir, path_key, publish},
    no_links, regular_file, safe_segment,
};
use crate::{Error, Result};
use std::{
    collections::HashSet,
    io::{self, Read, Write},
    path::{Path, PathBuf},
};

const MAX_ENTRIES: usize = 100_000;
const MAX_BYTES: u64 = 8 * 1024 * 1024 * 1024;
const EXTENSIONS: [&str; 6] = [".tar.gz", ".tar.bz2", ".tar.xz", ".tgz", ".zip", ".tar"];

fn invalid() -> Error {
    Error::bad("压缩包已损坏、内容截断或使用了不支持的格式。")
}
fn unsafe_member() -> Error {
    Error::bad("压缩包包含不安全的路径、链接或特殊文件。")
}

pub fn extract_dest(path: &Path) -> Result<PathBuf> {
    let path = no_links(path)?;
    let name = path
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or_else(invalid)?;
    let lower = name.to_ascii_lowercase();
    let extension = EXTENSIONS
        .into_iter()
        .find(|suffix| lower.ends_with(suffix))
        .ok_or_else(|| Error::bad("不支持该压缩包后缀。"))?;
    let stem = &name[..name.len() - extension.len()];
    confined(
        path.parent().ok_or_else(invalid)?,
        Path::new(if stem.is_empty() { "extracted" } else { stem }),
    )
}

struct Stage<'a> {
    root: &'a Path,
    count: usize,
    size: u64,
    entries: HashSet<String>,
}

impl Stage<'_> {
    fn member(
        &mut self,
        name: &str,
        size: u64,
        directory: bool,
        reader: &mut impl Read,
    ) -> Result<()> {
        self.count += 1;
        if self.count > MAX_ENTRIES || size > MAX_BYTES - self.size {
            return Err(Error::bad("压缩包超过 10 万个条目或 8 GiB 解压上限。"));
        }
        self.size += size;
        if name.is_empty()
            || name.starts_with(['/', '\\'])
            || name.contains('\\')
            || name.len() > 4096
        {
            return Err(unsafe_member());
        }
        let mut clean = name.strip_suffix('/').unwrap_or(name);
        while let Some(rest) = clean.strip_prefix("./") {
            clean = rest;
        }
        if (clean.is_empty() || clean == ".") && directory {
            return Ok(());
        }
        let mut relative = PathBuf::new();
        for piece in clean.split('/') {
            safe_segment(piece)?;
            relative.push(piece);
        }
        let path = confined(self.root, &relative)?;
        if !self.entries.insert(path_key(&relative)) {
            return Err(Error::bad("压缩包包含重复或冲突的路径。"));
        }
        if directory {
            if size != 0 {
                return Err(unsafe_member());
            }
            return mkdir(&path);
        }
        mkdir(path.parent().ok_or_else(invalid)?)?;
        let mut dest = regular_file(&path, "xb")?;
        // 不使用归档提供的权限、所有者、时间或文件类型，也不信任声明长度。
        let copied = io::copy(&mut reader.take(size), &mut dest).map_err(|_| invalid())?;
        let mut extra = [0u8; 1];
        if copied != size || reader.read(&mut extra).map_err(|_| invalid())? != 0 {
            return Err(invalid());
        }
        dest.flush()?;
        Ok(())
    }

    fn zip(&mut self, file: std::fs::File) -> Result<()> {
        let mut archive = zip::ZipArchive::new(file).map_err(|_| invalid())?;
        if archive.len() > MAX_ENTRIES {
            return Err(Error::bad("ZIP 文件条目数量超出上限。"));
        }
        for i in 0..archive.len() {
            let mut entry = archive.by_index(i).map_err(|_| invalid())?;
            let mode = entry.unix_mode().unwrap_or_default() & 0o170000;
            if !matches!(mode, 0 | 0o100000 | 0o040000)
                || entry.is_symlink()
                || entry.name_raw().contains(&0)
            {
                return Err(unsafe_member());
            }
            let name = entry.name().to_owned();
            self.member(&name, entry.size(), entry.is_dir(), &mut entry)?;
        }
        Ok(())
    }

    fn tar(&mut self, reader: impl Read) -> Result<()> {
        let mut archive = tar::Archive::new(reader);
        for entry in archive.entries().map_err(|_| invalid())? {
            let mut entry = entry.map_err(|_| invalid())?;
            let kind = entry.header().entry_type();
            if !matches!(kind, tar::EntryType::Regular | tar::EntryType::Directory) {
                return Err(unsafe_member());
            }
            if let Some(pax) = entry.pax_extensions().map_err(|_| invalid())? {
                for item in pax {
                    let item = item.map_err(|_| invalid())?;
                    if item.key_bytes().starts_with(b"GNU.sparse")
                        || item.key_bytes() == b"SCHILY.realsize"
                    {
                        return Err(unsafe_member());
                    }
                }
            }
            let name =
                String::from_utf8(entry.path_bytes().into_owned()).map_err(|_| unsafe_member())?;
            self.member(&name, entry.size(), kind.is_dir(), &mut entry)?;
        }
        // 读完压缩流尾部触发格式校验，限制额外填充量。
        if io::copy(
            &mut archive.into_inner().take(1024 * 1024 + 1),
            &mut io::sink(),
        )
        .map_err(|_| invalid())?
            > 1024 * 1024
        {
            return Err(invalid());
        }
        Ok(())
    }
}

pub fn extract_archive(path: &Path) -> Result<PathBuf> {
    let dest = extract_dest(path)?;
    if dest.try_exists()? {
        return Err(Error::conflict("解压目录已存在，不会合并或覆盖。"));
    }
    let parent = dest.parent().ok_or_else(invalid)?;
    let temp = tempfile::Builder::new()
        .prefix(".phuket-unpack-")
        .tempdir_in(parent)?;
    let mut stage = Stage {
        root: temp.path(),
        count: 0,
        size: 0,
        entries: HashSet::new(),
    };
    let name = path
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or_else(invalid)?
        .to_ascii_lowercase();
    let source = regular_file(path, "rb")?;
    if name.ends_with(".zip") {
        stage.zip(source)?;
    } else if name.ends_with(".tar.gz") || name.ends_with(".tgz") {
        stage.tar(flate2::read::MultiGzDecoder::new(source))?;
    } else if name.ends_with(".tar.bz2") {
        stage.tar(bzip2::read::MultiBzDecoder::new(source))?;
    } else if name.ends_with(".tar.xz") {
        // 限制压缩字典，不能让小归档仅凭头部声明就占满内存。
        stage.tar(lzma_rust2::XzReader::new_mem_limit(
            source,
            true,
            128 * 1024,
        ))?;
    } else {
        stage.tar(source)?;
    }
    publish(temp.path(), &dest, false)?;
    // 目录已经移动；不再让临时目录析构函数访问先前的名称。
    let _ = temp.keep();
    Ok(dest)
}
