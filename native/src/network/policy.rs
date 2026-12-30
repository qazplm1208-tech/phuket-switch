//! 只用已经配置的出口。代理来源、凭据和网卡指纹不进入诊断数据。
use super::{Core, Error, Result, platform};
use crate::now;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    net::IpAddr,
    time::{Duration, Instant},
};
use url::Url;

#[derive(Clone, Copy, Default, Deserialize, Serialize, PartialEq, Eq, Debug)]
#[serde(rename_all = "kebab-case")]
pub(super) enum Mode {
    #[default]
    Inherit,
    Direct,
    Proxy,
    Auto,
}

#[derive(Clone, Copy, Default, Deserialize, Serialize, PartialEq, Eq, Debug)]
#[serde(rename_all = "kebab-case")]
pub(super) enum BypassMode {
    #[default]
    PhysicalNic,
    SkipProxy,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub(super) enum Lane {
    Direct,
    Proxy,
}
impl Lane {
    pub fn other(self) -> Self {
        if self == Self::Direct {
            Self::Proxy
        } else {
            Self::Direct
        }
    }
}
#[derive(Clone, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct Bypass {
    pub enabled: bool,
    pub mode: BypassMode,
    pub interface_name: String,
    pub dns_servers: Vec<String>,
}
impl Bypass {
    pub fn physical(&self) -> bool {
        self.enabled && self.mode == BypassMode::PhysicalNic
    }
    pub fn from_db(core: &Core) -> Result<Self> {
        Self::from_stored(core.db.get("directBypass")?)
    }
    fn from_stored(data: Value) -> Result<Self> {
        if data.is_null() {
            return Ok(Self::default());
        }
        Self::default().patch(data)
    }
    pub fn patch(&self, patch: Value) -> Result<Self> {
        let mut base = json!(self);
        for (k, v) in patch
            .as_object()
            .ok_or_else(|| Error::bad("直连配置必须是对象。"))?
        {
            base[k] = v.clone();
        }
        let mut config: Self =
            serde_json::from_value(base).map_err(|_| Error::bad("直连配置字段或类型不正确。"))?;
        if config.interface_name.encode_utf16().count() > 128
            || config.interface_name.chars().any(char::is_control)
        {
            return Err(Error::bad(
                "网卡名不能包含控制字符，且不得超过 128 个字符。",
            ));
        }
        config.interface_name = config.interface_name.trim().to_owned();
        if config.dns_servers.len() > 4
            || config
                .dns_servers
                .iter()
                .any(|s| s.len() > 64 || s.parse::<IpAddr>().is_err())
        {
            return Err(Error::bad(
                "最多指定 4 个 DNS 服务器，且必须是 IPv4 或 IPv6 地址。",
            ));
        }
        Ok(config)
    }
    pub fn label(&self) -> &'static str {
        if self.physical() {
            "物理网卡直连（按已有设置）"
        } else {
            "系统路由直连（可能经过 TUN）"
        }
    }
}

