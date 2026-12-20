import { useId, useRef, useState } from 'react';
import { ArrowLeftRight, ArrowRight, BookOpen, Bot, Check, ChevronDown, Download, Gauge, KeyRound, Sparkles, UsersRound } from 'lucide-react';
import type { PagePath } from '../lib/display';
import { messageOf } from '../lib/resource';
import { useStudio } from '../lib/studio';
import { Btn, Modal, Notice } from './ui';

export type TutorialMode = 'welcome' | 'update' | 'manual';
const chapters = [
  { name: 'AI 自动配置与离线救急', icon: Bot, path: '/assistant', tab: '', destination: 'AI 配置助手',
    body: '用大白话提出需求，核对并确认助手建议后即可配置客户端、Codex 上下文/Only astra、本地代理、跨协议路由与网络直连。内置轻量引擎默认使用 DeepSeek 分组（随时可改）；即使网络或模型不可用，右侧「离线救急工具箱」也能一键体检、检查 DNS、切直连、重启代理或回滚备份。' },
  { name: '分组与密钥管理', icon: KeyRound, path: '/groups', tab: '', destination: '分组与密钥',
    body: '登录 PhuketAI 账户即可同步分组与密钥。在分组广场选择一个分组，创建或导入密钥。不使用 PhuketAI？在「供应商」选择「添加配置」，手动填写自己的端点与密钥。' },
  { name: '客户端一键切源', icon: ArrowLeftRight, path: '/', tab: '', destination: '供应商',
    body: '选择 Claude Code、Codex、GPT Native、Gemini CLI、Antigravity CLI 或 DeepSeek Harness，点击目标供应商的「切换启用」。默认在写入客户端前自动备份；需要回滚时，到「扩展与设置 → 配置备份」恢复。' },
  { name: 'Codex 官方账号与额度', icon: UsersRound, path: '/usage', tab: 'codex', destination: '用量 / Codex 官方',
    body: '桌面端自动识别本机 Codex 登录。点「添加账号」在浏览器登录备用账号。刷新额度可查看剩余比例和重置时间。确认切换后，等当前任务结束，再完全退出并重启 Codex。要恢复原线路，在「供应商」选择 Codex 并点「切到供应商」。' },
  { name: '本地代理与极速加速', icon: Gauge, path: '/proxy', tab: '', destination: '本地代理',
    body: '启动时会为官方服务后台预选 DNS 并预热连接，在「网络优化」展开「DNS 对比」查看结果。确认允许的出口后即可自动择优。「本地代理 → 本地音视频」默认允许本轮用户指定的所有本地目录，可选限制目录或关闭读取。仅 Astra 会上传完整视频并保留音轨。「请求日志」分别显示客户端、实际发送和上游返回的档位，可导出脱敏故障报告。在「极速模式」配置 Fast 或绑定 UltraFast 专属通道，在「跨协议路由」按模型选择上游。右键托盘图标也能快速切换代理与速度。' },
  { name: '直链下载、用量与监控', icon: Download, path: '/extensions', tab: 'direct-download', destination: '扩展与设置 / AI 直连下载',
    body: '在「AI 直连下载」选择物理网卡，为客户端配置多线程 HTTP(S) 下载与 BT 种子 / 磁力直链下载。登录后在「用量 → 本地代理」按会话查看实扣、缓存费用与计费档位。无法唯一核对的账单不计入合计。「通道监控」按分组统计成功率、首字延迟、断流率和缓存读取率。自动更新可在偏好设置中管理。' },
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
      <p>媒体目录留空时，代理可读取本轮用户附加或写出完整路径的本地音视频，并发送给供应商。已有目录限制和关闭设置保留。可在「本地代理 → 本地音视频」调整。仅 Astra 会上传含音轨的完整视频。若上游不支持音频，请在「请求日志」查看错误。</p></div></div>}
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
