/**
 * 同负载回环代理基准。仅需项目原有 dist/server、Node 24 和原生 release 程序。
 * node native/bench/proxy.mjs [--native 文件] [--quick] [--rounds 6] [--count 256] [--warmup 32]
 * 驱动、模拟上游、旧版、原生、旧版同步策略对照各用独立进程；不启动 Electron 或桌面界面。
 */
import http from 'node:http';
import net from 'node:net';
import path from 'node:path';
import os from 'node:os';
import { fileURLToPath, pathToFileURL } from 'node:url';
import { createHash, randomBytes } from 'node:crypto';
import { fork, spawn } from 'node:child_process';
import { performance } from 'node:perf_hooks';
import { isDeepStrictEqual, parseArgs } from 'node:util';
import { setTimeout as delay } from 'node:timers/promises';
import { once } from 'node:events';
import { createReadStream } from 'node:fs';
import { access, copyFile, lstat, mkdir, mkdtemp, readFile, rm, stat, writeFile } from 'node:fs/promises';

const self = fileURLToPath(import.meta.url);
const root = path.resolve(path.dirname(self), '../..');
const work = path.join(root, '.desktop/native/bench-proxy');
const HOST = '127.0.0.1';
const endpoint = '/v1/responses';
const model = 'gpt-6.3-astra';
const providerCount = 8;
const text = '这是隔离回环基准的固定合成文本，只用于测试数据传输和本地缓存标记，不需要真实模型。'.repeat(36);
const sentinel = '合成首块';
const firstDelta = Buffer.from(sentinel);
const now = () => performance.now();
const round = (n, digits = 3) => Number(n.toFixed(digits));
const digest = v => createHash('sha256').update(v).digest('hex');
const sourceHash = async file => {
  const hash = createHash('sha256');
  for await (const chunk of createReadStream(file)) hash.update(chunk);
  return hash.digest('hex');
};
class BenchError extends Error {}
function ensure(condition, message) {
  if (!condition) throw new BenchError(message);
}
function problem(err) {
  return err instanceof BenchError ? err.message :
    '运行失败（' + (/^[A-Z0-9_]+$/.test(err?.code) ? err.code : '未分类异常') + '），未输出请求、凭据或原始异常。';
}
const encode = v => Buffer.from(JSON.stringify(v));
const parse = buf => {
  try { return JSON.parse(buf); } catch { throw new BenchError('接口未返回有效 JSON。'); }
};
const sourceBody = stream => ({
  model, stream, store: false, reasoning: { effort: 'medium' },
  instructions: '仅做本地传输基准，返回合成占位结果。',
  input: [{ role: 'user', content: [{ type: 'input_text', text }] }],
});
const bodies = { json: encode(sourceBody(false)), sse: encode(sourceBody(true)) };
const keyOf = (tag, lane, turn) => tag + '_l' + lane + '_n' + turn;
const sessionOf = (tag, lane) => 'session_' + tag + '_l' + lane;
function wireBody(spec, lane, turn) {
  const body = sourceBody(spec.kind === 'sse');
  body.service_tier = 'priority';
  if (turn > 0) {
    body.prompt_cache_options = { comparison_response_id: 'resp_' + keyOf(spec.tag, lane, turn - 1) };
    body.input[0].content[0].prompt_cache_breakpoint = { mode: 'explicit' };
  }
  return body;
}
function reply(kind, id, cached) {
  const value = {
    id: 'resp_' + id, object: 'response', status: 'completed', model, service_tier: 'priority',
    output: [{ type: 'message', role: 'assistant', status: 'completed',
      content: [{ type: 'output_text', text: sentinel + '，第二块，最终块。', annotations: [] }] }],
    usage: {
      input_tokens: 2048, input_tokens_details: { cached_tokens: cached ? 1536 : 0, cache_write_tokens: 256 },
      output_tokens: 24, total_tokens: 2072,
    },
    ...(cached ? { prompt_cache_diagnostics: { type: 'cache_hit' } } : {}),
  };
  if (kind === 'json') return [encode(value)];
  const event = v => 'event: ' + v.type + '\ndata: ' + JSON.stringify(v) + '\n\n';
  const delta = v => event({ type: 'response.output_text.delta', delta: v });
  return [
    Buffer.from(event({ type: 'response.created', response: { id: value.id, model, status: 'in_progress', output: [] } }) + delta(sentinel)),
    Buffer.from(delta('，第二块') + delta('，最终块。')),
    Buffer.from(event({ type: 'response.completed', response: value }) + 'data: [DONE]\n\n'),
  ];
}

async function listen(server) {
  server.listen({ host: HOST, port: 0, exclusive: true });
  await once(server, 'listening');
  const address = server.address();
  ensure(address?.address === HOST && address.port > 0, '监听地址不是本机回环。');
  return address.port;
}
async function closeServer(server) {
  if (!server?.listening) return;
  const closing = new Promise(resolve => server.close(resolve));
  server.closeAllConnections?.();
  await closing;
}
async function freePort() {
  const server = net.createServer();
  const port = await listen(server);
  await closeServer(server);
  return port;
}

// 只在隔离子进程中加出站保护。模拟上游不允许主动建连，旧端只允许连接本轮模拟上游。
function constrainSockets(port) {
  const original = net.Socket.prototype.connect;
  let denied = 0;
  net.Socket.prototype.connect = function (...args) {
    let arg = args[0];
    if (Array.isArray(arg)) arg = arg[0];
    const host = typeof arg === 'object' ? arg.host : args[1];
    const target = Number(typeof arg === 'object' ? arg.port : arg);
    if (!port || host !== HOST || target !== port) {
      denied++;
      throw new BenchError('隔离服务阻止了一次非测试连接。');
    }
    return original.apply(this, args);
  };
  return () => denied;
}

