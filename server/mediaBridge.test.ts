import assert from 'node:assert/strict';
import { execFileSync } from 'node:child_process';
import { randomUUID } from 'node:crypto';
import fs from 'node:fs';
import http from 'node:http';
import type { AddressInfo, Socket } from 'node:net';
import os from 'node:os';
import path from 'node:path';
import { afterEach, beforeEach, test } from 'node:test';
import { pathToFileURL } from 'node:url';
import { DEFAULT_PROXY_SETTINGS } from '../shared/constants.js';
import type { Provider, ProxySettings } from '../shared/types.js';
import { SwitchDb } from './db.js';
import {
  applyMediaCompatibilityFallback,
  buildVideoFrameFilters,
  clearMediaBridgeCaches,
  computeFrameTimestamps,
  executeClientVideoCalls,
  scopedVideoRegistry,
  extractLocalMediaPaths,
  findMediaBinary,
  getVideoRegistry,
  isAudioPermanentUnsupportedError,
  isAudioUnsupportedRouteError,
  isMediaBridgeEligible,
  isProviderMediaUnsupported,
  isVideoUnsupportedError,
  mediaRetryHandler,
  prepareMediaBridge,
  resetMediaBinaryCache,
} from './mediaBridge.js';
import { ProxyServer } from './proxyServer.js';
import type { Wire } from './translatedSse.js';
import { acceptWebSocket, connectWebSocket, type WebSocketConnection } from './wsCodec.js';

const startServer = (s: http.Server) => new Promise<void>(resolve => s.listen(0, '127.0.0.1', resolve));
const stopServer = (s: http.Server) => new Promise<void>(resolve => { s.close(() => resolve()); s.closeAllConnections(); });
const addr = (s: http.Server) => `http://127.0.0.1:${(s.address() as AddressInfo).port}`;
const sse = (ev: Wire) => `event: ${ev.type}\ndata: ${JSON.stringify(ev)}\n\n`;

const oldData = process.env.PHUKET_SWITCH_HOME;
const oldHome = process.env.PHUKET_SWITCH_USER_HOME;
const oldFfmpegDir = process.env.PHUKET_FFMPEG_DIR;
let root: string;
let db: SwitchDb;
let proxy: ProxyServer;
let servers: http.Server[];
let base: string;
let proxyPort: number;

function makeProvider(baseUrl: string, extra: Partial<Provider> = {}): Provider {
  const now = new Date().toISOString();
  return {
    id: extra.id ?? randomUUID(),
    appType: 'codex',
    name: 'Test OpenAI',
    protocol: 'openai-responses',
    baseUrl,
    apiKey: `fixture-${randomUUID()}`,
    model: 'gpt-6.3-astra',
    isCurrent: true,
    inFailoverQueue: false,
    priority: 100,
    createdAt: now,
    updatedAt: now,
    ...extra,
  };
}

function generateFixtures(dir: string) {
  const ffmpeg = findMediaBinary('ffmpeg');
  assert.ok(ffmpeg, 'ffmpeg must be available for local mediaBridge fixture generation');
  const wav = path.join(dir, 'sample tone.wav');
  const flac = path.join(dir, 'sample.flac');
  const pcm = path.join(dir, 'sample.pcm');
  const webmAudio = path.join(dir, 'voice.webm');
  const webmVideo = path.join(dir, 'clip.webm');
  const mp4 = path.join(dir, 'test clip.mp4');
  const silentMp4 = path.join(dir, 'silent.mp4');
  const mpegTs = path.join(dir, 'stream.ts');
  const tsCode = path.join(dir, 'source.ts');

  // 1s 440Hz mono 16kHz WAV, FLAC, raw PCM16, and audio-only WebM
  execFileSync(ffmpeg, ['-y', '-v', 'error', '-f', 'lavfi', '-i', 'sine=frequency=440:duration=1', '-ac', '1', '-ar', '16000', wav], { windowsHide: true });
  execFileSync(ffmpeg, ['-y', '-v', 'error', '-i', wav, flac], { windowsHide: true });
  execFileSync(ffmpeg, ['-y', '-v', 'error', '-i', wav, '-f', 's16le', '-ac', '1', '-ar', '16000', pcm], { windowsHide: true });
  execFileSync(ffmpeg, ['-y', '-v', 'error', '-i', wav, '-c:a', 'libopus', webmAudio], { windowsHide: true });

  // 2s 160x120 MP4 with audio, silent MP4, video WebM, and MPEG-TS
  execFileSync(ffmpeg, [
    '-y', '-v', 'error',
    '-f', 'lavfi', '-i', 'testsrc=size=160x120:rate=10:duration=2',
    '-f', 'lavfi', '-i', 'sine=frequency=520:duration=2',
    '-c:v', 'libx264', '-pix_fmt', 'yuv420p', '-c:a', 'aac', '-shortest',
    mp4,
  ], { windowsHide: true });
  execFileSync(ffmpeg, [
    '-y', '-v', 'error',
    '-f', 'lavfi', '-i', 'testsrc=size=160x120:rate=10:duration=2',
    '-an', '-c:v', 'libx264', '-pix_fmt', 'yuv420p',
    silentMp4,
  ], { windowsHide: true });
  execFileSync(ffmpeg, [
    '-y', '-v', 'error',
    '-f', 'lavfi', '-i', 'testsrc=size=128x96:rate=10:duration=1',
    '-an', '-c:v', 'libvpx',
    webmVideo,
  ], { windowsHide: true });
  execFileSync(ffmpeg, ['-y', '-v', 'error', '-i', silentMp4, '-c', 'copy', '-f', 'mpegts', mpegTs], { windowsHide: true });
  fs.writeFileSync(tsCode, 'export const hello = "TypeScript source file, not a video";\n', 'utf8');

  return { wav, flac, pcm, webmAudio, webmVideo, mp4, silentMp4, mpegTs, tsCode };
}

