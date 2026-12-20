import http from 'node:http';
import https from 'node:https';
import type { Socket } from 'node:net';
import type { Duplex } from 'node:stream';
import { createHash } from 'node:crypto';
import type { NetworkMeasurement, NetworkStage } from '../shared/types.js';

// 只保留计时与枚举，绝不把请求、凭据、响应头或异常原文塞进诊断结果。
export class ProbeClock {
  readonly started = performance.now();
  private mark = this.started;
  phase: NetworkStage = 'connect';
  readonly data: NetworkMeasurement = {
    ok: false, statusCode: null, latencyMs: null, dnsMs: null, connectMs: null, tunnelMs: null,
    tlsMs: null, waitMs: null, reused: false, failedAt: null, error: null,
  };
  next(phase: NetworkStage) {
    const end = performance.now();
    const duration = Math.max(0, Math.round(end - this.mark));
    if (this.phase === 'dns') this.data.dnsMs = duration;
    if (this.phase === 'connect') this.data.connectMs = duration;
    if (this.phase === 'tunnel') this.data.tunnelMs = duration;
    if (this.phase === 'tls') this.data.tlsMs = duration;
    if (this.phase === 'response') this.data.waitMs = duration;
    this.phase = phase;
    this.mark = end;
  }
  response(status: number) {
    this.next('read');
    this.data.statusCode = status;
    this.data.latencyMs = Math.round(performance.now() - this.started);
  }
}

export const openRoute = Symbol('openRoute');
export type RouteRequest = http.RequestOptions & { [openRoute]: () => Promise<Socket> };

export function routeKey(origin: URL, proxy?: URL | null, grant?: string, pinned?: URL, publicOnly = false) {
  return createHash('sha256').update(JSON.stringify([
    origin.origin, proxy?.href, grant, pinned?.origin, publicOnly,
  ])).digest('hex');
}

// 每个路由使用独立的 Node Agent。异步建隧道时使用当前请求的取消信号，不能捕获首个请求。
function createAgent(secure: boolean) {
  const options = { keepAlive: true, keepAliveMsecs: 1000, maxFreeSockets: 4, maxSockets: 32, timeout: 30_000 };
  const agent: http.Agent = secure ? new https.Agent(options) : new http.Agent(options);
  agent.createConnection = (request, callback) => {
    const open = (request as RouteRequest)[openRoute];
    const done = callback as (err: Error | null, socket?: Duplex) => void;
    void open().then(socket => done(null, socket), error => done(error as Error));
    return undefined;
  };
  return agent;
}

function retire(agent: http.Agent) {
  // 淘汰时只关闭空闲连接，已送出的长推理仍由调用者的空闲超时和取消信号控制。
  for (const sockets of Object.values(agent.freeSockets)) {
    for (const socket of sockets ?? []) socket.destroy();
  }
  agent.maxFreeSockets = 0;
}

export class RoutePool {
  private readonly agents = new Map<string, http.Agent>();
  private closed = false;
  get(key: string, secure: boolean) {
    if (this.closed) throw new Error('连接池已关闭。');
    let agent = this.agents.get(key);
    if (agent) this.agents.delete(key);
    else {
      agent = createAgent(secure);
      if (this.agents.size >= 32) {
        const oldest = this.agents.keys().next().value!;
        retire(this.agents.get(oldest)!);
        this.agents.delete(oldest);
      }
    }
    this.agents.set(key, agent);
    return agent;
  }
  // 线路过期时不销毁正在推理的连接。新请求使用新的连接池。
  drain() {
    this.closed = true;
    for (const agent of this.agents.values()) retire(agent);
    this.agents.clear();
  }
  close() {
    this.closed = true;
    for (const agent of this.agents.values()) agent.destroy();
    this.agents.clear();
  }
}
