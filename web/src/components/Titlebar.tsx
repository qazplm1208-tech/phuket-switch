import { useEffect, useState } from 'react';
import { Copy, Gauge, Minus, Moon, Search, Square, Sun, UserRound, UsersRound, X } from 'lucide-react';
import { DEFAULT_PROXY_PORT, effectiveSpeedMode } from '@shared/constants';
import { credits, isMacPlatform } from '../lib/display';
import { useStudio } from '../lib/studio';
import { useAction, useFeedback } from '../lib/feedback';
import { messageOf } from '../lib/resource';
import { IconBtn } from './ui';

function WindowButtons() {
  const bridge = window.phuketDesktop;
  const [maximized, setMaximized] = useState(false);
  const { notify } = useFeedback();
  useEffect(() => {
    if (!bridge?.isElectron || bridge.platform === 'darwin') return;
    let current = true;
    const off = bridge.onMaximizeChange(v => { current = false; setMaximized(v); });
    void bridge.isMaximized().then(v => { if (current) setMaximized(v); }).catch(() => {});
    return () => { current = false; off(); };
  }, [bridge]);
  if (!bridge?.isElectron || bridge.platform === 'darwin') return null;
  const call = (fn: () => Promise<void>) => void fn().catch(e => notify('窗口操作未完成', messageOf(e), true));
  return <div className="window-buttons">
    <IconBtn label="最小化" icon={Minus} onClick={() => call(bridge.minimize)} />
    <IconBtn label={maximized ? '还原窗口' : '最大化'} icon={maximized ? Copy : Square} onClick={() => call(bridge.toggleMaximize)} />
    <IconBtn className="window-close" label="关闭到托盘" icon={X} onClick={() => call(bridge.close)} />
  </div>;
}

const speeds = { standard: '标准', fast: '⚡ Fast', ultrafast: '⚡⚡ UltraFast' } as const;
export default function Titlebar({ openJump }: { openJump: () => void }) {
  const s = useStudio(), { run } = useAction();
  const account = s.session?.account, logged = s.authenticated;
  const identity = account?.username || account?.email || 'PhuketAI';
  const proxyState = !s.proxy || s.proxyResource.error ? '状态未知' : s.proxy.running ? '运行中' : '已停止';
  const speed = s.fastReady ? speeds[effectiveSpeedMode(s.fast)] : '读取中';
  const official = s.overview.data?.liveCliStates.some(live => live.codexOfficial);
  const shortcut = isMacPlatform() ? '⌘ K' : 'Ctrl+K';
  return (
    <header className="titlebar" aria-label="全局状态">
      <div className="status-strip">
        <button type="button" className="status-pill proxy-pill" title={`本地代理 · ${proxyState}`} onClick={() => s.navigate('/proxy')}>
          <i className={`dot ${proxyState === '运行中' ? 'good' : 'idle'}`} />
          <span className="pill-label">本地代理</span><code>:{s.proxy?.settings.port ?? DEFAULT_PROXY_PORT}</code><span className="proxy-state">{proxyState}</span>
        </button>
        {official ? <button type="button" className="status-pill speed-pill" title="查看 Codex 官方账号与额度" onClick={() => s.navigate('/usage', 'codex')}>
          <UsersRound size={14} /><span className="pill-label">Codex</span><b>官方额度</b>
        </button> : <button type="button" className="status-pill speed-pill" title={`极速模式 · ${speed}`} onClick={() => s.navigate('/proxy', 'speed')}>
          <Gauge size={14} /><span className="pill-label">极速模式</span><b>{speed}</b>
        </button>}
        <button type="button" className="status-pill account-pill" title={logged ? `PhuketAI · ${identity} · ${credits(account?.balance)} · 余额充值` : '登录 PhuketAI'}
          onClick={() => logged ? s.navigate('/groups', 'recharge') : s.setLogin(true)}>
          <UserRound size={14} />{logged ? <><span className="account-name">{identity}</span><code>{credits(account?.balance)}</code></> : '登录 PhuketAI'}
        </button>
      </div>
      <div className="window-tools">
        <button type="button" className="jump-trigger" aria-label="快速跳转" title={`快速跳转 (${shortcut})`} onClick={openJump}>
          <Search size={14} /><kbd>{shortcut}</kbd>
        </button>
        <IconBtn className="theme-toggle" icon={s.theme === 'dark' ? Sun : Moon} label={s.theme === 'dark' ? '切换到浅色' : '切换到深色'} disabled={s.themeBusy}
          onClick={() => void run('theme', () => s.saveSettings({ theme: s.theme === 'dark' ? 'light' : 'dark' }))} />
        <WindowButtons />
      </div>
    </header>
  );
}