async function legacyWorker({ port, sqliteNormal = false }) {
  const denied = constrainSockets(port);
  const { createRuntime, createManagementApp } = await import(pathToFileURL(path.join(root, 'dist/server/app.js')).href);
  const origin = 'http://' + HOST + ':' + port;
  const forbidden = async () => { throw new BenchError('基准禁止云端调用。'); };
  const runtime = createRuntime({
    phuketBaseUrl: origin, fetch: forbidden,
    startupNetworkCheck: {
      targetUrl: origin, lookup: forbidden,
      discover: async () => ({ source: 'none', required: false, excluded: true, proxy: null }),
    },
  });
  // 仅额外对照进程调整自己临时数据库的连接级同步策略，主结果始终保留两版出厂设置。
  const db = runtime.db.sql;
  const originalMode = db.prepare('PRAGMA synchronous').get().synchronous;
  if (sqliteNormal) db.exec('PRAGMA synchronous=NORMAL');
  const sqlite = {
    version: db.prepare('SELECT sqlite_version() AS v').get().v,
    journalMode: db.prepare('PRAGMA journal_mode').get().journal_mode,
    originalMode, synchronous: db.prepare('PRAGMA synchronous').get().synchronous,
  };
  ensure(!sqliteNormal || sqlite.synchronous === 1, '旧端数据库对照设置未生效。');
  // 不导入 server/index，不执行目录刷新、启动诊断、自动更新、接管或真实客户端配置写入。
  const server = http.createServer(createManagementApp(path.join(process.cwd(), 'empty-web'), runtime));
  return {
    port: await listen(server),
    database() { return sqlite; },
    async shutdown() {
      await closeServer(server);
      await runtime.close();
      ensure(!denied(), '旧版尝试访问非模拟地址。');
    },
  };
}

// 模拟上游只缓存当前阶段的合成请求，内容比较、摘要、计数全部放在计时区间之外。
async function upstreamWorker({ auth }) {
  const denied = constrainSockets(0);
  let batch = null, sockets = 0, unexpected = 0, totalRequests = 0;
  const socketId = new WeakMap();
  const server = http.createServer((req, res) => {
    const current = batch;
    const id = req.headers['x-client-request-id'];
    const row = current?.expected.get(id);
    if (!row || row.seen || req.socket.remoteAddress !== HOST || req.url !== endpoint || req.method !== 'POST') {
      unexpected++;
      req.resume();
      res.writeHead(409).end();
      return;
    }
    totalRequests++;
    row.seen = true;
    const socket = socketId.get(req.socket);
    const reused = socket.count++ > 0;
    if (reused) current.reused++;
    current.connections.add(socket.id);
    if (row.turn >= current.spec.warm / current.spec.lanes) {
      current.timedReused += Number(reused);
      current.timedSockets.add(socket.id);
    }
    if (current.spec.burst) current.waves[row.turn].add(socket.id);
    const headers = req.headers;
    row.safe = headers.authorization === 'Bearer ' + auth &&
      headers.session_id === row.session && headers.thread_id === row.session &&
      !headers.cookie && !headers['x-codex-turn-metadata'] &&
      headers['content-type']?.startsWith('application/json');
    const chunks = [];
    let bytes = 0;
    req.on('data', chunk => {
      if ((bytes += chunk.length) > 65536) req.destroy();
      else chunks.push(chunk);
    });
    req.on('end', () => {
      row.payload = chunks.length === 1 ? chunks[0] : Buffer.concat(chunks);
      res.setHeader('x-request-id', id);
      res.setHeader('cache-control', 'no-store');
      if (current.spec.kind === 'json') {
        res.setHeader('content-type', 'application/json');
        if (current.spec.burst) {
          // 强制每波达到八条同时在途的连接，避免客户端依次复用一条连接冒充并发。
          current.barrier.push(() => res.end(row.parts[0]));
          if (current.barrier.length === current.spec.lanes) {
            for (const reply of current.barrier.splice(0)) reply();
          }
        } else res.end(row.parts[0]);
      } else {
        res.setHeader('content-type', 'text/event-stream; charset=utf-8');
        res.setHeader('x-accel-buffering', 'no');
        res.write(row.parts[0]);
        const finish = () => setImmediate(() => {
          res.write(row.parts[1]);
          setImmediate(() => res.end(row.parts[2]));
        });
        // 独立的流式验证：只有负载进程收到首个文本增量并通过 IPC 确认，才允许发送终帧。
        if (current.spec.gated) current.release = finish;
        else finish();
      }
    });
    req.on('error', () => { unexpected++; });
  });
  server.keepAliveTimeout = 120000;
  server.on('connection', socket => {
    socket.setNoDelay(true);
    socketId.set(socket, { id: ++sockets, count: 0 });
  });
  return {
    port: await listen(server),
    begin(spec) {
      ensure(!batch && !unexpected, '模拟上游发现跨阶段请求或额外调用。');
      const expected = new Map();
      for (let lane = 0; lane < spec.lanes; lane++) {
        for (let turn = 0; turn < spec.count / spec.lanes; turn++) {
          const id = keyOf(spec.tag, lane, turn);
          expected.set(id, { lane, turn, session: sessionOf(spec.tag, lane), parts: reply(spec.kind, id, turn > 0) });
        }
      }
      batch = { spec, expected, connections: new Set(), reused: 0, released: false, timedSockets: new Set(),
        timedReused: 0, barrier: [], waves: spec.burst ? Array.from({ length: spec.count / spec.lanes }, () => new Set()) : [] };
    },
    release() {
      ensure(batch?.spec.gated && batch.release && !batch.released, '流式首块确认顺序不正确。');
      batch.released = true;
      batch.release();
    },
    finish() {
      const { spec, expected, connections, reused, released } = batch;
      const checksum = createHash('sha256');
      let comparisons = 0, marks = 0, bytes = 0;
      for (const [id, row] of expected) {
        ensure(row.seen && row.payload && row.safe, '模拟上游的请求数量、鉴权或会话头不匹配。');
        const actual = parse(row.payload);
        const required = wireBody(spec, row.lane, row.turn);
        ensure(isDeepStrictEqual(actual, required), '上游请求体与固定模型、档位、流式或缓存预期不符：' + id);
        comparisons += Number(!!actual.prompt_cache_options?.comparison_response_id);
        marks += Number(!!actual.input[0].content[0].prompt_cache_breakpoint);
        checksum.update(id).update(JSON.stringify(required));
        bytes += row.payload.length;
      }
      ensure(!unexpected && (!spec.gated || released), '有额外调用或未确认 SSE 首块。');
      const result = { requests: expected.size, connections: connections.size, reused, bytes,
        timedReused: batch.timedReused, timedSockets: batch.timedSockets.size,
        comparisons, marks, gated: released, requestDigest: checksum.digest('hex') };
      if (spec.burst) {
        ensure(batch.waves.every(ids => ids.size === spec.lanes), '并发连接对照未达到预设宽度。');
        result.burstWidth = spec.lanes;
        result.keptFromPriorWave = batch.waves.slice(1).map((ids, i) =>
          [...ids].filter(id => batch.waves[i].has(id)).length);
      }
      batch = null;
      return result;
    },
    async shutdown() {
      await closeServer(server);
      ensure(!unexpected && !denied() && !batch, '模拟上游发现意外连接或未完成阶段。');
      return { totalRequests, connections: sockets, unexpected, denied: denied() };
    },
  };
}

