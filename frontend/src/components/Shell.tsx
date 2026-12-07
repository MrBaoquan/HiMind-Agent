import { useEffect, useLayoutEffect, useMemo, useRef, useState, type CSSProperties, type MouseEvent as ReactMouseEvent, type ReactNode, type RefObject } from 'react';
import { Activity, CheckCircle2, ChevronDown, CircleHelp, CircleUserRound, Clock3, ExternalLink, FolderOpen, Inbox, Info, LogOut, Minus, RefreshCw, Search, Settings, Square, X } from 'lucide-react';
import { BusyIndicator } from './BusyIndicator';
import { GlobalNavigationRail } from './GlobalNavigationRail';
import { ArrowLeft, PanelLeft, SquarePen } from 'lucide-react';
import { useModalFocus } from './useModalFocus';
import type { NavigationTarget, PageKey } from '../types';
import { pageLabel, navigationSectionForPage } from '../navigation';
import type { CurrentTaskStatus, DashboardIdentityStatus, PluginQuickAccessView } from '../services/agentApi';
import { pluginApplications, quickAccessKey } from '../data/quickAccess';
import { shortRunId, taskElapsedSeconds, taskTypeLabel } from '../pages/taskView';
import { formatElapsedCn } from '../pages/workflowRunView';
import { invoke } from '@tauri-apps/api/core';
import { getCurrentWindow } from '@tauri-apps/api/window';
import { listen } from '@tauri-apps/api/event';
import './ProductWorkspace.css';
import { useAppTheme } from './useAppTheme';
import { ConversationSidebarContext } from './ConversationSidebarContext';
import { usePanelWidth } from './usePanelWidth';
import { PanelSplitter } from './PanelSplitter';
import { Plus } from 'lucide-react';
import './ConversationShell.css';
import { SecondarySidebarContext, type SidebarRegion } from './SecondarySidebarContext';
import { useNavigationPreference } from './useNavigationPreference';
import { migratePluginPins, normalizePluginDefaults, normalizePluginPins, normalizePluginUsage, PLUGIN_APP_DEFAULTS_KEY, PLUGIN_APP_PINS_KEY, PLUGIN_APP_USAGE_KEY } from '../pluginApplicationPreferences';
import { PluginApplicationMark, pluginApplicationMarks } from './PluginApplicationMark';
import { PluginApplicationMenu, pluginApplicationAnchor, type PluginApplicationAnchor, type PluginApplicationPreference } from './PluginApplicationMenu';
import { PluginApplicationContext } from './PluginApplicationContext';
import { PluginApplicationsPage } from '../pages/PluginApplicationsPage';
import { pluginViewHost, type PluginViewState } from '../services/pluginViewHost';
import './SecondaryWorkspace.css';
import { ActionMenu, ActionMenuItem } from './ActionMenu';

/**
 * 常驻运行条的数据：只取「第一条在跑的运行」做代表，数量用来提示后面还有。
 * 工作台任务和本机运行共用同一条 UI，只是数据来源不同。
 */
export type ActiveRunSummary = {
  /** 形如「工作流 · 科技雷达日报」。 */
  title: string;
  runId: string;
  status?: 'queued' | 'running' | 'waiting';
  /** 当前步骤，或「等待你的处理」。 */
  stage: string;
  startedAt: string;
  /** 同时在跑的数量；大于 1 时条上会提示还有其他运行。 */
  count: number;
};

/** 运行条上的「已运行」必须自己走秒：只有确实有运行中的运行才挂定时器。 */
function useRunElapsed(startedAt: string | null | undefined): number | null {
  const [elapsed, setElapsed] = useState<number | null>(null);
  useEffect(() => {
    if (!startedAt) { setElapsed(null); return; }
    const tick = () => setElapsed(taskElapsedSeconds(startedAt, Date.now()));
    tick();
    const timer = window.setInterval(tick, 1000);
    return () => window.clearInterval(timer);
  }, [startedAt]);
  return elapsed;
}

type ShellProps = {
  currentPage: PageKey;
  approvalCount: number;
  workflowApprovalCount: number;
  inboxComplete?: boolean;
  identity: DashboardIdentityStatus | null;
  dashboardEnabled: boolean;
  agentVersion: string;
  updateBusy: boolean;
  currentTask: CurrentTaskStatus | null;
  /** 本机正在跑的工作流/技能运行数：为空表示没有活动运行。 */
  activeRunCount: number;
  /** 本机第一条活动运行的摘要：没有工作台任务时用它撑起常驻运行条。 */
  activeRun: ActiveRunSummary | null;
  quickPluginViews: PluginQuickAccessView[];
  onNavigate: (target: NavigationTarget) => void;
  onBack?: () => void;
  onOpenSearch?: () => void;
  backLabel?: string;
  onOpenPluginView: (pluginId: string, viewId: string) => void | Promise<void>;
  onPluginViewError?: (error: unknown) => void;
  onOpenSettings: () => void;
  onOpenDashboard: () => void;
  onOpenBuiltinAi: () => void;
  onCheckUpdate: () => void;
  onOpenAgentDirectory: () => void;
  onQuit: () => void;
  children: ReactNode;
};



