//! 单文件传输：断点只记录已落盘的字节。上游忽略并行范围时先等待所有写入者退出，再以单流重取。
use super::{
    BLOCK,
    args::Options,
    files::{self, Lock},
    http::{self, Http, Info},
};
use crate::{Error, Result};
use futures_util::{StreamExt, stream};
use reqwest::{Method, Response};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    io::{IsTerminal, Read, SeekFrom},
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};
use tokio::{
    fs::File,
    io::{AsyncReadExt, AsyncSeekExt, AsyncWriteExt},
    sync::Mutex,
    time::timeout,
};
use tokio_util::sync::CancellationToken;

const CHECKPOINT: u64 = 1024 * 1024;

struct Paths {
    dest: PathBuf,
    part: PathBuf,
    meta: PathBuf,
    lock: PathBuf,
}

impl Paths {
    fn new(opts: &Options, info: &Info) -> Result<Self> {
        let name = opts.filename.as_deref().unwrap_or(&info.filename);
        let path =
            |suffix: &str| files::confined(&opts.task.root, Path::new(&format!("{name}{suffix}")));
        let result = Self {
            dest: path("")?,
            part: path(".part")?,
            meta: path(".part.meta.json")?,
            lock: path(".phuket-dl.lock")?,
        };
        let mut paths = vec![
            result.dest.clone(),
            result.part.clone(),
            result.meta.clone(),
            result.lock.clone(),
        ];
        if opts.task.extract {
            paths.push(super::extract_dest(&result.dest)?);
        }
        opts.task.claims.reserve(&paths)?;
        Ok(result)
    }
}

// 与旧版 .part.meta.json 的 [起点, 含尾字节的终点, 已完成长度] 完全同形。
#[derive(Clone, Copy, Serialize, Deserialize, Debug, PartialEq, Eq)]
struct Chunk(u64, Option<i64>, u64);

impl Chunk {
    fn length(&self) -> Option<u64> {
        let end = self.1?;
        if end == -1 && self.0 == 0 {
            return Some(0);
        }
        (u64::try_from(end).ok()? + 1).checked_sub(self.0)
    }
}

fn split(total: Option<u64>, connections: usize) -> Vec<Chunk> {
    let Some(n) = total else {
        return vec![Chunk(0, None, 0)];
    };
    if n == 0 {
        return vec![Chunk(0, Some(-1), 0)];
    }
    let count = (connections as u64).min(n).max(1);
    let start = |i: u64| ((n as u128 * i as u128) / count as u128) as u64;
    (0..count)
        .map(|i| Chunk(start(i), Some(start(i + 1) as i64 - 1), 0))
        .collect()
}

fn valid_chunks(chunks: &[Chunk], length: u64, total: Option<u64>) -> bool {
    if !(1..=16).contains(&chunks.len()) || (chunks.len() > 1 && total != Some(length)) {
        return false;
    }
    let mut next = 0;
    for &chunk @ Chunk(start, end, done) in chunks {
        if start != next || (done > 0 && start.checked_add(done).is_none_or(|n| n > length)) {
            return false;
        }
        if end.is_none() {
            return total.is_none() && chunks.len() == 1;
        }
        let Some(len) = chunk.length() else {
            return false;
        };
        if (len == 0 && (total != Some(0) || chunks.len() != 1 || end != Some(-1))) || done > len {
            return false;
        }
        next = start + len;
    }
    total == Some(next)
}

fn saved(paths: &Paths, info: &Info) -> Result<Option<Vec<Chunk>>> {
    if !paths.part.try_exists()? || !paths.meta.try_exists()? {
        return Ok(None);
    }
    let length = files::regular_file(&paths.part, "r+b")?.metadata()?.len();
    let mut raw = Vec::new();
    files::regular_file(&paths.meta, "rb")?
        .take(65537)
        .read_to_end(&mut raw)?;
    if raw.len() > 65536 {
        return Ok(None);
    }
    let Ok(mut value) = serde_json::from_slice::<Value>(&raw) else {
        return Ok(None);
    };
    let Some(obj) = value.as_object_mut() else {
        return Ok(None);
    };
    let Some(data) = obj.remove("chunks") else {
        return Ok(None);
    };
    if &value != info.identity() {
        return Ok(None);
    }
    let Ok(chunks) = serde_json::from_value::<Vec<Chunk>>(data) else {
        return Ok(None);
    };
    Ok(valid_chunks(&chunks, length, info.total).then_some(chunks))
}

async fn next_bytes(response: &mut Response, duration: Duration) -> Result<Option<bytes::Bytes>> {
    timeout(duration, response.chunk())
        .await
        .map_err(|_| Error::new(504, "DOWNLOAD_NETWORK", "读取文件数据超时。"))?
        .map_err(|_| Error::new(502, "DOWNLOAD_NETWORK", "读取文件数据时连接中断。"))
}