async function worker(role) {
  let service;
  process.on('disconnect', () => process.exit(0));
  process.on('message', async ({ seq, task, args }) => {
    try {
      let result;
      if (task === 'init') {
        service = role === 'upstream' ? await upstreamWorker(args) : await legacyWorker(args);
        result = service.port;
      } else result = await service[task](args);
      process.send({ seq, result }, () => { if (task === 'shutdown') process.disconnect(); });
    } catch (err) {
      process.send({ seq, failure: problem(err) });
    }
  });
}

const children = new Set();
const agents = new Set();
let interrupted = false;
function track(child) {
  children.add(child);
  child.on('exit', () => children.delete(child));
  child.on('error', () => {});
  return child;
}
function stopChildren() {
  for (const agent of agents) agent.destroy();
  for (const child of children) if (child.exitCode === null && child.signalCode === null) child.kill();
}
async function waitExit(child) {
  if (child.exitCode !== null || child.signalCode !== null || !child.pid) return;
  let timer;
  await Promise.race([
    once(child, 'exit').catch(() => {}),
    new Promise(resolve => { timer = setTimeout(resolve, 2500); }),
  ]).finally(() => clearTimeout(timer));
  if (child.exitCode === null && child.signalCode === null) child.kill();
}

async function isolatedEnv(profile) {
  const home = path.join(profile, 'home');
  const roaming = path.join(home, 'AppData/Roaming'), local = path.join(home, 'AppData/Local');
  const temp = path.join(profile, 'temp');
  const paths = {
    HOME: home, USERPROFILE: home, APPDATA: roaming, LOCALAPPDATA: local, TEMP: temp, TMP: temp, TMPDIR: temp,
    PHUKET_SWITCH_USER_HOME: home, PHUKET_SWITCH_HOME: path.join(profile, 'data'),
    PHUKET_SWITCH_RESOURCES: path.join(profile, 'resources'),
    CODEX_HOME: path.join(home, '.codex'), CLAUDE_CONFIG_DIR: path.join(home, '.claude'),
    GEMINI_CLI_HOME: home, XDG_CACHE_HOME: path.join(home, '.cache'), XDG_CONFIG_HOME: path.join(home, '.config'),
    XDG_DATA_HOME: path.join(home, '.local/share'), XDG_STATE_HOME: path.join(home, '.local/state'),
  };
  for (const p of new Set([...Object.values(paths), path.join(profile, 'empty-web')])) {
    await mkdir(p, { recursive: true });
  }
  const env = { ...paths, NO_PROXY: '*', NODE_NO_WARNINGS: '1', PHUKET_SWITCH_PORT: '0',
    USERNAME: 'PhuketBench', USER: 'PhuketBench', GIT_CONFIG_NOSYSTEM: '1', TZ: 'UTC' };
  for (const name of ['SystemRoot', 'WINDIR', 'COMSPEC', 'PATHEXT', 'NUMBER_OF_PROCESSORS', 'PROCESSOR_ARCHITECTURE']) {
    if (process.env[name]) env[name] = process.env[name];
  }
  env.PATH = [path.dirname(process.execPath), ...(env.SystemRoot ? [path.join(env.SystemRoot, 'System32'), env.SystemRoot] : [])].join(path.delimiter);
  if (process.platform === 'win32') {
    env.HOMEDRIVE = home.slice(0, 2);
    env.HOMEPATH = home.slice(2);
  }
  return env;
}
async function childService(role, scratch, args) {
  const profile = path.join(scratch, role);
  const env = await isolatedEnv(profile);
  const child = track(fork(self, ['--worker', role], {
    env, cwd: profile, windowsHide: true, execArgv: [], stdio: ['ignore', 'ignore', 'ignore', 'ipc'],
  }));
  let seq = 0;
  const pending = new Map();
  child.on('message', msg => {
    const entry = pending.get(msg.seq);
    if (!entry) return;
    pending.delete(msg.seq);
    clearTimeout(entry.timer);
    if (msg.failure) entry.reject(new BenchError(role + '：' + msg.failure));
    else entry.resolve(msg.result);
  });
  child.on('exit', () => {
    for (const { reject, timer } of pending.values()) {
      clearTimeout(timer);
      reject(new BenchError(role + ' 隔离进程提前退出。'));
    }
    pending.clear();
  });
  function call(task, args) {
    const key = ++seq;
    return new Promise((resolve, reject) => {
      const timer = setTimeout(() => {
        pending.delete(key);
        reject(new BenchError(role + ' 子进程调用超时：' + task));
      }, 12000);
      pending.set(key, { timer, resolve, reject });
      child.send({ seq: key, task, args }, err => {
        if (err && pending.delete(key)) {
          clearTimeout(timer);
          reject(new BenchError(role + ' 子进程通信异常。'));
        }
      });
    });
  }
  const port = await call('init', args);
  return { profile, port, call, child };
}
async function rustService(scratch, source) {
  const profile = path.join(scratch, 'native');
  const env = await isolatedEnv(profile);
  const exe = path.join(profile, process.platform === 'win32' ? 'phuket-switch.exe' : 'phuket-switch');
  const ready = path.join(profile, 'ready.port');
  await copyFile(source, exe);
  const sha256 = await sourceHash(exe);
  const child = track(spawn(exe, ['--profile', profile, '--headless', '--offline-start',
    '--port', '0', '--ready-file', ready, '--quit-after', '180'], {
    env, cwd: profile, windowsHide: true, stdio: ['ignore', 'pipe', 'ignore'],
  }));
  let version = null;
  child.stdout.on('data', b => {
    const match = /Phuket Switch Native ([0-9][0-9A-Za-z.+-]*)/.exec(b.toString('utf8'));
    if (match) version = match[1];
  });
  const deadline = now() + 16000;
  while (now() < deadline) {
    ensure(child.exitCode === null && child.signalCode === null && child.pid, '原生无界面进程启动失败。');
    const port = Number(await readFile(ready, 'utf8').catch(() => ''));
    if (Number.isInteger(port) && port > 0 && port <= 65535) {
      return { profile, port, child, sha256, get version() { return version; } };
    }
    await delay(25);
  }
  throw new BenchError('未收到原生无界面管理端口。');
}
function agent(concurrency = 8) {
  const a = new http.Agent({ keepAlive: true, maxSockets: concurrency, maxFreeSockets: concurrency, scheduling: 'lifo' });
  agents.add(a);
  return a;
}
function dismiss(a) {
  a.destroy();
  agents.delete(a);
}
function request(port, route, pool, options = {}) {
  const { verb = 'GET', data, headers, gate, streaming } = options;
  ensure(Number.isInteger(port) && port > 0 && port <= 65535, '无效的回环服务端口。');
  ensure(!interrupted, '用户终止基准。');
  return new Promise((resolve, reject) => {
    const cfg = {
      hostname: HOST, port, method: verb, path: route, agent: pool,
      headers: {
        ...(data ? { 'content-type': 'application/json', 'content-length': data.length } : {}),
        ...headers,
      },
    };
    const t = now();
    const req = http.request(cfg, res => {
      let first, delta, size = 0, parts = 0, prefix = Buffer.alloc(0);
      const chunks = [];
      res.on('data', chunk => {
        const got = now() - t;
        if (first === undefined) first = got;
        if (streaming && delta === undefined) {
          const segment = prefix.length ? Buffer.concat([prefix, chunk]) : chunk;
          if (segment.includes(firstDelta)) {
            delta = got;
            if (gate) gate();
          } else prefix = segment.subarray(Math.max(0, segment.length - firstDelta.length + 1));
        }
        size += chunk.length;
        parts++;
        if (size > 4 * 1024 * 1024) return req.destroy(new BenchError('回环返回体超出基准上限。'));
        chunks.push(chunk);
      });
      res.on('error', () => reject(new BenchError('本地响应被中断：' + route)));
      res.on('end', () => {
        const elapsed = now() - t;
        const payload = chunks.length === 1 ? chunks[0] : Buffer.concat(chunks, size);
        resolve({ code: res.statusCode, payload, elapsed, first: first ?? elapsed, delta, parts,
          type: res.headers['content-type'] ?? '', reused: req.reusedSocket === true });
      });
    });
    req.on('error', err => reject(err instanceof BenchError ? err : new BenchError('本机请求连接失败：' + route)));
    req.setTimeout(gate ? 3500 : 10000, () => req.destroy(new BenchError(gate ?
      '流式验证超时：终帧发送前未观察到首个文本增量。' : '本机请求超时：' + route)));
    req.end(data);
  });
}
async function api(target, route, method = 'GET', params) {
  const res = await request(target.port, '/api/' + route, target.control, {
    verb: method, data: params == null ? undefined : encode(params),
  });
  ensure(res.code >= 200 && res.code < 300, target.name + ' 管理接口失败：' + route.split('/')[0] + '，HTTP ' + res.code);
  return res.payload.length ? parse(res.payload) : null;
}
async function setLogging(target, log) {
  if (target.config.logRequests === log) return;
  const next = { ...target.config, logRequests: log };
  const status = await api(target, 'proxy/settings', 'PUT', next);
  ensure(status.settings.logRequests === log && status.running, '日志开关未生效。');
  target.config = next;
}
async function configure(name, service, upstream, auth) {
  const target = { ...service, name, control: agent(), load: agent() };
  const health = await api(target, 'health');
  ensure(health.ok === true && health.app === 'phuket-switch' && health.apiVersion === 1, '管理接口健康检查失败。');
  const status = await api(target, 'proxy/status');
  ensure(!status.running && Object.values(status.takeover).every(v => !v)
    && (await api(target, 'providers')).length === 0, '拒绝使用已有配置或运行中的代理。');
  await access(path.join(service.profile, 'data/phuket-switch.db'));
  const port = await freePort();
  target.proxy = port;
  target.config = { host: HOST, port, failoverEnabled: false, autoRetryCount: 0, requestTimeoutMs: 10000,
    logRequests: true, openaiWebSocket: false, mediaBridgeEnabled: true, mediaAllowedRoots: [], videoBridgeMode: 'client' };
  const configured = await api(target, 'proxy/settings', 'PUT', target.config);
  ensure(isDeepStrictEqual(configured.settings, target.config) && !configured.running, name + ' 设置未按预期写入隔离配置。');
  for (let i = 0; i < providerCount; i++) {
    const created = await api(target, 'providers', 'POST', {
      name: '回环基准 ' + (i + 1), appType: 'codex', protocol: 'openai-responses',
      baseUrl: 'http://' + HOST + ':' + upstream.port + '/v1', apiKey: auth,
      model, priority: i + 1, availableModels: [model, 'gpt-6.2-astra', 'gpt-6.1-terra'],
    });
    ensure(typeof created.id === 'string' && !created.apiKey, '供应商创建未通过脱敏检查。');
    if (!i) target.providerId = created.id;
  }
  const active = await api(target, 'providers/' + target.providerId + '/activate', 'POST', { applyToSystem: false });
  ensure(!active.system?.applied && active.provider?.id === target.providerId, '隔离供应商启用失败。');
  const started = await api(target, 'proxy/start', 'POST');
  ensure(started.baseUrl === 'http://' + HOST + ':' + port && started.running && !started.requestCount,
    name + ' 代理未在预定的空闲回环端口启动。');
  target.requests = 0;
  return target;
}