beforeEach(async () => {
  clearMediaBridgeCaches();
  resetMediaBinaryCache();
  root = fs.mkdtempSync(path.join(os.tmpdir(), 'phuket-media-test-'));
  servers = [];
  process.env.PHUKET_SWITCH_HOME = path.join(root, 'db');
  process.env.PHUKET_SWITCH_USER_HOME = path.join(root, 'home');
  db = new SwitchDb();
  proxy = new ProxyServer(db);
  const probe = http.createServer();
  await startServer(probe);
  proxyPort = (probe.address() as AddressInfo).port;
  await stopServer(probe);
  await proxy.updateSettings({ ...DEFAULT_PROXY_SETTINGS, mediaAllowedRoots: [root], port: proxyPort, requestTimeoutMs: 15_000 });
  base = (await proxy.start()).baseUrl!;
});

afterEach(async () => {
  try {
    await proxy.stop();
    await Promise.all(servers.map(stopServer));
    db.close();
  } finally {
    clearMediaBridgeCaches();
    resetMediaBinaryCache();
    if (oldData === undefined) delete process.env.PHUKET_SWITCH_HOME; else process.env.PHUKET_SWITCH_HOME = oldData;
    if (oldHome === undefined) delete process.env.PHUKET_SWITCH_USER_HOME; else process.env.PHUKET_SWITCH_USER_HOME = oldHome;
    if (oldFfmpegDir === undefined) delete process.env.PHUKET_FFMPEG_DIR; else process.env.PHUKET_FFMPEG_DIR = oldFfmpegDir;
    fs.rmSync(root, { recursive: true, force: true, maxRetries: 5 });
  }
});

test('extractLocalMediaPaths handles Codex headings, file:// URIs, spaces, TypeScript .ts exclusion, security & cap', () => {
  const dir = path.join(root, 'My Media Folder');
  fs.mkdirSync(dir, { recursive: true });
  const fixtures = generateFixtures(dir);
  const extra1 = path.join(dir, 'extra1.mp3');
  const extra2 = path.join(dir, 'extra2.mp3');
  const txtFile = path.join(dir, 'notes.txt');
  fs.writeFileSync(extra1, Buffer.from('ID3fake'));
  fs.writeFileSync(extra2, Buffer.from('ID3fake2'));
  fs.writeFileSync(txtFile, 'plain text');

  // Codex Desktop heading + file:// URI + quoted + unquoted + TypeScript .ts + MPEG-TS .ts + disallowed .txt + reserved device name
  const text = [
    '# Files mentioned by the user:',
    `## sample tone.wav: ${fixtures.wav}`,
    `Check ${pathToFileURL(fixtures.mp4).href} and "${fixtures.flac}"`,
    `Ignore ${fixtures.tsCode} and ${txtFile} and C:\\tmp\\CON.mp3`,
    `Accept real MPEG-TS: ${fixtures.mpegTs}`,
    `Fifth file should be capped: ${extra1} ${extra2}`,
  ].join('\n');

  const extracted = extractLocalMediaPaths(text);
  assert.deepEqual(extracted, [fixtures.wav, fixtures.mp4, fixtures.flac, fixtures.mpegTs]);

  // Verify regular-file-only symlink rejection when symlink creation is permitted
  const linkPath = path.join(dir, 'symlink.wav');
  let symlinkCreated = false;
  try {
    fs.symlinkSync(fixtures.wav, linkPath);
    symlinkCreated = true;
  } catch { /* Windows without Developer Mode may disallow symlinks */ }
  if (symlinkCreated) {
    assert.deepEqual(extractLocalMediaPaths(`Play "${linkPath}"`), []);
  }
});

test('默认允许任意本地目录的本轮附件，视频回调沿用相同范围，缺失文件不再提示授权', async () => {
  const dir = path.join(root, '临时 素材');
  fs.mkdirSync(dir);
  const { mp4, wav, tsCode } = generateFixtures(dir);
  const provider = makeProvider('http://127.0.0.1:9/v1');
  const options = { model: 'gpt-6.3-astra', provider, settings: DEFAULT_PROXY_SETTINGS };
  const attach = (file: string) => ({ input: `# Files mentioned by the user:\n\n## ${path.basename(file)}: ${file.replaceAll('\\', '/')}\n\n## My request:\n请检查附件` });
  const body: Wire = attach(mp4);
  const bridge = await prepareMediaBridge({ ...options, body });
  assert.equal(bridge.hasClientVideo, true);
  assert.equal(bridge.videoIds.length, 1);
  const id = bridge.videoIds[0]!;
  const registry = scopedVideoRegistry(bridge.videoIds, () => DEFAULT_PROXY_SETTINGS);
  assert.equal(registry.get(id)?.filePath, mp4);
  assert.equal(scopedVideoRegistry([], () => DEFAULT_PROXY_SETTINGS).get(id), undefined);
  assert.equal(scopedVideoRegistry([id], () => ({...DEFAULT_PROXY_SETTINGS, mediaBridgeEnabled: false})).get(id), undefined);
  assert.equal(scopedVideoRegistry([id], () => ({...DEFAULT_PROXY_SETTINGS, mediaAllowedRoots: [path.join(root, 'home')]})).get(id), undefined);
  assert.equal((await prepareMediaBridge({ ...options, body: {input: `请听 "${wav}"`} })).hasAudio, true);
  assert.equal((await prepareMediaBridge({ ...options, body: attach(tsCode) })).modified, false);
  assert.equal((await prepareMediaBridge({ ...options, settings: {...DEFAULT_PROXY_SETTINGS, mediaBridgeEnabled: false}, body: attach(wav) })).modified, false);
  for (const role of ['assistant', 'developer', 'tool', 'system']) {
    const ignored = await prepareMediaBridge({ ...options, body: {input: [{role,content:attach(wav).input}]} });
    assert.equal(ignored.modified, false);
  }
  fs.unlinkSync(mp4);
  assert.equal(registry.get(id), undefined);
  await assert.rejects(prepareMediaBridge({...options,body:attach(mp4)}), (e: any) => e.code === 'MEDIA_UNAVAILABLE' && !e.message.includes('授权'));
});

