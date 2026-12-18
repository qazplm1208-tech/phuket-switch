import { useEffect, useMemo, useState } from 'react';
import { Copy, Image as ImageIcon, RefreshCw, Trash2 } from 'lucide-react';
import { DEFAULT_PROXY_SETTINGS, sortModelsNewestFirst } from '@shared/constants';
import type { ApplyImagePromptRequest, ImagePromptTarget } from '@shared/types';
import { api } from '../api/client';
import { copyText, useAction, useFeedback } from '../lib/feedback';
import { systemNote, time, num } from '../lib/display';
import { useResource } from '../lib/resource';
import { useStudio } from '../lib/studio';
import { Badge, Btn, Disclosure, Field, IconBtn, Notice, Section, Skeleton } from './ui';

type KeyChoice = '__auto__' | '__create__' | '__saved__' | '__manual__' | `key:${number}`;
type TargetState = Record<ImagePromptTarget, boolean>;
const targetOptions = [
  { id: 'claude', name: 'Claude Code 提示词', choice: 'Claude Code 系统提示词', path: '~/.claude/CLAUDE.md' },
  { id: 'codex', name: 'Codex 提示词（备选）', choice: 'Codex 系统提示词（旧版脚本备选）', path: '~/.codex/AGENTS.md' },
] as const;
function preferredModel(models: string[], saved?: string | null) {
  return (saved && models.includes(saved) ? saved : undefined) ??
    (models.includes('gpt-image-2') ? 'gpt-image-2' : models[0] ?? '');
}
export default function ImagePromptPanel() {
  const s = useStudio(),
    { notify, confirm } = useFeedback(),
    { pending, run } = useAction();
  const status = useResource(`image-prompt:${s.identity}`, api.imagePrompt);
  const groups = useResource(`image-prompt-groups:${s.identity}`, api.groups);
  const logged = !!s.session?.authenticated;
  const keys = useResource(
    logged ? `image-prompt-keys:${s.identity}` : null,
    (signal) => api.keys({ page: 1, pageSize: 100 }, signal),
  );
  const config = status.data?.config;
  const liveTargets = status.data?.liveTargets;
  const imageGroups = (groups.data?.groups ?? []).filter((g) => g.adapterCategory === 'image_prompt');
  const imageGroupIds = imageGroups.map((g) => g.id).join(',');
  const [groupId, setGroupId] = useState<number | null>(null),
    [defaultModel, setDefaultModel] = useState(''),
    [selectedModels, setSelectedModels] = useState<string[]>([]),
    [codexNative, setCodexNative] = useState(true),
    [targetState, setTargetState] = useState<TargetState>({ codex: false, claude: false }),
    [customInstructions, setCustomInstructions] = useState(''),
    [keyChoice, setKeyChoice] = useState<KeyChoice>('__auto__'),
    [manualKey, setManualKey] = useState('');
  const savedGroupId = config?.groupId ?? null;
  useEffect(() => {
    const next = imageGroups.find((g) => g.id === savedGroupId)?.id ?? imageGroups[0]?.id ?? null;
    setGroupId((old) => (old != null && imageGroups.some((g) => g.id === old) ? old : next));
  }, [imageGroupIds, savedGroupId]);
  const activeGroup = imageGroups.find((g) => g.id === groupId) ?? imageGroups[0];
  const modelNames = useMemo(() => {
    const names = activeGroup?.models
      .filter((m) => m.operating_access?.allowed !== false)
      .map((m) => m.name) ?? [];
    return sortModelsNewestFirst(names.length ? names : ['gpt-image-2']);
  }, [activeGroup]);
  const modelKey = modelNames.join('\u0000');
  const savedModelsKey = (config?.models ?? []).join('\u0000');
  const savedDefaultModel = config?.defaultModel ?? '';
  useEffect(() => {
    setDefaultModel(preferredModel(modelNames, savedDefaultModel));
  }, [modelKey, savedDefaultModel]);
  useEffect(() => {
    const preferred = preferredModel(modelNames, savedDefaultModel);
    const saved = config?.models ?? [];
    const next = saved.length ? modelNames.filter((model) => saved.includes(model)) : [...modelNames];
    if (preferred && !next.includes(preferred)) next.push(preferred);
    setSelectedModels(next.length ? next : modelNames);
  }, [modelKey, savedDefaultModel, savedModelsKey]);
  const native = status.data?.codexNative;
  const configured = Boolean(config?.updatedAt || config?.enabled);
  useEffect(() => {
    setCodexNative(!configured || Boolean(native?.enabled));
    setTargetState({ codex: Boolean(liveTargets?.codex.injected), claude: Boolean(liveTargets?.claude.injected) });
  }, [configured, config?.updatedAt, native?.enabled, liveTargets?.codex.injected, liveTargets?.claude.injected]);
  useEffect(() => {
    setCustomInstructions(config?.customInstructions ?? '');
  }, [config?.customInstructions]);
  const maskedKey = config?.maskedKey ?? '';
  useEffect(() => {
    setKeyChoice(logged ? '__auto__' : maskedKey ? '__saved__' : '__manual__');
  }, [logged, maskedKey]);
  const activeKeys = (keys.data?.items ?? []).filter(
    (key) =>
      key.status === 'active' &&
      activeGroup != null &&
      (key.group_id === activeGroup.id || key.group?.id === activeGroup.id),
  );
  const fallbackKeyChoice: KeyChoice = logged ? '__auto__' : maskedKey ? '__saved__' : '__manual__';
  const selectedKeyChoice: KeyChoice =
    keyChoice.startsWith('key:') && !activeKeys.some((key) => `key:${key.id}` === keyChoice)
      ? fallbackKeyChoice
      : keyChoice;
  const selectedTargets = targetOptions.filter(({ id }) => targetState[id]).map(({ id }) => id);
  const injectedTargets = targetOptions.filter(({ id }) => liveTargets?.[id].injected).map(({ id }) => id);
  const nativeConfigured = Boolean(native?.enabled || native?.configuredInCodex);
  const canRemove = nativeConfigured || injectedTargets.length > 0;
  const hasChat = Boolean(s.overview.data?.currentProviders.some(p => p.appType === 'codex'));
  const proxySettings = s.proxy?.settings ?? DEFAULT_PROXY_SETTINGS;
  const proxyEndpoint = native?.proxyBaseUrl ?? `http://${proxySettings.host}:${proxySettings.port}/v1`;
  const nativeOnly = codexNative && selectedTargets.length === 0;
  const manualMissing = selectedKeyChoice === '__manual__' && !manualKey.trim();
  const canApply =
    !!activeGroup &&
    !!defaultModel &&
    selectedModels.length > 0 &&
    (codexNative || selectedTargets.length > 0) &&
    (!codexNative || hasChat) &&
    !manualMissing;
  const keyName = config?.keyName && maskedKey ? `${config.keyName} · ${maskedKey}` : maskedKey || '未配置';
  function reloadAll() {
    status.reload();
    groups.reload();
    keys.reload();
  }
  function toggleModel(model: string) {
    setSelectedModels((old) => {
      if (model === defaultModel) return old.includes(model) ? old : [...old, model];
      return old.includes(model) ? old.filter((item) => item !== model) : [...old, model];
    });
  }
  async function apply() {
    if (!activeGroup || !canApply) return;
    const body: ApplyImagePromptRequest = {
      groupId: activeGroup.id,
      defaultModel,
      models: modelNames.filter((model) => selectedModels.includes(model)),
      codexNative,
      targets: selectedTargets,
      customInstructions: customInstructions.trim(),
    };
    if (selectedKeyChoice === '__create__') body.autoCreatePhuketKey = true;
    else if (selectedKeyChoice === '__manual__') body.apiKey = manualKey.trim();
    else if (selectedKeyChoice.startsWith('key:')) body.phuketKeyId = Number(selectedKeyChoice.slice(4));
    const out = await api.applyImagePrompt(body);
    status.replace(out.status);
    setManualKey('');
    s.refreshAll();
    reloadAll();
    notify('已应用生图适配', systemNote(out.system));
  }
  async function remove() {
    if (!canRemove) return;
    if (!(await confirm('移除生图适配？', '移除 Codex 原生生图配置与已写入的生图提示词区块，保留其他提示词、对话代理接管与已保存的密钥。', '移除'))) return;
    const out = await api.removeImagePrompt({ targets: injectedTargets, removeCodexNative: nativeConfigured });
    status.replace(out.status);
    s.refreshAll();
    reloadAll();
    notify('已移除生图适配', systemNote(out.system));
  }
  const legacyPreview = (
    <>
      <div className="spread image-prompt-card-heading">
        <p>提示词仅包含本地代理地址。</p>
        <Btn icon={Copy} disabled={!status.data?.previewMarkdown} onClick={() => void copyText(status.data?.previewMarkdown ?? '', notify)}>复制预览</Btn>
      </div>
      <pre className="skill-preview mono">{status.data?.previewMarkdown || '暂无预览内容。'}</pre>
      <p className="footnote">使用前请开启本地代理。由代理提供密钥，提示词不含密钥。旧版若写入过明文密钥，请在平台轮换。</p>
    </>
  );
  const loading = (status.loading && !status.data) || (groups.loading && !groups.data);
  return (
    <div className="image-prompt-panel stack">
      <Section
        title="生图模型适配（Codex 原生接入）"
        actions={<IconBtn icon={RefreshCw} label="刷新生图适配状态" onClick={reloadAll} />}
      />
      <p className="image-prompt-intro">
        Codex CLI 和桌面端通过本地代理的 <code>/v1/images/generations</code> 与 <code>/v1/images/edits</code> 调用内置 <code>image_gen</code>。
        图片在对话中预览，并保存到 <code>~/.codex/generated_images/</code>；无需脚本，也无需在提示词中写入密钥。Claude Code 仍可使用系统提示词。
      </p>
      {status.error && <Notice retry={status.reload}>{status.error}</Notice>}
      {groups.error && <Notice retry={groups.reload}>{groups.error}</Notice>}
      {logged && keys.error && <Notice retry={keys.reload}>{keys.error}</Notice>}
      {loading ? (
        <Skeleton rows={3} />
      ) : (
        <>
          {status.data && (
            <section className="card padded image-prompt-status">
              <div className="image-prompt-status-targets">
                <div className="image-prompt-status-target">
                  <div className="spread">
                    <b>Codex 原生接入</b>
                    <Badge dot tone={native?.ready ? 'good' : nativeConfigured ? 'amber' : 'muted'}>
                      {native?.ready ? '已原生接入' : nativeConfigured ? '待同步代理' : '未接入'}
                    </Badge>
                  </div>
                  <code className="image-prompt-path" title={native?.configPath}>~/.codex/config.toml</code>
                  <code className="image-prompt-path">{proxyEndpoint.replace(/^https?:\/\//, '')}/images/*</code>
                </div>
                {targetOptions.map(({ id, name, path }) => {
                  const injected = liveTargets?.[id].injected ?? false;
                  return (
                    <div className="image-prompt-status-target" key={id}>
                      <div className="spread">
                        <b>{name}</b>
                        <Badge dot tone={injected ? 'good' : 'muted'}>
                          {injected ? '已写入' : '未写入'}
                        </Badge>
                      </div>
                      <code className="image-prompt-path" title={liveTargets?.[id].path}>{path}</code>
                    </div>
                  );
                })}
              </div>
              <div className="image-prompt-status-meta">
                <span>
                  生图密钥 <b className="mono">{keyName}</b>
                </span>
                <span>
                  默认生图模型 <b className="mono">{config?.defaultModel || '未配置'}</b>
                </span>
                <span>
                  最近更新 <b>{time(config?.updatedAt, true)}</b>
                </span>
              </div>
            </section>
          )}
          {codexNative && s.overview.data && !hasChat && (
            <Notice>
              原生生图需要一个已激活的 Codex 对话供应商。{' '}
              <Btn onClick={() => s.selectClient('codex')}>去激活 Codex 供应商</Btn>
            </Notice>
          )}
          {!logged && (
            <Notice>
              登录 PhuketAI 后可自动获取或新建生图密钥；未登录时仍可沿用已保存密钥或手动填写。{' '}
              <Btn kind="secondary" onClick={() => s.setLogin(true)}>
                登录 PhuketAI
              </Btn>
            </Notice>
          )}
          {!groups.loading && !imageGroups.length && (
            <Notice retry={groups.reload}>暂未获取到生图-image 分组，刷新后重试。</Notice>
          )}
          <section className="card padded image-prompt-config">
            <div className="image-prompt-card-heading">
              <div>
                <h3>配置生图适配</h3>
                <p>生图分组与对话供应商分别使用自己的密钥。</p>
              </div>
              {activeGroup && <Badge tone="blue">{activeGroup.name}</Badge>}
            </div>
            <div className="form-grid">
              <Field label="生图分组">
                {imageGroups.length > 1 ? (
                  <select value={activeGroup?.id ?? ''} onChange={(event) => setGroupId(Number(event.target.value))}>
                    {imageGroups.map((group) => (
                      <option value={group.id} key={group.id}>
                        {group.name} · {num(group.rate_multiplier)}× · {group.models.length} 个模型
                      </option>
                    ))}
                  </select>
                ) : (
                  <div className="image-prompt-static-select">
                    {activeGroup ? `${activeGroup.name} · ${num(activeGroup.rate_multiplier)}× · ${activeGroup.models.length} 个模型` : '暂无生图分组'}
                  </div>
                )}
              </Field>
              <Field label="生图 API 密钥">
                <select value={selectedKeyChoice} onChange={(event) => setKeyChoice(event.target.value as KeyChoice)}>
                  {logged && (
                    <option value="__auto__">
                      {activeKeys[0]
                        ? `自动获取生图密钥（优先复用已有「${activeKeys[0].name}」，无则自动新建）`
                        : '自动获取生图密钥（自动为生图分组新建）'}
                    </option>
                  )}
                  {logged &&
                    activeKeys.map((key) => (
                      <option value={`key:${key.id}`} key={key.id}>
                        已有密钥 · {key.name}（{key.key_display}）
                      </option>
                    ))}
                  {logged && <option value="__create__">新建生图分组 API 密钥（自动创建）</option>}
                  {!logged && maskedKey && <option value="__saved__">沿用已保存密钥（{maskedKey}）</option>}
                  <option value="__manual__">手动填写 API 密钥…</option>
                </select>
                {selectedKeyChoice === '__manual__' && (
                  <input
                    type="password"
                    value={manualKey}
                    onChange={(event) => setManualKey(event.target.value)}
                    placeholder="输入 OpenAI 兼容生图 API 密钥"
                    autoComplete="off"
                  />
                )}
              </Field>
            </div>
            <div className="form-grid">
              <Field label="默认生图模型" hint="Codex 原生调用 image_gen 时会自动映射为此模型">
                <select value={defaultModel} onChange={(event) => {
                  const model = event.target.value;
                  setDefaultModel(model);
                  setSelectedModels((old) => (old.includes(model) ? old : [...old, model]));
                }}>
                  {modelNames.map((model) => (
                    <option value={model} key={model}>
                      {model}
                    </option>
                  ))}
                </select>
              </Field>
              <div className="image-prompt-model-count">
                <span>已选生图模型</span>
                <b>{selectedModels.length} / {modelNames.length}</b>
              </div>
            </div>
            <fieldset className="image-prompt-model-fieldset">
              <legend>可选生图模型</legend>
              <div className="model-chips">
                {modelNames.map((model) => {
                  const selected = selectedModels.includes(model);
                  const isDefault = model === defaultModel;
                  return (
                    <button
                      type="button"
                      className={`model-chip ${selected ? 'selected' : ''}`}
                      aria-pressed={selected}
                      key={model}
                      onClick={() => toggleModel(model)}
                    >
                      <code>{model}</code>
                      {isDefault && <Badge tone="blue">默认</Badge>}
                    </button>
                  );
                })}
              </div>
            </fieldset>
            <fieldset className="image-prompt-targets">
              <legend>接入方式</legend>
              <label>
                <input type="checkbox" checked={codexNative} onChange={({ target: { checked } }) => {
                  setCodexNative(checked);
                  if (checked) setTargetState(old => ({ ...old, codex: false }));
                }} />
                <span><b>Codex 原生接入（推荐）</b><code className="image-prompt-path">~/.codex/config.toml</code></span>
              </label>
              {targetOptions.map(({ id, choice, path }) => (
                <label key={id}>
                  <input type="checkbox" checked={targetState[id]}
                    onChange={({ target: { checked } }) => setTargetState(old => ({ ...old, [id]: checked }))} />
                  <span><b>{choice}</b><code className="image-prompt-path" title={liveTargets?.[id].path}>{path}</code></span>
                </label>
              ))}
            </fieldset>
            <p className="footnote">
              {codexNative ? '原生接入会启动本地代理并接管 Codex；除非同时勾选旧版脚本，否则将清理 AGENTS.md 中的旧生图区块。' : '系统提示词只更新带标记的生图区块，保留文件中的其他内容。'}
            </p>
            {selectedTargets.length > 0 && <Disclosure title="系统提示词补充要求（可选）">
              <Field label="补充要求">
                <textarea
                  value={customInstructions}
                  onChange={(event) => setCustomInstructions(event.target.value)}
                  placeholder="例如：生成图片默认保存到 ./assets/images/ 目录"
                />
              </Field>
            </Disclosure>}
            <div className="actions image-prompt-actions">
              <Btn
                kind="primary"
                icon={ImageIcon}
                busy={pending === 'apply'}
                disabled={!canApply || !!pending}
                onClick={() => void run('apply', apply)}
              >
                {codexNative ? '应用 Codex 原生生图' : '应用生图适配'}
              </Btn>
              {canRemove && (
                <Btn
                  kind="ghost"
                  className="danger-hover"
                  icon={Trash2}
                  busy={pending === 'remove'}
                  disabled={!!pending}
                  onClick={() => void run('remove', remove)}
                >
                  移除生图适配
                </Btn>
              )}
            </div>
          </section>
          <section className="card padded image-prompt-preview">
            <h3>{nativeOnly ? 'Codex 原生配置预览' : '生图系统提示词预览'}</h3>
            {nativeOnly ? (
              <>
                <pre className="image-prompt-native-preview">{`[features]\nimage_generation = true\n\n[model_providers.custom.http_headers]\nx-openai-actor-authorization = "[本地标记]"\n\nPOST ${proxyEndpoint}/images/generations → ${defaultModel}\nPOST ${proxyEndpoint}/images/edits → ${defaultModel}`}</pre>
                <Disclosure title="系统提示词预览（Claude Code / 旧版脚本）">{legacyPreview}</Disclosure>
              </>
            ) : legacyPreview}
          </section>
        </>
      )}
    </div>
  );
}
