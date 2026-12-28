import type { CodexAccountsView, CodexThreadPage, CodexThreadResult, CodexTranscript } from '@shared/types';

export interface DesktopUpdateState {
  mode: 'nsis' | 'portable' | 'dmg' | 'dev';
  status: 'idle' | 'checking' | 'not-available' | 'available' | 'downloading' | 'downloaded' | 'error';
  currentVersion: string;
  checkedAt?: string;
  latestVersion?: string;
  readyVersion?: string;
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

export interface FeedbackDraft {
  kind: 'bug' | 'config' | 'network' | 'usage' | 'performance' | 'interface' | 'feature' | 'other';
  body: string;
}
export type FeedbackDiagnostics = Record<'environment' | 'requests' | 'cache' | 'update', boolean>;
export type FeedbackReview = FeedbackDraft & { title: string; markdown: string; ticket?: string; expiresAt?: number };
export interface FeedbackReceipt {
  ok: true;
  product: 'switch';
  id: string;
  status: 'received' | 'reviewing' | 'working' | 'resolved' | 'open' | 'closed';
  message: string;
  updatedAt: number;
  issueUrl?: string;
}
export interface FeedbackDelivery {
  code: string;
  state: 'sent' | 'pending' | 'not_found';
  receipt?: FeedbackReceipt;
  notice?: string;
  retryable?: boolean;
}
export interface LocalFeedbackEntry { code: string; createdAt: number; id?: string }
export interface DesktopFeedback {
  preview(input: FeedbackDraft & { diagnostics: FeedbackDiagnostics }, updateStatus?: DesktopUpdateState['status'] | 'retry'): Promise<FeedbackReview>;
  discardPreview(ticket: string): Promise<true>;
  submit(input: { ticket: string; accept: true }): Promise<FeedbackDelivery>;
  status(input: { code: string }): Promise<FeedbackDelivery>;
  result(input: { code: string; result: 'resolved' | 'open'; accept: true }): Promise<FeedbackDelivery>;
  receipts(): Promise<LocalFeedbackEntry[]>;
  saveDraft(draft: FeedbackDraft): Promise<true>;
  readDraft(): Promise<FeedbackDraft | null>;
  clearDraft(confirmed: true): Promise<true>;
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
        install(version: string): Promise<DesktopUpdateState>;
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
      feedback?: DesktopFeedback;
      codexAccounts?: {
        list(): Promise<CodexAccountsView>;
        threads?(search: string, next?: string): Promise<CodexThreadPage>;
        continueThread?(ticket: string, confirm: true): Promise<CodexThreadResult>;
        transcript?(ticket: string, confirm: true): Promise<CodexTranscript>;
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