test('isMediaBridgeEligible activates only for OpenAI GPT/Astra/Codex models on openai-responses', () => {
  const settings: ProxySettings = { ...DEFAULT_PROXY_SETTINGS, mediaAllowedRoots: [root], mediaBridgeEnabled: true };
  const p = makeProvider('http://127.0.0.1:9/v1');
  for (const ok of ['gpt-6.3-astra', 'gpt-6.2-sol', 'gpt-5.4-codex', 'codex-mini', 'o3']) {
    assert.equal(isMediaBridgeEligible(p, ok, settings), true, ok);
  }
  for (const no of ['claude-opus-5-5', 'gemini-4-neon', 'deepseek-v4.1-flash', 'grok-4', 'kimi-k2', 'glm-5', 'qwen3-coder', 'MiniMax-M1', 'gpt-image-2', '']) {
    assert.equal(isMediaBridgeEligible(p, no, settings), false, no);
  }
  assert.equal(isMediaBridgeEligible(p, 'gpt-6.3-astra', { ...settings, mediaBridgeEnabled: false }), false);
  assert.equal(isMediaBridgeEligible({ ...p, protocol: 'anthropic-messages' }, 'gpt-6.3-astra', settings), false);
  assert.equal(isMediaBridgeEligible(p, 'gpt-6.3-astra', settings, true), false);
});

test('prepareMediaBridge handles native audio fast-path, PCM format, FLAC transcode, .webm classification, boilerplate & passthrough', async () => {
  const dir = path.join(root, 'audio-suite');
  fs.mkdirSync(dir, { recursive: true });
  const f = generateFixtures(dir);
  const p = makeProvider('http://127.0.0.1:9/v1');
  const settings: ProxySettings = { ...DEFAULT_PROXY_SETTINGS, mediaAllowedRoots: [root], mediaBridgeEnabled: true, videoBridgeMode: 'client' };

  // Boilerplate and native input_audio items must be untouched
  const passthroughInput = [
    { role: 'user', content: [{ type: 'input_text', text: `# AGENTS.md instructions\nSee ${f.wav}` }] },
    { role: 'user', content: [{ type: 'input_text', text: `<environment_context>${f.wav}</environment_context>` }] },
    { role: 'user', content: [{ type: 'input_text', text: f.wav }, { type: 'input_audio', audio_url: 'data:audio/wav;base64,UklGRg==' }] },
  ];
  const untouchedBody: Wire = { model: 'gpt-6.3-astra', input: structuredClone(passthroughInput) };
  const untouchedRes = await prepareMediaBridge({ body: untouchedBody, provider: p, model: 'gpt-6.3-astra', settings });
  assert.equal(untouchedRes.modified, false);
  assert.equal(untouchedRes.hasAudio, true);
  assert.deepEqual(untouchedBody.input, passthroughInput);

  // Audio fast-path (.wav), raw PCM (.pcm), auto-transcode (.flac), audio-only .webm
  const audioBody: Wire = {
    model: 'gpt-6.3-astra',
    input: [{
      role: 'user',
      content: `Listen to:\n## a: ${f.wav}\n## b: ${f.pcm}\n## c: ${f.flac}\n## d: ${f.webmAudio}`,
    }],
  };
  const blocked = structuredClone(audioBody);
  const restricted = { ...DEFAULT_PROXY_SETTINGS, mediaAllowedRoots: [path.join(root, 'home')] };
  const denied = await prepareMediaBridge({body: blocked, provider: p, model: 'gpt-6.3-astra', settings: restricted});
  assert.equal(denied.modified, false);
  assert.deepEqual(blocked, audioBody);
  const history = { input: [...audioBody.input, {role:'assistant',content:'ok'}, {role:'user',content:'new'}] };
  assert.equal((await prepareMediaBridge({body: history, provider:p, model:'gpt-6.3-astra',settings})).modified, false);
  const attachment = {input: '# Files mentioned by the user:\n## sample.wav: ' + f.wav};
  await assert.rejects(prepareMediaBridge({body:attachment,provider:p,model:'gpt-6.3-astra',settings: restricted}),
    (e: any) => e.code === 'MEDIA_NOT_AUTHORIZED');
  const attached = await prepareMediaBridge({body:attachment,provider:p,model:'gpt-6.3-astra',settings: DEFAULT_PROXY_SETTINGS});
  assert.equal(attached.hasAudio, true);
  const audioRes = await prepareMediaBridge({ body: audioBody, provider: p, model: 'gpt-6.3-astra', settings });
  assert.equal(audioRes.modified, true);
  assert.equal(audioRes.hasAudio, true);
  assert.equal(audioRes.hasClientVideo, false);
  const audioParts = audioBody.input[0].content.filter((c: Wire) => c.type === 'input_audio');
  assert.equal(audioParts.length, 4);
  assert.match(audioParts[0].audio_url, /^data:audio\/wav;base64,/);
  assert.match(audioParts[1].audio_url, /^data:audio\/pcm;base64,/);
  assert.deepEqual(audioParts[1].format, { type: 'audio/pcm', sample_rate: 16000 });
  assert.match(audioParts[2].audio_url, /^data:audio\/mpeg;base64,/);
  assert.match(audioParts[3].audio_url, /^data:audio\/webm;base64,/);

  // Video .webm must classify as video (input_video_reference + video_read tool)
  const webmVidBody: Wire = { model: 'gpt-6.3-astra', input: [{ role: 'user', content: `Inspect "${f.webmVideo}"` }] };
  const webmVidRes = await prepareMediaBridge({ body: webmVidBody, provider: p, model: 'gpt-6.3-astra', settings });
  assert.equal(webmVidRes.hasClientVideo, true);
  assert.equal(webmVidRes.videoIds.length, 1);
  assert.deepEqual(webmVidBody.tools, [{ type: 'video_read', execution: 'client' }]);
  assert.equal(webmVidBody.input[0].content.some((c: Wire) => c.type === 'input_video_reference' && c.execution === 'client'), true);
});

test('media rejection classifiers separate permanent capability errors from transient audio route failures', () => {
  for (const [message, code, video, audio] of [
    ['Unsupported tool type: video_read', '', true, false],
    ['Unsupported input_audio', '', false, true],
    ['Capability unavailable', 'codex_unsupported_capability', true, true],
    ['User codex supports text, image, and file input', '', true, true],
    ['codex 暂不支持音频或视频输入', '', true, true],
    ['Audio input is not supported by this model.', '', false, false],
    ['Invalid request body', '', false, false],
  ] as const) {
    assert.equal(isVideoUnsupportedError(400, message, code), video, message);
    assert.equal(isAudioPermanentUnsupportedError(400, message, code), audio, message);
    assert.equal(isVideoUnsupportedError(503, message, code), false);
    assert.equal(isAudioPermanentUnsupportedError(503, message, code), false);
  }
});

