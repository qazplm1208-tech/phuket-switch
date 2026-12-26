//! 仅主动连接的 BT v1 对等端。下载窗口最多八个块；只有显式做种请求才发送分片。
use super::{
    BLOCK, Error, Hash, MAX_META, Result,
    codec::{self, Item},
    discovery::{Endpoint, Identity},
    hash,
    route::Route,
};
use crate::download::RateLimiter;
use bytes::{Buf, Bytes, BytesMut};
use futures_util::{StreamExt, stream};
use std::{
    collections::{HashMap, VecDeque},
    time::Duration,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpStream,
    time::{Instant, timeout_at},
};

const PROTOCOL: &[u8; 20] = b"\x13BitTorrent protocol";
fn invalid() -> Error {
    Error::upstream("对等节点的握手、分片或协议帧无效。")
}
fn timed_out() -> Error {
    Error::new(504, "BT_TIMEOUT", "等待对等节点超时。")
}
fn number(raw: &[u8]) -> u32 {
    u32::from_be_bytes([raw[0], raw[1], raw[2], raw[3]])
}

pub(super) struct Peer {
    socket: TcpStream,
    inbox: BytesMut,
    extended: bool,
    count: usize,
    bits: Option<Vec<u8>>,
    pub choked: bool,
    limit: Duration,
}
impl Peer {
    pub async fn connect(
        route: &Route,
        endpoint: &Endpoint,
        id: Identity,
        limit: Duration,
        count: usize,
    ) -> Result<Self> {
        let deadline = Instant::now() + limit;
        let mut socket = timeout_at(deadline, route.tcp(endpoint, limit))
            .await
            .map_err(|_| timed_out())??;
        socket.set_nodelay(true)?;
        let mut hello = [0u8; 68];
        hello[..20].copy_from_slice(PROTOCOL);
        hello[25] = 16;
        hello[28..48].copy_from_slice(&id.digest);
        hello[48..].copy_from_slice(&id.peer);
        timeout_at(deadline, socket.write_all(&hello))
            .await
            .map_err(|_| timed_out())??;
        timeout_at(deadline, socket.read_exact(&mut hello))
            .await
            .map_err(|_| timed_out())??;
        if &hello[..20] != PROTOCOL || hello[28..48] != id.digest || hello[48..] == id.peer {
            return Err(invalid());
        }
        Ok(Self {
            socket,
            extended: hello[25] & 16 != 0,
            count,
            bits: None,
            choked: true,
            limit,
            inbox: BytesMut::with_capacity(BLOCK + 16),
        })
    }
    pub fn has(&self, index: usize) -> bool {
        index < self.count
            && self
                .bits
                .as_ref()
                .is_none_or(|bits| bits[index / 8] & (128 >> (index % 8)) != 0)
    }
    async fn write(&mut self, raw: &[u8]) -> Result<()> {
        timeout_at(Instant::now() + self.limit, self.socket.write_all(raw))
            .await
            .map_err(|_| timed_out())??;
        Ok(())
    }
    pub async fn send(&mut self, kind: u8, payload: &[u8]) -> Result<()> {
        let mut raw = Vec::with_capacity(payload.len() + 5);
        raw.extend_from_slice(&((payload.len() + 1) as u32).to_be_bytes());
        raw.push(kind);
        raw.extend_from_slice(payload);
        self.write(&raw).await
    }
    // read_buf 可以安全取消；任务表变化时，已收到的半帧留待下一次继续解析。
    pub async fn message(&mut self, deadline: Instant) -> Result<(u8, Bytes)> {
        loop {
            if Instant::now() >= deadline {
                return Err(timed_out());
            }
            if self.inbox.len() >= 4 {
                let size = number(&self.inbox) as usize;
                let max_bits = if self.count == 0 {
                    MAX_META / 20
                } else {
                    self.count
                };
                if size > 65536.max(max_bits.div_ceil(8) + 1) {
                    return Err(invalid());
                }
                if self.inbox.len() >= size + 4 {
                    self.inbox.advance(4);
                    if size == 0 {
                        continue;
                    }
                    let kind = self.inbox.get_u8();
                    let data = self.inbox.split_to(size - 1).freeze();
                    match kind {
                        0 | 1 => {
                            if !data.is_empty() {
                                return Err(invalid());
                            }
                            self.choked = kind == 0;
                        }
                        5 if self.count != 0 => {
                            if data.len() != self.count.div_ceil(8) {
                                return Err(invalid());
                            }
                            self.bits = Some(data.to_vec());
                        }
                        4 if self.count != 0 => {
                            if data.len() != 4 {
                                return Err(invalid());
                            }
                            let index = number(&data) as usize;
                            if index >= self.count {
                                return Err(invalid());
                            }
                            let bits = self
                                .bits
                                .get_or_insert_with(|| vec![0; self.count.div_ceil(8)]);
                            bits[index / 8] |= 128 >> (index % 8);
                        }
                        _ => (),
                    }
                    return Ok((kind, data));
                }
                self.inbox.reserve(size + 4 - self.inbox.len());
            }
            let received = timeout_at(deadline, self.socket.read_buf(&mut self.inbox))
                .await
                .map_err(|_| timed_out())??;
            if received == 0 {
                return Err(Error::upstream("对等节点已断开。"));
            }
        }
    }

