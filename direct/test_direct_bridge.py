import base64
import http.client
import hmac
import io
import json
import os
from pathlib import Path
import secrets
import socket
import socketserver
import struct
import subprocess
import sys
import threading
import time
import unittest
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from unittest.mock import MagicMock, patch

import direct_bridge as bridge
import direct_dns as dns
import direct_net as net


class RouteTests(unittest.TestCase):
    def test_dns_wire_codec_and_truncated_udp_retries_same_bound_server(self):
        ident, host = 0x1234, 'relay.example'
        question = b'\x05relay\x07example\0' + struct.pack('!HH', 1, 1)
        query = struct.pack('!6H', ident, 0x0100, 1, 0, 0, 0) + question
        truncated = struct.pack('!6H', ident, 0x8380, 1, 0, 0, 0) + question
        answer = (struct.pack('!6H', ident, 0x8180, 1, 1, 0, 0) + question + b'\xc0\x0c'
                  + struct.pack('!HHIH', 1, 1, 45, 4) + socket.inet_aton('192.0.2.80'))
        route = MagicMock()
        udp = route.connect_udp.return_value.__enter__.return_value
        tcp = route.connect.return_value.__enter__.return_value
        udp.recv.return_value = truncated
        tcp.recv.side_effect = [struct.pack('!H', len(answer)), answer[:15], answer[15:]]
        with patch.object(dns.secrets, 'randbits', return_value=ident):
            self.assertEqual(dns._query(route, '192.0.2.53', host, 1, 1.5), (['192.0.2.80'], host, 45))
        route.connect_udp.assert_called_once_with('192.0.2.53', 53, 1.5)
        route.connect.assert_called_once_with('192.0.2.53', 53, 1.5)
        udp.send.assert_called_once_with(query)
        tcp.sendall.assert_called_once_with(struct.pack('!H', len(query)) + query)
        with self.assertRaises(ValueError):
            dns._parse(answer, ident + 1, host, 1)
        with self.assertRaises(ValueError):
            dns._name(b'\xc0\x00', 0)

    def test_definitive_dns_negatives_and_transient_fallback(self):
        servers = ['192.0.2.1', '192.0.2.2']
        route = net.DirectRoute(1, 'fixture', '192.0.2.10', '2001:db8::10', dns_servers=tuple(servers))
        resolver = dns.Resolver(route)
        name = 'test.invalid'
        question = b'\x04test\x07invalid\0' + struct.pack('!HH', 1, 1)
        def packet(flags):
            return struct.pack('!6H', 1, flags, 1, 0, 0, 0) + question
        with self.assertRaises(dns._NameNotFound) as nx:
            dns._parse(packet(0x8183), 1, name, 1)
        with patch.object(dns, '_query', side_effect=nx.exception) as query, patch.object(socket, 'getaddrinfo') as system_dns:
            with self.assertRaises(dns._NameNotFound):
                resolver(name, 443)
            query.assert_called_once_with(route, servers[0], name, 1, 3)
            system_dns.assert_not_called()
        nodata = dns._parse(packet(0x8180), 1, name, 1)
        with patch.object(dns, '_query', side_effect=[nodata, TimeoutError(), (['2001:db8::1'], name, 60)]) as query:
            self.assertEqual(resolver(name, 443), ('2001:db8::1',))
            self.assertEqual([(c.args[1], c.args[3]) for c in query.call_args_list],
                             [(servers[0], 1), (servers[0], 28), (servers[1], 28)])

    def test_route_connect_error_retains_last_socket_failure(self):
        route = MagicMock()
        errors = [ConnectionRefusedError('first'), OSError(10049, 'address unavailable')]
        route.connect.side_effect = errors
        conn = net.DirectHTTPConnection('test.invalid', 80, route=route, resolver=lambda *_: ['192.0.2.1', '192.0.2.2'], timeout=1)
        with self.assertRaises(net.RouteConnectError) as raised:
            conn.connect()
        self.assertEqual(raised.exception.errno, 10049)
        self.assertIs(raised.exception.__cause__, errors[-1])

    def test_route_error_after_request_is_not_a_pre_send_failure(self):
        import errno
        read_error = OSError(errno.ENETUNREACH, 'read failed')
        with patch.object(net, 'DirectHTTPConnection') as connection:
            conn = connection.return_value
            conn.getresponse.side_effect = read_error
            with self.assertRaises(OSError) as raised:
                net.direct_http_request('http://test.invalid/', method='POST', body=b'data', route=object(), resolver=object())
            self.assertIs(raised.exception, read_error)
            self.assertTrue(raised.exception.route_request_started)
            conn.connect.assert_called_once(); conn.request.assert_called_once(); conn.close.assert_called_once()

    def test_read_only_powershell_json_route_selection_and_filtering(self):
        def row(idx, metric, family, ip):
            return dict(name=f'nic{idx}', description=f'adapter {idx}', index=idx, addresses=[ip, '127.0.0.1'],
                        routes=[dict(family=int(family), metric=metric, gateway='192.0.2.1' if family == socket.AF_INET else 'fe80::1')],
                        dns=['127.0.0.1', 'invalid', '192.0.2.53', '2001:db8::53'])
        rows = [row(2, 1, socket.AF_INET6, '2001:db8::2'), row(7, 70, socket.AF_INET, '192.0.2.7'),
                row(6, 4, socket.AF_INET, '192.0.2.6'), row(5, 4, socket.AF_INET, '192.0.2.5'),
                row(8, 1, socket.AF_INET, '127.0.0.1'), {**row(9, 0, socket.AF_INET, '192.0.2.9'), 'routes': []}]
        completed = subprocess.CompletedProcess([], 0, json.dumps(rows).encode())
        with patch.object(net.sys, 'platform', 'win32'), patch.object(net.subprocess, 'run', return_value=completed) as ps:
            routes = net.list_physical_routes()
            self.assertEqual([r.index for r in routes], [5, 6, 7, 2])
            self.assertEqual(routes[0].to_dict(), dict(name='nic5', description='adapter 5', index=5, ipv4='192.0.2.5', ipv6=None,
                                                       gateway='192.0.2.1', dnsServers=['192.0.2.53'], metric=4, systemRoute=False))
            self.assertEqual(net.pick_direct_route('NIC7', ['192.0.2.54']).dns_servers, ('192.0.2.54',))
            self.assertEqual(net.pick_direct_route('2', routes=routes).ipv6, '2001:db8::2')
            with self.assertRaises(OSError):
                net.pick_direct_route('unavailable', routes=routes)
        command = base64.b64decode(ps.call_args.args[0][-1]).decode('utf-16le')
        for condition in ['Get-NetAdapter -Physical', "Status -eq 'Up'", 'HardwareInterface', '-not $_.Virtual', '-PolicyStore ActiveStore', "State -ne 'Dead'"]:
            self.assertIn(condition, command)
        self.assertNotIn('NIC7', command)

    def test_inspect_error_is_a_single_json_record(self):
        with patch.object(bridge.sys, 'argv', ['bridge', '--inspect-routes']), patch.object(net.sys, 'platform', 'unsupported'), patch('sys.stdout', new_callable=io.StringIO) as out:
            self.assertNotEqual(bridge.main(), 0)
        lines = out.getvalue().splitlines()
        self.assertEqual(len(lines), 1)
        result = json.loads(lines[0]); self.assertFalse(result['ok']); self.assertIsNone(result['selected']); self.assertEqual(result['adapters'], [])

    def test_authority(self):
        for raw, parsed in [('RELAY.EXAMPLE:443', ('relay.example', 443)), ('127.0.0.1:1', ('127.0.0.1', 1)), ('[::1]:65535', ('::1', 65535))]:
            self.assertEqual(bridge.authority(raw), parsed)
        for bad in ['host:0', 'host:65536', 'host', 'a@b:80', '::1:80', 'bad/path:443']:
            with self.assertRaises(ValueError):
                bridge.authority(bad)


