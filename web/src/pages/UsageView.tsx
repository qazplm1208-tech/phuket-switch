import LoginGate from '../components/LoginGate';
import { Choices } from '../components/ui';
import { useStudio } from '../lib/studio';
import PhuketUsage from './usage/PhuketUsage';
import ProxyUsage from './usage/ProxyUsage';
import CodexAccounts from './usage/CodexAccounts';
import '../styles/usage.css';

const sources = [['phuket', 'PhuketAI 账户'], ['codex', 'Codex 官方'], ['proxy', '本地代理']] as const;

export default function UsageView() {
  const s = useStudio();
  const [source, name] = sources.find(([id]) => id === s.tab) ?? sources[0];
  return (
    <div className="usage-view stack page-sections">
      <Choices tabs label="用量来源" items={sources} value={source} change={id => s.navigate('/usage', id)} />
      <section role="tabpanel" aria-label={name} className="stack page-sections">
        {source === 'codex' ? <CodexAccounts /> : source === 'proxy' ? <ProxyUsage /> : s.authenticated ? <PhuketUsage /> : <LoginGate title="登录 PhuketAI 查看账户与调用明细" />}
      </section>
    </div>
  );
}
