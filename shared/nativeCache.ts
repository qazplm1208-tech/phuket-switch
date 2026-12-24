import type { CacheDiagnosticType, CacheMissReason, NativeCacheProfile } from './types.js';

export const cacheOutcomes: Record<CacheDiagnosticType, string> = {
  cache_hit: '未发现失配', cache_miss: '发现失配', comparison_response_not_found: '对照记录已失效或找不到', unavailable: '上游无法给出结论',
};
export const missReasons: Record<CacheMissReason, string> = {
  model_changed: '处理模型变化', prompt_cache_key_changed: '缓存键变化', service_tier_changed: '处理档位变化',
  tools_changed: '工具或工具顺序变化', text_format_changed: '输出格式变化', reasoning_effort_changed: '推理强度变化',
  verbosity_changed: '输出详略变化', context_compacted: '上下文已压缩', input_changed: '输入前缀变化', other: '未提供可识别原因',
};
export function canDiagnose(p?: NativeCacheProfile) {
  const comparison = p?.comparison;
  const outcome = comparison?.diagnostic?.type;
  return comparison?.status === 200 && !comparison.problem && !p?.paused?.includes('diagnostics') &&
    (outcome === 'cache_hit' || outcome === 'cache_miss');
}
export function canMark(p?: NativeCacheProfile) {
  const m = p?.marker;
  if (!m || m.status !== 200 || m.problem || !m.input || !m.written || p?.paused?.includes('breakpoints')) return false;
  // 保守验证独立样本的写入范围。只看到 HTTP 200 或整段写入都不够。
  const boundary = (m.cached ?? 0) + m.written;
  return boundary >= 1024 && boundary <= m.input - 64;
}
export const nativeModel = (name: string) => /^gpt-(?:5\.(?:[6-9]|\d{2,})|[6-9](?:\.\d+)?|\d{2,}(?:\.\d+)?)(?:[-_]|$)/i.test(name) && !/--(?:ultra)?fast$/i.test(name);
