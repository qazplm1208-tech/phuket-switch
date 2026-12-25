import { Download, ExternalLink, RefreshCw, RotateCw } from 'lucide-react';
import { APP_VERSION, GITHUB_RELEASES_URL } from '@shared/constants';
import type { DesktopUpdateState } from '../desktop';
import { time } from '../lib/display';
import { useAction, useFeedback } from '../lib/feedback';
import { useStudio } from '../lib/studio';
import { Badge, Btn, Notice, Section, Toggle } from './ui';

const modeLabel: Record<DesktopUpdateState['mode'], string> = {
  nsis: '安装版 · 支持自动更新', portable: '便携版', dmg: 'macOS 应用', dev: 'Web / 开发模式',
};
function downloadLabel(u: DesktopUpdateState) {
  if (u.mode === 'nsis') return u.partialBytes ? '继续下载' : u.retryOperation === 'download' || u.error ? '重新下载' : '下载更新';
  if (!u.downloadUrl) return '查看发布页';
  if (/\.dmg$/i.test(u.downloadUrl)) return '下载新版 DMG 安装包';
  if (/\.zip$/i.test(u.downloadUrl)) return '下载新版 macOS 压缩包';
  return /setup/i.test(u.downloadUrl) ? '下载新版安装包' : '下载新版便携包';
}

const mb = (bytes = 0) => (bytes / 1_000_000).toFixed(1);
export default function SoftwareUpdates() {
  const s = useStudio(), u = s.updateState, desktop = window.phuketDesktop;
  const { pending, run } = useAction(), { confirm } = useFeedback();
  const auto = s.prefs.data?.autoCheckUpdates !== false;
  const silent = s.prefs.data?.autoSilentUpdate !== false;
  const manualPackage = u?.mode === 'dmg' || u?.mode === 'portable';
  const { pending: saving, run: save } = useAction();
  const check = () => void run('check', s.checkUpdates);
  const releases = () => void run('releases', async () => {
    if (desktop) await desktop.openExternal(GITHUB_RELEASES_URL);
    else window.open(GITHUB_RELEASES_URL, '_blank', 'noopener,noreferrer');
  });
  const restart = () => void run('install', async () => {
    if (await confirm('重启并安装更新？', '本地代理会短暂中断。请先完成正在进行的请求。', '重启并安装')) await s.installUpdate();
  });
  return <section id="software-updates" className="software-updates" aria-label="软件更新">
    <Section title="软件更新" actions={<Btn icon={ExternalLink} onClick={releases}>GitHub Releases</Btn>} />
    <div className="grouped-list">
      <div className="setting-row update-version">
        <div className="grow inline"><b>当前版本 v{u?.currentVersion || desktop?.appVersion || APP_VERSION}</b>
          <Badge>{modeLabel[u?.mode ?? 'dev']}</Badge>
        </div>
        <Btn icon={RefreshCw} busy={u?.status === 'checking' || pending === 'check'} onClick={check}
          disabled={!desktop?.updater || !!pending || u?.status === 'downloading' || u?.status === 'downloaded'}>检查更新</Btn>
      </div>
      <div className="setting-row"><div className="grow"><b>启动时自动检查更新</b><small>启动 8 秒后检查，之后每 4 小时检查。网络不稳定时会提前重试。</small></div>
        <Toggle label="启动时自动检查更新" on={auto} disabled={!s.prefs.data || !!saving}
          change={() => void save('check', () => s.saveSettings({ autoCheckUpdates: !auto }))} />
      </div>
      <div className="setting-row"><div className="grow"><b>后台静默更新</b>
        <small>{manualPackage ? '当前为 macOS / 便携版，将自动静默检测新版本并提示下载；Windows 安装版支持全自动静默下载与退出安装。'
          : '优先下载差分包，支持断点续传。校验成功后，在正常退出应用时安装。'}</small></div>
        <Toggle label="后台静默更新" on={silent} disabled={!s.prefs.data || !!saving}
          change={() => void save('silent', () => s.saveSettings({ autoSilentUpdate: !silent }))} />
      </div>
    </div>
    <small>软件更新检查与下载使用 Electron / 系统网络，不受后端「网络直连」设置影响。</small>
    {!desktop?.updater && <small>浏览器模式请前往 GitHub Releases 查看最新版本。</small>}
    {u?.retryAt && auto && (u.retryOperation !== 'download' || silent) && <div className="update-result" role="status">
      <b>{u.retryOperation === 'download' ? '更新下载暂时中断' : '暂时无法检查更新'}</b>
      <small>{u.partialBytes ? '已保留 ' + mb(u.partialBytes) + ' MB。' : ''}下次自动重试：{time(u.retryAt, true)}。也可以手动重试。</small>
    </div>}
    {u?.status === 'not-available' && <p role="status">当前已是最新版本 <small>上次检查：{time(u.checkedAt, true)}</small></p>}
    {u?.status === 'available' && <div className="update-result">
      <div className="spread"><strong>发现新版本 v{u.latestVersion}</strong>{u.releaseDate && <small>{time(u.releaseDate, true)}</small>}</div>
      {u.releaseName && u.releaseName !== `v${u.latestVersion}` && <p>{u.releaseName}</p>}
      {u.error && <small role="status">{u.error}</small>}
      {!!u.partialBytes && !u.retryAt && <small>已保留 {mb(u.partialBytes)} MB，可以继续下载。</small>}
      <Btn kind="primary" icon={Download} busy={pending === 'download'} onClick={() => void run('download', s.downloadUpdate)}>
        {downloadLabel(u)}
      </Btn>
      {u.releaseNotes && <pre className="release-notes">{u.releaseNotes}</pre>}
    </div>}
    {u?.status === 'downloading' && <div className="update-result">
      <b>{u.progress?.resumed ? '正在续传' : u.silentDownloading ? '正在后台下载' : '正在下载'}{u.progress?.differential && ' · 差分更新'} v{u.latestVersion}（{u.progress?.percent ?? 0}%）</b>
      <progress aria-label="更新下载进度" max={100} value={u.progress?.percent ?? 0} />
      <small>{u.progress?.total ? (u.progress.transferred === u.progress.total ? '正在校验安装包…'
        : (u.progress.differential ? '已合成 ' : '已下载 ') + mb(u.progress.transferred) + ' / ' + mb(u.progress.total) + ' MB · ' + mb(u.progress.bytesPerSecond) + ' MB/s')
        : '正在准备更新文件…'}</small>
    </div>}
    {u?.status === 'downloaded' && <div className="update-result ready"><strong>新版本 v{u.latestVersion} {silent
      ? '已在后台准备就绪（退出应用时自动静默安装）' : '已准备就绪（仅在确认重启后安装）'}</strong>
      <Btn kind="primary" icon={RotateCw} busy={pending === 'install'} onClick={restart}>立即静默重启安装</Btn></div>}
    {u?.status === 'error' && <Notice tone="bad" retry={check}>{u.error} <Btn kind="ghost" icon={ExternalLink} onClick={releases}>打开发布页</Btn></Notice>}
  </section>;
}
