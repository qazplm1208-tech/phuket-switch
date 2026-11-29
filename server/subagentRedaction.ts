import type { SubagentConfig } from '../shared/types.js';
import { isRecord, redactRecognizable } from './common.js';
import { maskApiKey, type StoredSubagentConfig, type SwitchDb } from './db.js';

export const configKeys = (c: StoredSubagentConfig) => [c.apiKey, ...(c.profiles ?? []).map(p => p.apiKey)];
export function secrets(db: SwitchDb, extra: string | string[] = '') {
  const session = db.state('phuketSession');
  const keys = [extra, ...configKeys(db.state('subagent')), db.state('imagePrompt').apiKey, session?.token, session?.refreshToken, ...db.providers().map(p => p.apiKey)].flat();
  return [...new Set(keys.filter((s): s is string => !!s))].sort((a, b) => b.length - a.length);
}
export function scrub(text: string, keys: string[]) {
  return redactRecognizable(keys.reduce((s, key) => key ? s.replaceAll(key, '[REDACTED]') : s, text));
}
export function publicStrings<T>(value: T, keys: string[]): T {
  if (typeof value === 'string') return scrub(value, keys) as T;
  if (Array.isArray(value)) return value.map(v => publicStrings(v, keys)) as T;
  if (isRecord(value)) return Object.fromEntries(Object.entries(value).map(([k, v]) => [k, publicStrings(v, keys)])) as T;
  return value;
}
export function publicConfig(c: StoredSubagentConfig, keys: string[]): SubagentConfig {
  const { apiKey, profiles, ...config } = c;
  const displayMask = (key: string) => {
    const masked = maskApiKey(key);
    return keys.some(k => k && masked.includes(k)) ? '[REDACTED]' : masked;
  };
  return { ...publicStrings(config, keys), maskedKey: displayMask(apiKey), profiles: profiles.map(({ apiKey, ...p }) => ({ ...publicStrings(p, keys), maskedKey: displayMask(apiKey) })) };
}