class LiveBridgeTests(unittest.TestCase):
    def setUp(self):
        self.cmd = [sys.executable, '-I', '-S', '-B', '-u', str(Path(bridge.__file__).resolve()), '--serve', '--system-route', '--timeout', '0.5']
        self.token = secrets.token_hex(32)
        self.env = {k: v for k, v in os.environ.items() if not k.upper().startswith('DIRECT_BRIDGE_')}

    def start(self):
        child = subprocess.Popen(self.cmd, stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.PIPE,
                                 env={**self.env, 'DIRECT_BRIDGE_TOKEN': self.token})
        def cleanup():
            if child.poll() is None:
                child.kill()
            child.wait(5)
            for stream in (child.stdin, child.stdout, child.stderr):
                stream.close()
        self.addCleanup(cleanup)
        startup, ready = [], threading.Event()
        def read_startup():
            startup.append(child.stdout.readline()); ready.set()
        threading.Thread(target=read_startup, daemon=True).start()
        if not ready.wait(10) or not startup[0]:
            if child.poll() is None:
                child.kill()
            child.wait(5)
            stderr = child.stderr.read().replace(self.token.encode(), b'[redacted]')
            self.fail(f'no startup record: returncode={child.returncode}, stderr={stderr!r}')
        self.assertNotIn(self.token.encode(), startup[0]); data = json.loads(startup[0]); self.assertTrue(data['ok']); self.assertTrue(data['route']['systemRoute'])
        return child, data['port']

    def test_token_required_and_bad_or_missing_connect_auth_rejected(self):
        missing = subprocess.run(self.cmd, env=self.env, input=b'', capture_output=True, timeout=5)
        self.assertNotEqual(missing.returncode, 0); self.assertFalse(json.loads(missing.stdout)['ok']); self.assertEqual(missing.stderr, b'')
        child, port = self.start()
        for method, target, auth, expected in [('CONNECT', 'localhost:1', {}, 407), ('CONNECT', 'localhost:1', {'Proxy-Authorization': 'Basic wrong'}, 407),
                                              ('GET', '/', {}, 405), ('CONNECT', 'not-configured.invalid:80', {'Proxy-Authorization': self.auth()}, 403)]:
            conn = http.client.HTTPConnection('127.0.0.1', port, timeout=3)
            try:
                conn.request(method, target, headers=auth)
                with conn.getresponse() as res:
                    self.assertEqual(res.status, expected)
                    if expected == 407:
                        self.assertEqual(res.getheader('Proxy-Authenticate'), 'Basic realm="phuket-direct"')
            finally:
                conn.close()
        child.stdin.close(); self.assertEqual(child.wait(5), 0); self.assertEqual(child.stderr.read(), b'')

    def auth(self):
        return 'Basic ' + base64.b64encode(('bridge:' + self.token).encode()).decode()

    def test_half_close_drains_reply_then_quiet_peer_times_out(self):
        client, inbound = socket.socketpair()
        outbound, peer = socket.socketpair()
        for sock in (client, inbound, outbound, peer):
            self.addCleanup(sock.close); sock.settimeout(3)
        with patch.object(bridge, 'DRAIN_TIMEOUT', .5):
            thread = threading.Thread(target=bridge._relay, args=(inbound, outbound), daemon=True)
            thread.start()
            client.sendall(b'abc'); client.shutdown(socket.SHUT_WR)
            self.assertEqual(peer.recv(3), b'abc'); self.assertEqual(peer.recv(1), b'')
            peer.sendall(b'ack'); self.assertEqual(client.recv(3), b'ack')
            thread.join(3); self.assertFalse(thread.is_alive(), 'half-closed tunnel did not expire')

    @unittest.skipUnless(sys.platform == 'win32', '仅在 Windows 上检测本机 ICMP 调用')
    def test_direct_ipv4_loopback_only(self):
        # 不依赖真实 Wi-Fi 或公网。允许关闭 ICMP 的主机返回未知，但运行期异常必须暴露。
        self.assertIn(bridge._windows_ipv4_hops('127.0.0.1', '127.0.0.1'), (dict(hops=1), None))

    def test_direct_hops_require_confirmed_arrival_and_expiry(self):
        for length in (1, 6, 15, 23, 30):
            probes = []
            def echo(ttl):
                probes.append(ttl)
                return ttl >= length
            self.assertEqual(bridge._confirmed_hops(echo), dict(hops=length))
            self.assertLessEqual(len(probes), 8)
        self.assertIsNone(bridge._confirmed_hops(lambda ttl: None))
        self.assertEqual(bridge._confirmed_hops(lambda ttl: True if ttl >= 7 else None), dict(hops=None, upperBound=7))
        self.assertIsNone(bridge._confirmed_hops(lambda ttl: False))
        route = net.DirectRoute(index=4, name='en0', ipv4='192.0.2.4')
        with patch.object(bridge.sys, 'platform', 'win32'), patch.object(bridge, '_windows_ipv4_hops', return_value=dict(hops=8)) as read:
            self.assertIsNone(bridge._route_hops(route, '198.18.0.8'))
            self.assertEqual(bridge._route_hops(route, '9.0.0.1'), dict(hops=8))
            read.assert_called_once_with(route.ipv4, '9.0.0.1')
        with patch.object(bridge.sys, 'platform', 'darwin'), patch.object(bridge.subprocess,'run') as run:
            run.return_value.stdout = b' 1  *\n 2  9.0.0.1  10.5 ms\n'
            self.assertEqual(bridge._route_hops(route,'9.0.0.1'), dict(hops=2))
            self.assertIn('en0',run.call_args.args[0])
            self.assertIn(route.ipv4,run.call_args.args[0])

    def test_preference_uses_bound_dns_and_opaque_short_lived_choices(self):
        # 所有 DNS 和外部拨号都由桩处理，唯一本机连接是测试用的直连桥。
        service = 'relay.fixture.invalid:443'
        scope = secrets.token_hex(32)
        route = MagicMock(system_route=False)
        lookup = MagicMock()
        lookup.return_value = ('9.0.0.1',)
        lookup.cache = {'relay.fixture.invalid': (time.monotonic() + 15, lookup.return_value)}
        selected = MagicMock()
        selected.return_value = ('9.0.0.2',)
        selected.cache = {'relay.fixture.invalid': (time.monotonic() + 15, selected.return_value)}
        env = {'DIRECT_BRIDGE_SCOPE_KEY': scope,
               'DIRECT_BRIDGE_PREFLIGHT': json.dumps({'authority': service, 'servers': ['', '223.5.5.5']})}
        headers = {'Host': service, 'Proxy-Authorization': self.auth(),
                   'X-Phuket-Direct-Target': hmac.new(scope.encode(), service.encode(), 'sha256').hexdigest()}
        with patch.dict(os.environ, env), patch.object(bridge, 'Resolver', return_value=selected) as alternate:
            with bridge.bridge_server(route, lookup, self.token, set(), 3) as server:
                thread = threading.Thread(target=server.serve_forever, kwargs={'poll_interval': .02}, daemon=True)
                thread.start()
                def request(method, target, **changes):
                    conn = http.client.HTTPConnection(*server.server_address, timeout=3)
                    try:
                        conn.request(method, target, headers={**headers, **changes})
                        with conn.getresponse() as response:
                            return response.status, response.read()
                    finally:
                        conn.close()
                try:
                    def choices(n, **args):
                        return request('OPTIONS', '/', **{'X-Phuket-DNS-Option': str(n), **args})
                    self.assertEqual(choices(0, **{'X-Phuket-Direct-Target':'bad'})[0], 403)
                    self.assertEqual(choices(0, **{'Proxy-Authorization':'bad'})[0], 407)
                    self.assertEqual(choices(1, Host='other.invalid:443')[0], 405)
                    self.assertEqual(choices(9)[0], 400)
                    lookup.assert_not_called()
                    code, body = choices(0)
                    self.assertEqual(code, 200)
                    self.assertNotIn(b'9.0.0.', body)
                    default = json.loads(body)['entries'][0]['handle']
                    code, body = choices(1)
                    self.assertEqual(code, 200)
                    candidate = json.loads(body)['entries'][0]
                    alternate.assert_called_with(route, servers=('223.5.5.5',), timeout=1.0)
                    self.assertNotEqual(candidate['handle'], default)
                    with patch.object(bridge,'_route_hops',return_value=dict(hops=8)) as read:
                        self.assertEqual(request('OPTIONS','/',**{'X-Phuket-Direct-Choice':'bad'})[0],403)
                        code, hops = request('OPTIONS','/',**{'X-Phuket-Direct-Choice':candidate['handle']})
                        self.assertEqual(code,200)
                        self.assertEqual(json.loads(hops),{'hops':8})
                        read.assert_called_once_with(route,'9.0.0.2')
                    self.assertLessEqual(candidate['ttl'], 15)
                    self.assertNotIn(b'9.0.0.', body)
                    selected.return_value = ('198.18.1.2',)
                    self.assertTrue(json.loads(choices(1)[1])['unsafe'])
                    def connect(choice):
                        return request('CONNECT', service, **{'X-Phuket-Direct-Choice': choice})[0]
                    self.assertEqual(connect('unknown'), 502)
                    route.connect.assert_not_called()
                    route.connect.side_effect = OSError('测试拨号失败')
                    self.assertEqual(connect(candidate['handle']), 502)
                    self.assertEqual(route.connect.call_args.args[:2], ('9.0.0.2', 443))
                    route.connect.assert_called_once()
                finally:
                    server.shutdown()
                    thread.join(3)

    def test_loopback_startup_does_not_use_reverse_dns(self):
        route = net.DirectRoute(name='System')
        with patch.object(socket, 'getfqdn', side_effect=AssertionError('unexpected getfqdn')):
            with bridge.bridge_server(route, dns.Resolver(route), self.token, set(), 1) as server:
                self.assertEqual((server.server_name, server.server_port), server.socket.getsockname())
                self.assertEqual(server.server_name, '127.0.0.1')
                self.assertGreater(server.server_port, 0)

    def test_server_close_wakes_both_ends_of_idle_tunnel(self):
        route = net.DirectRoute(name='System')
        server = bridge.bridge_server(route, lambda host, port: ['127.0.0.1'], self.token, set(), 1)
        with socket.socket() as listener, server:
            listener.bind(('127.0.0.1', 0)); listener.listen(1); listener.settimeout(3)
            port = listener.getsockname()[1]
            thread = threading.Thread(target=server.serve_forever, kwargs={'poll_interval': .02}, daemon=True)
            thread.start()
            try:
                with socket.create_connection(server.server_address, timeout=3) as client:
                    client.sendall(f'CONNECT localhost:{port} HTTP/1.1\r\nProxy-Authorization: {self.auth()}\r\n\r\n'.encode())
                    peer, _ = listener.accept()
                    with peer, client.makefile('rb') as reply:
                        peer.settimeout(3)
                        self.assertIn(b'200', reply.readline()); self.assertEqual(reply.readline(), b'\r\n')
                        with server.clients_lock:
                            self.assertEqual(len(server.clients), 2)
                        server.shutdown()
                        server.server_close()
                        self.assertEqual(peer.recv(1), b''); self.assertEqual(reply.read(1), b'')
            finally:
                server.shutdown(); thread.join(3)

    def test_incremental_sse_survives_idle_and_stdin_eof_closes_open_tunnel(self):
        resume, finish = threading.Event(), threading.Event()
        class Source(BaseHTTPRequestHandler):
            def do_GET(self):
                self.send_response(200); self.send_header('Content-Type', 'text/event-stream'); self.end_headers()
                self.wfile.write(b'data: first\n\n'); self.wfile.flush()
                if resume.wait(5):
                    self.wfile.write(b'data: second\n\n'); self.wfile.flush()
                finish.wait(5)
            def log_message(self, *args):
                pass
        class SourceServer(ThreadingHTTPServer):
            def server_bind(self):
                socketserver.TCPServer.server_bind(self)
                self.server_name, self.server_port = self.server_address[:2]

        src = SourceServer(('127.0.0.1', 0), Source)
        threading.Thread(target=src.serve_forever, daemon=True).start()
        self.addCleanup(src.server_close); self.addCleanup(src.shutdown); self.addCleanup(finish.set); self.addCleanup(resume.set)
        child, port = self.start()
        conn = http.client.HTTPConnection('127.0.0.1', port, timeout=4)
        self.addCleanup(conn.close)
        conn.set_tunnel('localhost', src.server_port, {'Proxy-Authorization': self.auth()}); conn.request('GET', '/events')
        with conn.getresponse() as res:
            self.assertEqual(res.status, 200); self.assertEqual(res.readline(), b'data: first\n'); self.assertEqual(res.readline(), b'\n')
            time.sleep(.7)  # Longer than the configured handshake timeout.
            resume.set(); self.assertEqual(res.readline(), b'data: second\n'); self.assertEqual(res.readline(), b'\n')
            child.stdin.close(); self.assertEqual(child.wait(5), 0); self.assertEqual(res.read(), b'')
        self.assertEqual(child.stdout.read(), b''); self.assertEqual(child.stderr.read(), b'')


if __name__ == '__main__':
    unittest.main()
