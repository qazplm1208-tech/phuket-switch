import { lazy, Suspense, useEffect, useState } from 'react';
import { CornerDownLeft, Search } from 'lucide-react';
import { APP_VERSION } from '@shared/constants';
import { isMacElectron, NAV } from './lib/display';
import { useStudio } from './lib/studio';
import Titlebar from './components/Titlebar';
import Sidebar from './components/Sidebar';
import FeedbackCenter from './components/FeedbackCenter';
import LoginModal from './components/LoginModal';
import TutorialModal from './components/TutorialModal';
import { Btn, Empty, Modal, Skeleton } from './components/ui';
import SwitchHub from './pages/SwitchHub';
const AssistantView = lazy(() => import('./pages/AssistantView'));
const Groups = lazy(() => import('./pages/GroupsAndKeys'));
const UsageView = lazy(() => import('./pages/UsageView'));
const Monitors = lazy(() => import('./pages/ChannelMonitor'));
const ProxyView = lazy(() => import('./pages/LocalProxyView'));
const Lab = lazy(() => import('./pages/SpeedLabView'));
const Extensions = lazy(() => import('./pages/ExtensionsAndSettings'));

function Jump({ close }: { close: () => void }) {
  const s = useStudio(), [q, set] = useState('');
  const rows = NAV.filter(n => `${n.name} ${n.section} ${n.path}`.toLowerCase().includes(q.trim().toLowerCase()));
  const go = (n: typeof NAV[number]) => { s.navigate(n.path); close(); };
  return <Modal title="快速跳转" close={close}>
    <div className="jump" onKeyDown={e => {
      if (e.key !== 'ArrowDown' && e.key !== 'ArrowUp') return;
      const buttons = Array.from(e.currentTarget.querySelectorAll<HTMLButtonElement>('.jump-row'));
      if (!buttons.length) return;
      e.preventDefault();
      const i = buttons.indexOf(document.activeElement as HTMLButtonElement);
      buttons[(i < 0 ? (e.key === 'ArrowDown' ? 0 : buttons.length - 1)
        : (i + (e.key === 'ArrowDown' ? 1 : -1) + buttons.length) % buttons.length)].focus();
    }}>
      <label className="inline"><Search size={16} /><input autoFocus type="search" placeholder="搜索页面或路径…" aria-label="搜索页面" value={q}
        onChange={e => set(e.target.value)} onKeyDown={e => { if (e.key === 'Enter' && !e.nativeEvent.isComposing && rows[0]) go(rows[0]); }} /></label>
      {rows.map(n => <button type="button" className="jump-row" key={n.path} onClick={() => go(n)}>
        <n.icon size={15} /><b>{n.name}</b><code>{n.path}</code><CornerDownLeft size={13} /></button>)}
      {!rows.length && <p className="muted">没有匹配的页面</p>}
    </div>
  </Modal>;
}

export default function App() {
  const s = useStudio(), [jump, setJump] = useState(false), [manual, setManual] = useState(false);
  const [skippedVersion, skipVersion] = useState<string>();
  const version = window.phuketDesktop?.appVersion || APP_VERSION;
  const settings = s.prefs.data;
  // 仅本次跳过不写数据库或本地镜像。重开工作台、升级后仍以数据库中的版本为准。
  const tutorial = manual ? 'manual' : settings && settings.seenTutorialVersion !== version && skippedVersion !== version
    ? settings.seenTutorialVersion ? 'update' : 'welcome' : null;
  useEffect(() => {
    const key = (e: KeyboardEvent) => {
      if ((e.ctrlKey || e.metaKey) && e.key.toLowerCase() === 'k' && !document.querySelector('dialog[open]')) {
        e.preventDefault(); setJump(true);
      }
    };
    window.addEventListener('keydown', key);
    return () => window.removeEventListener('keydown', key);
  }, []);
  const page = NAV.find(n => n.path === s.path);
  return (
    <div className={`shell${isMacElectron() ? ' platform-mac' : ''}`}>
      <a className="skip-link" href="#main-content">跳到主要内容</a>
      <Sidebar version={version} tutorial={() => setManual(true)} />
      <Titlebar openJump={() => setJump(true)} />
      <main id="main-content" tabIndex={-1} key={s.path}>
        <div className="page">
          {page && <header className="page-heading"><span className="symbol-tile"><page.icon size={22} /></span>
            <div><div className="eyebrow" lang="en">{page.section}</div><h1>{page.name}</h1></div></header>}
          <Suspense fallback={<Skeleton rows={3} />}>
            {s.path === '/' ? <SwitchHub />
              : s.path === '/assistant' ? <AssistantView />
              : s.path === '/groups' ? <Groups key={s.identity} />
              : s.path === '/usage' ? <UsageView key={s.identity} />
              : s.path === '/monitor' ? <Monitors />
              : s.path === '/proxy' ? <ProxyView />
              : s.path === '/lab' ? <Lab />
              : s.path === '/extensions' ? <Extensions />
              : <Empty title="找不到此页面" action={<Btn onClick={() => s.navigate('/')}>返回供应商</Btn>} />}
          </Suspense>
        </div>
      </main>
      <FeedbackCenter />
      {s.loginOpen && <LoginModal />}
      {jump && <Jump close={() => setJump(false)} />}
      {tutorial && !s.loginOpen && !jump && <TutorialModal key={version} mode={tutorial} version={version}
        close={skipped => { if (skipped) skipVersion(version); setManual(false); }} />}
    </div>
  );
}
