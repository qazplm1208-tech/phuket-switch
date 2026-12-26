//! 系统配置只读；进程内仅以指纹判断切换网络，绝不把地址清单写入诊断。
use super::policy::Settings;
use parking_lot::Mutex;
#[cfg(not(target_os = "macos"))]
use sha2::{Digest, Sha256};
use std::time::{Duration, Instant};

#[derive(Clone, Default, PartialEq, Eq)]
pub(super) struct Identity {
    pub fingerprint: Option<[u8; 32]>,
    // Windows 的接口度量会随链路速度波动；只用它触发重选，不能单独判定网络已切换。
    pub ranking: Option<[u8; 32]>,
    pub tunnel: bool,
}
#[derive(Default)]
pub(super) struct Environment {
    cache: Mutex<Option<(Instant, Settings, Identity)>>,
    #[cfg(test)]
    pub fixture: Mutex<(Settings, Identity)>,
}
impl Environment {
    // GET 启动诊断是纯快照。窗口轮询不反复访问注册表、枚举网卡或启动外部程序。
    pub fn cached(&self) -> (Settings, Identity) {
        #[cfg(test)]
        if cfg!(test) {
            return self.fixture.lock().clone();
        }
        self.cache
            .lock()
            .as_ref()
            .map(|(_, settings, id)| (settings.clone(), id.clone()))
            .unwrap_or_default()
    }

    pub fn snapshot(&self, force: bool) -> (Settings, Identity) {
        // 单元测试不访问系统配置、网卡、代理环境和系统 DNS。
        #[cfg(test)]
        if cfg!(test) {
            return self.fixture.lock().clone();
        }
        let mut cache = self.cache.lock();
        if !force
            && let Some((t, settings, id)) = &*cache
            && t.elapsed() < Duration::from_secs(1)
        {
            return (settings.clone(), id.clone());
        }
        fn env(k: &str) -> String {
            std::env::var(k).unwrap_or_default()
        }
        fn proxy(name: &str) -> String {
            let lower = env(&name.to_lowercase());
            if lower.is_empty() { env(name) } else { lower }
        }
        let (server, bypass) = system_proxy();
        let mut args = std::env::args_os();
        let from_args = args
            .find(|s| s == "--port")
            .and_then(|_| args.next())
            .and_then(|v| v.to_str()?.parse::<u16>().ok());
        let settings = Settings {
            env_http: proxy("HTTP_PROXY"),
            env_https: proxy("HTTPS_PROXY"),
            env_all: proxy("ALL_PROXY"),
            snapshot: env("PHUKET_SYSTEM_PROXY"),
            no_proxy: format!("{},{}", env("no_proxy"), env("NO_PROXY")),
            management_port: from_args
                .or_else(|| env("PHUKET_SWITCH_PORT").parse().ok())
                .or_else(|| env("PORT").parse().ok()),
            server,
            bypass,
        };
        let id = identity();
        *cache = Some((Instant::now(), settings.clone(), id.clone()));
        (settings, id)
    }
}
pub(super) fn tunnel_name(name: &str) -> bool {
    let name = name.to_ascii_lowercase();
    let prefix = name.trim_start().trim_start_matches("virtual ");
    ["tun", "utun", "tap", "wg"].iter().any(|s| {
        prefix
            .strip_prefix(s)
            .is_some_and(|v| !v.starts_with(|c: char| c.is_ascii_alphabetic()))
    }) || [
        "clash",
        "mihomo",
        "wintun",
        "wireguard",
        "tailscale",
        "sing-box",
        "singbox",
        "tap-windows",
        "openvpn",
    ]
    .iter()
    .any(|s| name.contains(s))
}

