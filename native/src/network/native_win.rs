//! IP Helper 只读快照：硬件属性、首选源地址、默认路由和每个适配器自己的 DNS。
use super::{Error, Result, nic::Row};
use std::{
    net::{IpAddr, Ipv4Addr, Ipv6Addr},
    ptr::{null, null_mut},
};
use windows_sys::Win32::{NetworkManagement::IpHelper::*, Networking::WinSock::*};

fn failure() -> Error {
    Error::upstream("读取 Windows 物理网卡与默认路由失败。")
}
fn addr(value: &SOCKADDR_INET) -> Option<IpAddr> {
    // 先按地址族选择联合体成员。IPv4 地址按内存中的网络字节顺序读取。
    unsafe {
        match value.si_family {
            AF_INET => Some(Ipv4Addr::from(value.Ipv4.sin_addr.S_un.S_addr.to_ne_bytes()).into()),
            AF_INET6 => Some(Ipv6Addr::from(value.Ipv6.sin6_addr.u.Byte).into()),
            _ => None,
        }
    }
}
fn dns_addr(address: &SOCKET_ADDRESS) -> Option<IpAddr> {
    let ptr = address.lpSockaddr;
    if ptr.is_null() || address.iSockaddrLength < 2 {
        return None;
    }
    let n = address.iSockaddrLength as usize;
    // 调用方持有 GetAdaptersAddresses 返回缓冲区。按声明的实际长度读取，避免把 IPv4 强转成大联合体。
    unsafe {
        match (*ptr).sa_family {
            AF_INET if n >= size_of::<SOCKADDR_IN>() => {
                let a = ptr.cast::<SOCKADDR_IN>().read_unaligned();
                Some(Ipv4Addr::from(a.sin_addr.S_un.S_addr.to_ne_bytes()).into())
            }
            AF_INET6 if n >= size_of::<SOCKADDR_IN6>() => {
                let a = ptr.cast::<SOCKADDR_IN6>().read_unaligned();
                Some(Ipv6Addr::from(a.sin6_addr.u.Byte).into())
            }
            _ => None,
        }
    }
}
fn string(text: &[u16]) -> String {
    String::from_utf16_lossy(&text[..text.iter().position(|c| *c == 0).unwrap_or(text.len())])
}
struct Table<T>(*mut T);
impl<T> Drop for Table<T> {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe {
                FreeMibTable(self.0.cast());
            }
        }
    }
}
fn routes() -> Result<Vec<(u32, IpAddr, u64)>> {
    let mut table = Table::<MIB_IPFORWARD_TABLE2>(null_mut());
    // 两类 MIB 表由系统分配，以 NumEntries 为界；Table 在所有返回路径释放它们。
    unsafe {
        if GetIpForwardTable2(AF_UNSPEC, &mut table.0) != 0 || table.0.is_null() {
            return Err(failure());
        }
        let rows =
            std::slice::from_raw_parts((*table.0).Table.as_ptr(), (*table.0).NumEntries as usize);
        Ok(rows
            .iter()
            .filter(|row| {
                row.DestinationPrefix.PrefixLength == 0
                    && !row.Loopback
                    && (row.ValidLifetime != 0 || row.Immortal)
            })
            .filter_map(|row| {
                Some((
                    row.InterfaceIndex,
                    addr(&row.NextHop)?,
                    u64::from(row.Metric),
                ))
            })
            .collect())
    }
}
fn sources() -> Result<Vec<(u32, IpAddr)>> {
    let mut table = Table::<MIB_UNICASTIPADDRESS_TABLE>(null_mut());
    unsafe {
        if GetUnicastIpAddressTable(AF_UNSPEC, &mut table.0) != 0 || table.0.is_null() {
            return Err(failure());
        }
        let rows =
            std::slice::from_raw_parts((*table.0).Table.as_ptr(), (*table.0).NumEntries as usize);
        Ok(rows
            .iter()
            .filter(|a| {
                a.DadState == IpDadStatePreferred && !a.SkipAsSource && a.ValidLifetime != 0
            })
            .filter_map(|a| Some((a.InterfaceIndex, addr(&a.Address)?)))
            .collect())
    }
}
pub(super) fn enumerate() -> Result<Vec<Row>> {
    let gates = routes()?;
    let sources = sources()?;
    let mut bytes = 16384;
    for _ in 0..3 {
        let mut memory = vec![0u64; (bytes as usize).div_ceil(8)];
        let mut ptr = memory.as_mut_ptr().cast::<IP_ADAPTER_ADDRESSES_LH>();
        let code = unsafe {
            GetAdaptersAddresses(
                u32::from(AF_UNSPEC),
                GAA_FLAG_SKIP_ANYCAST | GAA_FLAG_SKIP_MULTICAST,
                null(),
                ptr,
                &mut bytes,
            )
        };
        if code == 111 && bytes <= 4 * 1024 * 1024 {
            continue;
        }
        if code == 232 {
            return Ok(vec![]);
        }
        if code != 0 {
            return Err(failure());
        }
        let mut list = Vec::new();
        // 保持上面的对齐缓冲区存活，迭代过程中不保存任何指针。
        unsafe {
            while let Some(nic) = ptr.as_ref() {
                ptr = nic.Next;
                if nic.OperStatus != 1
                    || !matches!(
                        nic.IfType,
                        IF_TYPE_ETHERNET_CSMACD
                            | IF_TYPE_IEEE80211
                            | IF_TYPE_WWANPP
                            | IF_TYPE_WWANPP2
                            | IF_TYPE_IEEE1394
                    )
                {
                    continue;
                }
                let mut info = MIB_IF_ROW2 {
                    InterfaceLuid: nic.Luid,
                    ..Default::default()
                };
                if GetIfEntry2(&mut info) != 0 || info.OperStatus != 1 || info.TunnelType != 0 {
                    continue;
                }
                let flags = info.InterfaceAndOperStatusFlags._bitfield;
                // HardwareInterface 必须置位，排除过滤器、断链、暂停、低功耗和端点接口。
                if flags & 0xfb != 1 || info.MediaConnectState == 2 {
                    continue;
                }
                let index = info.InterfaceIndex;
                let index6 = if nic.Ipv6IfIndex != 0 {
                    nic.Ipv6IfIndex
                } else {
                    index
                };
                let matches =
                    |idx: u32, ip: IpAddr| idx == if ip.is_ipv4() { index } else { index6 };
                let mut row = Row {
                    name: string(&info.Alias),
                    description: string(&info.Description),
                    index,
                    index6,
                    ..Default::default()
                };
                for &(idx, gw, metric) in &gates {
                    if matches(idx, gw) {
                        let link = if gw.is_ipv4() {
                            nic.Ipv4Metric
                        } else {
                            nic.Ipv6Metric
                        };
                        row.defaults.push((gw, metric + u64::from(link)));
                    }
                }
                if row.defaults.is_empty() {
                    continue;
                }
                for &(idx, ip) in &sources {
                    if matches(idx, ip) {
                        row.addresses.push(ip);
                    }
                }
                let mut server = nic.FirstDnsServerAddress;
                while let Some(item) = server.as_ref() {
                    if let Some(ip) = dns_addr(&item.Address) {
                        row.servers.push(ip);
                    }
                    server = item.Next;
                }
                list.push(row);
            }
        }
        return Ok(list);
    }
    Err(failure())
}
