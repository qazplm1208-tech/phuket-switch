use super::{
    OutputClaims, RateLimiter, TorrentRequest, VERSION, confined, no_links, regular_file,
    safe_segment,
};
use crate::{Error, Result};
use regex::Regex;
use reqwest::header::{self, HeaderMap, HeaderName, HeaderValue};
use std::{io::Read, net::IpAddr, path::PathBuf, time::Duration};
use url::Url;

pub(super) const HELP: &str = "用法：download [选项] HTTP(S)网址、种子文件或磁力链接…
  -i, --input-file 文件     按行读取 UTF-8 清单，忽略空行和以 # 开头的行
  -d, --dir 目录           保存位置，默认当前目录
  -o, --output 文件        单个 HTTP 目标的文件名或指定路径
  --physical-nic           绑定物理网卡（默认），不可用时直接停止
  --skip-proxy             跳过应用代理，保留系统路由；兼容 --system-route
  --interface 网卡         网卡名称或索引
  --dns 地址[,地址]        自定义 DNS，可重复
  --info                   仅探测元数据，不保存文件
  -c, --connections 数量    单个文件 1～16 个连接，默认 4
  -j, --jobs 数量           同时处理 1～8 个目标，默认 3
  --min-chunk-size 字节     启用并行分段的文件大小下限
  --timeout 秒             连接与单次读取超时，默认 20 秒
  --retries 次数           每个分段重试 0～20 次，默认 5 次
  --max-rate 速率          整批共享字节/秒，支持 K、M、G 等后缀
  -H, --header 名称:值     自定义请求头，可重复
  -A, --user-agent 标识    自定义客户端标识
  -e, --referer 来源       设置来源页
  --sha256 摘要 / --md5 摘要  校验完整文件
  --no-resume              重新下载，不续传
  -f, --overwrite          校验成功后才替换已有文件
  --extract                安全解压 ZIP、TAR、TGZ、TAR.GZ、TAR.BZ2、TAR.XZ
  --bt-info / --bt-select  读取种子元数据或选择文件编号、通配符
  --max-peers 数量 / --no-dht / --dht-bootstrap 主机:端口 / --seed-time 秒
  --inspect-routes / --self-check  仅检查网卡或程序能力
  --json / -q, --quiet     JSON 结果或静默运行";

pub(super) enum Target {
    Http(Url),
    Torrent(String),
    Invalid(Error),
}

pub(super) struct Options {
    pub task: TorrentRequest,
    pub connections: usize,
    pub jobs: usize,
    pub min_chunk: u64,
    pub headers: HeaderMap,
    pub filename: Option<String>,
    pub help: bool,
    pub check: bool,
    pub inspect: bool,
    raw: Vec<String>,
    input: Option<PathBuf>,
    output: Option<PathBuf>,
    bt_info: bool,
}

fn invalid() -> Error {
    Error::bad("下载参数无效，请使用 --help 查看用法。")
}

pub(super) fn parse_rate(raw: &str) -> Result<u64> {
    let re = Regex::new(r"(?i)^([0-9]+(?:\.[0-9]+)?)\s*([KMG]?)(?:i?B)?$").expect("限速参数格式");
    let m = re
        .captures(raw.trim())
        .ok_or_else(|| Error::bad("限速格式应为每秒字节数，如 500K 或 1.5MB。"))?;
    let factor = match m[2].to_ascii_uppercase().as_str() {
        "K" => 1024.0,
        "M" => 1048576.0,
        "G" => 1073741824.0,
        _ => 1.0,
    };
    let rate = m[1].parse::<f64>().map_err(|_| invalid())? * factor;
    if !rate.is_finite() || rate < 1.0 || rate >= u64::MAX as f64 {
        return Err(Error::bad("限速须为有效的正数，且至少为每秒 1 字节。"));
    }
    Ok(rate as u64)
}