/// 无断点文件的旧片段必须逐字节比对，不能仅凭长度确定其来源。
async fn orphan_prefix(http: &Http, opts: &Options, paths: &Paths, info: &Info) -> Result<u64> {
    let mut old = File::from_std(files::regular_file(&paths.part, "r+b")?);
    let n = old.metadata().await?.len();
    if n == 0 || info.total.is_none_or(|size| n >= size) {
        return Ok(0);
    }
    let span = format!("bytes=0-{}", n - 1);
    let (mut response, final_url) = http
        .open(&info.url, Method::GET, Some(&span), info.validator())
        .await?;
    if response.status() != 206
        || http::range(response.headers()).ok() != Some((0, n - 1, info.total.unwrap_or_default()))
    {
        return Ok(0);
    }
    info.same(response.headers(), &final_url)?;
    let mut buf = vec![0; BLOCK];
    let mut received = 0u64;
    while let Some(bytes) = next_bytes(&mut response, http.timeout).await? {
        for block in bytes.chunks(BLOCK) {
            if let Some(limiter) = &opts.task.rate_limiter {
                limiter.consume(block.len()).await;
            }
            received += block.len() as u64;
            if received > n {
                return Ok(0);
            }
            old.read_exact(&mut buf[..block.len()]).await?;
            if &buf[..block.len()] != block {
                return Ok(0);
            }
        }
    }
    Ok(if received == n { n } else { 0 })
}

struct State {
    info: Arc<Info>,
    chunks: Vec<Chunk>,
}

struct Transfer<'a> {
    http: &'a Http,
    opts: &'a Options,
    paths: &'a Paths,
    lock: &'a Arc<Lock>,
    state: Mutex<State>,
    count: usize,
    stop: CancellationToken,
}

enum Problem {
    Restart,
    Failed(Error),
}
type Flow<T> = std::result::Result<T, Problem>;
impl From<Error> for Problem {
    fn from(e: Error) -> Self {
        Self::Failed(e)
    }
}
impl From<std::io::Error> for Problem {
    fn from(e: std::io::Error) -> Self {
        Self::Failed(e.into())
    }
}

fn retryable(e: &Error) -> bool {
    e.code == "DOWNLOAD_NETWORK"
        || (e.code == "DOWNLOAD_HTTP" && (e.status >= 500 || matches!(e.status, 408 | 429)))
}

impl<'a> Transfer<'a> {
    async fn prepare(
        http: &'a Http,
        opts: &'a Options,
        paths: &'a Paths,
        lock: &'a Arc<Lock>,
        info: Info,
        force_single: bool,
    ) -> Result<Self> {
        let can_splice =
            info.validator().is_some() || opts.task.sha256.is_some() || opts.task.md5.is_some();
        let resume = can_splice && !force_single && opts.task.resume;
        let mut count = if can_splice
            && !force_single
            && info.ranges
            && info.total.is_some_and(|n| n >= opts.min_chunk)
        {
            opts.connections
        } else {
            1
        };
        let chunks = if let Some(chunks) = if resume { saved(paths, &info)? } else { None } {
            if chunks.len() == 1 {
                files::regular_file(&paths.part, "r+b")?.set_len(chunks[0].2)?;
            }
            chunks
        } else {
            let prefix = if resume && paths.part.try_exists()? && !paths.meta.try_exists()? {
                orphan_prefix(http, opts, paths, &info).await?
            } else {
                0
            };
            if prefix > 0 {
                count = 1;
            }
            let mut chunks = split(info.total, count);
            chunks[0].2 = prefix;
            if prefix == 0 {
                let file = files::regular_file(&paths.part, "w+b")?;
                if chunks.len() > 1 {
                    file.set_len(info.total.unwrap_or_default())?;
                }
            }
            chunks
        };
        let result = Self {
            http,
            opts,
            paths,
            lock,
            count: chunks.len(),
            stop: CancellationToken::new(),
            state: Mutex::new(State {
                info: Arc::new(info),
                chunks,
            }),
        };
        result.checkpoint(None).await?;
        Ok(result)
    }

