"""在指定 Windows 或 macOS 物理网卡上建立 TCP/UDP，按原域名校验 HTTP(S) 单跳请求。"""

from __future__ import annotations

import base64
from dataclasses import dataclass
from functools import lru_cache
import http.client
import ipaddress
import json
import math
import os
from pathlib import Path
import re
import socket
import ssl
import struct
import subprocess
import sys
import time
from urllib.parse import quote, urlsplit


# 固定只读命令，网卡名称不拼进命令行。
_QUERY = """
$ErrorActionPreference = 'Stop'
[Console]::OutputEncoding = New-Object System.Text.UTF8Encoding($false)
$physical = @(Get-NetAdapter -Physical | Where-Object { $_.Status -eq 'Up' -and $_.HardwareInterface -and -not $_.Virtual })
$routes = @(Get-NetRoute -PolicyStore ActiveStore | Where-Object { $_.DestinationPrefix -in '0.0.0.0/0','::/0' -and $_.State -ne 'Dead' })
$interfaces = @(Get-NetIPInterface -PolicyStore ActiveStore)
$ips = @(Get-NetIPAddress -PolicyStore ActiveStore | Where-Object { $_.AddressState -eq 'Preferred' -and -not $_.SkipAsSource })
$dns = @(Get-DnsClientServerAddress)
$rows = @(foreach ($a in $physical) {
    $idx = $a.InterfaceIndex
    $options = @(foreach ($r in $routes) {
        if ($r.InterfaceIndex -ne $idx -or $r.NextHop -in '','0.0.0.0','::') { continue }
        $metric = $interfaces | Where-Object { $_.InterfaceIndex -eq $idx -and $_.AddressFamily -eq $r.AddressFamily } | Select-Object -First 1 -ExpandProperty InterfaceMetric
        [pscustomobject]@{family=[int]$r.AddressFamily; metric=([long]$r.RouteMetric + [long]$metric); gateway=[string]$r.NextHop}
    })
    [pscustomobject]@{name=[string]$a.Name; description=[string]$a.InterfaceDescription; index=[int]$idx; routes=$options;
        addresses=@($ips | Where-Object InterfaceIndex -eq $idx | ForEach-Object { [string]$_.IPAddress });
        dns=@($dns | Where-Object InterfaceIndex -eq $idx | ForEach-Object { $_.ServerAddresses })}
})
ConvertTo-Json -InputObject $rows -Depth 5 -Compress
"""


_UNSUPPORTED_PLATFORM = "自动绑定物理网卡需要 Windows 或 macOS；其他系统可显式使用 --system-route。"


def _windows_adapters():
    if sys.platform != "win32":
        raise OSError(_UNSUPPORTED_PLATFORM)
    exe = (Path(os.environ.get("SystemRoot", r"C:\Windows")) / "System32" /
           "WindowsPowerShell" / "v1.0" / "powershell.exe")
    encoded = base64.b64encode(_QUERY.encode("utf-16le")).decode("ascii")
    try:
        p = subprocess.run([str(exe), "-NoLogo", "-NoProfile", "-NonInteractive",
                            "-EncodedCommand", encoded], capture_output=True, timeout=30,
                           creationflags=getattr(subprocess, "CREATE_NO_WINDOW", 0))
        if p.returncode:
            raise OSError("读取 Windows 网卡、默认路由或 DNS 配置失败。")
        rows = json.loads(p.stdout.decode("utf-8-sig"))
        if not isinstance(rows, list):
            raise ValueError
        return rows
    except (ValueError, UnicodeError, subprocess.TimeoutExpired, FileNotFoundError):
        raise OSError("无法从 Windows 获取物理网卡配置。") from None


_VIRTUAL_DEVICES = ('utun', 'ipsec', 'ppp', 'lo', 'awdl', 'llw', 'anpi', 'bridge', 'gif', 'stf',
                    'feth', 'vmnet', 'vmenet', 'vnic', 'vlan', 'tap', 'tun', 'tailscale', 'wg')
_VIRTUAL_PORT = re.compile(r'vpn|tunnel|virtual|bridge|tailscale|wireguard|clash|mihomo', re.I)
_FAKE_IP = ipaddress.IPv4Network('198.18.0.0/15')
_PUBLIC_DNS = ('1.1.1.1', '8.8.8.8', '2606:4700:4700::1111', '2001:4860:4860::8888')


