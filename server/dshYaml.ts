import * as yaml from 'js-yaml';
import { conflict, redactRecognizable, secretField } from './common.js';

/** Cordis interprets these expressions; Switch only round-trips the tagged scalar. */
export class DshJsExpr { constructor(readonly source: string) {} }
const schema = yaml.DEFAULT_SCHEMA.extend(new yaml.Type('tag:yaml.org,2002:js', {
  kind: 'scalar', construct: value => new DshJsExpr(value ?? ''), instanceOf: DshJsExpr,
  represent: (expr: DshJsExpr) => expr.source,
}));
export const isDshMap = (v: unknown): v is Record<string, unknown> => v !== null && typeof v === 'object' &&
  (Object.getPrototypeOf(v) === Object.prototype || Object.getPrototypeOf(v) === null);

function load(text: string | null): unknown {
  try {
    if (text && text.length > 16 * 1024 * 1024) throw new Error();
    const root = yaml.load(text ?? '', { schema });
    // Dumping with noRefs expands aliases. Bound the expanded tree before traversing or serializing it.
    let nodes = 0, chars = 0;
    function check(v: unknown, depth: number) {
      if (++nodes > 250000 || depth > 100 || chars > 16 * 1024 * 1024) throw new Error();
      if (Array.isArray(v)) for (const item of v) check(item, depth + 1);
      else if (isDshMap(v)) for (const [key, value] of Object.entries(v)) { chars += key.length; check(value, depth + 1); }
      else if (typeof v === 'string') chars += v.length;
      else if (v instanceof DshJsExpr) chars += v.source.length;
      else if (v instanceof Uint8Array) chars += v.byteLength;
    }
    check(root, 0);
    if (chars > 16 * 1024 * 1024) throw new Error();
    return root;
  } catch { throw conflict('Invalid or excessively complex DeepSeek Harness YAML; no changes were made.'); }
}
export function dshPatch(text: string | null) {
  const value = load(text);
  if (value === undefined) return [];
  if (!Array.isArray(value)) throw conflict('DeepSeek Harness patch must be a YAML array.');
  return value as unknown[];
}
export function dshMap(value: unknown): Record<string, unknown> {
  if (value === undefined) return {};
  if (!isDshMap(value)) throw conflict('Expected a DeepSeek Harness configuration mapping.');
  return value;
}
export const dshCredentials = (text: string | null) => dshMap(load(text));
export const dumpDshYaml = (value: unknown) => yaml.dump(value, { schema, lineWidth: -1, noRefs: true });

export function redactDshYaml(text: string, kind: 'credentials' | 'patch'): string {
  const root = kind === 'credentials' ? dshCredentials(text) : dshPatch(text);
  function visit(value: unknown, privateTree = false): unknown {
    if (Array.isArray(value)) return value.map(v => visit(v, privateTree));
    if (isDshMap(value)) return Object.fromEntries(Object.entries(value).map(([k, v]) => {
      if (privateTree || (kind === 'credentials' && (k === 'records' || k === 'refs'))) return [k, visit(v, true)];
      const budget = ['ASTRA_MAX_CONTEXT_TOKENS', 'ASTRA_COMPACT_TRIGGER_TOKENS'].includes(k) &&
        (typeof v === 'number' || typeof v === 'string') && /^\d{1,7}$/.test(String(v));
      return [k, !budget && (secretField(k) || /headers/i.test(k)) ? '[REDACTED]' : visit(v)];
    }));
    if (privateTree) return '[REDACTED]';
    if (value instanceof DshJsExpr) return new DshJsExpr(redactRecognizable(value.source));
    return typeof value === 'string' ? redactRecognizable(value) : value;
  }
  return redactRecognizable(dumpDshYaml(visit(root)));
}
