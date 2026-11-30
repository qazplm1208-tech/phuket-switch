import { useId, useRef, useState } from 'react';
import { ArrowRight, Plus, Trash2, X } from 'lucide-react';
import type { HarnessProfileSummary } from '@shared/types';
import { safePreview, validNoteKey } from '../lib/harness';
import { protocols } from '../lib/subagent';
import { useStudio } from '../lib/studio';
import { Badge, Btn, Field, IconBtn, Section } from './ui';

const placeholder = '留空即可；例如“擅长复杂前端架构 / 便宜快跑 / GPT 拒绝的任务交给它”';
export default function HarnessModelsPanel({ profiles, modelNotes, change, busy }: {
  profiles: HarnessProfileSummary[]; modelNotes: Record<string, string>; change: (notes: Record<string, string>) => void; busy: boolean;
}) {
  const { navigate } = useStudio(), listId = useId();
  const [model, setModel] = useState<string | null>(null), picker = useRef<HTMLInputElement>(null), editor = useRef<HTMLInputElement>(null);
  const profileIds = new Set(profiles.map(p => p.id)), extras = Object.keys(modelNotes).filter(id => !profileIds.has(id));
  const models = [...new Set(profiles.flatMap(p => [p.model, ...p.models]))];
  const issue = !model ? '' : !validNoteKey(model) ? '请输入有效的模型标识。' : profileIds.has(model) ? '此标识属于分组，请在对应分组填写说明。' : '';
  const note = (id: string) => Object.hasOwn(modelNotes, id) ? modelNotes[id] : '';
  function setNote(id: string, value: string) {
    if (!validNoteKey(id)) return;
    const next = { ...modelNotes };
    if (value) next[id] = value; else delete next[id];
    change(next);
  }
  function selectModel(id: string) {
    setModel(id);
    requestAnimationFrame(() => (id && !editor.current?.disabled ? editor : picker).current?.focus());
  }
  return <section className="harness-panel subagent-panel harness-models" aria-label="可用模型与说明">
    <Section title="可用模型与说明" actions={<Btn kind="ghost" icon={ArrowRight} disabled={busy} onClick={() => navigate('/subagent')}>前往「子代理」管理分组</Btn>} />
    <p className="harness-muted">主代理会按实际任务动态命名子代理、分配独立工作区与运行器，并从以下分组和模型中自由选择；每项最多可填写一段简短说明（完全可选，留空即可）。</p>
    <ul className="harness-profile-list">{profiles.map(p => {
      const choices = [...new Set([p.model, ...p.models])];
      return <li key={p.id} aria-label={`${p.name} · ${p.id}`}>
        <div><div className="tags"><b>{p.name}</b><Badge tone="blue"><code>{p.id}</code></Badge><Badge>{protocols[p.protocol][0]}</Badge></div>
          <div className="subagent-chips" role="group" aria-label={`${p.name} 可选模型`}>{choices.slice(0, 8).map(id => <button type="button" className="subagent-chip mono" key={id}
            title={`查看或补充 ${id} 的说明`} aria-pressed={id === model} disabled={busy} onClick={() => selectModel(id)}>{id === p.model && '默认 · '}{id}</button>)}
            {choices.length > 8 && <Badge>+{choices.length - 8}</Badge>}
          </div>
        </div>
        <Field label="模型/分组说明（可选）"><input maxLength={200} disabled={busy || !validNoteKey(p.id)} value={note(p.id)} placeholder={p.notes ? safePreview(p.notes) : placeholder} onChange={e => setNote(p.id, e.target.value)} /></Field>
      </li>;
    })}</ul>
    {!profiles.some(p => p.protocol === 'anthropic-messages') && <p className="harness-muted">如需让子代理调用 Claude 模型或 Claude Code 运行器，可在「子代理」页添加 Claude / Anthropic 分组。</p>}
    <div className="tags">{extras.map(id => <button type="button" className="subagent-chip mono" key={id} disabled={busy} aria-pressed={id === model} onClick={() => selectModel(id)}>{id}</button>)}
      <Btn kind="ghost" icon={Plus} disabled={busy} onClick={() => selectModel('')}>补充指定单个模型说明</Btn>
    </div>
    {model !== null && <div className="harness-model-note" role="group" aria-label="指定模型说明">
      <Field label="模型标识" hint={issue}><input ref={picker} className="mono" list={listId} maxLength={256} spellCheck={false} disabled={busy} value={model} aria-invalid={!!issue} onChange={e => setModel(e.target.value)} /></Field>
      <datalist id={listId}>{models.filter(id => !profileIds.has(id)).map(id => <option key={id} value={id} />)}</datalist>
      <Field label="单个模型说明（可选）"><input ref={editor} maxLength={200} disabled={busy || !model || !!issue} placeholder="留空即可" value={issue ? '' : note(model)} onChange={e => setNote(model, e.target.value)} /></Field>
      <div className="actions"><IconBtn icon={Trash2} label="删除单个模型说明" disabled={busy || !!issue || !Object.hasOwn(modelNotes, model)} onClick={() => { setNote(model, ''); setModel(null); }} />
        <IconBtn icon={X} label="收起单个模型说明" disabled={busy} onClick={() => setModel(null)} /></div>
    </div>}
  </section>;
}
