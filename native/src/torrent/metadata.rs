//! BitTorrent v1 元数据、磁力链接及选择器。先校验全部路径，再接触下载目录。
use super::{
    Error, Hash, Result, Value,
    codec::{self, Item},
    files, hash, json,
};
use std::{collections::HashSet, path::PathBuf};

pub(super) struct Magnet {
    pub digest: Hash,
    pub trackers: Vec<String>,
}
fn base32(raw: &str) -> Option<Hash> {
    if raw.len() != 32 {
        return None;
    }
    let mut result = [0u8; 20];
    let (mut bits, mut pending, mut written) = (0u8, 0u16, 0usize);
    for b in raw.bytes().map(|v| v.to_ascii_uppercase()) {
        let val = match b {
            b'A'..=b'Z' => b - b'A',
            b'2'..=b'7' => b - b'2' + 26,
            _ => return None,
        };
        pending = (pending << 5) | u16::from(val);
        bits += 5;
        if bits >= 8 {
            bits -= 8;
            result[written] = (pending >> bits) as u8;
            written += 1;
        }
    }
    Some(result)
}
pub(super) fn magnet(uri: &str) -> Result<Magnet> {
    let invalid = || Error::bad("磁力链接应只包含一个有效的 BitTorrent v1 资源标识。");
    if uri.len() > 65536
        || !uri
            .get(..7)
            .is_some_and(|s| s.eq_ignore_ascii_case("magnet:"))
    {
        return Err(invalid());
    }
    let url = url::Url::parse(uri).map_err(|_| invalid())?;
    if url.query().unwrap_or_default().split('&').count() > 256 {
        return Err(invalid());
    }
    let mut digest = None;
    let mut trackers = Vec::new();
    for (name, value) in url.query_pairs() {
        if name == "xt"
            && value
                .get(..9)
                .is_some_and(|s| s.eq_ignore_ascii_case("urn:btih:"))
        {
            let id = &value[9..];
            let bytes = if id.len() == 40 {
                hex::decode(id).ok().and_then(|v| v.try_into().ok())
            } else {
                base32(id)
            }
            .ok_or_else(invalid)?;
            if digest.is_some_and(|previous| previous != bytes) {
                return Err(invalid());
            }
            digest = Some(bytes);
        } else if name == "tr"
            && !value.is_empty()
            && !trackers.iter().any(|v: &String| v == &value)
        {
            trackers.push(value.into_owned());
        }
        // 显示名称不是文件名授权；输出路径只能来自哈希已验证的 info。
    }
    Ok(Magnet {
        digest: digest.ok_or_else(invalid)?,
        trackers,
    })
}

#[derive(Debug)]
pub(super) struct Entry {
    pub name: String,
    pub start: u64,
    pub len: u64,
}
impl Entry {
    pub fn end(&self) -> u64 {
        self.start + self.len
    }
}
#[derive(Debug)]
pub(super) struct Torrent {
    pub digest: Hash,
    pub name: String,
    pub files: Vec<Entry>,
    pub total: u64,
    pub piece_len: usize,
    hashes: Vec<u8>,
    pub tiers: Vec<Vec<String>>,
    seeds: Vec<String>,
    pub private: bool,
}
impl Torrent {
    pub fn count(&self) -> usize {
        self.hashes.len() / 20
    }
    pub fn size(&self, index: usize) -> usize {
        self.total
            .saturating_sub(index as u64 * self.piece_len as u64)
            .min(self.piece_len as u64) as usize
    }
    pub fn valid(&self, index: usize, bytes: &[u8]) -> bool {
        index < self.count()
            && bytes.len() == self.size(index)
            && self.hashes[index * 20..index * 20 + 20] == hash(bytes)
    }
    pub fn summary(&self) -> Value {
        let mut seen = HashSet::new();
        let trackers = self
            .tiers
            .iter()
            .flatten()
            .filter(|url| seen.insert(*url))
            .collect::<Vec<_>>();
        json!({"ok":true,"name":self.name,"infoHash":hex::encode(self.digest),"totalBytes":self.total,
            "pieceLength":self.piece_len,"pieceCount":self.count(),"trackers":trackers,"webSeeds":self.seeds,
            "files":self.files.iter().enumerate().map(|(i,file)|json!({"index":i,"path":file.name,"length":file.len})).collect::<Vec<_>>()})
    }
    pub fn select(&self, selection: Option<&str>) -> Result<Vec<bool>> {
        let Some(selection) = selection else {
            return Ok(vec![true; self.files.len()]);
        };
        let mut selected = vec![false; self.files.len()];
        let invalid = || Error::bad("种子文件选择器未匹配到文件，请检查从 0 开始的序号或通配符。");
        for token in selection.split(',').map(str::trim) {
            if token.is_empty() {
                return Err(invalid());
            }
            if token.bytes().all(|b| b.is_ascii_digit()) {
                let index = token.parse::<usize>().map_err(|_| invalid())?;
                *selected.get_mut(index).ok_or_else(invalid)? = true;
                continue;
            }
            let pattern = Glob::parse(token);
            let mut hit = false;
            for (file, chosen) in self.files.iter().zip(&mut selected) {
                let full = file.name.as_str();
                let relative = full.split_once('/').map(|(_, p)| p).unwrap_or("");
                let leaf = full.rsplit('/').next().unwrap_or(full);
                if [full, relative, leaf]
                    .into_iter()
                    .any(|name| pattern.matches(name))
                {
                    *chosen = true;
                    hit = true;
                }
            }
            if !hit {
                return Err(invalid());
            }
        }
        Ok(selected)
    }
}

