// 只由桌面主进程构造。渲染层没有地址、请求头、产品、查询码生成或通用请求接口。
import { createHash, randomBytes } from 'node:crypto';
import { isRecord } from './common.js';
import type { FeedbackPreview } from './feedback.js';
import { check, fields, FeedbackError, FeedbackStore, type Encryption } from './feedbackStore.js';

const origin = 'https://codex-studio-feedback.infinitenacre257.chatgpt.site';
const endpoints = { submit: '/api/feedback', status: '/api/status', result: '/api/result' } as const;
const statuses = ['received', 'reviewing', 'working', 'resolved', 'open', 'closed'] as const;
const issue = /^https:\/\/github\.com\/qazplm1208-tech\/phuket-switch\/issues\/[1-9]\d{0,9}$/;
const idPattern = /^CS-[A-Za-z0-9_-]{16}$/;
const lifetime = 15 * 60_000;
const retention = 90 * 24 * 60 * 60_000;
const expiry = '预览已过期或发生变化，请重新生成脱敏预览后确认。';
const uncertain = '未收到有效的服务确认，请先凭原查询码查询进度，不要重复提交。';

export type FeedbackFetch = (url: string, init: RequestInit) => Promise<Response>;
type Receipt = {
  ok: true; product: 'switch'; id: string; status: typeof statuses[number];
  message: string; updatedAt: number; issueUrl?: string;
};
type Entry = { code: string; digest: string; sourceDigest?: string; createdAt: number; id?: string };
export type Delivery = {
  code: string; state: 'sent' | 'pending' | 'not_found'; receipt?: Receipt; notice?: string; retryable?: boolean;
};
type Review = { ticket: string; expiresAt: number; digest: string; sourceDigest: string; letter: FeedbackPreview };

function validCode(value: unknown): value is string {
  if (typeof value !== 'string' || !/^FB1-[A-Za-z0-9_-]{43}$/.test(value)) return false;
  const bytes = Buffer.from(value.slice(4), 'base64url');
  return bytes.length === 32 && bytes.toString('base64url') === value.slice(4) && !bytes.every(b => b === bytes[0]);
}
function id(value: unknown): value is string {
  return typeof value === 'string' && idPattern.test(value);
}
function decodeEntries(value: unknown): Entry[] {
  fields(value, ['version', 'product', 'entries']);
  check(value.version === 2 && value.product === 'switch' && Array.isArray(value.entries) && value.entries.length <= 1024,
    '凭条格式不正确。');
  const codes = new Set<string>(), digests = new Set<string>();
  for (const item of value.entries) {
    fields(item, ['code', 'digest', 'sourceDigest', 'createdAt', 'id']);
    check(validCode(item.code) && !codes.has(item.code) && typeof item.digest === 'string' &&
      /^[a-f0-9]{64}$/.test(item.digest) && !digests.has(item.digest) &&
      (item.sourceDigest === undefined || typeof item.sourceDigest === 'string' && /^[a-f0-9]{64}$/.test(item.sourceDigest)) &&
      typeof item.createdAt === 'number' &&
      Number.isSafeInteger(item.createdAt) && item.createdAt > 0 && (item.id === undefined || id(item.id)), '凭条内容不正确。');
    codes.add(item.code); digests.add(item.digest);
  }
  return value.entries;
}

function parseReceipt(value: unknown): Receipt | undefined {
  if (!isRecord(value) || value.ok !== true || value.product !== 'switch' || !id(value.id) ||
      !statuses.includes(value.status) || typeof value.message !== 'string' || Array.from(value.message).length > 500 ||
      /[\x00-\x08\x0b-\x1f\x7f-\x9f\u202a-\u202e\u2066-\u2069]|\p{Cs}|FB1-[\w-]{24,}/iu.test(value.message) ||
      !Number.isSafeInteger(value.updatedAt) || value.updatedAt <= 0 || value.updatedAt > 8_640_000_000_000_000 ||
      (value.issueUrl !== undefined && (typeof value.issueUrl !== 'string' || !issue.test(value.issueUrl)))) return;
  const { id: number, status, message, updatedAt, issueUrl } = value;
  return { ok: true, product: 'switch', id: number, status, message, updatedAt, ...(issueUrl ? { issueUrl } : {}) };
}

