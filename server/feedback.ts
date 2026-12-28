import fs from 'node:fs';
import path from 'node:path';
import { isIPv6 } from 'node:net';
import { FeedbackError, check, fields, FeedbackStore, type Encryption } from './feedbackStore.js';
import { FeedbackDelivery, type Delivery, type FeedbackFetch } from './feedbackDelivery.js';
import { DatabaseSync } from 'node:sqlite';
import { getDataDir, isRecord } from './common.js';
import { checkUnlinkedPath } from './configFiles.js';

const categories = {
  config: '配置与切换', network: '网络与代理',
  bug: '问题报告', usage: '用量与计费', performance: '性能与卡顿',
  interface: '更新与安装', feature: '功能建议', other: '其他',
} as const;
const updateStates = {
  idle: '尚未检查', checking: '检查中', 'not-available': '未发现新版', available: '有可用更新',
  downloading: '下载中', downloaded: '已下载', error: '更新异常', retry: '等待重试',
} as const;
const optionNames = ['environment', 'requests', 'cache', 'update'] as const;
type Options = Partial<Record<typeof optionNames[number], boolean>>;
export type FeedbackDraft = { kind: keyof typeof categories; body: string };
export type FeedbackPreview = FeedbackDraft & { title: string; markdown: string };
type Sample = { ok?: number | null; latency?: number | null; first?: number | null; input?: number | null; cached?: number | null };
interface Snapshot {
  version?: string; platform?: string; arch?: string; electron?: string;
  recent?: readonly Sample[]; updateStatus?: unknown;
}

