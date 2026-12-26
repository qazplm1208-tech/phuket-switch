//! 分片由单一工作者认领。验证失败或断线归还给队列，持久化失败则结束整批。
use super::{
    BLOCK, BUFFER_BUDGET, Error, Result,
    discovery::{Endpoint, Identity},
    files::Store,
    peer::Peer,
    route::Route,
};
use crate::download::TorrentRequest;
use futures_util::{StreamExt, stream};
use parking_lot::Mutex;
use std::{collections::VecDeque, sync::Arc, time::Duration};
use tokio::{
    sync::watch,
    time::{Instant, timeout_at},
};

struct Queue {
    todo: VecDeque<usize>,
    active: usize,
    done: u64,
}
struct Work<'a> {
    route: &'a Route,
    store: Arc<Store>,
    id: Identity,
    request: &'a TorrentRequest,
    queue: Mutex<Queue>,
    total: u64,
    tick: watch::Sender<()>,
}
impl Work<'_> {
    fn complete(&self) -> bool {
        let q = self.queue.lock();
        q.todo.is_empty() && q.active == 0
    }
    fn claim(&self, peer: &Peer) -> Option<usize> {
        let mut q = self.queue.lock();
        for _ in 0..q.todo.len() {
            let index = q.todo.pop_front()?;
            if peer.has(index) {
                q.active += 1;
                return Some(index);
            }
            q.todo.push_back(index);
        }
        None
    }
    fn finish(&self, index: usize, ok: bool) {
        let mut q = self.queue.lock();
        q.active -= 1;
        if ok {
            q.done += self.store.meta.size(index) as u64;
            if !self.request.json && !self.request.quiet {
                eprintln!(
                    "{}：已校验 {} / {} 字节",
                    self.store.meta.name, q.done, self.total
                );
            }
        } else {
            q.todo.push_back(index);
        }
        drop(q);
        self.tick.send_replace(());
    }
    async fn worker(&self, addr: &Endpoint) -> Result<()> {
        let mut tick = self.tick.subscribe();
        if self.complete() {
            return Ok(());
        }
        let timeout = self.request.timeout;
        let connection = Peer::connect(self.route, addr, self.id, timeout, self.store.meta.count());
        tokio::pin!(connection);
        let mut peer = loop {
            tokio::select! {
                result=&mut connection=>match result{Ok(peer)=>break peer,Err(_)=>return Ok(())},
                _=tick.changed()=>if self.complete(){return Ok(());}
            }
        };
        if peer.send(2, &[]).await.is_err() {
            return Ok(());
        }
        let mut deadline = Instant::now() + timeout;
        loop {
            if self.complete() {
                return Ok(());
            }
            if !peer.choked
                && let Some(index) = self.claim(&peer)
            {
                let result = peer
                    .piece(
                        index,
                        self.store.meta.size(index),
                        self.request.rate_limiter.as_ref(),
                    )
                    .await;
                let ok = match result {
                    Ok(data) => {
                        let store = self.store.clone();
                        tokio::task::spawn_blocking(move || store.commit(index, &data)).await??
                    }
                    Err(_) => false,
                };
                self.finish(index, ok);
                // 错误块不落盘；放弃该连接，允许其他节点或下一轮重新取得分片。
                if !ok {
                    return Ok(());
                }
                deadline = Instant::now() + timeout;
                continue;
            }
            tokio::select! {
                _=tick.changed()=>(),
                event=peer.message(deadline)=>if event.is_err(){return Ok(());}
            }
        }
    }
}

