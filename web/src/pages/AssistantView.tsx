import { Fragment, useEffect, useMemo, useRef, useState, type KeyboardEvent } from 'react';
import {
  AlertTriangle,
  Bot,
  CheckCircle2,
  ChevronDown,
  Globe,
  LifeBuoy,
  RefreshCw,
  RotateCcw,
  SendHorizontal,
  Settings2,
  ShieldAlert,
  Sparkles,
  Trash2,
  Unplug,
  Wrench,
  XCircle,
} from 'lucide-react';
import {
  DEFAULT_ASSISTANT_GROUP_ID,
  DEFAULT_ASSISTANT_MODEL,
  allowedGroupModels,
  providerModelNames,
} from '@shared/constants';
import type {
  AppType,
  AssistantChatMessage,
  AssistantRescueAction,
  AssistantRescueFinding,
  AssistantRescueResponse,
  AssistantSourceMode,
  AssistantStatus,
  AssistantToolStep,
  AssistantWireApi,
  PhuketGroup,
  ProtocolType,
} from '@shared/types';
import { api } from '../api/client';
import DiagnosticExport from '../components/DiagnosticExport';
import { appName, ms, protocolName, supportedGroup } from '../lib/display';
import { useAction, useFeedback } from '../lib/feedback';
import { messageOf, useResource } from '../lib/resource';
import { useStudio } from '../lib/studio';
import { Badge, Btn, Choices, Field, Modal, Skeleton } from '../components/ui';

interface UiChatEntry {
  id: string;
  role: 'user' | 'assistant';
  content: string;
  steps?: AssistantToolStep[];
  changed?: boolean;
  modelUsed?: string;
  sourceLabel?: string;
  rescueSuggested?: boolean;
  errorCode?: string;
  createdAt: string;
}

const STORAGE_KEY = 'phuket-switch:assistant-chat:v1';

const QUICK_PROMPTS: ReadonlyArray<{ label: string; prompt: string; mode: 'auto' | 'configure' | 'rescue' }> = [
  {
    label: '一键配好 Codex + Only astra',
    prompt: '帮我把 Codex 配好，绑定 Only astra 分组并开启本地代理接管。',
    mode: 'configure',
  },
  {
    label: 'Codex 上下文设 500K',
    prompt: '帮我把 Codex 的上下文窗口设为 500000，自动压缩阈值设为 450000 并立即生效。',
    mode: 'configure',
  },
  {
    label: '配置 Claude + 跨协议路由',
    prompt: '帮我检查并配置好 Claude Code，同时把跨协议模型路由自动补齐并同步到 Codex。',
    mode: 'configure',
  },
  {
    label: '连不上 / 504 故障救急',
    prompt: '现在请求报错或者连不上了，帮我查一下最近的代理错误日志和网络状态，能修就直接帮我修好。',
    mode: 'rescue',
  },
  {
    label: '开启 Codex 原生生图 + 直连测网',
    prompt: '帮我开启 Codex 原生生图功能，顺便测一下直连和代理哪个更稳。',
    mode: 'configure',
  },
  {
    label: '推荐最划算分组并配置',
    prompt: '帮我看看现在账号下有哪些可用分组、倍率最划算的是哪个，给我推荐一下。',
    mode: 'auto',
  },
];

const RESCUE_ACTION_LABEL: Record<AssistantRescueAction, string> = {
  diagnose_all: '一键全面体检',
  run_network_check: '双路测网与 DNS 检查',
  switch_to_http: '改用 HTTP 流式连接',
  enable_direct_bypass: '开启网络直连',
  disable_direct_bypass: '改走系统代理',
  restart_proxy: '重启本地代理',
  disable_broken_takeover: '解除代理接管',
  restore_latest_backup: '恢复最近备份',
};

function loadSavedChat(): UiChatEntry[] {
  try {
    const raw = sessionStorage.getItem(STORAGE_KEY);
    if (!raw) return [];
    const parsed = JSON.parse(raw);
    return Array.isArray(parsed) ? parsed.slice(-30) : [];
  } catch {
    return [];
  }
}

