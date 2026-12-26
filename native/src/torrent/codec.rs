//! Bencode 保留字节串与顶层 info 原始区间。非规范排序的旧种子不能按重新编码的结果计算摘要。
use super::{Error, MAX_META, Result};
use std::{collections::BTreeMap, ops::Range};

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Item<'a> {
    Int(i64),
    Bytes(&'a [u8]),
    List(Vec<Item<'a>>),
    Dict(BTreeMap<&'a [u8], Item<'a>>),
}
impl<'a> Item<'a> {
    pub fn dict<const N: usize>(entries: [(&'a [u8], Self); N]) -> Self {
        Self::Dict(entries.into_iter().collect())
    }
    pub fn get(&self, key: &[u8]) -> Option<&Self> {
        if let Self::Dict(map) = self {
            map.get(key)
        } else {
            None
        }
    }
    pub fn field(&self, key: &[u8]) -> Result<&Self> {
        self.get(key)
            .ok_or_else(|| Error::bad("种子或节点消息缺少必需字段。"))
    }
    pub fn bytes(&self) -> Result<&'a [u8]> {
        match self {
            Self::Bytes(b) => Ok(b),
            _ => Err(Error::bad("种子或节点消息中应为字节串。")),
        }
    }
    pub fn text(&self) -> Result<&'a str> {
        std::str::from_utf8(self.bytes()?).map_err(|_| Error::bad("种子文本不是有效的 UTF-8。"))
    }
    pub fn number(&self, min: usize, max: usize) -> Result<usize> {
        self.length()?
            .try_into()
            .ok()
            .filter(|v| (min..=max).contains(v))
            .ok_or_else(|| Error::bad("种子或节点消息中的数值超出范围。"))
    }
    pub fn length(&self) -> Result<u64> {
        match *self {
            Self::Int(n) if n >= 0 => Ok(n as u64),
            _ => Err(Error::bad("种子或节点消息中应为非负整数。")),
        }
    }
    pub fn list(&self) -> Result<&[Self]> {
        match self {
            Self::List(items) => Ok(items),
            _ => Err(Error::bad("种子或节点消息中应为列表。")),
        }
    }
    pub fn encode(&self) -> Vec<u8> {
        let mut raw = Vec::new();
        self.write(&mut raw);
        raw
    }
    fn write(&self, raw: &mut Vec<u8>) {
        match self {
            Self::Int(n) => {
                raw.push(b'i');
                raw.extend_from_slice(n.to_string().as_bytes());
                raw.push(b'e');
            }
            Self::Bytes(b) => {
                raw.extend_from_slice(b.len().to_string().as_bytes());
                raw.push(b':');
                raw.extend_from_slice(b);
            }
            Self::List(items) => {
                raw.push(b'l');
                for item in items {
                    item.write(raw);
                }
                raw.push(b'e');
            }
            Self::Dict(items) => {
                raw.push(b'd');
                for (key, item) in items {
                    Self::Bytes(key).write(raw);
                    item.write(raw);
                }
                raw.push(b'e');
            }
        }
    }
}
struct Reader<'a> {
    data: &'a [u8],
    pos: usize,
    count: usize,
    info: Option<Range<usize>>,
}
fn invalid() -> Error {
    Error::bad("种子编码无效、截断或存在重复键。")
}
impl<'a> Reader<'a> {
    fn new(data: &'a [u8]) -> Result<Self> {
        if data.len() > MAX_META {
            return Err(Error::bad("种子元数据不能超过 16 MiB。"));
        }
        Ok(Self {
            data,
            pos: 0,
            count: 0,
            info: None,
        })
    }
    fn decimal(&mut self, until: u8, max: usize) -> Result<i64> {
        let start = self.pos;
        let len = self.data[start..]
            .iter()
            .take(max + 1)
            .position(|&b| b == until)
            .ok_or_else(invalid)?;
        let raw = &self.data[start..start + len];
        let digits = if until == b'e' {
            raw.strip_prefix(b"-").unwrap_or(raw)
        } else {
            raw
        };
        if digits.is_empty()
            || !digits.iter().all(u8::is_ascii_digit)
            || (digits[0] == b'0' && raw.len() != 1)
        {
            return Err(invalid());
        }
        self.pos += len + 1;
        std::str::from_utf8(raw)
            .ok()
            .and_then(|v| v.parse::<i64>().ok())
            .ok_or_else(invalid)
    }
    fn item(&mut self, depth: u8) -> Result<Item<'a>> {
        self.count += 1;
        if depth > 64 || self.count > 250_000 {
            return Err(Error::bad("种子字段数量或嵌套层数超出限制。"));
        }
        let tag = *self.data.get(self.pos).ok_or_else(invalid)?;
        match tag {
            b'i' => {
                self.pos += 1;
                Ok(Item::Int(self.decimal(b'e', 21)?))
            }
            b'0'..=b'9' => {
                let len = usize::try_from(self.decimal(b':', 11)?).map_err(|_| invalid())?;
                let end = self.pos.checked_add(len).ok_or_else(invalid)?;
                let bytes = self.data.get(self.pos..end).ok_or_else(invalid)?;
                self.pos = end;
                Ok(Item::Bytes(bytes))
            }
            b'l' => {
                self.pos += 1;
                let mut list = Vec::new();
                while self.data.get(self.pos) != Some(&b'e') {
                    list.push(self.item(depth + 1)?);
                }
                self.pos += 1;
                Ok(Item::List(list))
            }
            b'd' => {
                self.pos += 1;
                let mut dict = BTreeMap::new();
                while self.data.get(self.pos) != Some(&b'e') {
                    let key = self.item(depth + 1)?.bytes()?;
                    if dict.contains_key(key) {
                        return Err(invalid());
                    }
                    let start = self.pos;
                    let value = self.item(depth + 1)?;
                    if depth == 0 && key == b"info" {
                        self.info = Some(start..self.pos);
                    }
                    dict.insert(key, value);
                }
                self.pos += 1;
                Ok(Item::Dict(dict))
            }
            _ => Err(invalid()),
        }
    }
}
pub(super) fn prefix(data: &[u8]) -> Result<(Item<'_>, usize)> {
    let mut decoder = Reader::new(data)?;
    let v = decoder.item(0)?;
    Ok((v, decoder.pos))
}
pub(super) fn with_info(data: &[u8]) -> Result<(Item<'_>, Option<Range<usize>>)> {
    let mut decoder = Reader::new(data)?;
    let v = decoder.item(0)?;
    if decoder.pos != data.len() {
        return Err(invalid());
    }
    Ok((v, decoder.info))
}
pub(super) fn decode(data: &[u8]) -> Result<Item<'_>> {
    Ok(with_info(data)?.0)
}