pub(super) async fn download(
    route: &Route,
    store: Arc<Store>,
    missing: Vec<usize>,
    addresses: &[Endpoint],
    id: Identity,
    request: &TorrentRequest,
) -> Result<()> {
    if missing.is_empty() {
        return Ok(());
    }
    if addresses.is_empty() {
        return Err(Error::upstream(
            "没有找到可提供所缺分片的节点，请检查跟踪器和网络出口。",
        ));
    }
    let total = store
        .wanted
        .iter()
        .enumerate()
        .filter(|(_, v)| **v)
        .map(|(i, _)| store.meta.size(i) as u64)
        .sum::<u64>();
    let done = total
        - missing
            .iter()
            .map(|&i| store.meta.size(i) as u64)
            .sum::<u64>();
    let workers = request
        .max_peers
        .min((BUFFER_BUDGET / store.meta.piece_len).max(1));
    let work = Work {
        route,
        store,
        id,
        request,
        total,
        queue: Mutex::new(Queue {
            todo: missing.into(),
            active: 0,
            done,
        }),
        tick: watch::channel(()).0,
    };
    for _ in 0..=request.retries {
        let mut tasks = stream::iter(0..addresses.len())
            .map(|index| work.worker(&addresses[index]))
            .buffer_unordered(workers);
        while let Some(result) = tasks.next().await {
            result?;
        }
        if work.complete() {
            return Ok(());
        }
    }
    let count = work.queue.lock().todo.len();
    Err(Error::upstream(format!(
        "仍有 {count} 个分片未能通过校验，可稍后续传。"
    )))
}

async fn upload(
    route: &Route,
    store: &Arc<Store>,
    addr: &Endpoint,
    id: Identity,
    req: &TorrentRequest,
    deadline: Instant,
    bits: &[u8],
) -> Result<()> {
    let left = deadline.saturating_duration_since(Instant::now());
    if left.is_zero() {
        return Ok(());
    }
    let mut peer =
        Peer::connect(route, addr, id, req.timeout.min(left), store.meta.count()).await?;
    peer.send(5, bits).await?;
    peer.send(1, &[]).await?;
    let mut cached = None;
    let mut data = Vec::new();
    while Instant::now() < deadline {
        let (kind, request) = peer.message(deadline).await?;
        if kind != 6 || request.len() != 12 {
            continue;
        }
        let read = |i: usize| {
            u32::from_be_bytes([request[i], request[i + 1], request[i + 2], request[i + 3]])
                as usize
        };
        let index = read(0);
        let start = read(4);
        let size = read(8);
        if store.wanted.get(index) != Some(&true)
            || !(1..=BLOCK).contains(&size)
            || start.saturating_add(size) > store.meta.size(index)
        {
            return Err(Error::bad("节点请求了未授权的文件范围。"));
        }
        if cached != Some(index) {
            let store = store.clone();
            let Some(piece) =
                tokio::task::spawn_blocking(move || store.read_verified(index)).await??
            else {
                return Ok(());
            };
            data = piece;
            cached = Some(index);
        }
        if let Some(limiter) = &req.rate_limiter {
            limiter.consume(size).await;
        }
        if Instant::now() >= deadline {
            return Ok(());
        }
        let mut response = Vec::with_capacity(8 + size);
        response.extend_from_slice(&request[..8]);
        response.extend_from_slice(&data[start..start + size]);
        peer.send(7, &response).await?;
    }
    Ok(())
}
pub(super) async fn seed(
    route: &Route,
    store: &Arc<Store>,
    addresses: &[Endpoint],
    id: Identity,
    request: &TorrentRequest,
) {
    if request.seed_time.is_zero() || addresses.is_empty() || !store.wanted.iter().any(|v| *v) {
        return;
    }
    let deadline = Instant::now() + request.seed_time;
    let mut bits = vec![0; store.meta.count().div_ceil(8)];
    for (index, wanted) in store.wanted.iter().enumerate() {
        if *wanted {
            bits[index / 8] |= 128 >> (index % 8);
        }
    }
    let workers = request
        .max_peers
        .min((BUFFER_BUDGET / store.meta.piece_len).max(1));
    // 外层期限覆盖建连、读取、限流等待和写入；超时直接丢弃所有连接，不产生常驻任务。
    let _ = timeout_at(deadline, async {
        loop {
            let mut senders = stream::iter(0..addresses.len())
                .map(|index| {
                    upload(
                        route,
                        store,
                        &addresses[index],
                        id,
                        request,
                        deadline,
                        &bits,
                    )
                })
                .buffer_unordered(workers);
            while senders.next().await.is_some() {}
            if Instant::now() >= deadline {
                break;
            }
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
    })
    .await;
}