def _darwin_output(executable, *args):
    # Use fixed system binaries and argv, with a PATH fallback only if the binary is missing.
    for program in (executable, executable.rsplit('/', 1)[-1]):
        try:
            return subprocess.run([program, *args], stdin=subprocess.DEVNULL, capture_output=True,
                                  check=True, timeout=5, env={'LC_ALL': 'C', 'PATH': '/usr/sbin:/sbin:/usr/bin:/bin'}).stdout.decode('utf-8', 'replace')
        except FileNotFoundError:
            continue
        except (OSError, subprocess.SubprocessError):
            break
    raise OSError(f'Could not read macOS network configuration with {executable}.') from None


def _darwin_ports(text):
    ports, label = {}, ''
    for line in text.splitlines():
        key, _, value = line.strip().partition(':')
        if key == 'Hardware Port':
            label = value.strip()
        elif key == 'Device':
            dev = value.strip()
            if (label and re.fullmatch(r'[a-zA-Z][a-zA-Z0-9_.-]*', dev)
                    and not dev.lower().startswith(_VIRTUAL_DEVICES) and not _VIRTUAL_PORT.search(label)):
                ports[dev] = label
            label = ''
    return ports


def _darwin_ip(value):
    try:
        ip = ipaddress.ip_address(value)
    except ValueError:
        return None
    if (ip.is_loopback or ip.is_unspecified or ip.is_multicast or ip in _FAKE_IP
            or getattr(ip, 'ipv4_mapped', None) is not None):
        return None
    return ip


def _darwin_host_ip(value):
    ip = _darwin_ip(value)
    # Link-local next hops are common on IPv6, but not usable global sources/resolvers.
    return ip if ip is not None and not ip.is_link_local and not getattr(ip, 'scope_id', None) else None


def _darwin_addresses(text, ports):
    addresses, dev = {}, None
    for line in text.splitlines():
        if line and not line[0].isspace():
            header = re.match(r'^([^:]+):\s+flags=[^<]*<([^>]+)>', line)
            dev = None
            if header and header[1] in ports and {'UP', 'RUNNING'} <= set(header[2].split(',')):
                dev = header[1]
                addresses[dev] = []
        elif dev:
            fields = line.split()
            if fields[:1] == ['status:'] and fields[1:] != ['active']:
                del addresses[dev]
                dev = None
            elif len(fields) >= 2 and fields[0] in ('inet', 'inet6'):
                ip = _darwin_host_ip(fields[1])
                if (ip is not None and ip.version == (4 if fields[0] == 'inet' else 6)
                        and not {'tentative', 'duplicated', 'detached', 'deprecated'}.intersection(fields)):
                    addresses[dev].append(str(ip))
    return addresses


def _darwin_defaults(text, ports, family):
    rows, netif = [], 3
    for line in text.splitlines():
        fields = line.split()
        if fields[:1] == ['Destination'] and 'Netif' in fields:
            netif = fields.index('Netif')  # Older tables also have Refs/Use columns.
        if len(fields) <= max(2, netif) or fields[0] not in ('default', '0.0.0.0/0', '::/0'):
            continue
        dev, flags, gw = fields[netif], fields[2], _darwin_ip(fields[1])
        if (dev not in ports or gw is None or gw.version != (4 if family == socket.AF_INET else 6)
                or 'U' not in flags or 'G' not in flags or 'R' in flags or 'B' in flags):
            continue
        if getattr(gw, 'scope_id', None) not in (None, dev):
            continue
        rows.append(('I' in flags, dev, str(gw)))
    # netstat has no numeric metric. Prefer the unscoped default, then kernel table order.
    for rank, (_, dev, gateway) in enumerate(sorted(rows, key=lambda r: r[0])):
        yield dev, dict(family=family, metric=rank, gateway=gateway)


