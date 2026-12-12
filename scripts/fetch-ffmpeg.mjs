#!/usr/bin/env node
// Download and verify self-contained static ffmpeg + ffprobe binaries for Windows x64 and macOS arm64/x64.
// Pure Node 24 stdlib — zero npm dependencies.
import { execFileSync } from 'node:child_process';
import fs from 'node:fs';
import path from 'node:path';
import zlib from 'node:zlib';

const REPO_ROOT = path.resolve(import.meta.dirname, '..');
const VENDOR_ROOT = path.join(REPO_ROOT, 'vendor', 'ffmpeg');
const MIN_BINARY_BYTES = 1024 * 1024; // > 1 MiB

const TARGETS = {
  'win-x64': {
    platform: 'win',
    arch: 'x64',
    kind: 'win',
    binaries: [
      {
        name: 'ffmpeg.exe',
        url: 'https://github.com/eugeneware/ffmpeg-static/releases/download/b6.1.1/ffmpeg-win32-x64',
        archiveEntry: null,
      },
      {
        name: 'ffprobe.exe',
        url: 'https://registry.npmjs.org/@ffprobe-installer/win32-x64/-/win32-x64-5.1.0.tgz',
        archiveEntry: 'package/ffprobe.exe',
      },
    ],
  },
  'mac-arm64': {
    platform: 'mac',
    arch: 'arm64',
    kind: 'mac',
    binaries: [
      {
        name: 'ffmpeg',
        url: 'https://github.com/eugeneware/ffmpeg-static/releases/download/b6.1.1/ffmpeg-darwin-arm64',
        archiveEntry: null,
      },
      {
        name: 'ffprobe',
        url: 'https://registry.npmjs.org/@ffprobe-installer/darwin-arm64/-/darwin-arm64-5.0.1.tgz',
        archiveEntry: 'package/ffprobe',
      },
    ],
  },
  'mac-x64': {
    platform: 'mac',
    arch: 'x64',
    kind: 'mac',
    binaries: [
      {
        name: 'ffmpeg',
        url: 'https://github.com/eugeneware/ffmpeg-static/releases/download/b6.1.1/ffmpeg-darwin-x64',
        archiveEntry: null,
      },
      {
        name: 'ffprobe',
        url: 'https://registry.npmjs.org/@ffprobe-installer/darwin-x64/-/darwin-x64-5.1.0.tgz',
        archiveEntry: 'package/ffprobe',
      },
    ],
  },
};

const MACHO_MAGICS = new Set([
  0xfeedface, 0xcefaedfe, // Mach-O 32-bit
  0xfeedfacf, 0xcffaedfe, // Mach-O 64-bit
  0xcafebabe, 0xbebafeca, // Universal / Fat 32-bit
  0xcafebabf, 0xbfbafeca, // Universal / Fat 64-bit
]);

function hasValidMagic(buf, kind) {
  if (buf.length < 4) return false;
  if (kind === 'win') {
    return buf[0] === 0x4d && buf[1] === 0x5a; // 'MZ'
  }
  return MACHO_MAGICS.has(buf.readUInt32BE(0));
}

function isValidBinaryFile(filePath, kind) {
  try {
    const st = fs.statSync(filePath);
    if (!st.isFile() || st.size <= MIN_BINARY_BYTES) return false;
    const fd = fs.openSync(filePath, 'r');
    try {
      const header = Buffer.alloc(4);
      if (fs.readSync(fd, header, 0, 4, 0) < 4) return false;
      return hasValidMagic(header, kind);
    } finally {
      fs.closeSync(fd);
    }
  } catch {
    return false;
  }
}

function parseTarSize(field) {
  if (field[0] & 0x80) {
    let value = 0n;
    for (let i = 1; i < field.length; i++) value = (value << 8n) | BigInt(field[i]);
    return Number(value);
  }
  const text = field.toString('ascii').replace(/\0.*$/, '').trim();
  return text ? parseInt(text, 8) : 0;
}

function readTarString(buf, start, length) {
  const slice = buf.subarray(start, start + length);
  const zero = slice.indexOf(0);
  return (zero === -1 ? slice : slice.subarray(0, zero)).toString('utf8');
}

function extractEntryFromTgz(tgzBuffer, wantedPath) {
  const tar = zlib.gunzipSync(tgzBuffer);
  const normalizedTarget = wantedPath.replace(/^\.\/+/, '');
  let offset = 0;
  let paxPath = null;
  let gnuLongName = null;

  while (offset + 512 <= tar.length) {
    const header = tar.subarray(offset, offset + 512);
    if (header.every(b => b === 0)) break;
    const size = parseTarSize(header.subarray(124, 136));
    const typeFlag = String.fromCharCode(header[156] || 48);
    const name = readTarString(header, 0, 100);
    const prefix = readTarString(header, 345, 155);
    const dataStart = offset + 512;
    const dataEnd = dataStart + size;
    if (dataEnd > tar.length) throw new Error(`Truncated tar archive entry: ${name}`);

    if (typeFlag === 'L') {
      gnuLongName = tar.subarray(dataStart, dataEnd).toString('utf8').replace(/\0+$/, '');
    } else if (typeFlag === 'x') {
      const paxText = tar.subarray(dataStart, dataEnd).toString('utf8');
      for (const line of paxText.split('\n')) {
        const match = /^\d+\s+path=(.+)$/.exec(line);
        if (match) paxPath = match[1];
      }
    } else {
      const fullName = (paxPath ?? gnuLongName ?? (prefix ? `${prefix}/${name}` : name)).replace(/^\.\/+/, '');
      paxPath = null;
      gnuLongName = null;
      if (fullName === normalizedTarget && (typeFlag === '0' || typeFlag === '\0')) {
        return Buffer.from(tar.subarray(dataStart, dataEnd));
      }
    }

    offset = dataStart + Math.ceil(size / 512) * 512;
  }
  throw new Error(`Archive entry not found in tgz: ${wantedPath}`);
}

