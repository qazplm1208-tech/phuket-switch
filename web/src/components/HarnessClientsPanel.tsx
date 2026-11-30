import { useState } from 'react';
import { Braces, CheckCheck, Copy, ListChecks, Square, Trash2 } from 'lucide-react';
import type { HarnessClientState, HarnessDiffPreview, SubagentHarnessId } from '@shared/types';
import { copyText, useFeedback } from '../lib/feedback';
import { safePreview } from '../lib/harness';
import { harnessName } from '../lib/subagent';
import { DiffPane } from './DiffPreviewModal';
import { Badge, Btn, Empty, Modal, Notice, Section } from './ui';

function mcpPathLabel(id: SubagentHarnessId, file: string) {
  if (id === 'claude-code') {
    if (/(?:^|[\\/])\.claude\.json$/i.test(file)) return 'Claude Code CLI 配置';
    if (/(?:^|[\\/])claude_desktop_config\.json$/i.test(file)) return 'Claude Desktop 配置';
  }
  return '配置';
}
function Snippet({ client, close }: { client: HarnessClientState; close: () => void }) {
  const { notify } = useFeedback();
  return <Modal wide title={`${harnessName(client.id, client.name)} · Harness 配置片段`} close={close}>
    <div className="stack"><div className="tags"><Badge tone="good">密钥已脱敏</Badge><Badge>已保存的配置</Badge></div>
      {([['MCP 配置', client.snippet], ['Harness 分工规则', client.rulesSnippet]] as const).map(([label, content]) => {
        const text = safePreview(content);
        return <section className="subagent-snippet" key={label}><div className="spread"><h3>{label}</h3><Btn icon={Copy} aria-label={`复制${label}`} onClick={() => void copyText(text, notify)}>复制</Btn></div><pre tabIndex={0}>{text}</pre></section>;
      })}
    </div>
  </Modal>;
}
export function HarnessDiffDialog({ diff, issue, error, busy, close, apply }: {
  diff: HarnessDiffPreview; issue: string; error: string; busy: boolean; close: () => void; apply: () => void;
}) {
  return <Modal wide title="预览 Harness 配置变更" busy={busy} close={close}>
    <div className="stack subagent-preview"><div className="spread"><b>{diff.files.length} 个配置文件</b><Badge tone="good">密钥已脱敏</Badge></div>
      {diff.warnings.map((w, i) => <Notice key={i}>{w.includes('harness.json') ? '默认及已启用分组的凭据将写入私有 harness.json（0600）。请妥善保管配置文件和备份。' : w.includes('Python 3.10') ? '部署前需要安装 Python 3.10 或更高版本。' : safePreview(w)}</Notice>)}
      {diff.files.map(f => {
        const before = f.before === null ? null : safePreview(f.before), after = f.after === null ? null : safePreview(f.after);
        return <section className="diff-file" key={f.path}><h3><code>{safePreview(f.path)}</code></h3><div className="diff-grid"><DiffPane text={before} other={after} /><DiffPane after text={after} other={before} /></div></section>;
      })}
      {!diff.files.length && <Empty title="没有待写入的文件" />}{error && <Notice tone="bad">{error}</Notice>}
      <div className="modal-foot subagent-modal-foot">{issue && <span className="amber">{issue}</span>}<Btn disabled={busy} onClick={close}>取消</Btn><Btn icon={CheckCheck} kind="primary" disabled={!!issue || !diff.files.length} busy={busy} onClick={apply}>确认并写入</Btn></div>
    </div>
  </Modal>;
}
export default function HarnessClientsPanel({ clients, allowedRuntimeCount, targets, select, remove, busy }: {
  clients: HarnessClientState[]; allowedRuntimeCount: number; targets: SubagentHarnessId[]; select: (v: SubagentHarnessId[]) => void; remove: (v: SubagentHarnessId[]) => void; busy: boolean;
}) {
  const [snippet, setSnippet] = useState<HarnessClientState | null>(null), detected = clients.filter(c => c.detected).map(c => c.id);
  return <section className="harness-panel subagent-panel" aria-label="独立客户端部署">
    <Section title="独立客户端部署" actions={<>
      <Btn kind="ghost" icon={ListChecks} disabled={busy || !detected.length} onClick={() => select(detected)}>勾选已检测</Btn>
      <Btn kind="ghost" icon={CheckCheck} disabled={busy || targets.length === clients.length} onClick={() => select(clients.map(c => c.id))}>全选</Btn>
      <Btn kind="ghost" icon={Square} disabled={busy || !targets.length} onClick={() => select([])}>清空</Btn>
    </>} />
    <div className="subagent-target-count">已选 <b>{targets.length}</b> / {clients.length} 个客户端</div>
    <ul className="subagent-harnesses">{clients.map(c => {
      const selected = targets.includes(c.id), name = harnessName(c.id, c.name);
      return <li className="subagent-harness" key={c.id}>
        <label className="subagent-target-name"><input type="checkbox" aria-label={`选择 ${name}`} checked={selected} disabled={busy} onChange={() => select(selected ? targets.filter(id => id !== c.id) : [...targets, c.id])} /><b>{name}</b></label>
        <div className="tags subagent-harness-badges"><Badge dot tone={c.detected ? 'blue' : 'muted'}>{c.detected ? '已检测' : '未检测'}</Badge>
          <Badge tone={c.installed ? 'good' : 'muted'}>{c.installed ? `已部署 · ${c.installedRuntimeCount ?? allowedRuntimeCount} 个运行器` : '未部署'}</Badge>
          <Badge tone={c.rulesInstalled ? 'blue' : 'muted'}>{c.rulesInstalled ? '规则已写入' : c.supportsRules ? '未写入规则' : '项目规则'}</Badge></div>
        <div className="actions subagent-row-actions"><Btn kind="ghost" icon={Braces} aria-label={`${name} 配置片段`} disabled={busy} onClick={() => setSnippet(c)}>配置片段</Btn>
          {(c.installed || c.rulesInstalled) && <Btn kind="ghost" icon={Trash2} className="danger-hover" aria-label={`移除 ${name}`} disabled={busy} onClick={() => remove([c.id])}>移除</Btn>}</div>
        <div className="subagent-paths"><div><span>{mcpPathLabel(c.id, c.mcpPath)}</span><code>{c.mcpPath}</code></div>
          {c.rulesPath && <div><span>规则</span><code>{c.rulesPath}</code></div>}
          {!c.supportsRules && <small>{c.id === 'cursor' ? '可复制到项目规则 .cursor/rules/phuket-harness.mdc。' : '可将规则片段粘贴到项目指令。'}</small>}
          {c.notes.filter(n => n.startsWith('Also manages: ')).flatMap(n => n.slice('Also manages: '.length).split(/, (?=(?:[A-Z]:[\\/]|\/|\\\\))/i)).map(file =>
            <div key={file}><span>同步写入 · {mcpPathLabel(c.id, file)}</span><code>{safePreview(file)}</code></div>)}
          {c.notes.some(n => n.includes('invalid')) && <small className="amber">配置文件格式或路径异常，请检查后重试。</small>}
        </div>
      </li>;
    })}</ul>
    {snippet && <Snippet client={snippet} close={() => setSnippet(null)} />}
  </section>;
}