function AppMenuBar({ currentPage, inboxCount, inboxComplete = true, agentVersion, updateBusy, dashboardEnabled, currentTask, activeRunCount, drawerOpen, sidebarLabel, sidebarTrigger, onToggleSidebar, onNavigate, onBack, backLabel, onOpenSearch, onOpenDashboard, onOpenBuiltinAi, onCheckUpdate, onOpenAgentDirectory, onQuit }: Pick<ShellProps, 'currentPage' | 'inboxComplete' | 'agentVersion' | 'updateBusy' | 'dashboardEnabled' | 'currentTask' | 'activeRunCount' | 'onNavigate' | 'onBack' | 'backLabel' | 'onOpenSearch' | 'onOpenDashboard' | 'onOpenBuiltinAi' | 'onCheckUpdate' | 'onOpenAgentDirectory' | 'onQuit'> & { inboxCount: number; drawerOpen: boolean; sidebarLabel?: string; sidebarTrigger: RefObject<HTMLButtonElement | null>; onToggleSidebar: () => void }) {
  const [aboutOpen, setAboutOpen] = useState(false);
  const menuBarRef = useRef<HTMLDivElement>(null);

  useEffect(() => {
    const closeOnEscape = (event: KeyboardEvent) => {
      if (event.key === 'Escape') {
        setAboutOpen(false);
      }
    };
    document.addEventListener('keydown', closeOnEscape);
    return () => {
      document.removeEventListener('keydown', closeOnEscape);
    };
  }, []);

  const runAction = (action: () => void) => {
    action();
  };
  useEffect(() => {
    const menuBar = menuBarRef.current;
    if (!menuBar) return;
    const handleTitleBarMouseDown = (event: MouseEvent) => {
      if (event.button !== 0) return;
      const target = event.target;
      if (target instanceof Element && target.closest('button, a, input, select, [role="menu"]')) return;
      // Capture before Tauri's drag-region handler and WebView2's focus handoff.
      // Use Tauri's official Window API so dragging follows the same native path
      // as the framework drag-region implementation.
      event.preventDefault();
      void getCurrentWindow().startDragging().catch(error => console.error('窗口拖拽失败', error));
    };
    menuBar.addEventListener('mousedown', handleTitleBarMouseDown, { capture: true });
    return () => menuBar.removeEventListener('mousedown', handleTitleBarMouseDown, { capture: true });
  }, []);
  const handleTitleBarDoubleClick = (event: ReactMouseEvent<HTMLDivElement>) => {
    const target = event.target;
    if (target instanceof Element && target.closest('button, a, input, select, [role="menu"]')) return;
    void invoke('window_toggle_maximize').catch(error => console.error('窗口最大化失败', error));
  };
  const taskCenterLabel = '执行动态';
  // 状态入口同时覆盖两条执行线：工作台任务（currentTask）和本机工作流/技能运行。
  // 后者以前只有停在「工作流」页才看得见，切到别的页面就不知道还有东西在跑。
  const busyLabel = currentTask ? '执行中' : activeRunCount > 0 ? `${activeRunCount} 个运行中` : '';
  const statusTitle = currentTask
    ? `${taskCenterLabel} · 正在执行 ${taskTypeLabel(currentTask.task_type)}`
    : activeRunCount > 0
      ? `${taskCenterLabel} · ${activeRunCount} 个任务运行中`
      : `${taskCenterLabel} · 当前没有执行中的任务`;

  return (
    <>
      <div className="app-menu-bar" data-navigation-history={onBack ? 'true' : undefined} ref={menuBarRef} aria-label="应用菜单" data-tauri-drag-region onDoubleClick={handleTitleBarDoubleClick}>
        <button
          type="button"
          ref={sidebarTrigger}
          className="app-sidebar-toggle"
          title={sidebarLabel ? `${drawerOpen ? '隐藏' : '显示'}${sidebarLabel}` : '此页面没有侧栏'}
          aria-label="主导航"
          aria-controls={sidebarLabel ? 'shell-sidebar' : undefined}
          aria-expanded={sidebarLabel ? drawerOpen : undefined}
          disabled={!sidebarLabel}
          onClick={onToggleSidebar}
        >
          <PanelLeft size={18} aria-hidden="true" />
        </button>
        {onBack ? <button type="button" className="app-history-back" title={`${backLabel || '返回来源'} · Alt+←`} aria-label={backLabel || '返回来源'} onClick={() => runAction(onBack)}><ArrowLeft size={17} aria-hidden="true" /></button> : null}
        <div className="app-menu-brand" aria-label="HiMind Agent" data-tauri-drag-region>
          <ActionMenu className="app-brand-menu" icon={<span className="app-menu-brand-mark" aria-hidden="true"><span /></span>} label="HiMind" title="应用菜单" align="start">
            {close => <>
              {dashboardEnabled ? <ActionMenuItem icon={<ExternalLink size={16} />} label="打开工作台" onClick={() => { close(); onOpenDashboard(); }} /> : null}
              <ActionMenuItem icon={<FolderOpen size={16} />} label="打开数据目录" onClick={() => { close(); onOpenAgentDirectory(); }} />
              <ActionMenuItem icon={updateBusy ? <BusyIndicator size={16} /> : <RefreshCw size={16} />} label={updateBusy ? '正在检查更新' : '检查更新'} disabled={updateBusy} onClick={() => { close(); onCheckUpdate(); }} />
              <ActionMenuItem icon={<Info size={16} />} label="关于 HiMind" onClick={() => { close(); setAboutOpen(true); }} />
              <div className="app-menu-separator" role="separator" />
              <ActionMenuItem icon={<LogOut size={16} />} label="退出 HiMind Agent" danger onClick={() => { close(); onQuit(); }} />
            </>}
          </ActionMenu>
        </div>
        <div className="app-menu-drag-space" aria-hidden="true" data-tauri-drag-region />
        <div className="app-title-actions" aria-label="任务与帮助">
          {onOpenSearch && !drawerOpen ? <button type="button" className="app-inbox-button app-search-button" aria-label="全局查找" title="全局查找（Ctrl+K）" aria-keyshortcuts="Control+K Meta+K" onClick={() => runAction(onOpenSearch)}><Search size={15} /><span className="product-inbox-label">查找</span></button> : null}
          <button type="button" className={`app-inbox-button${currentPage === 'inbox' ? ' active' : ''}`} onClick={() => runAction(() => onNavigate({ page: 'inbox', navigation: 'push' }))} title={inboxComplete ? `待处理 · ${inboxCount} 项` : `待处理 · 已读取 ${inboxCount} 项，部分来源暂未完整读取`} aria-label={inboxComplete ? `待处理，${inboxCount} 项` : `待处理，已读取 ${inboxCount} 项`} aria-current={currentPage === 'inbox' ? 'page' : undefined}>
            <Inbox size={16} aria-hidden="true" /><span className="product-inbox-label">待处理</span><span className="app-inbox-count">{inboxComplete ? inboxCount : inboxCount ? `${inboxCount}+` : '…'}</span>
          </button>
          <button
            type="button"
            className={`app-status-chip${busyLabel ? ' running' : ''}`}
            onClick={() => runAction(() => onNavigate({ page: 'work', workView: 'running' }))}
            title={statusTitle}
            aria-label={busyLabel ? `${taskCenterLabel}，${busyLabel}` : taskCenterLabel}
          >
            <Activity size={16} strokeWidth={1.9} aria-hidden="true" />
            <span className="product-task-label">执行动态</span>
            {busyLabel ? <span className="app-status-chip-state"><BusyIndicator size={12} /><span>{busyLabel}</span></span> : null}
          </button>
          <span className="app-task-status-announcement" role="status" aria-atomic="true">{statusTitle}</span>
          <button
            type="button"
            className={`app-help-button${currentPage === 'help' ? ' active' : ''}`}
            onClick={() => runAction(() => onNavigate({ page: 'help', navigation: 'push' }))}
            title="帮助中心 · 查看能做什么"
            aria-label="帮助中心"
            aria-current={currentPage === 'help' ? 'page' : undefined}
          >
            <CircleHelp size={16} strokeWidth={1.9} aria-hidden="true" />
          </button>
        </div>
        <div className="app-window-controls" aria-label="窗口控制">
          <button type="button" className="app-window-control" title="最小化" aria-label="最小化" onClick={() => { void invoke('window_minimize').catch(error => console.error('窗口最小化失败', error)); }}><Minus size={14} /></button>
          <button type="button" className="app-window-control" title="最大化或还原" aria-label="最大化或还原" onClick={() => { void invoke('window_toggle_maximize').catch(error => console.error('窗口最大化失败', error)); }}><Square size={11} /></button>
          <button type="button" className="app-window-control close" title="关闭窗口" aria-label="关闭窗口" onClick={() => { void invoke('window_close').catch(error => console.error('窗口关闭失败', error)); }}><X size={14} /></button>
        </div>
      </div>

      {aboutOpen ? (
        <div className="modal-backdrop app-about-backdrop" role="presentation" onClick={event => { if (event.currentTarget === event.target) setAboutOpen(false); }}>
          <section className="modal app-about-modal" role="dialog" aria-modal="true" aria-labelledby="app-about-title">
            <button type="button" className="app-about-close" title="关闭" aria-label="关闭" onClick={() => setAboutOpen(false)}><X size={16} /></button>
            <img src="/brand/himind-app.png" alt="" aria-hidden="true" />
            <h2 id="app-about-title">HiMind Agent</h2>
            <span className="app-about-version">版本 {agentVersion}</span>
            <p>为 AI 工作台提供本机执行能力。</p>
            <button type="button" className="btn btn-primary" onClick={() => setAboutOpen(false)}>确定</button>
          </section>
        </div>
      ) : null}
    </>
  );
}