// 不信任 Content-Length。按解压后的实际字节数限流，且不把解析错误或服务错误原文返回给界面。
async function boundedJson(response: Response): Promise<unknown> {
  if (!response.body || !/^application\/json(?:\s*;|$)/i.test(response.headers.get('content-type') ?? '') ||
      Number(response.headers.get('content-length')) > 8192) {
    await response.body?.cancel();
    return;
  }
  const bytes = new Uint8Array(8192), reader = response.body.getReader();
  let size = 0;
  try {
    for (;;) {
      const { done, value } = await reader.read();
      if (done) break;
      if (size + value.length > bytes.length) { await reader.cancel(); return; }
      bytes.set(value, size); size += value.length;
    }
  } finally { reader.releaseLock(); }
  return JSON.parse(new TextDecoder('utf-8', { fatal: true }).decode(bytes.subarray(0, size)));
}

function failure(status: number) {
  switch (status) {
    case 400: case 415: return '服务未接受请求格式，请检查内容。';
    case 403: return '服务暂不接受本次操作。';
    case 404: return '未查到对应的 Phuket Switch 反馈，可能尚未送达或已过期。';
    case 409: return '查询码对应的内容不同，请核对原反馈。';
    case 413: return '反馈内容过长，请精简后重新预览。';
    case 422: return '反馈可能含私密信息或缺少有效描述，请修改后重新预览。';
    case 429: return '操作过于频繁，请稍后手动查询。';
    case 503: return '反馈服务暂不可用。';
    default: return '未收到有效的 Phuket Switch 回执。';
  }
}

async function post(send: FeedbackFetch, action: keyof typeof endpoints, payload: object) {
  const url = origin + endpoints[action];
  const body = JSON.stringify({ ...payload, product: 'switch' });
  check(Buffer.byteLength(body) <= 24576, '反馈内容过长，未发送。');
  try {
    const response = await send(url, {
      method: 'POST', credentials: 'omit', redirect: 'error', cache: 'no-store', referrerPolicy: 'no-referrer',
      signal: AbortSignal.timeout(15_000),
      headers: { 'Content-Type': 'application/json; charset=utf-8', Accept: 'application/json',
        'X-Studio-Action': '1', 'Cache-Control': 'no-cache, no-store' },
      body,
    });
    if (response.redirected || response.url && response.url !== url) {
      await response.body?.cancel();
      return { status: 0 };
    }
    if (response.status === 200 || action === 'submit' && response.status === 201) {
      return { status: response.status, receipt: parseReceipt(await boundedJson(response)) };
    }
    if (action === 'status' && response.status === 404) {
      const doc = await boundedJson(response);
      if (isRecord(doc) && doc.ok === false && typeof doc.error === 'string' &&
          (doc.product === undefined || doc.product === 'switch')) return { status: 404 };
      return { status: 0 };
    }
    await response.body?.cancel();
    return { status: response.status };
  } catch { return { status: 0 }; }
}

export class FeedbackDelivery {
  private readonly vault: FeedbackStore<Entry[]>;
  private review?: Review;
  private timer?: NodeJS.Timeout;
  private verified?: { code: string; id: string };
  private checkedMissing?: string;

  constructor(encryption: Encryption, private readonly send?: FeedbackFetch) {
    this.vault = new FeedbackStore(encryption, '凭条', decodeEntries);
  }

  discard(ticket?: string) {
    if (ticket !== undefined && this.review?.ticket !== ticket) return;
    clearTimeout(this.timer);
    this.review = undefined;
  }

  prepare(letter: FeedbackPreview, text: string): FeedbackPreview & { ticket?: string; expiresAt?: number } {
    this.discard();
    if (!this.send) return letter;
    const ticket = randomBytes(24).toString('base64url'), expiresAt = Date.now() + lifetime;
    const hash = (body: string) => createHash('sha256').update(JSON.stringify(['switch', letter.kind, letter.title, body])).digest('hex');
    this.review = { ticket, expiresAt, digest: hash(letter.body), sourceDigest: hash(text), letter };
    this.timer = setTimeout(() => this.discard(ticket), lifetime);
    this.timer.unref();
    return { ...letter, ticket, expiresAt };
  }

  private async entries() {
    const { bytes, value } = await this.vault.read();
    const entries = (value ?? []).filter(item => item.createdAt > Date.now() - retention);
    return { bytes, entries };
  }

  async list() {
    const { entries } = await this.entries();
    return entries.map(({ code, createdAt, id }) => ({ code, createdAt, ...(id ? { id } : {}) }));
  }