fn bootstrap(raw: &str) -> Result<(String, u16)> {
    let err = || Error::bad("种子引导节点应为主机:端口，IPv6 地址请加方括号。");
    let url = Url::parse(&format!("udp://{raw}")).map_err(|_| err())?;
    if raw.contains(['@', '/', '\\', '?', '#']) || raw.chars().any(char::is_whitespace) {
        return Err(err());
    }
    Ok((
        url.host_str()
            .ok_or_else(err)?
            .trim_matches(['[', ']'])
            .into(),
        url.port().filter(|&v| v != 0).ok_or_else(err)?,
    ))
}

fn numeric<T: std::str::FromStr>(v: String) -> Result<T> {
    v.parse().map_err(|_| invalid())
}

fn duration(value: String, max: f64, zero: bool) -> Result<Duration> {
    let n = numeric::<f64>(value)?;
    if !n.is_finite() || n < 0.0 || n > max || (!zero && n < 0.000000001) {
        return Err(invalid());
    }
    Ok(Duration::from_secs_f64(n))
}

fn digest(s: String, len: usize) -> Result<String> {
    if s.len() != len || !s.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(Error::bad("预期文件摘要长度或格式不正确。"));
    }
    Ok(s.to_ascii_lowercase())
}

fn header(headers: &mut HeaderMap, name: &str, value: &str) -> Result<()> {
    let name =
        HeaderName::from_bytes(name.as_bytes()).map_err(|_| Error::bad("HTTP 请求头名称无效。"))?;
    if value.chars().any(char::is_control) {
        return Err(Error::bad("HTTP 请求头含有控制字符。"));
    }
    match name.as_str() {
        "range" | "if-range" => return Err(Error::bad("分段范围由下载器管理，不能自定义。")),
        "host" | "content-length" | "transfer-encoding" | "proxy-connection" => {
            return Err(Error::bad("不能覆盖 HTTP 路由或报文边界请求头。"));
        }
        "proxy-authorization" | "connection" | "accept-encoding" => return Ok(()),
        _ => {}
    }
    let mut value =
        HeaderValue::from_str(value.trim()).map_err(|_| Error::bad("HTTP 请求头值无效。"))?;
    value.set_sensitive(true);
    headers.insert(name, value);
    Ok(())
}