export function Shell({ currentPage, approvalCount, workflowApprovalCount, inboxComplete = true, identity, dashboardEnabled, agentVersion, updateBusy, currentTask, activeRunCount, activeRun, quickPluginViews, onNavigate, onBack, backLabel, onOpenSearch, onOpenPluginView, onPluginViewError, onOpenSettings, onOpenDashboard, onOpenBuiltinAi, onCheckUpdate, onOpenAgentDirectory, onQuit, children }: ShellProps) {
  useAppTheme();
  const conversationMode = currentPage === 'builtin-ai';
  const region = (['workflows','schedules','plugin-apps'].includes(currentPage) ? currentPage : null) as SidebarRegion | null;
  const sidebarLabel = conversationMode ? '会话工作区' : region === 'workflows' ? '工作流导航' : region === 'schedules' ? '定时任务导航' : '插件应用导航';
  const hasSidebar = conversationMode || Boolean(region);
  const section = navigationSectionForPage(currentPage);
  const [navigationOpen, setNavigationOpen] = useState(false);
  const [sidebarCollapsed, setSidebarCollapsed] = useState(() => {
    try { return localStorage.getItem('himind.main-sidebar.collapsed') === 'true'; } catch { return false; }
  });
  const [regionCollapsed,setRegionCollapsed] = useState<Record<string,boolean>>(() => { try { const value = JSON.parse(localStorage.getItem('himind.region-sidebar.collapsed') || '{}'); return value && typeof value === 'object' && !Array.isArray(value) ? value : {}; } catch { return {}; } });
  const collapsed = conversationMode ? sidebarCollapsed : Boolean(region && regionCollapsed[region]);
  const [toolsOpen, setToolsOpen] = useState(false);
  const sidebar = usePanelWidth('himind.main-sidebar.width', { initial: 260, min: 220, max: 360, contentMin: 400 });
  const [conversationSidebarHost, setConversationSidebarHost] = useState<HTMLDivElement | null>(null);
  const [secondaryHost,setSecondaryHost] = useState<HTMLDivElement | null>(null);
  const { value: pluginPins, update: updatePluginPins, error: pluginPinError } = useNavigationPreference(PLUGIN_APP_PINS_KEY,normalizePluginPins);
  const { value: pluginUsage, update: updatePluginUsage } = useNavigationPreference(PLUGIN_APP_USAGE_KEY,normalizePluginUsage);
  const { value: pluginDefaults, update: updatePluginDefaults, error: pluginDefaultError } = useNavigationPreference(PLUGIN_APP_DEFAULTS_KEY, normalizePluginDefaults);
  const applications = useMemo(() => pluginApplications(quickPluginViews, pluginDefaults), [quickPluginViews, pluginDefaults]);
  const marks = useMemo(() => pluginApplicationMarks(applications), [applications]);
  const [pluginViewState, setPluginViewState] = useState<PluginViewState | null>(null);
  const [selectedPlugin, setSelectedPlugin] = useState('');
  const [pluginDetails, setPluginDetails] = useState(false);
  const [pluginOpenError, setPluginOpenError] = useState('');
  const [pluginMenu, setPluginMenu] = useState<PluginApplicationAnchor | null>(null);
  const pluginMenuApp = applications.find(app => app.id === pluginMenu?.id);
  const pluginNavigation = useRef({ onNavigate, currentPage });
  pluginNavigation.current = { onNavigate, currentPage };
  const openingPlugin = useRef<{ key: string; promise: Promise<void> } | null>(null);
  const enterPluginRegion = () => {
    const current = pluginNavigation.current;
    if (current.currentPage !== 'plugin-apps') current.onNavigate({ page: 'plugin-apps', navigation: 'push' });
  };
  const updatePluginView = (id: string, next: PluginViewState | null) => {
    setPluginViewState(current => current?.instance_id === id ? next : current);
  };
  useEffect(() => {
    let disposed = false;
    const stop = Promise.all([
      listen<PluginViewState>('plugin-view-host-activate', ({ payload }) => {
        if (disposed) return;
        setPluginViewState(payload); setSelectedPlugin(payload.plugin_id); setPluginDetails(false); enterPluginRegion();
      }).catch(() => () => {}),
      listen<PluginViewState>('plugin-view-host-changed', ({ payload }) => {
        if (!disposed) updatePluginView(payload.instance_id, payload.closed ? null : payload);
      }).catch(() => () => {}),
    ]);
    return () => { disposed = true; void stop.then(listeners => listeners.forEach(unlisten => unlisten())); };
  }, []);
  useEffect(() => { setPluginMenu(null); }, [currentPage]);
  useEffect(() => {
    try {
      const stored = localStorage.getItem(PLUGIN_APP_PINS_KEY);
      if (stored === null) {
        updatePluginPins(migratePluginPins(JSON.parse(localStorage.getItem('himind.quick-access.favorites') || '[]'),
          JSON.parse(localStorage.getItem('himind.quick-access.hidden') || '[]')));
      } else {
        const keys = JSON.parse(stored), normalized = normalizePluginPins(keys);
        if (JSON.stringify(keys) !== JSON.stringify(normalized)) updatePluginPins(normalized);
      }
    } catch { /* existing preferences remain available */ }
  }, []);
  const togglePluginPin = (id: string) => updatePluginPins(current => current.includes(id) ? current.filter(item => item !== id) : [...current, id]);
  const setPluginPreference = (id: string, updates: PluginApplicationPreference) =>
    updatePluginDefaults(current => ({ ...current, [id]: { ...current[id], ...updates } }));
  const showPluginDetails = (id: string) => {
    closeNavigation(); setSelectedPlugin(id); setPluginDetails(true); setPluginOpenError(''); enterPluginRegion();
  };
  const openPluginApplication = (view: PluginQuickAccessView) => {
    const key = quickAccessKey(view);
    if (openingPlugin.current?.key === key) return openingPlugin.current.promise;
    const source = currentPage;
    setPluginOpenError('');
    if (source === 'plugin-apps') { setSelectedPlugin(view.plugin_id); setPluginDetails(false); }
    const promise = (async () => {
      await Promise.resolve();
      try {
        if (view.presentation) {
          const state = await pluginViewHost({ action: 'open', plugin_id: view.plugin_id, view_id: view.view_id,
            initial_presentation: pluginDefaults[view.plugin_id]?.mode ?? 'embedded' });
          if (openingPlugin.current?.key === key && pluginNavigation.current.currentPage === source) {
            if (state.presentation === 'embedded' || source === 'plugin-apps') {
              setSelectedPlugin(view.plugin_id); setPluginViewState(state); setPluginDetails(false);
            }
            if (state.presentation === 'embedded') enterPluginRegion();
          }
        } else {
          await onOpenPluginView(view.plugin_id, view.view_id);
          if (source === 'plugin-apps' && openingPlugin.current?.key === key) setPluginDetails(true);
        }
        const id = view.plugin_id;
        updatePluginUsage(current => ({ ...current, [id]: { count: Math.min((current[id]?.count ?? 0) + 1, 9999), lastUsed: Date.now() } }));
      } catch (error) {
        if (openingPlugin.current?.key !== key) throw error;
        if (source === 'plugin-apps') setPluginOpenError('应用未打开，请重试。');
        else onPluginViewError?.(error);
        throw error;
      } finally {
        if (openingPlugin.current?.key === key) openingPlugin.current = null;
      }
    })();
    openingPlugin.current = { key, promise };
    return promise;
  };
  const openPluginById = (id: string) => {
    const app = applications.find(app => app.id === id);
    if (app) void openPluginApplication(app.defaultView).catch(() => {});
  };
  const [wideNavigation, setWideNavigation] = useState(() => window.matchMedia('(min-width: 900px)').matches);
  useEffect(() => {
    const media = window.matchMedia('(min-width: 900px)');
    const sync = () => setWideNavigation(media.matches);
    sync();
    media.addEventListener('change', sync);
    return () => media.removeEventListener('change', sync);
  }, []);

  const [accountMenuOpen, setAccountMenuOpen] = useState(false);
  const sidebarTrigger = useRef<HTMLButtonElement>(null);
  const sidebarDrawer = useRef<HTMLElement>(null);
  const sidebarDrawerClose = useRef<HTMLButtonElement>(null);
  const sidebarNavRef = useRef<HTMLElement>(null);
  const contentRef = useRef<HTMLDivElement>(null);
  const focusConversationEntry = useRef(false);
  const accountMenuRef = useRef<HTMLDivElement>(null);
  const accountTrigger = useRef<HTMLButtonElement>(null);
  // 常驻运行条优先跟随工作台任务；没有工作台任务时跟随本机在跑的第一个运行，
  // 这样未连接工作台（独立模式）时也能看到「有东西正在执行」和已运行时长。
  const localRun = dashboardEnabled && currentTask ? null : activeRun;
  const localRunRunning = localRun && (!localRun.status || localRun.status === 'running');
  const localRunElapsed = useRunElapsed(localRunRunning ? localRun.startedAt : null);
  useLayoutEffect(() => {
    // Reset navigation scroll while keeping the AI conversation host mounted.
    if (contentRef.current) contentRef.current.scrollTop = 0;
    if (conversationMode && focusConversationEntry.current) {
      focusConversationEntry.current = false;
      contentRef.current?.querySelector<HTMLElement>('[data-conversation-entry]')?.focus({ preventScroll: true });
    }
  }, [currentPage]);
  const drawerOpen = hasSidebar && navigationOpen;
  const toolsNeedSpace = toolsOpen && sidebar.available >= 960 && sidebar.available - 52 - sidebar.width < 730;
  const sidebarVisible = hasSidebar && (drawerOpen || (wideNavigation && !collapsed && !(conversationMode && toolsNeedSpace)));
  const closeNavigation = () => {
    setAccountMenuOpen(false);
    setNavigationOpen(false);
  };
  useModalFocus(sidebarDrawer, drawerOpen, closeNavigation, sidebarDrawerClose, sidebarTrigger);
  useEffect(() => {
    const closeOnPointerDown = (event: PointerEvent) => {
      if (!accountMenuRef.current?.contains(event.target as Node)) setAccountMenuOpen(false);
    };
    const closeOnEscape = (event: KeyboardEvent) => {
      if (event.key === 'Escape' && accountMenuOpen) {
        setAccountMenuOpen(false);
        accountTrigger.current?.focus({ preventScroll: true });
      }
    };
    document.addEventListener('pointerdown', closeOnPointerDown);
    document.addEventListener('keydown', closeOnEscape);
    return () => {
      document.removeEventListener('pointerdown', closeOnPointerDown);
      document.removeEventListener('keydown', closeOnEscape);
    };
  }, [accountMenuOpen]);
  useEffect(() => {
    // 桌面 WebView 不应把浏览器的默认菜单带进应用；编辑控件仍保留
    // 系统菜单，避免复制、粘贴和输入法操作退化。
    const suppressBrowserContextMenu = (event: MouseEvent) => {
      const target = event.target;
      if (!(target instanceof Element)) return;
      if (target.closest('input, textarea, select, [contenteditable="true"]')) return;
      event.preventDefault();
    };
    document.addEventListener('contextmenu', suppressBrowserContextMenu, true);
    return () => document.removeEventListener('contextmenu', suppressBrowserContextMenu, true);
  }, []);

  useEffect(() => {
    const keydown = (event: KeyboardEvent) => {
      if (!event.defaultPrevented && !event.isComposing && !event.repeat && (event.ctrlKey || event.metaKey) && event.shiftKey && !event.altKey
        && ['Digit1', 'Digit2', 'Digit3'].includes(event.code)
        && ![...document.querySelectorAll('[aria-modal="true"]')].some(node => node.getClientRects().length)) {
        event.preventDefault();
        onNavigate(event.code === 'Digit1' ? 'builtin-ai' : event.code === 'Digit2' ? 'schedules' : 'workflows');
        closeNavigation();
        return;
      }
      if (event.defaultPrevented || event.isComposing || event.repeat || !(event.ctrlKey || event.metaKey) || event.shiftKey || event.altKey || event.key.toLowerCase() !== 'n') return;
      if ([...document.querySelectorAll('[aria-modal="true"]')].some(node => node.getClientRects().length)) return;
      event.preventDefault(); onNavigate({ page: 'builtin-ai', newConversation: true }); closeNavigation();
    };
    window.addEventListener('keydown', keydown);
    return () => window.removeEventListener('keydown', keydown);
  }, [onNavigate]);

  useEffect(() => {
    if (!conversationMode) return;
    const search = (event: KeyboardEvent) => {
      if (event.defaultPrevented || event.isComposing || event.repeat || event.altKey || event.shiftKey || !(event.ctrlKey || event.metaKey) || event.key.toLowerCase() !== 'k') return;
      if (event.target instanceof Element && event.target.closest('input,textarea,select,[contenteditable="true"],[role="textbox"]')) return;
      if ([...document.querySelectorAll('[aria-modal="true"]')].some(node => node.getClientRects().length)) return;
      event.preventDefault(); window.dispatchEvent(new Event('himind:conversation-search')); closeNavigation();
    };
    window.addEventListener('keydown', search, true); return () => window.removeEventListener('keydown', search, true);
  }, [conversationMode]);

  const runAccountAction = (action: () => void) => {
    setAccountMenuOpen(false);
    action();
  };
  const openDashboardAccount = () => {
    onNavigate('dashboard');
    window.setTimeout(() => document.getElementById('account-authorization')?.scrollIntoView({ behavior: 'smooth', block: 'start' }), 0);
  };
  // The rail is narrow, so the account row keeps a short name and a one-word
  // state while the wider account popover carries the fuller wording.
  const accountName = dashboardEnabled ? (identity?.authorized ? identity.user_name || 'HiMind 账号' : '登录') : '本机运行';
  const accountStatus = dashboardEnabled ? (identity?.authorized ? '已连接' : '未连接') : '服务就绪';
  const accountDetail = dashboardEnabled ? (identity?.authorized ? '当前工作台账号' : '尚未连接工作台账号') : '本机服务已就绪';
  const accountHealthy = !dashboardEnabled || Boolean(identity?.authorized);
  const accountInitial = dashboardEnabled && identity?.authorized ? (identity.user_name || '').trim().slice(0, 1) : '';

  return (
    <PluginApplicationContext.Provider value={{ applications, open: openPluginById }}>
    <SecondarySidebarContext.Provider value={{ host: secondaryHost, region, visible: sidebarVisible, close: closeNavigation }}>
    <ConversationSidebarContext.Provider value={{ host: conversationSidebarHost, visible: conversationMode && sidebarVisible, onToolsOpen: setToolsOpen,
      activate: keepSidebar => { onNavigate('builtin-ai'); if (!keepSidebar) closeNavigation(); } }}>
    <div ref={sidebar.host} className={`shell product-workspace codex-workspace${conversationMode ? ' conversation-shell' : ''}${region ? ' has-region-workspace' : ''}${collapsed ? ' is-sidebar-collapsed' : ''}`}
      style={{ '--main-sidebar-width': `${sidebar.width}px` } as CSSProperties}>
      <AppMenuBar currentPage={currentPage} inboxCount={approvalCount + workflowApprovalCount} inboxComplete={inboxComplete} agentVersion={agentVersion} updateBusy={updateBusy} dashboardEnabled={dashboardEnabled} currentTask={currentTask} activeRunCount={activeRunCount} drawerOpen={sidebarVisible} sidebarLabel={hasSidebar ? sidebarLabel : undefined} sidebarTrigger={sidebarTrigger} onToggleSidebar={() => {
        if (conversationMode && toolsNeedSpace) {
          if (drawerOpen) closeNavigation(); else setNavigationOpen(true);
        } else if (wideNavigation) {
          const next = !collapsed;
          if (conversationMode) {
            setSidebarCollapsed(next);
            try { localStorage.setItem('himind.main-sidebar.collapsed', String(next)); } catch { /* window state remains usable */ }
          } else if (region) {
            const value = {...regionCollapsed,[region]:next}; setRegionCollapsed(value);
            try { localStorage.setItem('himind.region-sidebar.collapsed',JSON.stringify(value)); } catch { /* window state remains usable */ }
          }
          closeNavigation();
        } else if (drawerOpen) closeNavigation();
        else setNavigationOpen(true);
      }} onNavigate={onNavigate} onBack={onBack} backLabel={backLabel} onOpenSearch={onOpenSearch} onOpenDashboard={onOpenDashboard} onOpenBuiltinAi={onOpenBuiltinAi} onCheckUpdate={onCheckUpdate} onOpenAgentDirectory={onOpenAgentDirectory} onQuit={onQuit} />
      <div className={`shell-body${drawerOpen && wideNavigation ? ' product-drawer-over-rail' : ''}`}>
        <GlobalNavigationRail currentPage={currentPage} dashboardEnabled={dashboardEnabled} inert={drawerOpen}
          pluginPins={pluginPins.flatMap(id => {
            const app = applications.find(app => app.id === id);
            if (!app) return [];
            return [{ key: id, label: app.name, icon: <PluginApplicationMark mark={marks.get(id)!} />,
              active: currentPage === 'plugin-apps' && selectedPlugin === id,
              open: () => openPluginById(id), menu: (trigger: HTMLElement) => setPluginMenu(pluginApplicationAnchor(id, trigger)) }];
          })}
          onNavigate={target => { onNavigate(target); closeNavigation(); }}>
        <div className="sidebar-footer global-rail-footer" ref={accountMenuRef}>
          <div className="global-rail-divider" role="separator" />
          <button type="button" className="main-settings-entry" aria-label="设置" title="设置" onClick={onOpenSettings}><Settings size={20} aria-hidden="true" /><span>设置</span></button>
          <button
            ref={accountTrigger}
            className={`sidebar-account ${dashboardEnabled && identity?.authorized ? 'authorized' : ''}${!dashboardEnabled ? ' independent-account' : ''}${accountMenuOpen ? ' open' : ''}`}
            type="button"
            onClick={() => setAccountMenuOpen(current => !current)}
            title={accountName + ' · ' + accountStatus}
            aria-label="打开账号菜单"
            aria-haspopup="menu"
            aria-expanded={accountMenuOpen}
            aria-controls="sidebar-account-menu"
          >
            <span className="sidebar-account-avatar" aria-hidden="true">{accountInitial || (dashboardEnabled ? <CircleUserRound size={16} /> : <CheckCircle2 size={16} />)}</span>
            <span className="sidebar-account-copy">
              <strong>{accountName}</strong>
              <small><span className={`status-dot sidebar-account-status ${accountHealthy ? 'success' : ''}`} />{accountStatus}</small>
            </span>
            <ChevronDown className="sidebar-account-chevron" size={14} aria-hidden="true" />
          </button>
          {accountMenuOpen ? (
            <div id="sidebar-account-menu" className="sidebar-account-menu" role="menu" aria-label="账号菜单">
              <div className="sidebar-account-menu-summary">
                <span className={`status-dot ${accountHealthy ? 'success' : ''}`} />
                <span><strong>{accountName}</strong><small>{accountDetail}</small></span>
              </div>
              <div className="sidebar-account-menu-separator" role="separator" />
              {dashboardEnabled ? <button type="button" role="menuitem" onClick={() => runAccountAction(openDashboardAccount)}>
                <CircleUserRound size={17} aria-hidden="true" />
                <span><strong>账号与凭据</strong><small>管理工作台、插件和服务凭据</small></span>
              </button> : null}

            </div>
          ) : null}
        </div>
        </GlobalNavigationRail>
        {drawerOpen ? <div className="product-nav-scrim" aria-hidden="true" onClick={closeNavigation} /> : null}
        <aside ref={sidebarDrawer} id="shell-sidebar" className={`sidebar conversation-main-sidebar${!conversationMode ? ' region-sidebar' : ''} ${drawerOpen ? 'product-nav-drawer' : ''}`} hidden={!sidebarVisible} role={drawerOpen ? 'dialog' : undefined} aria-modal={drawerOpen || undefined} aria-label={drawerOpen ? '主导航' : sidebarLabel}>
        {drawerOpen ? <header className="product-nav-head"><strong>HiMind Agent</strong><button ref={sidebarDrawerClose} type="button" className="btn btn-icon" aria-label="关闭主导航" onClick={closeNavigation}><X size={17} aria-hidden="true" /></button></header> : null}
        <nav hidden={!conversationMode} ref={sidebarNavRef} className="conversation-main-actions" aria-label="会话导航">
          <button type="button" className="main-new-conversation" aria-keyshortcuts="Control+n Meta+n" onClick={() => { onNavigate({ page: 'builtin-ai', newConversation: true }); closeNavigation(); }}><SquarePen size={17} aria-hidden="true" /><span>新对话</span><kbd aria-hidden="true">Ctrl N</kbd></button>
          <button type="button" aria-keyshortcuts="Control+k Meta+k" onClick={() => { window.dispatchEvent(new Event('himind:conversation-search')); closeNavigation(); }}><Search size={17} aria-hidden="true" /><span>搜索</span><kbd aria-hidden="true">Ctrl K</kbd></button>

        </nav>
        <div hidden={!conversationMode} ref={setConversationSidebarHost} className="conversation-main-history" />
        <div hidden={conversationMode} ref={setSecondaryHost} className="secondary-sidebar-host" />
        </aside>
        {wideNavigation && sidebarVisible && !drawerOpen ? <PanelSplitter label="调整主侧栏宽度" controls="shell-sidebar" width={sidebar.width} min={220} max={sidebar.max} defaultWidth={260} side="left" onResize={sidebar.resize} onSave={sidebar.save} /> : null}
        <main className={`main${conversationMode ? ' builtin-ai-main' : ''}`} inert={drawerOpen}>
          {!conversationMode && !region && section && section.items.length > 1 && !['work', 'automation'].includes(section.id) ? <nav className="section-navigation" aria-label={`${section.label}导航`}>
              {section.items.filter(item => !item.visibleIf || item.visibleIf({ dashboardEnabled })).map(item => <button type="button" key={item.key} className={currentPage === item.key ? 'active' : ''} aria-current={currentPage === item.key ? 'page' : undefined} onClick={() => onNavigate(item.target || item.key)}>{item.label}{item.badgeKey === 'inbox' && approvalCount + workflowApprovalCount > 0 ? ` (${approvalCount + workflowApprovalCount})` : ''}</button>)}
            </nav> : null}
          <div className="main-content" ref={contentRef}>
            <PluginApplicationsPage active={currentPage === 'plugin-apps'} suspendView={drawerOpen || Boolean(pluginMenu)}
              applications={applications} marks={marks} pins={pluginPins} usage={pluginUsage} defaults={pluginDefaults}
              error={pluginPinError || pluginDefaultError} selectedId={selectedPlugin} details={pluginDetails} openError={pluginOpenError}
              onMenu={setPluginMenu} onDetails={showPluginDetails} onTogglePin={togglePluginPin} onPreference={setPluginPreference}
              onOpen={openPluginApplication} live={pluginViewState} onState={updatePluginView} />
            {currentPage === 'builtin-ai' ? null : dashboardEnabled && currentTask ? (
              <button type="button" className="current-task-strip" onClick={() => onNavigate('tasks')} title="查看我的任务">
                <BusyIndicator size={15} />
                <span><strong>正在执行 {taskTypeLabel(currentTask.task_type)}</strong><small>{currentTask.task_id}</small></span>
                <code>{currentTask.execution_id || '本机执行'}</code>
                <span className="current-task-open-label">查看我的任务</span>
              </button>
            ) : localRun ? (
              // 未连接工作台时同样要有运行态常驻反馈：本机工作流/技能运行也是一种「正在执行」。
              <button type="button" className="current-task-strip" onClick={() => onNavigate('tasks')} title="查看我的任务">
                {localRunRunning ? <BusyIndicator size={15} /> : <Clock3 size={15} aria-hidden="true" />}
                <span>
                  <strong>{localRunRunning ? '正在执行' : localRun.status === 'queued' ? '等待执行' : '执行等待中'} {localRun.title}</strong>
                  <small>{localRun.stage}{localRun.count > 1 ? ` · 共 ${localRun.count} 个未结束` : ''}{localRunRunning && localRunElapsed !== null ? ` · 已运行 ${formatElapsedCn(localRunElapsed)}` : ''}</small>
                </span>
                <code title={localRun.runId}>{shortRunId(localRun.runId)}</code>
                <span className="current-task-open-label">查看我的任务</span>
              </button>
            ) : null}
            {children}
          </div>
        </main>
      </div>
      {pluginMenu && pluginMenuApp ? <PluginApplicationMenu key={pluginMenuApp.id} app={pluginMenuApp} anchor={pluginMenu}
        pinned={pluginPins.includes(pluginMenuApp.id)} preference={pluginDefaults[pluginMenuApp.id]}
        onOpen={view => { closeNavigation(); void openPluginApplication(view).catch(() => {}); }}
        onDetails={() => showPluginDetails(pluginMenuApp.id)}
        onTogglePin={() => {
          togglePluginPin(pluginMenuApp.id);
          if (pluginMenu.trigger.closest('.global-rail-plugin-pins')) {
            pluginMenu.trigger.closest('.global-navigation-rail')?.querySelector<HTMLButtonElement>('.main-more-menu > button')?.focus();
          }
        }}
        onPreference={value => setPluginPreference(pluginMenuApp.id, value)} onClose={() => setPluginMenu(null)} /> : null}
    </div>
    </ConversationSidebarContext.Provider>
    </SecondarySidebarContext.Provider>
    </PluginApplicationContext.Provider>
  );
}