// 每次按并发度启动独立的串行通道；同一通道稳定使用一个上下文，绝不让上轮对照发生竞争。
function prepareRows(target, spec, auth) {
  const direct = target.name === 'direct';
  const streamed = spec.kind === 'sse';
  return Array.from({ length: spec.lanes }, (_, lane) => {
    const session = sessionOf(spec.tag, lane);
    return Array.from({ length: spec.count / spec.lanes }, (_, turn) => {
      const id = keyOf(spec.tag, lane, turn);
      if (spec.control) return { port: target.port, route: '/api/' + spec.kind, options: {} };
      const headers = {
        'session_id': session, 'thread_id': session, 'x-client-request-id': id,
        accept: streamed ? 'text/event-stream' : 'application/json',
        ...(direct ? { authorization: 'Bearer ' + auth } :
          { 'x-codex-turn-metadata': 'not-for-upstream', cookie: 'fixture=local' }),
      };
      return {
        port: target.proxy, route: endpoint, id, cached: turn !== 0,
        options: { verb: 'POST', streaming: streamed, headers,
          data: direct ? encode(wireBody(spec, lane, turn)) : bodies[spec.kind] },
      };
    });
  });
}
async function loadPhase(rows, from, to, pool) {
  const before = performance.eventLoopUtilization();
  const t0 = now();
  await Promise.all(rows.map(async queue => {
    for (let i = from; i < to; i++) {
      const row = queue[i];
      row.result = await request(row.port, row.route, pool, row.options);
    }
  }));
  const elapsed = now() - t0;
  return { elapsed, driverBusyPct: round(100 * performance.eventLoopUtilization(before).utilization, 1) };
}
function verifyReplies(rows, target, spec, auth) {
  for (const lane of rows) for (const row of lane) {
    const result = row.result;
    const msg = target.name + ' ' + spec.kind;
    ensure(result.code === 200, msg + ' HTTP 状态不正确：' + result.code);
    if (spec.kind === 'health') {
      const item = parse(result.payload);
      ensure(item.ok && item.app === 'phuket-switch' && item.apiVersion === 1, msg + ' 健康检查内容不匹配。');
    } else if (spec.kind === 'providers') {
      const items = parse(result.payload);
      ensure(items.length === providerCount && items.every((p, i) => p.name === '回环基准 ' + (i + 1)
        && p.model === model && p.isCurrent === (i === 0) && !p.apiKey) && !result.payload.includes(auth),
        msg + ' 供应商列表、顺序、选中状态或脱敏不符。');
    } else {
      ensure(result.type.startsWith(spec.kind === 'sse' ? 'text/event-stream' : 'application/json'), msg + ' 响应类型错误。');
      const expected = Buffer.concat(reply(spec.kind, row.id, row.cached));
      ensure(result.payload.equals(expected), msg + ' 上游应答或流式字节发生改变。');
      if (spec.kind === 'sse') ensure(Number.isFinite(result.delta) && result.delta <= result.elapsed,
        msg + ' 没有收到完整的首个文本增量。');
    }
  }
}
async function verifyLogs(target, spec, auth) {
  const expected = spec.logging ? spec.count : 0;
  let response;
  for (let i = 0; i < 12; i++) {
    response = await api(target, 'proxy/logs?limit=1000');
    if (response.total >= expected) break;
    await delay(10);
  }
  const rows = response.items;
  ensure(response.total === expected && rows.length === expected, target.name + ' 日志条数不符，实际 ' + response.total + '，预期 ' + expected);
  if (!expected) return { rows: 0 };
  const serialized = JSON.stringify(rows);
  for (const secret of [auth, text.slice(0, 24), 'session_' + spec.tag, 'resp_' + spec.tag, 'not-for-upstream']) {
    ensure(!serialized.includes(secret), '发现不应写入日志的测试内容，已停止。');
  }
  const count = predicate => rows.filter(predicate).length;
  const sum = field => rows.reduce((acc, row) => acc + row[field], 0);
  const wanted = spec.count - spec.lanes;
  const stats = {
    rows: rows.length, conversations: new Set(rows.map(v => v.conversationTag)).size,
    attempts: sum('attempts'), inputTokens: sum('inputTokens'), outputTokens: sum('outputTokens'),
    totalTokens: sum('totalTokens'), cachedTokens: sum('cachedTokens'),
    cacheWriteTokens: rows.reduce((a, v) => a + (v.nativeCache?.writeTokens ?? 0), 0),
    compared: count(v => v.nativeCache?.diagnostic === 'sent'),
    marked: count(v => v.nativeCache?.breakpoint === 'added'),
    cacheHits: count(v => v.nativeCache?.result?.type === 'cache_hit'),
    baseline: count(v => v.nativeCache?.diagnostic === 'baseline'),
  };
  const expectedStats = { rows: spec.count, conversations: spec.lanes, attempts: spec.count, inputTokens: spec.count * 2048,
    outputTokens: spec.count * 24, totalTokens: spec.count * 2072, cachedTokens: wanted * 1536,
    cacheWriteTokens: spec.count * 256, compared: wanted, marked: wanted, cacheHits: wanted, baseline: spec.lanes };
  for (const [key, n] of Object.entries(expectedStats)) {
    ensure(stats[key] === n, target.name + ' ' + key + ' 统计不同，实际 ' + stats[key] + '，预期 ' + n);
  }
  ensure(rows.every(v => v.providerId === target.providerId && v.model === model && v.effectiveModel === model
    && v.statusCode === 200 && v.outcome === 'completed' && v.transport === 'http' && v.upstreamTransport === 'http'
    && v.inference && v.serviceTier === 'priority' && v.actualServiceTier === 'priority' && v.streaming === (spec.kind === 'sse')
    && !v.failoverCount && !v.retryCount && v.attempts === 1 && !v.error && v.cacheHitRatePct === (v.cachedTokens ? 75 : 0)),
    target.name + ' 日志的终态、传输协议、档位或命中率不一致。');
  return stats;
}
async function batch(target, upstream, spec, auth) {
  const direct = target.name === 'direct';
  if (!spec.control && !direct) {
    await setLogging(target, spec.logging);
    await api(target, 'proxy/logs', 'DELETE');
  }
  const rows = prepareRows(target, spec, auth);
  let acknowledgement;
  if (!spec.control) {
    await upstream.call('begin', spec);
    if (spec.gated) rows[0][0].options.gate = () => {
      acknowledgement = upstream.call('release').then(() => true, () => false);
    };
  }
  const warm = spec.warm / spec.lanes;
  const total = spec.count / spec.lanes;
  let measure;
  if (spec.burst) {
    for (let t = 0; t < total; t++) {
      if (t) await delay(50);
      await loadPhase(rows, t, t + 1, target.load);
    }
  } else {
    if (warm) await loadPhase(rows, 0, warm, target.load);
    measure = await loadPhase(rows, warm, total, target.load);
  }
  if (spec.gated) ensure(await acknowledgement, '流式首块门闩没有完成。');
  const wire = spec.control ? null : await upstream.call('finish');
  verifyReplies(rows, target, spec, auth);
  let logs = null;
  if (!direct) {
    if (!spec.control) {
      target.requests += spec.count;
      logs = await verifyLogs(target, spec, auth);
    }
    const status = await api(target, 'proxy/status');
    ensure(status.running && status.requestCount === target.requests, target.name + ' 总请求数与负载不一致。');
  }
  if (wire && !spec.gated) {
    ensure(wire.requests === spec.count && wire.reused > 0 && wire.connections < spec.count,
      target.name + ' 未观察到真实的上游连接复用。');
    ensure(wire.comparisons === spec.count - spec.lanes && wire.marks === wire.comparisons, '缓存参数与上游观测不相符。');
  }
  if (spec.burst) return { upstream: wire, logs };
  const samples = rows.flatMap(lane => lane.slice(warm).map(r => r.result));
  const r = {
    durationMs: round(measure.elapsed), driverBusyPct: measure.driverBusyPct,
    ms: samples.map(v => round(v.elapsed, 5)), firstByteMs: samples.map(v => round(v.first, 5)),
    ...(spec.kind === 'sse' ? { firstTextMs: samples.map(v => round(v.delta, 5)), split: samples.filter(v => v.parts > 1).length } : {}),
    bytes: samples.reduce((n, v) => n + v.payload.length, 0),
    clientReused: samples.filter(v => v.reused).length, upstream: wire, logs,
  };
  if (spec.gated) ensure(samples[0].parts >= 2 && samples[0].delta < samples[0].elapsed, '不能确认首块先于终帧到达。');
  return r;
}