def _darwin_dns(text, dev, index):
    scoped, unscoped = [], []
    for block in re.split(r'(?m)^resolver #\d+[ \t]*$', text)[1:]:
        # Split-domain, multicast and unreachable resolvers are not general upstreams.
        if re.search(r'(?im)^[ \t]*(?:domain\s*:|reach\s*:.*\bnot reachable\b|flags\s*:.*\bsupplemental\b)', block):
            continue
        interface = re.search(r'(?m)^[ \t]*if_index[ \t]*:(.*)$', block)
        if interface:
            if not re.fullmatch(rf'{index}(?:\s+\({re.escape(dev)}\))?', interface[1].strip()):
                continue
        elif re.search(r'(?im)^[ \t]*flags[ \t]*:.*\b(?:scoped|service-specific)\b', block):
            continue  # A scoped resolver without a matching interface is never a global default.
        servers = scoped if interface else unscoped
        for value in re.findall(r'(?m)^[ \t]*nameserver\[\d+\][ \t]*:[ \t]*(\S+)[ \t]*$', block):
            ip = _darwin_host_ip(value)
            if ip is not None:
                servers.append(str(ip))
    return list(dict.fromkeys(scoped + unscoped))


def _darwin_adapters():
    ports = _darwin_ports(_darwin_output('/usr/sbin/networksetup', '-listallhardwareports'))
    routes = {}
    for family, table in ((socket.AF_INET, 'inet'), (socket.AF_INET6, 'inet6')):
        text = _darwin_output('/usr/sbin/netstat', '-rn', '-f', table)
        for dev, route in _darwin_defaults(text, ports, family):
            routes.setdefault(dev, []).append(route)
    addresses = _darwin_addresses(_darwin_output('/sbin/ifconfig', '-a'), ports)
    try:
        resolvers = _darwin_output('/usr/sbin/scutil', '--dns')
    except OSError:
        resolvers = ''  # A public fallback will still use only the bound physical interface.
    rows = []
    for dev, defaults in routes.items():
        if not addresses.get(dev):
            continue
        try:
            idx = socket.if_nametoindex(dev)
        except OSError:
            continue  # The adapter disappeared between snapshots.
        if idx > 0:
            rows.append(dict(index=idx, name=dev, description=ports[dev], routes=defaults,
                             addresses=addresses[dev], dns=_darwin_dns(resolvers, dev, idx)))
    return rows


def _bind_interface(sock, family, index):
    ipv4 = family == socket.AF_INET
    if sys.platform == 'darwin':
        if index <= 0:
            raise OSError('Invalid physical interface index.')  # Zero would unbind the socket.
        # Darwin expects the native unsigned interface index for both BOUND_IF options.
        option = getattr(socket, 'IP_BOUND_IF', 25) if ipv4 else getattr(socket, 'IPV6_BOUND_IF', 125)
        value = struct.pack('=I', index)
    elif sys.platform == 'win32':
        option = getattr(socket, 'IP_UNICAST_IF' if ipv4 else 'IPV6_UNICAST_IF', 31)
        value = struct.pack('!I' if ipv4 else '=I', index)
    else:
        raise OSError(_UNSUPPORTED_PLATFORM)
    sock.setsockopt(socket.IPPROTO_IP if ipv4 else socket.IPPROTO_IPV6, option, value)


def _ip(value):
    # 数值地址避免套接字暗中触发第二次、未绑定网卡的域名解析。
    try:
        return ipaddress.ip_address(str(value))
    except ValueError:
        raise ValueError("连接目标必须是 IPv4 或 IPv6 数值地址。") from None