async function downloadBytes(url) {
  let lastError;
  for (let attempt = 1; attempt <= 4; attempt++) {
    try {
      const response = await fetch(url, {
        redirect: 'follow',
        headers: { 'user-agent': 'phuket-switch-fetch-ffmpeg/1.0' },
        signal: AbortSignal.timeout(180_000),
      });
      if (!response.ok) throw new Error(`HTTP ${response.status} ${response.statusText}`);
      return Buffer.from(await response.arrayBuffer());
    } catch (err) {
      lastError = err;
      if (attempt < 4) await new Promise(r => setTimeout(r, attempt * 1500));
    }
  }
  throw new Error(`Failed to download ${url}: ${lastError?.message ?? lastError}`);
}

function finalizeBinary(dest, targetKey, target) {
  if (process.platform === 'darwin' && target.kind === 'mac') {
    fs.chmodSync(dest, 0o755);
    execFileSync('codesign', ['--force', '--sign', '-', dest], { stdio: 'inherit' });
  } else if (process.platform !== 'win32') {
    fs.chmodSync(dest, 0o755);
  }

  const hostMatches = (process.platform === 'win32' && targetKey === 'win-x64')
    || (process.platform === 'darwin' && targetKey === `mac-${process.arch}`);
  if (hostMatches) {
    const out = execFileSync(dest, ['-version'], { encoding: 'utf8', windowsHide: true, timeout: 15_000 });
    const firstLine = out.split(/\r?\n/)[0]?.trim() || 'ok';
    console.log(`[fetch-ffmpeg] verified ${targetKey}/${path.basename(dest)}: ${firstLine}`);
  }
}

function parseArgs(argv) {
  let platform = process.platform === 'win32' ? 'win' : process.platform === 'darwin' ? 'mac' : 'all';
  let force = false;
  for (let i = 0; i < argv.length; i++) {
    const arg = argv[i];
    if (arg === '--force') {
      force = true;
    } else if (arg === '--platform') {
      platform = argv[++i] ?? '';
    } else if (arg.startsWith('--platform=')) {
      platform = arg.slice('--platform='.length);
    } else {
      throw new Error(`Unknown argument: ${arg}`);
    }
  }
  if (!['win', 'mac', 'all'].includes(platform)) {
    throw new Error(`Invalid --platform value "${platform}". Expected win, mac, or all.`);
  }
  return { platform, force };
}

async function main() {
  const { platform, force } = parseArgs(process.argv.slice(2));
  const selected = Object.entries(TARGETS).filter(([, cfg]) => platform === 'all' || cfg.platform === platform);

  for (const [targetKey, target] of selected) {
    const outDir = path.join(VENDOR_ROOT, targetKey);
    fs.mkdirSync(outDir, { recursive: true });

    for (const item of target.binaries) {
      const dest = path.join(outDir, item.name);
      if (!force && isValidBinaryFile(dest, target.kind)) {
        console.log(`[fetch-ffmpeg] cached ${targetKey}/${item.name} (${fs.statSync(dest).size} bytes)`);
        finalizeBinary(dest, targetKey, target);
        continue;
      }

      console.log(`[fetch-ffmpeg] downloading ${targetKey}/${item.name} from ${item.url}`);
      const raw = await downloadBytes(item.url);
      const payload = item.archiveEntry ? extractEntryFromTgz(raw, item.archiveEntry) : raw;

      if (payload.length <= MIN_BINARY_BYTES) {
        throw new Error(`${targetKey}/${item.name} is too small (${payload.length} bytes <= ${MIN_BINARY_BYTES})`);
      }
      if (!hasValidMagic(payload, target.kind)) {
        throw new Error(`${targetKey}/${item.name} failed magic-byte validation (${payload.subarray(0, 4).toString('hex')})`);
      }

      const tmp = `${dest}.tmp-${process.pid}`;
      fs.writeFileSync(tmp, payload);
      fs.renameSync(tmp, dest);
      console.log(`[fetch-ffmpeg] saved ${targetKey}/${item.name} (${payload.length} bytes)`);
      finalizeBinary(dest, targetKey, target);
    }
  }
}

main().catch(err => {
  console.error(`[fetch-ffmpeg] ERROR: ${err instanceof Error ? err.message : String(err)}`);
  process.exit(1);
});