function saveChat(entries: UiChatEntry[]) {
  try {
    sessionStorage.setItem(STORAGE_KEY, JSON.stringify(entries.slice(-30)));
  } catch {
    // Ignore storage quota errors.
  }
}

function renderInlineMarkdown(text: string) {
  const parts = text.split(/(`[^`]+`|\*\*[^*]+\*\*)/g);
  return parts.map((part, idx) => {
    if (part.startsWith('`') && part.endsWith('`') && part.length > 2) {
      return <code key={idx}>{part.slice(1, -1)}</code>;
    }
    if (part.startsWith('**') && part.endsWith('**') && part.length > 4) {
      return <strong key={idx}>{part.slice(2, -2)}</strong>;
    }
    return <Fragment key={idx}>{part}</Fragment>;
  });
}

function FormattedReply({ text }: { text: string }) {
  const lines = text.replace(/\r\n/g, '\n').split('\n');
  return (
    <div className="assistant-reply-body">
      {lines.map((line, idx) => {
        const trimmed = line.trim();
        if (!trimmed) return <div key={idx} className="assistant-spacer" />;
        const bullet = /^(?:[-*•]|\d+[.)])\s+(.*)$/.exec(trimmed);
        if (bullet) {
          return (
            <div key={idx} className="assistant-list-line">
              <span className="assistant-list-marker">{trimmed.slice(0, trimmed.length - bullet[1].length).trim()}</span>
              <span>{renderInlineMarkdown(bullet[1])}</span>
            </div>
          );
        }
        return <p key={idx}>{renderInlineMarkdown(trimmed)}</p>;
      })}
    </div>
  );
}

function StepsPanel({ steps, defaultOpen }: { steps: AssistantToolStep[]; defaultOpen: boolean }) {
  if (!steps.length) return null;
  const mutatedCount = steps.filter(st => st.mutated).length;
  const failedCount = steps.filter(st => !st.ok).length;
  return (
    <details className="assistant-steps" open={defaultOpen}>
      <summary>
        <Wrench size={13} />
        <span>
          执行了 {steps.length} 步操作
          {mutatedCount > 0 ? ` · 修改 ${mutatedCount} 项` : ''}
          {failedCount > 0 ? ` · ${failedCount} 项异常` : ''}
        </span>
        <ChevronDown size={13} className="assistant-steps-chevron" />
      </summary>
      <ul className="assistant-step-list">
        {steps.map(step => (
          <li key={step.id} className={step.ok ? 'ok' : 'fail'}>
            <span className="assistant-step-icon" aria-hidden="true">
              {step.ok ? <CheckCircle2 size={13} /> : <XCircle size={13} />}
            </span>
            <div className="assistant-step-content">
              <div className="assistant-step-head">
                <b>{step.label}</b>
                {step.mutated && <Badge tone="muted">已写入</Badge>}
                <span className="assistant-step-time">{ms(step.durationMs)}</span>
              </div>
              <p>{step.summary}</p>
            </div>
          </li>
        ))}
      </ul>
    </details>
  );
}

function AssistantSettingsModal({
  status,
  close,
  onSaved,
}: {
  status: AssistantStatus;
  close: () => void;
  onSaved: (next: AssistantStatus) => void;
}) {
  const s = useStudio();
  const { notify } = useFeedback();
  const { pending, run } = useAction();
  const groupsRes = useResource('assistant-groups', api.groups);
  const providers = s.providers.data ?? [];
  const groups: PhuketGroup[] = useMemo(
    () => (groupsRes.data?.groups ?? []).filter(g => supportedGroup(g)),
    [groupsRes.data],
  );

  const [source, setSource] = useState<AssistantSourceMode>(status.config.source);
  const [providerId, setProviderId] = useState<string>(status.config.providerId || providers[0]?.id || '');
  const [groupId, setGroupId] = useState<number>(status.config.groupId || DEFAULT_ASSISTANT_GROUP_ID);
  const [protocol, setProtocol] = useState<ProtocolType>(status.config.protocol);
  const [wireApi, setWireApi] = useState<AssistantWireApi>(status.config.wireApi || 'auto');
  const [baseUrl, setBaseUrl] = useState<string>(status.config.baseUrl || '');
  const [model, setModel] = useState<string>(status.config.model || status.resolved.model || DEFAULT_ASSISTANT_MODEL);
  const [apiKey, setApiKey] = useState<string>('');
  const [autoCreateKey, setAutoCreateKey] = useState<boolean>(false);

  const selectedProvider = providers.find(p => p.id === providerId) ?? null;
  const selectedGroup = groups.find(g => g.id === groupId) ?? null;

  const modelChoices = useMemo(() => {
    if (source === 'provider' && selectedProvider) {
      return providerModelNames(selectedProvider);
    }
    if (source === 'phuket-group' && selectedGroup) {
      return allowedGroupModels(selectedGroup);
    }
    if (source === 'auto-deepseek') {
      const ds = groups.find(g => g.id === DEFAULT_ASSISTANT_GROUP_ID);
      const fromGroup = ds ? allowedGroupModels(ds) : [];
      return [...new Set([DEFAULT_ASSISTANT_MODEL, ...fromGroup, ...status.availableModels])];
    }
    return [];
  }, [source, selectedProvider, selectedGroup, groups, status.availableModels]);

  function onSourceChange(next: AssistantSourceMode) {
    setSource(next);
    setApiKey('');
    setAutoCreateKey(false);
    if (next === 'auto-deepseek') {
      setGroupId(DEFAULT_ASSISTANT_GROUP_ID);
      setModel(DEFAULT_ASSISTANT_MODEL);
      setWireApi('auto');
    } else if (next === 'provider') {
      const first = providers.find(p => p.id === providerId) ?? providers[0];
      if (first) {
        setProviderId(first.id);
        setModel(first.model || providerModelNames(first)[0] || '');
      }
      setWireApi('auto');
    } else if (next === 'phuket-group') {
      const target = groups.find(g => g.id === groupId) ?? groups[0];
      if (target) {
        setGroupId(target.id);
        const list = allowedGroupModels(target);
        if (list[0]) setModel(list[0]);
      }
      setWireApi('auto');
    }
  }

  function submit() {
    void run('save-assistant', async () => {
      const key = apiKey.trim();
      const saved = await api.updateAssistantConfig({
        source,
        ...(source === 'provider' ? { providerId } : {}),
        ...(source === 'phuket-group' ? { groupId } : {}),
        ...(source === 'auto-deepseek' ? { groupId: DEFAULT_ASSISTANT_GROUP_ID } : {}),
        ...(source === 'custom' ? { baseUrl: baseUrl.trim(), protocol } : {}),
        wireApi,
        ...(model.trim() ? { model: model.trim() } : {}),
        ...(key ? { apiKey: key } : {}),
        ...(autoCreateKey && !key && (source === 'auto-deepseek' || source === 'phuket-group')
          ? { autoCreatePhuketKey: true }
          : {}),
      });
      onSaved(saved);
      notify('AI 助手模型设置已保存', `${saved.resolved.sourceLabel} · ${saved.resolved.model}`);
      close();
    });
  }

  return (
    <Modal title="AI 配置助手模型设置" close={close}>
      <div className="stack">
        <Field label="模型来源" hint="默认优先使用 DeepSeek 分组（Deepseek-1017），你可以随时改成任意本地供应商、PhuketAI 分组或自定义接口。">
          <Choices
            label="模型来源"
            value={source}
            change={onSourceChange}
            items={[
              ['auto-deepseek', 'DeepSeek 默认'],
              ['provider', '本地供应商'],
              ['phuket-group', 'PhuketAI 分组'],
              ['custom', '自定义接口'],
            ]}
          />
        </Field>

        {source === 'auto-deepseek' && (
          <div className="notice">
            默认自动复用本地 <code>Deepseek-1017</code> 供应商或当前登录账号的 DeepSeek 分组密钥，零配置开箱即用。
          </div>
        )}

        {source === 'provider' && (
          <Field label="选择本地供应商">
            <select
              value={providerId}
              onChange={e => {
                const nextId = e.target.value;
                setProviderId(nextId);
                const found = providers.find(p => p.id === nextId);
                if (found) setModel(found.model || providerModelNames(found)[0] || '');
              }}
            >
              {!providers.length && <option value="">暂无已保存供应商</option>}
              {providers.map(p => (
                <option key={p.id} value={p.id}>
                  [{appName[p.appType]}] {p.name} ({protocolName(p.protocol)})
                </option>
              ))}
            </select>
          </Field>
        )}

        {source === 'phuket-group' && (
          <Field label="选择 PhuketAI 分组" hint={groupsRes.loading ? '正在加载分组目录…' : undefined}>
            <select
              value={groupId}
              onChange={e => {
                const nextGid = Number(e.target.value);
                setGroupId(nextGid);
                const found = groups.find(g => g.id === nextGid);
                const list = found ? allowedGroupModels(found) : [];
                if (list[0]) setModel(list[0]);
              }}
            >
              {groups.map(g => (
                <option key={g.id} value={g.id}>
                  {g.name}（{g.rate_multiplier}× · {protocolName(g.protocol)}）
                </option>
              ))}
            </select>
          </Field>
        )}

        {source === 'custom' && (
          <div className="form-grid">
            <Field label="接口地址 (Base URL)">
              <input
                type="url"
                placeholder="https://api.deepseek.com/v1"
                value={baseUrl}
                onChange={e => setBaseUrl(e.target.value)}
              />
            </Field>
            <Field label="协议类型">
              <select value={protocol} onChange={e => setProtocol(e.target.value as ProtocolType)}>
                <option value="openai-responses">OpenAI / DeepSeek 兼容</option>
                <option value="anthropic-messages">Anthropic Messages</option>
                <option value="gemini-native">Gemini Native</option>
              </select>
            </Field>
          </div>
        )}

        <div className="form-grid">
          <Field label="使用模型" hint={modelChoices.length ? '可从下方快捷选择或手动输入模型名' : '填写该接口支持的模型名'}>
            <input
              type="text"
              placeholder={DEFAULT_ASSISTANT_MODEL}
              value={model}
              onChange={e => setModel(e.target.value)}
            />
          </Field>
          <Field label="调用接口格式" hint="默认自动识别（DeepSeek 走 Chat Completions，GPT 走 Responses）">
            <select value={wireApi} onChange={e => setWireApi(e.target.value as AssistantWireApi)}>
              <option value="auto">自动识别（推荐）</option>
              <option value="openai-completions">OpenAI Chat Completions (/v1/chat/completions)</option>
              <option value="openai-responses">OpenAI Responses (/v1/responses)</option>
              <option value="anthropic-messages">Anthropic Messages (/v1/messages)</option>
              <option value="gemini-native">Gemini GenerateContent (/v1beta)</option>
            </select>
          </Field>
        </div>

        {modelChoices.length > 0 && (
          <div className="model-chips">
            {modelChoices.slice(0, 12).map(item => (
              <button
                key={item}
                type="button"
                className={`model-chip${model === item ? ' selected' : ''}`}
                onClick={() => setModel(item)}
              >
                <code>{item}</code>
              </button>
            ))}
          </div>
        )}

        {source !== 'provider' && (
          <Field
            label="API 密钥（可选）"
            hint={
              source === 'custom'
                ? status.config.source === 'custom' && status.config.maskedKey
                  ? `已保存 ${status.config.maskedKey}，同域名留空保留原密钥`
                  : '自定义接口需填写对应 API 密钥'
                : status.resolved.maskedKey
                  ? `当前已就绪：${status.resolved.maskedKey}（留空继续复用）`
                  : '留空将自动复用或从已登录 PhuketAI 账号获取分组密钥'
            }
          >
            <input
              type="password"
              autoComplete="off"
              placeholder={status.resolved.maskedKey ? `${status.resolved.maskedKey} · 留空保留` : 'sk-...'}
              value={apiKey}
              onChange={e => setApiKey(e.target.value)}
            />
          </Field>
        )}

        {(source === 'auto-deepseek' || source === 'phuket-group') && s.authenticated && !apiKey.trim() && (
          <label className="inline muted">
            <input
              type="checkbox"
              checked={autoCreateKey}
              onChange={e => setAutoCreateKey(e.target.checked)}
            />
            <span>立即为该分组新建一条助手专用密钥（不勾选则优先复用已有密钥）</span>
          </label>
        )}
      </div>
      <div className="modal-footer">
        <Btn onClick={close}>取消</Btn>
        <Btn
          kind="primary"
          busy={pending === 'save-assistant'}
          disabled={
            (source === 'provider' && !providerId) ||
            (source === 'custom' && (!baseUrl.trim() || !model.trim()))
          }
          onClick={submit}
        >
          保存设置
        </Btn>
      </div>
    </Modal>
  );
}

export default function AssistantView() {
  const s = useStudio();
  const { notify, confirm } = useFeedback();
  const { pending, run } = useAction();
  const statusRes = useResource('assistant-status', api.assistantStatus);
  const directBypassRes = useResource('assistant-direct-bypass', signal =>
    api.directBypass({ refreshAdapters: false }, signal),
  );

  const [messages, setMessages] = useState<UiChatEntry[]>(loadSavedChat);
  const [draft, setDraft] = useState('');
  const [mode, setMode] = useState<'auto' | 'configure' | 'rescue'>('auto');
  const [settingsOpen, setSettingsOpen] = useState(false);
  const [rescueResult, setRescueResult] = useState<AssistantRescueResponse | null>(null);
  const [rescueHighlight, setRescueHighlight] = useState(false);
  const listEndRef = useRef<HTMLDivElement | null>(null);

  useEffect(() => {
    saveChat(messages);
    listEndRef.current?.scrollIntoView({ behavior: 'smooth', block: 'end' });
  }, [messages]);

  const status = statusRes.data;
  const resolved = status?.resolved ?? null;
  const sending = pending === 'chat';
  const rescuing = typeof pending === 'string' && pending.startsWith('rescue:');
  const bypassEnabled = directBypassRes.data?.config.enabled ?? false;

  function applyRefreshTopics(topics: string[]) {
    if (!topics.length) return;
    s.refreshAll();
    if (topics.includes('directBypass')) directBypassRes.reload();
    if (topics.includes('startupNetwork')) void s.readStartupNetwork().catch(() => {});
    statusRes.reload();
  }

  function sendPrompt(textInput?: string, overrideMode?: 'auto' | 'configure' | 'rescue') {
    const content = (textInput ?? draft).trim();
    if (!content || sending) return;
    const effectiveMode = overrideMode ?? mode;
    const userEntry: UiChatEntry = {
      id: `u_${Date.now()}_${Math.random().toString(36).slice(2, 7)}`,
      role: 'user',
      content,
      createdAt: new Date().toISOString(),
    };
    const nextHistory = [...messages, userEntry];
    setMessages(nextHistory);
    if (textInput === undefined) setDraft('');

    void run('chat', async () => {
      const payloadMessages: AssistantChatMessage[] = nextHistory.slice(-20).map(item => ({
        role: item.role,
        content: item.content,
      }));
      try {
        let res = await api.assistantChat({
          messages: payloadMessages,
          mode: effectiveMode,
          autoBindKey: true,
        });
        while (res.approval) {
          const { id, preview } = res.approval;
          const approved = await confirm('确认助手操作', preview, '确认执行');
          res = await api.assistantDecision({id, approved});
        }
        const assistantEntry: UiChatEntry = {
          id: `a_${Date.now()}_${Math.random().toString(36).slice(2, 7)}`,
          role: 'assistant',
          content: res.reply,
          steps: res.steps,
          changed: res.changed,
          modelUsed: res.modelUsed,
          sourceLabel: res.sourceLabel,
          rescueSuggested: res.rescueSuggested,
          errorCode: res.errorCode,
          createdAt: new Date().toISOString(),
        };
        setMessages(prev => [...prev, assistantEntry]);
        if (res.rescueSuggested) setRescueHighlight(true);
        if (res.changed) {
          applyRefreshTopics(res.refreshTopics);
          notify('AI 自动配置已生效', `已执行 ${res.steps.filter(st => st.mutated).length} 项配置修改并同步工作台。`);
        } else if (res.steps.some(st => st.tool === 'auto_bind_key' && st.ok)) {
          statusRes.reload();
        }
      } catch (err) {
        const msg = messageOf(err);
        setRescueHighlight(true);
        setMessages(prev => [
          ...prev,
          {
            id: `e_${Date.now()}`,
            role: 'assistant',
            content: `请求本地助手引擎失败：${msg}\n\n请先使用右侧「离线救急工具箱」一键排查本地代理与网络状态。`,
            rescueSuggested: true,
            errorCode: 'LOCAL_ERROR',
            createdAt: new Date().toISOString(),
          },
        ]);
      }
    });
  }

  function triggerRescue(action: AssistantRescueAction, appType?: AppType) {
    void run(`rescue:${action}`, async () => {
      const detail = action === 'switch_to_http'
        ? '将关闭本地代理的 OpenAI WebSocket 并同步 Codex 配置。现有 WS 连接会断开，请先等其他任务完成。分组、密钥和速度档位保持不变。'
        : RESCUE_ACTION_LABEL[action] + (appType ? ' · ' + appType : '');
      if (action !== 'diagnose_all' && !await confirm('确认救急操作', detail, '确认执行')) return;
      const res = await api.assistantRescue({ action, ...(appType ? { appType } : {}) });
      setRescueResult(res);
      setRescueHighlight(false);
      if (res.changed || res.refreshTopics.length) {
        applyRefreshTopics(res.refreshTopics);
      }
      notify(RESCUE_ACTION_LABEL[action], res.summary, !res.ok);
    });
  }

  function handleKeyDown(e: KeyboardEvent<HTMLTextAreaElement>) {
    if (e.key === 'Enter' && !e.shiftKey && !e.nativeEvent.isComposing) {
      e.preventDefault();
      sendPrompt();
    }
  }

  const readyTone = !resolved ? 'muted' : resolved.ready ? 'good' : resolved.canAutoBindPhuketKey ? 'amber' : 'bad';
  const readyLabel = !resolved
    ? '加载中'
    : resolved.ready
      ? '已就绪'
      : resolved.canAutoBindPhuketKey
        ? '发消息自动绑定'
        : '需配置模型';

  return (
    <div className="assistant-page">
      {/* Top Engine & Model Status Bar */}
      <section className="card assistant-topbar" aria-label="AI 助手模型配置">
        <div className="assistant-model-info">
          <Badge tone={readyTone} dot>{readyLabel}</Badge>
          <span className="assistant-engine-tag">内置轻量 Harness</span>
          <strong className="assistant-model-name">
            {resolved ? `${resolved.sourceLabel} · ${resolved.model}` : '正在读取助手状态…'}
          </strong>
          {resolved?.maskedKey && <code className="assistant-key-mask">{resolved.maskedKey}</code>}
        </div>
        <div className="actions">
          <Btn icon={Settings2} onClick={() => setSettingsOpen(true)} disabled={!status}>
            切换模型 / 分组
          </Btn>
          {messages.length > 0 && (
            <Btn icon={Trash2} kind="ghost" onClick={() => setMessages([])} disabled={sending}>
              清空对话
            </Btn>
          )}
        </div>
      </section>

      {resolved?.warning && (
        <div className="notice assistant-warning">
          <AlertTriangle size={15} />
          <span>{resolved.warning}</span>
          {!s.authenticated && !resolved.ready && (
            <Btn kind="secondary" onClick={() => s.setLogin(true)}>
              登录 PhuketAI
            </Btn>
          )}
        </div>
      )}

      {/* Main 2-Column Workbench: Chat + Always-Available Offline Rescue Toolbox */}
      <div className="assistant-grid">
        {/* Left: Conversational Auto-Config Harness */}
        <section className="card assistant-chat-card" aria-label="大白话自动配置对话">
          <div className="assistant-messages">
            {statusRes.loading && !status ? (
              <Skeleton rows={3} />
            ) : messages.length === 0 ? (
              <div className="assistant-welcome">
                <div className="assistant-welcome-head">
                  <span className="symbol-tile">
                    <Bot size={20} />
                  </span>
                  <div>
                    <h2>用大白话直接说，我帮你配好</h2>
                    <p className="muted">
                      默认使用 DeepSeek 分组（可在上方随时修改）。只读查询直接执行。写入配置或创建密钥前会先展示变更，等待你确认。
                    </p>
                  </div>
                </div>
                <div className="assistant-quick-grid">
                  {QUICK_PROMPTS.map(item => (
                    <button
                      key={item.label}
                      type="button"
                      className="assistant-quick-chip"
                      disabled={sending}
                      onClick={() => sendPrompt(item.prompt, item.mode)}
                    >
                      <Sparkles size={13} />
                      <span>{item.label}</span>
                    </button>
                  ))}
                </div>
              </div>
            ) : (
              messages.map(entry => (
                <article key={entry.id} className={`assistant-msg ${entry.role}`}>
                  <div className="assistant-msg-bubble">
                    {entry.role === 'assistant' && entry.steps && entry.steps.length > 0 && (
                      <StepsPanel
                        steps={entry.steps}
                        defaultOpen={Boolean(entry.changed || entry.steps.some(st => !st.ok))}
                      />
                    )}
                    {entry.role === 'user' ? (
                      <p className="assistant-user-text">{entry.content}</p>
                    ) : (
                      <FormattedReply text={entry.content} />
                    )}
                    {entry.role === 'assistant' && (
                      <footer className="assistant-msg-foot">
                        <span>
                          {entry.modelUsed ? `${entry.modelUsed}` : '本地引擎'}
                          {entry.sourceLabel ? ` · ${entry.sourceLabel}` : ''}
                        </span>
                        {entry.changed && <Badge tone="good">已自动同步配置</Badge>}
                        {entry.rescueSuggested && (
                          <div className="actions">
                            <Btn
                              icon={LifeBuoy}
                              busy={pending === 'rescue:diagnose_all'}
                              disabled={rescuing}
                              onClick={() => triggerRescue('diagnose_all')}
                            >
                              一键全面体检
                            </Btn>
                            <Btn
                              icon={Globe}
                              busy={pending === 'rescue:run_network_check'}
                              disabled={rescuing}
                              onClick={() => triggerRescue('run_network_check')}
                            >
                              双路测网与 DNS 检查
                            </Btn>
                            <Btn icon={Settings2} onClick={() => setSettingsOpen(true)}>
                              切换其他模型
                            </Btn>
                          </div>
                        )}
                      </footer>
                    )}
                  </div>
                </article>
              ))
            )}
            {sending && (
              <div className="assistant-thinking" role="status">
                <span className="dot good" />
                <span>内置轻量引擎正在检查配置并执行工具…</span>
              </div>
            )}
            <div ref={listEndRef} />
          </div>

          <div className="assistant-composer">
            <div className="assistant-composer-top">
              <Choices
                label="助手工作模式"
                value={mode}
                change={setMode}
                disabled={sending}
                items={[
                  ['auto', '智能'],
                  ['configure', '自动配置'],
                  ['rescue', '故障救急'],
                ]}
              />
              <span className="muted assistant-composer-hint">Enter 发送 · Shift+Enter 换行</span>
            </div>
            <div className="assistant-composer-row">
              <textarea
                rows={2}
                placeholder="直接用大白话描述需求，例如「帮我把 Codex 切到 Only astra，上下文设 500K，并开启代理」或「连不上 504 了帮我救急」…"
                value={draft}
                disabled={sending}
                onChange={e => setDraft(e.target.value)}
                onKeyDown={handleKeyDown}
              />
              <Btn
                kind="primary"
                icon={SendHorizontal}
                busy={sending}
                disabled={!draft.trim() || sending}
                onClick={() => sendPrompt()}
              >
                发送
              </Btn>
            </div>
          </div>
        </section>

        {/* Right: Zero-LLM Offline Emergency Rescue Toolbox */}
        <aside
          className={`card assistant-rescue-card${rescueHighlight ? ' highlighted' : ''}`}
          aria-label="离线救急工具箱"
        >
          <div className="assistant-rescue-head">
            <div className="inline">
              <ShieldAlert size={16} />
              <h3>离线救急工具箱</h3>
            </div>
            <Badge tone="muted">无需 AI</Badge>
          </div>
          <p className="muted assistant-rescue-desc">
            体检会检查代理、最近的请求和网络入口。修复后发一条短消息，确认模型能正常回复。
          </p>

          <div className="assistant-pulse">
            <div>
              <span>本地代理</span>
              <b>{s.proxy?.running ? `运行中 :${s.proxy.settings.port}` : '未启动'}</b>
            </div>
            <div>
              <span>网络直连</span>
              <b>{bypassEnabled ? '已开启' : '未开启'}</b>
            </div>
          </div>

          <div className="assistant-rescue-actions">
            <DiagnosticExport />
            <Btn
              kind="primary"
              icon={LifeBuoy}
              busy={pending === 'rescue:diagnose_all'}
              disabled={rescuing}
              onClick={() => triggerRescue('diagnose_all')}
            >
              一键全面体检
            </Btn>
            <Btn
              icon={Globe}
              busy={pending === 'rescue:run_network_check'}
              disabled={rescuing}
              onClick={() => triggerRescue('run_network_check')}
            >
              双路测网与 DNS 检查
            </Btn>
            <Btn
              icon={RefreshCw}
              busy={pending === (bypassEnabled ? 'rescue:disable_direct_bypass' : 'rescue:enable_direct_bypass')}
              disabled={rescuing}
              onClick={() => triggerRescue(bypassEnabled ? 'disable_direct_bypass' : 'enable_direct_bypass')}
            >
              {bypassEnabled ? '关闭直连 · 改走系统代理' : '开启网络直连（绕过代理）'}
            </Btn>
            <Btn
              icon={RefreshCw}
              busy={pending === 'rescue:restart_proxy'}
              disabled={rescuing}
              onClick={() => triggerRescue('restart_proxy')}
            >
              重启本地代理
            </Btn>
            <Btn
              icon={Unplug}
              busy={pending === 'rescue:disable_broken_takeover'}
              disabled={rescuing}
              onClick={() => triggerRescue('disable_broken_takeover')}
            >
              紧急解除代理接管
            </Btn>
            <Btn
              icon={RotateCcw}
              busy={pending === 'rescue:restore_latest_backup'}
              disabled={rescuing}
              onClick={() => triggerRescue('restore_latest_backup')}
            >
              恢复最近配置备份
            </Btn>
          </div>

          {rescueResult && (
            <div className="assistant-rescue-output">
              <div className="assistant-rescue-summary">
                <strong>{rescueResult.summary}</strong>
              </div>
              {rescueResult.findings.length > 0 && (
                <ul className="assistant-finding-list">
                  {rescueResult.findings.map((f: AssistantRescueFinding) => (
                    <li key={f.id} className={`finding-${f.severity}`}>
                      <div className="finding-head">
                        <b>{f.title}</b>
                      </div>
                      <p>{f.detail}</p>
                      {f.recommendedAction && (
                        <Btn
                          kind="secondary"
                          busy={pending === `rescue:${f.recommendedAction}`}
                          disabled={rescuing}
                          onClick={() => triggerRescue(f.recommendedAction!, f.recommendedAppType)}
                        >
                          {RESCUE_ACTION_LABEL[f.recommendedAction]}
                        </Btn>
                      )}
                    </li>
                  ))}
                </ul>
              )}
            </div>
          )}
        </aside>
      </div>

      {settingsOpen && status && (
        <AssistantSettingsModal
          status={status}
          close={() => setSettingsOpen(false)}
          onSaved={next => statusRes.replace(next)}
        />
      )}
    </div>
  );
}
