import { FileDown } from 'lucide-react';
import { APP_VERSION } from '@shared/constants';
import { diagnosticReport } from '@shared/proxyReport';
import { api } from '../api/client';
import { useAction, useFeedback } from '../lib/feedback';
import { useStudio } from '../lib/studio';
import { Btn } from './ui';

export default function DiagnosticExport() {
  const s = useStudio();
  const {pending,run} = useAction();
  const {notify} = useFeedback();
  const download = () => void run('report', async()=>{
    const [logs, network] = await Promise.all([
      api.logs({limit:100}), api.startupNetworkCheck().catch(()=>s.startupNetwork),
    ]);
    const date = new Date();
    const report = diagnosticReport(logs.items,network,s.proxy,window.phuketDesktop?.appVersion || APP_VERSION,date);
    const file = new Blob(['\ufeff',report],{type:'text/markdown;charset=utf-8'});
    const link = document.createElement('a');
    link.href = URL.createObjectURL(file);
    link.download = 'Phuket-Switch-故障报告-' + date.toISOString().slice(0,19).replace(/[T:]/g,'-') + '.md';
    document.body.append(link);
    try {
      link.click();
      notify('已请求保存脱敏报告','包含 ' + logs.items.length + ' 条请求概要及已有网络检测结果，仅保存到本机。');
    } finally {
      link.remove();
      setTimeout(()=>URL.revokeObjectURL(link.href),30000);
    }
  });
  return <Btn icon={FileDown} busy={!!pending} onClick={download}
    title="导出最近 100 条请求概要和网络检测结果，不含对话、账号、密钥或地址">导出脱敏报告</Btn>;
}