test('video rejection replaces only native video with timestamped JPEGs and caches compatibility for the next turn', async () => {
  const { mp4 } = generateFixtures(root);
  const provider = makeProvider('http://127.0.0.1:9/v1');
  const model = 'gpt-6.3-astra';
  const options = { provider, model, settings: { ...DEFAULT_PROXY_SETTINGS, mediaAllowedRoots: [root] } };
  const body: Wire = { model, tools: [{ type: 'web_search' }], input: [{ role: 'user', content: `Watch "${mp4}"` }] };
  const nextBody = structuredClone(body);
  const bridge = await prepareMediaBridge({ ...options, body });
  assert.equal(bridge.hasClientVideo, true);
  assert.equal(body.tools.at(-1).type, 'video_read');
  assert.equal(body.input[0].content.at(-1).type, 'input_video_reference');
  const retry = mediaRetryHandler({ provider, model, body, bridge, headers: {}, signal: new AbortController().signal });
  assert.equal(await retry.retry(400, 'Unsupported tool type: video_read'), true);
  assert.equal(await retry.retry(400, 'Unsupported tool type: video_read'), false);
  assert.equal(bridge.usedVideoFallback, true);
  assert.equal(bridge.hasClientVideo, false);
  assert.deepEqual(bridge.videoIds, []);
  assert.deepEqual(body.tools, nextBody.tools);
  const parts: Wire[] = body.input[0].content;
  assert.equal(parts[0].text, nextBody.input[0].content);
  assert.ok(!parts.some(part => part.type === 'input_video_reference'));
  const images = parts.filter(part => part.type === 'input_image');
  assert.ok(images.length > 1);
  assert.equal(new Set(images.map(part => part.image_url)).size, images.length);
  let previous = -1;
  for (const image of images) {
    const label = parts[parts.indexOf(image) - 1];
    assert.equal(label.type, 'input_text');
    const stamp = /@ 00:(\d{2}\.\d)\]/.exec(label.text);
    assert.ok(stamp && Number(stamp[1]) > previous && Number(stamp[1]) < 2);
    previous = Number(stamp[1]);
    assert.match(image.image_url, /^data:image\/jpeg;base64,/);
    const jpeg = Buffer.from(image.image_url.split(',')[1], 'base64');
    assert.equal(jpeg.readUInt16BE(), 0xffd8);
    assert.equal(jpeg.readUInt16BE(jpeg.length - 2), 0xffd9);
  }
  assert.equal(isProviderMediaUnsupported(provider, model, 'video'), true);
  assert.equal(isProviderMediaUnsupported(provider, model, 'audio'), false);
  assert.equal(isProviderMediaUnsupported(provider, 'gpt-6.2-sol', 'video'), false);
  const next = await prepareMediaBridge({ ...options, body: nextBody });
  assert.equal(next.usedVideoFallback, true);
  assert.equal(next.hasClientVideo, false);
  assert.deepEqual(nextBody, body);
});

test('audio rejection replaces input_audio with local path and ffprobe metadata, including on the next turn', async () => {
  const { wav } = generateFixtures(root);
  const provider = makeProvider('http://127.0.0.1:9/v1');
  const model = 'gpt-6.3-astra';
  const options = { provider, model, settings: { ...DEFAULT_PROXY_SETTINGS, mediaAllowedRoots: [root] } };
  const body: Wire = { model, input: [{ role: 'user', content: `Hear "${wav}"` }] };
  const nextBody = structuredClone(body);
  const bridge = await prepareMediaBridge({ ...options, body });
  assert.equal(bridge.hasAudio, true);
  assert.equal(body.input[0].content.at(-1).type, 'input_audio');
  const retry = mediaRetryHandler({ provider, model, body, bridge, headers: {}, signal: new AbortController().signal });
  assert.equal(await retry.retry(400, 'Capability unavailable', 'codex_unsupported_capability'), true);
  assert.equal(bridge.usedAudioFallback, true);
  assert.equal(bridge.hasAudio, false);
  const parts: Wire[] = body.input[0].content;
  assert.deepEqual(parts.map(part => part.type), ['input_text', 'input_text']);
  assert.equal(parts[0].text, nextBody.input[0].content);
  assert.ok(parts[1].text.includes(wav));
  assert.match(parts[1].text, /1\.00 s.*pcm_s16le.*16000 Hz.*声道 1/);
  assert.equal(isProviderMediaUnsupported(provider, model, 'audio'), true);
  assert.equal(isProviderMediaUnsupported(provider, model, 'video'), false);
  const next = await prepareMediaBridge({ ...options, body: nextBody });
  assert.equal(next.usedAudioFallback, true);
  assert.equal(next.hasAudio, false);
  assert.deepEqual(nextBody, body);
});

test('server video upload 404 downgrades to client video_read and still allows image fallback', async () => {
  const { mp4 } = generateFixtures(root);
  const uploads: string[] = [];
  const mock = http.createServer((req, res) => {
    uploads.push(`${req.method} ${req.url}`);
    req.resume();
    res.writeHead(404, { 'content-type': 'application/json' }).end(JSON.stringify({ error: { message: 'Files not supported' } }));
  });
  await startServer(mock);
  servers.push(mock);
  const provider = makeProvider(addr(mock) + '/v1');
  const model = 'gpt-6.3-astra';
  const body: Wire = { model, input: [{ role: 'user', content: `Watch "${mp4}"` }] };
  const settings: ProxySettings = { ...DEFAULT_PROXY_SETTINGS, mediaAllowedRoots: [root], videoBridgeMode: 'server' };
  const bridge = await prepareMediaBridge({ body, provider, model, settings });
  assert.deepEqual(uploads, ['POST /v1/files']);
  assert.equal(bridge.hasServerVideo, false);
  assert.equal(bridge.hasClientVideo, true);
  assert.equal(isProviderMediaUnsupported(provider, model, 'video'), false);
  assert.deepEqual(body.tools, [{ type: 'video_read', execution: 'client' }]);
  assert.deepEqual(body.input[0].content.at(-1), { type: 'input_video_reference', execution: 'client', video_id: bridge.videoIds[0] });
  assert.equal(getVideoRegistry().get(bridge.videoIds[0])?.filePath, mp4);
  await applyMediaCompatibilityFallback({ body, bridge, fallbackVideo: true, fallbackAudio: false });
  assert.equal(bridge.usedVideoFallback, true);
  assert.equal(body.tools.length, 0);
  assert.ok(body.input[0].content.some((part: Wire) => part.type === 'input_image'));
  assert.ok(!body.input[0].content.some((part: Wire) => part.type === 'input_video_reference'));
});

