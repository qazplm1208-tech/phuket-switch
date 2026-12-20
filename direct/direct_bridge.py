"""Private transport for configured Phuket Switch HTTP upstreams. Stdout is a one-line startup protocol."""
import argparse
import base64
import hmac
import ipaddress
import json
import math
import os
from pathlib import Path
import re
import select
import socket
import socketserver
import struct
import subprocess
import sys
import threading
import time
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

sys.path.insert(0, str(Path(__file__).resolve().parent))
from direct_dns import Resolver, host_name
from direct_net import DirectRoute, list_physical_routes, pick_direct_route


def authority(value):
    match = re.fullmatch(r'(?:\[([0-9A-Fa-f:.]+)\]|([^:/\s]+)):([0-9]{1,5})', value)
    if not match or not 1 <= int(match[3]) <= 65535:
        raise ValueError('Invalid CONNECT authority.')
    host = str(ipaddress.IPv6Address(match[1])) if match[1] else host_name(match[2])
    return host, int(match[3])


def emit(data):
    print(json.dumps(data, ensure_ascii=True, separators=(',', ':')), flush=True)


IDLE_TIMEOUT = 300.
WRITE_TIMEOUT = 60.
DRAIN_TIMEOUT = 15.


def _relay(client, upstream):
    peers = {client: upstream, upstream: client}
    drain_deadline = None
    while peers:
        wait = IDLE_TIMEOUT if drain_deadline is None else drain_deadline - time.monotonic()
        if wait <= 0:
            return
        ready, _, _ = select.select(list(peers), [], [], wait)
        if not ready:
            return
        for reader in ready:
            data = reader.recv(65536)
            if not data:
                peers.pop(reader).shutdown(socket.SHUT_WR)
                if drain_deadline is None:
                    drain_deadline = time.monotonic() + DRAIN_TIMEOUT
                continue
            send_timeout = WRITE_TIMEOUT
            if drain_deadline is not None:
                send_timeout = min(send_timeout, drain_deadline - time.monotonic())
                if send_timeout <= 0:
                    return
            writer = peers[reader]
            writer.settimeout(send_timeout)
            writer.sendall(data)


def _confirmed_hops(echo):
    # 只探测已通过 HTTPS 校验的同一服务地址，不收集沿途路由器信息。
    # 前一跳确认 TTL 已耗尽才报告精确跳数，否则只报告目的端两次响应的上限。
    maximum = 30
    if echo(maximum) is not True:
        return None
    low, high = 0, maximum
    while high-low > 1:
        mid = (high+low)//2
        reply = echo(mid)
        if reply is True:
            high = mid
        else:
            low = mid
    previous = echo(low) if low else False
    if echo(high) is not True:
        return None
    if previous is True:
        return None
    return dict(hops=high) if previous is False else dict(hops=None, upperBound=high)


def _windows_ipv4_hops(source, target):
    import ctypes as c
    from ctypes import wintypes as w

    class Options(c.Structure):
        _fields_ = [('ttl', w.BYTE), ('tos', w.BYTE), ('flags', w.BYTE), ('size', w.BYTE), ('data', c.c_void_p)]

    api = c.WinDLL('iphlpapi', use_last_error=True)
    api.IcmpCreateFile.restype = w.HANDLE
    api.IcmpCreateFile.argtypes = []
    api.IcmpCloseHandle.argtypes = [w.HANDLE]
    send = api.IcmpSendEcho2Ex
    send.argtypes = [w.HANDLE, w.HANDLE, c.c_void_p, c.c_void_p, w.DWORD, w.DWORD,
                     c.c_void_p, w.WORD, c.POINTER(Options), c.c_void_p, w.DWORD, w.DWORD]
    send.restype = w.DWORD
    src, dst = (int.from_bytes(socket.inet_aton(ip), sys.byteorder) for ip in (source, target))
    handle = api.IcmpCreateFile()
    if handle in (None, c.c_void_p(-1).value):
        return None
    try:
        def echo(ttl):
            buf = c.create_string_buffer(512)
            opts = Options(ttl, 0, 0, 0, None)
            payload = c.create_string_buffer(32)
            count = send(handle, None, None, None, src, dst, payload, len(payload),
                         c.byref(opts), buf, len(buf), 1200 if ttl == 30 else 650)
            if not count:
                return False if c.get_last_error() == 11013 else None
            address, status = struct.unpack_from('=II', buf)
            if status == 0 and address == dst:
                return True
            if status == 11013:  # TTL 在途中耗尽。
                return False
            return None
        return _confirmed_hops(echo)
    finally:
        api.IcmpCloseHandle(handle)