function quantile(values, q) {
  const data = [...values].sort((a, b) => a - b);
  if (q === .5) return (data[Math.floor((data.length - 1) / 2)] + data[Math.floor(data.length / 2)]) / 2;
  return data[Math.ceil(data.length * q) - 1];
}
function aggregate(runs) {
  const samples = runs.flatMap(v => v.ms);
  const firstByte = runs.flatMap(v => v.firstByteMs);
  const firstText = runs.flatMap(v => v.firstTextMs ?? []);
  const sum = f => runs.reduce((n, v) => n + f(v), 0);
  const rps = runs.map(v => v.ms.length * 1000 / v.durationMs);
  const fields = {
    n: samples.length, medianMs: round(quantile(samples, .5)), p95Ms: round(quantile(samples, .95)),
    rps: round(samples.length * 1000 / sum(v => v.durationMs), 1),
    roundRps: rps.map(v => round(v, 1)), medianRoundRps: round(quantile(rps, .5), 1),
    firstByteMedianMs: round(quantile(firstByte, .5)), firstByteP95Ms: round(quantile(firstByte, .95)),
    meanResponseBytes: round(sum(v => v.bytes) / samples.length, 1),
    clientReused: sum(v => v.clientReused), medianDriverBusyPct: round(quantile(runs.map(v => v.driverBusyPct), .5), 1),
  };
  if (firstText.length) Object.assign(fields, {
    firstTextMedianMs: round(quantile(firstText, .5)), firstTextP95Ms: round(quantile(firstText, .95)),
    multiChunkResponses: sum(v => v.split),
  });
  if (runs[0].upstream) Object.assign(fields, {
    timedUpstreamReused: sum(v => v.upstream.timedReused),
    timedUpstreamNew: samples.length - sum(v => v.upstream.timedReused),
    timedUpstreamReusePct: round(100 * sum(v => v.upstream.timedReused) / samples.length, 1),
    includingWarmup: {
      requests: sum(v => v.upstream.requests), upstreamReused: sum(v => v.upstream.reused),
      upstreamNew: sum(v => v.upstream.requests - v.upstream.reused),
      maxDistinctConnectionsPerRound: Math.max(...runs.map(v => v.upstream.connections)),
      logs: sum(v => v.logs?.rows ?? 0), comparisons: sum(v => v.upstream.comparisons),
      breakpoints: sum(v => v.upstream.marks), cachedTokens: sum(v => v.logs?.cachedTokens ?? 0),
    },
  });
  return fields;
}
function summarize(groups) {
  return groups.map(g => {
    const results = Object.fromEntries(Object.entries(g.runs).map(([name, rows]) => [name, aggregate(rows)]));
    const { legacy: a, native: b } = results;
    return { kind: g.kind, concurrency: g.lanes, logging: g.logging, ...results, comparison: {
      throughputRatio: round(b.rps / a.rps), medianLatencyReductionPct: round((1 - b.medianMs / a.medianMs) * 100, 1),
      p95ReductionPct: round((1 - b.p95Ms / a.p95Ms) * 100, 1),
      fasterRounds: b.roundRps.filter((v, i) => v > a.roundRps[i]).length,
    } };
  });
}

