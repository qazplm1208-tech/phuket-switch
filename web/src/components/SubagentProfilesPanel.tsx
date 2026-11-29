import { useId, useState, type ReactNode } from 'react';
import { ChevronDown, ChevronUp, KeyRound, PlugZap, Plus, Trash2 } from 'lucide-react';
import { allowedGroupModels, MAX_SUBAGENT_CONTEXT_TOKENS, MIN_SUBAGENT_CONTEXT_TOKENS, MODEL_SLUG, providerModelNames } from '@shared/constants';
import { subagentProtocols, type SubagentStatus } from '@shared/types';
import { useStudio } from '../lib/studio';
import { activeGroupKeys, fallbacks, makeProfileId, maskOnly, MAX_PROFILES, newProfile, profileGroupDefaults, profileKeyPrompt, profileModels, profileProviderDefaults, profileSecretScope, protocols, resolvedEndpointPreview, savedProfile, type Draft, type ProfileDraft, type ProfileSecrets } from '../lib/subagent';
import { GroupPickers, ProviderPicker, SecretField, type PickerData } from './SubagentConfigPanel';
import { Badge, Btn, Choices, Field, IconBtn, Section, Toggle } from './ui';

const poolTitle = '跨分组多模型子代理池', overrideLabel = '允许模型自由选择模型与跨分组调度';
const sources = [['provider','已有供应商'], ['phuket-group','PhuketAI 分组'], ['manual','手动密钥']] as const;
interface Props {
  d: Draft; status: SubagentStatus; edit: (patch: Partial<Draft>) => void; pickers: PickerData; pending: string;
  secrets: ProfileSecrets; setSecret: (uid: string, secret: string) => void; test: (p: ProfileDraft) => void;
  testedUid?: string; result: ReactNode;
}
type Update = (patch: Partial<ProfileDraft>) => void;

function ModelCatalog({ p, suggestions, update }: { p: ProfileDraft; suggestions: string[]; update: Update }) {
  const [more, setMore] = useState(false), models = profileModels(p), current = p.model.trim();
  const options = [...new Set([...suggestions, ...models])].filter(m => MODEL_SLUG.test(m));
  function toggle(model: string) {
    const next = models.includes(model) ? models.filter(m => m !== model) : [...models, model];
    update({ modelsText: next.join(', ') });
  }
  return <div className="form-grid subagent-profile-models">
    <div><Field label="默认模型"><input className="mono" value={p.model} onChange={e => update({ model: e.target.value })} spellCheck={false} maxLength={256} /></Field>
      <div className="subagent-chips" role="group" aria-label="推荐模型">{options.slice(0, 6).map(m => <button type="button" className="subagent-chip mono" key={m} aria-pressed={current === m} onClick={() => update({ model: m })}>{m}</button>)}</div></div>
    <div><Field label="可选模型目录" hint="以逗号或换行分隔；目录始终包含默认模型。"><textarea className="mono" rows={2} spellCheck={false} value={p.modelsText} onChange={e => update({ modelsText: e.target.value })} /></Field>
      <div className="subagent-chips" role="group" aria-label="目录模型">{(more ? options : options.slice(0, 6)).map(m => <button type="button" className="subagent-chip mono" key={m} disabled={current === m} aria-pressed={models.includes(m)} onClick={() => toggle(m)}>{m}</button>)}
        {options.length > 6 && <Btn kind="ghost" icon={more ? ChevronUp : ChevronDown} aria-expanded={more} onClick={() => setMore(!more)}>{more ? '收起目录' : `更多（${options.length - 6}）`}</Btn>}</div></div>
  </div>;
}

