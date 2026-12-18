import dns from 'node:dns/promises';
import { BlockList, isIP } from 'node:net';
import { ApiError } from './common.js';

const blocked = new BlockList();
for (const [address, prefix] of [['0.0.0.0', 8], ['10.0.0.0', 8], ['100.64.0.0', 10], ['127.0.0.0', 8], ['169.254.0.0', 16],
  ['172.16.0.0', 12], ['192.0.0.0', 24], ['192.0.2.0', 24], ['192.168.0.0', 16], ['198.18.0.0', 15], ['198.51.100.0', 24],
  ['203.0.113.0', 24], ['224.0.0.0', 3]] as const) blocked.addSubnet(address, prefix);
const globalV6 = new BlockList(); globalV6.addSubnet('2000::', 3, 'ipv6');
for (const [address, prefix] of [['2001:db8::', 32], ['2001::', 32], ['2002::', 16]] as const) blocked.addSubnet(address, prefix, 'ipv6');
export const isPublic = (ip: string) => isIP(ip) === 4 ? !blocked.check(ip) : globalV6.check(ip, 'ipv6') && !blocked.check(ip, 'ipv6');

/** Dial this numeric address, but keep the original URL's HTTP Host and TLS identity. */
export async function publicConnectTarget(url: URL): Promise<URL> {
  const host = url.hostname.replace(/^\[|\]$/g, '').replace(/\.$/, ''), literal = isIP(host);
  const denied = new ApiError(502, 'IMAGE_ASSET_DENIED', '生图服务返回了不允许下载的图片地址。');
  if (!literal && (!host.includes('.') || host.endsWith('.localhost') || host.endsWith('.local'))) throw denied;
  const addresses = literal ? [{ address: host, family: literal }] : await dns.lookup(host, { all: true });
  if (!addresses.length || !addresses.every(a => isPublic(a.address))) throw denied;
  const first = addresses.find(a => a.family === 4) ?? addresses[0], target = new URL(url);
  target.hostname = first.family === 4 ? first.address : `[${first.address}]`;
  return target;
}