#[cfg(windows)]
fn system_proxy() -> (Option<String>, String) {
    use windows_sys::Win32::System::Registry::*;
    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain([0]).collect()
    }
    let key = wide(r"Software\Microsoft\Windows\CurrentVersion\Internet Settings");
    let read = |name: &str, flags: u32| -> Option<Vec<u16>> {
        let mut data = vec![0u16; 128];
        let mut size = (data.len() * 2) as u32;
        for _ in 0..2 {
            // 缓冲区以字节计长；只读这三个明确的 HKCU 字段，不遍历其他项。
            let code = unsafe {
                RegGetValueW(
                    HKEY_CURRENT_USER,
                    key.as_ptr(),
                    wide(name).as_ptr(),
                    flags,
                    std::ptr::null_mut(),
                    data.as_mut_ptr().cast(),
                    &mut size,
                )
            };
            if code == 0 {
                data.truncate(size as usize / 2);
                return Some(data);
            }
            if code != 234 || size > 262144 {
                return None;
            }
            data.resize((size as usize).div_ceil(2), 0);
        }
        None
    };
    if read("ProxyEnable", RRF_RT_REG_DWORD).as_deref() != Some(&[1, 0][..]) {
        return (None, String::new());
    }
    let string = |name| {
        String::from_utf16_lossy(&read(name, RRF_RT_REG_SZ).unwrap_or_default())
            .trim_end_matches('\0')
            .to_owned()
    };
    (Some(string("ProxyServer")), string("ProxyOverride"))
}
#[cfg(windows)]
fn identity() -> Identity {
    use windows_sys::Win32::{NetworkManagement::IpHelper::*, Networking::WinSock::SOCKET_ADDRESS};
    fn label(ptr: *const u16) -> String {
        if ptr.is_null() {
            return String::new();
        }
        // GetAdaptersAddresses 的字符串指针在外层缓冲区存活期内以零结尾。
        unsafe {
            let mut n = 0;
            while n < 1024 && *ptr.add(n) != 0 {
                n += 1;
            }
            String::from_utf16_lossy(std::slice::from_raw_parts(ptr, n))
        }
    }
    fn address(hash: &mut Sha256, address: &SOCKET_ADDRESS) {
        if !address.lpSockaddr.is_null() && (1..=128).contains(&address.iSockaddrLength) {
            // 地址结构由同一次成功的系统调用返回，不跨过缓冲区生命周期。
            hash.update(unsafe {
                std::slice::from_raw_parts(
                    address.lpSockaddr.cast::<u8>(),
                    address.iSockaddrLength as usize,
                )
            });
        }
    }
    let mut size = 16384;
    for _ in 0..3 {
        // 用适当对齐的存储接收系统返回的可变长链表。
        let mut buf = vec![0u64; (size as usize).div_ceil(8)];
        let mut ptr = buf.as_mut_ptr().cast::<IP_ADAPTER_ADDRESSES_LH>();
        let code = unsafe {
            GetAdaptersAddresses(
                0,
                GAA_FLAG_INCLUDE_GATEWAYS | GAA_FLAG_SKIP_ANYCAST | GAA_FLAG_SKIP_MULTICAST,
                std::ptr::null(),
                ptr,
                &mut size,
            )
        };
        if code == 111 && size < 4 * 1024 * 1024 {
            continue;
        }
        if code != 0 {
            return Identity::default();
        }
        let mut hash = Sha256::new();
        let mut ranking = Sha256::new();
        let mut tunnel = false;
        let mut count = 0;
        // 仅遍历本次调用填充的活动适配器；指针和数据均不保留。
        unsafe {
            while let Some(nic) = ptr.as_ref() {
                ptr = nic.Next;
                if nic.OperStatus != 1 || nic.IfType == 24 || nic.FirstUnicastAddress.is_null() {
                    continue;
                }
                count += 1;
                let name = label(nic.FriendlyName);
                tunnel |=
                    nic.IfType == 131 || tunnel_name(&name) || tunnel_name(&label(nic.Description));
                hash.update(name.as_bytes());
                let len = (nic.PhysicalAddressLength as usize).min(nic.PhysicalAddress.len());
                hash.update(&nic.PhysicalAddress[..len]);
                hash.update(nic.Ipv6IfIndex.to_le_bytes());
                ranking.update(name.as_bytes());
                ranking.update(nic.Ipv4Metric.to_le_bytes());
                ranking.update(nic.Ipv6Metric.to_le_bytes());
                let mut p = nic.FirstUnicastAddress;
                while let Some(item) = p.as_ref() {
                    address(&mut hash, &item.Address);
                    hash.update([item.OnLinkPrefixLength]);
                    p = item.Next;
                }
                let mut p = nic.FirstDnsServerAddress;
                while let Some(item) = p.as_ref() {
                    address(&mut hash, &item.Address);
                    p = item.Next;
                }
                let mut p = nic.FirstGatewayAddress;
                while let Some(item) = p.as_ref() {
                    address(&mut hash, &item.Address);
                    p = item.Next;
                }
            }
        }
        return Identity {
            fingerprint: (count != 0).then(|| hash.finalize().into()),
            ranking: (count != 0).then(|| ranking.finalize().into()),
            tunnel,
        };
    }
    Identity::default()
}
#[cfg(target_os = "macos")]
fn system_proxy() -> (Option<String>, String) {
    super::native_mac::proxy()
}
#[cfg(target_os = "macos")]
fn identity() -> Identity {
    super::native_mac::identity()
}
#[cfg(not(any(windows, target_os = "macos")))]
fn system_proxy() -> (Option<String>, String) {
    (None, String::new())
}
#[cfg(not(any(windows, target_os = "macos")))]
fn identity() -> Identity {
    let data = std::fs::read("/proc/net/route").ok();
    let Some(data) = data else {
        return Identity::default();
    };
    let tunnel = String::from_utf8_lossy(&data)
        .lines()
        .any(|s| tunnel_name(s.split([':', '\t']).next().unwrap_or("")));
    let mut hash = Sha256::new();
    hash.update(data);
    if let Ok(resolvers) = std::fs::read("/etc/resolv.conf") {
        hash.update(resolvers);
    }
    Identity {
        fingerprint: Some(hash.finalize().into()),
        ranking: None,
        tunnel,
    }
}
