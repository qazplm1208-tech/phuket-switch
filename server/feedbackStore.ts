//! 草稿和凭条使用两份独立密文，失败时不落明文、不覆盖已有数据。
import fs from 'node:fs';
import path from 'node:path';
import { randomUUID } from 'node:crypto';
import { getDataDir, isRecord } from './common.js';
import { checkUnlinkedPath } from './configFiles.js';

export class FeedbackError extends Error {}
export function check(ok: unknown, message: string): asserts ok {
  if (!ok) throw new FeedbackError(message);
}
export function fields(value: unknown, allowed: readonly string[]): asserts value is Record<string, unknown> {
  check(isRecord(value) && [Object.prototype, null].includes(Object.getPrototypeOf(value)) &&
    Object.keys(value).every(k => allowed.includes(k)), '反馈字段不受支持，请检查输入。');
}

export interface Encryption {
  isAsyncEncryptionAvailable(): Promise<boolean>;
  getSelectedStorageBackend?(): string;
  encryptStringAsync(text: string): Promise<Buffer>;
  decryptStringAsync(data: Buffer): Promise<{ result: string }>;
}

const unavailable = '系统安全存储不可用，无法安全保存草稿或提交反馈。仍可在本机预览、复制和导出。';

export class FeedbackStore<T> {
  constructor(
    private readonly encryption: Encryption,
    private readonly name: '草稿' | '凭条',
    private readonly decode: (value: unknown) => T,
  ) {}

  private get file() {
    return path.join(getDataDir(), this.name === '草稿' ? 'feedback-electron-v1.enc' : 'feedback-receipts-v2.enc');
  }
  private get limit() { return this.name === '草稿' ? 64 * 1024 : 512 * 1024; }
  private get damaged() { return '无法解密或校验本机' + this.name + '，原文件未覆盖。'; }

  private stat(file: string) {
    checkUnlinkedPath(file);
    const stat = fs.lstatSync(file, { throwIfNoEntry: false });
    check(!stat || stat.isFile() && stat.nlink === 1, '反馈存储位置异常，未读写任何文件。');
    return stat;
  }
  private ciphertext(file: string) {
    const stat = this.stat(file);
    if (!stat) return null;
    check(stat.size > 0 && stat.size <= this.limit, this.damaged);
    return fs.readFileSync(file);
  }
  private async storage() {
    const store = this.encryption;
    try {
      check(await store.isAsyncEncryptionAvailable(), unavailable);
      const backend = store.getSelectedStorageBackend?.();
      check(backend !== 'basic_text' && !(process.platform === 'linux' && backend === 'unknown'), unavailable);
      return store;
    } catch { throw new FeedbackError(unavailable); }
  }

  async read() {
    const bytes = this.ciphertext(this.file);
    if (!bytes) return { bytes, value: null };
    const store = await this.storage();
    try {
      const raw: unknown = JSON.parse((await store.decryptStringAsync(bytes)).result);
      return { bytes, value: this.decode(raw) };
    } catch { throw new FeedbackError(this.damaged); }
  }

  async write(value: unknown, original: Buffer | null) {
    const store = await this.storage(), file = this.file;
    const text = JSON.stringify(value);
    const encrypted = await store.encryptStringAsync(text);
    check(Buffer.isBuffer(encrypted) && encrypted.length > 0 && encrypted.length <= this.limit &&
      !encrypted.includes(Buffer.from(text)) && (await store.decryptStringAsync(encrypted)).result === text,
      '无法确认反馈数据已安全加密，未写入文件。');
    fs.mkdirSync(path.dirname(file), { recursive: true, mode: 0o700 });
    // 系统加密期间若文件被换掉，不能把外部变动当成用户确认覆盖。
    const current = this.ciphertext(file);
    check(original ? current?.equals(original) : !current, '本机' + this.name + '已发生变化，请重新读取后再保存。');
    const tmp = file + '.' + randomUUID();
    const fd = fs.openSync(tmp, 'wx', 0o600);
    try {
      try {
        fs.writeFileSync(fd, encrypted);
        fs.fsyncSync(fd);
      } finally { fs.closeSync(fd); }
      fs.renameSync(tmp, file);
      check(this.ciphertext(file)?.equals(encrypted), '未能验证本机加密文件，请重试。');
    } finally { fs.rmSync(tmp, { force: true }); }
  }

  clearDraft() {
    check(this.name === '草稿', '只能清除本机草稿。');
    const file = this.file;
    if (this.stat(file)) fs.unlinkSync(file);
  }
}
