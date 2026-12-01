import { BookOpen, CircleArrowUp, PanelLeft, Tag } from 'lucide-react';
import { NAV } from '../lib/display';
import { useStudio } from '../lib/studio';
import logo from '../assets/switch.svg';

export default function Sidebar({ version, tutorial }: { version: string; tutorial: () => void }) {
  const s = useStudio();
  const update = s.updateState;
  const updateLabel = update?.status === 'available' ? `新版 v${update.latestVersion}`
    : update?.status === 'downloaded' ? `v${update.latestVersion} 就绪`
    : update?.status === 'downloading' ? `下载 ${update.progress?.percent ?? 0}%` : '';
  const ready = update?.status === 'downloaded';
  return (
    <aside className="sidebar">
      <div className="brand"><img src={logo} width="32" height="32" alt="" /><b>Phuket Switch</b></div>
      <div className="nav-label"><PanelLeft size={13} />工作台</div>
      <nav aria-label="主导航">
        {NAV.map(({ path, name, icon: Icon }) => (
          <a key={path} href={path} title={name} aria-label={name} aria-current={s.path === path ? 'page' : undefined}
            onClick={e => {
              if (e.ctrlKey || e.metaKey || e.shiftKey || e.altKey) return;
              e.preventDefault(); s.navigate(path);
            }}>
            <Icon size={16} /><span>{name}</span>
          </a>
        ))}
      </nav>
      <footer>
        <button type="button" className="tutorial-link" title="使用教程" aria-label="使用教程" onClick={tutorial}>
          <BookOpen size={16} /><span>使用教程</span>
        </button>
        <div className="sidebar-version">
          <span title={`Phuket Switch v${version}`}><Tag size={12} /><code>v{version}</code></span>
          {updateLabel && <button type="button" className={`update-badge${ready ? ' ready' : ''}`} title={updateLabel} aria-label={`软件更新：${updateLabel}`}
            onClick={s.openUpdates}>{ready ? <i className="dot" /> : <CircleArrowUp size={12} />}<span>{updateLabel}</span></button>}
        </div>
      </footer>
    </aside>
  );
}