#[derive(Clone, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct Config {
    pub mode: Mode,
    pub allow_direct: bool,
    pub allow_proxy: bool,
    pub proxy_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub preselect: Option<bool>,
}
impl Config {
    fn from_stored(value: Value) -> Result<Self> {
        if value.is_null() {
            return Ok(Self::default());
        }
        Self::parse(value)
    }
    pub fn parse(value: Value) -> Result<Self> {
        if value.get("proxyId").is_none() || value.get("preselect").is_some_and(|v| !v.is_boolean())
        {
            return Err(Error::bad("请提供代理标识或空值，预选开关必须是布尔值。"));
        }
        let cfg: Self = serde_json::from_value(value)
            .map_err(|_| Error::bad("网络选路配置字段或类型不正确。"))?;
        if cfg.proxy_id.as_deref().is_some_and(|s| {
            s.len() != 24
                || !s
                    .bytes()
                    .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
        }) {
            return Err(Error::bad("代理标识无效，请重新诊断。"));
        }
        match cfg.mode {
            Mode::Direct if !cfg.allow_direct => Err(Error::bad("请先确认直连路径。")),
            Mode::Proxy if !cfg.allow_proxy => Err(Error::bad("请先确认已有代理。")),
            Mode::Auto if !cfg.allow_proxy || !cfg.allow_direct => {
                Err(Error::bad("自动择优需要明确允许两个出口。"))
            }
            _ => Ok(cfg),
        }
    }
    pub fn checked(mut self, previous: &Self, exit: &Exit) -> Result<Self> {
        let only_switch = self.preselect.is_some()
            && self.preselect.unwrap_or(true) != previous.preselect.unwrap_or(true)
            && self.mode == previous.mode
            && self.proxy_id == previous.proxy_id
            && self.allow_direct == previous.allow_direct
            && self.allow_proxy == previous.allow_proxy;
        self.preselect = Some(self.preselect.or(previous.preselect).unwrap_or(true));
        if only_switch {
            return Ok(self);
        }
        if exit.required && matches!(self.mode, Mode::Direct | Mode::Auto) {
            return Err(Error::conflict(
                "当前服务有强制代理策略，已禁止直连和自动择优。",
            ));
        }
        self.allow_proxy = matches!(self.mode, Mode::Proxy | Mode::Auto);
        self.allow_direct = matches!(self.mode, Mode::Direct | Mode::Auto);
        if !self.allow_proxy {
            self.proxy_id = None;
        } else if exit.id.is_none() || self.proxy_id != exit.id {
            return Err(Error::conflict(
                "已配置的代理不存在或已变化，请重新诊断并确认。",
            ));
        }
        Ok(self)
    }
}
pub(super) fn web_url(raw: &str) -> Option<Url> {
    let (scheme, tail) = raw.split_once("://")?;
    if !matches!(scheme.to_ascii_lowercase().as_str(), "http" | "https")
        || raw
            .chars()
            .any(|c| c == '\\' || c.is_whitespace() || c.is_control())
        || tail
            .split(['/', '?', '#'])
            .next()
            .is_none_or(|s| s.is_empty() || s.contains('@'))
    {
        return None;
    }
    let url = Url::parse(raw).ok()?;
    (url.has_host()
        && url.username().is_empty()
        && url.password().is_none()
        && url.port() != Some(0))
    .then_some(url)
}
pub(super) fn origin(url: &Url) -> String {
    url.origin().ascii_serialization()
}
pub(super) fn target(core: &Core) -> Result<Url> {
    let mut url = web_url(&core.base_url).ok_or_else(|| Error::bad("当前服务地址无效。"))?;
    url.set_path("/");
    url.set_query(None);
    url.set_fragment(None);
    Ok(url)
}
pub(super) fn host(url: &Url) -> &str {
    url.host_str()
        .unwrap_or("")
        .trim_matches(['[', ']'])
        .trim_end_matches('.')
}
pub(super) fn authority(url: &Url) -> String {
    format!(
        "{}:{}",
        url.host_str().unwrap_or(""),
        url.port_or_known_default().unwrap_or_default()
    )
}
pub(super) fn loopback(url: &Url) -> bool {
    let h = host(url);
    h == "localhost"
        || h.ends_with(".localhost")
        || h.parse::<IpAddr>()
            .is_ok_and(|ip| ip.to_canonical().is_loopback())
}
pub(super) fn local_name(h: &str) -> bool {
    !h.contains('.')
        || [
            "local",
            "localhost",
            "internal",
            "lan",
            "home",
            "home.arpa",
            "localdomain",
        ]
        .iter()
        .any(|suffix| {
            h.strip_suffix(*suffix)
                .is_some_and(|left| left.ends_with('.'))
        })
}
fn proxy_url(raw: &str) -> Option<Url> {
    let raw = raw.trim();
    if raw.is_empty()
        || raw
            .chars()
            .any(|c| c.is_whitespace() || c.is_control() || c == '\\')
    {
        return None;
    }
    let url = Url::parse(&if raw.contains("://") {
        raw.to_owned()
    } else {
        format!("http://{raw}")
    })
    .ok()?;
    (matches!(url.scheme(), "http" | "https")
        && url.has_host()
        && url.port() != Some(0)
        && url.path() == "/"
        && url.query().is_none()
        && url.fragment().is_none())
    .then_some(url)
}
pub(super) fn bypasses(url: &Url, list: &str) -> bool {
    if loopback(url) {
        return true;
    }
    let h = host(url);
    let ip = h.parse::<IpAddr>().ok();
    list.to_ascii_lowercase()
        .split(|c: char| c == ',' || c == ';' || c.is_whitespace())
        .any(|entry| {
            if entry.is_empty() {
                return false;
            }
            if entry == "*" || entry == "<local>" && !h.contains('.') && ip.is_none() {
                return true;
            }
            if let Some((network, bits)) = entry.split_once('/') {
                return match (ip, network.parse::<IpAddr>(), bits.parse::<u32>()) {
                    (Some(IpAddr::V4(x)), Ok(IpAddr::V4(y)), Ok(n @ 0..=32)) => {
                        (u32::from(x) ^ u32::from(y)).leading_zeros() >= n
                    }
                    (Some(IpAddr::V6(x)), Ok(IpAddr::V6(y)), Ok(n @ 0..=128)) => {
                        (u128::from(x) ^ u128::from(y)).leading_zeros() >= n
                    }
                    _ => false,
                };
            }
            let pattern = if entry.parse::<IpAddr>().is_ok() {
                entry
            } else if let Some((name, p)) = entry
                .rsplit_once(':')
                .filter(|(_, p)| p.bytes().all(|b| b.is_ascii_digit()))
            {
                if p.parse::<u16>().ok() != url.port_or_known_default() {
                    return false;
                }
                name
            } else {
                entry
            };
            let suffix = pattern
                .trim_matches(['[', ']'])
                .trim_start_matches("*.")
                .trim_start_matches('.')
                .trim_end_matches('.');
            if let Some(ip) = ip {
                return suffix.parse::<IpAddr>() == Ok(ip);
            }
            !suffix.is_empty()
                && (h == suffix
                    || h.strip_suffix(suffix)
                        .is_some_and(|prefix| prefix.ends_with('.')))
        })
}

