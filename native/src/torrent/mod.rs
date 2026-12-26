//! 按调用方明确指定的种子或磁力链接下载。仅主动出站，私有资源不使用 DHT，默认不做种。
mod codec;
mod discovery;
mod files;
mod metadata;
mod peer;
mod route;
#[cfg(test)]
mod tests;
mod transfer;

use crate::{
    Error, Result,
    download::{RateLimiter, TorrentRequest},
};
use discovery::{Endpoint, Identity};
use route::Route;
use serde_json::{Value, json};
use sha1::{Digest, Sha1};
use std::{collections::HashSet, path::Path, sync::Arc, time::Duration};

const MAX_META: usize = 16 * 1024 * 1024;
const MAX_PEERS: usize = 256;
const BLOCK: usize = 16 * 1024;
const BUFFER_BUDGET: usize = 128 * 1024 * 1024;
type Hash = [u8; 20];

fn hash(bytes: &[u8]) -> Hash {
    Sha1::digest(bytes).into()
}

fn bootstrap(request: &TorrentRequest) -> Result<Vec<Endpoint>> {
    if request.no_dht {
        return Ok(Vec::new());
    }
    if let Some(nodes) = &request.bootstrap {
        return nodes
            .iter()
            .map(|(host, port)| {
                Endpoint::new(host, *port).map_err(|_| Error::bad("DHT 引导节点无效。"))
            })
            .collect();
    }
    discovery::DEFAULT_BOOTSTRAP
        .iter()
        .map(|(host, port)| Endpoint::new(host, *port))
        .collect()
}

#[derive(Default)]
struct Discovery {
    route: Option<Route>,
    trackers: Option<Vec<Endpoint>>,
    dht: Option<Vec<Endpoint>>,
}
impl Discovery {
    async fn connect(&mut self, req: &TorrentRequest) -> Result<&Route> {
        if self.route.is_none() {
            self.route = Some(Route::new(req).await?);
        }
        self.route
            .as_ref()
            .ok_or_else(|| Error::internal("无法初始化种子下载出口。"))
    }
    async fn metadata(
        &mut self,
        req: &TorrentRequest,
        id: Identity,
        tiers: &[Vec<String>],
        nodes: &[Endpoint],
    ) -> Result<Vec<u8>> {
        let root = req.root.clone();
        if let Some(raw) =
            tokio::task::spawn_blocking(move || files::read_cache(&root, &id.digest)).await??
        {
            return Ok(raw);
        }
        // 携带跟踪器的磁力链接可能是私有资源。未核验 info 前绝不向其他节点泄露摘要。
        let net = self.connect(req).await?;
        let addresses = if tiers.is_empty() {
            if nodes.is_empty() {
                return Err(Error::bad("磁力链接没有跟踪器，且当前未启用 DHT。"));
            }
            let found = discovery::dht(net, nodes, &id.digest, req.timeout, req.max_peers).await;
            self.dht = Some(found.clone());
            found
        } else {
            let found = discovery::trackers(net, tiers, id, 1, req.timeout).await;
            self.trackers = Some(found.clone());
            found
        };
        peer::metadata(
            self.connect(req).await?,
            &addresses,
            id,
            req.timeout,
            req.max_peers,
            req.rate_limiter.as_ref(),
        )
        .await
    }
    async fn addresses(
        &mut self,
        req: &TorrentRequest,
        meta: &metadata::Torrent,
        id: Identity,
        left: u64,
        nodes: &[Endpoint],
    ) -> Result<Vec<Endpoint>> {
        let mut peers = if let Some(found) = self.trackers.take() {
            found
        } else {
            discovery::trackers(self.connect(req).await?, &meta.tiers, id, left, req.timeout).await
        };
        if !meta.private && !nodes.is_empty() {
            let extra = if let Some(found) = self.dht.take() {
                found
            } else if peers.len() < req.max_peers.min(4) {
                discovery::dht(
                    self.connect(req).await?,
                    nodes,
                    &id.digest,
                    req.timeout,
                    req.max_peers,
                )
                .await
            } else {
                vec![]
            };
            let mut known = peers.iter().cloned().collect::<HashSet<_>>();
            for node in extra {
                if peers.len() >= MAX_PEERS {
                    break;
                }
                if known.insert(node.clone()) {
                    peers.push(node);
                }
            }
        }
        Ok(peers)
    }
}