fn ordinary(value: &Item) -> Result<()> {
    if !matches!(value, Item::Dict(_))
        || value.get(b"symlink path").is_some()
        || value
            .get(b"attr")
            .map(Item::bytes)
            .transpose()?
            .is_some_and(|attr| attr.contains(&b'l'))
    {
        return Err(Error::bad("不支持种子中的链接或非普通文件。"));
    }
    Ok(())
}
fn info(raw: &[u8], v: &Item, tiers: Vec<Vec<String>>, seeds: Vec<String>) -> Result<Torrent> {
    ordinary(v)?;
    let name = files::segment(v.field(b"name")?.text()?)?.to_owned();
    let piece_len = v.field(b"piece length")?.number(1, 32 * 1024 * 1024)?;
    let hashes = v.field(b"pieces")?.bytes()?;
    let multi = v.get(b"files");
    if multi.is_some() == v.get(b"length").is_some() {
        return Err(Error::bad("种子应只使用单文件或多文件格式之一。"));
    }
    let entries = if let Some(items) = multi {
        items.list()?
    } else {
        std::slice::from_ref(v)
    };
    if entries.is_empty() || entries.len() > 100_000 {
        return Err(Error::bad("种子文件数量无效。"));
    }
    let mut total = 0u64;
    let mut files = Vec::with_capacity(entries.len());

    for item in entries {
        ordinary(item)?;
        let len = item.field(b"length")?.length()?;
        let end = total
            .checked_add(len)
            .filter(|n| *n <= i64::MAX as u64)
            .ok_or_else(|| Error::bad("种子总大小超出限制。"))?;
        let mut path = name.clone();
        if multi.is_some() {
            let parts = item.field(b"path")?.list()?;
            if parts.is_empty() || parts.len() > 128 {
                return Err(Error::bad("种子路径层数无效。"));
            }
            for part in parts {
                path.push('/');
                path.push_str(files::segment(part.text()?)?);
            }
        }
        files.push(Entry {
            name: path,
            start: total,
            len,
        });
        total = end;
    }
    // 使用与 HTTP 下载、解包一致的大小写和 Unicode 规范化规则。
    crate::download::OutputClaims::default().reserve(
        &files
            .iter()
            .map(|f| PathBuf::from(&f.name))
            .collect::<Vec<_>>(),
    )?;
    if hashes.len() % 20 != 0 || (hashes.len() / 20) as u64 != total.div_ceil(piece_len as u64) {
        return Err(Error::bad("种子分片摘要数量与文件总长度不一致。"));
    }
    Ok(Torrent {
        digest: hash(raw),
        name,
        files,
        total,
        piece_len,
        hashes: hashes.to_vec(),
        tiers,
        seeds,
        private: matches!(v.get(b"private"), Some(Item::Int(1))),
    })
}
pub(super) fn from_info(raw: &[u8], tiers: Vec<Vec<String>>) -> Result<Torrent> {
    info(raw, &codec::decode(raw)?, tiers, Vec::new())
}
fn strings(items: &Item) -> Result<Vec<String>> {
    items
        .list()?
        .iter()
        .map(|v| Ok(v.text()?.to_owned()))
        .collect()
}
pub(super) fn parse(raw: &[u8]) -> Result<Torrent> {
    let (root, span) = codec::with_info(raw)?;
    let raw = &raw[span.ok_or_else(|| Error::bad("种子中没有 info 字典。"))?];
    let mut tiers = Vec::new();
    if let Some(groups) = root.get(b"announce-list") {
        for group in groups.list()? {
            let tier = strings(group)?;
            if !tier.is_empty() {
                tiers.push(tier);
            }
        }
    }
    if let Some(value) = root.get(b"announce") {
        let url = value.text()?;
        if !tiers.iter().flatten().any(|v| v == url) {
            tiers.insert(0, vec![url.to_owned()]);
        }
    }
    let seeds = match root.get(b"url-list") {
        None => vec![],
        Some(v @ Item::Bytes(_)) => vec![v.text()?.to_owned()],
        Some(v) => strings(v)?,
    };
    info(raw, root.field(b"info")?, tiers, seeds)
}

