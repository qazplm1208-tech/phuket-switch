import { useEffect, useState } from 'react';
import { RotateCcw, SlidersHorizontal } from 'lucide-react';
import { effectiveSpeedMode } from '@shared/constants';
import { systemNote, withSpeedMode } from '../lib/display';
import { useAction, useFeedback } from '../lib/feedback';
import { messageOf } from '../lib/resource';
import { useStudio } from '../lib/studio';
import { Badge, Btn, Choices, Notice } from './ui';

const MIN_CONTEXT = 32_000;
const MAX_CONTEXT = 2_000_000;
const MIN_COMPACT = 16_000;

const CONTEXT_PRESETS = [
  ['default', '跟随默认'],
  ['200000', '200K'],
  ['272000', '272K'],
  ['500000', '500K'],
  ['1000000', '1M'],
  ['1050000', '1.05M'],
] as const;

function formatTokens(n?: number | null) {
  if (typeof n !== 'number' || !Number.isFinite(n)) return '默认';
  if (n >= 1_000_000) return `${(n / 1_000_000).toFixed(n % 1_000_000 === 0 ? 0 : 2).replace(/\.?0+$/, '')}M`;
  if (n >= 1_000) return `${Math.round(n / 1_000)}K`;
  return String(n);
}

function parseOptionalInt(raw: string): { value: number | null; valid: boolean } {
  const trimmed = raw.trim();
  if (!trimmed) return { value: null, valid: true };
  if (!/^\d+$/.test(trimmed)) return { value: null, valid: false };
  const n = Number(trimmed);
  return Number.isSafeInteger(n) ? { value: n, valid: true } : { value: null, valid: false };
}

