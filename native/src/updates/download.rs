//! 支持断点和块差分。网络中断保留成功落盘的连续前缀，校验失败才能重建一次。
use super::{
    Issue, Kind, Outcome, Platform,
    delta::{self, Plan},
    feed::{Feed, FileSpec, Offer},
    storage::{self, Cache},
};
use reqwest::header;
use serde_json::{Value, json};
use std::{
    path::Path,
    time::{Duration, Instant},
};
use tokio::{
    fs::File,
    io::{AsyncReadExt, AsyncSeekExt, AsyncWriteExt, SeekFrom},
    time::timeout,
};
use tokio_util::sync::CancellationToken;

pub(super) struct Job<'a> {
    pub feed: &'a Feed,
    pub platform: &'a Platform,
    pub offer: &'a Offer,
    pub data: &'a Path,
    pub cancel: &'a CancellationToken,
    pub progress: &'a (dyn Fn(Value) + Send + Sync),
}
struct Transfer<'a> {
    job: &'a Job<'a>,
    spec: &'a FileSpec,
    out: File,
    pos: u64,
    last: Instant,
    network: u64,
    resumed: bool,
    differential: bool,
    full_response: &'a mut bool,
}
impl Transfer<'_> {
    fn report(&mut self, force: bool) {
        let dt = self.last.elapsed();
        if !force && dt < Duration::from_millis(400) {
            return;
        }
        let speed = if dt.as_millis() == 0 {
            0
        } else {
            (self.network as u128 * 1000 / dt.as_millis()) as u64
        };
        (self.job.progress)(
            json!({"percent":(self.pos*100/self.spec.size).min(99),"transferred":self.pos,
            "total":self.spec.size,"bytesPerSecond":speed,"resumed":self.resumed,"differential":self.differential}),
        );
        self.network = 0;
        self.last = Instant::now();
    }
    async fn append(&mut self, data: &[u8], network: bool) -> Outcome<()> {
        if self.job.cancel.is_cancelled() {
            return Err(Issue::cancelled());
        }
        self.out.write_all(data).await?;
        self.pos += data.len() as u64;
        if network {
            self.network += data.len() as u64;
        }
        self.report(false);
        Ok(())
    }
    async fn remote(&mut self, end: u64) -> Outcome<()> {
        let total = self.spec.size;
        let range =
            (self.pos > 0 || end < total).then(|| format!("bytes={}-{}", self.pos, end - 1));
        let feed = self.job.feed;
        let mut response = tokio::select! {
            _=self.job.cancel.cancelled()=>return Err(Issue::cancelled()),
            res=feed.binary(&self.job.offer.version,self.job.platform,self.spec,range.as_deref())=>res?,
        };
        let complete = response.status() == 200;
        // 忽略 Range 的 200 已经是一次整包响应，即使校验失败也不能再索取第二份整包。
        *self.full_response |= complete;
        let limit = if complete { total } else { end };
        let expected = if complete { total } else { end - self.pos };
        if response.content_length().is_some_and(|n| n != expected) {
            return Err(Issue::new(Kind::Range));
        }
        if !complete {
            let valid = format!("bytes {}-{}/{total}", self.pos, end - 1);
            if !response
                .headers()
                .get(header::CONTENT_RANGE)
                .and_then(|v| v.to_str().ok())
                .is_some_and(|v| v.eq_ignore_ascii_case(&valid))
            {
                return Err(Issue::new(Kind::Range));
            }
        } else if range.is_some() {
            // 不支持分段的出口返回 200 时，直接重用这一份全包，不能追加在断点后面。
            self.out.set_len(0).await?;
            self.out.rewind().await?;
            self.pos = 0;
            self.resumed = false;
            self.differential = false;
            self.report(true);
        }
        loop {
            let chunk = tokio::select! {
                _=self.job.cancel.cancelled()=>return Err(Issue::cancelled()),
                res=timeout(feed.idle(),response.chunk())=>res,
            };
            match chunk {
                Ok(Ok(Some(bytes))) => {
                    if bytes.len() as u64 > limit - self.pos {
                        return Err(Issue::new(Kind::Range));
                    }
                    self.append(&bytes, true).await?;
                }
                Ok(Ok(None)) if self.pos == limit => return Ok(()),
                _ => {
                    feed.interrupted();
                    return Err(Issue::network());
                }
            }
        }
    }
    async fn apply(&mut self, plan: Option<&Plan>) -> Outcome<()> {
        if let Some(plan) = plan {
            let mut old = File::from_std(plan.base.try_clone()?);
            let mut buffer = vec![0; 512 * 1024];
            for op in &plan.operations {
                if self.pos >= self.spec.size {
                    break;
                }
                if self.pos >= op.end {
                    continue;
                }
                if let Some(source) = op.local {
                    old.seek(SeekFrom::Start(source + self.pos - op.start))
                        .await?;
                    while self.pos < op.end {
                        let n = buffer.len().min((op.end - self.pos) as usize);
                        let count = old.read(&mut buffer[..n]).await?;
                        if count == 0 {
                            return Err(Issue::new(Kind::Range));
                        }
                        self.append(&buffer[..count], false).await?;
                    }
                } else {
                    self.remote(op.end).await?;
                }
            }
        } else {
            self.remote(self.spec.size).await?;
        }
        if self.pos != self.spec.size {
            return Err(Issue::new(Kind::Range));
        }
        Ok(())
    }
}
impl Job<'_> {
    async fn transfer(
        &self,
        cache: &Cache,
        spec: &FileSpec,
        offset: u64,
        plan: Option<&Plan>,
        full_response: &mut bool,
    ) -> Outcome<()> {
        let mut out = File::from_std(storage::open(&cache.part, true, offset == 0)?);
        if out.metadata().await?.len() != offset {
            return Err(Issue::storage());
        }
        out.seek(SeekFrom::Start(offset)).await?;
        let mut data = Transfer {
            job: self,
            spec,
            out,
            pos: offset,
            last: Instant::now(),
            network: 0,
            resumed: offset > 0,
            differential: plan.is_some(),
            full_response,
        };
        data.report(true);
        let result = data.apply(plan).await;
        data.out.flush().await?;
        data.out.sync_all().await?;
        data.report(true);
        result
    }
    async fn signature(&self, cache: &Cache) -> Outcome<super::install::Trust> {
        match super::install::signature(&cache.package, self.platform, self.offer).await {
            Ok(trust) => Ok(trust),
            Err(e) => {
                storage::remove(&cache.package)?;
                Err(e)
            }
        }
    }
    pub async fn prepare(&self) -> Outcome<super::install::Trust> {
        let spec = self.offer.file.as_ref().ok_or(Issue::manifest())?;
        if !super::feed::eligible(&self.offer.version, &self.platform.current)
            || self.platform.name(&self.offer.version) != spec.name
        {
            return Err(Issue::manifest());
        }
        if self.cancel.is_cancelled() {
            return Err(Issue::cancelled());
        }
        let cache = Cache::new(self.data, spec)?;
        cache.clean_previous()?;
        if storage::size(&cache.package)?.is_some() {
            match storage::digest(&cache.package, spec, self.cancel).await {
                Ok(()) => return self.signature(&cache).await,
                Err(e) if e.kind == Kind::Integrity => storage::remove(&cache.package)?,
                Err(e) => return Err(e),
            }
        }
        let mut offset = storage::size(&cache.part)?.unwrap_or_default();
        if offset == 0 || offset > spec.size {
            storage::remove(&cache.part)?;
            offset = 0;
        }
        for pass in 0..2 {
            if self.cancel.is_cancelled() {
                return Err(Issue::cancelled());
            }
            let plan = if pass == 0 && offset < spec.size {
                let planned = delta::plan(
                    &cache,
                    self.feed,
                    self.platform,
                    &self.offer.version,
                    spec,
                    offset,
                    self.cancel,
                );
                tokio::select! {
                    _ = self.cancel.cancelled() => return Err(Issue::cancelled()),
                    plan = planned => plan?,
                }
            } else {
                None
            };
            let mut full_response = false;
            let result = async {
                if offset < spec.size {
                    self.transfer(&cache, spec, offset, plan.as_ref(), &mut full_response)
                        .await?;
                }
                storage::digest(&cache.part, spec, self.cancel).await?;
                if self.cancel.is_cancelled() {
                    return Err(Issue::cancelled());
                }
                if storage::size(&cache.package)?.is_some() {
                    return Err(Issue::storage());
                }
                std::fs::rename(&cache.part, &cache.package)?;
                let trust = self.signature(&cache).await?;
                if let Some(plan) = &plan {
                    // 块表只作下一版的可选加速，失败不影响已校验的完整包。
                    let path = cache.stage.join(format!("{}.blockmap", spec.name));
                    let _ = storage::write_once(&path, &plan.map);
                }
                Ok(trust)
            }
            .await;
            match result {
                Ok(trust) => return Ok(trust),
                Err(e) if e.status == 416 || matches!(e.kind, Kind::Integrity | Kind::Range) => {
                    storage::remove(&cache.part)?;
                    if pass != 0 || full_response || offset == 0 && plan.is_none() {
                        return Err(e);
                    }
                    offset = 0;
                }
                Err(mut e) => {
                    e.partial = storage::size(&cache.part)?.unwrap_or_default();
                    if e.partial == 0 {
                        storage::remove(&cache.part)?;
                    }
                    return Err(e);
                }
            }
        }
        Err(Issue::new(Kind::Integrity))
    }
}
