import { useId, useRef, useState } from 'react';
import { ArrowLeftRight, ArrowRight, BookOpen, Check, ChevronDown, Download, Gauge, KeyRound, Sparkles } from 'lucide-react';
import type { PagePath } from '../lib/display';
import { messageOf } from '../lib/resource';
import { useStudio } from '../lib/studio';
import { Btn, Modal, Notice } from './ui';

export type TutorialMode = 'welcome' | 'update' | 'manual';
const chapters = [
  { name: '分组与密钥管理', icon: KeyRound, path: '/groups', tab: '', destination: '分组与密钥',
    body: '登录 PhuketAI 账户即可同步分组与密钥。在分组广场选择一个分组，创建或导入密钥。不使用 PhuketAI？在「供应商」选择「添加配置」，手动填写自己的端点与密钥。' },
  { name: '客户端一键切源', icon: ArrowLeftRight, path: '/', tab: '', destination: '供应商',
    body: '选择 Claude Code、Codex、GPT Native、Gemini CLI、Antigravity 或 DeepSeek Harness，点击目标供应商的「切换启用」。默认在写入客户端前自动备份；需要回滚时，到「扩展与设置 → 配置备份」恢复。' },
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
  return <Modal className="tutorial-modal" eyebrow={`工作台指南  /  v${version}`} title={title} close={() => void finish()} busy={saving}
    footer={<><span className="guide-progress"><BookOpen size={15} />第 {chapter + 1} 章 / 共 4 章</span>
      <Btn kind="primary" icon={Check} busy={saving} onClick={() => void finish()}>{mode === 'welcome' ? '开始使用' : '我知道了'}</Btn></>}>
    {mode === 'update' && <div className="guide-highlight"><Sparkles size={19} /><div><b>新版亮点</b>
      <p>六个客户端现在共用一个切源总览，可直接检查模型、代理接管状态和故障转移队列。</p></div></div>}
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