impl Options {
    pub fn parse(args: Vec<String>) -> Result<Self> {
        let mut opts = Self {
            task: TorrentRequest {
                source: String::new(),
                root: ".".into(),
                mode: String::new(),
                interface: std::env::var("PHUKET_DIRECT_INTERFACE").unwrap_or_default(),
                dns: vec![],
                info_only: false,
                select: None,
                no_dht: false,
                bootstrap: None,
                max_peers: 24,
                seed_time: Duration::ZERO,
                timeout: Duration::from_secs(20),
                retries: 5,
                resume: true,
                overwrite: false,
                extract: false,
                report_hash: false,
                sha256: None,
                md5: None,
                quiet: false,
                json: false,
                max_rate: None,
                rate_limiter: None,
                claims: OutputClaims::default(),
            },
            connections: 4,
            jobs: 3,
            min_chunk: 256 * 1024,
            headers: HeaderMap::new(),
            filename: None,
            help: false,
            check: false,
            inspect: false,
            raw: Vec::new(),
            input: None,
            output: None,
            bt_info: false,
        };
        let task = &mut opts.task;
        let mut dns = Vec::new();
        let mut headers = Vec::<(String, String)>::new();
        let mut agent = format!("PhuketSwitch-Direct/{VERSION}");
        let mut referer = None;
        let mut iter = args.into_iter();
        while let Some(arg) = iter.next() {
            if arg == "--" {
                opts.raw.extend(iter);
                break;
            }
            if !arg.starts_with('-') || arg == "-" {
                opts.raw.push(arg);
                continue;
            }
            let (flag, mut inline) = if arg.starts_with("--") {
                arg.split_once('=')
                    .map_or((arg.as_str(), None), |(k, v)| (k, Some(v)))
            } else if arg.len() > 2 && arg.is_char_boundary(2) {
                let (flag, rest) = arg.split_at(2);
                (flag, Some(rest.strip_prefix('=').unwrap_or(rest)))
            } else {
                (arg.as_str(), None)
            };
            let mut value = || {
                inline
                    .take()
                    .map(str::to_owned)
                    .or_else(|| iter.next())
                    .ok_or_else(invalid)
            };
            match flag {
                "--help" | "-h" => opts.help = true,
                "--self-check" => opts.check = true,
                "--inspect-routes" => opts.inspect = true,
                "-i" | "--input-file" => opts.input = Some(value()?.into()),
                "-d" | "--dir" => task.root = value()?.into(),
                "-o" | "--output" => opts.output = Some(value()?.into()),
                "--system-route" | "--skip-proxy" | "--physical-nic" => {
                    let mode = if flag == "--physical-nic" {
                        "physical-nic"
                    } else {
                        "skip-proxy"
                    };
                    if !task.mode.is_empty() && task.mode != mode {
                        return Err(Error::bad("物理网卡和系统路由不能同时指定。"));
                    }
                    task.mode = mode.into();
                }
                "--interface" => task.interface = value()?,
                "--dns" => dns.push(value()?),
                "--info" => task.info_only = true,
                "--bt-info" => {
                    opts.bt_info = true;
                    task.info_only = true;
                }
                "--bt-select" => task.select = Some(value()?),
                "--max-peers" => task.max_peers = numeric(value()?)?,
                "--no-dht" => task.no_dht = true,
                "--dht-bootstrap" => task
                    .bootstrap
                    .get_or_insert_with(Vec::new)
                    .push(bootstrap(&value()?)?),
                "--seed-time" => task.seed_time = duration(value()?, 86400.0, true)?,
                "--timeout" => task.timeout = duration(value()?, 600.0, false)?,
                "--retries" => task.retries = numeric(value()?)?,
                "-f" | "--overwrite" => task.overwrite = true,
                "--no-resume" => task.resume = false,
                "-c" | "--connections" => opts.connections = numeric(value()?)?,
                "-j" | "--jobs" => opts.jobs = numeric(value()?)?,
                "--min-chunk-size" => opts.min_chunk = numeric(value()?)?,
                "--max-rate" => task.max_rate = Some(parse_rate(&value()?)?),
                "-H" | "--header" => {
                    let v = value()?;
                    let (name, content) = v
                        .split_once(':')
                        .ok_or_else(|| Error::bad("自定义请求头格式应为名称: 值。"))?;
                    headers.push((name.to_owned(), content.to_owned()));
                }
                "-A" | "--user-agent" => agent = value()?,
                "-e" | "--referer" => referer = Some(value()?),
                "--sha256" => task.sha256 = Some(digest(value()?, 64)?),
                "--md5" => task.md5 = Some(digest(value()?, 32)?),
                "--extract" => task.extract = true,
                "--json" => task.json = true,
                "-q" | "--quiet" => task.quiet = true,
                _ => return Err(invalid()),
            }
            if inline.is_some() {
                return Err(invalid());
            }
        }
        if opts.help || opts.check {
            return Ok(opts);
        }
        if !(1..=16).contains(&opts.connections)
            || !(1..=8).contains(&opts.jobs)
            || !(1..=64).contains(&task.max_peers)
            || task.retries > 20
            || opts.min_chunk == 0
            || task.interface.chars().any(char::is_control)
        {
            return Err(Error::bad(
                "下载连接数、批量任务数、对端数、重试次数、网卡或分段大小无效。",
            ));
        }
        if task.mode.is_empty() {
            task.mode = std::env::var("PHUKET_DIRECT_MODE")
                .ok()
                .filter(|v| !v.is_empty())
                .unwrap_or_else(|| "physical-nic".into());
        }
        if !matches!(task.mode.as_str(), "physical-nic" | "skip-proxy") {
            return Err(Error::bad("PHUKET_DIRECT_MODE 路由模式无效。"));
        }
        if dns.is_empty() {
            dns.push(std::env::var("PHUKET_DIRECT_DNS").unwrap_or_default());
        }
        for addr in dns
            .iter()
            .flat_map(|v| v.split(|c: char| c == ',' || c.is_whitespace()))
            .filter(|v| !v.is_empty())
        {
            let ip = addr
                .parse::<IpAddr>()
                .map_err(|_| Error::bad("DNS 服务器必须是有效的 IP 地址。"))?;
            if ip.is_unspecified()
                || ip.is_multicast()
                || (task.mode == "physical-nic" && ip.is_loopback())
            {
                return Err(Error::bad("DNS 服务器地址不可用于所选线路。"));
            }
            let ip = ip.to_string();
            if !task.dns.contains(&ip) {
                task.dns.push(ip);
            }
        }
        if task.dns.len() > 4 {
            return Err(Error::bad("最多指定四个 DNS 服务器。"));
        }
        header(&mut opts.headers, "user-agent", &agent)?;
        if let Some(value) = referer {
            header(&mut opts.headers, "referer", &value)?;
        }
        for (name, value) in headers {
            header(&mut opts.headers, &name, &value)?;
        }
        opts.headers.insert(
            header::ACCEPT_ENCODING,
            HeaderValue::from_static("identity"),
        );
        task.report_hash = task.json;
        task.resume &= !task.overwrite;
        task.rate_limiter = task.max_rate.map(RateLimiter::new);
        Ok(opts)
    }