test('仅 Astra 用 Files 上传带声原片，音频原样内联，拒绝时保留上游错误且不重放', async () => {
  const { mp4, wav, silentMp4 } = generateFixtures(root);
  const uploads: Buffer[] = [], requests: Wire[] = [];
  const mock = http.createServer(async (req, res) => {
    const chunks: Buffer[] = [];
    for await (const c of req) chunks.push(c);
    const bytes = Buffer.concat(chunks);
    if (req.url === '/v1/files') {
      uploads.push(bytes);
      res.writeHead(uploads.length === 1 ? 200 : 404, { 'content-type': 'application/json' })
        .end(JSON.stringify(uploads.length === 1 ? {id:'file_native'} : {error:{message:'文件接口不可用'}}));
      return;
    }
    requests.push(JSON.parse(bytes.toString()));
    res.writeHead(400, { 'content-type': 'application/json' }).end(JSON.stringify({
      error:{message:'Audio input is not supported by this model.',param:'input',code:'invalid_value',type:'invalid_request_error'},
    }));
  });
  await startServer(mock);
  servers.push(mock);
  const model = 'gpt-6.3-astra';
  const provider = db.createProvider({ appType:'codex',name:'Only astra',phuketGroupId:155,protocol:'openai-responses',
    baseUrl:addr(mock)+'/v1',model,apiKey:`fixture-${randomUUID()}` });
  db.setCurrentProvider('codex', provider.id);
  await proxy.updateSettings({ ...proxy.getStatus().settings, mediaAllowedRoots: [] });
  const send = (file: string) => fetch(base + '/v1/responses', {
    method:'POST',headers:{'content-type':'application/json'}, body:JSON.stringify({model,stream:true,store:false,
      input:[{role:'user',content:[{type:'input_text',text:`# Files mentioned by the user:\n\n## ${path.basename(file)}: ${file}\n\n## My request:\n请分析附件`}]}] }),
  });
  for (const file of [mp4, wav]) {
    const res = await send(file);
    assert.equal(res.status, 400);
    const response = await res.json() as Wire;
    assert.equal(response.error.code, 'invalid_value');
    assert.match(response.error.message, /Audio input is not supported/);
  }
  const logs = db.logs().items;
  assert.ok(logs.some(log => log.error?.includes('上游模型不支持音频输入')));
  assert.ok(logs.some(log => log.error?.includes('上游模型不支持视频中的音轨')));
  assert.ok(logs.every(log => !log.error?.includes(root)));
  assert.equal(uploads.length, 1);
  assert.ok(uploads[0].includes(Buffer.from('user_data')));
  assert.ok(uploads[0].includes(Buffer.from('Content-Type: video/mp4')));
  assert.ok(uploads[0].includes(fs.readFileSync(mp4)));
  assert.equal(requests.length, 2);
  assert.deepEqual(requests[0].tools,[{type:'video_read',execution:'server'}]);
  assert.deepEqual(requests[0].input[0].content.slice(1),[{type:'input_video_reference',execution:'server',file_id:'file_native'}]);
  assert.deepEqual(requests[1].input[0].content.slice(1),[{type:'input_audio',audio_url:'data:audio/wav;base64,'+fs.readFileSync(wav,'base64')}]);
  const failedUpload = await send(silentMp4);
  assert.equal(failedUpload.status, 404);
  await failedUpload.text();
  assert.equal(uploads.length, 2);
  assert.equal(requests.length, 2);
});

test('仅 Astra 保留原生文件引用和显式客户端模式，服务端或客户端能力错误不降级', async () => {
  const { mp4 } = generateFixtures(root);
  const provider = makeProvider('http://127.0.0.1:9/v1', {phuketGroupId:155});
  const model = 'gpt-6.3-astra', signal = new AbortController().signal;
  const options = { provider,model,settings:DEFAULT_PROXY_SETTINGS,signal };
  const caller = {model,tools:[{type:'video_read',execution:'server'}],input:[{role:'user',content:[
    {type:'input_audio',file_id:'file_native_audio'}, {type:'input_video_reference',file_id:'file_caller',execution:'server'},
  ]}]};
  const input = structuredClone(caller);
  await prepareMediaBridge({...options,body:input});
  assert.deepEqual(input,caller);
  const hosted: Wire = {model,tools:[{type:'video_read'}],input:[{role:'user',content:[{type:'input_video_reference',file_id:'file_hosted'}]}]};
  await prepareMediaBridge({...options,body:hosted});
  assert.deepEqual(hosted.tools,[{type:'video_read',execution:'server'}]);
  const body: Wire = {model,store:false,include:['message.output_text.logprobs'],input:`请读 "${mp4}"`,tools:[{type:'video_read',execution:'client'}]};
  const bridge = await prepareMediaBridge({...options,body});
  assert.equal(bridge.hasClientVideo,true);
  assert.deepEqual(body.include,['message.output_text.logprobs','reasoning.encrypted_content']);
  const retry=mediaRetryHandler({body,provider,model,headers:{},bridge,signal});
  assert.equal(retry.pending,false);
  for(const message of ['仅支持服务端处理视频文件。','Unsupported tool type: video_read','Audio input is not supported by this model.']) {
    assert.equal(await retry.retry(400,message),false);
    assert.equal(await retry.retry(0,{type:'response.failed',response:{error:{message}}}),false);
  }
  assert.equal(body.input[0].content.at(-1).execution,'client');
  assert.equal(bridge.usedVideoFallback,false);
  assert.equal(bridge.usedAudioFallback,false);
});