function diagnostics(rows, sqlite, burst) {
  const controls = rows.filter(g => g.logging === true).map(g => {
    const off = rows.find(other => other.kind === g.kind && other.concurrency === g.concurrency && other.logging === false);
    return { kind: g.kind, concurrency: g.concurrency,
      legacyNormalVsDefaultRps: round(g.legacyNormal.rps / g.legacy.rps),
      nativeVsLegacyNormalRps: round(g.native.rps / g.legacyNormal.rps),
      nativeLogOffVsOnRps: round(off.native.rps / g.native.rps),
      legacyLogOffVsOnRps: round(off.legacy.rps / g.legacy.rps),
      nativeLogOnMinusOffMedianMs: round(g.native.medianMs - off.native.medianMs),
      legacyLogOnMinusOffMedianMs: round(g.legacy.medianMs - off.legacy.medianMs),
    };
  });
  const kept = burst.native.upstream.keptFromPriorWave;
  return {
    controls,
    sqlite: sqlite.legacy.synchronous === 2
      ? '1.x 主组实测为 FULL（2），对照组为 NORMAL（1）。新版原生端仅写请求日志时使用 NORMAL，配置写入使用 FULL。对比日志开销时参考 legacyNormal，不把全部差异归因于 Rust。'
      : '两个旧版进程的同步设置见 sqlite，差异不代表单个函数的耗时。',
    logging: '开关日志也会改变部分缓存摘要计算。建议对写日志的锁等待、事务提交和摘要计算分开采样，不直接将两组差值视为磁盘耗时。',
    sockets: kept.every(n => n < burst.native.upstream.burstWidth)
      ? '本次突发复用未覆盖全部并发连接。建议对照专用网络连接池每主机空闲上限与并发宽度，调整后重复此实验。'
      : '当前突发测试未稳定复现同一上限，优先核查每轮连接统计。',
  };
}

