import type { ReactNode } from 'react';
import { UserRound } from 'lucide-react';
import { useStudio } from '../lib/studio';
import { Btn, Empty } from './ui';
export default function LoginGate({ title, detail, children }: { title: string; detail?: string; children?: ReactNode }) {
  const { setLogin } = useStudio();
  return (
    <Empty
      icon={UserRound}
      title={title}
      note={detail}
      action={
        <div className="actions login-gate-actions">
          <Btn kind="primary" onClick={() => setLogin(true)}>登录</Btn>
          {children}
        </div>
      }
    />
  );
}
export function SearchInput({
  value,
  change,
  label,
}: {
  value: string;
  change: (s: string) => void;
  label: string;
}) {
  return (
    <input
      className="search-input"
      type="search"
      aria-label={label}
      placeholder={label}
      value={value}
      onChange={(e) => change(e.target.value)}
    />
  );
}