function normalized(text: string) {
  return text.replace(/\\\//g, '/').replace(/[\u00ad\u200b-\u200d\u2060\ufeff]/g, '').trim();
}

function parseDraft(value: unknown, preview = false): FeedbackDraft {
  fields(value, preview ? ['kind', 'body', 'diagnostics'] : ['kind', 'body']);
  const kind = value.kind === undefined ? 'other' : value.kind;
  check(typeof kind === 'string' && Object.hasOwn(categories, kind), '请选择有效的反馈分类。');
  check(typeof value.body === 'string' && value.body.trim(), '请先写一句话描述问题或建议。');
  check(value.body.length <= 8000, '反馈内容不能超过 4000 字。');
  const body = value.body.replace(/\r\n?|\u2028|\u2029/g, '\n');
  check(Array.from(body).length <= 4000, '反馈内容不能超过 4000 字。');
  check(!/[\x00-\x08\x0b-\x1f\x7f-\x9f\u200e\u200f\u202a-\u202e\u2066-\u2069]|\p{Cs}/u.test(body),
    '请移除反馈中的控制字符或无效字符。');
  const plain = normalized(body);
  check(plain, '请先写一句话描述问题或建议。');
  check(!/-----\s*BEGIN |PRIVATE KEY-----|data\s*:\s*(?:image|audio|video|application|text)\s*\/|;\s*base64\s*,|iVBORw0KGgo|\/9j\/4[A-Za-z0-9+/]{8}|R0lGOD[dl]h/i.test(plain),
    '请移除私钥、内嵌媒体或附件，只保留文字描述。');
  return { kind: kind as FeedbackDraft['kind'], body };
}

// 沿用交接代码的路径边界：成对引号内允许空格，未加引号时保留文件名后面的故障描述。
function maskPaths(input: string) {
  const head = /(?<![a-z0-9_])(?:(GET|POST|PUT|PATCH|DELETE|HEAD|OPTIONS|CONNECT|TRACE)[ \t]+\/|file:\/\/|(?:\\\\\?\\)?[a-z]:[\\/]|\\\\[^\\/\s]+[\\/]|%(?:userprofile|appdata|localappdata|temp|tmp)%[\\/]|(?:~|\.\.?|\$HOME)[\\/]|\/[^\s/\\，。；、<>|]+\/)/gi;
  const pairs: Record<string, string> = { '"': '"', "'": "'", '“': '”', '‘': '’', '「': '」', '『': '』', '《': '》', '(': ')', '（': '）', '\x60': '\x60' };
  let output = '', cursor = 0, hit: RegExpExecArray | null;
  while ((hit = head.exec(input))) {
    const method = hit[1]?.toUpperCase(), start = method ? head.lastIndex-1 : hit.index;
    const stop = pairs[input[start-1]], rest = input.slice(head.lastIndex);
    // 只保留方法和路径完全匹配的公开接口。未知请求目标连同参数、片段一并隐藏。
    const route = method ? rest.split(/[\s，。；！？、]/,1)[0] : '';
    if ((method === 'GET' && route === 'v1/models') ||
        (method === 'POST' && /^v1\/(?:responses|messages|chat\/completions|images\/(?:generations|edits))$/.test(route))) {
      head.lastIndex += route.length;
      continue;
    }
    const closing = stop ? rest.indexOf(stop) : -1;
    let length = closing;
    if (closing < 0 || rest.slice(0, closing).includes('\n')) {
      const cut = rest.search(/[\n\t"“”‘’「」『』《》<>|，。；！？、）),;]|\s+(?=file:\/\/|[a-z]:[\\/]|\\\\|~?\/)/i);
      // 先切出状态描述，避免将 401/403 中的斜线当成路径的一部分。
      const part = rest.slice(0,cut < 0 ? rest.length : cut).split(/[ \t]+(?:(?:返回|响应|报错|状态码|错误码)[ \t]*[:：]?[ \t]*(?:HTTP[ \t]+)?|HTTP[ \t]+)[1-5]\d{2}(?:\/[1-5]\d{2})*(?=$|\s)/i,1)[0];
      const slash = Math.max(part.lastIndexOf('/'), part.lastIndexOf('\\')) + 1;
      const leaf = part.slice(slash);
      const ext = /\.[a-z0-9][a-z0-9_-]{0,15}(?:\.[a-z0-9_-]{1,14})*(?=$|\s|[.：:!\u3400-\u9fff])/i.exec(leaf);
      const phrase = leaf.search(/\s+(?=(?:返回|响应|状态码|错误码|HTTP\b|调整|打开|关闭|点击|保存|删除|复制|导出|导入|依然|在|有|无法|不能|会|没有|时|显示|提示|报错|闪退|经常|偶尔|失效|切换|变成|出现|不见|遇到|消失|执行|重启|加载|弹窗|预览|发现|之后|后续|和|再次|文件|works?\b|fails?\b|is\b|when\b|cannot\b|does\b|after\b))/i);
      length = slash + (ext ? ext.index + ext[0].length : phrase < 0 ? leaf.trimEnd().length : phrase);
    }
    output += input.slice(cursor,start) + '[本机路径]';
    head.lastIndex += Math.max(length,route.length);
    cursor = head.lastIndex;
  }
  return output + input.slice(cursor);
}

// 还原 JSON 标点和 ASCII 字段名，仅用于识别粘贴的原文，不改写用户的正常描述。
function jsonView(text: string) {
  return text.replace(/\\+u00([2-7][0-9a-f])/gi, (_, hex) => String.fromCharCode(Number.parseInt(hex,16)))
    .replace(/\\+(["'])/g,'$1');
}

function sanitize(body: string) {
  const text = normalized(body);
  check(!/^(?:https?|ftp):\/\/\S+$/i.test(text), '请写下具体问题，不要只填写链接。');
  const shape = jsonView(text);
  check(!/["'](?:messages|contents|input|output|input_text|output_text|tool_calls|(?:request|response)[_-]?body|prompt|instructions|content)["']\s*[:：]\s*[\[{"']|["']role["']\s*[:：]\s*["'](?:user|assistant|system|developer|tool|model)["']|["']type["']\s*[:：]\s*["'](?:userMessage|agentMessage|input_text|output_text|function_call_output|response\.(?:output_text|reasoning(?:_summary)?_text|function_call_arguments)\.delta)["']/i.test(shape),
    '请移除原始对话或请求内容，改用文字描述问题。');
  const clean = maskText(text);
  if (shape !== text) {
    const decoded = jsonView(clean);
    check(decoded === clean || maskText(decoded) === decoded, '请移除转义的私人字段，改用文字描述问题。');
  }
  return clean;
}

// 只在字段名、分隔符和值齐全时隐藏，用户单独讨论字段名时仍可定位问题。
const privateFields = [
  /(?:x[-_ ])?api[-_ ]?key|(?:(?:access|refresh|id|auth)[-_ ]?)?token|password|passwd|(?:client[-_ ]?)?secret/.source,
  /(?:session|thread|turn|conversation|user|account|(?:previous[-_ ]?)?response|message|request)[-_ ]?id/.source,
  /(?:prompt[-_ ]?)?cache[-_ ]?key|conversation[-_ ]?tag|x-codex-(?:window-id|turn-state|routing-hint)/.source,
  /account|(?:account|user)[-_ ]?name|密码|密钥|令牌|口令|查询码|[账帐][号户]名?|用户名|(?:用户|会话|线程|响应|消息)[ \t]?(?:编号|号|ID)/.source,
];
const privateValue = /["'”’」]?\s*[:=：]\s*(?:"(?:\\.|[^"\\\n])*"|'(?:\\.|[^'\\\n])*'|“[^”\n]*”|‘[^’\n]*’|「[^」\n]*」|[^\s,，;；。]+)/.source;
const assignment = new RegExp('(?:'+privateFields.join('|')+')'+privateValue,'gi');
const publicErrors = new Set(['session_expired','session_not_found','thread_not_found','thread_not_loaded']);

function maskText(text: string) {
  const plain = text
    .replace(/<[^<>\n]+>/g, '[标记]')
    .replace(/!?\[[^\]\n]*\]\s*(?:\([^\n)]*\)|\[[^\]\n]*\])/g, '[链接]')
    .replace(/(?:(?:https?|wss?|s?ftp|ssh|git|socks[45]?h?|phuket|vscode|codex):\/\/|(?:mailto|javascript|tel):|www\.|\/\/[a-z0-9_-]+\.|(?:(?<![\p{L}\p{N}._%+!'-])[\p{L}\p{N}._%+!'-]+[@＠])?(?:localhost|\[[a-f0-9:.]+(?:%[a-z0-9_.-]+)?\]|(?:[0-9]{1,3}\.){3}[0-9]{1,3}|(?<![a-z0-9_-])(?:[a-z0-9_-]+\.)+[a-z]{2,63})(?::[0-9]{1,5})?[\/#?])[^\s<>"'\x60，。；！？、（）“”‘’「」《》)]+/giu, '[链接]');
  return maskPaths(plain)
    .replace(/(?:cookie|set-cookie|authorization|proxy-authorization)["']?\s*[:=：][^\n，。]+/gi, '[凭据]')
    .replace(/\b(?:Bearer|Basic)\s+[a-z0-9+_.~/-]+=*/gi, '[凭据]')
    .replace(assignment, '[已隐藏]')
    .replace(/FB1-[\w-]{24,}/gi, '[查询码]')
    .replace(/[a-f0-9]{8}-(?:[a-f0-9]{4}-){3}[a-f0-9]{12}/gi, '[会话编号]')
    .replace(/(?:resp_|thread_|session_|msg_)[\w-]{6,}/gi, id => publicErrors.has(id.toLowerCase()) ? id : '[会话编号]')
    .replace(/(?<![a-z0-9])(?:sk-|[sr]k_(?:live|test)_|rk-|xox[baprs]-|gh[pousr]_|github_pat_|ccs-|AKIA|AIza|rt_|sess-|eyJ)[a-z0-9_./+=~-]{6,}/gi, '[密钥]')
    .replace(/(?<![\p{L}\p{N}._%+!'-])[\p{L}\p{N}._%+!'-]+[@＠][\p{L}\p{N}.-]+\.[\p{L}]{2,}/gu, '[邮箱]')
    .replace(/(?<![a-z0-9_-])(?:[a-z0-9_-]+\.)+(?:com|cn|net|org|io|dev|app|ai|co|me|info|tech|cloud|local|internal|test|invalid|example)\b(?::\d+)?(?:[/?#][^\s<>"'\x60，。；！？、（）“”‘’「」《》]*)?/gi, '[链接]')
    .replace(/(?:\+?86[- ]?)?1[3-9]\d(?:[- ]?\d){8}(?!\d)/g, '[手机号]')
    .replace(/\+[1-9](?:[- .]?\d){7,14}/g, '[电话]')
    .replace(/\[[a-f0-9:.]+(?:%[\w.-]+)?\](?::\d{1,5})?|(?<![a-z0-9_])[a-z0-9_]*:[a-z0-9_:]*:[a-z0-9_:.]*(?:%[\w.-]+)?/gi, raw => {
      // 整个标识须为有效地址，不能从 Report::build 中截取合法的 ::b。
      const addr = raw.replace(/^\[/, '').split(/[\]%]/, 1)[0].replace(/\.$/, '');
      if (isIPv6(addr)) return '[地址]';
      const split = addr.indexOf(':')+1;
      return split && isIPv6(addr.slice(split)) ? addr.slice(0,split)+'[地址]' : raw;
    })
    .replace(/\b(?:\d{1,3}\.){3}\d{1,3}(?::\d+)?\b/g, '[地址]')
    .replace(/[a-f0-9]{32,}|[A-Za-z0-9_+/-]{48,}={0,2}/gi, '[长标识]')
    .trim();
}

const number = (v: unknown): v is number => typeof v === 'number' && Number.isSafeInteger(v) && v >= 0;
function label(values: Record<string, string>, value: unknown) {
  return typeof value === 'string' && Object.hasOwn(values, value) ? values[value] : '未知';
}
function version(value: unknown) {
  return typeof value === 'string' && /^\d{1,4}\.\d{1,4}\.\d{1,5}(?:-(?:alpha|beta|preview|rc)(?:\.\d{1,5})?)?$/.test(value) ? value : '未知';
}
function median(values: (number | null | undefined)[]) {
  const measured = values.filter(number).sort((a, b) => a - b);
  if (!measured.length) return '未知';
  const middle = (measured[Math.floor(measured.length / 2)] + measured[Math.floor((measured.length - 1) / 2)]) / 2;
  return ' ' + middle + ' ms（' + measured.length + ' 条）';
}
function summaries(options: Options, snapshot: Snapshot) {
  const lines: string[] = [];
  if (options.environment) {
    const platform = label({ win32: 'Windows', darwin: 'macOS', linux: 'Linux' }, snapshot.platform);
    const arch = label({ x64: 'x64', arm64: 'ARM64', ia32: 'x86' }, snapshot.arch);
    lines.push('版本环境：Phuket Switch ' + version(snapshot.version) + ' · ' + platform + ' ' + arch + ' · Electron ' + version(snapshot.electron));
  }
  const rows = options.requests || options.cache ? snapshot.recent?.slice(0, 20) : undefined;
  if (options.requests) {
    let summary = '未知（暂无可用样本）';
    if (rows?.length) {
      const good = rows.filter(r => r.ok === 1).length, bad = rows.filter(r => r.ok === 0).length;
      const unknown = rows.length - good - bad;
      // 首个响应字节不代表已输出第一个词元，不用 ttftMs 补空值。
      const first = rows.filter(r => r.ok === 1).map(r => r.first);
      summary = (good + bad ? '成功 ' + good + ' 条，失败 ' + bad + ' 条' + (unknown ? '，结果未知 ' + unknown + ' 条' : '') : '结果未知') +
        '；耗时中位数' + median(rows.map(r => r.latency)) + '；成功请求首字延迟中位数' + median(first);
    }
    lines.push((rows?.length ? '模型请求（最近 ' + rows.length + ' 条）' : '模型请求') + '：' + summary);
  }
  if (options.cache) {
    let input = 0, cached = 0, count = 0;
    for (const row of rows ?? []) {
      if (row.ok !== 1 || !number(row.input) || !row.input || !number(row.cached) || row.cached > row.input) continue;
      input += row.input; cached += row.cached; count++;
    }
    lines.push('缓存汇总（成功且有完整计数的样本）：' + (count && number(input) && number(cached)
      ? count + ' 条，读缓存 ' + cached + ' / 输入 ' + input + ' 词元，合计命中率 ' + (100 * cached / input).toFixed(1) + '%'
      : '未知（暂无有效的缓存计数）'));
  }
  if (options.update) lines.push('更新状态：' + label(updateStates, snapshot.updateStatus));
  return lines;
}

/** 纯处理入口。外部只需要提供分类和正文；不读取文件、环境或账号。 */
export function previewFeedback(value: unknown, snapshot: Snapshot = {}): FeedbackPreview {
  return composePreview(value, snapshot).letter;
}

function composePreview(value: unknown, snapshot: Snapshot) {
  const { kind, body: raw } = parseDraft(value, true);
  const diagnostics = (value as { diagnostics?: unknown }).diagnostics;
  const selected = diagnostics === undefined ? {} : diagnostics;
  fields(selected, optionNames);
  check(Object.values(selected).every(x => typeof x === 'boolean'), '诊断选项必须逐项勾选。');
  const text = sanitize(raw);
  check(text, '请先写一句话描述问题或建议。');
  const title = Array.from(text.split('\n', 1)[0].replace(/\s+/g, ' ')).slice(0, 72).join('').trim();
  const lines = summaries(selected, snapshot);
  const body = text + (lines.length ? '\n\n附加诊断（本机汇总）\n' + lines.join('\n') : '');
  check(Array.from(body).length <= 4000, '脱敏内容和诊断合计超过 4000 字，请缩短描述或减少诊断项。');
  // 标题、正文每一行都放在缩进代码块中。预览、复制、导出使用同一份纯文本。
  const quote = (s: string) => s.split('\n').map(line => '    ' + line).join('\n');
  const markdown = '# Phuket Switch 反馈与建议\n\n产品：Phuket Switch\n\n收件方：与 Codex Studio 共用的维护者私有收件箱\n\n类型：' +
    categories[kind] + '（' + kind + '）\n\n## 标题\n\n' + quote(title) + '\n\n## 正文\n\n' + quote(body) +
    '\n\n本机生成，未发送。提交结果以服务回执为准。\n';
  return { text, letter: Object.freeze({ kind, title, body, markdown }) };
}

// 只读现有数据库，不实例化会执行建表和迁移的 SwitchDb。原始日志、报错、模型和身份字段不离开 SQLite。
function recentSamples(requests: boolean, cache: boolean): Sample[] | undefined {
  let db: DatabaseSync | undefined;
  try {
    const file = path.join(getDataDir(), 'phuket-switch.db');
    for (const suffix of ['', '-wal', '-shm', '-journal']) checkUnlinkedPath(file + suffix);
    if (!fs.lstatSync(file, { throwIfNoEntry: false })?.isFile()) return;
    db = new DatabaseSync(file, { readOnly: true, allowExtension: false, timeout: 150 });
    db.exec('PRAGMA query_only = ON; PRAGMA trusted_schema = OFF');
    // 旧记录没有 inference 时才按非空模型名判断。文件、未发出、取消和旧版拦截记录不占 20 条名额。
    const columns = [
      "CASE WHEN json_extract(doc, '$.outcome') IN ('incomplete','failed','truncated') " +
        "OR json_type(doc, '$.streamInterrupted') = 'true' " +
        "OR (json_type(doc, '$.error') = 'text' AND length(json_extract(doc, '$.error')) > 0) THEN 0 " +
        "WHEN json_type(doc, '$.statusCode') = 'integer' AND json_extract(doc, '$.statusCode') BETWEEN 300 AND 599 THEN 0 " +
        "WHEN json_extract(doc, '$.outcome') = 'completed' THEN 1 " +
        "WHEN json_type(doc, '$.statusCode') = 'integer' AND json_extract(doc, '$.statusCode') BETWEEN 200 AND 299 " +
        "AND json_extract(doc, '$.outcome') IS NULL THEN 1 END AS ok",
    ];
    // 不把 null、布尔值、字符串、负数或超出安全范围的整数转换成零。
    const metric = (key: string, name: string) => "CASE WHEN json_type(doc, '$." + key + "') = 'integer' " +
      "AND json_extract(doc, '$." + key + "') BETWEEN 0 AND 9007199254740991 THEN json_extract(doc, '$." + key + "') END AS " + name;
    if (requests) columns.push(metric('latencyMs', 'latency'), metric('firstTokenMs', 'first'));
    if (cache) columns.push(metric('inputTokens', 'input'), metric('cachedTokens', 'cached'));
    return db.prepare("WITH logs AS (SELECT rowid AS idx, CASE WHEN json_valid(metadata) THEN metadata ELSE '{}' END AS doc FROM proxy_logs) " +
      'SELECT ' + columns.join(', ') + " FROM logs WHERE (json_type(doc, '$.inference') = 'true' " +
      "OR (json_extract(doc, '$.inference') IS NULL AND json_type(doc, '$.model') = 'text' " +
      "AND length(trim(json_extract(doc, '$.model'), char(9,10,13,32,160,12288))) > 0)) " +
      "AND json_extract(doc, '$.fileAction') IS NULL AND trim(coalesce(json_extract(doc, '$.model'), '')) NOT LIKE 'files:%' " +
      "AND json_extract(doc, '$.attempts') IS NOT 0 AND json_extract(doc, '$.statusCode') IS NOT 499 " +
      "AND coalesce(json_extract(doc, '$.outcome'), '') NOT IN ('not_sent','cancelled','duplicate','rate_limited') " +
      'ORDER BY idx DESC LIMIT 20').all() as Sample[];
  } catch { return undefined; }
  finally { db?.close(); }
}

interface FeedbackHost {
  encryption: Encryption;
  version: () => string;
  fetch?: FeedbackFetch;
}
type Reply<T> = { data: T; error?: never } | { error: string; data?: never };
type Actions = {
  preview: ReturnType<FeedbackDelivery['prepare']>;
  discardPreview: true;
  readDraft: FeedbackDraft | null;
  saveDraft: true;
  clearDraft: true;
  receipts: Awaited<ReturnType<FeedbackDelivery['list']>>;
  submit: Delivery;
  status: Delivery;
  result: Delivery;
};

function savedDraft(value: unknown) {
  fields(value, ['version', 'draft']);
  check(value.version === 1 && isRecord(value.draft) && Object.hasOwn(value.draft, 'kind'), '无法校验本机草稿。');
  return parseDraft(value.draft);
}

// 只由桌面主窗口持有。构造、打开、编辑、草稿操作和预览都不会发起外部请求。
export class FeedbackClient {
  private busy = false;
  private readonly drafts: FeedbackStore<FeedbackDraft>;
  private readonly delivery: FeedbackDelivery;
  constructor(private readonly host: FeedbackHost) {
    this.drafts = new FeedbackStore(host.encryption, '草稿', savedDraft);
    this.delivery = new FeedbackDelivery(host.encryption, host.fetch);
  }

  async handle<K extends keyof Actions>(action: K, value?: unknown, updateStatus?: unknown): Promise<Reply<Actions[K]>>;
  async handle(action: unknown, value?: unknown, updateStatus?: unknown): Promise<Reply<unknown>>;
  async handle(action: unknown, value?: unknown, updateStatus?: unknown): Promise<Reply<Actions[keyof Actions]>> {
    if (action === 'discardPreview' && typeof value === 'string') {
      this.delivery.discard(value);
      return { data: true };
    }
    if (this.busy) return { error: '正在处理反馈，请稍后重试。' };
    this.busy = true;
    try {
      if (action === 'preview') {
        this.delivery.discard();
        const flags = isRecord(value) && isRecord(value.diagnostics) ? value.diagnostics : {};
        const host = this.host;
        const { text, letter } = composePreview(value, {
          get version() { try { return host.version(); } catch { return undefined; } },
          get platform() { return process.platform; },
          get arch() { return process.arch; },
          get electron() { return process.versions.electron; },
          get recent() { return recentSamples(flags.requests === true, flags.cache === true); },
          updateStatus,
        });
        return { data: this.delivery.prepare(letter, text) };
      }
      if (action === 'saveDraft') {
        const draft = parseDraft(value);
        const saved = await this.drafts.read();
        await this.drafts.write({ version: 1, draft }, saved.bytes);
        return { data: true };
      }
      if (action === 'readDraft' && value === undefined) return { data: (await this.drafts.read()).value };
      if (action === 'clearDraft' && value === true) {
        this.drafts.clearDraft();
        this.delivery.discard();
        return { data: true };
      }
      if (action === 'receipts' && value === undefined) return { data: await this.delivery.list() };
      if (action === 'submit') return { data: await this.delivery.submit(value) };
      if (action === 'status' || action === 'result') return { data: await this.delivery.progress(action, value) };
      return { error: '无效的反馈操作。' };
    } catch (err) {
      // 不回传可能包含路径、查询码、网络信息或用户文字的系统异常。
      return { error: err instanceof FeedbackError ? err.message : '反馈操作未完成，请检查系统安全存储和文件权限。' };
    } finally { this.busy = false; }
  }
}