    async fn metadata(&mut self, digest: Hash, limiter: Option<&RateLimiter>) -> Result<Vec<u8>> {
        use Item::Int;
        if !self.extended {
            return Err(Error::upstream("节点不支持磁力元数据扩展。"));
        }
        let mut hello = vec![0];
        hello.extend(Item::dict([(b"m", Item::dict([(b"ut_metadata", Int(1))]))]).encode());
        self.send(20, &hello).await?;
        let deadline = Instant::now() + self.limit;
        let (remote, size) = loop {
            let (kind, payload) = self.message(deadline).await?;
            if kind != 20 || payload.first() != Some(&0) {
                continue;
            }
            let info = codec::decode(&payload[1..])?;
            let extension = info.field(b"m")?.field(b"ut_metadata")?.number(1, 255)? as u8;
            let size = info.field(b"metadata_size")?.number(1, MAX_META)?;
            break (extension, size);
        };
        let mut raw = Vec::with_capacity(size);
        for i in 0..size.div_ceil(BLOCK) {
            // 两端选用各自的扩展编号：请求用对方公布的编号，响应必须用本机公布的 1。
            let mut message = vec![remote];
            message.extend(Item::dict([(b"msg_type", Int(0)), (b"piece", Int(i as i64))]).encode());
            self.send(20, &message).await?;
            let deadline = Instant::now() + self.limit;
            loop {
                let (kind, payload) = self.message(deadline).await?;
                if kind != 20 || payload.first() != Some(&1) {
                    continue;
                }
                let (header, consumed) = codec::prefix(&payload[1..])?;
                header.field(b"msg_type")?.number(1, 1)?;
                header.field(b"piece")?.number(i, i)?;
                header.field(b"total_size")?.number(size, size)?;
                let data = &payload[1 + consumed..];
                if data.len() != BLOCK.min(size - i * BLOCK) {
                    return Err(invalid());
                }
                if let Some(limiter) = limiter {
                    limiter.consume(data.len()).await;
                }
                raw.extend_from_slice(data);
                break;
            }
        }
        let (raw, valid) = tokio::task::spawn_blocking(move || {
            let verified = hash(&raw) == digest;
            (raw, verified)
        })
        .await?;
        if !valid {
            return Err(Error::upstream("磁力元数据摘要不匹配。"));
        }
        Ok(raw)
    }
    pub async fn piece(
        &mut self,
        index: usize,
        size: usize,
        limiter: Option<&RateLimiter>,
    ) -> Result<Vec<u8>> {
        let mut data = vec![0u8; size];
        let mut todo = (0..size).step_by(BLOCK).collect::<VecDeque<_>>();
        let mut outstanding = HashMap::<usize, usize>::with_capacity(8);
        let mut requests = Vec::with_capacity(17 * 8);
        let mut deadline = Instant::now() + self.limit;
        while !todo.is_empty() || !outstanding.is_empty() {
            requests.clear();
            while !self.choked && outstanding.len() < 8 {
                let Some(offset) = todo.pop_front() else {
                    break;
                };
                let len = (size - offset).min(BLOCK);
                outstanding.insert(offset, len);
                requests.extend_from_slice(&[0, 0, 0, 13, 6]);
                for n in [index, offset, len] {
                    requests.extend_from_slice(&(n as u32).to_be_bytes());
                }
            }
            if !requests.is_empty() {
                self.write(&requests).await?;
            }
            let (kind, payload) = self.message(deadline).await?;
            match kind {
                0 => {
                    for (offset, _) in outstanding.drain() {
                        todo.push_front(offset);
                    }
                }
                7 => {
                    if payload.len() < 8 {
                        return Err(invalid());
                    }
                    let piece = number(&payload) as usize;
                    let offset = number(&payload[4..]) as usize;
                    if piece != index {
                        continue;
                    }
                    let Some(expected) = outstanding.remove(&offset) else {
                        continue;
                    };
                    let block = &payload[8..];
                    if block.len() != expected {
                        return Err(invalid());
                    }
                    if let Some(limiter) = limiter {
                        limiter.consume(expected).await;
                    }
                    data[offset..offset + expected].copy_from_slice(block);
                    deadline = Instant::now() + self.limit;
                }
                _ => (),
            }
        }
        Ok(data)
    }
}
pub(super) async fn metadata(
    route: &Route,
    peers: &[Endpoint],
    id: Identity,
    limit: Duration,
    max_peers: usize,
    limiter: Option<&RateLimiter>,
) -> Result<Vec<u8>> {
    let mut pending = stream::iter(0..peers.len())
        .map(|index| async move {
            let mut peer = Peer::connect(route, &peers[index], id, limit, 0).await?;
            peer.metadata(id.digest, limiter).await
        })
        .buffer_unordered(max_peers.min(super::BUFFER_BUDGET / MAX_META));
    while let Some(result) = pending.next().await {
        if let Ok(raw) = result {
            return Ok(raw);
        }
    }
    Err(Error::upstream("未能从任何节点取得通过校验的磁力元数据。"))
}