test('executeClientVideoCalls enforces crop-before-scale, strictly increasing timestamps, WAV audio, silent omit & diagnostic errors', async () => {
  const dir = path.join(root, 'video-exec');
  fs.mkdirSync(dir, { recursive: true });
  const f = generateFixtures(dir);
  const p = makeProvider('http://127.0.0.1:9/v1');
  const settings: ProxySettings = { ...DEFAULT_PROXY_SETTINGS, mediaAllowedRoots: [root], videoBridgeMode: 'client' };

  // Filter order verification
  const filterRes = buildVideoFrameFilters({ x: 10, y: 12, width: 80, height: 60 }, { width: 40, height: 30 }, { duration_seconds: 2, width: 160, height: 120, has_audio: true, source_fps: 10 });
  assert.deepEqual(filterRes.filters, ['crop=80:60:10:12', 'scale=40:30:flags=lanczos']);

  // Strictly increasing timestamps in [start, min(end, duration))
  const ts = computeFrameTimestamps(0.5, 2.0, 5);
  assert.equal(ts.length, 5);
  for (let i = 0; i < ts.length; i++) {
    assert.ok(ts[i] >= 0.5 && ts[i] < 2.0);
    if (i > 0) assert.ok(ts[i] > ts[i - 1]);
  }

  // Register audio+video MP4 and silent MP4
  const body: Wire = { model: 'gpt-6.3-astra', input: [{ role: 'user', content: `## v1: ${f.mp4}\n## v2: ${f.silentMp4}` }] };
  const res = await prepareMediaBridge({ body, provider: p, model: 'gpt-6.3-astra', settings });
  assert.equal(res.videoIds.length, 2);
  const [vidWithAudio, vidSilent] = res.videoIds;
  const scoped = scopedVideoRegistry([vidWithAudio], () => settings);
  assert.equal(scoped.get(vidWithAudio)?.videoId, vidWithAudio);
  assert.equal(scoped.get(vidSilent), undefined);
  assert.equal(scopedVideoRegistry([vidWithAudio], () => ({ ...settings, mediaAllowedRoots: [path.join(root, 'home')] })).get(vidWithAudio), undefined);

  // Deterministic video_id on repeat
  const body2: Wire = { model: 'gpt-6.3-astra', input: [{ role: 'user', content: `## v1: ${f.mp4}` }] };
  const res2 = await prepareMediaBridge({ body: body2, provider: p, model: 'gpt-6.3-astra', settings });
  assert.equal(res2.videoIds[0], vidWithAudio);

  // Execute metadata + video_read (with audio, silent, and unknown video_id)
  const outputs = await executeClientVideoCalls([
    { id: 'vm_1', type: 'video_metadata_call', call_id: 'call_m1', execution: 'client', video_id: vidWithAudio },
    { id: 'vm_miss', type: 'video_metadata_call', call_id: 'call_miss', execution: 'client', video_id: 'vid_unknown' },
    {
      id: 'vr_1', type: 'video_read_call', call_id: 'call_r1', execution: 'client', status: 'completed',
      video_id: vidWithAudio, start_seconds: 0, end_seconds: 1.5, modalities: ['frames', 'audio'],
      frames: { fps: 2, crop: { x: 16, y: 16, width: 80, height: 60 }, size: { width: 40, height: 30 } },
    },
    {
      id: 'vr_silent', type: 'video_read_call', call_id: 'call_r2', execution: 'client', status: 'completed',
      video_id: vidSilent, start_seconds: 0, end_seconds: 1.0, modalities: ['frames', 'audio'],
      frames: { fps: 2 },
    },
  ], getVideoRegistry());

  assert.equal(outputs.length, 4);
  assert.equal(outputs[0].type, 'video_metadata_call_output');
  assert.equal(outputs[0].output.width, 160);
  assert.equal(outputs[0].output.height, 120);
  assert.equal(outputs[0].output.has_audio, true);
  assert.ok(outputs[0].output.duration_seconds > 0 && outputs[0].output.source_fps > 0);

  assert.equal(typeof outputs[1].output, 'string');
  assert.match(outputs[1].output, /Video not found/);

  assert.equal(outputs[2].type, 'video_read_call_output');
  assert.equal(outputs[2].status, 'completed');
  assert.ok(Array.isArray(outputs[2].output.frames) && outputs[2].output.frames.length >= 1 && outputs[2].output.frames.length <= 48);
  assert.match(outputs[2].output.frames[0].image_url, /^data:image\/jpeg;base64,/);
  assert.equal(outputs[2].output.audio.start_seconds, 0);
  assert.match(outputs[2].output.audio.audio_url, /^data:audio\/wav;base64,/);

  // Silent video must omit audio field
  assert.ok(Array.isArray(outputs[3].output.frames) && outputs[3].output.frames.length >= 1);
  assert.equal(outputs[3].output.audio, undefined);
});