export default function CodexContextBar({ compact = false }: { compact?: boolean }) {
  const s = useStudio();
  const { notify, confirm } = useFeedback();
  const { pending, run } = useAction();
  const cfg = s.fast;
  const savedCtx = cfg.codexContextWindow ?? null;
  const savedCompact = cfg.codexAutoCompactTokenLimit ?? null;
  const official = s.overview.data?.liveCliStates.some(live => live.codexOfficial);
  const currentCodex = !official && (s.providers.data ?? []).find((p) => p.appType === 'codex' && p.isCurrent);

  const [ctxDraft, setCtxDraft] = useState(savedCtx != null ? String(savedCtx) : '');
  const [compactDraft, setCompactDraft] = useState(savedCompact != null ? String(savedCompact) : '');

  useEffect(() => {
    setCtxDraft(savedCtx != null ? String(savedCtx) : '');
    setCompactDraft(savedCompact != null ? String(savedCompact) : '');
  }, [savedCtx, savedCompact]);

  const parsedCtx = parseOptionalInt(ctxDraft);
  const parsedCompact = parseOptionalInt(compactDraft);

  let error = '';
  if (!parsedCtx.valid || (parsedCtx.value !== null && (parsedCtx.value < MIN_CONTEXT || parsedCtx.value > MAX_CONTEXT))) {
    error = `上下文窗口需为 ${MIN_CONTEXT.toLocaleString('zh-CN')} – ${MAX_CONTEXT.toLocaleString('zh-CN')} 的整数，或留空跟随模型默认。`;
  } else if (!parsedCompact.valid || (parsedCompact.value !== null && (parsedCompact.value < MIN_COMPACT || parsedCompact.value > MAX_CONTEXT))) {
    error = `自动压缩阈值需为 ${MIN_COMPACT.toLocaleString('zh-CN')} – ${MAX_CONTEXT.toLocaleString('zh-CN')} 的整数，或留空自动计算。`;
  } else if (parsedCtx.value !== null && parsedCompact.value !== null && parsedCompact.value >= parsedCtx.value) {
    error = '自动压缩阈值必须小于上下文窗口大小。';
  }

  const presetValue =
    parsedCtx.value === null && parsedCtx.valid
      ? 'default'
      : CONTEXT_PRESETS.some(([k]) => k === String(parsedCtx.value))
        ? String(parsedCtx.value)
        : '';

  const dirty = parsedCtx.value !== savedCtx || parsedCompact.value !== savedCompact;
  const hasOverride = savedCtx !== null || savedCompact !== null || parsedCtx.value !== null || parsedCompact.value !== null;
  const disabled = !s.fastReady || s.fastBusy || !!pending;

  const badgeText =
    savedCtx === null && savedCompact === null
      ? '跟随模型默认'
      : [
          savedCtx !== null ? `窗口 ${formatTokens(savedCtx)}` : '窗口默认',
          savedCompact !== null ? `压缩 ${formatTokens(savedCompact)}` : '',
        ]
          .filter(Boolean)
          .join(' · ');

  async function save(nextCtx: number | null, nextCompact: number | null) {
    const sync = Boolean(currentCodex);
    if (
      sync &&
      !s.prefs.data?.backupBeforeSwitch &&
      !(await confirm('同步到 Codex？', '切换前备份未开启，写入可能覆盖现有配置。', '同步写入'))
    ) {
      return;
    }
    await run('context', async () => {
      try {
        const next = withSpeedMode(
          { ...cfg, codexContextWindow: nextCtx, codexAutoCompactTokenLimit: nextCompact },
          effectiveSpeedMode(cfg),
        );
        const result = await s.saveFast(next, sync);
        notify(
          sync ? 'Codex 上下文设置已保存并同步' : 'Codex 上下文设置已保存',
          sync ? systemNote(result) || '重启 Codex 后生效' : '启用 Codex 供应商后将自动同步写入',
        );
      } catch (e) {
        notify('保存 Codex 上下文设置失败', messageOf(e), true);
      }
    });
  }

  function applyPreset(key: string) {
    if (key === 'default') {
      setCtxDraft('');
      setCompactDraft('');
      return;
    }
    setCtxDraft(key);
    const nextCtx = Number(key);
    if (parsedCompact.value !== null && parsedCompact.value >= nextCtx) {
      setCompactDraft(String(Math.floor(nextCtx * 0.9)));
    }
  }

  return (
    <section
      className={`card fast-bar codex-context-bar${compact ? ' compact' : ''}`}
      aria-label="Codex 上下文窗口设置"
    >
      <div className="fast-row">
        <span className="inline">
          <SlidersHorizontal size={14} />
          <b>Codex 上下文</b>
        </span>
        <Choices
          label="上下文窗口预设"
          items={CONTEXT_PRESETS}
          value={presetValue}
          disabled={disabled}
          change={applyPreset}
        />
        <Badge tone={savedCtx !== null || savedCompact !== null ? 'blue' : 'muted'}>{badgeText}</Badge>
        <div className="fast-actions">
          {hasOverride && (
            <Btn
              kind="ghost"
              icon={RotateCcw}
              disabled={disabled}
              onClick={() => void save(null, null)}
            >
              恢复默认
            </Btn>
          )}
          <Btn
            kind="primary"
            busy={pending === 'context'}
            disabled={disabled || !!error || (!dirty && !currentCodex)}
            onClick={() => void save(parsedCtx.value, parsedCompact.value)}
          >
            {currentCodex ? '保存并同步到 Codex' : '保存设置'}
          </Btn>
        </div>
      </div>
      <div className="codex-menu-strip codex-context-fields">
        <label className="inline">
          <small>上下文窗口 (tokens)</small>
          <input
            className="mono context-input"
            type="number"
            min={MIN_CONTEXT}
            max={MAX_CONTEXT}
            step={1000}
            disabled={disabled}
            placeholder="留空跟随模型默认"
            value={ctxDraft}
            onChange={(e) => setCtxDraft(e.target.value)}
          />
        </label>
        <label className="inline">
          <small>自动压缩阈值 (tokens)</small>
          <input
            className="mono context-input"
            type="number"
            min={MIN_COMPACT}
            max={MAX_CONTEXT}
            step={1000}
            disabled={disabled}
            placeholder="留空默认约 90%"
            value={compactDraft}
            onChange={(e) => setCompactDraft(e.target.value)}
          />
        </label>
        {parsedCtx.valid && parsedCtx.value !== null && parsedCtx.value >= MIN_CONTEXT && (
          <Btn
            kind="ghost"
            disabled={disabled}
            onClick={() => setCompactDraft(String(Math.floor(parsedCtx.value! * 0.9)))}
          >
            设为 90%
          </Btn>
        )}
        <span className="codex-menu-note">
          {official ? '当前使用官方订阅。这里只保存供应商的上下文设置。' : '同步写入 ~/.codex/config.toml（model_context_window / model_auto_compact_token_limit）与模型目录，重启 Codex 生效。'}
        </span>
      </div>
      {error && (
        <div className="codex-context-error">
          <Notice tone="bad">{error}</Notice>
        </div>
      )}
    </section>
  );
}