@dataclass(frozen=True)
class DirectRoute:
    index: int | None = None
    name: str = ""
    ipv4: str | None = None
    ipv6: str | None = None
    ipv6_link: str | None = None
    dns_servers: tuple[str, ...] = ()

    adapter_description: str = ""
    gateway: str | None = None
    metric: int | None = None

    def to_dict(self):
        return {"index": self.index, "name": self.name, "description": self.adapter_description or self.describe(),
                "ipv4": self.ipv4, "ipv6": self.ipv6, "gateway": self.gateway, "dnsServers": list(self.dns_servers),
                "metric": self.metric, "systemRoute": self.system_route}

    @property
    def system_route(self):
        return self.index is None

    @property
    def has_ipv4(self):
        return self.system_route or self.ipv4 is not None

    @property
    def has_ipv6(self):
        return self.system_route or self.ipv6 is not None

    @property
    def families(self):
        return tuple(f for f, present in ((socket.AF_INET, self.has_ipv4),
                                          (socket.AF_INET6, self.has_ipv6)) if present)

    def describe(self):
        if self.system_route:
            return "系统路由（不用应用代理，未绑定物理网卡）"
        return f"物理网卡 {self.name}（索引 {self.index}）"

    @property
    def description(self):
        return self.describe()

    def __str__(self):
        return self.describe()

    def connect(self, ip, port, timeout):
        return self._connect(ip, port, timeout, socket.SOCK_STREAM)

    def connect_udp(self, ip, port, timeout):
        return self._connect(ip, port, timeout, socket.SOCK_DGRAM)

    def _connect(self, ip, port, timeout, socktype):
        dest = _ip(ip)
        if not (1 <= port <= 65535) or not math.isfinite(timeout) or timeout <= 0:
            raise ValueError("端口或连接超时无效。")
        if dest.is_unspecified or dest.is_multicast:
            raise OSError("目标不是可用的单播地址。")
        if not self.system_route and dest.is_loopback:
            raise OSError("回环地址不能通过物理网卡连接。")
        family = socket.AF_INET if dest.version == 4 else socket.AF_INET6
        numeric = str(dest).split("%", 1)[0]
        scope = 0
        if dest.version == 6 and dest.scope_id:
            try:
                scope = (int(dest.scope_id) if dest.scope_id.isdecimal()
                         else socket.if_nametoindex(dest.scope_id))
            except (ValueError, OSError):
                raise OSError("目标的 IPv6 区域编号无效。") from None
            if self.index is not None and scope != self.index:
                raise OSError("目标 IPv6 区域不属于选定的物理网卡。")
        sock = socket.socket(family, socktype)
        try:
            sock.settimeout(timeout)
            if self.index is not None:
                if family == socket.AF_INET:
                    if not self.ipv4:
                        raise OSError("选定物理网卡没有可用的 IPv4 路由和地址。")
                    _bind_interface(sock, family, self.index)
                    sock.bind((self.ipv4, 0))
                else:
                    local = self.ipv6_link if dest.is_link_local else self.ipv6
                    if not local:
                        raise OSError("选定物理网卡没有适用的 IPv6 路由和地址。")
                    _bind_interface(sock, family, self.index)
                    sock.bind((local, 0, 0, self.index if dest.is_link_local else 0))
                    if dest.is_link_local:
                        scope = self.index
            sock.connect((numeric, port) if family == socket.AF_INET else (numeric, port, 0, scope))
            return sock
        except BaseException:
            sock.close()
            raise


def list_physical_routes(custom_dns: list[str] | None = None) -> list[DirectRoute]:
    darwin = sys.platform == 'darwin'
    if custom_dns and (len(custom_dns) > 4 or any(ip.is_unspecified or ip.is_multicast or ip.is_loopback
            or darwin and _darwin_host_ip(str(ip)) is None for ip in map(_ip, custom_dns))):
        raise ValueError("指定的物理网卡 DNS 地址无效。")
    matches = []
    adapters = _darwin_adapters if darwin else _windows_adapters
    for a in adapters():
        idx, name = int(a["index"]), str(a["name"])
        metrics, gateways = {}, {}
        for r in a["routes"]:
            family, metric = int(r["family"]), int(r["metric"])
            if family not in metrics or metric < metrics[family]:
                metrics[family], gateways[family] = metric, r.get("gateway")
        addresses = [_ip(s) for s in a["addresses"]]
        unicast = [ip for ip in addresses if not (ip.is_unspecified or ip.is_loopback or ip.is_multicast)]

        def source(version, link=False):
            opts = [ip for ip in unicast if ip.version == version and ip.is_link_local == link]
            # IPv6 同时分配公网和 ULA 地址时优先公网源地址。
            opts.sort(key=lambda ip: not ip.is_global)
            return str(opts[0]).split("%", 1)[0] if opts else None

        v4 = source(4) if socket.AF_INET in metrics else None
        v6 = source(6) if socket.AF_INET6 in metrics else None
        if not (v4 or v6):
            continue
        v6_link = source(6, True)
        dns = []
        for server in custom_dns or a["dns"]:
            try:
                ip = _ip(server)
            except ValueError:
                continue
            if ip.is_loopback or ip.is_unspecified or ip.is_multicast:
                continue
            if (ip.version == 4 and v4) or (ip.version == 6 and (v6_link if ip.is_link_local else v6)):
                if str(ip) not in dns:
                    dns.append(str(ip))
        if darwin and not dns and not custom_dns:
            dns = [s for s in _PUBLIC_DNS if (v4 if _ip(s).version == 4 else v6)]
        family = socket.AF_INET if v4 else socket.AF_INET6
        matches.append(DirectRoute(idx, name, v4, v6, v6_link, tuple(dns), str(a.get('description', '')), gateways[family], metrics[family]))
    return sorted(matches, key=lambda r: (not bool(r.ipv4), r.metric, r.index))