test('HTTP and WS /v1/responses run end-to-end client video_read loop, server upload mode, audio route retry, and pure error forwarding', async () => {
  const dir = path.join(root, 'e2e');
  fs.mkdirSync(dir, { recursive: true });
  const f = generateFixtures(dir);

  // 1. Mock upstream supporting client video_read loop (HTTP + WS), /v1/files server upload, audio pool-route retry, and 400 video_read error
  let fileUploads = 0;
  let audioAttempts = 0;
  const seenAudioKeys: string[] = [];
  const seenAudioSessions: string[] = [];
  const httpBodies: Wire[] = [];
  const wsFrames: Wire[] = [];

  const mock = http.createServer(async (req, res) => {
    const chunks: Buffer[] = [];
    for await (const c of req) chunks.push(c);
    const buf = Buffer.concat(chunks);

    if (req.url === '/v1/files' && req.method === 'POST') {
      fileUploads++;
      res.writeHead(200, { 'content-type': 'application/json' }).end(JSON.stringify({ id: `file_mock_${fileUploads}`, purpose: 'user_data' }));
      return;
    }

    const body = JSON.parse(buf.toString('utf8')) as Wire;
    httpBodies.push(body);

    // Scenario: audio retry test (fails twice with Audio input is not supported, succeeds on 3rd attempt)
    if (body.metadata?.test_case === 'audio_retry_http') {
      audioAttempts++;
      seenAudioKeys.push(String(body.prompt_cache_key ?? ''));
      seenAudioSessions.push(String(req.headers['session-id'] ?? ''));
      if (audioAttempts === 1) {
        res.writeHead(400, { 'content-type': 'application/json' }).end(JSON.stringify({ error: { code: 'invalid_value', message: 'Audio input is not supported by this model.' } }));
        return;
      }
      if (audioAttempts === 2) {
        res.writeHead(200, { 'content-type': 'text/event-stream' }).end(
          sse({ type: 'response.created', response: { id: 'resp_fail_2' } })
          + sse({ type: 'response.failed', response: { id: 'resp_fail_2', status: 'failed', error: { message: 'Audio input is not supported by this model.' } } }),
        );
        return;
      }
      res.writeHead(200, { 'content-type': 'text/event-stream' }).end(
        sse({ type: 'response.created', response: { id: 'resp_audio_ok' } })
        + sse({ type: 'response.output_text.delta', delta: '440Hz tone' })
        + sse({ type: 'response.completed', response: { id: 'resp_audio_ok', status: 'completed', output: [{ type: 'message', role: 'assistant', content: [{ type: 'output_text', text: '440Hz tone' }] }] } }),
      );
      return;
    }

    // Scenario: pure native upstream 400 error forwarding (NO keyframe downgrade!)
    if (body.metadata?.test_case === 'unsupported_video_tool') {
      res.writeHead(400, { 'content-type': 'application/json' }).end(JSON.stringify({ error: { type: 'invalid_request_error', message: 'Unsupported tool type: video_read' } }));
      return;
    }

    // Scenario: HTTP client video_read loop (round 0 -> metadata_call, round 1 -> read_call, round 2 -> final answer)
    const inputs = Array.isArray(body.input) ? body.input : [];
    const hasMetaOut = inputs.some((x: Wire) => x.type === 'video_metadata_call_output');
    const hasReadOut = inputs.some((x: Wire) => x.type === 'video_read_call_output');
    const vidRef = inputs.flatMap((x: Wire) => Array.isArray(x.content) ? x.content : []).find((c: Wire) => c.type === 'input_video_reference');

    if (body.metadata?.test_case === 'video_http_loop') {
      if (!hasMetaOut) {
        const call = { id: 'vm_h1', type: 'video_metadata_call', call_id: 'call_hm1', execution: 'client', video_id: vidRef.video_id };
        res.writeHead(200, { 'content-type': 'text/event-stream' }).end(
          sse({ type: 'response.created', response: { id: 'resp_vh_1' } })
          + sse({ type: 'response.output_item.done', item: call, output_index: 0 })
          + sse({ type: 'response.completed', response: { id: 'resp_vh_1', status: 'completed', output: [call] } }),
        );
        return;
      }
      if (!hasReadOut) {
        const call = { id: 'vr_h1', type: 'video_read_call', call_id: 'call_hr1', execution: 'client', status: 'completed', video_id: vidRef.video_id, start_seconds: 0, end_seconds: 1, modalities: ['frames', 'audio'], frames: { fps: 2 } };
        res.writeHead(200, { 'content-type': 'text/event-stream' }).end(
          sse({ type: 'response.created', response: { id: 'resp_vh_2' } })
          + sse({ type: 'response.output_item.done', item: call, output_index: 0 })
          + sse({ type: 'response.completed', response: { id: 'resp_vh_2', status: 'completed', output: [call] } }),
        );
        return;
      }
      res.writeHead(200, { 'content-type': 'text/event-stream' }).end(
        sse({ type: 'response.created', response: { id: 'resp_vh_3' } })
        + sse({ type: 'response.output_text.delta', delta: 'HTTP video understood' })
        + sse({ type: 'response.completed', response: { id: 'resp_vh_3', status: 'completed', output: [{ type: 'message', role: 'assistant', content: [{ type: 'output_text', text: 'HTTP video understood' }] }] } }),
      );
      return;
    }

    // Default JSON response (e.g. server video mode)
    res.writeHead(200, { 'content-type': 'application/json' }).end(JSON.stringify({ id: 'resp_srv_ok', status: 'completed', output_text: 'server ok', output: [] }));
  });

  mock.on('upgrade', (req, socket, head) => {
    const ws = acceptWebSocket(req, socket as Socket, head);
    let lastVidId = '';
    void (async () => {
      for await (const msg of ws) {
        const frame = JSON.parse(String(msg)) as Wire;
        wsFrames.push(frame);
        const inputs = Array.isArray(frame.input) ? frame.input : [];
        const vidRef = inputs.flatMap((x: Wire) => Array.isArray(x.content) ? x.content : []).find((c: Wire) => c.type === 'input_video_reference');
        if (vidRef?.video_id) lastVidId = vidRef.video_id;

        const hasMetaOut = inputs.some((x: Wire) => x.type === 'video_metadata_call_output');
        const hasReadOut = inputs.some((x: Wire) => x.type === 'video_read_call_output');
        if (!hasMetaOut && !hasReadOut && lastVidId) {
          const call = { id: 'vm_w1', type: 'video_metadata_call', call_id: 'call_wm1', execution: 'client', video_id: lastVidId };
          await ws.sendText(JSON.stringify({ type: 'response.created', response: { id: 'resp_vw_1' } }));
          await ws.sendText(JSON.stringify({ type: 'response.output_item.done', item: call, output_index: 0 }));
          await ws.sendText(JSON.stringify({ type: 'response.completed', response: { id: 'resp_vw_1', status: 'completed', output: [call] } }));
        } else if (hasMetaOut && !hasReadOut) {
          const call = { id: 'vr_w1', type: 'video_read_call', call_id: 'call_wr1', execution: 'client', status: 'completed', video_id: lastVidId, start_seconds: 0, end_seconds: 1, modalities: ['frames', 'audio'], frames: { fps: 2 } };
          await ws.sendText(JSON.stringify({ type: 'response.created', response: { id: 'resp_vw_2' } }));
          await ws.sendText(JSON.stringify({ type: 'response.output_item.done', item: call, output_index: 0 }));
          await ws.sendText(JSON.stringify({ type: 'response.completed', response: { id: 'resp_vw_2', status: 'completed', output: [call] } }));
        } else {
          await ws.sendText(JSON.stringify({ type: 'response.created', response: { id: 'resp_vw_3' } }));
          await ws.sendText(JSON.stringify({ type: 'response.output_text.delta', delta: 'WS video understood' }));
          await ws.sendText(JSON.stringify({ type: 'response.completed', response: { id: 'resp_vw_3', status: 'completed', output: [{ type: 'message', role: 'assistant', content: [{ type: 'output_text', text: 'WS video understood' }] }] } }));
        }
      }
    })();
  });

  await startServer(mock);
  servers.push(mock);
  const provider = db.createProvider({
    name: 'Mock OpenAI',
    protocol: 'openai-responses',
    appType: 'codex',
    baseUrl: addr(mock) + '/v1',
    model: 'gpt-6.3-astra',
    apiKey: `fixture-${randomUUID()}`,
  });
  db.setCurrentProvider('codex', provider.id);

  // Test A: HTTP audio pool-route retry (400 -> 200 SSE response.failed -> 200 SSE success)
  assert.equal(isAudioUnsupportedRouteError(400, 'Audio input is not supported by this model.'), true);
  const audioHttp = await fetch(base + '/v1/responses', {
    method: 'POST',
    headers: { 'content-type': 'application/json', accept: 'text/event-stream' },
    body: JSON.stringify({ model: 'gpt-6.3-astra', stream: true, store: false, metadata: { test_case: 'audio_retry_http' }, input: [{ role: 'user', content: `Hear "${f.wav}"` }] }),
  });
  assert.equal(audioHttp.status, 200);
  const audioSseText = await audioHttp.text();
  assert.match(audioSseText, /440Hz tone/);
  assert.equal(audioAttempts, 3);
  assert.notEqual(seenAudioKeys[1], seenAudioKeys[2]);
  assert.notEqual(seenAudioSessions[1], seenAudioSessions[2]);

  // Test B: HTTP client video_read loop (3 internal rounds, 1 final SSE stream to client)
  const vidHttp = await fetch(base + '/v1/responses', {
    method: 'POST',
    headers: { 'content-type': 'application/json', accept: 'text/event-stream' },
    body: JSON.stringify({ model: 'gpt-6.3-astra', stream: true, store: false, metadata: { test_case: 'video_http_loop' }, input: [{ role: 'user', content: `Watch "${f.mp4}"` }] }),
  });
  assert.equal(vidHttp.status, 200);
  const vidSseText = await vidHttp.text();
  assert.match(vidSseText, /HTTP video understood/);
  assert.ok(!vidSseText.includes('video_metadata_call'));
  assert.ok(!vidSseText.includes('video_read_call'));

  // Test C: Pure official native error forwarding (NO keyframe downgrade!)
  const errHttp = await fetch(base + '/v1/responses', {
    method: 'POST',
    headers: { 'content-type': 'application/json' },
    body: JSON.stringify({
      model: 'gpt-6.3-astra', store: false, metadata: { test_case: 'unsupported_video_tool' },
      tools: [{ type: 'video_read', execution: 'client' }],
      input: [{ role: 'user', content: [{ type: 'input_video_reference', execution: 'client', video_id: 'vid_caller' }] }],
    }),
  });
  assert.equal(errHttp.status, 400);
  const errJson = await errHttp.json() as Wire;
  assert.match(errJson.error.message, /Unsupported tool type: video_read/);
  assert.equal(httpBodies.filter(body => body.metadata?.test_case === 'unsupported_video_tool').length, 1);

  // 前面的 HTTP 用例使用默认设置。此处手动打开 WS，再验证三轮视频续接。
  await proxy.updateSettings({ ...proxy.getStatus().settings, openaiWebSocket: true });
  const ws: WebSocketConnection = await connectWebSocket(new URL(base.replace('http:', 'ws:') + '/v1/responses'), {}, AbortSignal.timeout(10_000));
  await ws.sendText(JSON.stringify({ type: 'response.create', model: 'gpt-6.3-astra', input: [{ role: 'user', content: `Watch "${f.mp4}"` }] }));
  const wsOut: Wire[] = [];
  do {
    wsOut.push(JSON.parse(String(await ws.readMessage())));
  } while (!['error', 'response.completed', 'response.incomplete', 'response.failed'].includes(wsOut.at(-1)!.type));
  await ws.close();
  assert.equal(wsFrames.length, 3);
  assert.deepEqual(wsFrames[0].tools, [{ type: 'video_read', execution: 'client' }]);
  assert.equal(wsFrames[1].previous_response_id, 'resp_vw_1');
  assert.equal(wsFrames[1].input[0].type, 'video_metadata_call_output');
  assert.equal(wsFrames[2].previous_response_id, 'resp_vw_2');
  assert.equal(wsFrames[2].input[0].type, 'video_read_call_output');
  assert.equal(wsOut.find(e => e.type === 'response.output_text.delta')?.delta, 'WS video understood');

  // Test E: Server video mode (/v1/files upload + LRU cache reuse across 2 turns)
  await proxy.updateSettings({ ...proxy.getStatus().settings, videoBridgeMode: 'server' });
  for (const turnIdx of [1, 2]) {
    const srvRes = await fetch(base + '/v1/responses', {
      method: 'POST',
      headers: { 'content-type': 'application/json' },
      body: JSON.stringify({ model: 'gpt-6.3-astra', input: [{ role: 'user', content: `Turn ${turnIdx}: "${f.mp4}"` }] }),
    });
    assert.equal(srvRes.status, 200);
    await srvRes.json();
  }
  assert.equal(fileUploads, 1, 'second turn must reuse cached server file_id');
  const lastBody = httpBodies.at(-1)!;
  assert.deepEqual(lastBody.tools, [{ type: 'video_read', execution: 'server' }]);
  assert.deepEqual(
    lastBody.input[0].content.find((c: Wire) => c.type === 'input_video_reference'),
    { type: 'input_video_reference', execution: 'server', file_id: 'file_mock_1' },
  );
});