function ProfileCard({ p, props, expanded, expand }: { p: ProfileDraft; props: Props; expanded: boolean; expand: () => void }) {
  const { d, status, pickers, pending, edit, test } = props, studio = useStudio(), providers = studio.providers.data ?? [];
  const bodyId = useId(), busy = !!pending, name = p.name.trim() || '未命名分组';
  const provider = providers.find(v => v.id === p.providerId), group = pickers.groups.find(g => String(g.id) === p.groupId);
  const prompt = profileKeyPrompt(p, status, provider), saved = savedProfile(p, status), secret = props.secrets[p.uid] ?? '';
  const setSecret = (v: string) => props.setSecret(p.uid, v);
  const update: Update = patch => edit({ profiles: d.profiles.map(row => row.uid === p.uid ? { ...row, ...patch } : row) });
  function preset(name: string, patch: Partial<ProfileDraft>) {
    const oldName = p.source === 'provider' ? provider?.name : p.source === 'phuket-group' ? group?.name : '';
    const ids = d.profiles.filter(row => row.uid !== p.uid).map(row => row.id);
    update({ ...patch, ...(!p.isSaved && (!p.name || p.name === oldName?.slice(0, 80)) ? { name: name.slice(0, 80) } : {}),
      ...(!p.isSaved && p.id === makeProfileId(oldName ?? '', ids) ? { id: makeProfileId(name, ids) } : {}) });
  }
  function changeSource(source: ProfileDraft['source']) {
    if (source === p.source) return;
    const v = provider ?? providers[0], g = group ?? pickers.groups[0];
    if (source === 'provider' && v) preset(v.name, profileProviderDefaults(v));
    else if (source === 'phuket-group' && g) preset(g.name, profileGroupDefaults(g));
    else update({ source });
  }
  const models = profileModels(p), endpoint = resolvedEndpointPreview(p.baseUrl, p.protocol, p.model);
  const catalog = !prompt && p.source === 'provider' && provider ? providerModelNames(provider) : !prompt && p.source === 'phuket-group' ? allowedGroupModels(group) : [];
  const groupKey = activeGroupKeys(pickers.allKeys, p.groupId).find(k => p.keyChoice === `key:${k.id}`);
  const keyLabel = prompt || (p.source === 'manual' && p.manual === 'new') ? (secret ? '••••' : '待填写密钥')
    : p.source === 'provider' ? maskOnly(provider?.maskedKey) || '未配置密钥'
    : p.source === 'manual' ? maskOnly(p.maskedKey) || '未配置密钥'
    : p.keyChoice === 'auto' ? '自动密钥' : p.keyChoice === 'create' ? '新建密钥' : maskOnly(groupKey?.key_display) || '已选分组密钥';
  return <li className="subagent-profile-card">
    <div className="subagent-profile-head">
      <Toggle label={`启用 ${name}`} on={p.enabled} change={() => update({ enabled: !p.enabled })} disabled={busy} />
      <div className="subagent-profile-info"><b>{name}</b><div className="tags">
        <Badge tone="blue"><code>profile="{p.id}"</code></Badge><Badge>{protocols[p.protocol][0]}</Badge>
        {p.model && <Badge><code>{p.model}</code></Badge>}<small>共 {models.length} 个模型</small>
        <small className="subagent-profile-key"><KeyRound size={12} aria-hidden="true"/>{keyLabel}</small>
      </div></div>
      <div className="actions subagent-profile-actions">
        <Btn kind="ghost" icon={PlugZap} disabled={busy || !saved} busy={pending === `test:${p.uid}`} title={saved ? '验证已保存的上游配置' : '部署此分组后可验证上游'} onClick={() => test(p)}>验证上游</Btn>
        <IconBtn icon={expanded ? ChevronUp : ChevronDown} label={`${expanded ? '收起' : '展开'} ${name}`} aria-expanded={expanded} aria-controls={bodyId} onClick={expand} />
        <IconBtn icon={Trash2} className="danger-hover" label={`删除 ${name}`} disabled={busy} onClick={() => edit({ profiles: d.profiles.filter(row => row.uid !== p.uid) })} />
      </div>
    </div>
    {expanded && <fieldset className="subagent-fields subagent-profile-body" id={bodyId} aria-label={`${name} 分组配置`} disabled={busy}>
      <div className="form-grid">
        <Field label="分组标识 (profile ID)"><input className="mono" value={p.id} maxLength={64} spellCheck={false} onChange={e => update({ id: e.target.value })} /></Field>
        <Field label="显示名称"><input value={p.name} maxLength={80} onChange={e => update({ name: e.target.value })} /></Field>
      </div>
      <div className="subagent-source"><span className="subagent-label">凭据来源</span><Choices label="分组凭据来源" items={sources} value={p.source} change={changeSource} disabled={busy} /></div>
      {p.source === 'provider' && <ProviderPicker id={p.providerId} select={v => preset(v.name, profileProviderDefaults(v))} />}
      {p.source === 'phuket-group' && <GroupPickers data={pickers} d={p} select={g => preset(g.name, profileGroupDefaults(g))} keyChange={keyChoice => update({ keyChoice })} />}
      {p.source === 'manual' && <div className="form-grid">
        <Field label="凭据选择"><select value={p.manual} onChange={e => update({ manual: e.target.value as ProfileDraft['manual'] })}>
          <option value="saved" disabled={!saved?.maskedKey}>沿用已保存密钥{p.maskedKey ? ` · ${maskOnly(p.maskedKey)}` : '（未配置）'}</option><option value="new">输入新的 API 密钥</option>
        </select></Field>
        {p.manual === 'new' && <SecretField key={profileSecretScope(p)} label="分组 API 密钥" secret={secret} setSecret={setSecret} />}
      </div>}
      <div className="form-grid">
        <Field label="接口协议"><select value={p.protocol} onChange={e => update({ protocol: e.target.value as ProfileDraft['protocol'] })}>{subagentProtocols.map(v => <option value={v} key={v}>{protocols[v][0]} ({protocols[v][1]})</option>)}</select></Field>
        <div className="subagent-endpoint"><Field label="接口 Base URL"><input className="mono" inputMode="url" spellCheck={false} maxLength={4096} value={p.baseUrl} onChange={e => update({ baseUrl: e.target.value })} /></Field>
          {endpoint && <small>实际请求：<code>{endpoint}</code></small>}
          {prompt && <div className="subagent-origin-key"><SecretField key={profileSecretScope(p)} label="分组新密钥" hint={prompt} secret={secret} setSecret={setSecret} /></div>}
        </div>
      </div>
      <ModelCatalog p={p} suggestions={catalog.length ? catalog : fallbacks[p.protocol]} update={update} />
      <div className="form-grid">
        <Field label="默认推理强度"><select value={p.reasoningEffort} onChange={e => update({ reasoningEffort: e.target.value as ProfileDraft['reasoningEffort'] })}>{['max','xhigh','high','medium','low','none'].map(v => <option key={v}>{v}</option>)}</select></Field>
        <div><Field label="上下文上限（词元）"><input type="number" min={MIN_SUBAGENT_CONTEXT_TOKENS} max={MAX_SUBAGENT_CONTEXT_TOKENS} step={1} value={p.context} onChange={e => update({ context: e.target.value })} /></Field>
          <div className="subagent-chips" role="group" aria-label="上下文预设">{[200, 272, 400, 1000].map(k => <button type="button" className="subagent-chip" key={k} aria-pressed={+p.context === k * 1000} onClick={() => update({ context: String(k * 1000) })}>{k === 1000 ? '1M' : `${k}K`}</button>)}</div></div>
      </div>
      <Field label="用途说明（给主模型参考，可选）"><input value={p.notes} maxLength={200} placeholder="代码审查、前端界面与长文分析" onChange={e => update({ notes: e.target.value })} /></Field>
    </fieldset>}
    {props.testedUid === p.uid && props.result}
  </li>;
}

