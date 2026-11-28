"""Offline Darwin command and socket fixtures; never inspect the host's interfaces."""
import io
import json
import socket
import struct
import subprocess
import unittest
from unittest.mock import MagicMock, call, patch

import direct_bridge as bridge
import direct_dns as dns
import direct_net as net


PORTS = '''Hardware Port: Wi-Fi
Device: en0
Ethernet Address: 00:01:02:03:04:05

Hardware Port: USB Ethernet
Device: en5

Hardware Port: Ethernet
Device: en4

Hardware Port: Thunderbolt Ethernet
Device: en3

Hardware Port: USB LAN
Device: en2

Hardware Port: Ethernet
Device: utun4

Hardware Port: Thunderbolt Bridge
Device: bridge0

Hardware Port: Virtual VPN adapter
Device: en9
'''
INET = '''Routing tables
Internet:
Destination        Gateway            Flags   Refs Use Netif Expire
default            10.10.0.1          UGSc       0   0 utun4
default            192.0.2.5          UGScIg     0   0 en5
default            192.0.2.1          UGScg      0   0 en0
default            192.0.2.3          UGScIg     0   0 en3
default            192.0.2.2          UGScIg     0   0 en2
default            192.0.2.9          UGScIg     0   0 en9
0/1                10.10.0.1          UGSc       0   0 utun4
'''
INET6 = '''Internet6:
Destination Gateway         Flags  Netif Expire
default     fe80::1%utun4   UGcIg  utun4
default     fe80::1%en4     UGcg   en4
default     fe80::1%en5     UGcIg  en0
'''
IFCONFIG = '''en0: flags=8863<UP,BROADCAST,SMART,RUNNING,SIMPLEX,MULTICAST> mtu 1500
\tinet 198.18.0.3 netmask 0xffffff00
\tinet 192.0.2.10 netmask 0xffffff00 broadcast 192.0.2.255
\tinet6 fe80::2%en0 prefixlen 64 secured scopeid 0x7
\tstatus: active
en5: flags=8863<UP,BROADCAST,RUNNING,SIMPLEX,MULTICAST> mtu 1500
\tinet 192.0.2.50 netmask 0xffffff00
\tstatus: active
en4: flags=8863<UP,BROADCAST,RUNNING,SIMPLEX,MULTICAST> mtu 1500
\tinet6 2001:db8::bad prefixlen 64 tentative
\tinet6 2001:db8::40 prefixlen 64 autoconf secured
\tstatus: active
en3: flags=8863<UP,BROADCAST,RUNNING,SIMPLEX,MULTICAST> mtu 1500
\tinet 192.0.2.30 netmask 0xffffff00
\tstatus: inactive
en2: flags=8863<UP,BROADCAST,RUNNING,SIMPLEX,MULTICAST> mtu 1500
\tinet 169.254.0.1 netmask 0xffff0000
utun4: flags=8051<UP,POINTOPOINT,RUNNING,MULTICAST> mtu 1380
\tinet 10.10.0.2 netmask 0xffffffff
'''
SCUTIL = '''DNS configuration
resolver #1
  search domain[0] : lan.example
  nameserver[0] : 192.0.2.53
resolver #2
  domain : only.example
  nameserver[0] : 192.0.2.99
resolver #3
  nameserver[0] : 192.0.2.88
  reach : 0x00000000 (Not Reachable)

DNS configuration (for scoped queries)
resolver #1
  nameserver[0] : 192.0.2.54
  nameserver[1] : 192.0.2.53
  nameserver[2] : 198.19.0.1
  nameserver[3] : ::1
  if_index : 7 (en0)
  flags : Scoped, Request A records
resolver #2
  nameserver[0] : 10.10.0.1
  if_index : 12 (utun4)
  flags : Scoped, Request A records
resolver #3
  nameserver[0] : fe80::1%en4
  nameserver[1] : 2001:db8::53
  if_index : 14 (en4)
resolver #4
  nameserver[0] : 192.0.2.98
  flags : Scoped, Request A records
'''