#[derive(Default, Clone)]
pub(super) struct Settings {
    pub env_http: String,
    pub env_https: String,
    pub env_all: String,
    pub snapshot: String,
    pub no_proxy: String,
    pub server: Option<String>,
    pub bypass: String,
    pub management_port: Option<u16>,
}
#[derive(Clone)]
pub(super) struct Exit {
    pub proxy: Option<Url>,
    pub id: Option<String>,
    pub label: Option<String>,
    pub required: bool,
    pub excluded: bool,
    pub unsafe_route: bool,
    pub unavailable: &'static str,
}
impl Default for Exit {
    fn default() -> Self {
        Self {
            proxy: None,
            id: None,
            label: None,
            required: false,
            excluded: false,
            unsafe_route: false,
            unavailable: "尚未检测代理。",
        }
    }
}
impl Settings {
    // 第三方源的系统代理与例外清单可能独立于主服务变化。只在进程内比较，不输出配置。
    pub fn inherited_scope(&self, port: u16) -> [u8; 32] {
        let mut hash = Sha256::new();
        for value in [
            &self.env_http,
            &self.env_https,
            &self.env_all,
            &self.snapshot,
            &self.no_proxy,
            &self.bypass,
        ] {
            hash.update(value.len().to_le_bytes());
            hash.update(value.as_bytes());
        }
        hash.update(port.to_le_bytes());
        hash.update(self.management_port.unwrap_or_default().to_le_bytes());
        if let Some(server) = &self.server {
            hash.update([1]);
            hash.update(server.as_bytes());
        }
        hash.finalize().into()
    }

