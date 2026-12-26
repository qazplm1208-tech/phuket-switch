//! 同一官方源和出口内的 DNS 预选。候选须经过真实的两次无凭据请求才可复用。
use super::{
    Core,
    dns::{self, Endpoint, Evidence, Source},
    policy::{Lane, Policy},
    transport::{Measurement, Pool, Route},
};
use futures_util::{StreamExt, stream};
use serde::Serialize;
use std::time::{Duration, Instant};
use tokio::time::{timeout, timeout_at};
use url::Url;

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Timing {
    pub id: usize,
    pub family: Option<u8>,
    pub latency_ms: Option<u64>,
    pub ok: bool,
    pub hops: Option<u8>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub upper_bound: Option<u8>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub cutoff: bool,
}
#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct View {
    pub state: &'static str,
    pub route: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<&'static str>,
    pub resolvers: Vec<Source>,
    pub endpoints: Vec<Timing>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub winner: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub selected_resolver: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reused: Option<bool>,
    pub measuring_hops: bool,
}
impl View {
    pub fn new(route: &'static str, state: &'static str, reason: Option<&'static str>) -> Self {
        Self {
            state,
            route,
            reason,
            resolvers: vec![],
            endpoints: vec![],
            winner: None,
            selected_resolver: None,
            expires_at: None,
            reused: None,
            measuring_hops: false,
        }
    }
    pub fn skipped(route: &'static str, reason: &'static str) -> Self {
        Self::new(route, "skipped", Some(reason))
    }
}
#[derive(Default)]
pub(super) struct Selection {
    pub view: Option<View>,
    pub ready: Option<(Pool, Instant)>,
    pub measurements: Vec<Measurement>,
    pub hops: Vec<(usize, Endpoint)>,
}
impl Selection {
    fn skip(mut view: View, reason: &'static str) -> Self {
        view.state = if reason == "failure" {
            "failed"
        } else {
            "skipped"
        };
        view.reason = Some(reason);
        Self {
            view: Some(view),
            ..Self::default()
        }
    }
}
struct Candidate {
    point: Endpoint,
    sources: Vec<(usize, u64, Instant)>,
    timing: Timing,
    pool: Option<Pool>,
    first: Option<Measurement>,
}
impl Candidate {
    fn new(point: Endpoint, family: Option<u8>, id: usize) -> Self {
        Self {
            point,
            sources: vec![],
            pool: None,
            first: None,
            timing: Timing {
                id,
                family,
                hops: None,
                upper_bound: None,
                latency_ms: None,
                cutoff: false,
                ok: false,
            },
        }
    }
    async fn measure(&mut self, core: &Core, target: &Url, route: &Route, deadline: Instant) {
        if Instant::now() >= deadline {
            self.timing.cutoff = true;
            return;
        }
        let Some(pool) = Pool::build(core, target, route, &self.point, true) else {
            return;
        };
        let first = pool.measure(target, true, true, deadline).await;
        self.timing.ok = first.ok;
        if first.ok {
            self.timing.latency_ms = first.latency_ms;
            self.pool = Some(pool);
        } else if Instant::now() >= deadline {
            self.timing.cutoff = true;
        }
        self.first = Some(first);
    }
}
// 轮流取各源的答案，避免一个 CDN 独占全部 6 个连接。相同地址只测一次。
fn add(candidates: &mut Vec<Candidate>, sources: &mut [Source]) {
    for n in 0..12 {
        for source in sources.iter_mut() {
            let Some(answer) = source.answers.get(n) else {
                continue;
            };
            let index = match candidates.iter().position(|c| c.point == answer.endpoint) {
                Some(i) => i,
                None if candidates.len() < 6 => {
                    let i = candidates.len();
                    candidates.push(Candidate::new(
                        answer.endpoint.clone(),
                        answer.family,
                        i + 1,
                    ));
                    i
                }
                _ => continue,
            };
            let item = &mut candidates[index];
            if let Some(prev) = item
                .sources
                .iter_mut()
                .find(|(s, _, _)| *s == source.resolver)
            {
                prev.2 = prev.2.min(answer.until);
            } else {
                source.entries.push(index + 1);
                item.sources.push((
                    source.resolver,
                    source.dns_ms.unwrap_or_default(),
                    answer.until,
                ));
            }
        }
    }
}
fn ranked(entries: &[Candidate]) -> Vec<(u64, usize, usize, u64, Instant)> {
    let mut scores = Vec::new();
    for (index, item) in entries.iter().enumerate() {
        if item.timing.ok
            && let Some(ms) = item.timing.latency_ms
        {
            for &(source, dns, until) in &item.sources {
                if until > Instant::now() {
                    scores.push((dns + ms, source, index, dns, until));
                }
            }
        }
    }
    scores.sort_unstable();
    scores
}
pub(super) async fn preselect(
    core: &Core,
    policy: &Policy,
    route: &Route,
    evidence: Option<&Evidence>,
    deadline: Instant,
) -> Selection {
    let lane = route.lane();
    let mut view = View::new(route.kind(), "checking", None);
    if !policy.can_preselect(lane) {
        return Selection::skip(view, "policy");
    }
    if policy.net.fingerprint.is_none() {
        return Selection::skip(view, "changed");
    }
    let base = match route {
        Route::Direct => {
            let Some(e) = evidence else {
                return Selection::skip(view, "dns");
            };
            if policy.net.tunnel || e.kind == "virtual" {
                return Selection::skip(view, "tunnel");
            }
            if matches!(e.kind, "mixed" | "nonpublic" | "skipped") {
                return Selection::skip(view, "dns");
            }
            Source::system(e)
        }
        Route::Proxy(_) => Source::proxy(),
        Route::Physical(_) => {
            let mut source = dns::query(policy, route, 0).await;
            if let Some(ev) = evidence
                && ev.duration_ms.is_some()
            {
                source.dns_ms = ev.duration_ms;
            }
            source
        }
    };
    view.resolvers.push(base);
    if view.resolvers[0].result == "unsafe" {
        return Selection::skip(view, "dns");
    }
    let indexes: &[usize] = match route {
        Route::Proxy(_) if policy.compare_doh() => &[3, 4],
        Route::Proxy(_) => &[],
        _ => &[1, 2, 3, 4],
    };
    let extra = stream::iter(indexes.iter().copied())
        .map(|i| async move { dns::query(policy, route, i).await })
        .buffer_unordered(4);
    let mut entries = Vec::new();
    let mut first = view.resolvers[0].clone();
    first.answers.truncate(1);
    add(&mut entries, std::slice::from_mut(&mut first));
    view.resolvers[0].entries = first.entries;
    let until = deadline.min(Instant::now() + Duration::from_millis(4800));
    let target = &policy.target;
    let initial = !entries.is_empty();
    // 优先建连原有入口，与其他解析并行。成功后不再为慢解析器等待整个超时。
    let probe = |mut item: Candidate| async move {
        item.measure(core, target, route, until).await;
        item
    };
    let mut pending = futures_util::stream::FuturesUnordered::new();
    let make =
        |item: &Candidate| Candidate::new(item.point.clone(), item.timing.family, item.timing.id);
    if let Some(item) = entries.first() {
        pending.push(probe(make(item)));
    }
    let dns_wait = Duration::from_millis(view.resolvers[0].dns_ms.unwrap_or(0).max(480));
    let mut stop = until;
    let mut sources = Vec::new();
    tokio::pin!(extra);
    loop {
        tokio::select! {
            source=extra.next()=>match source{Some(s)=>sources.push(s),None=>break},
            Some(mut entry)=pending.next(),if !pending.is_empty()=>{
                if entry.timing.ok{stop=stop.min(Instant::now()+dns_wait);}
                entry.sources=std::mem::take(&mut entries[0].sources);
                entries[0]=entry;
            },
            _=tokio::time::sleep_until(stop.into())=>break,
        }
    }
    for &index in indexes {
        if !sources.iter().any(|s| s.resolver == index) {
            sources.push(Source::empty(index, "timeout"));
        }
    }
    sources.sort_by_key(|s| s.resolver);
    view.resolvers.extend(sources);
    add(&mut entries, &mut view.resolvers);
    // 不让状态对象继续持有解析结果；对外只返回匿名编号。
    for resolver in &mut view.resolvers {
        resolver.answers.clear();
    }
    if entries.is_empty() {
        return Selection::skip(view, "dns");
    }
    let delay = Duration::from_millis(if lane == Lane::Proxy { 1750 } else { 950 });
    let mut finish = if entries[0].timing.ok {
        until.min(Instant::now() + delay)
    } else {
        until
    };
    let mut next = usize::from(initial);
    loop {
        while pending.len() < 4 && next < entries.len() {
            pending.push(probe(make(&entries[next])));
            next += 1;
        }
        let Ok(Some(mut item)) = timeout_at(finish.into(), pending.next()).await else {
            break;
        };
        if item.timing.ok {
            finish = finish.min(Instant::now() + delay);
        }
        let i = item.timing.id - 1;
        item.sources = std::mem::take(&mut entries[i].sources);
        entries[i] = item;
    }
    drop(pending);
    for item in &mut entries {
        if item.first.is_none() {
            item.timing.cutoff = true;
        }
    }
    let mut tested = Vec::new();
    let mut failure = Vec::new();
    for (_, resolver, index, dns_ms, expires) in ranked(&entries) {
        if tested.contains(&index) || Instant::now() >= expires {
            continue;
        }
        if tested.len() >= 2 || Instant::now() >= deadline {
            break;
        }
        tested.push(index);
        let item = &mut entries[index];
        let Some(pool) = item.pool.take() else {
            continue;
        };
        let Some(mut first) = item.first.take() else {
            continue;
        };
        let again = pool
            .measure(target, true, true, deadline.min(expires))
            .await;
        if !again.ok {
            item.timing.ok = false;
            failure = vec![first, again];
            continue;
        }
        if Instant::now() >= expires {
            return Selection::skip(view, "changed");
        }
        first.dns_ms = if lane == Lane::Proxy && resolver == 0 {
            None
        } else {
            Some(dns_ms)
        };
        first.latency_ms = first.latency_ms.map(|ms| ms + dns_ms);
        view.state = "ready";
        view.selected_resolver = Some(resolver);
        view.winner = Some(index + 1);
        view.reused = Some(again.reused);
        view.expires_at = Some(
            (chrono::Utc::now()
                + chrono::Duration::milliseconds(
                    expires
                        .saturating_duration_since(Instant::now())
                        .as_millis() as i64,
                ))
            .to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
        );
        let hops: Vec<_> = entries
            .iter()
            .filter(|item| item.timing.ok && lane == Lane::Direct)
            .map(|item| (item.timing.id, item.point.clone()))
            .collect();
        view.measuring_hops = !hops.is_empty();
        view.endpoints = entries.into_iter().map(|e| e.timing).collect();
        return Selection {
            view: Some(view),
            ready: Some((pool, expires)),
            measurements: vec![first, again],
            hops,
        };
    }
    if failure.is_empty()
        && let Some(first) = entries
            .first_mut()
            .and_then(|item| item.first.take())
            .filter(|m| !m.ok)
    {
        failure.push(first);
    }
    view.endpoints = entries.into_iter().map(|e| e.timing).collect();
    Selection {
        measurements: failure,
        ..Selection::skip(view, "failure")
    }
}

pub(super) async fn hops(
    route: &Route,
    endpoint: Endpoint,
    target: &Url,
) -> (Option<u8>, Option<u8>) {
    let Endpoint::Ip(ip) = endpoint else {
        return (None, None);
    };
    if super::policy::origin(target) != crate::BASE_URL || !dns::public(ip) {
        return (None, None);
    }
    let adapter = match route {
        Route::Direct => None,
        Route::Physical(b) if b.active() => Some(b.route.clone()),
        _ => return (None, None),
    };
    timeout(Duration::from_secs(12), super::hops::measure(ip, adapter))
        .await
        .unwrap_or_default()
}