class DarwinRouteTests(unittest.TestCase):
    def setUp(self):
        self.tables = {
            ('/usr/sbin/networksetup', '-listallhardwareports'): PORTS,
            ('/usr/sbin/netstat', '-rn', '-f', 'inet'): INET,
            ('/usr/sbin/netstat', '-rn', '-f', 'inet6'): INET6,
            ('/sbin/ifconfig', '-a'): IFCONFIG,
            ('/usr/sbin/scutil', '--dns'): SCUTIL,
        }
        def fixture(argv, **kwargs):
            self.assertIsInstance(argv, list)
            self.assertFalse(kwargs.get('shell'))
            self.assertGreater(kwargs['timeout'], 0)
            return subprocess.CompletedProcess(argv, 0, self.tables[tuple(argv)].encode())
        for p in (patch.object(net.sys, 'platform', 'darwin'), patch.object(subprocess, 'run', side_effect=fixture),
                  patch.object(socket, 'if_nametoindex', side_effect={'en0': 7, 'en5': 15, 'en4': 14}.__getitem__),
                  patch.object(socket, 'getaddrinfo', side_effect=AssertionError('unexpected system resolver'))):
            p.start(); self.addCleanup(p.stop)

    def test_discovery_selection_and_inspect_schema(self):
        routes = net.list_physical_routes()
        self.assertEqual([r.name for r in routes], ['en0', 'en5', 'en4'])
        self.assertEqual(routes[0].to_dict(), dict(name='en0', description='Wi-Fi', index=7, ipv4='192.0.2.10', ipv6=None,
                                                   gateway='192.0.2.1', metric=0, dnsServers=['192.0.2.54', '192.0.2.53'], systemRoute=False))
        self.assertIs(net.pick_direct_route('EN5', routes=routes), routes[1])
        self.assertIs(net.pick_direct_route('14', routes=routes), routes[2])
        self.assertEqual((routes[2].ipv6, routes[2].gateway, routes[2].dns_servers), ('2001:db8::40', 'fe80::1%en4', ('2001:db8::53',)))
        with patch.object(bridge.sys, 'argv', ['bridge', '--inspect-routes', '--interface', 'en4']), patch('sys.stdout', new_callable=io.StringIO) as out:
            self.assertEqual(bridge.main(), 0)
        self.assertEqual(json.loads(out.getvalue()), {'ok': True, 'selected': routes[2].to_dict(), 'adapters': [r.to_dict() for r in routes]})

    def test_dns_override_and_family_specific_bound_fallback(self):
        self.tables['/usr/sbin/scutil', '--dns'] = 'resolver #1\n  nameserver[0] : 127.0.0.1\n  nameserver[1] : 198.18.0.1\n'
        v4, _, v6 = net.list_physical_routes()
        self.assertEqual(v4.dns_servers, ('1.1.1.1', '8.8.8.8'))
        self.assertEqual(v6.dns_servers, ('2606:4700:4700::1111', '2001:4860:4860::8888'))
        self.assertFalse(dns.Resolver(v6).system_dns)
        v4, _, v6 = net.list_physical_routes(['192.0.2.55'])
        self.assertEqual(v4.dns_servers, ('192.0.2.55',))
        self.assertEqual(v6.dns_servers, ())  # Never silently replace an explicit override.
        with self.assertRaises(OSError):
            dns.Resolver(v6)('test.invalid', 443)
        for invalid in ('::1', '198.19.0.1', 'fe80::1%utun4', '0.0.0.0', '224.0.0.1'):
            with self.subTest(invalid=invalid), self.assertRaises(ValueError):
                net.list_physical_routes([invalid])

    def test_no_physical_default_or_index_fails_closed(self):
        with patch.object(socket, 'if_nametoindex', side_effect=OSError):
            with self.assertRaises(OSError):
                net.pick_direct_route()
        self.tables['/usr/sbin/netstat', '-rn', '-f', 'inet'] = 'default 10.10.0.1 UGSc utun4'
        self.tables['/usr/sbin/netstat', '-rn', '-f', 'inet6'] = 'default fe80::1%utun4 UGcI utun4'
        self.assertEqual(net.list_physical_routes(), [])
        with self.assertRaises(OSError):
            net.pick_direct_route('en0')

    def test_tcp_and_udp_bind_interface_then_source_before_connect(self):
        route = net.DirectRoute(0x01020304, 'en0', '192.0.2.10', '2001:db8::10')
        for platform in ('darwin', 'win32'):
            for fam, dest, source in [(socket.AF_INET, '192.0.2.53', (route.ipv4, 0)), (socket.AF_INET6, '2001:db8::53', (route.ipv6, 0, 0, 0))]:
                ipv4 = fam == socket.AF_INET
                if platform == 'darwin':
                    option = getattr(socket, 'IP_BOUND_IF', 25) if ipv4 else getattr(socket, 'IPV6_BOUND_IF', 125)
                else:
                    option = getattr(socket, 'IP_UNICAST_IF' if ipv4 else 'IPV6_UNICAST_IF', 31)
                index = struct.pack('!I' if platform == 'win32' and ipv4 else '=I', route.index)
                for fn, typ in [(route.connect_udp, socket.SOCK_DGRAM), (route.connect, socket.SOCK_STREAM)]:
                    with self.subTest(platform=platform, fam=fam, typ=typ), patch.object(net.sys, 'platform', platform), patch.object(socket, 'socket') as factory:
                        sock = fn(dest, 53, 2)
                        factory.assert_called_once_with(fam, typ)
                        self.assertEqual(sock.method_calls, [call.settimeout(2),
                            call.setsockopt(socket.IPPROTO_IP if ipv4 else socket.IPPROTO_IPV6, option, index),
                            call.bind(source), call.connect((dest, 53) if ipv4 else (dest, 53, 0, 0))])

    def test_binding_failure_closes_socket_before_connect(self):
        route = net.pick_direct_route()
        with patch.object(socket, 'socket') as factory:
            sock = factory.return_value
            sock.setsockopt.side_effect = OSError('interface unavailable')
            with self.assertRaises(OSError):
                route.connect('192.0.2.80', 443, 1)
            sock.close.assert_called_once(); sock.bind.assert_not_called(); sock.connect.assert_not_called()

    def test_dns_truncation_rebinds_tcp_to_same_interface(self):
        route = net.pick_direct_route()
        udp, tcp = MagicMock(), MagicMock()
        for sock in (udp, tcp):
            sock.__enter__.return_value = sock
        tcp.recv.side_effect = [b'\x00\x01', b'x']
        answer = (['192.0.2.80'], 'test.invalid', 60)
        with patch.object(socket, 'socket', side_effect=[udp, tcp]) as factory, patch.object(dns, '_parse', side_effect=[None, answer]):
            self.assertEqual(dns._query(route, route.dns_servers[0], 'test.invalid', 1, 1), answer)
        self.assertEqual(factory.call_args_list, [call(socket.AF_INET, socket.SOCK_DGRAM), call(socket.AF_INET, socket.SOCK_STREAM)])
        for sock in (udp, tcp):
            sock.setsockopt.assert_called_once_with(socket.IPPROTO_IP, getattr(socket, 'IP_BOUND_IF', 25), struct.pack('=I', route.index))
            sock.bind.assert_called_once_with((route.ipv4, 0)); sock.connect.assert_called_once_with((route.dns_servers[0], 53))


if __name__ == '__main__':
    unittest.main()