    pub fn discover(&self, target: &Url, port: u16) -> Exit {
        let mut found = Exit::default();
        if bypasses(target, &self.no_proxy) {
            found.excluded = true;
            found.unavailable = "当前服务命中代理例外规则。";
            return found;
        }
        let raw = [
            if target.scheme() == "https" {
                self.env_https.as_str()
            } else {
                ""
            },
            &self.env_http,
            &self.env_all,
        ]
        .into_iter()
        .find(|s| !s.is_empty());
        let env = raw.and_then(proxy_url);
        let snapshot = proxy_url(&self.snapshot);
        found.required = raw.is_some() && (env.is_none() || env != snapshot);
        let proxy = if found.required {
            env
        } else if let Some(server) = &self.server {
            if bypasses(target, &self.bypass) {
                found.excluded = true;
                found.unavailable = "当前服务命中系统代理例外规则。";
                return found;
            }
            let prefix = format!("{}=", target.scheme());
            let entries = server.split(';').map(str::trim);
            entries
                .clone()
                .find(|s| s.to_ascii_lowercase().starts_with(&prefix))
                .map(|s| &s[prefix.len()..])
                .or_else(|| {
                    entries
                        .into_iter()
                        .find(|s| !s.is_empty() && !s.contains('='))
                })
                .and_then(proxy_url)
        } else {
            snapshot
        };
        let Some(proxy) = proxy else {
            found.unavailable = if found.required {
                "强制代理未就绪或协议不支持。"
            } else {
                "未检测到已配置的 HTTP(S) 代理。"
            };
            return found;
        };
        let proxy_port = proxy.port_or_known_default().unwrap_or_default();
        if [15720, 15722, port, self.management_port.unwrap_or_default()].contains(&proxy_port)
            || (host(&proxy) == host(target)
                && proxy.port_or_known_default() == target.port_or_known_default())
        {
            found.unsafe_route = true;
            found.unavailable = "代理指向本程序监听端口或服务自身，已阻止回环。";
            return found;
        }
        found.id = Some(hex::encode(
            &Sha256::digest(origin(&proxy).as_bytes())[..12],
        ));
        found.label = Some(format!(
            "{} · {} · {}",
            if found.required {
                "环境代理"
            } else {
                "系统代理"
            },
            if loopback(&proxy) {
                "本机"
            } else {
                "已隐藏地址"
            },
            proxy.scheme().to_ascii_uppercase()
        ));
        found.proxy = Some(proxy);
        found.unavailable = "代理地址已变化，请重新诊断并确认。";
        found
    }
}