def pick_direct_route(interface_name=None, custom_dns=None, *, routes=None):
    choices = list_physical_routes(custom_dns) if routes is None else routes
    for route in choices:
        if not interface_name or str(interface_name).casefold() in (str(route.index), route.name.casefold()):
            return route
    raise OSError("没有匹配到在线、有默认网关和可用地址的物理网卡。请检查网卡名称或编号。")


@lru_cache(maxsize=1)
def _tls_context():
    ctx = ssl.create_default_context()
    ctx.set_alpn_protocols(["http/1.1"])
    return ctx


class RouteConnectError(OSError):
    """All candidate connections failed before an HTTP request could be sent."""
    route_connect_failed = True


class DirectHTTPConnection(http.client.HTTPConnection):
    def __init__(self, host, port, *, route, resolver, timeout):
        super().__init__(host, port, timeout=timeout)
        self.route, self.resolver = route, resolver

    def connect(self):
        candidates = self.resolver(self.host, self.port)
        deadline = time.monotonic() + self.timeout
        last_error = None
        for i, ip in enumerate(candidates):
            left = deadline - time.monotonic()
            if left <= 0:
                break
            try:
                self.sock = self.route.connect(ip, self.port, min(left, max(1, left / (len(candidates) - i))))
                self.sock.settimeout(self.timeout)
                return
            except OSError as exc:
                last_error = exc
        if last_error is not None:
            raise RouteConnectError(last_error.errno, f'Selected route could not connect: {last_error}') from last_error
        raise OSError('No reachable address for the configured API on the selected route.')


class DirectHTTPSConnection(DirectHTTPConnection):
    def connect(self):
        super().connect()
        try:
            self.sock = _tls_context().wrap_socket(self.sock, server_hostname=self.host)
        except BaseException:
            self.close()
            raise


def direct_http_request(url, method="GET", headers=None, body=None, timeout=15.0, route=None, resolver=None) -> tuple[int, dict[str, str], bytes]:
    """One HTTP hop. Do not redirect or replay a body; bound buffered responses to the MCP limit."""
    if any(c.isspace() or ord(c) < 32 or ord(c) == 127 or c == '\\' for c in url):
        raise ValueError('Invalid API URL.')
    u = urlsplit(url)
    if u.scheme not in ('https', 'http') or not u.hostname or u.username is not None or u.password is not None:
        raise ValueError('Expected an HTTP(S) URL without credentials.')
    if not math.isfinite(timeout) or timeout <= 0:
        raise ValueError('Invalid timeout.')
    port = u.port if u.port is not None else (443 if u.scheme == 'https' else 80)
    if not 1 <= port <= 65535:
        raise ValueError('Invalid port.')
    headers = headers or {}
    if any(k.lower() in ('host', 'proxy-authorization', 'proxy-connection') for k in headers):
        raise ValueError('Host and proxy headers are not accepted.')
    if route is None:
        route = pick_direct_route()
    if resolver is None:
        from direct_dns import Resolver
        resolver = Resolver(route, system_route=route.system_route)
    cls = DirectHTTPSConnection if u.scheme == 'https' else DirectHTTPConnection
    conn = cls(u.hostname.encode('idna').decode('ascii'), port, route=route, resolver=resolver, timeout=timeout)
    target = quote(u.path or '/', safe="/:!$&'()*+,;=@%[]~")
    if u.query:
        target += '?' + quote(u.query, safe="/:!$&'()*+,;=@%[]~?")
    connected = False
    try:
        conn.connect()
        connected = True
        conn.request(method, target, body=body, headers=headers)
        with conn.getresponse() as response:
            data = response.read(32 * 1024 * 1024 + 1)
            if len(data) > 32 * 1024 * 1024:
                raise ValueError('Upstream response too large.')
            return response.status, dict(response.getheaders()), data
    except OSError as exc:
        if connected:
            exc.route_request_started = True  # A POST may have already reached the upstream.
        raise
    finally:
        conn.close()
