import {
  createContext,
  useCallback,
  useContext,
  useEffect,
  useLayoutEffect,
  useRef,
  useState,
  type ReactNode,
} from 'react';
import type { AppSettings, AppType, GptFastConfig, NetworkRouteConfig, PhuketAuthStatus, StartupNetworkCheckResult } from '@shared/types';
import type { DesktopUpdateState } from '../desktop';
import { DEFAULT_GPT_FAST_CONFIG, GITHUB_RELEASES_URL, PHUKET_BASE_URL } from '@shared/constants';
import { api } from '../api/client';
import { lastWeek, NAV, type PagePath } from './display';
import { messageOf, usePoll, useResource } from './resource';
import { useFeedback } from './feedback';
import { ThreadActivity } from './threadActivity';

function locationView() {
  const path = location.pathname.replace(/\/$/, '') || '/';
  return path === '/settings'
    ? { path: '/extensions', tab: 'preferences' }
    : { path, tab: location.hash.slice(1) };
}
function useStudioState() {
  const [threadActivity] = useState(() => new ThreadActivity());
  const [{ path, tab }, setLocation] = useState(locationView);
  const [client, setClient] = useState<AppType>('codex');
  const [loginOpen, setLogin] = useState(false);
  const [epoch, setEpoch] = useState(0);
  const { notify } = useFeedback();
  const navigate = useCallback((p: PagePath, sub = '') => {
    const url = p + (sub ? '#' + sub : '');
    if (location.pathname + location.hash !== url) history.pushState(null, '', url);
    setLocation({ path: p, tab: sub });
  }, []);
  const openUpdates = useCallback(() => {
    navigate('/extensions', 'updates');
    document.getElementById('software-updates')?.scrollIntoView({ block: 'start' });
  }, [navigate]);
  const selectClient = (a: AppType) => {
    setClient(a);
    navigate('/');
  };
  useEffect(() => {
    const pop = () => setLocation(locationView());
    window.addEventListener('popstate', pop);
    return () => window.removeEventListener('popstate', pop);
  }, []);
  useEffect(() => {
    document.title = `${NAV.find((n) => n.path === path)?.name ?? '页面未找到'} · Phuket Switch`;
  }, [path]);

  const overview = useResource('overview', api.overview);
  const backups = useResource(path === '/extensions' && tab === 'backups' ? 'backups' : null, api.backups);
  const prefs = useResource('settings', api.settings);
  const auth = useResource('session', api.auth);
  const providers = useResource('providers', (s) => api.providers(undefined, s));
  const fastResource = useResource('fast', api.fastMode);
  const proxyResource = useResource('proxy', api.proxy);
  const directBypassResource = useResource(
    path === '/proxy' || (path === '/extensions' && (tab === 'preferences' || tab === 'updates')) ? 'direct-bypass' : null,
    signal => api.directBypass({ refreshAdapters: false }, signal),
  );
  // 只读取本次启动结果，手动诊断和策略变更才请求复测。
  const [startupNetwork, setStartupNetwork] = useState<StartupNetworkCheckResult | null>(null);
  const [startupNetworkRunning, setStartupNetworkRunning] = useState(false);
  const startupNotified = useRef(false);
  const startupRequest = useRef(0);
  const loadStartupNetwork = useCallback(
    async (recheck: boolean, config?: NetworkRouteConfig): Promise<StartupNetworkCheckResult | void> => {
      const id = ++startupRequest.current;
      setStartupNetworkRunning(true);
      try {
        let result = config ? await api.updateNetworkRoute(config)
          : recheck ? await api.runStartupNetworkCheck({}) : await api.startupNetworkCheck();
        for (let attempt = 0; attempt < 16 && result.status === 'running'; attempt++) {
          if (id !== startupRequest.current) return;
          setStartupNetwork(result);
          await new Promise((resolve) => window.setTimeout(resolve, 1500));
          if (id !== startupRequest.current) return;
          result = await api.startupNetworkCheck();
        }
        if (id !== startupRequest.current) return;
        setStartupNetwork(result);
        if (result.status === 'completed' && !startupNotified.current) {
          startupNotified.current = true;
          if (result.recommendation?.needsAttention) {
            notify(
              result.recommendation.title,
              result.recommendation.summary,
              result.recommendation.kind === 'all_failed',
            );
          }
        }
        return result;
      } finally {
        if (id === startupRequest.current) setStartupNetworkRunning(false);
      }
    },
    [notify],
  );
  const recheckStartupNetwork = useCallback(() => loadStartupNetwork(true), [loadStartupNetwork]);
  const setNetworkRoute = useCallback((cfg: NetworkRouteConfig) => loadStartupNetwork(true,cfg), [loadStartupNetwork]);
  const startupChecked = useRef(false);
  useEffect(() => {
    if (startupChecked.current) return;
    startupChecked.current = true;
    void loadStartupNetwork(false).catch(() => {});
  }, [loadStartupNetwork]);
  // 刷新后台择优结果只读本地状态，不额外发起网络探测。
  usePoll(() => {
    const id = startupRequest.current;
    void api.startupNetworkCheck().then(result => {
      if (startupRequest.current === id) setStartupNetwork(result);
    }).catch(() => {});
  }, startupNetwork?.routing.directPath?.measuringHops ? 2000 : 15_000, !startupNetworkRunning && (path === '/proxy' || (path === '/extensions' && tab === 'preferences')));
  const sessionBase = auth.data ?? overview.data?.phuket ?? null;
  const identity = `${epoch}:${sessionBase?.authenticated ? (sessionBase.account?.id ?? 'account') : 'guest'}`;
  const account = useResource(sessionBase?.authenticated ? 'account:' + identity : null, api.account);
  const session =
    sessionBase?.authenticated && account.data ? { ...sessionBase, account: account.data } : sessionBase;
  const authenticated = !!(session?.authenticated && session.account);
  const usage = useResource(
    authenticated && path === '/groups' && (tab === 'usage' || tab === 'keys') ? 'usage:' + identity : null,
    (s) => api.usage(lastWeek(), s),
  );
  usePoll(
    () => {
      if (!account.loading) account.reload();
    },
    60000,
    !!sessionBase?.authenticated,
  );
  usePoll(
    () => {
      if (!proxyResource.loading) proxyResource.reload();
    },
    path === '/proxy' ? 6000 : 30000,
  );
  usePoll(() => {
    if (!fastResource.loading) fastResource.reload();
    if (path === '/') {
      if (!overview.loading) overview.reload();
      if (!providers.loading) providers.reload();
    }
  }, 30000);
  usePoll(
    () => {
      if (!auth.loading) auth.reload();
    },
    60000,
    !!sessionBase?.authenticated,
  );
  useEffect(
    () =>
      window.phuketDesktop?.onTrayChange?.((topic) => {
        if (topic === 'updates') { openUpdates(); return; }
        if (topic === 'fast-mode') {
          fastResource.reload();
          prefs.reload();
        }
        if (topic === 'proxy') proxyResource.reload();
        overview.reload();
      }),
    [fastResource.reload, prefs.reload, proxyResource.reload, overview.reload, openUpdates],
  );
  const startupModelRefresh = useRef(false);
  useEffect(() => {
    if (startupModelRefresh.current) return;
    startupModelRefresh.current = true;
    void api.refreshProviderModels({}).then((res) => {
      if (res.updatedCount <= 0) return;
      providers.reload();
      overview.reload();
      if (res.addedModels.length > 0) {
        const preview = res.addedModels.slice(0, 2).join('、');
        const suffix = res.addedModels.length > 2 ? ' 等' : '';
        notify(`已自动更新模型列表（新增 ${preview}${suffix}）`);
      }
    }).catch(() => {});
  }, [providers.reload, overview.reload, notify]);
  const bridge = window.phuketDesktop?.updater;
  const [updateState, setUpdateState] = useState<DesktopUpdateState | null>(null);
  useEffect(() => {
    if (!bridge) return;
    let active = true, received = false;
    const off = bridge.onStateChange(state => { received = true; setUpdateState(state); });
    void bridge.getState().then(state => { if (active && !received) setUpdateState(state); }).catch(() => {});
    return () => { active = false; off(); };
  }, [bridge]);
  async function checkUpdates() { await bridge?.check(); }
  async function downloadUpdate() {
    if (updateState?.status !== 'available') return;
    if (updateState.mode === 'nsis') await bridge?.download();
    else await window.phuketDesktop?.openExternal(updateState.downloadUrl || updateState.releaseUrl || GITHUB_RELEASES_URL);
  }
  async function installUpdate(version: string) { await bridge?.install(version); }
  const proxy = proxyResource.data ?? overview.data?.proxy ?? null;
  const [pendingFast, setPendingFast] = useState<GptFastConfig | null>(null);
  const storedFast = fastResource.data ?? overview.data?.fastMode ?? prefs.data?.defaultGptFastConfig;
  const fast = pendingFast ?? storedFast ?? DEFAULT_GPT_FAST_CONFIG;
  const codex = providers.data?.find(item => item.appType === 'codex' && item.isCurrent);
  const liveCodex = overview.data?.liveCliStates.find(item => item.appType === 'codex');
  // 只利用现有读数识别身份或配置变化，不轮询对话。忽略轮询时间、额度和测速值。
  useLayoutEffect(() => {
    threadActivity.invalidate();
  }, [threadActivity, identity, codex?.id, codex?.updatedAt, codex?.baseUrl, codex?.model,
    liveCodex?.codexOfficial, liveCodex?.providerId, liveCodex?.baseUrl, liveCodex?.model,
    proxyResource.data?.takeover?.codex, JSON.stringify(storedFast)]);
  const [pendingTheme, setPendingTheme] = useState<AppSettings['theme'] | null>(null);
  const preference = pendingTheme ?? prefs.data?.theme ?? 'system';
  const [systemDark, setSystemDark] = useState(() => matchMedia('(prefers-color-scheme: dark)').matches);
  useEffect(() => {
    const media = matchMedia('(prefers-color-scheme: dark)');
    const sync = () => setSystemDark(media.matches);
    sync();
    media.addEventListener('change', sync);
    return () => media.removeEventListener('change', sync);
  }, []);
  const theme = preference === 'dark' || (preference === 'system' && systemDark) ? 'dark' : 'light';
  useLayoutEffect(() => {
    document.documentElement.dataset.theme = theme;
    document.querySelector('meta[name="theme-color"]')?.setAttribute('content', theme === 'dark' ? '#09090B' : '#FAFAFA');
    void window.phuketDesktop?.setTheme(theme).catch((e) => notify('窗口主题未更新', messageOf(e), true));
  }, [theme, notify]);

  // Both PUT routes update the Fast preset. Serialize writes so a theme change can't undo a Fast toggle.
  const writes = useRef(Promise.resolve());
  function serialize<T>(fn: () => Promise<T>) {
    const next = writes.current.then(fn);
    writes.current = next.then(
      () => undefined,
      () => undefined,
    );
    return next;
  }
  async function saveSettings(patch: Partial<AppSettings>, signal?: AbortSignal) {
    if (patch.theme) setPendingTheme(patch.theme);
    try {
      await serialize(async () => {
        // 跳过教程时，排队中的保存不能再发起写入，迟到的响应也不能覆盖当前界面。
        signal?.throwIfAborted();
        const current = await api.settings(signal);
        signal?.throwIfAborted();
        const result = await api.updateSettings({ ...current, ...patch }, signal);
        signal?.throwIfAborted();
        if (patch.seenTutorialVersion !== undefined && result?.seenTutorialVersion !== patch.seenTutorialVersion) {
          throw new Error('未收到当前版本的保存确认。');
        }
        prefs.replace(result);
        fastResource.replace(result.defaultGptFastConfig);
        if (patch.autoCheckUpdates !== undefined || patch.autoSilentUpdate !== undefined) {
          await bridge?.syncPreferences?.({ autoCheckUpdates: result.autoCheckUpdates !== false, autoSilentUpdate: result.autoSilentUpdate !== false });
        }
      });
    } finally {
      if (patch.theme) setPendingTheme(null);
    }
  }
  async function saveFast(config: GptFastConfig, applyToCodex = false) {
    setPendingFast(config);
    try {
      return await serialize(async () => {
        const result = await api.updateFastMode({ config, applyToCodex });
        fastResource.replace(result.config);
        prefs.reload();
        if (applyToCodex) overview.reload();
        return result.system;
      });
    } finally {
      setPendingFast(null);
    }
  }
  function sessionChanged(data: PhuketAuthStatus) {
    auth.replace(data);
    setEpoch((v) => v + 1);
    overview.reload();
    setLogin(false);
  }
  function refreshProviders() {
    providers.reload();
    overview.reload();
    usage.reload();
  }
  function refreshAll() {
    [overview, prefs, auth, account, providers, fastResource, proxyResource, directBypassResource, usage].forEach((r) =>
      r.reload(),
    );
  }
  return {
    path,
    threadActivity,
    tab,
    navigate,
    client,
    selectClient,
    loginOpen,
    setLogin,
    identity,
    sessionChanged,
    session,
    authenticated,
    overview,
    backups,
    prefs,
    account,
    auth,
    providers,
    usage,
    proxy,
    proxyResource,
    directBypassResource,
    startupNetwork,
    startupNetworkRunning,
    recheckStartupNetwork,
    readStartupNetwork: () => loadStartupNetwork(false),
    setNetworkRoute,
    fast,
    fastResource,
    fastReady: !!storedFast,
    fastBusy: !!pendingFast,
    saveFast,
    preference,
    theme,
    updateState, openUpdates, checkUpdates, downloadUpdate, installUpdate,
    saveSettings,
    themeBusy: pendingTheme !== null,
    refreshProviders,
    refreshAll,
    baseUrl: session?.baseUrl || PHUKET_BASE_URL,
  };
}
const Studio = createContext<ReturnType<typeof useStudioState> | null>(null);
export function StudioProvider({ children }: { children: ReactNode }) {
  return <Studio.Provider value={useStudioState()}>{children}</Studio.Provider>;
}
export function useStudio() {
  const s = useContext(Studio);
  if (!s) throw new Error('Missing studio provider');
  return s;
}
