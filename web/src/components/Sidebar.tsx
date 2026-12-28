import { BookOpen, CircleArrowUp, Tag } from 'lucide-react';
import { NAV } from '../lib/display';
import { useStudio } from '../lib/studio';
import { FeedbackEntry } from './FeedbackCenter';

export default function Sidebar({ version, tutorial }: { version: string; tutorial: () => void }) {
  const s = useStudio();
  const update = s.updateState;
  const updateLabel = update?.status === 'available' ? `新版 v${update.latestVersion}`
    : update?.status === 'downloaded' ? `v${update.latestVersion} 就绪`
    : update?.status === 'downloading' ? `下载 ${update.progress?.percent ?? 0}%` : '';
  const ready = update?.status === 'downloaded';
  return (
    <aside className="sidebar">
      <div className="brand">
        <span className="brand-mark" aria-hidden="true">
          <svg viewBox="0 0 32 32" width="28" height="28" fill="none" focusable="false">
            <path className="brand-glyph-primary" d="M7 12h17l-4-4M25 20H8l4 4" />
            <path className="brand-glyph-secondary" d="M8 16h3m10 0h3" />
          </svg>
        </span>
        <div className="brand-text">
          <b>Phuket Switch</b>
          <span className="brand-sub">Provider Workbench</span>
        </div>
      </div>
      <div className="nav-label">工作台</div>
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
        <FeedbackEntry sidebar />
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
