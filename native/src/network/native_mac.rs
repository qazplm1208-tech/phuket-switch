//! 使用 SystemConfiguration 快照和 getifaddrs。只按硬件设备合并已生效的服务，
//! 不启动 networksetup、netstat、scutil 或 shell，也不改动系统网络服务。
use super::{
    Error, Result,
    nic::{Row, virtual_device},
    platform::Identity,
};
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    ffi::{CStr, CString, c_void},
    net::{IpAddr, Ipv4Addr, Ipv6Addr},
    ptr::{null, null_mut},
};

type Ref = *const c_void;
const UTF8: u32 = 0x08000100;
#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    fn CFRelease(obj: Ref);
    fn CFGetTypeID(obj: Ref) -> usize;
    fn CFStringGetTypeID() -> usize;
    fn CFStringCreateWithCString(allocator: Ref, s: *const libc::c_char, encoding: u32) -> Ref;
    fn CFStringGetCString(value: Ref, buffer: *mut libc::c_char, max: isize, encoding: u32) -> u8;
    fn CFDictionaryGetTypeID() -> usize;
    fn CFDictionaryGetValue(dict: Ref, key: Ref) -> Ref;
    fn CFArrayGetTypeID() -> usize;
    fn CFArrayGetCount(array: Ref) -> isize;
    fn CFArrayGetValueAtIndex(array: Ref, index: isize) -> Ref;
    fn CFNumberGetTypeID() -> usize;
    fn CFNumberGetValue(number: Ref, kind: isize, out: *mut i32) -> u8;
    fn CFBooleanGetTypeID() -> usize;
    fn CFBooleanGetValue(value: Ref) -> u8;
}
#[link(name = "SystemConfiguration", kind = "framework")]
unsafe extern "C" {
    fn SCDynamicStoreCreate(allocator: Ref, name: Ref, callback: Ref, context: Ref) -> Ref;
    fn SCDynamicStoreCopyKeyList(store: Ref, pattern: Ref) -> Ref;
    fn SCDynamicStoreCopyValue(store: Ref, key: Ref) -> Ref;
    fn SCDynamicStoreCopyProxies(store: Ref) -> Ref;
    fn SCNetworkInterfaceCopyAll() -> Ref;
    fn SCNetworkInterfaceGetBSDName(interface: Ref) -> Ref;
    fn SCNetworkInterfaceGetLocalizedDisplayName(interface: Ref) -> Ref;
    fn SCNetworkInterfaceGetInterfaceType(interface: Ref) -> Ref;
}
// 只拥有 Create/Copy 返回值。Get 返回的子值在父对象存活期内立即转成 Rust 值。
struct Owned(Ref);
impl Drop for Owned {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe { CFRelease(self.0) }
        }
    }
}
fn string(s: &str) -> Owned {
    let Ok(c) = CString::new(s) else {
        return Owned(null());
    };
    Owned(unsafe { CFStringCreateWithCString(null(), c.as_ptr(), UTF8) })
}
fn store() -> Owned {
    let name = string("Phuket Switch");
    if name.0.is_null() {
        return Owned(null());
    }
    Owned(unsafe { SCDynamicStoreCreate(null(), name.0, null(), null()) })
}
fn read(store: &Owned, key: &str) -> Owned {
    let key = string(key);
    if store.0.is_null() || key.0.is_null() {
        return Owned(null());
    }
    Owned(unsafe { SCDynamicStoreCopyValue(store.0, key.0) })
}
fn field(dictionary: &Owned, key: &str) -> Ref {
    let lookup = string(key);
    unsafe {
        if dictionary.0.is_null()
            || lookup.0.is_null()
            || CFGetTypeID(dictionary.0) != CFDictionaryGetTypeID()
        {
            return null();
        }
        CFDictionaryGetValue(dictionary.0, lookup.0)
    }
}
fn text(value: Ref) -> String {
    let mut bytes = [0 as libc::c_char; 2048];
    unsafe {
        if value.is_null()
            || CFGetTypeID(value) != CFStringGetTypeID()
            || CFStringGetCString(value, bytes.as_mut_ptr(), bytes.len() as isize, UTF8) == 0
        {
            return String::new();
        }
        CStr::from_ptr(bytes.as_ptr())
            .to_string_lossy()
            .into_owned()
    }
}
fn number(value: Ref) -> Option<i32> {
    let mut out = 0;
    unsafe {
        if value.is_null() {
            return None;
        }
        if CFGetTypeID(value) == CFBooleanGetTypeID() {
            return Some(CFBooleanGetValue(value) as i32);
        }
        if CFGetTypeID(value) != CFNumberGetTypeID() || CFNumberGetValue(value, 3, &mut out) == 0 {
            return None;
        }
    }
    Some(out)
}
fn collect<T>(array: Ref, mut item: impl FnMut(Ref) -> T) -> Vec<T> {
    unsafe {
        if array.is_null() || CFGetTypeID(array) != CFArrayGetTypeID() {
            return Vec::new();
        }
        (0..CFArrayGetCount(array).min(4096))
            .filter_map(|i| {
                let value = CFArrayGetValueAtIndex(array, i);
                (!value.is_null()).then(|| item(value))
            })
            .collect()
    }
}
fn strings(a: Ref) -> Vec<String> {
    collect(a, text)
}
pub(super) fn proxy() -> (Option<String>, String) {
    let store = store();
    if store.0.is_null() {
        return (None, String::new());
    }
    let proxies = Owned(unsafe { SCDynamicStoreCopyProxies(store.0) });
    let mut bypass = strings(field(&proxies, "ExceptionsList"));
    if number(field(&proxies, "ExcludeSimpleHostnames")) == Some(1) {
        bypass.push("<local>".into());
    }
    let mut values = Vec::new();
    for protocol in ["HTTPS", "HTTP"] {
        if number(field(&proxies, &format!("{protocol}Enable"))) != Some(1) {
            continue;
        }
        let host = text(field(&proxies, &format!("{protocol}Proxy")));
        if host.is_empty() || host.contains(['@', '?', '/', '#', '\\']) {
            continue;
        }
        let Some(port @ 1..=65535) = number(field(&proxies, &format!("{protocol}Port"))) else {
            continue;
        };
        let host = if host.parse::<Ipv6Addr>().is_ok() {
            format!("[{host}]")
        } else {
            host
        };
        values.push(format!("{}={host}:{port}", protocol.to_lowercase()));
    }
    (
        (!values.is_empty()).then(|| values.join(";")),
        bypass.join(","),
    )
}
fn addresses() -> Result<HashMap<String, (u32, Vec<IpAddr>)>> {
    let mut records: HashMap<String, (u32, Vec<IpAddr>)> = HashMap::new();
    let mut head = null_mut();
    // 系统分配链表。先检查地址族，再使用 Darwin sockaddr_in 或 sockaddr_in6 布局。
    unsafe {
        if libc::getifaddrs(&mut head) != 0 {
            return Err(Error::upstream("读取 macOS 网络接口失败。"));
        }
        let mut current = head;
        while let Some(item) = current.as_ref() {
            current = item.ifa_next;
            let flags = item.ifa_flags as i32;
            if item.ifa_name.is_null()
                || item.ifa_addr.is_null()
                || flags & libc::IFF_LOOPBACK != 0
                || flags & libc::IFF_UP == 0
                || flags & libc::IFF_RUNNING == 0
            {
                continue;
            }
            let idx = libc::if_nametoindex(item.ifa_name);
            if idx == 0 {
                continue;
            }
            let name = CStr::from_ptr(item.ifa_name).to_string_lossy().into_owned();
            let ip = match (*item.ifa_addr).sa_family as i32 {
                libc::AF_INET => {
                    let raw = (*item.ifa_addr.cast::<libc::sockaddr_in>()).sin_addr.s_addr;
                    IpAddr::V4(Ipv4Addr::from(raw.to_ne_bytes()))
                }
                libc::AF_INET6 => {
                    let mut raw = (*item.ifa_addr.cast::<libc::sockaddr_in6>())
                        .sin6_addr
                        .s6_addr;
                    if Ipv6Addr::from(raw).is_unicast_link_local() {
                        raw[2] = 0;
                        raw[3] = 0;
                    }
                    IpAddr::V6(Ipv6Addr::from(raw))
                }
                _ => continue,
            };
            records
                .entry(name)
                .or_insert_with(|| (idx, Vec::new()))
                .1
                .push(ip);
        }
        if !head.is_null() {
            libc::freeifaddrs(head);
        }
    }
    Ok(records)
}
fn service_keys(store: &Owned) -> Vec<String> {
    let pattern = string("State:/Network/Service/[^/]+/IPv[46]$");
    if pattern.0.is_null() || store.0.is_null() {
        return Vec::new();
    }
    let values = Owned(unsafe { SCDynamicStoreCopyKeyList(store.0, pattern.0) });
    strings(values.0)
}
pub(super) fn identity() -> Identity {
    let Ok(records) = addresses() else {
        return Identity::default();
    };
    let mut data: Vec<_> = records.into_iter().collect();
    data.sort_by(|a, b| a.0.cmp(&b.0));
    let tunnel = data
        .iter()
        .any(|(name, _)| super::platform::tunnel_name(name));
    let mut hash = Sha256::new();
    for (name, (index, ips)) in &mut data {
        hash.update(name.as_bytes());
        hash.update(index.to_le_bytes());
        ips.sort();
        for ip in ips {
            hash.update(ip.to_string().as_bytes());
        }
    }
    let store = store();
    let mut keys = service_keys(&store);
    keys.sort();
    for key in keys {
        let prop = read(&store, &key);
        hash.update(key.as_bytes());
        hash.update(text(field(&prop, "Router")));
        let Some((prefix, _)) = key.rsplit_once('/') else {
            continue;
        };
        let dns = read(&store, &format!("{prefix}/DNS"));
        for server in strings(field(&dns, "ServerAddresses")) {
            hash.update(server.as_bytes());
        }
    }
    Identity {
        ranking: None,
        fingerprint: (!data.is_empty() && !store.0.is_null()).then(|| hash.finalize().into()),
        tunnel,
    }
}
pub(super) fn enumerate() -> Result<Vec<Row>> {
    let state = store();
    let hardware = Owned(unsafe { SCNetworkInterfaceCopyAll() });
    if state.0.is_null() || hardware.0.is_null() {
        return Err(Error::upstream("无法读取 macOS 硬件网卡与网络服务。"));
    }
    let active = addresses()?;
    let devices = collect(hardware.0, |nic| unsafe {
        (
            text(SCNetworkInterfaceGetBSDName(nic)),
            text(SCNetworkInterfaceGetLocalizedDisplayName(nic)),
            text(SCNetworkInterfaceGetInterfaceType(nic)),
        )
    });
    let mut rows = HashMap::new();
    for (name, description, kind) in devices {
        let Some((index, addrs)) = active.get(&name) else {
            continue;
        };
        if virtual_device(&name, &description)
            || !matches!(
                kind.as_str(),
                "Ethernet" | "IEEE80211" | "FireWire" | "WWAN"
            )
        {
            continue;
        }
        let link = read(&state, &format!("State:/Network/Interface/{name}/Link"));
        if number(field(&link, "Active")) == Some(0) {
            continue;
        }
        rows.insert(
            name.clone(),
            Row {
                name,
                description,
                index: *index,
                index6: *index,
                addresses: addrs.clone(),
                ..Default::default()
            },
        );
    }
    let order = read(&state, "Setup:/Network/Global/IPv4");
    let priority = strings(field(&order, "ServiceOrder"));
    let global_dns = read(&state, "State:/Network/Global/DNS");
    for key in service_keys(&state) {
        let Some((base, family)) = key.rsplit_once('/') else {
            continue;
        };
        let Some((_, service)) = base.rsplit_once('/') else {
            continue;
        };
        let info = read(&state, &key);
        let mut name = text(field(&info, "InterfaceName"));
        if name.is_empty() {
            let setup = read(
                &state,
                &format!("Setup:/Network/Service/{service}/Interface"),
            );
            name = text(field(&setup, "DeviceName"));
        }
        let Some(row) = rows.get_mut(&name) else {
            continue;
        };
        let router = text(field(&info, "Router"));
        let raw = if let Some((address, scope)) = router.split_once('%') {
            if scope != name && scope != row.index.to_string() {
                continue;
            }
            address
        } else {
            router.as_str()
        };
        let Ok(gw) = raw.parse::<IpAddr>() else {
            continue;
        };
        if gw.is_ipv4() != (family == "IPv4") {
            continue;
        }
        let global = read(&state, &format!("State:/Network/Global/{family}"));
        let primary = text(field(&global, "PrimaryService")) == service;
        let metric = if primary {
            0
        } else {
            1 + priority
                .iter()
                .position(|v| v == service)
                .unwrap_or(priority.len())
        };
        row.defaults.push((gw, metric as u64));
        let dns = read(&state, &format!("{base}/DNS"));
        if strings(field(&dns, "SupplementalMatchDomains")).is_empty() {
            row.servers.extend(
                strings(field(&dns, "ServerAddresses"))
                    .iter()
                    .filter_map(|s| s.parse::<IpAddr>().ok()),
            );
        }
        if primary && row.servers.is_empty() {
            row.servers.extend(
                strings(field(&global_dns, "ServerAddresses"))
                    .iter()
                    .filter_map(|s| s.parse::<IpAddr>().ok()),
            );
        }
    }
    Ok(rows.into_values().collect())
}