pub(super) struct Policy {
    pub target: Url,
    pub config: Config,
    pub bypass: Bypass,
    pub exit: Exit,
    pub net: platform::Identity,
    pub settings: Settings,
    pub local_port: u16,
}
impl Policy {
    pub fn read(core: &Core, target: &Url, force: bool) -> Result<Self> {
        Self::load(core, target, core.network.0.environment.snapshot(force))
    }
    pub fn cached(core: &Core, target: &Url) -> Result<Self> {
        Self::load(core, target, core.network.0.environment.cached())
    }
    fn load(
        core: &Core,
        target: &Url,
        (settings, net): (Settings, platform::Identity),
    ) -> Result<Self> {
        let ((config, bypass), settings_value) = core.db.policy_snapshot(|routing, direct| {
            Ok((Config::from_stored(routing)?, Bypass::from_stored(direct)?))
        })?;
        let local_port = settings_value["port"]
            .as_u64()
            .and_then(|v| v.try_into().ok())
            .unwrap_or(15722);
        let exit = settings.discover(target, local_port);
        Ok(Self {
            target: target.clone(),
            config,
            bypass,
            exit,
            net,
            settings,
            local_port,
        })
    }
    pub fn approved(&self) -> bool {
        self.exit.proxy.is_some()
            && (matches!(self.config.mode, Mode::Direct | Mode::Inherit)
                || self.config.proxy_id == self.exit.id)
    }
    pub fn direct_allowed(&self) -> bool {
        !self.exit.required && self.config.mode != Mode::Proxy
    }
    pub fn compare_doh(&self) -> bool {
        !self.exit.required
            && self.approved()
            && ((self.config.allow_proxy && self.config.proxy_id == self.exit.id)
                || self.config.mode == Mode::Inherit && !self.bypass.enabled)
    }
    pub fn preselection_enabled(&self) -> bool {
        if self.config.preselect == Some(false) {
            return false;
        }
        #[cfg(test)]
        if host(&self.target) == "service.native.invalid" && self.net.fingerprint.is_some() {
            return true;
        }
        origin(&self.target) == crate::BASE_URL
    }
    pub fn can_preselect(&self, lane: Lane) -> bool {
        if !self.preselection_enabled() {
            return false;
        }
        match lane {
            Lane::Direct => {
                self.direct_allowed()
                    && (self.config.mode != Mode::Inherit
                        || self.bypass.enabled
                        || self.exit.excluded
                        || self.exit.proxy.is_none()
                            && !self.exit.unsafe_route
                            && self.settings.server.is_none()
                            && self.settings.snapshot.is_empty())
            }
            Lane::Proxy => self.approved() && (self.compare_doh() || self.exit.required),
        }
    }
    fn preferred(&self) -> Lane {
        if self.bypass.enabled || !self.approved() {
            Lane::Direct
        } else {
            Lane::Proxy
        }
    }
    pub fn route(&self, history: &History) -> Decision {
        let cfg = &self.config;
        let exit = &self.exit;
        let blocked = |reason: &str| Decision {
            active: "blocked",
            lane: None,
            reason: reason.to_owned(),
        };
        let choice = |lane: Lane, reason: &str| Decision {
            active: if lane == Lane::Direct {
                "direct"
            } else {
                "proxy"
            },
            lane: Some(lane),
            reason: reason.to_owned(),
        };
        if exit.required {
            return if self.approved() && cfg.mode != Mode::Direct {
                choice(Lane::Proxy, "当前服务受强制代理策略约束，未尝试直连。")
            } else {
                blocked("强制代理不可用或授权不匹配，未尝试直连。")
            };
        }
        match cfg.mode {
            Mode::Direct => choice(
                Lane::Direct,
                &format!("仅使用{}，失败时不自动改走代理。", self.bypass.label()),
            ),
            Mode::Proxy if !self.approved() => blocked(exit.unavailable),
            Mode::Proxy => choice(Lane::Proxy, "仅使用已确认代理，失败时不直连。"),
            Mode::Auto if !self.approved() => choice(
                Lane::Direct,
                if exit.id.is_some() {
                    "代理地址已变化，仅使用已允许的直连路径，请重新确认代理。"
                } else {
                    "已允许的代理不可用，仅使用已允许的直连路径。"
                },
            ),
            Mode::Auto => choice(
                history.selected.unwrap_or_else(|| self.preferred()),
                history.reason.as_deref().unwrap_or("待完成首次测量。"),
            ),
            Mode::Inherit if !self.bypass.enabled && exit.unsafe_route => blocked(exit.unavailable),
            Mode::Inherit => Decision {
                active: "inherit",
                lane: if self.bypass.enabled || exit.excluded {
                    Some(Lane::Direct)
                } else if self.approved() {
                    Some(Lane::Proxy)
                } else {
                    None
                },
                reason: if self.bypass.enabled {
                    format!("沿用原设置：{}。", self.bypass.label())
                } else if exit.excluded {
                    "沿用原设置：当前服务命中代理例外规则。".into()
                } else {
                    "沿用原设置：跟随系统或客户端路由，实际出口未强制指定。".into()
                },
            },
        }
    }
    pub fn view(&self, history: &History) -> Value {
        let decision = self.route(history);
        json!({"config":self.config,"active":decision.active,"reason":decision.reason,"selectedAt":history.selected_at,
            "proxyId":self.exit.id,"proxyLabel":self.exit.label,"proxyRequired":self.exit.required,
            "proxyExcluded":self.exit.excluded,"directLabel":self.bypass.label()})
    }
}
pub(super) struct Decision {
    pub active: &'static str,
    pub lane: Option<Lane>,
    pub reason: String,
}

