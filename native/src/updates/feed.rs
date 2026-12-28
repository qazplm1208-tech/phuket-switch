//! 更新源与模型出口隔离。每次跳转都校验仓库和主机，不继承模型鉴权，不保存带签名的下载 URL。
use super::{Issue, Kind, Mode, Outcome, Platform};
use base64::{Engine, engine::general_purpose::STANDARD};
use parking_lot::Mutex;
use regex::Regex;
use reqwest::{Client, Response, header};
use semver::Version;
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    sync::{LazyLock, OnceLock},
    time::{Duration, Instant, SystemTime},
};
use tokio::time::timeout;
use url::Url;

pub(super) const RELEASES: &str = "https://github.com/qazplm1208-tech/phuket-switch/releases";
const API: &str = "https://api.github.com/repos/qazplm1208-tech/phuket-switch/releases";
const MANIFEST: &str = "native-latest.yml";
const MIB: usize = 1024 * 1024;

#[derive(Clone)]
pub(super) struct FileSpec {
    pub name: String,
    pub size: u64,
    pub digest: [u8; 64],
}
#[derive(Clone)]
pub(super) struct Offer {
    pub version: String,
    pub file: Option<FileSpec>,
    pub state: Value,
    // 只在本仓库正式发布的标签、附件记录和原生清单均相符时置位，不能由界面或授权参数提供。
    pub confirmed_release: bool,
}
pub(super) enum Discovery {
    Unpublished,
    Current,
    Available(Offer),
}
pub(super) fn stable(v: &str) -> Option<Version> {
    let ver = Version::parse(v).ok()?;
    (v.len() <= 64 && ver.pre.is_empty() && ver.build.is_empty() && ver.to_string() == v)
        .then_some(ver)
}
pub(super) fn eligible(v: &str, current: &str) -> bool {
    stable(v).is_some_and(|version| {
        version.major >= 2
            && Version::parse(current).is_ok_and(|now| version.cmp_precedence(&now).is_gt())
    })
}
pub(super) fn trusted(url: &Url) -> bool {
    if url.scheme() != "https"
        || url.port().is_some()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.fragment().is_some()
    {
        return false;
    }
    let path = url.path().to_ascii_lowercase();
    if ["%2f", "%5c", "%00", "%2e"]
        .iter()
        .any(|s| path.contains(s))
    {
        return false;
    }
    match url.host_str() {
        Some("github.com") => url
            .path()
            .starts_with("/qazplm1208-tech/phuket-switch/releases/"),
        Some("api.github.com") => url
            .path()
            .starts_with("/repos/qazplm1208-tech/phuket-switch/releases/"),
        Some(
            "release-assets.githubusercontent.com"
            | "objects.githubusercontent.com"
            | "github-releases.githubusercontent.com",
        ) => true,
        _ => false,
    }
}
fn text(raw: &str, max: usize) -> String {
    let plain = raw
        .chars()
        .filter(|&c| !c.is_control() || c == '\n' || c == '\t')
        .take(max)
        .collect::<String>();
    crate::redact(plain.trim())
}
pub(super) fn notes(value: &Value) -> String {
    static ITEMS: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)<li\b[^>]*>").unwrap());
    static BREAK: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?i)<br\s*/?>|</(?:p|li|h[1-6]|div|ul|ol)>").unwrap());
    static TAGS: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)</?[a-z][^>]*>").unwrap());
    static GAPS: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\n{3,}").unwrap());
    let mut plain = String::new();
    if let Some(list) = value.as_array() {
        for item in list {
            let Some(s) = item["note"].as_str().filter(|s| !s.is_empty()) else {
                continue;
            };
            if !plain.is_empty() {
                plain.push_str("\n\n");
            }
            if let Some(v) = item["version"].as_str().filter(|v| stable(v).is_some()) {
                plain.push_str(v);
                plain.push('\n');
            }
            plain.push_str(s);
            if plain.len() > 64000 {
                break;
            }
        }
    } else if let Some(s) = value.as_str() {
        plain = s.chars().take(64000).collect();
    }
    let plain = plain.replace("\r\n", "\n").replace('\r', "\n");
    let plain = ITEMS.replace_all(&plain, "• ");
    let plain = BREAK.replace_all(&plain, "\n");
    let plain = TAGS.replace_all(&plain, "");
    let plain = plain
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&amp;", "&");
    text(&GAPS.replace_all(&plain, "\n\n"), 16000)
}
fn spec(value: &Value, name: &str) -> Outcome<FileSpec> {
    let size = value["size"]
        .as_u64()
        .filter(|n| (1..=1_073_741_824).contains(n))
        .ok_or(Issue::manifest())?;
    let encoded = value["sha512"]
        .as_str()
        .filter(|s| s.len() == 88)
        .ok_or(Issue::manifest())?;
    let digest: [u8; 64] = STANDARD
        .decode(encoded)
        .ok()
        .and_then(|v| v.try_into().ok())
        .ok_or(Issue::manifest())?;
    if STANDARD.encode(digest) != encoded {
        return Err(Issue::manifest());
    }
    Ok(FileSpec {
        name: name.to_owned(),
        size,
        digest,
    })
}
pub(super) fn manifest(
    bytes: &[u8],
    expected: Option<&str>,
    platform: &Platform,
) -> Outcome<Discovery> {
    if bytes.len() > MIB {
        return Err(Issue::manifest());
    }
    let data: Value = serde_yaml::from_slice(bytes).map_err(|_| Issue::manifest())?;
    let version = data["version"].as_str().ok_or(Issue::manifest())?;
    if expected.is_some_and(|e| e != version) {
        return Err(Issue::manifest());
    }
    let Some(ver) = stable(version) else {
        return if Version::parse(version).is_ok() {
            Ok(Discovery::Unpublished)
        } else {
            Err(Issue::manifest())
        };
    };
    if ver.major < 2 || data["draft"] == true || data["prerelease"] == true {
        return Ok(Discovery::Unpublished);
    }
    if !eligible(version, &platform.current) {
        return Ok(Discovery::Current);
    }
    let name = platform.name(version);
    let files = data["files"].as_array().ok_or(Issue::manifest())?;
    let mut matches = files.iter().filter(|f| f["url"] == name);
    let Some(item) = matches.next() else {
        // 发布记录已列出安装包和清单，此时缺少对应条目不是“已是最新”，应再核对同版备用入口。
        if (expected.is_some() && platform.mode == Mode::Nsis)
            || files.iter().any(|f| {
                f["url"]
                    .as_str()
                    .is_some_and(|s| s.contains(['/', '\\', ':']))
            })
        {
            return Err(Issue::manifest());
        }
        return Ok(Discovery::Unpublished);
    };
    if matches.next().is_some() {
        return Err(Issue::manifest());
    }
    let file = spec(item, &name)?;
    if !data["path"].is_null() && data["path"] != name {
        // 跨平台清单顶层兼容 NSIS，其他平台仍只取本架构精确文件名。
        let setup = super::setup_name(version);
        let base = files.iter().find(|v| v["url"] == setup);
        if platform.mode == Mode::Nsis
            || data["path"] != setup
            || base.is_none()
            || (!data["sha512"].is_null() && data["sha512"] != base.unwrap()["sha512"])
        {
            return Err(Issue::manifest());
        }
    } else if !data["sha512"].is_null() && data["sha512"] != item["sha512"] {
        return Err(Issue::manifest());
    }
    let mut item_offer = offer(version, platform, Some(file), &data, None);
    // latest/download 的单独回退仍可供手动升级，但不能充当正式发布的第二份证据。
    item_offer.confirmed_release = expected == Some(version)
        && data["draft"] == false
        && data["prerelease"] == false
        && data["path"] == name
        && data["sha512"] == item["sha512"];
    Ok(Discovery::Available(item_offer))
}
fn offer(
    version: &str,
    platform: &Platform,
    file: Option<FileSpec>,
    info: &Value,
    github: Option<&Value>,
) -> Offer {
    let mut state = json!({"status":"available","latestVersion":version,
        "releaseUrl":format!("{RELEASES}/tag/v{version}"),
        "downloadUrl":format!("{RELEASES}/download/v{version}/{}",platform.name(version))});
    let release = github.unwrap_or(&Value::Null);
    let name = info["releaseName"]
        .as_str()
        .or_else(|| release["name"].as_str())
        .map(|v| text(v, 256))
        .filter(|n| !n.is_empty());
    state["releaseName"] = json!(name.unwrap_or_else(|| format!("v{version}")));
    state["releaseNotes"] = json!(notes(if info["releaseNotes"].is_null() {
        &release["body"]
    } else {
        &info["releaseNotes"]
    }));
    if let Some(date) = info["releaseDate"]
        .as_str()
        .or_else(|| release["published_at"].as_str())
        .filter(|d| chrono::DateTime::parse_from_rfc3339(d).is_ok())
    {
        state["releaseDate"] = json!(date);
    }
    Offer {
        version: version.into(),
        file,
        state,
        confirmed_release: false,
    }
}

