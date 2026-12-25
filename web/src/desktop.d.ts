import type { CodexAccountsView } from '@shared/types';

export interface DesktopUpdateState {
  mode: 'nsis' | 'portable' | 'dmg' | 'dev';
  status: 'idle' | 'checking' | 'not-available' | 'available' | 'downloading' | 'downloaded' | 'error';
  currentVersion: string;
  checkedAt?: string;
  latestVersion?: string;
  releaseName?: string;
  releaseNotes?: string;
  releaseDate?: string;
  releaseUrl?: string;
  downloadUrl?: string;
  silentDownloading?: boolean;
  retryAt?: string;
  retryOperation?: 'check' | 'download';
  partialBytes?: number;
  progress?: { percent: number; transferred: number; total: number; bytesPerSecond: number; resumed?: boolean; differential?: boolean };
  error?: string;
}

declare global {
  interface Window {
    phuketDesktop?: {
      isElectron: boolean;
      platform?: string;
      appVersion: string;
      getVersion(): Promise<string>;
      updater?: {
        getState(): Promise<DesktopUpdateState>;
        check(): Promise<DesktopUpdateState>;
        download(): Promise<DesktopUpdateState>;
        install(): Promise<DesktopUpdateState>;
        syncPreferences(prefs: { autoCheckUpdates: boolean; autoSilentUpdate: boolean }): Promise<void>;
        onStateChange(cb: (state: DesktopUpdateState) => void): () => void;
      };
      minimize(): Promise<void>;
      toggleMaximize(): Promise<void>;
      close(): Promise<void>;
      isMaximized(): Promise<boolean>;
      onMaximizeChange(cb: (maximized: boolean) => void): () => void;
      onTrayChange?(cb: (topic: 'fast-mode' | 'proxy' | 'updates') => void): () => void;
      setTheme(theme: 'light' | 'dark'): Promise<void>;
      webLogin?(): Promise<{ token?: string; refreshToken?: string; cancelled?: boolean }>;
      codexAccounts?: {
        list(): Promise<CodexAccountsView>;
        add(): Promise<CodexAccountsView>;
        cancel(): Promise<CodexAccountsView>;
        refresh(id: string): Promise<CodexAccountsView>;
        activate(id: string, expected: string | null): Promise<CodexAccountsView>;
        remove(id: string): Promise<CodexAccountsView>;
      };
      openExternal(url: string): Promise<void>;
      quit(): Promise<void>;
    };
  }
}