// 与 fnmatchcase 一致：星号可跨斜杠，路径匹配区分大小写。
enum Token {
    Star,
    Any,
    Literal(char),
    Set {
        invert: bool,
        ranges: Vec<(char, char)>,
    },
}
impl Token {
    fn accepts(&self, ch: char) -> bool {
        match self {
            Self::Star | Self::Any => true,
            Self::Literal(v) => *v == ch,
            Self::Set { invert, ranges } => {
                *invert != ranges.iter().any(|(a, b)| (*a..=*b).contains(&ch))
            }
        }
    }
}
struct Glob(Vec<Token>);
impl Glob {
    fn parse(value: &str) -> Self {
        let chars = value.chars().collect::<Vec<_>>();
        let mut tokens = vec![];
        let mut pos = 0;
        while pos < chars.len() {
            let ch = chars[pos];
            pos += 1;
            match ch {
                '*' => {
                    if !matches!(tokens.last(), Some(Token::Star)) {
                        tokens.push(Token::Star);
                    }
                }
                '?' => tokens.push(Token::Any),
                '[' => {
                    let invert = chars.get(pos) == Some(&'!');
                    let mut start = pos + usize::from(invert);
                    let search = start + usize::from(chars.get(start) == Some(&']'));
                    if let Some(end) = (search..chars.len()).find(|&i| chars[i] == ']') {
                        let mut ranges = Vec::new();
                        while start < end {
                            let first = chars[start];
                            start += 1;
                            let last = if start + 1 < end && chars[start] == '-' {
                                start += 2;
                                chars[start - 1]
                            } else {
                                first
                            };
                            ranges.push((first, last));
                        }
                        tokens.push(Token::Set { invert, ranges });
                        pos = end + 1;
                    } else {
                        tokens.push(Token::Literal(ch));
                    }
                }
                _ => tokens.push(Token::Literal(ch)),
            }
        }
        Self(tokens)
    }
    fn matches(&self, name: &str) -> bool {
        let mut chars = name.chars();
        let mut pos = 0;
        let mut star = None;
        while let Some(ch) = chars.clone().next() {
            match self.0.get(pos) {
                Some(Token::Star) => {
                    pos += 1;
                    star = Some((pos, chars.clone()));
                }
                Some(token) if token.accepts(ch) => {
                    pos += 1;
                    chars.next();
                }
                _ => {
                    let Some((restart, rest)) = star.as_mut() else {
                        return false;
                    };
                    if rest.next().is_none() {
                        return false;
                    }
                    chars = rest.clone();
                    pos = *restart;
                }
            }
        }
        self.0[pos..]
            .iter()
            .all(|token| matches!(token, Token::Star))
    }
}