function options() {
  const { values } = parseArgs({ options: {
    native: { type: 'string' }, quick: { type: 'boolean' }, help: { type: 'boolean', short: 'h' },
    count: { type: 'string' }, warmup: { type: 'string' }, rounds: { type: 'string' },
  } });
  if (values.help) {
    console.log('用法：node native/bench/proxy.mjs [--native 原生程序路径] [--quick] [--rounds 6] [--count 256] [--warmup 32]\n' +
      '每一轮请求总数和热身数均为 8 的倍数；完整匿名报告输出到 .desktop/native/bench-proxy。');
    return;
  }
  const count = Number(values.count ?? (values.quick ? 24 : 256));
  const warmup = Number(values.warmup ?? (values.quick ? 8 : 32));
  const rounds = Number(values.rounds ?? (values.quick ? 2 : 6));
  ensure(Number.isInteger(rounds) && rounds >= 2 && rounds <= 12, '轮数须为 2～12。');
  ensure([count, warmup].every(n => Number.isInteger(n) && n > 0 && n % 8 === 0)
    && count + warmup <= 1000, '热身和计时请求数应为正的 8 的倍数，每轮合计不超过 1000。');
  const binary = process.platform === 'win32' ? 'phuket-switch.exe' : 'phuket-switch';
  return { source: path.resolve(values.native ?? path.join(root, '.desktop/native/target/release', binary)), rounds, count, warmup };
}
function method(opt) {
  return {
    topology: '五个独立进程：Node 负载驱动、Node 回环模拟上游、1.5.13 Node 服务、Rust 无界面服务、旧端 SQLite NORMAL 对照服务。仅 127.0.0.1，未运行 Electron。',
    isolation: '临时空目录，环境变量白名单，禁用客户端配置写入、启动诊断、自动更新、目录刷新及应用代理。Rust 显式 --offline-start --headless --profile --port 0 --quit-after 180。',
    order: '每个场景每轮交替先后，两个版本不同时压测。每次独立清空测试日志和缓存基线，热身与计时使用相同并发通道和连接池。',
    sampling: '闭环 HTTP/1.1 长连接，通道内串行，计时从发起 HTTP 请求至完整响应体结束。首文本为收到首个 SSE 文本增量。准备、断言、查日志、建进程不计时。',
    statistics: '合并全部计时请求取中位数和最近秩 P95；吞吐量=计时请求总数/各轮实测耗时总和。另列每轮吞吐，便于观察抖动。',
    workload: { rounds: opt.rounds, timedPerRound: opt.count, warmupPerRound: opt.warmup, concurrency: [1, 8], providers: providerCount,
      model, tier: 'priority', jsonBytes: bodies.json.length, sseBytes: bodies.sse.length,
      jsonPayloadSha256: digest(bodies.json), ssePayloadSha256: digest(bodies.sse),
      description: '固定文本和模型，一条客户端通道对应一个会话。上游严格验证模型、完整正文、档位、头字段、对照编号和断点。同轮两端请求摘要一致。' },
    controls: '主组开启日志，保留各版本默认策略：1.x 默认 FULL；新版原生端配置写入 FULL，仅请求日志写入 NORMAL。额外对照：关闭日志；独立 1.x 进程 legacyNormal 将自身临时库连接设为 NORMAL；direct 直达模拟上游。各组不混算。',
    connectionProbe: '单独验证 4 波，每波 8 个请求全到齐后上游一起返回，间隔 50 ms。按每主机 8 条空闲连接的目标，逐波统计沿用前一波的实际 TCP 套接字数量，不预设复用结果。该过程不计时。',
    stream: '额外门闩测试在收到首块后才允许上游发终帧；正式测速三段发送，用 setImmediate 分隔，不注入固定睡眠。按字节检查 JSON 与 SSE。',
    verification: '各轮同时验证热身及计时阶段。每个通道首请求是基线，后续请求携带上次响应编号、显式断点。用量为合成值，不能代表真实缓存命中、计费或模型速度。连接复用按上游实际 TCP 套接字计数。',
    scope: '不包括公网、TLS、真实推理、桌面交互和启动速度。并发场景包含负载进程与本地模拟上游的开销。',
  };
}