fn validate(req: &TorrentRequest) -> Result<()> {
    if !matches!(req.mode.as_str(), "physical-nic" | "skip-proxy") {
        return Err(Error::bad("种子下载出口模式无效。"));
    }
    if !(1..=64).contains(&req.max_peers)
        || req.retries > 20
        || req.timeout.is_zero()
        || req.timeout > Duration::from_secs(600)
        || req.seed_time > Duration::from_secs(86400)
        || req.max_rate == Some(0)
    {
        return Err(Error::bad(
            "种子下载的并发数、重试次数、超时、限速或做种时长超出允许范围。",
        ));
    }
    for (value, len) in [(&req.sha256, 64), (&req.md5, 32)] {
        if value
            .as_ref()
            .is_some_and(|v| v.len() != len || !v.bytes().all(|b| b.is_ascii_hexdigit()))
        {
            return Err(Error::bad("文件摘要格式无效。"));
        }
    }
    Ok(())
}

pub async fn run(mut request: TorrentRequest) -> Result<Value> {
    validate(&request)?;
    if request.rate_limiter.is_none() {
        request.rate_limiter = request.max_rate.map(RateLimiter::new);
    }
    let mut network = Discovery::default();
    let mut raw_info = None;
    let nodes = bootstrap(&request)?;
    let (meta, id) = if request
        .source
        .get(..7)
        .is_some_and(|s| s.eq_ignore_ascii_case("magnet:"))
    {
        let magnet = metadata::magnet(&request.source)?;
        let id = Identity::new(magnet.digest);
        let tiers = magnet
            .trackers
            .into_iter()
            .map(|tr| vec![tr])
            .collect::<Vec<_>>();
        let raw = network.metadata(&request, id, &tiers, &nodes).await?;
        let (meta, raw) = tokio::task::spawn_blocking(move || {
            metadata::from_info(&raw, tiers).map(|meta| (meta, raw))
        })
        .await??;
        if meta.digest != id.digest {
            return Err(Error::bad("磁力元数据验证失败。"));
        }
        if meta.private && meta.tiers.is_empty() && !request.info_only {
            return Err(Error::bad(
                "私有磁力资源必须指定跟踪器，不能使用 DHT 节点下载。",
            ));
        }
        raw_info = Some(raw);
        (meta, id)
    } else {
        let source = request.source.clone();
        if !source.to_ascii_lowercase().ends_with(".torrent") || source.contains("://") {
            return Err(Error::bad("只接受明确指定的本地 .torrent 文件或磁力链接。"));
        }
        let meta = tokio::task::spawn_blocking(move || {
            metadata::parse(&files::read_source(Path::new(&source))?)
        })
        .await??;
        let id = Identity::new(meta.digest);
        (meta, id)
    };
    if request.info_only {
        return Ok(meta.summary());
    }
    // 先确认指定出口可用。物理网卡绑定失败时，不能在目标目录留下空文件或新的所有权标记。
    network.connect(&request).await?;
    let meta = Arc::new(meta);
    let setup = request.clone();
    let material = meta.clone();
    let (store, missing) = tokio::task::spawn_blocking(move || {
        let store = files::Store::prepare(material, &setup, raw_info)?;
        let missing = store.missing(setup.resume && !setup.overwrite)?;
        Ok::<_, Error>((Arc::new(store), missing))
    })
    .await??;
    let count = missing.len();
    let reused = store.wanted.iter().filter(|&&v| v).count() - count;
    let mut addresses = Vec::new();
    if count > 0 || !request.seed_time.is_zero() {
        let total_wanted = store
            .wanted
            .iter()
            .enumerate()
            .filter(|(_, v)| **v)
            .map(|(i, _)| meta.size(i) as u64)
            .sum::<u64>();
        let total_missing = missing.iter().map(|&i| meta.size(i) as u64).sum::<u64>();
        let left = meta.total - total_wanted + total_missing;
        addresses = network.addresses(&request, &meta, id, left, &nodes).await?;
        if count > 0 {
            transfer::download(
                network.connect(&request).await?,
                store.clone(),
                missing,
                &addresses,
                id,
                &request,
            )
            .await?;
        }
    }
    let ready = store.clone();
    let opts = request.clone();
    let files = tokio::task::spawn_blocking(move || ready.complete(&opts)).await??;
    if !request.seed_time.is_zero() && !addresses.is_empty() {
        transfer::seed(
            network.connect(&request).await?,
            &store,
            &addresses,
            id,
            &request,
        )
        .await;
    }
    Ok(
        json!({"ok":true,"infoHash":hex::encode(id.digest),"files":files,"reusedPieces":reused,"downloadedPieces":count}),
    )
}
