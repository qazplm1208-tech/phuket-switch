import { execFile, execFileSync } from 'node:child_process';
import { createHash, randomUUID } from 'node:crypto';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import type { Provider, ProxySettings, VideoBridgeMode } from '../shared/types.js';
import { isAstraModel, isOnlyAstraGroup } from '../shared/constants.js';
import { ApiError, conflict, isPhuketApiHost, isRecord, redactRecognizable, stripV1 } from './common.js';
import { readJson } from './httpClient.js';
import type { Wire } from './translatedSse.js';
import { adaptiveFetch, isLoopbackUrl, readBodyBytes } from './upstreamTransport.js';

export const MAX_RAW_MEDIA_BYTES = 512 * 1024 * 1024;
export const MAX_MEDIA_FILES_PER_ITEM = 4;
export const MAX_INLINE_DATA_URL_CHARS = 52_428_800; // OpenAI exact 50 MiB limit incl. data: prefix
const MAX_UPLOADED_AUDIO_BYTES = 100 * 1024 * 1024;
export const MAX_AUDIO_DURATION_SECONDS = 1200;
export const MAX_AUDIO_WAV_BYTES = 24 * 1024 * 1024;
export const MIN_VIDEO_AUDIO_SECONDS = 0.0125;
export const MAX_VIDEO_FRAMES_PER_CALL = 48;
export const MAX_VIDEO_TOOL_ROUNDS = 12;
export const MAX_AUDIO_ROUTE_RETRIES = 2;
const FFMPEG_TIMEOUT_MS = 60_000;
const MAX_EXEC_BUFFER = 16 * 1024 * 1024;
const MAX_CACHE_ENTRIES = 16;
const MAX_CACHE_BYTES = 64 * 1024 * 1024;
const MAX_VIDEO_REGISTRY_ENTRIES = 64;
const MAX_DIAGNOSTIC_CHARS = 2000;

export const AUDIO_EXTS = new Set(['.mp3', '.wav', '.m4a', '.ogg', '.opus', '.flac', '.aac', '.wma', '.pcm']);
export const VIDEO_EXTS = new Set(['.mp4', '.mov', '.mkv', '.avi', '.m4v', '.flv', '.ts', '.wmv']);
export const DUAL_EXTS = new Set(['.webm']);
export const ALL_MEDIA_EXTS = new Set([...AUDIO_EXTS, ...VIDEO_EXTS, ...DUAL_EXTS]);

const DIRECT_AUDIO_MIMES: Record<string, string> = {
  '.mp3': 'audio/mpeg',
  '.wav': 'audio/wav',
  '.m4a': 'audio/mp4',
  '.ogg': 'audio/ogg',
  '.webm': 'audio/webm',
};

const TRANSCODE_AUDIO_EXTS = new Set(['.flac', '.aac', '.opus', '.wma']);

const VIDEO_MIMES: Record<string, string> = {
  '.mp4': 'video/mp4',
  '.mov': 'video/quicktime',
  '.mkv': 'video/x-matroska',
  '.avi': 'video/x-msvideo',
  '.m4v': 'video/x-m4v',
  '.flv': 'video/x-flv',
  '.ts': 'video/mp2t',
  '.wmv': 'video/x-ms-wmv',
  '.webm': 'video/webm',
};

const MEDIA_EXT_PATTERN = [...ALL_MEDIA_EXTS].map(ext => ext.slice(1)).join('|');
const RESERVED_WIN_DEVICE = /^(?:CON|PRN|AUX|NUL|COM[1-9]|LPT[1-9])$/i;
const CODEX_BOILERPLATE_MARKERS = ['# AGENTS.md instructions', '<INSTRUCTIONS>', '<environment_context>', '<turn_aborted>'] as const;
const EXCLUDED_MODEL_FAMILY = /(?:^|[/:_-])(?:claude|anthropic|gemini|deepseek|grok|xai|kimi|moonshot|glm|zhipu|qwen|minimax|llama|mistral|sonar|command|doubao|ernie|yi|gpt-image|sora|veo|kling|dall-e)(?:$|[/:._-])/i;
const EXCLUDED_PLATFORM = /anthropic|claude|gemini|deepseek|grok|xai|kimi|moonshot|glm|zhipu|qwen|minimax/i;
const OPENAI_ELIGIBLE_MODEL = /^(?:openai\/)?(?:gpt-|chatgpt-|codex|o[134](?:-|$))|(?:^|[-_/:])(?:astra|codex)(?:[-_]|$)/i;

export interface VideoMetadata {
  duration_seconds: number;
  width: number;
  height: number;
  has_audio: boolean;
  source_fps: number;
}

export interface VideoRegistryEntry {
  videoId: string;
  filePath: string;
  mtimeMs: number;
  size: number;
  metadata: VideoMetadata;
}

export interface VideoRegistryLike {
  get(videoId: string): VideoRegistryEntry | undefined;
  has?(videoId: string): boolean;
}

interface BridgedMediaRef {
  filePath: string;
  size: number;
  mtimeMs: number;
  label: Wire;
  part: Wire;
  probe: MediaProbeResult | null;
}

export interface MediaBridgeResult {
  modified: boolean;
  hasAudio: boolean;
  hasClientVideo: boolean;
  hasServerVideo: boolean;
  videoIds: string[];
  bridgedVideos: BridgedMediaRef[];
  bridgedAudios: BridgedMediaRef[];
  injectedVideoTool: boolean;
  usedVideoFallback: boolean;
  usedAudioFallback: boolean;
}

export function emptyMediaBridge(): MediaBridgeResult {
  return {
    modified: false, hasAudio: false, hasClientVideo: false, hasServerVideo: false, videoIds: [],
    bridgedVideos: [], bridgedAudios: [], injectedVideoTool: false, usedVideoFallback: false, usedAudioFallback: false,
  };
}

export interface PrepareMediaBridgeOptions {
  body: Wire;
  provider: Provider;
  model: string;
  settings: ProxySettings;
  signal?: AbortSignal;
  translated?: boolean;
  sessionHasClientVideo?: boolean;
}

interface CachedAudioPayload {
  kind: 'audio';
  audioUrl: string;
  mime: string;
  format?: { type: 'audio/pcm'; sample_rate: number };
  transcoded: boolean;
}

interface CachedServerFile {
  kind: 'server-file';
  fileId: string;
}

interface CachedFrames {
  kind: 'frames';
  frames: { time: number; image: string }[];
  subtitles: string;
}

type CachedMediaEntry = CachedAudioPayload | CachedServerFile | CachedFrames;

class BoundedLruCache<V> {
  private readonly entries = new Map<string, { value: V; bytes: number }>();
  private totalBytes = 0;

  constructor(private readonly maxEntries: number, private readonly maxBytes: number) {}

  get(key: string): V | undefined {
    const hit = this.entries.get(key);
    if (!hit) return undefined;
    this.entries.delete(key);
    this.entries.set(key, hit);
    return hit.value;
  }

  has(key: string): boolean {
    return this.entries.has(key);
  }

  set(key: string, value: V, bytes: number): void {
    const weight = Math.max(1, bytes);
    if (weight > this.maxBytes) return;
    const prev = this.entries.get(key);
    if (prev) {
      this.totalBytes -= prev.bytes;
      this.entries.delete(key);
    }
    this.entries.set(key, { value, bytes: weight });
    this.totalBytes += weight;
    while (this.entries.size > this.maxEntries || this.totalBytes > this.maxBytes) {
      const oldestKey = this.entries.keys().next().value;
      if (oldestKey === undefined) break;
      const oldest = this.entries.get(oldestKey)!;
      this.entries.delete(oldestKey);
      this.totalBytes -= oldest.bytes;
    }
  }

  clear(): void {
    this.entries.clear();
    this.totalBytes = 0;
  }

  get size(): number {
    return this.entries.size;
  }

  get bytes(): number {
    return this.totalBytes;
  }
}

const mediaPayloadCache = new BoundedLruCache<CachedMediaEntry>(MAX_CACHE_ENTRIES, MAX_CACHE_BYTES);
const videoRegistry = new BoundedLruCache<VideoRegistryEntry>(MAX_VIDEO_REGISTRY_ENTRIES, 4 * 1024 * 1024);
const providerCapabilities = new Map<string, { videoUnsupported?: number; audioUnsupported?: number }>();
const capabilityTtl = 15 * 60_000;

function capabilityKey(provider: Provider, model: string): string {
  const fingerprint = createHash('sha256').update(provider.apiKey).digest('hex').slice(0, 12);
  return `${provider.id}:${provider.baseUrl}:${fingerprint}:${model}`;
}

export function clearProviderMediaCapabilities(providerId?: string): void {
  if (providerId === undefined) providerCapabilities.clear();
  else for (const key of providerCapabilities.keys()) if (key.startsWith(`${providerId}:`)) providerCapabilities.delete(key);
}

export function markProviderMediaUnsupported(provider: Provider, model: string, kind: 'video' | 'audio'): void {
  const now = Date.now();
  for (const [key, entry] of providerCapabilities) {
    if (Math.max(entry.videoUnsupported ?? 0, entry.audioUnsupported ?? 0) <= now) providerCapabilities.delete(key);
  }
  const key = capabilityKey(provider, model);
  providerCapabilities.set(key, { ...providerCapabilities.get(key), [`${kind}Unsupported`]: now + capabilityTtl });
}