def _route_hops(route, target):
    try:
        addr = ipaddress.ip_address(target)
        if route.system_route or not addr.is_global or addr.is_multicast:
            return None
        if sys.platform == 'win32' and addr.version == 4 and route.ipv4:
            return _windows_ipv4_hops(route.ipv4, target)
        if sys.platform == 'darwin' and addr.version == 4 and route.ipv4:
            result = subprocess.run(['/usr/sbin/traceroute', '-n', '-i', route.name, '-s', route.ipv4,
                                     '-m', '30', '-q', '1', '-w', '1', target],
                                    timeout=12, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL, check=False)
            for line in result.stdout.decode('ascii', 'ignore').splitlines():
                parts = line.split()
                if len(parts) >= 4 and parts[0].isdigit() and parts[1] == target and 'ms' in parts and '!' not in line:
                    return dict(hops=int(parts[0]))
    except (OSError, ValueError, AttributeError, subprocess.TimeoutExpired):
        pass
    return None


def bridge_server(route, resolver, token, allowed, timeout):
    expected = b'Basic ' + base64.b64encode(('bridge:' + token).encode())

    scope_key = os.environ.pop('DIRECT_BRIDGE_SCOPE_KEY', '').encode('ascii')
    preflight = json.loads(os.environ.pop('DIRECT_BRIDGE_PREFLIGHT', '{}'))
    service = preflight.get('authority')
    servers = preflight.get('servers', [])
    preferred = {}
    preference_lock = threading.Lock()

    class Handler(BaseHTTPRequestHandler):
        protocol_version = 'HTTP/1.1'
        rbufsize = 0  # Don't read past the CONNECT headers into the first TLS record.
        def setup(self):
            super().setup()
            self.connection.settimeout(timeout)

        def log_message(self, *args):
            pass

        def reject(self, code):
            self.close_connection = True
            self.send_response(code)
            if code == 407:
                self.send_header('Proxy-Authenticate', 'Basic realm="phuket-direct"')
            self.send_header('Connection', 'close')
            self.send_header('Content-Length', '0')
            self.end_headers()

        def __getattr__(self, name):
            if name.startswith('do_'):
                return lambda: self.reject(405)
            raise AttributeError(name)

        def do_OPTIONS(self):
            # 仅接受桌面端已签名的固定服务名称和内置解析器编号。解析仍绑定本进程选中的物理网卡。
            self.close_connection = True
            hosts = self.headers.get_all('Host', [])
            if self.path != '/' or route.system_route or not scope_key or hosts != [service]:
                return self.reject(405)
            creds = self.headers.get_all('Proxy-Authorization', [])
            grant = self.headers.get('X-Phuket-Direct-Target', '').encode('latin1')
            if len(creds) != 1 or not hmac.compare_digest(creds[0].encode('latin1'), expected):
                return self.reject(407)
            if not hmac.compare_digest(grant, hmac.new(scope_key, service.encode('ascii'), 'sha256').hexdigest().encode()):
                return self.reject(403)
            choices = self.headers.get_all('X-Phuket-Direct-Choice', [])
            if choices:
                with preference_lock:
                    item = preferred.get(choices[0]) if len(choices) == 1 else None
                if not item or item[1] <= time.monotonic():
                    return self.reject(403)
                return self.preference_reply(_route_hops(route, item[0]) or dict(hops=None))
            option = self.headers.get('X-Phuket-DNS-Option', '')
            if not re.fullmatch(r'[0-9]', option) or int(option) >= len(servers):
                return self.reject(400)
            host, port = authority(service)
            server = servers[int(option)]
            try:
                lookup = resolver if not server else Resolver(route, servers=(server,), timeout=min(timeout, 1.0))
                ips = [ipaddress.ip_address(a) for a in lookup(host, port)]
                expires = min(lookup.cache.get(host, (0,))[0], time.monotonic() + 120)
            except (ValueError, OSError):
                return self.reject(502)
            unsafe = any(not ip.is_global or ip.is_multicast or ip.is_reserved for ip in ips)
            entries = []
            with preference_lock:
                now = time.monotonic()
                for handle in [k for k, item in preferred.items() if item[1] <= now]:
                    del preferred[handle]
                if not unsafe and expires > now:
                    for ip in ips[:12]:
                        handle = hmac.new(scope_key, (service + '/' + str(ip)).encode('ascii'), 'sha256').hexdigest()
                        if len(preferred) >= 96 and handle not in preferred:
                            break
                        preferred[handle] = (str(ip), max(expires, preferred.get(handle, ('', 0))[1]))
                        entries.append(dict(handle=handle, family=ip.version, ttl=expires-now))
            self.preference_reply(dict(entries=entries, unsafe=unsafe))

        def preference_reply(self, data):
            body = json.dumps(data).encode('ascii')
            self.send_response(200)
            self.send_header('Content-Type', 'application/json')
            self.send_header('Content-Length', str(len(body)))
            self.send_header('Connection', 'close')
            self.end_headers()
            try:
                self.wfile.write(body)
            except OSError:
                pass

        def do_CONNECT(self):
            self.close_connection = True
            creds = self.headers.get_all('Proxy-Authorization', [])
            if len(creds) != 1 or not hmac.compare_digest(creds[0].encode('latin1'), expected):
                return self.reject(407)
            try:
                host, port = authority(self.path)
            except ValueError:
                return self.reject(400)
            # A managed desktop request signs just its authority (not headers, payload or URL).
            # This also covers unsaved provider/probe URLs without interrupting other tunnels.
            fixture = route.system_route and host in ('localhost', '127.0.0.1', '::1')
            grant = self.headers.get('X-Phuket-Direct-Target', '').encode('latin1')
            signed = scope_key and hmac.compare_digest(grant, hmac.new(scope_key, self.path.encode('latin1'), 'sha256').hexdigest().encode())
            if (host, port) not in allowed and not (fixture or signed):
                return self.reject(403)
            try:
                choices = self.headers.get_all('X-Phuket-Direct-Choice', [])
                if choices:
                    if not signed or self.path != service or len(choices) != 1 or route.system_route:
                        return self.reject(403)
                    with preference_lock:
                        item = preferred.get(choices[0])
                    if not item or item[1] <= time.monotonic():
                        return self.reject(502)
                    addresses = (item[0],)
                else:
                    addresses = resolver(host, port)
                # Untrusted asset URLs: validate the actual addresses selected by this route's DNS.
                if self.headers.get('X-Phuket-Public-Only') == '1':
                    ips = [ipaddress.ip_address(a) for a in addresses]
                    if not ips or any(not ip.is_global or ip.is_multicast for ip in ips):
                        return self.reject(403)
                deadline = time.monotonic() + timeout
                for i, address in enumerate(addresses):
                    left = deadline - time.monotonic()
                    if left <= 0:
                        break
                    try:
                        upstream = route.connect(address, port, min(left, max(0.1, left / (len(addresses) - i))))
                        break
                    except OSError:
                        continue
                else:
                    raise OSError('No reachable upstream.')
                if left <= 0:
                    raise TimeoutError
            except (OSError, ValueError):
                return self.reject(502)
            with upstream:
                if not self.server.track(upstream):
                    return  # Shutdown raced with route discovery or connect.
                try:
                    self.wfile.write(b'HTTP/1.1 200 Connection Established\r\n\r\n')
                    _relay(self.connection, upstream)
                except OSError:
                    pass  # Closing either end also cancels a blocked stream.
                finally:
                    self.server.untrack(upstream)

    class Server(ThreadingHTTPServer):
        daemon_threads = True

        def __init__(self, *args):
            self.clients = set()
            self.clients_lock = threading.Lock()
            self.closing = False
            super().__init__(*args)

        def server_bind(self):
            # HTTPServer resolves the bound address with getfqdn, which can stall loopback startup.
            socketserver.TCPServer.server_bind(self)
            self.server_name, self.server_port = self.server_address[:2]

        def track(self, sock):
            with self.clients_lock:
                if self.closing:
                    return False
                self.clients.add(sock)
                return True

        def untrack(self, sock):
            with self.clients_lock:
                self.clients.discard(sock)

        def get_request(self):
            sock, addr = super().get_request()
            if not self.track(sock):
                sock.close()
                raise OSError('Bridge is closing')
            return sock, addr

        def close_request(self, request):
            self.untrack(request)
            super().close_request(request)

        def server_close(self):
            # Shutdown wakes blocked readers and writers before releasing both handles.
            with self.clients_lock:
                self.closing = True
                active, self.clients = self.clients, set()
            for sock in active:
                try:
                    sock.shutdown(socket.SHUT_RDWR)
                except OSError:
                    pass
                sock.close()
            super().server_close()

        def handle_error(self, request, client_address):
            pass  # Client aborts and shutdown during a stream are normal; don't log request headers.

    return Server(('127.0.0.1', 0), Handler)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    action = parser.add_mutually_exclusive_group(required=True)
    action.add_argument('--inspect-routes', action='store_true')
    action.add_argument('--serve', action='store_true')
    parser.add_argument('--interface', default='')
    parser.add_argument('--dns', nargs='+', default=[])
    parser.add_argument('--system-route', action='store_true')
    parser.add_argument('--timeout', type=float, default=15.)
    args = parser.parse_args()
    try:
        if args.inspect_routes:
            routes = list_physical_routes(args.dns)
            selected = pick_direct_route(args.interface, routes=routes) if routes else None
            emit({'ok': True, 'selected': selected.to_dict() if selected else None, 'adapters': [r.to_dict() for r in routes]})
            return 0
        token = os.environ.pop('DIRECT_BRIDGE_TOKEN', '')
        if not token:
            raise ValueError('DIRECT_BRIDGE_TOKEN is required.')
        if not math.isfinite(args.timeout) or not 0 < args.timeout <= 300:
            raise ValueError('Invalid timeout.')
        allowed = {authority(a) for a in json.loads(os.environ.pop('DIRECT_BRIDGE_UPSTREAMS', '["ai.pukitcore.com:443"]'))}
        route = DirectRoute(name='System') if args.system_route else pick_direct_route(args.interface, args.dns)
        resolver = Resolver(route, system_route=route.system_route, timeout=args.timeout)
        with bridge_server(route, resolver, token, allowed, args.timeout) as server:
            def on_eof():
                while sys.stdin.buffer.read(1):
                    pass
                server.shutdown()
            threading.Thread(target=on_eof, daemon=True).start()
            emit({'ok': True, 'port': server.server_port, 'route': route.to_dict()})
            server.serve_forever(poll_interval=.1)
        return 0
    except Exception:
        # Don't echo arguments, environment, or upstream error text into the startup protocol.
        message = 'DIRECT_BRIDGE_TOKEN is required.' if not args.inspect_routes and not locals().get('token') else 'Direct route unavailable; check the adapter and DNS settings.'
        emit({'ok': False, 'error': message, **({'selected': None, 'adapters': []} if args.inspect_routes else {})})
        return 1


if __name__ == '__main__':
    sys.exit(main())