fn retry_after(headers: &header::HeaderMap) -> Duration {
    let now = SystemTime::now();
    let mut wait = Duration::ZERO;
    if let Some(raw) = headers
        .get(header::RETRY_AFTER)
        .and_then(|v| v.to_str().ok())
    {
        wait = raw
            .parse::<u64>()
            .map(Duration::from_secs)
            .ok()
            .or_else(|| {
                httpdate::parse_http_date(raw)
                    .ok()?
                    .duration_since(now)
                    .ok()
            })
            .unwrap_or_default();
    }
    if headers
        .get("x-ratelimit-remaining")
        .is_some_and(|v| v == "0")
        && let Some(secs) = headers
            .get("x-ratelimit-reset")
            .and_then(|v| v.to_str().ok()?.parse::<u64>().ok())
    {
        wait = wait.max(
            Duration::from_secs(secs).saturating_sub(
                now.duration_since(SystemTime::UNIX_EPOCH)
                    .unwrap_or_default(),
            ),
        );
    }
    wait.min(Duration::from_secs(86400))
}
#[derive(Default)]
struct Cache {
    blocked: HashMap<String, Instant>,
    releases: HashMap<String, HashMap<String, u64>>,
    api_first: bool,
}
#[derive(Default)]
pub(super) struct Feed {
    client: OnceLock<Client>,
    cache: Mutex<Cache>,
    #[cfg(test)]
    pub fixture: Option<Url>,
    #[cfg(test)]
    pub idle: Option<Duration>,
}
impl Feed {
    pub fn idle(&self) -> Duration {
        #[cfg(test)]
        if let Some(idle) = self.idle {
            return idle;
        }
        Duration::from_secs(60)
    }
    fn http(&self) -> Outcome<Client> {
        if let Some(client) = self.client.get() {
            return Ok(client.clone());
        }
        let builder = Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .referer(false)
            .retry(reqwest::retry::never())
            .no_gzip()
            .connect_timeout(Duration::from_secs(20))
            .pool_max_idle_per_host(2)
            .pool_idle_timeout(Duration::from_secs(60));
        #[cfg(test)]
        let builder = builder.no_proxy();
        let client = builder.build().map_err(|_| Issue::network())?;
        let _ = self.client.set(client.clone());
        Ok(client)
    }
    async fn request(
        &self,
        raw: &str,
        json: bool,
        range: Option<&str>,
        streaming: bool,
    ) -> Outcome<Response> {
        let mut url = Url::parse(raw).map_err(|_| Issue::manifest())?;
        let client = self.http()?;
        for _ in 0..=5 {
            if !trusted(&url) {
                return Err(Issue::manifest());
            }
            let host = url.host_str().ok_or(Issue::manifest())?.to_owned();
            if let Some(until) = self
                .cache
                .lock()
                .blocked
                .get(&host)
                .copied()
                .filter(|v| *v > Instant::now())
            {
                return Err(Issue {
                    retry: until.saturating_duration_since(Instant::now()),
                    ..Issue::network()
                });
            }
            #[cfg(not(test))]
            let target = url.clone();
            #[cfg(test)]
            let target = {
                let Some(mut local) = self
                    .fixture
                    .clone()
                    .filter(|v| v.scheme() == "http" && v.host_str() == Some("127.0.0.1"))
                else {
                    return Err(Issue::network());
                };
                local.set_path(url.path());
                local.set_query(url.query());
                local
            };
            let mut req = client
                .get(target)
                .header(
                    header::USER_AGENT,
                    concat!("PhuketSwitch/", env!("CARGO_PKG_VERSION")),
                )
                .header(
                    header::ACCEPT,
                    if json {
                        "application/vnd.github+json"
                    } else {
                        "application/octet-stream"
                    },
                )
                .header(header::CACHE_CONTROL, "no-store")
                .header(header::ACCEPT_ENCODING, "identity");
            if let Some(value) = range {
                req = req.header(header::RANGE, value);
            }
            let idle = if streaming {
                self.idle()
            } else {
                self.idle().min(Duration::from_secs(30))
            };
            let res = timeout(idle, req.send())
                .await
                .map_err(|_| Issue::network())?
                .map_err(|_| Issue::network())?;
            let code = res.status().as_u16();
            if matches!(code, 301 | 302 | 303 | 307 | 308) {
                let next = res
                    .headers()
                    .get(header::LOCATION)
                    .and_then(|v| v.to_str().ok())
                    .filter(|s| !s.contains('\\'))
                    .ok_or(Issue::manifest())?;
                url = url.join(next).map_err(|_| Issue::manifest())?;
                continue;
            }
            if code != 200 && !(code == 206 && range.is_some()) {
                let delay = retry_after(res.headers());
                if !delay.is_zero() {
                    self.cache
                        .lock()
                        .blocked
                        .insert(host, Instant::now() + delay);
                }
                return Err(Issue {
                    status: code,
                    retry: delay,
                    ..Issue::network()
                });
            }
            if res
                .headers()
                .get(header::CONTENT_ENCODING)
                .is_some_and(|v| v != "identity")
            {
                return Err(Issue::new(Kind::Content));
            }
            if streaming {
                let mime = res
                    .headers()
                    .get(header::CONTENT_TYPE)
                    .and_then(|v| v.to_str().ok())
                    .unwrap_or_default()
                    .to_ascii_lowercase();
                if mime.contains("text/") || mime.contains("json") || mime.contains("xml") {
                    return Err(Issue::new(Kind::Content));
                }
            }
            return Ok(res);
        }
        Err(Issue::manifest())
    }
    async fn small(&self, url: &str, json: bool, limit: usize) -> Outcome<Vec<u8>> {
        let job = async {
            let mut res = self.request(url, json, None, false).await?;
            if res.content_length().is_some_and(|n| n > limit as u64) {
                return Err(Issue::manifest());
            }
            let mut data = Vec::new();
            while let Some(chunk) = timeout(self.idle().min(Duration::from_secs(30)), res.chunk())
                .await
                .map_err(|_| Issue::network())?
                .map_err(|_| Issue::network())?
            {
                if chunk.len() > limit - data.len() {
                    return Err(Issue::manifest());
                }
                data.extend_from_slice(&chunk);
            }
            Ok(data)
        };
        timeout(Duration::from_secs(120), job)
            .await
            .map_err(|_| Issue::network())?
    }
    async fn release(&self, expected: Option<&str>) -> Outcome<Option<(String, Value)>> {
        let url = if let Some(v) = expected {
            format!("{API}/tags/v{v}")
        } else {
            format!("{API}/latest")
        };
        let meta: Value = serde_json::from_slice(&self.small(&url, true, MIB).await?)
            .map_err(|_| Issue::manifest())?;
        let tag = meta["tag_name"].as_str().ok_or(Issue::manifest())?;
        let version = tag.strip_prefix('v').unwrap_or(tag);
        if stable(version).is_none_or(|v| v.major < 2)
            || meta["draft"] == true
            || meta["prerelease"] == true
        {
            return Ok(None);
        }
        if expected.is_some_and(|v| v != version) {
            return Err(Issue::manifest());
        }
        let mut ids = HashMap::new();
        for row in meta["assets"].as_array().ok_or(Issue::manifest())? {
            let Some(name) = row["name"].as_str() else {
                continue;
            };
            if name.len() > 200 || (!name.starts_with("Phuket.Switch.Native.") && name != MANIFEST)
            {
                continue;
            }
            if let Some(raw) = row["browser_download_url"].as_str()
                && raw != format!("{RELEASES}/download/{tag}/{name}")
            {
                return Err(Issue::manifest());
            }
            let id = row["id"].as_u64().unwrap_or_default();
            if ids.insert(name.to_owned(), id).is_some() {
                return Err(Issue::manifest());
            }
        }
        let version = version.to_owned();
        let mut cache = self.cache.lock();
        if cache.releases.len() >= 4 {
            cache.releases.clear();
        }
        cache.releases.insert(version.clone(), ids);
        Ok(Some((version, meta)))
    }
    fn listed(&self, version: &str, name: &str) -> bool {
        self.cache
            .lock()
            .releases
            .get(version)
            .is_some_and(|map| map.contains_key(name))
    }
    async fn asset_url(&self, version: &str, name: &str, via_api: bool) -> Outcome<String> {
        if stable(version).is_none_or(|v| v.major < 2)
            || name.contains(['\\', '/', ':', '?', '#', '%'])
        {
            return Err(Issue::manifest());
        }
        if !via_api {
            return Ok(format!("{RELEASES}/download/v{version}/{name}"));
        }
        if !self.cache.lock().releases.contains_key(version)
            && self.release(Some(version)).await?.is_none()
        {
            return Err(Issue::manifest());
        }
        let id = self
            .cache
            .lock()
            .releases
            .get(version)
            .and_then(|items| items.get(name))
            .copied()
            .filter(|n| *n > 0)
            .ok_or(Issue::manifest())?;
        Ok(format!("{API}/assets/{id}"))
    }
    async fn metadata_asset<T>(
        &self,
        version: &str,
        name: &str,
        limit: usize,
        decode: impl Fn(Vec<u8>) -> Outcome<T>,
    ) -> Outcome<T> {
        let via_api = self.cache.lock().api_first;
        let mut first = None;
        for api in [via_api, !via_api] {
            let result = async {
                let url = self.asset_url(version, name, api).await?;
                // 200 也可能是网关的 HTML、截断的 YAML 或旧清单。解析和版本校验都通过才算命中。
                decode(self.small(&url, false, limit).await?)
            }
            .await;
            match result {
                Ok(data) => {
                    self.cache.lock().api_first = api;
                    return Ok(data);
                }
                Err(e) if first.is_none() => first = Some(e),
                Err(e) => return Err(e.prefer(first.unwrap())),
            }
        }
        Err(Issue::network())
    }
    pub async fn latest(&self, platform: &Platform) -> Outcome<Discovery> {
        {
            let mut c = self.cache.lock();
            c.releases.clear();
            c.api_first = false;
        }
        let (version, release) = match self.release(None).await {
            Ok(Some(data)) => data,
            Ok(None) => return Ok(Discovery::Unpublished),
            Err(api_error) => {
                // GitHub 的 latest/download 本身只定位正式发布，仍须通过相同原生清单检查。
                let url = format!("{RELEASES}/latest/download/{MANIFEST}");
                return match self.small(&url, false, MIB).await {
                    Ok(bytes) => manifest(&bytes, None, platform),
                    Err(e) if e.status == 404 && api_error.status == 404 => {
                        Ok(Discovery::Unpublished)
                    }
                    Err(e) => Err(e.prefer(api_error)),
                };
            }
        };
        let name = platform.name(&version);
        if !self.listed(&version, &name) {
            return Ok(Discovery::Unpublished);
        }
        if !eligible(&version, &platform.current) {
            return Ok(Discovery::Current);
        }
        let manual = || {
            Discovery::Available(offer(
                &version,
                platform,
                None,
                &Value::Null,
                Some(&release),
            ))
        };
        if !self.listed(&version, MANIFEST) {
            return Ok(if platform.mode == Mode::Nsis {
                Discovery::Unpublished
            } else {
                manual()
            });
        }
        let discovery = self
            .metadata_asset(&version, MANIFEST, MIB, |bytes| {
                manifest(&bytes, Some(&version), platform)
            })
            .await?;
        match discovery {
            Discovery::Available(mut item) => {
                item.confirmed_release &= release["draft"] == false
                    && release["prerelease"] == false
                    && release["tag_name"] == format!("v{version}")
                    && self
                        .cache
                        .lock()
                        .releases
                        .get(&version)
                        .is_some_and(|assets| {
                            [name.as_str(), MANIFEST]
                                .iter()
                                .all(|key| assets.get(*key).is_some_and(|id| *id > 0))
                        });
                if item.state["releaseNotes"] == "" {
                    item.state["releaseNotes"] = json!(notes(&release["body"]));
                }
                if item.state["releaseName"] == format!("v{version}")
                    && let Some(s) = release["name"].as_str().filter(|s| !s.trim().is_empty())
                {
                    item.state["releaseName"] = json!(text(s, 256));
                }
                if item.state["releaseDate"].is_null()
                    && let Some(date) = release["published_at"]
                        .as_str()
                        .filter(|d| chrono::DateTime::parse_from_rfc3339(d).is_ok())
                {
                    item.state["releaseDate"] = json!(date);
                }
                Ok(Discovery::Available(item))
            }
            Discovery::Unpublished if platform.mode != Mode::Nsis => Ok(manual()),
            result => Ok(result),
        }
    }
    pub async fn blockmap<T>(
        &self,
        version: &str,
        parse: impl Fn(&[u8]) -> Option<T>,
    ) -> Outcome<(T, Vec<u8>)> {
        self.metadata_asset(
            version,
            &format!("{}.blockmap", super::setup_name(version)),
            4 * MIB,
            // 在入口选定前校验。解析失败可以尝试同一正式版附件的另一入口，不重发安装包。
            |bytes| {
                let table = parse(&bytes).ok_or_else(Issue::manifest)?;
                Ok((table, bytes))
            },
        )
        .await
    }
    pub async fn binary(
        &self,
        version: &str,
        platform: &Platform,
        spec: &FileSpec,
        range: Option<&str>,
    ) -> Outcome<Response> {
        if !eligible(version, &platform.current) || platform.name(version) != spec.name {
            return Err(Issue::manifest());
        }
        let primary = self.cache.lock().api_first;
        let mut first = None;
        for api in [primary, !primary] {
            let result = async {
                let url = self.asset_url(version, &spec.name, api).await?;
                self.request(&url, false, range, true).await
            }
            .await;
            match result {
                Ok(res) => {
                    self.cache.lock().api_first = api;
                    return Ok(res);
                }
                Err(e) if e.status == 416 => return Err(e),
                Err(e) if first.is_none() => first = Some(e),
                Err(e) => return Err(e.prefer(first.unwrap())),
            }
        }
        Err(Issue::network())
    }
    pub fn interrupted(&self) {
        let mut c = self.cache.lock();
        c.api_first = !c.api_first;
    }
}