export function isProviderMediaUnsupported(provider: Provider, model: string, kind: 'video' | 'audio'): boolean {
  return (providerCapabilities.get(capabilityKey(provider, model))?.[`${kind}Unsupported`] ?? 0) > Date.now();
}

export function getVideoRegistry(): VideoRegistryLike {
  return videoRegistry;
}

export function clearMediaBridgeCaches(): void {
  mediaPayloadCache.clear();
  videoRegistry.clear();
  clearProviderMediaCapabilities();
}

const binaryCache = new Map<'ffmpeg' | 'ffprobe', string | null>();

export function resetMediaBinaryCache(): void {
  binaryCache.clear();
}

function isRegularOrExecutableFile(candidate: string): boolean {
  try {
    return fs.statSync(candidate).isFile();
  } catch {
    return false;
  }
}

function isWindowsLowIntegrityBinary(candidate: string): boolean {
  if (process.platform !== 'win32') return false;
  try {
    const out = execFileSync('icacls.exe', [candidate], { encoding: 'utf8', windowsHide: true, timeout: 3000, stdio: ['ignore', 'pipe', 'ignore'] });
    return /Mandatory Label\\Low Mandatory Level/i.test(out);
  } catch {
    return false;
  }
}

function scanBinsUnder(rootDir: string, exeName: string, maxDepth: number, filterName?: RegExp): string[] {
  const results: string[] = [];
  const queue: { dir: string; depth: number }[] = [{ dir: rootDir, depth: 0 }];
  let visited = 0;
  while (queue.length && visited < 128) {
    const { dir, depth } = queue.shift()!;
    visited++;
    for (const candidate of [path.join(dir, exeName), path.join(dir, 'bin', exeName)]) {
      if (isRegularOrExecutableFile(candidate)) results.push(candidate);
    }
    if (depth >= maxDepth) continue;
    let entries: fs.Dirent[];
    try {
      entries = fs.readdirSync(dir, { withFileTypes: true });
    } catch {
      continue;
    }
    for (const entry of entries) {
      if (!entry.isDirectory()) continue;
      if (depth === 0 && filterName && !filterName.test(entry.name)) continue;
      queue.push({ dir: path.join(dir, entry.name), depth: depth + 1 });
    }
  }
  return results;
}

export function bundledMediaBinDirs(): string[] {
  const dirs: string[] = [];
  const osTag = process.platform === 'win32' ? 'win' : process.platform === 'darwin' ? 'mac' : process.platform;
  const target = `${osTag}-${process.arch}`;
  const here = import.meta.dirname;
  // Packaged layout: <resources>/app/dist/server -> <resources>/bin
  dirs.push(path.resolve(here, '..', '..', '..', 'bin'));
  if (typeof process.resourcesPath === 'string' && process.resourcesPath) {
    dirs.push(path.join(process.resourcesPath, 'bin'));
  }
  // Built local layout (<repo>/dist/server) & dev tsx layout (<repo>/server)
  dirs.push(
    path.resolve(here, '..', '..', 'vendor', 'ffmpeg', target),
    path.resolve(here, '..', 'vendor', 'ffmpeg', target),
  );
  return [...new Set(dirs)];
}

export function findMediaBinary(name: 'ffmpeg' | 'ffprobe'): string | null {
  if (binaryCache.has(name)) return binaryCache.get(name)!;
  const isWin = process.platform === 'win32';
  const exeName = isWin ? `${name}.exe` : name;
  const candidates: string[] = [];

  const envDir = process.env.PHUKET_FFMPEG_DIR?.trim();
  if (envDir) {
    candidates.push(path.join(envDir, exeName), path.join(envDir, 'bin', exeName));
  }

  for (const bundledDir of bundledMediaBinDirs()) {
    candidates.push(path.join(bundledDir, exeName));
  }

  for (const dir of (process.env.PATH ?? '').split(path.delimiter)) {
    const clean = dir.trim().replace(/^"|"$/g, '');
    if (clean) candidates.push(path.join(clean, exeName));
  }

  if (isWin) {
    const programFiles = process.env.ProgramFiles || 'C:\\Program Files';
    const programFilesX86 = process.env['ProgramFiles(x86)'] || 'C:\\Program Files (x86)';
    const localAppData = process.env.LOCALAPPDATA || path.join(os.homedir(), 'AppData', 'Local');
    const programData = process.env.ProgramData || 'C:\\ProgramData';
    const home = os.homedir();

    for (const dir of [
      path.join(programFiles, 'FFmpeg'),
      path.join(programFilesX86, 'FFmpeg'),
      'C:\\ffmpeg',
    ]) {
      candidates.push(...scanBinsUnder(dir, exeName, 2));
    }

    candidates.push(...scanBinsUnder(path.join(localAppData, 'Programs'), exeName, 2, /ffmpeg/i));
    candidates.push(path.join(localAppData, 'Microsoft', 'WinGet', 'Links', exeName));
    candidates.push(...scanBinsUnder(path.join(localAppData, 'Microsoft', 'WinGet', 'Packages'), exeName, 3, /ffmpeg/i));
    candidates.push(
      path.join(home, 'scoop', 'shims', exeName),
      path.join(home, 'scoop', 'apps', 'ffmpeg', 'current', 'bin', exeName),
      path.join(programData, 'chocolatey', 'bin', exeName),
      path.join(programData, 'chocolatey', 'lib', 'ffmpeg', 'tools', 'ffmpeg', 'bin', exeName),
    );
  } else {
    candidates.push(
      path.join('/opt/homebrew/bin', exeName),
      path.join('/usr/local/bin', exeName),
      path.join('/usr/bin', exeName),
    );
  }

  let fallbackLowIl: string | null = null;
  let found: string | null = null;
  for (const candidate of candidates) {
    if (!isRegularOrExecutableFile(candidate)) continue;
    if (isWindowsLowIntegrityBinary(candidate)) {
      fallbackLowIl ??= candidate;
      continue;
    }
    found = candidate;
    break;
  }
  found ??= fallbackLowIl;
  binaryCache.set(name, found);
  return found;
}

function runExecFile(bin: string, args: string[], signal?: AbortSignal, timeoutMs = FFMPEG_TIMEOUT_MS): Promise<{ stdout: string; stderr: string }> {
  signal?.throwIfAborted();
  return new Promise((resolve, reject) => {
    execFile(bin, args, { shell: false, windowsHide: true, timeout: timeoutMs, maxBuffer: MAX_EXEC_BUFFER, signal }, (err, stdout, stderr) => {
      if (err) {
        reject(err);
        return;
      }
      resolve({ stdout: String(stdout ?? ''), stderr: String(stderr ?? '') });
    });
  });
}

function withTempDir<T>(fn: (dir: string) => Promise<T>): Promise<T> {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'phuket-media-'));
  return fn(dir).finally(() => {
    try {
      fs.rmSync(dir, { recursive: true, force: true, maxRetries: 3 });
    } catch { /* best-effort temp cleanup */ }
  });
}

function hasWindowsReservedName(filePath: string): boolean {
  const segments = filePath.split(/[\\/]+/);
  for (let i = 0; i < segments.length; i++) {
    const seg = segments[i];
    if (!seg || (i === 0 && /^[A-Za-z]:$/.test(seg))) continue;
    const cleaned = seg.replace(/[. ]+$/, '');
    const stem = cleaned.split('.')[0] ?? '';
    if (RESERVED_WIN_DEVICE.test(stem)) return true;
  }
  return false;
}

function looksLikeMpegTs(filePath: string): boolean {
  let fd: number | undefined;
  try {
    fd = fs.openSync(filePath, 'r');
    const buf = Buffer.alloc(768);
    const n = fs.readSync(fd, buf, 0, buf.length, 0);
    if (n < 188) return false;
    if (n >= 376 && buf[0] === 0x47 && buf[188] === 0x47) return true;
    if (n >= 388 && buf[4] === 0x47 && buf[196] === 0x47) return true;
    if (buf[0] === 0x47) {
      for (let i = 0; i < n; i++) {
        const b = buf[i];
        if (b === 0 || (b < 0x09) || (b > 0x0d && b < 0x20)) return true;
      }
    }
    return false;
  } catch {
    return false;
  } finally {
    if (fd !== undefined) {
      try { fs.closeSync(fd); } catch { /* ignore */ }
    }
  }
}