    pub fn targets(&mut self) -> Result<Vec<Target>> {
        if let Some(path) = self.input.take() {
            let mut raw = Vec::new();
            regular_file(&path, "rb")?
                .take(4 * 1024 * 1024 + 1)
                .read_to_end(&mut raw)?;
            if raw.len() > 4 * 1024 * 1024 {
                return Err(Error::bad("下载清单不能超过 4 MiB。"));
            }
            let content = std::str::from_utf8(&raw)
                .map_err(|_| Error::bad("下载清单必须使用 UTF-8 编码。"))?;
            self.raw.extend(
                content
                    .trim_start_matches('\u{feff}')
                    .lines()
                    .map(str::trim)
                    .filter(|line| !line.is_empty() && !line.starts_with('#'))
                    .take(4097)
                    .map(str::to_owned),
            );
        }
        if !(1..=4096).contains(&self.raw.len()) {
            return Err(Error::bad("请指定 1 至 4096 个下载目标。"));
        }
        if self.raw.len() != 1
            && (self.output.is_some() || self.task.sha256.is_some() || self.task.md5.is_some())
        {
            return Err(Error::bad("指定输出文件或校验摘要时只允许一个下载目标。"));
        }
        if let Some(path) = self.output.take() {
            let name = path
                .file_name()
                .and_then(|v| v.to_str())
                .ok_or_else(|| Error::bad("未指定有效文件名。"))?;
            safe_segment(name)?;
            self.filename = Some(name.into());
            let output = if path.is_absolute() {
                no_links(&path)?
            } else {
                confined(&self.task.root, &path)?
            };
            self.task.root = output.parent().ok_or_else(invalid)?.to_owned();
        }
        self.task.root = no_links(&self.task.root)?;
        let mut targets = Vec::with_capacity(self.raw.len());
        for source in std::mem::take(&mut self.raw) {
            let lower = source.to_ascii_lowercase();
            let torrent = lower.starts_with("magnet:")
                || (!lower.contains("://")
                    && !lower.starts_with("http:")
                    && !lower.starts_with("https:")
                    && lower.ends_with(".torrent"));
            let entry = if torrent {
                if self.filename.is_some() {
                    return Err(Error::bad(
                        "种子任务使用元数据中的文件名，请通过 --dir 指定目录。",
                    ));
                }
                Target::Torrent(source)
            } else if self.bt_info || self.task.select.is_some() {
                Target::Invalid(Error::bad("种子选项仅适用于本地种子文件或磁力链接。"))
            } else {
                match super::http::url(&source) {
                    Ok(url) => Target::Http(url),
                    Err(e) => Target::Invalid(e),
                }
            };
            targets.push(entry);
        }
        Ok(targets)
    }
}