export default function SubagentProfilesPanel(props: Props) {
  const { d, edit, pickers, pending } = props, studio = useStudio(), [expanded, setExpanded] = useState<string | null>(null);
  const enabled = d.profiles.filter(p => p.enabled).length, full = !!pending || d.profiles.length >= MAX_PROFILES;
  const nextGroup = pickers.groups.find(g => !d.profiles.some(p => p.source === 'phuket-group' && p.groupId === String(g.id)));
  const nextProvider = studio.providers.data?.find(v => !d.profiles.some(p => p.source === 'provider' && p.providerId === v.id));
  function add(name?: string, defaults?: Partial<ProfileDraft>) {
    const p = { ...newProfile(d, name), ...defaults };
    edit({ profiles: [...d.profiles, p] }); setExpanded(p.uid);
  }
  return <section className="card padded subagent-panel subagent-profiles" aria-label={poolTitle}>
    <Section title={poolTitle} actions={<Badge>{d.profiles.length ? `已启用 ${enabled} / ${d.profiles.length} 个扩展分组` : '可添加多个分组并行调用'}</Badge>} />
    <div className="subagent-pool-mode">
      <div className="spread"><div><b>{overrideLabel}</b><small className="subagent-path">ASTRA_ALLOW_MODEL_OVERRIDE</small></div>
        <Toggle label={overrideLabel} on={d.allowModelOverride} disabled={!!pending} change={() => edit({ allowModelOverride: !d.allowModelOverride })} /></div>
      <small>开启后，主模型可通过 <code>astra_list_profiles</code> 查看所有分组与可选模型，按任务自由传入 <code>model</code> 或 <code>profile</code>，并同时并行调度多个跨分组子代理。</small>
    </div>
    <div className="actions subagent-profile-add">
      <Btn icon={Plus} disabled={full || (!!studio.session?.authenticated && !nextGroup)} onClick={() => { if (!studio.session?.authenticated) studio.setLogin(true); else if (nextGroup) add(nextGroup.name, profileGroupDefaults(nextGroup)); }}>从 PhuketAI 分组添加</Btn>
      <Btn icon={Plus} disabled={full || !nextProvider} onClick={() => nextProvider && add(nextProvider.name, profileProviderDefaults(nextProvider))}>从已有供应商添加</Btn>
      <Btn icon={Plus} disabled={full} onClick={() => add()}>手动自定义分组</Btn>
    </div>
    {!!d.profiles.length && <ul className="subagent-profile-list">{d.profiles.map(p => <ProfileCard key={p.uid} p={p} props={props} expanded={expanded === p.uid} expand={() => setExpanded(expanded === p.uid ? null : p.uid)} />)}</ul>}
  </section>;
}
