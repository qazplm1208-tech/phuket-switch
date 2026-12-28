import { useEffect, useId, useLayoutEffect, useRef, useState } from 'react';
import { AlertCircle, ArrowLeftRight, ArrowRight, BookOpen, Bot, Check, ChevronDown, Download, Gauge, KeyRound, Sparkles, UsersRound } from 'lucide-react';
import type { PagePath } from '../lib/display';
import { messageOf } from '../lib/resource';
import { useStudio } from '../lib/studio';
import { Btn, Modal } from './ui';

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

type Chapter = (typeof chapters)[number];
type Attempt = { destination?: Chapter; error?: string };
const saveTimeoutMs = 8_000;

export default function TutorialModal({ mode, version, close }: { mode: TutorialMode; version: string; close: (skipped: boolean) => void }) {
  const s = useStudio(), id = useId();
  const [chapter, setChapter] = useState(0), [attempt, setAttempt] = useState<Attempt>();
  const pending = useRef<AbortController | null>(null), alert = useRef<HTMLDivElement>(null);
  const error = attempt?.error, saving = !!attempt && !error;
  useEffect(() => () => pending.current?.abort(), []);
  useLayoutEffect(() => {
    if (attempt?.error) alert.current?.focus({ preventScroll: true });
  }, [attempt]);
  const title = mode === 'welcome' ? '欢迎使用 Phuket Switch · 新手使用教程'
    : mode === 'update' ? `已更新至 v${version} · 使用教程与新版亮点` : 'Phuket Switch · 使用教程';
  function leave(skipped: boolean, destination?: Chapter) {
    pending.current?.abort();
    pending.current = null;
    close(skipped);
    if (destination) s.navigate(destination.path, destination.tab);
  }
  async function finish(destination?: Chapter) {
    if (pending.current) return;
    if (mode === 'manual') return leave(false, destination);
    const task = new AbortController();
    pending.current = task;
    setAttempt({ destination });
    // 超时只表示没有收到确认。用户可以随时跳过，不自动补写或跳转。
    const timer = window.setTimeout(() => {
      if (pending.current !== task) return;
      pending.current = null;
      task.abort();
      setAttempt({ destination, error: '等待保存确认超时，请重试或本次跳过。' });
    }, saveTimeoutMs);
    task.signal.addEventListener('abort', () => window.clearTimeout(timer), { once: true });
    try {
      await s.saveSettings({ seenTutorialVersion: version }, task.signal);
    } catch (e) {
      if (!task.signal.aborted) setAttempt({ destination, error: messageOf(e) || '请重试或本次跳过。' });
      return;
    } finally {
      window.clearTimeout(timer);
      if (pending.current === task) pending.current = null;
    }
    if (task.signal.aborted) return;
    try { localStorage.setItem('phuket-switch.seenTutorialVersion', version); } catch { /* 以设置库回执为准。 */ }
    leave(false, destination);
  }
  // 保存中或失败后的 Esc、关闭按钮和遮罩只关闭，不重复写入，更不执行先前的跳转。
  const dismiss = () => { if (attempt || pending.current) leave(true); else void finish(); };
  return <Modal className="tutorial-modal" focusDialog eyebrow={`工作台指南  /  v${version}`} title={title} close={dismiss}
    footer={<>
      {error && <div id={id + '-error'} ref={alert} role="alert" tabIndex={-1} className="notice bad guide-error">
        <AlertCircle size={15} /><span>未能保存教程进度：{error}</span>
      </div>}
      <div className="guide-actions">
        {attempt && <>
          <small role="status">{attempt.destination ? `保存或跳过后前往「${attempt.destination.destination}」。Esc 仅关闭。`
            : '可从左下角「使用教程」重新打开。'}</small>
          <Btn onClick={() => leave(true, attempt.destination)}>本次跳过</Btn>
        </>}
        <Btn kind="primary" icon={Check} busy={saving} aria-describedby={error ? id + '-error' : undefined}
          onClick={event => {
            // 快速失败时重试按钮可能正好在原位。只忽略同一手势的后续点击，键盘和独立单击照常重试。
            if (error && event.detail > 1) return;
            void finish(attempt?.destination);
          }}>
          {saving ? '正在保存…' : error ? '重试保存' : mode === 'welcome' ? '开始使用' : '我知道了'}
        </Btn>
      </div>
    </>}>
    {mode === 'update' && <div className="guide-highlight"><Sparkles size={19} /><div><b>v{version} 新版亮点</b>
      <p>客户端重发相同请求不再被本地重复保护拦截，重发前请核对上一次结果。Windows 安装版支持差分更新和断点续传。网络不稳时会自动重试，可在「扩展与设置 → 软件更新」查看进度。</p></div></div>}
    <ol className="guide-chapters">{chapters.map((c, i) => <li key={c.path + c.tab}>
      <button type="button" className="chapter-button" aria-expanded={i === chapter} aria-controls={`${id}-${i}`} disabled={saving}
        onClick={() => { setChapter(i); if (error && i !== chapter) setAttempt({ error }); }}>
        <span className="chapter-number">0{i + 1}</span><c.icon size={17} /><b>{c.name}</b><ChevronDown size={15} />
      </button>
      <div id={`${id}-${i}`} className="chapter-body" hidden={i !== chapter}>
        <p>{c.body}</p><div className="spread"><small>{c.destination}</small>
          <Btn icon={ArrowRight} onClick={() => error ? leave(true, c) : void finish(c)} disabled={saving}>前往此页</Btn></div>
      </div>
    </li>)}</ol>
  </Modal>;
}