    async fn checkpoint(&self, update: Option<(usize, u64)>) -> Result<()> {
        // 原子替换也在串行区内，避免较早的快照覆盖之后完成的并行段。
        let mut state = self.state.lock().await;
        if let Some((index, done)) = update {
            state.chunks[index].2 = done;
        }
        let mut value = state.info.identity().clone();
        value["chunks"] = json!(state.chunks);
        let raw = serde_json::to_vec(&value)?;
        let meta = self.paths.meta.clone();
        // 外部取消异步任务时，已经开始替换断点的阻塞任务仍持有目标锁。
        let lock = Arc::clone(self.lock);
        tokio::task::spawn_blocking(move || {
            let _guard = lock;
            files::atomic_write(&meta, &raw)
        })
        .await??;
        if !self.opts.task.quiet && !self.opts.task.json && std::io::stderr().is_terminal() {
            let done: u64 = state.chunks.iter().map(|c| c.2).sum();
            let total = state
                .info
                .total
                .map_or_else(|| "未知".into(), |v| v.to_string());
            eprintln!("已下载 {done} / {total} 字节");
        }
        Ok(())
    }

    async fn flush(&self, file: &mut File, index: usize, done: u64) -> Result<()> {
        file.flush().await?;
        file.sync_data().await?;
        self.checkpoint(Some((index, done))).await
    }

    async fn write_body(
        &self,
        index: usize,
        mut response: Response,
        start: u64,
        mut done: u64,
        limit: Option<u64>,
    ) -> Result<()> {
        let mut file = File::from_std(files::regular_file(&self.paths.part, "r+b")?);
        if self.count == 1 {
            file.set_len(done).await?;
        }
        file.seek(SeekFrom::Start(start + done)).await?;
        let mut published = done;
        let outcome: Result<()> = async {
            loop {
                let bytes = tokio::select! {
                    _=self.stop.cancelled()=>return Ok(()),
                    bytes=next_bytes(&mut response,self.http.timeout)=>bytes?,
                };
                let Some(bytes) = bytes else { break };
                for block in bytes.chunks(BLOCK) {
                    if limit.is_some_and(|n| done + block.len() as u64 > n) {
                        return Err(Error::upstream("服务器发送的文件数据超出请求范围。"));
                    }
                    if let Some(limiter) = &self.opts.task.rate_limiter {
                        tokio::select! {
                            _=self.stop.cancelled()=>return Ok(()),
                            _=limiter.consume(block.len())=>{},
                        }
                    }
                    file.write_all(block).await?;
                    done += block.len() as u64;
                    if done - published >= CHECKPOINT {
                        self.flush(&mut file, index, done).await?;
                        published = done;
                    }
                }
            }
            if limit.is_some_and(|n| done != n) {
                return Err(Error::new(502, "DOWNLOAD_NETWORK", "文件数据提前结束。"));
            }
            Ok(())
        }
        .await;
        if published != done {
            self.flush(&mut file, index, done).await?;
        }
        outcome
    }

    async fn attempt(&self, index: usize) -> Flow<()> {
        let (mut info, Chunk(start, end, mut done), len) = {
            let s = self.state.lock().await;
            (s.info.clone(), s.chunks[index], s.chunks[index].length())
        };
        if done > 0
            && info.validator().is_none()
            && self.opts.task.sha256.is_none()
            && self.opts.task.md5.is_none()
        {
            self.checkpoint(Some((index, 0))).await?;
            done = 0;
        }
        if len == Some(done) {
            return Ok(());
        }
        let multi = self.count > 1;
        let wanted = if multi {
            Some(format!(
                "bytes={}-{}",
                start + done,
                end.ok_or_else(|| Error::bad("分段长度未知。"))?
            ))
        } else if done > 0 {
            Some(format!("bytes={}-", start + done))
        } else {
            None
        };
        let (response, final_url) = tokio::select! {
            _=self.stop.cancelled()=>return Ok(()),
            result=self.http.open(&info.url,Method::GET,wanted.as_deref(),info.validator())=>result?,
        };
        let status = response.status().as_u16();
        let headers = response.headers();
        if !matches!(status, 200 | 206) {
            return Err(http::status_error(status).into());
        }
        if wanted.is_some() && status == 200 {
            if multi {
                return Err(Problem::Restart);
            }
            // If-Range 失效时，200 是完整的新实体；直接使用，不能接在原文件后面。
            let changed = self.http.info(
                &info.url,
                final_url.clone(),
                headers,
                http::length(headers)?,
                false,
            );
            changed.same(headers, &final_url)?;
            info = Arc::new(changed);
            let mut state = self.state.lock().await;
            state.info = info.clone();
            state.chunks = split(info.total, 1);
            drop(state);
            done = 0;
            self.checkpoint(None).await?;
        }
        info.same(headers, &final_url)?;
        let limit = if status == 206 {
            let (a, b, size) = http::range(headers)?;
            if wanted.is_none()
                || a != start + done
                || b != end.map_or(size - 1, |n| n as u64)
                || info.total.is_some_and(|n| n != size)
            {
                return Err(Error::upstream("服务器响应与请求的文件分段不匹配。").into());
            }
            Some(b - start + 1)
        } else {
            let body_len = http::length(headers)?;
            if info.total.zip(body_len).is_some_and(|(a, b)| a != b) {
                return Err(Error::upstream("下载过程中远端文件长度发生变化。").into());
            }
            info.total.or(body_len)
        };
        self.write_body(index, response, start, done, limit).await?;
        Ok(())
    }