async function main() {
  const opt = options();
  if (!opt) return;
  const started = new Date();
  const packageVersion = parse(await readFile(path.join(root, 'package.json'))).version;
  ensure(packageVersion === '1.5.13', '旧版源码包版本不为 1.5.13，拒绝混用版本。');
  const artifacts = ['app.js', 'db.js', 'proxyServer.js', 'proxyRouting.js', 'cacheMonitor.js', 'streamMetrics.js', 'upstreamTransport.js'];
  const legacyDigests = {};
  for (const name of artifacts) legacyDigests[name] = await sourceHash(path.join(root, 'dist/server', name));
  ensure((await stat(opt.source)).isFile(), '未找到原生程序，请用 --native 指定可执行文件。');
  await mkdir(work, { recursive: true });
  ensure(!(await lstat(work)).isSymbolicLink(), '基准输出目录不能是链接。');
  const scratch = await mkdtemp(path.join(work, 'run-'));
  const auth = randomBytes(24).toString('hex');
  const name = 'proxy-' + started.toISOString().replace(/[:.]/g, '-') + '-' + process.pid + '.json';
  const file = path.join(work, name);
  const shutdown = () => { interrupted = true; stopChildren(); };
  process.once('SIGINT', shutdown);
  process.once('SIGTERM', shutdown);
  let report;
  try {
    const mock = await childService('upstream', scratch, { auth });
    const old = await childService('legacy', scratch, { port: mock.port });
    const normal = await childService('legacyNormal', scratch, { port: mock.port, sqliteNormal: true });
    const sqlite = { legacy: await old.call('database'), legacyNormal: await normal.call('database'),
      nativeSource: '新版原生端的 SQLite 目标策略：WAL，默认 synchronous=FULL（含配置写入），仅写请求日志时使用 NORMAL。基准不改写或跨进程读取原生端的同步设置，实际行为以被测二进制为准。' };
    const rust = await rustService(scratch, opt.source);
    const expires = now() + 166000;
    const legacy = await configure('legacy', old, mock, auth);
    const native = await configure('native', rust, mock, auth);
    const legacyNormal = await configure('legacyNormal', normal, mock, auth);
    const direct = { name: 'direct', proxy: mock.port, load: agent() };
    ensure(new Set([mock.port, old.port, rust.port, normal.port, legacy.proxy, native.proxy, legacyNormal.proxy]).size === 7,
      '隔离端口发生冲突。');
    const prove = {};
    const gate = { tag: 'gate', kind: 'sse', logging: true, gated: true, count: 1, warm: 0, lanes: 1 };
    for (const target of [legacy, native]) {
      prove[target.name] = await batch(target, mock, gate, auth);
    }
    const burst = {};
    for (const target of [legacy, native]) {
      burst[target.name] = await batch(target, mock, { tag: 'burst', kind: 'json', logging: true,
        burst: true, count: 32, warm: 8, lanes: 8 }, auth);
    }
    ensure(isDeepStrictEqual(burst.legacy.logs, burst.native.logs), '并发连接验证时日志统计不一致。');
    const groups = [];
    for (const lanes of [1, 8]) {
      for (const [kind, logging] of [['health', null], ['providers', null], ['json', true], ['sse', true], ['json', false], ['sse', false]]) {
        const control = logging === null;
        const runs = { legacy: [], native: [], ...(logging ? { direct: [], legacyNormal: [] } : {}) };
        groups.push({ kind, lanes, logging, control, runs });
      }
    }
    let mockExpected = 2 + 2 * 32;
    for (let i = 0; i < opt.rounds; i++) {
      const order = i % 2 ? [...groups].reverse() : groups;
      for (const g of order) {
        const { kind, lanes, logging, control, runs } = g;
        const spec = { kind, logging, control, lanes, warm: opt.warmup, count: opt.count + opt.warmup,
          tag: 'b' + String(groups.indexOf(g)).padStart(2, '0') + 'r' + String(i).padStart(2, '0') };
        const targets = (i + groups.indexOf(g)) % 2 === 0 ? [legacy, native] : [native, legacy];
        if (logging) targets.push(legacyNormal, direct);
        for (const target of targets) {
          ensure(now() < expires, '所选样本数超过 180 秒原生时限，请减少 --count 或 --rounds。');
          const result = await batch(target, mock, spec, auth);
          runs[target.name].push(result);
          if (!control) mockExpected += spec.count;
        }
        ensure(isDeepStrictEqual(runs.legacy[i].logs, runs.native[i].logs), '两个版本的日志归口不一致。');
        if (logging) ensure(isDeepStrictEqual(runs.legacy[i].logs, runs.legacyNormal[i].logs), '数据库对照组的日志统计不一致。');
        if (!control) {
          ensure(targets.every(target => runs[target.name][i].upstream.requestDigest === runs.legacy[i].upstream.requestDigest),
            '同一阶段的上游转发内容不一致。');
        }
      }
      console.error('已完成第 ' + (i + 1) + ' / ' + opt.rounds + ' 轮。');
    }
    for (const target of [legacy, native, legacyNormal]) {
      dismiss(target.load);
      const stopped = await api(target, 'proxy/stop', 'POST');
      ensure(!stopped.running && stopped.requestCount === target.requests, '关停前后代理请求计数不一致。');
      dismiss(target.control);
    }
    dismiss(direct.load);
    await Promise.all([old.call('shutdown'), normal.call('shutdown')]);
    const observed = await mock.call('shutdown');
    ensure(observed.totalRequests === mockExpected && native.requests === legacy.requests, '全量请求计数不一致。');
    // 关闭的只是本轮副本；没有系统级按名称终止操作，也不等待 180 秒自动退出。
    rust.child.kill();
    await Promise.all([waitExit(rust.child), waitExit(mock.child), waitExit(old.child), waitExit(normal.child)]);
    const summary = summarize(groups);
    report = {
      schema: 1, startedAt: started.toISOString(), endedAt: new Date().toISOString(),
      wallSeconds: round((Date.now() - started.getTime()) / 1000, 2),
      versions: { legacy: packageVersion, distFileSha256: legacyDigests, native: rust.version, nativeSha256: rust.sha256,
        platform: process.platform, release: os.release(), arch: process.arch, node: process.version, parallelism: os.availableParallelism() },
      method: method(opt), sqlite, checks: { passed: true, proxyRequestsPerVersion: legacy.requests,
        sqliteControlRequests: legacyNormal.requests, observed, burst,
        matchedLogicalPayloads: true, matchedLogsAndUsage: true, sseGate: prove },
      summary, diagnostics: diagnostics(summary, sqlite, burst), groups,
    };
    ensure(!JSON.stringify(report).includes(auth), '报告脱敏验证失败。');
  } finally {
    process.removeListener('SIGINT', shutdown);
    process.removeListener('SIGTERM', shutdown);
    const running = [...children];
    stopChildren();
    await Promise.all(running.map(waitExit));
    if (path.dirname(scratch) === work && /^run-[a-z0-9]+$/i.test(path.basename(scratch)) &&
        !(await lstat(scratch)).isSymbolicLink()) {
      await rm(scratch, { recursive: true, force: true, maxRetries: 10, retryDelay: 150 });
    }
  }
  await writeFile(file, JSON.stringify(report, null, 2) + '\n', { flag: 'wx' });
  const summary = report.summary.map(row => ({
    kind: row.kind, concurrency: row.concurrency, logging: row.logging,
    ...Object.fromEntries(['legacy', 'native', 'legacyNormal', 'direct'].filter(k => row[k]).map(k => {
      const { medianMs, p95Ms, rps, firstTextMedianMs } = row[k];
      return [k, { medianMs, p95Ms, rps, firstTextMedianMs }];
    })),
    ...row.comparison,
  }));
  console.log(JSON.stringify({ ok: true, report: path.relative(root, file), wallSeconds: report.wallSeconds,
    node: process.version, native: report.versions.native, requestsPerVersion: report.checks.proxyRequestsPerVersion, summary }));
}

if (process.send && process.argv[2] === '--worker') {
  await worker(process.argv[3]);
} else {
  main().catch(error => {
    console.error(JSON.stringify({ ok: false, error: problem(error) }));
    process.exitCode = 1;
  });
}