function normalizeLocalCandidate(raw: string, allowedRoots?: readonly string[]): string | null {
  let text = raw.trim();
  if (!text || text.includes('\0')) return null;
  if ((text.startsWith('"') && text.endsWith('"')) || (text.startsWith("'") && text.endsWith("'")) || (text.startsWith('`') && text.endsWith('`'))) {
    text = text.slice(1, -1).trim();
  }
  if (!text || text.includes('\0')) return null;

  if (/^file:\/\//i.test(text)) {
    try {
      text = fileURLToPath(text);
    } catch {
      return null;
    }
  } else if (/^[a-zA-Z][a-zA-Z0-9+.-]*:\/\//.test(text)) {
    return null;
  }

  // Reject Windows device namespaces (\\.\, \\?\) and remote SMB UNC paths (\\host\share).
  if (/^\\\\/.test(text) || /^\/\//.test(text)) return null;

  const isWinAbs = /^[A-Za-z]:[\\/]/.test(text);
  const isPosixAbs = text.startsWith('/');
  // 禁止跨平台误解析盘符、设备路径和 Windows 备用数据流。
  if (process.platform === 'win32' ? (!isWinAbs || text.slice(2).includes(':')) : !isPosixAbs) return null;
  const resolved = path.resolve(text);
  // 未指定目录时允许所有本地目录。显式设置的范围同时约束首次读取和视频回调。
  if (allowedRoots?.length && !allowedRoots.some(root => {
    const base = path.resolve(root);
    if (!path.isAbsolute(root) || /^(?:\\\\|\/\/)/.test(root) || base === path.parse(base).root) return false;
    const inside = (dir: string, file: string) => {
      const rel = path.relative(dir, file);
      return !!rel && rel !== '..' && !rel.startsWith('..' + path.sep) && !path.isAbsolute(rel);
    };
    if (!inside(base, resolved)) return false;
    try { return inside(fs.realpathSync(base), fs.realpathSync(resolved)); }
    catch { return false; }
  })) return null;
  const ext = path.extname(resolved).toLowerCase();
  if (!ALL_MEDIA_EXTS.has(ext)) return null;
  if (hasWindowsReservedName(resolved)) return null;

  let st: fs.Stats;
  try {
    st = fs.lstatSync(resolved);
  } catch {
    return null;
  }
  if (!st.isFile() || st.isSymbolicLink()) return null;
  if (st.size <= 0 || st.size > MAX_RAW_MEDIA_BYTES) return null;

  // Guard TypeScript source files (.ts) from being misclassified as MPEG-TS video.
  if (ext === '.ts' && !looksLikeMpegTs(resolved)) return null;

  return resolved;
}

export function extractLocalMediaPaths(text: string, allowedRoots?: readonly string[]): string[] {
  if (!text) return [];
  const rawCandidates: string[] = [];

  // 1. Codex Desktop "# Files mentioned by the user:" heading lines (preserving spaces)
  const codexFileHeading = /^##\s+[^\r\n:]+:\s+([^\r\n]+)$/gm;
  for (const m of text.matchAll(codexFileHeading)) {
    if (m[1]) rawCandidates.push(m[1].trim());
  }

  // 2. Quoted or backticked file:/// URIs and local absolute paths (preserving spaces)
  const quotedFileUri = new RegExp(`(["'\`])(file:\\/\\/\\/[^"'\\r\\n]+?\\.(?:${MEDIA_EXT_PATTERN}))\\1`, 'gi');
  for (const m of text.matchAll(quotedFileUri)) {
    if (m[2]) rawCandidates.push(m[2]);
  }
  const unquotedFileUri = new RegExp(`file:\\/\\/\\/[^\\s"'\`<>|)\\]]+?\\.(?:${MEDIA_EXT_PATTERN})(?![A-Za-z0-9_])(?!(?:\\.[A-Za-z0-9_]))`, 'gi');
  for (const m of text.matchAll(unquotedFileUri)) {
    rawCandidates.push(m[0]);
  }

  const quotedLocalPath = new RegExp(`(["'\`])((?:[A-Za-z]:[\\\\/]|\\/(?!\\/))[^"'\`\\r\\n*?<>|]+?\\.(?:${MEDIA_EXT_PATTERN}))\\1`, 'gi');
  for (const m of text.matchAll(quotedLocalPath)) {
    if (m[2]) rawCandidates.push(m[2]);
  }

  // 3. Unquoted Windows drive paths (preserving spaces; forbids ':' inside body to prevent spanning across paths)
  const unquotedWinPath = new RegExp(`(?<![A-Za-z0-9_])([A-Za-z]:[\\\\/][^\\r\\n"'\`<>|*?:]+?\\.(?:${MEDIA_EXT_PATTERN}))(?![A-Za-z0-9_])(?!(?:\\.[A-Za-z0-9_]))`, 'gi');
  for (const m of text.matchAll(unquotedWinPath)) {
    if (m[1]) rawCandidates.push(m[1]);
  }

  // 4. Unquoted POSIX absolute paths
  const unquotedPosixPath = new RegExp(`(?:^|[\\s(\\[=,:;，。：；「【])(\\/(?!\\/)[^\\s"'\`<>|*?]+?\\.(?:${MEDIA_EXT_PATTERN}))(?![A-Za-z0-9_])(?!(?:\\.[A-Za-z0-9_]))`, 'gi');
  for (const m of text.matchAll(unquotedPosixPath)) {
    if (m[1]) rawCandidates.push(m[1]);
  }

  // 5. Unquoted POSIX absolute paths containing spaces (macOS/Linux parity with Windows drive paths;
  //    forbids ':' inside body to prevent spanning across paths; non-existent spans are rejected below)
  const unquotedSpacedPosixPath = new RegExp(`(?:^|(?<=[\\s(\\[=,:;，。：；「【]))(\\/(?!\\/)[^\\r\\n"'\`<>|*?:]+?\\.(?:${MEDIA_EXT_PATTERN}))(?![A-Za-z0-9_])(?!(?:\\.[A-Za-z0-9_]))`, 'gim');
  for (const m of text.matchAll(unquotedSpacedPosixPath)) {
    if (m[1] && /\s/.test(m[1])) rawCandidates.push(m[1]);
  }

  const found: string[] = [];
  const seen = new Set<string>();
  for (const raw of rawCandidates) {
    const valid = normalizeLocalCandidate(raw, allowedRoots);
    if (!valid) continue;
    const dedupeKey = process.platform === 'win32' ? valid.toLowerCase() : valid;
    if (seen.has(dedupeKey)) continue;
    seen.add(dedupeKey);
    found.push(valid);
    if (found.length >= MAX_MEDIA_FILES_PER_ITEM) break;
  }
  return found;
}

export function isCodexBoilerplateText(text: string): boolean {
  return CODEX_BOILERPLATE_MARKERS.some(marker => text.includes(marker));
}

export function isMediaBridgeEligible(provider: Provider, model: string, settings: ProxySettings, translated = false): boolean {
  if (settings.mediaBridgeEnabled === false) return false;
  if (translated || provider.protocol !== 'openai-responses') return false;
  if (provider.phuketPlatform && EXCLUDED_PLATFORM.test(provider.phuketPlatform)) return false;
  const slug = model.trim();
  if (!slug) return false;
  if (EXCLUDED_MODEL_FAMILY.test(slug)) return false;
  return OPENAI_ELIGIBLE_MODEL.test(slug);
}

function parseRationalFps(raw: unknown): number | null {
  if (typeof raw !== 'string') return null;
  const trimmed = raw.trim();
  if (!trimmed || trimmed === '0/0') return null;
  const parts = trimmed.split('/');
  if (parts.length === 2) {
    const num = Number(parts[0]), den = Number(parts[1]);
    if (Number.isFinite(num) && Number.isFinite(den) && num > 0 && den > 0) {
      return Math.round((num / den) * 1000) / 1000;
    }
    return null;
  }
  const n = Number(trimmed);
  return Number.isFinite(n) && n > 0 ? Math.round(n * 1000) / 1000 : null;
}

function parsePositiveNumber(raw: unknown): number | null {
  const n = typeof raw === 'number' ? raw : typeof raw === 'string' && raw.trim() !== '' ? Number(raw) : NaN;
  return Number.isFinite(n) && n > 0 ? n : null;
}

function extractStreamRotation(stream: Wire): number {
  const tagRot = Number(stream?.tags?.rotate);
  if (Number.isFinite(tagRot) && tagRot !== 0) return tagRot;
  if (Array.isArray(stream?.side_data_list)) {
    for (const sd of stream.side_data_list) {
      const rot = Number(sd?.rotation);
      if (Number.isFinite(rot) && rot !== 0) return rot;
    }
  }
  return 0;
}

export interface MediaProbeResult {
  hasVideo: boolean;
  hasAudio: boolean;
  durationSeconds: number | null;
  videoMetadata: VideoMetadata | null;
  audioDetails?: string;
  subtitleIndex?: number;
}

export async function probeMedia(filePath: string, signal?: AbortSignal): Promise<MediaProbeResult | null> {
  const ffprobe = findMediaBinary('ffprobe');
  if (!ffprobe) return null;
  let stdout: string;
  try {
    ({ stdout } = await runExecFile(ffprobe, ['-v', 'error', '-print_format', 'json', '-show_format', '-show_streams', filePath], signal));
  } catch {
    return null;
  }
  let parsed: unknown;
  try {
    parsed = JSON.parse(stdout);
  } catch {
    return null;
  }
  if (!isRecord(parsed)) return null;
  const streams = Array.isArray(parsed.streams) ? parsed.streams.filter(isRecord) : [];
  const format = isRecord(parsed.format) ? parsed.format : {};

  const videoStream = streams.find(s => s.codec_type === 'video' && Number(s.width) >= 1 && Number(s.height) >= 1 && s.disposition?.attached_pic !== 1);
  const hasAudio = streams.some(s => s.codec_type === 'audio');
  const formatDuration = parsePositiveNumber(format.duration);
  const videoDuration = videoStream ? parsePositiveNumber(videoStream.duration) : null;
  const audioStream = streams.find(s => s.codec_type === 'audio');
  const audioDuration = audioStream ? parsePositiveNumber(audioStream.duration) : null;
  const durationSeconds = formatDuration ?? videoDuration ?? audioDuration;

  let videoMetadata: VideoMetadata | null = null;
  if (videoStream) {
    let width = Math.trunc(Number(videoStream.width));
    let height = Math.trunc(Number(videoStream.height));
    const rotation = Math.abs(Math.trunc(extractStreamRotation(videoStream))) % 360;
    if (rotation === 90 || rotation === 270) {
      [width, height] = [height, width];
    }
    const fps = parseRationalFps(videoStream.avg_frame_rate) ?? parseRationalFps(videoStream.r_frame_rate) ?? 30;
    const nbFrames = parsePositiveNumber(videoStream.nb_frames);
    const derivedDuration = durationSeconds ?? (nbFrames ? nbFrames / fps : null);
    if (width >= 1 && height >= 1 && derivedDuration && derivedDuration > 0 && fps > 0) {
      videoMetadata = {
        duration_seconds: Math.round(derivedDuration * 1000) / 1000,
        width,
        height,
        has_audio: hasAudio,
        source_fps: fps,
      };
    }
  }

  const subtitle = streams.find(stream => stream.codec_type === 'subtitle' && /^(subrip|ass|ssa|mov_text|webvtt|text)$/.test(stream.codec_name));
  const tags = Object.entries({ ...format.tags, ...audioStream?.tags })
    .filter(([name, value]) => /^(title|artist|album|lyrics(?:-.*)?|comment)$/i.test(name) && typeof value === 'string')
    .map(([name, value]) => `${name}: ${value}`).join('; ').slice(0, 4000);
  return {
    hasVideo: !!videoMetadata,
    hasAudio,
    durationSeconds,
    videoMetadata,
    subtitleIndex: subtitle?.index,
    audioDetails: audioStream ? [
      durationSeconds && `时长 ${durationSeconds.toFixed(2)} s`, `编码 ${audioStream.codec_name ?? '未知'}`,
      audioStream.sample_rate && `采样率 ${audioStream.sample_rate} Hz`, audioStream.channels && `声道 ${audioStream.channels}`,
      (audioStream.bit_rate ?? format.bit_rate) && `码率 ${audioStream.bit_rate ?? format.bit_rate} bps`, tags,
    ].filter(Boolean).join('，') : undefined,
  };
}

async function transcodeAudioToMp3(filePath: string, isRawPcm: boolean, signal?: AbortSignal): Promise<{ audioUrl: string; mime: string }> {
  const ffmpeg = findMediaBinary('ffmpeg');
  if (!ffmpeg) {
    throw new ApiError(503, 'FFMPEG_NOT_FOUND', `FFmpeg is required to transcode ${path.basename(filePath)} for native audio input.`);
  }
  return withTempDir(async tmpDir => {
    const outPath = path.join(tmpDir, 'audio.mp3');
    const inputArgs = isRawPcm ? ['-f', 's16le', '-ar', '16000', '-ac', '1', '-i', filePath] : ['-i', filePath];
    for (const bitrate of ['64k', '32k']) {
      await runExecFile(ffmpeg, [
        '-y', '-v', 'error',
        ...inputArgs,
        '-vn', '-ac', '1', '-ar', '16000', '-b:a', bitrate, '-t', String(MAX_AUDIO_DURATION_SECONDS), '-f', 'mp3',
        outPath,
      ], signal);
      const buf = await fs.promises.readFile(outPath);
      const audioUrl = `data:audio/mpeg;base64,${buf.toString('base64')}`;
      if (audioUrl.length <= MAX_INLINE_DATA_URL_CHARS) {
        return { audioUrl, mime: 'audio/mpeg' };
      }
    }
    throw new ApiError(413, 'AUDIO_TOO_LARGE', `Transcoded audio ${path.basename(filePath)} exceeds OpenAI 50 MiB inline data URL limit.`);
  });
}

async function buildNativeAudioPart(filePath: string, st: fs.Stats, ext: string, probed: MediaProbeResult | null, signal?: AbortSignal): Promise<{ part: Wire; label: string }> {
  const cacheKey = `audio:${filePath}:${st.mtimeMs}:${st.size}`;
  const cached = mediaPayloadCache.get(cacheKey);
  const basename = path.basename(filePath);
  if (cached && cached.kind === 'audio') {
    const part: Wire = { type: 'input_audio', audio_url: cached.audioUrl };
    if (cached.format) part.format = cached.format;
    return {
      part,
      label: `[Phuket Media Bridge] Attached native audio: ${basename} (${cached.mime}${cached.transcoded ? ', transcoded to MP3' : ''}).`,
    };
  }

  let payload: CachedAudioPayload;
  if (ext === '.pcm') {
    const estimatedChars = 'data:audio/pcm;base64,'.length + Math.ceil(st.size / 3) * 4;
    if (estimatedChars <= MAX_INLINE_DATA_URL_CHARS) {
      const buf = await fs.promises.readFile(filePath);
      payload = {
        kind: 'audio',
        audioUrl: `data:audio/pcm;base64,${buf.toString('base64')}`,
        mime: 'audio/pcm',
        format: { type: 'audio/pcm', sample_rate: 16000 },
        transcoded: false,
      };
    } else {
      const { audioUrl, mime } = await transcodeAudioToMp3(filePath, true, signal);
      payload = { kind: 'audio', audioUrl, mime, transcoded: true };
    }
  } else {
    const directMime = DIRECT_AUDIO_MIMES[ext];
    const duration = probed?.durationSeconds ?? (directMime ? (await probeMedia(filePath, signal))?.durationSeconds ?? null : null);
    const estimatedChars = directMime ? (`data:${directMime};base64,`.length + Math.ceil(st.size / 3) * 4) : Infinity;
    const canFastPath = Boolean(
      directMime
      && !TRANSCODE_AUDIO_EXTS.has(ext)
      && estimatedChars <= MAX_INLINE_DATA_URL_CHARS
      && (duration === null || duration <= MAX_AUDIO_DURATION_SECONDS),
    );

    if (canFastPath && directMime) {
      const buf = await fs.promises.readFile(filePath);
      const audioUrl = `data:${directMime};base64,${buf.toString('base64')}`;
      if (audioUrl.length <= MAX_INLINE_DATA_URL_CHARS) {
        payload = { kind: 'audio', audioUrl, mime: directMime, transcoded: false };
      } else {
        const { audioUrl: mp3Url, mime } = await transcodeAudioToMp3(filePath, false, signal);
        payload = { kind: 'audio', audioUrl: mp3Url, mime, transcoded: true };
      }
    } else {
      const { audioUrl, mime } = await transcodeAudioToMp3(filePath, false, signal);
      payload = { kind: 'audio', audioUrl, mime, transcoded: true };
    }
  }

  mediaPayloadCache.set(cacheKey, payload, Buffer.byteLength(payload.audioUrl));
  const part: Wire = { type: 'input_audio', audio_url: payload.audioUrl };
  if (payload.format) part.format = payload.format;
  return {
    part,
    label: `[Phuket Media Bridge] Attached native audio: ${basename} (${payload.mime}${payload.transcoded ? ', transcoded to MP3' : ''}).`,
  };
}

export function deterministicVideoId(filePath: string, mtimeMs: number, size: number): string {
  const hash = createHash('sha256').update(`${filePath}\0${Math.trunc(mtimeMs)}\0${size}`).digest('hex').slice(0, 24);
  return `vid_${hash}`;
}

// 只对明确绑定的仅 Astra 分组启用原生模式，名称相似的自定义供应商不自动上传文件。
function onlyAstraNative(provider: Provider, model: string): boolean {
  return isAstraModel(model) && (provider.phuketGroupId === 155 ||
    (provider.phuketGroupId == null && isPhuketApiHost(provider.baseUrl) && isOnlyAstraGroup(provider)));
}

async function uploadMediaFile(filePath: string, st: fs.Stats, mime: string, provider: Provider, settings: ProxySettings, signal?: AbortSignal): Promise<string> {
  const cacheKey = `server-file:${capabilityKey(provider, '')}:${filePath}:${st.mtimeMs}:${st.size}`;
  const cached = mediaPayloadCache.get(cacheKey);
  if (cached && cached.kind === 'server-file') return cached.fileId;

  const endpoint = new URL(`${stripV1(provider.baseUrl)}/v1/files`);
  if ((isLoopbackUrl(endpoint) || ['0.0.0.0', '[::]'].includes(endpoint.hostname))
    && Number(endpoint.port || (endpoint.protocol === 'https:' ? 443 : 80)) === settings.port) {
    throw conflict('A provider must not point back to the proxy.');
  }

  const bytes = await fs.promises.readFile(filePath, { signal });
  const form = new FormData();
  form.append('purpose', 'user_data');
  form.append('file', new Blob([bytes], { type: mime }), path.basename(filePath));

  const uploadSignal = signal ?? AbortSignal.timeout(Math.max(settings.requestTimeoutMs, 300_000));
  const response = await adaptiveFetch(endpoint, {
    method: 'POST',
    headers: { Authorization: `Bearer ${provider.apiKey}` },
    body: form,
    signal: uploadSignal,
    redirect: 'error',
  });

  if (!response.ok) {
    const raw = (await readBodyBytes(response, 16 * 1024, true)).toString('utf8').trim();
    const redacted = provider.apiKey ? raw.replaceAll(provider.apiKey, '[REDACTED]') : raw;
    let message = `上游 /v1/files 上传失败，HTTP ${response.status}。`;
    try {
      const parsed: unknown = JSON.parse(redacted);
      const err = isRecord(parsed) ? (isRecord(parsed.error) ? parsed.error : parsed) : null;
      if (typeof err?.message === 'string' && err.message.trim()) {
        message = redactRecognizable(err.message.trim()).slice(0, MAX_DIAGNOSTIC_CHARS);
      }
    } catch {
      if (redacted) message = redactRecognizable(redacted).slice(0, 500);
    }
    throw new ApiError(response.status, 'UPSTREAM_ERROR', message);
  }

  const json = await readJson(response, 1024 * 1024);
  if (!isRecord(json) || typeof json.id !== 'string' || !json.id.trim() || Buffer.byteLength(json.id) > 64) {
    throw new ApiError(502, 'UPSTREAM_ERROR', '上游 /v1/files 未返回有效的文件编号。');
  }
  const fileId = json.id.trim();
  mediaPayloadCache.set(cacheKey, { kind: 'server-file', fileId }, Buffer.byteLength(fileId));
  return fileId;
}

function existingVideoReadTool(tools: unknown): { index: number; execution: VideoBridgeMode | null } {
  if (!Array.isArray(tools)) return { index: -1, execution: null };
  for (let i = 0; i < tools.length; i++) {
    const tool = tools[i];
    if (isRecord(tool) && tool.type === 'video_read') {
      const execution = tool.execution === 'server' ? 'server' : tool.execution === 'client' ? 'client' : null;
      return { index: i, execution };
    }
  }
  return { index: -1, execution: null };
}

function ensureVideoReadTool(body: Wire, execution: VideoBridgeMode): void {
  const existing = existingVideoReadTool(body.tools);
  if (existing.index !== -1) {
    if (existing.execution === null && body.tools[existing.index].execution == null) {
      body.tools = body.tools.slice();
      body.tools[existing.index] = { ...body.tools[existing.index], execution };
    }
    return;
  }
  const current = Array.isArray(body.tools) ? body.tools.slice() : [];
  current.push({ type: 'video_read', execution });
  body.tools = current;
}

function collectTextFromContent(content: unknown): string {
  if (typeof content === 'string') return content;
  if (!Array.isArray(content)) return '';
  const parts: string[] = [];
  for (const part of content) {
    if (isRecord(part) && (part.type === 'input_text' || part.type === 'text') && typeof part.text === 'string') {
      parts.push(part.text);
    }
  }
  return parts.join('\n');
}

export async function prepareMediaBridge(options: PrepareMediaBridgeOptions): Promise<MediaBridgeResult> {
  const { body, provider, model, settings, signal, translated = false, sessionHasClientVideo = false } = options;
  const result = emptyMediaBridge();
  result.hasAudio = requestHasInputAudio(body);
  if (!isMediaBridgeEligible(provider, model, settings, translated)) return result;

  const nativeOnly = onlyAstraNative(provider, model);
  const fallbackVideo = !nativeOnly && isProviderMediaUnsupported(provider, model, 'video');
  const fallbackAudio = !nativeOnly && isProviderMediaUnsupported(provider, model, 'audio');
  const existingTool = existingVideoReadTool(body.tools);
  // 仅 Astra 的本地附件按 Files API 上传原片。调用方提供的执行模式和原生媒体项优先。
  const configuredMode: VideoBridgeMode = nativeOnly || settings.videoBridgeMode === 'server' ? 'server' : 'client';
  // Respect an explicit caller-supplied video_read execution mode; never inject conflicting client tool.
  let effectiveVideoMode: VideoBridgeMode = existingTool.execution ?? configuredMode;

  const isStringInput = typeof body.input === 'string';
  const inputList: unknown[] = Array.isArray(body.input)
    ? body.input.slice()
    : isStringInput
      ? [{ role: 'user', content: body.input }]
      : [];

  let anyModified = false;

  for (let i = 0; i < inputList.length; i++) {
    const item = inputList[i];
    if (!isRecord(item) || item.role !== 'user') continue;

    if (Array.isArray(item.content)) {
      let alreadyHasNativeMedia = false;
      for (const part of item.content) {
        if (!isRecord(part)) continue;
        if (part.type === 'input_audio') {
          alreadyHasNativeMedia = true;
          result.hasAudio = true;
        } else if (part.type === 'input_video_reference') {
          alreadyHasNativeMedia = true;
          // 客户端自带的 video_id 不代表该请求被授权读取本地文件。
          if (part.execution === 'server' || (part.execution == null && typeof part.file_id === 'string')) {
            result.hasServerVideo = true;
          }
        }
      }
      if (alreadyHasNativeMedia) continue;
    }

    const combinedText = collectTextFromContent(item.content);
    if (!combinedText || isCodexBoilerplateText(combinedText)) continue;

    // 只处理本轮用户指定的媒体。历史消息、工具返回和系统提示不得触发本地读取。
    if (i !== inputList.length - 1) continue;
    const mediaPaths = extractLocalMediaPaths(combinedText, settings.mediaAllowedRoots);
    if (!mediaPaths.length && /^# Files mentioned by the user:\s*$/im.test(combinedText) &&
        new RegExp('^##\\s+[^\\r\\n:]+:\\s+[^\\r\\n]+\\.(?:' + MEDIA_EXT_PATTERN + ')\\s*$', 'im').test(combinedText.replace(/^##[^\n]+\.ts\s*$/gim, ''))) {
      if (settings.mediaAllowedRoots?.length && extractLocalMediaPaths(combinedText).length) {
        throw new ApiError(400, 'MEDIA_NOT_AUTHORIZED', '附件不在你指定的目录内。请在「本地代理 → 本地音视频」清除目录限制或添加所在目录。');
      }
      throw new ApiError(400, 'MEDIA_UNAVAILABLE', '无法打开本地音视频。请重新附加可读取的本地文件，确认它仍存在、非空且不超过 512 MiB。');
    }
    if (!mediaPaths.length) continue;

    const injectedParts: Wire[] = [];
    for (const filePath of mediaPaths) {
      let st: fs.Stats;
      try {
        st = fs.lstatSync(filePath);
      } catch {
        continue;
      }
      if (!st.isFile() || st.isSymbolicLink() || st.size <= 0 || st.size > MAX_RAW_MEDIA_BYTES) continue;

      const ext = path.extname(filePath).toLowerCase();
      let kind: 'audio' | 'video';
      let probed: MediaProbeResult | null = null;

      if (DUAL_EXTS.has(ext)) {
        probed = await probeMedia(filePath, signal);
        kind = probed?.hasVideo ? 'video' : 'audio';
      } else if (VIDEO_EXTS.has(ext)) {
        kind = 'video';
      } else {
        kind = 'audio';
      }

      const source = { filePath, size: st.size, mtimeMs: st.mtimeMs };
      if (kind === 'audio') {
        if (nativeOnly) {
          if (ext !== '.pcm') probed ??= await probeMedia(filePath, signal);
          const duration = ext === '.pcm' ? st.size / 32000 : probed?.durationSeconds;
          if (duration && duration > MAX_AUDIO_DURATION_SECONDS) {
            throw new ApiError(413, 'AUDIO_TOO_LONG', '单条原生音频不能超过 20 分钟，请分段发送。');
          }
          const mime = DIRECT_AUDIO_MIMES[ext];
          if (mime && `data:${mime};base64,`.length + 4 * Math.ceil(st.size / 3) > MAX_INLINE_DATA_URL_CHARS) {
            if (st.size > MAX_UPLOADED_AUDIO_BYTES) throw new ApiError(413, 'AUDIO_TOO_LARGE', '原生音频文件不能超过 100 MiB，请分段发送。');
            const fileId = await uploadMediaFile(filePath, st, mime, provider, settings, signal);
            injectedParts.push({ type: 'input_audio', file_id: fileId });
            result.hasAudio = true;
            continue;
          }
        }
        const native = fallbackAudio ? { label: '', part: {} } : await buildNativeAudioPart(filePath, st, ext, probed, signal);
        const label = { type: 'input_text', text: native.label };
        if (nativeOnly) injectedParts.push(native.part);
        else injectedParts.push(label, native.part);
        result.bridgedAudios.push({ ...source, label, part: native.part, probe: probed });
        result.hasAudio = true;
        continue;
      }
      if (effectiveVideoMode === 'server' && !fallbackVideo) {
        try {
          const fileId = await uploadMediaFile(filePath, st, VIDEO_MIMES[ext] ?? 'application/octet-stream', provider, settings, signal);
          const label = { type: 'input_text', text: `[Phuket Media Bridge] Attached native server video: ${path.basename(filePath)} (file_id=${fileId}).` };
          const part = { type: 'input_video_reference', execution: 'server', file_id: fileId };
          if (nativeOnly) injectedParts.push(part);
          else injectedParts.push(label, part);
          result.bridgedVideos.push({ ...source, label, part, probe: probed });
          result.hasServerVideo = true;
          continue;
        } catch (error) {
          if (nativeOnly || !(error instanceof ApiError) || ![400, 404, 405, 415, 422, 501].includes(error.status)) throw error;
          effectiveVideoMode = 'client';
          if (existingTool.execution === 'server') {
            body.tools = body.tools.slice();
            body.tools[existingTool.index] = { ...body.tools[existingTool.index], execution: 'client' };
          }
        }
      }
      if (effectiveVideoMode === 'client' || fallbackVideo) {
        if (!findMediaBinary('ffprobe') || !findMediaBinary('ffmpeg')) {
          throw new ApiError(503, 'FFMPEG_NOT_FOUND', `FFmpeg and FFprobe are required for native client video_read (${path.basename(filePath)}).`);
        }
        probed ??= await probeMedia(filePath, signal);
        if (!probed?.videoMetadata) continue;
        const videoId = deterministicVideoId(filePath, st.mtimeMs, st.size);
        const entry: VideoRegistryEntry = {
          videoId,
          filePath,
          mtimeMs: st.mtimeMs,
          size: st.size,
          metadata: probed.videoMetadata,
        };
        if (!fallbackVideo) videoRegistry.set(videoId, entry, Buffer.byteLength(filePath) + 128);
        const label = {
          type: 'input_text',
          text: `[Phuket Media Bridge] Attached native video: ${path.basename(filePath)} (video_id=${videoId}, ${probed.videoMetadata.duration_seconds}s, ${probed.videoMetadata.width}x${probed.videoMetadata.height}).`,
        };
        const part = { type: 'input_video_reference', execution: 'client', video_id: videoId };
        injectedParts.push(label, part);
        result.bridgedVideos.push({ ...source, label, part, probe: probed });
        result.hasClientVideo = true;
        result.videoIds.push(videoId);
      }
    }

    if (injectedParts.length) {
      const baseContent: Wire[] = Array.isArray(item.content)
        ? item.content.slice()
        : [{ type: 'input_text', text: String(item.content) }];
      inputList[i] = { ...item, content: [...baseContent, ...injectedParts] };
      anyModified = true;
    }
  }

  // Multi-turn continuation: if this session already attached a client video and continues via previous_response_id
  if (sessionHasClientVideo && !result.hasClientVideo && typeof body.previous_response_id === 'string' && body.previous_response_id && existingTool.execution !== 'server') {
    result.hasClientVideo = true;
    result.injectedVideoTool = existingTool.index === -1;
  }

  if (anyModified) {
    body.input = inputList;
    result.modified = true;
  }

  if (result.hasClientVideo && (existingTool.execution !== 'server' || effectiveVideoMode === 'client')) {
    ensureVideoReadTool(body, 'client');
    if (body.store === false && (!body.include || Array.isArray(body.include))) {
      body.include = [...new Set([...(body.include ?? []), 'reasoning.encrypted_content'])];
    }
    result.modified = true;
  } else if (result.hasServerVideo) {
    ensureVideoReadTool(body, 'server');
    result.modified = true;
  }

  if (result.bridgedVideos.length && existingTool.index === -1) result.injectedVideoTool = true;
  if (fallbackVideo || fallbackAudio) await applyMediaCompatibilityFallback({ body, bridge: result, fallbackVideo, fallbackAudio, signal });
  return result;
}

const maxFrameBytes = 8 * 1024 * 1024;

async function fallbackFrames(ref: BridgedMediaRef, count: number, signal?: AbortSignal): Promise<CachedFrames> {
  const key = `frames:${deterministicVideoId(ref.filePath, ref.mtimeMs, ref.size)}:${count}`;
  const cached = mediaPayloadCache.get(key);
  if (cached?.kind === 'frames') return cached;
  const value: CachedFrames = { kind: 'frames', frames: [], subtitles: '' };
  const ffmpeg = findMediaBinary('ffmpeg');
  const metadata = ref.probe?.videoMetadata;
  if (!ffmpeg || !metadata || !count) return value;
  let bytes = 0;
  await withTempDir(async dir => {
    for (const time of computeFrameTimestamps(0, metadata.duration_seconds, count)) {
      const target = path.join(dir, `${value.frames.length}.jpg`);
      try {
        await runExecFile(ffmpeg, ['-y', '-v', 'error', '-ss', String(time), '-i', ref.filePath, '-map', '0:V:0',
          '-frames:v', '1', '-vf', "scale='min(960,iw)':-2", '-q:v', '4', target], signal);
        const size = (await fs.promises.stat(target)).size;
        if (bytes + 4 * Math.ceil(size / 3) > maxFrameBytes) break;
        const image = await fs.promises.readFile(target, 'base64');
        if (!image) continue;
        bytes += image.length;
        value.frames.push({ time, image });
      } catch {
        signal?.throwIfAborted();
        if (!value.frames.length) break;
      }
    }
    if (ref.probe?.subtitleIndex !== undefined) {
      try {
        const { stdout } = await runExecFile(ffmpeg, ['-v', 'error', '-i', ref.filePath, '-map', `0:${ref.probe.subtitleIndex}`, '-f', 'srt', 'pipe:1'], signal);
        value.subtitles = stdout.trim().slice(0, 4000);
      } catch { signal?.throwIfAborted(); }
    }
  });
  if (value.frames.length) mediaPayloadCache.set(key, value, bytes + Buffer.byteLength(value.subtitles));
  return value;
}

function frameTime(seconds: number): string {
  const tenths = Math.round(seconds * 10);
  return `${String(Math.floor(tenths / 600)).padStart(2, '0')}:${((tenths % 600) / 10).toFixed(1).padStart(4, '0')}`;
}

async function probeBridgedFile(ref: BridgedMediaRef, signal?: AbortSignal): Promise<void> {
  signal?.throwIfAborted();
  const current = await fs.promises.lstat(ref.filePath).catch(() => null);
  if (!current?.isFile() || current.size !== ref.size || current.mtimeMs !== ref.mtimeMs) {
    throw new ApiError(400, 'MEDIA_CHANGED', '媒体文件已更改，请重新附加。');
  }
  ref.probe ??= await probeMedia(ref.filePath, signal);
  signal?.throwIfAborted();
}

function canFallbackVideo(bridge: MediaBridgeResult): boolean {
  return !bridge.usedVideoFallback && (bridge.bridgedVideos.length > 0 || bridge.injectedVideoTool);
}

function canFallbackAudio(bridge: MediaBridgeResult): boolean {
  return !bridge.usedAudioFallback && bridge.bridgedAudios.length > 0;
}

export async function applyMediaCompatibilityFallback(options: {
  body: Wire; bridge: MediaBridgeResult; fallbackVideo: boolean; fallbackAudio: boolean; signal?: AbortSignal;
}): Promise<void> {
  const { body, bridge, fallbackVideo, fallbackAudio, signal } = options;
  const replacements = new Map<Wire, Wire[]>();
  if (fallbackVideo && canFallbackVideo(bridge)) {
    let remaining = 12, bytes = maxFrameBytes;
    for (const [index, ref] of bridge.bridgedVideos.entries()) {
      await probeBridgedFile(ref, signal);
      const metadata = ref.probe?.videoMetadata;
      const duration = metadata?.duration_seconds ?? 0;
      const count = Math.min(duration <= 10 ? 6 : duration <= 60 ? 10 : 12,
        Math.ceil(remaining / (bridge.bridgedVideos.length - index)), Math.ceil(duration * (metadata?.source_fps ?? 1)));
      const sample = await fallbackFrames(ref, bytes > 0 ? count : 0, signal);
      const frames = sample.frames.filter(frame => {
        if (frame.image.length > bytes) return false;
        bytes -= frame.image.length;
        return true;
      });
      remaining -= frames.length;
      const info = metadata ? `${duration} s，${metadata.width}x${metadata.height}，${metadata.source_fps} fps，${metadata.has_audio ? '含' : '无'}音轨` : `${ref.size} bytes`;
      const notice = `[Phuket Media Bridge · 视频兼容模式] 上游通道暂不支持原生 video_read，${frames.length ? `已用内置 FFmpeg 抽取 ${frames.length} 帧画面（input_image）并附时间戳` : '未能附加画面'}。${path.basename(ref.filePath)}：${info}。原文件：${ref.filePath}。如需更细帧率或音轨分析可用本地工具读取原文件。`;
      const parts: Wire[] = [{ type: 'input_text', text: notice }];
      for (const [position, frame] of frames.entries()) {
        parts.push({ type: 'input_text', text: `[Video Frame ${position + 1}/${frames.length} @ ${frameTime(frame.time)}]` },
          { type: 'input_image', image_url: `data:image/jpeg;base64,${frame.image}` });
      }
      if (sample.subtitles) parts.push({ type: 'input_text', text: `内嵌字幕：\n${sample.subtitles}` });
      replacements.set(ref.label, parts);
      replacements.set(ref.part, []);
    }
    if (Array.isArray(body.tools)) body.tools = body.tools.filter((tool: Wire) => tool?.type !== 'video_read');
    bridge.hasClientVideo = bridge.hasServerVideo = false;
    bridge.videoIds = [];
    bridge.usedVideoFallback = bridge.modified = true;
  }
  if (fallbackAudio && canFallbackAudio(bridge)) {
    for (const ref of bridge.bridgedAudios) {
      await probeBridgedFile(ref, signal);
      const text = `[Phuket Media Bridge · 音频兼容模式] 当前上游通道（如 Codex OAuth）不支持原生 input_audio 输入，已自动移除原生音频负载避免 400 报错。原文件：${ref.filePath}\n元信息：${path.extname(ref.filePath)}，${ref.size} bytes${ref.probe?.audioDetails ? `，${ref.probe.audioDetails}` : ''}。\n若需原生音频理解请切换到支持原生音频的 OpenAI API Key / Gemini 通道，或在本地对原文件执行转写。`;
      replacements.set(ref.label, [{ type: 'input_text', text }]);
      replacements.set(ref.part, []);
    }
    bridge.usedAudioFallback = bridge.modified = true;
  }
  if (replacements.size && Array.isArray(body.input)) {
    for (const item of body.input) {
      if (Array.isArray(item?.content) && item.content.some((part: Wire) => replacements.has(part))) {
        item.content = item.content.flatMap((part: Wire) => replacements.get(part) ?? [part]);
      }
    }
    bridge.hasAudio = requestHasInputAudio(body);
  }
}

export function hasClientVideoCalls(outputItems: unknown): boolean {
  if (!Array.isArray(outputItems)) return false;
  return outputItems.some(item =>
    isRecord(item)
    && (item.type === 'video_metadata_call' || item.type === 'video_read_call')
    && item.execution !== 'server',
  );
}

function diagnosticString(message: string): string {
  const trimmed = message.trim();
  return (trimmed || 'Video tool execution failed.').slice(0, MAX_DIAGNOSTIC_CHARS);
}

function formatSeconds(sec: number): string {
  return Math.max(0, sec).toFixed(6).replace(/\.?0+$/, '') || '0';
}

export function buildVideoFrameFilters(
  crop: Wire | null | undefined,
  size: Wire | null | undefined,
  meta: VideoMetadata,
): { filters: string[]; error?: string } {
  const filters: string[] = [];

  // Apply crop STRICTLY BEFORE scale!
  if (crop != null) {
    if (!isRecord(crop)) return { filters: [], error: 'Invalid frames.crop object.' };
    const x = Number(crop.x), y = Number(crop.y), width = Number(crop.width), height = Number(crop.height);
    if (!Number.isInteger(x) || !Number.isInteger(y) || !Number.isInteger(width) || !Number.isInteger(height)
      || x < 0 || y < 0 || width < 1 || height < 1) {
      return { filters: [], error: 'Invalid frames.crop coordinates; expected non-negative integer x,y and positive integer width,height.' };
    }
    if (x >= meta.width || y >= meta.height) {
      return { filters: [], error: `frames.crop origin (${x},${y}) is outside video dimensions (${meta.width}x${meta.height}).` };
    }
    const cw = Math.min(width, meta.width - x);
    const ch = Math.min(height, meta.height - y);
    filters.push(`crop=${cw}:${ch}:${x}:${y}`);
  }

  if (size != null) {
    if (!isRecord(size)) return { filters: [], error: 'Invalid frames.size object.' };
    const width = Number(size.width), height = Number(size.height);
    if (!Number.isInteger(width) || !Number.isInteger(height) || width < 1 || height < 1 || width > 8192 || height > 8192) {
      return { filters: [], error: 'Invalid frames.size dimensions; expected positive integers <= 8192.' };
    }
    filters.push(`scale=${width}:${height}:flags=lanczos`);
  }

  return { filters };
}

export function computeFrameTimestamps(startSeconds: number, effectiveEnd: number, count: number): number[] {
  if (count <= 0 || !(effectiveEnd > startSeconds)) return [];
  if (count === 1) return [Number(startSeconds.toFixed(6))];
  const span = effectiveEnd - startSeconds;
  const step = span / count;
  const out: number[] = [];
  for (let i = 0; i < count; i++) {
    let ts = Number((startSeconds + i * step).toFixed(6));
    if (ts >= effectiveEnd) {
      const prev = out.at(-1) ?? startSeconds;
      ts = (prev + effectiveEnd) / 2;
    }
    if (ts < startSeconds) ts = startSeconds;
    if (out.length > 0 && ts <= out[out.length - 1]) {
      const mid = (out[out.length - 1] + effectiveEnd) / 2;
      if (!(mid > out[out.length - 1] && mid < effectiveEnd)) break;
      ts = mid;
    }
    if (!(ts < effectiveEnd)) break;
    out.push(ts);
  }
  return out;
}

async function executeSingleVideoReadCall(call: Wire, entry: VideoRegistryEntry, signal?: AbortSignal): Promise<Wire> {
  const callId = typeof call.call_id === 'string' ? call.call_id : '';
  const errorOut = (msg: string): Wire => ({
    type: 'video_read_call_output',
    call_id: callId,
    execution: 'client',
    status: 'completed',
    output: diagnosticString(msg),
  });

  const ffmpeg = findMediaBinary('ffmpeg');
  if (!ffmpeg) return errorOut('FFmpeg binary is not available on this host.');

  const meta = entry.metadata;
  const start = Number(call.start_seconds);
  const end = Number(call.end_seconds);
  if (!Number.isFinite(start) || !Number.isFinite(end) || start < 0 || end <= start) {
    return errorOut(`Invalid time range: start_seconds=${String(call.start_seconds)}, end_seconds=${String(call.end_seconds)}.`);
  }
  if (start >= meta.duration_seconds) {
    return errorOut(`start_seconds (${start}) is at or beyond video duration (${meta.duration_seconds}s).`);
  }
  const effectiveEnd = Math.min(end, meta.duration_seconds);
  const span = effectiveEnd - start;
  if (!(span > 0)) {
    return errorOut(`Requested time span is empty for duration ${meta.duration_seconds}s.`);
  }

  const modalities = Array.isArray(call.modalities) ? call.modalities.filter((m): m is string => typeof m === 'string') : [];
  const wantFrames = modalities.includes('frames');
  const wantAudio = modalities.includes('audio');
  if (!wantFrames && !wantAudio) {
    return errorOut('video_read_call must request at least one modality ("frames" or "audio").');
  }

  return withTempDir(async tmpDir => {
    const media: Wire = {};

    if (wantFrames) {
      const framesCfg = isRecord(call.frames) ? call.frames : {};
      const requestedFps = parsePositiveNumber(framesCfg.fps) ?? 1;
      const { filters: spatialFilters, error: filterError } = buildVideoFrameFilters(framesCfg.crop, framesCfg.size, meta);
      if (filterError) return errorOut(filterError);

      const expectedCount = Math.max(1, Math.floor(span * requestedFps + 1e-9));
      const effectiveFps = expectedCount > MAX_VIDEO_FRAMES_PER_CALL
        ? MAX_VIDEO_FRAMES_PER_CALL / span
        : requestedFps;
      const clampedFps = Math.max(1e-4, Math.min(effectiveFps, 120));
      const vfChain = [`fps=${clampedFps.toFixed(6)}`, ...spatialFilters].join(',');
      const outPattern = path.join(tmpDir, 'frame_%04d.jpg');

      await runExecFile(ffmpeg, [
        '-y', '-v', 'error',
        '-ss', formatSeconds(start),
        '-i', entry.filePath,
        '-t', formatSeconds(span),
        '-vf', vfChain,
        '-frames:v', String(MAX_VIDEO_FRAMES_PER_CALL),
        '-q:v', '3',
        outPattern,
      ], signal);

      let frameFiles = (await fs.promises.readdir(tmpDir))
        .filter(f => /^frame_\d+\.jpg$/i.test(f))
        .sort()
        .slice(0, MAX_VIDEO_FRAMES_PER_CALL);

      if (frameFiles.length === 0) {
        const singleOut = path.join(tmpDir, 'frame_0001.jpg');
        for (const seek of [start, Math.max(0, start - 0.1)]) {
          await runExecFile(ffmpeg, [
            '-y', '-v', 'error',
            '-ss', formatSeconds(seek),
            '-i', entry.filePath,
            ...(spatialFilters.length ? ['-vf', spatialFilters.join(',')] : []),
            '-frames:v', '1',
            '-q:v', '3',
            singleOut,
          ], signal);
          if (fs.existsSync(singleOut)) {
            frameFiles = ['frame_0001.jpg'];
            break;
          }
        }
      }

      if (frameFiles.length === 0) {
        return errorOut(`Could not extract video frames in [${start}, ${effectiveEnd}).`);
      }

      const timestamps = computeFrameTimestamps(start, effectiveEnd, frameFiles.length);
      const frames: { timestamp_seconds: number; image_url: string }[] = [];
      for (let i = 0; i < timestamps.length && i < frameFiles.length; i++) {
        const buf = await fs.promises.readFile(path.join(tmpDir, frameFiles[i]));
        frames.push({
          timestamp_seconds: timestamps[i],
          image_url: `data:image/jpeg;base64,${buf.toString('base64')}`,
        });
      }
      if (!frames.length) {
        return errorOut(`Could not compute valid frame timestamps in [${start}, ${effectiveEnd}).`);
      }
      media.frames = frames;
    }

    if (wantAudio && meta.has_audio) {
      if (span < MIN_VIDEO_AUDIO_SECONDS) {
        if (!wantFrames) {
          return errorOut(`Requested audio span (${(span * 1000).toFixed(1)}ms) is below the 12.5ms minimum.`);
        }
      } else {
        const wavPath = path.join(tmpDir, 'clip.wav');
        await runExecFile(ffmpeg, [
          '-y', '-v', 'error',
          '-ss', formatSeconds(start),
          '-i', entry.filePath,
          '-t', formatSeconds(span),
          '-vn', '-ac', '1', '-ar', '16000', '-c:a', 'pcm_s16le', '-f', 'wav',
          wavPath,
        ], signal);
        if (fs.existsSync(wavPath)) {
          const wavBuf = await fs.promises.readFile(wavPath);
          // 16kHz * 2 bytes/sample * 0.0125s = 400 bytes of PCM samples beyond 44-byte WAV header
          if (wavBuf.length >= 44 + 400) {
            let audioUrl: string | null = null;
            if (wavBuf.length <= MAX_AUDIO_WAV_BYTES) {
              const candidate = `data:audio/wav;base64,${wavBuf.toString('base64')}`;
              if (candidate.length <= MAX_INLINE_DATA_URL_CHARS) audioUrl = candidate;
            }
            if (!audioUrl) {
              const m4aPath = path.join(tmpDir, 'clip.m4a');
              for (const bitrate of ['64k', '32k']) {
                await runExecFile(ffmpeg, [
                  '-y', '-v', 'error',
                  '-ss', formatSeconds(start),
                  '-i', entry.filePath,
                  '-t', formatSeconds(span),
                  '-vn', '-ac', '1', '-ar', '16000', '-c:a', 'aac', '-b:a', bitrate, '-movflags', '+faststart',
                  m4aPath,
                ], signal);
                const m4aBuf = await fs.promises.readFile(m4aPath);
                const candidate = `data:audio/mp4;base64,${m4aBuf.toString('base64')}`;
                if (candidate.length <= MAX_INLINE_DATA_URL_CHARS) {
                  audioUrl = candidate;
                  break;
                }
              }
            }
            if (audioUrl) {
              media.audio = { start_seconds: start, audio_url: audioUrl };
            }
          }
        }
      }
    }

    return {
      type: 'video_read_call_output',
      call_id: callId,
      execution: 'client',
      status: 'completed',
      output: media,
    };
  });
}

// 仅允许本次授权的附件，后续回调还要复查目录和文件状态。
export function scopedVideoRegistry(ids: Iterable<string>, settings: () => ProxySettings): VideoRegistryLike {
  const allowed = new Set(ids);
  return { get(id) {
    if (!allowed.has(id)) return undefined;
    const entry = videoRegistry.get(id), prefs = settings();
    if (!entry || prefs.mediaBridgeEnabled === false || !normalizeLocalCandidate(entry.filePath, prefs.mediaAllowedRoots)) return undefined;
    try {
      const current = fs.lstatSync(entry.filePath);
      return current.size === entry.size && current.mtimeMs === entry.mtimeMs ? entry : undefined;
    } catch { return undefined; }
  } };
}

export async function executeClientVideoCalls(
  outputItems: unknown[],
  registry: VideoRegistryLike = videoRegistry,
  signal?: AbortSignal,
): Promise<Wire[]> {
  const outputs: Wire[] = [];
  for (const raw of outputItems) {
    signal?.throwIfAborted();
    if (!isRecord(raw) || raw.execution === 'server') continue;
    if (raw.type !== 'video_metadata_call' && raw.type !== 'video_read_call') continue;

    const callId = typeof raw.call_id === 'string' ? raw.call_id : '';
    const videoId = typeof raw.video_id === 'string' ? raw.video_id : '';
    const entry = videoId ? registry.get(videoId) : undefined;

    if (raw.type === 'video_metadata_call') {
      if (!entry) {
        outputs.push({
          type: 'video_metadata_call_output',
          call_id: callId,
          execution: 'client',
          output: diagnosticString(`Video not found for video_id: ${videoId || '(missing)'}.`),
        });
        continue;
      }
      outputs.push({
        type: 'video_metadata_call_output',
        call_id: callId,
        execution: 'client',
        output: {
          duration_seconds: entry.metadata.duration_seconds,
          width: entry.metadata.width,
          height: entry.metadata.height,
          has_audio: entry.metadata.has_audio,
          source_fps: entry.metadata.source_fps,
        },
      });
      continue;
    }

    // video_read_call
    if (!entry) {
      outputs.push({
        type: 'video_read_call_output',
        call_id: callId,
        execution: 'client',
        status: 'completed',
        output: diagnosticString(`Video not found for video_id: ${videoId || '(missing)'}.`),
      });
      continue;
    }
    try {
      outputs.push(await executeSingleVideoReadCall(raw, entry, signal));
    } catch (err) {
      if (signal?.aborted) throw err;
      const msg = err instanceof Error ? err.message : 'Video read execution failed.';
      outputs.push({
        type: 'video_read_call_output',
        call_id: callId,
        execution: 'client',
        status: 'completed',
        output: diagnosticString(msg),
      });
    }
  }
  return outputs;
}

export function requestHasInputAudio(body: Wire): boolean {
  if (!Array.isArray(body?.input)) return false;
  for (const item of body.input) {
    if (!isRecord(item) || !Array.isArray(item.content)) continue;
    if (item.content.some(part => isRecord(part) && part.type === 'input_audio')) return true;
  }
  return false;
}

export function isAudioUnsupportedRouteError(status: number, detail: string): boolean {
  if (status !== 0 && status !== 200 && status !== 400 && status !== 422) return false;
  return /audio input is not supported by this model/i.test(detail);
}

const unsupportedMedia = /codex_unsupported_capability|codex\s*暂不支持.*(?:视频|音频)|supports text,\s*image,\s*and file input/i;

export function isVideoUnsupportedError(status: number, detail: string, code = ''): boolean {
  const text = `${code} ${detail}`;
  return [0, 200, 400, 404, 422].includes(status) && (unsupportedMedia.test(text)
    || /unsupported tool type:\s*video_read|(?:unsupported|invalid|unknown).*(?:video_read|input_video_reference)/i.test(text));
}

export function isAudioPermanentUnsupportedError(status: number, detail: string, code = ''): boolean {
  const text = `${code} ${detail}`;
  return [0, 200, 400, 422].includes(status) && (unsupportedMedia.test(text) || /(?:unsupported|invalid|unknown).*input_audio/i.test(text));
}

export function mediaRetryHandler(options: {
  body: Wire; headers: Record<string, string>; provider: Provider; model: string; bridge: MediaBridgeResult; signal: AbortSignal;
}) {
  const { body, headers, provider, model, bridge, signal } = options;
  // 原生分组不得因媒体能力错误而丢弃音频、改发图片或重放请求。
  const nativeOnly = onlyAstraNative(provider, body.model || model);
  let audioRetries = 0;
  const classify = (status: number, error: string | Wire, code?: string) => {
    if (nativeOnly) return undefined;
    const detail = typeof error === 'string' ? error : extractEventErrorDetail(error);
    if (typeof error !== 'string') {
      const nested = error.error ?? error.response?.error;
      code = nested?.code ?? error.code ?? nested?.type;
      const reportedStatus = Number(error.status_code ?? nested?.status_code ?? nested?.status ?? error.status);
      if (reportedStatus >= 400 && reportedStatus < 600) status = reportedStatus;
    }
    const fallbackVideo = canFallbackVideo(bridge) && isVideoUnsupportedError(status, detail, code);
    const transient = bridge.hasAudio && isAudioUnsupportedRouteError(status, detail);
    const fallbackAudio = canFallbackAudio(bridge) && (isAudioPermanentUnsupportedError(status, detail, code)
      || (transient && audioRetries >= MAX_AUDIO_ROUTE_RETRIES));
    if (fallbackVideo || fallbackAudio) return { fallbackVideo, fallbackAudio };
    if (transient && audioRetries < MAX_AUDIO_ROUTE_RETRIES) return 'rotate';
    return undefined;
  };
  return {
    get pending() {
      return !nativeOnly && (canFallbackVideo(bridge) || canFallbackAudio(bridge) || (bridge.hasAudio && audioRetries < MAX_AUDIO_ROUTE_RETRIES));
    },
    shouldRetry(status: number, detail: string, code?: string) { return !!classify(status, detail, code); },
    async retry(status: number, error: string | Wire, code?: string): Promise<boolean> {
      const action = classify(status, error, code);
      if (!action) return false;
      if (action === 'rotate') {
        audioRetries++;
        rotateAudioRouteIdentity(body, headers);
      } else {
        if (action.fallbackVideo) markProviderMediaUnsupported(provider, body.model || model, 'video');
        if (action.fallbackAudio) markProviderMediaUnsupported(provider, body.model || model, 'audio');
        await applyMediaCompatibilityFallback({ body, bridge, signal, ...action });
      }
      return true;
    },
  };
}

export function extractEventErrorDetail(event: Wire): string {
  if (!isRecord(event)) return '';
  const candidates = [
    event.error?.message,
    event.response?.error?.message,
    event.message,
  ];
  for (const c of candidates) {
    if (typeof c === 'string' && c.trim()) return c.trim();
  }
  return '';
}

export function rotateAudioRouteIdentity(body: Wire, headers: Record<string, string>): string {
  const fresh = randomUUID();
  body.prompt_cache_key = fresh;
  if (isRecord(body.client_metadata)) {
    body.client_metadata = { ...body.client_metadata, session_id: fresh, thread_id: fresh };
  }
  // 轮换路由时不能同时携带旧下划线 ID 和新的连字符 ID。
  for (const name of ['session_id','thread_id','thread-id','x-session-id','x-thread-id','conversation_id','x-codex-routing-hint']) delete headers[name];
  headers['session-id'] = fresh;
  delete headers['x-codex-turn-state'];
  return fresh;
}
