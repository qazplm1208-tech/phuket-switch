import { useId, useRef, useState } from 'react';
import { ArrowLeftRight, ArrowRight, BookOpen, Bot, Check, ChevronDown, Download, Gauge, KeyRound, Sparkles } from 'lucide-react';
import type { PagePath } from '../lib/display';
import { messageOf } from '../lib/resource';
import { useStudio } from '../lib/studio';
import { Btn, Modal, Notice } from './ui';

export type TutorialMode = 'welcome' | 'update' | 'manual';
const chapters = [
  { name: 'AI 自动配置与离线救急', icon: Bot, path: '/assistant', tab: '', destination: 'AI 配置助手',
    body: '直接用大白话打字就能自动配好客户端、Codex 上下文/Only astra、本地代理、跨协议路由与网络直连。内置轻量引擎默认使用 DeepSeek 分组（随时可改）；即使网络或模型不可用，右侧「离线救急工具箱」也能一键体检、清 DNS、切直连、重启代理或回滚备份。' },
  { name: '分组与密钥管理', icon: KeyRound, path: '/groups', tab: '', destination: '分组与密钥',
    body: '登录 PhuketAI 账户即可同步分组与密钥。在分组广场选择一个分组，创建或导入密钥。不使用 PhuketAI？在「供应商」选择「添加配置」，手动填写自己的端点与密钥。' },
  { name: '客户端一键切源', icon: ArrowLeftRight, path: '/', tab: '', destination: '供应商',
    body: '选择 Claude Code、Codex、GPT Native、Gemini CLI、Antigravity CLI 或 DeepSeek Harness，点击目标供应商的「切换启用」。默认在写入客户端前自动备份；需要回滚时，到「扩展与设置 → 配置备份」恢复。' },
  { name: '本地代理与极速加速', icon: Gauge, path: '/proxy', tab: '', destination: '本地代理',
    body: '启动本地代理并接管客户端，将备用供应商加入故障转移队列。在「极速模式」配置 Fast 或绑定 UltraFast 专属通道，在「跨协议路由」按模型选择上游。右键托盘图标也能快速切换代理与速度。' },
  { name: '直链下载、用量与监控', icon: Download, path: '/extensions', tab: 'direct-download', destination: '扩展与设置 / AI 直连下载',
    body: '在「AI 直连下载」选择物理网卡，为客户端配置多线程 HTTP(S) 下载与 BT 种子 / 磁力直链下载。「用量」分别展示账户与本地代理用量图表；在「通道监控」检查延迟和可用率，在偏好设置中管理自动更新。' },
] as const satisfies ReadonlyArray<{ name: string; icon: typeof BookOpen; path: PagePath; tab: string; destination: string; body: string }>;

export default function TutorialModal({ mode, version, close }: { mode: TutorialMode; version: string; close: () => void }) {
  const s = useStudio(), id = useId();
  const [chapter, setChapter] = useState(0), [saving, setSaving] = useState(false), [error, setError] = useState('');
  const lock = useRef(false);
  const title = mode === 'welcome' ? '欢迎使用 Phuket Switch · 新手使用教程'
    : mode === 'update' ? `已更新至 v${version} · 使用教程与新版亮点` : 'Phuket Switch · 使用教程';
  async function finish(destination?: (typeof chapters)[number]) {
    if (lock.current) return;
    lock.current = true; setSaving(true); setError('');
    try {
      await s.saveSettings({ seenTutorialVersion: version });
      try { localStorage.setItem('phuket-switch.seenTutorialVersion', version); } catch { /* The settings database is authoritative. */ }
      close();
      if (destination) s.navigate(destination.path, destination.tab);
    } catch (e) {
      setError(`未能保存教程进度：${messageOf(e)}`);
    } finally { lock.current = false; setSaving(false); }
  }
  return <Modal className="tutorial-modal" focusDialog eyebrow={`工作台指南  /  v${version}`} title={title} close={() => void finish()} busy={saving}
    footer={<Btn kind="primary" icon={Check} busy={saving} onClick={() => void finish()}>{mode === 'welcome' ? '开始使用' : '我知道了'}</Btn>}>
    {mode === 'update' && <div className="guide-highlight"><Sparkles size={19} /><div><b>v{version} 新版亮点</b>
      <p>全新内置「AI 配置助手」（默认 DeepSeek 分组，随时可改），用大白话就能自动配好各项设置；附带零模型依赖「离线救急工具箱」，连不上时也能一键排障与恢复。</p></div></div>}
    <ol className="guide-chapters">{chapters.map((c, i) => <li key={c.path + c.tab}>
      <button type="button" className="chapter-button" aria-expanded={i === chapter} aria-controls={`${id}-${i}`} disabled={saving} onClick={() => setChapter(i)}>
        <span className="chapter-number">0{i + 1}</span><c.icon size={17} /><b>{c.name}</b><ChevronDown size={15} />
      </button>
      <div id={`${id}-${i}`} className="chapter-body" hidden={i !== chapter}>
        <p>{c.body}</p><div className="spread"><small>{c.destination}</small>
          <Btn icon={ArrowRight} onClick={() => void finish(c)} disabled={saving}>前往此页</Btn></div>
      </div>
    </li>)}</ol>
    {error && <Notice tone="bad">{error}</Notice>}
  </Modal>;
}