#[derive(Default)]
pub(super) struct History {
    pub selected: Option<Lane>,
    pub selected_at: Option<String>,
    pub last_check: Option<Instant>,
    pub reason: Option<String>,
    selected_since: Option<Instant>,
    healthy: [bool; 2],
}
impl History {
    fn select(&mut self, lane: Lane, reason: String) {
        if self.selected != Some(lane) {
            self.selected = Some(lane);
            self.selected_since = Some(Instant::now());
            self.selected_at = Some(now());
        }
        self.reason = Some(reason);
    }
    pub fn record(&mut self, policy: &Policy, direct: Option<u64>, proxy: Option<u64>) {
        self.last_check = Some(Instant::now());
        if policy.config.mode != Mode::Auto {
            return;
        }
        self.healthy = [direct.is_some(), proxy.is_some()];
        let held = self
            .selected_since
            .is_some_and(|t| t.elapsed() < Duration::from_secs(300));
        let (lane, reason) = choose(
            direct,
            proxy,
            self.selected.unwrap_or_else(|| policy.preferred()),
            held,
        );
        self.select(lane, reason);
    }
    pub fn unavailable(&mut self, lane: Lane) {
        if self.selected != Some(lane) || !self.healthy[lane as usize] {
            return;
        }
        self.healthy[lane as usize] = false;
        if self.healthy[lane.other() as usize] {
            self.select(
                lane.other(),
                "原出口连接失败，后续请求使用最近检测通过的另一条授权线路。".to_owned(),
            );
        }
    }
}
pub(super) fn choose(d: Option<u64>, p: Option<u64>, prev: Lane, held: bool) -> (Lane, String) {
    match (d, p) {
        (None, None) => (
            prev,
            "两个出口均未确认可用，保留原允许出口，未切线。".into(),
        ),
        (None, Some(_)) => (Lane::Proxy, "仅已有代理的 API 入口可达。".into()),
        (Some(_), None) => (Lane::Direct, "仅直连路径的 API 入口可达。".into()),
        (Some(d), Some(p)) => {
            let diff = d.abs_diff(p);
            let faster = if d < p { Lane::Direct } else { Lane::Proxy };
            if diff < 80 || diff.saturating_mul(5) < d.max(p) {
                (
                    prev,
                    "API 平均延迟差距小于 80 ms 或 20%，保留当前出口。".into(),
                )
            } else if held && prev != faster {
                (
                    prev,
                    "当前出口仍可用，5 分钟保持期内不因速度波动切换。".into(),
                )
            } else {
                (
                    faster,
                    format!(
                        "{}访问 API 平均快 {diff} ms。",
                        if faster == Lane::Direct {
                            "直连路径"
                        } else {
                            "已有代理"
                        }
                    ),
                )
            }
        }
    }
}

#[cfg(test)]
mod policy_snapshot_tests {
    use super::*;

    #[test]
    fn each_committed_policy_requires_the_proxy_and_invalid_inputs_remain_denied() {
        let dir = tempfile::tempdir().unwrap();
        let core = Core::isolated(dir.path()).unwrap();
        let url = Url::parse("http://service.native.invalid/").unwrap();
        // 本例只检查出口决策，不建立连接。两代均应走代理；旧模式配新绕过才会误选直连。
        let mut env = Settings {
            server: Some("http://127.0.0.1:31023".into()),
            ..Default::default()
        };
        let id = env.discover(&url, 15722).id.unwrap();
        let load =
            |s: &Settings| Policy::load(&core, &url, (s.clone(), platform::Identity::default()));
        for alt in [false, true, false] {
            let config = if alt {
                json!({"mode":"proxy","allowProxy":true,"proxyId":id})
            } else {
                Value::Null
            };
            let bypass = if alt {
                json!({"enabled":true,"mode":"skip-proxy"})
            } else {
                Value::Null
            };
            let settings = if alt {
                json!({"port":31022,"logRequests":false})
            } else {
                json!({"port":"旧格式"})
            };
            core.db
                .set_many(&[
                    ("networkRouting", &config),
                    ("directBypass", &bypass),
                    ("proxySettings", &settings),
                ])
                .unwrap();
            let p = load(&env).unwrap();
            assert_eq!(p.local_port, if alt { 31022 } else { 15722 });
            assert_eq!(p.route(&History::default()).lane, Some(Lane::Proxy));
        }
        env.env_http = env.server.take().unwrap();
        core.db
            .set(
                "networkRouting",
                &json!({"mode":"direct","allowDirect":true}),
            )
            .unwrap();
        let forced = load(&env).unwrap();
        assert!(forced.exit.required && !forced.direct_allowed());
        assert_eq!(forced.route(&History::default()).active, "blocked");
        core.db.set("networkRouting", &json!({})).unwrap();
        core.db
            .set("proxySettings", &json!({"port":31023}))
            .unwrap();
        let looped = load(&env).unwrap();
        assert!(looped.exit.unsafe_route);
        assert_eq!(looped.route(&History::default()).active, "blocked");
        core.db
            .set("networkRouting", &json!({"mode":"direct"}))
            .unwrap();
        assert!(load(&env).is_err());
        core.db.set("networkRouting", &json!({})).unwrap();
        core.db
            .set("directBypass", &json!({"dnsServers":["错误"]}))
            .unwrap();
        assert!(load(&env).is_err());
    }
}