  private async markReceived(code: string, receipt: Receipt): Promise<Delivery> {
    this.verified = { code, id: receipt.id };
    this.checkedMissing = undefined;
    const delivery: Delivery = { state: 'sent', code, receipt };
    // 手填查询码不自动加入本机凭条。远端已确认而本机更新失败时，仍如实展示回执。
    try {
      const { bytes, entries } = await this.entries();
      const existing = entries.find(item => item.code === code);
      if (existing && existing.id && existing.id !== receipt.id) {
        this.verified = undefined;
        return { state: 'pending', code, notice: '反馈编号与原凭条不一致，请核对查询码。' };
      }
      if (existing && !existing.id) {
        existing.id = receipt.id;
        await this.vault.write({ version: 2, product: 'switch', entries }, bytes);
      }
    } catch { delivery.notice = '已收到回执，但本机凭条未能更新，请保管好查询码。'; }
    return delivery;
  }

  async submit(input: unknown): Promise<Delivery> {
    fields(input, ['ticket', 'accept']);
    check(input.accept === true, '请先明确确认提交。');
    const review = this.review;
    check(review && input.ticket === review.ticket && Date.now() < review.expiresAt, expiry);
    check(this.send, '未启用反馈提交，仍可复制或导出。');
    const { bytes, entries } = await this.entries();
    let entry = entries.find(item => item.digest === review.digest);
    if (entry?.id) return { state: 'sent', code: entry.code, notice: '相同内容已有回执，未重复提交。请用原码查询进度。' };
    if (entry && entry.code !== this.checkedMissing) return { state: 'pending', code: entry.code, notice: uncertain };
    if (!entry) {
      // 重新采样时延迟、缓存等数值可能变化。相同问题尚未核实时不能因此换码另发。
      const prior = entries.find(e => (e.sourceDigest ?? e.digest) === review.sourceDigest);
      if (prior && !prior.id && prior.code !== this.checkedMissing) {
        return { state: 'pending', code: prior.code, notice: '同一问题先前的诊断快照尚未确认送达。本次未另发，请先查询原码。' };
      }
      check(entries.length < 1024, '本机凭条已满，未发送。请保留本机草稿。');
      const code = 'FB1-' + randomBytes(32).toString('base64url');
      check(validCode(code), '未能生成有效查询码，未发送。');
      entry = { code, digest: review.digest, sourceDigest: review.sourceDigest, createdAt: Date.now() };
      entries.unshift(entry);
      // 加密落盘并读回验证后才可发出。凭条不保存标题、正文、诊断及服务端文字。
      await this.vault.write({ version: 2, product: 'switch', entries }, bytes);
    }
    check(this.review === review && Date.now() < review.expiresAt, expiry);
    this.checkedMissing = undefined;
    this.verified = undefined;
    const { code } = entry, { kind, title, body } = review.letter;
    const reply = await post(this.send, 'submit', { code, kind, title, body, accept: true });
    if (!reply.receipt) return { state: 'pending', code, notice: failure(reply.status) + ' 请先用原码查询进度。' };
    this.discard();
    return this.markReceived(code, reply.receipt);
  }

  async progress(action: 'status' | 'result', input: unknown): Promise<Delivery> {
    fields(input, action === 'status' ? ['code'] : ['code', 'result', 'accept']);
    const { code, result } = input;
    check(validCode(code), '请填写完整、有效的 FB1 查询码。');
    check(this.send, '暂未启用反馈服务。');
    const prior = this.verified;
    if (action === 'result') {
      check(prior?.code === code, '请先查询这条反馈的最新进度。');
      check(input.accept === true && (result === 'resolved' || result === 'open'), '请确认要更新的处理结果。');
    }
    this.verified = undefined;
    this.checkedMissing = undefined;
    const reply = await post(this.send, action, action === 'status' ? { code } : { code, result, accept: true });
    if (action === 'status' && reply.status === 404) {
      const entries = await this.entries().catch(() => undefined);
      const entry = entries?.entries.find(item => item.code === code && !item.id);
      if (entry) this.checkedMissing = code;
      if (entry && this.review?.sourceDigest === (entry.sourceDigest ?? entry.digest) && this.review.digest !== entry.digest) {
        this.discard();
        return { code, state: 'not_found', notice: '原码尚无记录，当前诊断与原文不同。请重新预览，若确认提交变更后的内容，将作为新反馈处理。' };
      }
      return { code, state: 'not_found', retryable: !!entry && this.review?.digest === entry.digest, notice: failure(404) };
    }
    if (!reply.receipt) throw new FeedbackError(failure(reply.status) + ' 请稍后手动查询进度。');
    check(!prior || prior.code !== code || prior.id === reply.receipt.id, '反馈编号不一致，请重新查询。');
    if (action === 'result') check(reply.receipt.status === result, '处理结果未确认，请重新查询。');
    return this.markReceived(code, reply.receipt);
  }
}