    async fn worker(&self, index: usize) -> Flow<()> {
        let mut attempt = 0;
        loop {
            if self.stop.is_cancelled() {
                return Ok(());
            }
            match self.attempt(index).await {
                Err(Problem::Failed(e)) if attempt < self.opts.task.retries && retryable(&e) => {
                    let delay = Duration::from_millis((200u64 << attempt.min(5)).min(5000));
                    attempt += 1;
                    tokio::select! {_=self.stop.cancelled()=>return Ok(()),_=tokio::time::sleep(delay)=>{}}
                }
                result => return result,
            }
        }
    }

    async fn run(&self) -> Flow<Option<u64>> {
        let mut workers = stream::iter(0..self.count)
            .map(|index| self.worker(index))
            .buffer_unordered(self.opts.connections.min(self.count));
        let mut failure = None;
        while let Some(result) = workers.next().await {
            if let Err(e) = result
                && failure.is_none()
            {
                self.stop.cancel();
                failure = Some(e);
            }
        }
        if let Some(error) = failure {
            return Err(error);
        }
        Ok(self.state.lock().await.info.total)
    }
}

pub(super) async fn download(opts: &Options, http: &Http, info: Info) -> Result<Value> {
    let paths = Paths::new(opts, &info)?;
    files::mkdir(&opts.task.root)?;
    let lock = Arc::new(Lock::acquire(&paths.lock)?);
    if paths.dest.try_exists()? && !opts.task.overwrite {
        return Err(Error::conflict("目标已存在，如需替换请指定 --overwrite。"));
    }
    let source = info.url.clone();
    let transfer = Transfer::prepare(http, opts, &paths, &lock, info, false).await?;
    let expected = match transfer.run().await {
        Ok(total) => total,
        Err(Problem::Failed(e)) => return Err(e),
        Err(Problem::Restart) => {
            let fresh = http.probe(&source).await?;
            let single = Transfer::prepare(http, opts, &paths, &lock, fresh, true).await?;
            match single.run().await {
                Ok(total) => total,
                Err(Problem::Failed(e)) => return Err(e),
                Err(Problem::Restart) => return Err(Error::upstream("服务器不支持文件续传。")),
            }
        }
    };
    let task = opts.task.clone();
    tokio::task::spawn_blocking(move || {
        let _lock = lock;
        let length = files::regular_file(&paths.part, "r+b")?.metadata()?.len();
        if expected.is_some_and(|n| n != length) {
            return Err(Error::upstream("下载文件长度不完整。"));
        }
        let mut result = match files::checksums(
            &paths.part,
            task.sha256.as_deref(),
            task.md5.as_deref(),
            task.report_hash,
        ) {
            Ok(value) => value,
            Err(e) => {
                if e.code == "CHECKSUM_MISMATCH" {
                    files::remove_file(&paths.meta)?;
                    files::remove_file(&paths.part)?;
                }
                return Err(e);
            }
        };
        files::publish(&paths.part, &paths.dest, task.overwrite)?;
        files::remove_file(&paths.meta)?;
        result["ok"] = json!(true);
        result["path"] = json!(paths.dest);
        result["bytes"] = json!(length);
        if task.extract {
            result["extractedTo"] = json!(super::extract_archive(&paths.dest)?);
        }
        Ok(result)
    })
    .await?
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn untrusted_checkpoint_must_cover_the_entity_without_overlaps() {
        assert!(valid_chunks(&split(Some(0), 4), 0, Some(0)));
        assert!(valid_chunks(&split(None, 4), 0, None));
        assert!(valid_chunks(
            &split(Some(i64::MAX as u64), 16),
            i64::MAX as u64,
            Some(i64::MAX as u64)
        ));
        for chunks in [
            vec![],
            vec![Chunk(1, Some(9), 0)],
            vec![Chunk(0, Some(9), 11)],
            vec![Chunk(0, Some(6), 1), Chunk(6, Some(9), 4)],
            vec![Chunk(0, None, 3)],
            vec![Chunk(0, Some(4), 1), Chunk(5, Some(9), u64::MAX)],
            vec![Chunk(0, Some(9), 10), Chunk(10, Some(9), 0)],
        ] {
            assert!(!valid_chunks(&chunks, 10, Some(10)));
        }
        assert!(!valid_chunks(&[Chunk(0, Some(9), 5)], 4, Some(10)));
    }
}
