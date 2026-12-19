import { FileCode2, Folder, Maximize2, MessageSquare, Minimize2, PanelRight, PanelsTopLeft, Plus, Terminal, X } from 'lucide-react';
import { lazy, Suspense, useEffect, useRef, useState, type KeyboardEvent, type ReactNode } from 'react';
import { ActionMenu, ActionMenuItem } from '../components/ActionMenu';
import { SnapshotReview } from './SnapshotReview';
import { BranchReview } from './BranchReview';
import { managedSessions } from '../services/managedSessions';
import { agentApi, type PluginItem } from '../services/agentApi';
import { WorkspaceDocument, WorkspaceFiles, WorkspaceGitReview } from './ConversationWorkspaceFiles';
import { ManagedConversationReviewPanel } from './ManagedConversationReviewPanel';
import { ConversationManagedPreview } from './ConversationManagedPreview';
import { emptyWorkspaceBrowser, WorkspaceBrowser, type WorkspaceBrowserJump, type WorkspaceBrowserState } from './WorkspaceBrowser';
import { closeNativeWorkspaceBrowser } from './NativeWorkspaceBrowser';
import type { ConversationResourceAccess } from './ManagedConversationTimeline';
import type { ConversationResourceTarget } from './managedLocalResults';
import type { ManagedConversationResult } from './managedToolReview';
import type { DiffCommentControls } from './conversationReviewComments';
import './ConversationWorkspace.css';

const tools = {
  changes: { label: '变更', icon: FileCode2 },
  files: { label: '文件', icon: Folder },
  browser: { label: '浏览器', icon: PanelsTopLeft },
  preview: { label: '工程预览', icon: PanelsTopLeft },
  terminal: { label: '终端', icon: Terminal },
};
type Tool = keyof typeof tools;
const WorkspaceTerminal = lazy(() => import('./WorkspaceTerminal'));
type DocumentTab = `file:${string}`;
type BrowserTab = `browser:${string}`;
type SideChatTab = `side-chat:${string}`;
export type ConversationWorkspaceTab = Tool | 'artifact' | DocumentTab | BrowserTab | SideChatTab;
export type ConversationWorkspaceState = {
  open: boolean;
  tabs: ConversationWorkspaceTab[];
  active: ConversationWorkspaceTab | null;
  change?: ManagedConversationResult;
  artifact?: ManagedConversationResult;
  fileIndex: number;
  expandedDirectories?: string[];
  directoryTarget?: string;
  documentLocation?: ConversationResourceTarget;
  changeSource?: 'turn' | 'workspace' | 'session' | 'branch';
  gitPath?: string;
  terminalId?: string;
  browserTabs?: Record<string, WorkspaceBrowserState>;
  managedPreview?: ManagedPreviewBinding;
};
export type ManagedPreviewBinding = {
  pluginId: string;
  viewId: string;
  sessionId: string;
  url: string;
  workspaceRoot: string;
  registeredRoot: string;
  label: string;
  browser: WorkspaceBrowserState;
  toolPath?: string;
};
export const emptyConversationWorkspace: ConversationWorkspaceState = {
  open: false, tabs: [], active: null, fileIndex: 0,
};

export function activateWorkspaceTab(state: ConversationWorkspaceState, tab: ConversationWorkspaceTab): ConversationWorkspaceState {
  return { ...state, tabs: state.tabs.includes(tab) ? state.tabs : [...state.tabs, tab], active: tab };
}

export function workspacePanelTitle(tab: ConversationWorkspaceTab | null) {
  return tab === 'changes' ? '文件变更' : tab === 'artifact' ? '工作流产物' : '对话工作区';
}

const isBrowser = (tab: ConversationWorkspaceTab | null) => tab === 'browser' || tab?.startsWith('browser:');

export function ConversationWorkspace({ id, titleId, snapshotSession, state, onStateChange, results, turn, workspaceRoot, expanded, onExpand, onClose, onReference, resources, onOpenWorkflowRun, diffComments, browserJump, controlledBrowserSession, onBrowserAttach, onBrowserComment, sideChatTitles, renderSideChat }: {
  id: string;
  titleId: string;
  state: ConversationWorkspaceState;
  onStateChange: (state: ConversationWorkspaceState) => void;
  results: ManagedConversationResult[];
  turn?: string;
  snapshotSession?: string;
  workspaceRoot?: string;
  expanded: boolean;
  onExpand?: () => void;
  onClose: () => void;
  onReference?: (path: string) => Promise<boolean>;
  resources?: ConversationResourceAccess;
  onOpenWorkflowRun?: (runId: string) => void;
  diffComments?: Omit<DiffCommentControls, 'source' | 'path'>;
  browserJump?: { tab: ConversationWorkspaceTab; jump: WorkspaceBrowserJump };
  controlledBrowserSession?: string;
  onBrowserAttach?: (image: File) => Promise<boolean>;
  onBrowserComment?: React.ComponentProps<typeof WorkspaceBrowser>['onComment'];
  sideChatTitles: ReadonlyMap<string, string>;
  renderSideChat: (sessionId: string) => ReactNode;
}) {
  const root = useRef<HTMLElement>(null);
  const positions = useRef(new Map<string, { top: number; left: number }>());
  const { active, tabs } = state;
  const paneId = id + '-pane';
  const tabId = (tab: ConversationWorkspaceTab) => id + '-' + encodeURIComponent(tab);
  function focusTab(tab: ConversationWorkspaceTab | null) {
    requestAnimationFrame(() => {
      const target = tab ? document.getElementById(tabId(tab)) : root.current?.querySelector<HTMLElement>('.conversation-workspace-add button');
      target?.focus({ preventScroll: true });
      target?.scrollIntoView({ block: 'nearest', inline: 'nearest' });
    });
  }
  function activate(tab: ConversationWorkspaceTab) {
    onStateChange(activateWorkspaceTab(state, tab));
    focusTab(tab);
  }
  function openTool(tab: Tool) {
    if (tab !== 'browser' || !tabs.includes('browser')) activate(tab);
    else activate(('browser:' + crypto.randomUUID()) as BrowserTab);
  }
  function closeTab(tab: ConversationWorkspaceTab) {
    const remaining = tabs.filter(item => item !== tab);
    const nextActive = active === tab ? remaining[Math.min(tabs.indexOf(tab), remaining.length - 1)] ?? null : active;
    if (tab === 'terminal' && state.terminalId) {
      void managedSessions.terminalClose(state.terminalId).catch(() => undefined);
    }
    const browserTabs = { ...state.browserTabs };
    const nativeId = browserTabs[tab]?.nativeId;
    if (nativeId) void closeNativeWorkspaceBrowser(nativeId);
    delete browserTabs[tab];
    onStateChange({
      ...state, tabs: remaining, active: nextActive,
      ...(isBrowser(tab) ? { browserTabs } : {}),
      ...(tab === 'terminal' ? { terminalId: undefined } : {}),
    });
    focusTab(nextActive);
  }
  function navigateTabs(event: KeyboardEvent, index: number) {
    const next = event.key === 'ArrowRight' ? (index + 1) % tabs.length
      : event.key === 'ArrowLeft' ? (index + tabs.length - 1) % tabs.length
        : event.key === 'Home' ? 0 : event.key === 'End' ? tabs.length - 1 : -1;
    if (event.key === 'Delete') {
      event.preventDefault();
      closeTab(tabs[index]);
    } else if (next >= 0) {
      event.preventDefault();
      activate(tabs[next]);
    }
  }
  const category = active === 'artifact' ? 'artifact' : 'change';
  const scopedTurn = state.change?.row.event.turn_id ?? turn;
  const candidates = results.filter(result => result.kind === category && (category === 'artifact' || result.row.event.turn_id === scopedTurn));
  const selection = (category === 'artifact' ? state.artifact : state.change) ?? candidates[candidates.length - 1];
  const changeSource = state.changeSource ?? (selection || !workspaceRoot ? 'turn' : 'workspace');
  const filePath = active?.startsWith('file:') ? active.slice(5) : undefined;
  const openFile = (path: string, line?: number) => onStateChange({
    ...activateWorkspaceTab(state, `file:${path}`), documentLocation: line ? { path, line } : undefined,
  });
  const expandedDirectories = state.expandedDirectories ?? [];
  const [previewPlugins, setPreviewPlugins] = useState<PluginItem[]>([]);
  useEffect(() => {
    let live = true;
    void agentApi.plugins().then(registry => {
      if (live) setPreviewPlugins((registry.items ?? []).filter(plugin => plugin.enabled && plugin.kind === 'plugin'));
    }).catch(() => {});
    return () => { live = false; };
  }, []);
  const previewViews = previewPlugins.flatMap(plugin => (plugin.views ?? []).filter(view => view.conversation_preview));
  const previewTitle = previewViews.find(view => view.id === state.managedPreview?.viewId)?.title
    ?? previewViews[0]?.title ?? tools.preview.label;
  const shortcuts = (Object.entries(tools) as Array<[Tool, (typeof tools)[Tool]]>)
    .filter(([tab]) => tab !== 'preview' || previewViews.length > 0)
    .map(([tab, item]) => ({ tab, icon: item.icon, label: tab === 'preview' ? previewTitle : item.label }));
  function tabCaption(tab: ConversationWorkspaceTab) {
    if (tab === 'preview') return previewTitle;
    if (tab === 'artifact') return '交付';
    if (tab.startsWith('file:')) return tab.slice(5).split('/').pop();
    if (tab.startsWith('side-chat:')) return sideChatTitles.get(tab.slice('side-chat:'.length)) || '侧会话';
    if (isBrowser(tab)) {
      const page = state.browserTabs?.[tab];
      const url = page?.history[page.index];
      return url ? new URL(url).host : '浏览器';
    }
    return tools[tab as Tool].label;
  }
  const sourceControls = active === 'changes' && workspaceRoot ? <div className="conversation-workspace-change-sources" role="group" aria-label="变更来源">
    <select aria-label="选择变更来源" value={changeSource} onChange={e => onStateChange({ ...state, changeSource: e.target.value as typeof changeSource })}>
      <option value="turn">本轮</option><option value="workspace">工作区变更</option>
      {snapshotSession && <option value="session">会话快照</option>}<option value="branch">分支比较</option>
    </select>
    <button type="button" className="btn" aria-pressed={changeSource === 'turn'}
      onClick={() => onStateChange({ ...state, changeSource: 'turn' })}>轮次变更</button>
    <button type="button" className="btn" aria-pressed={changeSource === 'workspace'}
      onClick={() => onStateChange({ ...state, changeSource: 'workspace' })}>工作区变更</button>
    {snapshotSession && <button type="button" className="btn" aria-pressed={changeSource === 'session'}
      onClick={() => onStateChange({ ...state, changeSource: 'session' })}>会话快照</button>}
    <button type="button" className="btn" aria-pressed={changeSource === 'branch'}
      onClick={() => onStateChange({ ...state, changeSource: 'branch' })}>分支比较</button>
  </div> : undefined;
  return <section ref={root} className="conversation-result-panel" id={id} aria-labelledby={titleId}>
    <h3 id={titleId} className="sr-only" tabIndex={-1} data-initial-focus>{workspacePanelTitle(active)}</h3>
    <header className="conversation-workspace-tabs">
      {tabs.length ? <div className="conversation-workspace-tablist" role="tablist" aria-label="已打开的标签页">
        {tabs.map((tab, index) => {
          const Icon = isBrowser(tab) ? PanelsTopLeft : tab.startsWith('side-chat:') ? MessageSquare : tab in tools ? tools[tab as Tool].icon : FileCode2;
          const caption = tabCaption(tab);
          return <div className="conversation-workspace-tab" data-active={active === tab} key={tab}>
            <button type="button" role="tab" id={tabId(tab)} aria-selected={active === tab}
              aria-controls={paneId} tabIndex={active === tab ? 0 : -1} title={tab.startsWith('file:') ? tab.slice(5) : caption}
              onClick={() => activate(tab)} onKeyDown={event => navigateTabs(event, index)}>
              <Icon size={14} aria-hidden="true" /><span>{caption}</span>
            </button>
            <button type="button" className="conversation-workspace-tab-close" aria-label={'关闭标签页 ' + caption}
              title={'关闭标签页 ' + caption} tabIndex={active === tab ? 0 : -1} onClick={() => closeTab(tab)}><X size={12} aria-hidden="true" /></button>
          </div>;
        })}
      </div> : null}
      <div className="conversation-workspace-tab-actions">
        <ActionMenu className="conversation-workspace-add" title="新建标签页" icon={<Plus size={16} aria-hidden="true" />}>
          {close => shortcuts.map(({ tab, icon: Icon, label }) => <ActionMenuItem key={tab} icon={<Icon size={15} />} label={label} onClick={() => { close(); openTool(tab); }} />)}
        </ActionMenu>
        {onExpand ? <button type="button" className="btn btn-icon" aria-label={expanded ? '退出大视图' : '扩大右侧栏'}
          title={expanded ? '退出大视图' : '扩大右侧栏'} onClick={onExpand}>{expanded ? <Minimize2 size={15} /> : <Maximize2 size={15} />}</button> : null}
        <button type="button" className="btn btn-icon conversation-result-close" aria-label="收起右侧栏" title="收起右侧栏" onClick={onClose}><PanelRight size={16} aria-hidden="true" /></button>
      </div>
    </header>
    <div className="conversation-workspace-pane" id={paneId} role={active ? 'tabpanel' : undefined} aria-labelledby={active ? tabId(active) : undefined}>
      {!active ? <div className="conversation-workspace-start">
        <h3>打开工具</h3>
        <div>{shortcuts.map(({ tab, icon: Icon, label }) => <button key={tab} type="button" className="btn" onClick={() => openTool(tab)}><Icon size={15} />{label}</button>)}</div>
      </div> : null}
      {changeSource !== 'turn' || !selection ? sourceControls : null}
      {active === 'changes' && changeSource === 'session' && workspaceRoot && snapshotSession && <SnapshotReview
        key={JSON.stringify([snapshotSession, workspaceRoot])} session={snapshotSession} workspace={workspaceRoot} idle={!!onReference} />}
      {active === 'changes' && changeSource === 'branch' && workspaceRoot && <BranchReview key={workspaceRoot} workspace={workspaceRoot} />}
      {active === 'changes' && changeSource === 'workspace' && workspaceRoot ? <WorkspaceGitReview key={workspaceRoot}
        workspace={workspaceRoot} selectedPath={state.gitPath} onOpen={openFile} onReference={onReference} diffComments={diffComments}
        onSelectPath={gitPath => onStateChange({ ...state, gitPath })} /> : null}
      {active === 'artifact' || (active === 'changes' && (changeSource === 'turn' || !workspaceRoot)) ? selection ? <ManagedConversationReviewPanel
        sourceControls={sourceControls} selection={selection} results={candidates} fileIndex={state.fileIndex}
        onSelect={result => onStateChange({ ...state, [category]: result, fileIndex: 0 })}
        onSelectFile={fileIndex => onStateChange({ ...state, fileIndex })}
        resources={resources} onOpenWorkflowRun={onOpenWorkflowRun} diffComments={diffComments} />
        : <div className="conversation-workspace-empty"><FileCode2 size={21} /><strong>{active === 'artifact' ? '暂无工作流产物' : '当前轮次没有变更记录'}</strong></div> : null}
      {active === 'files' && workspaceRoot ? <WorkspaceFiles key={workspaceRoot} workspace={workspaceRoot} expanded={expandedDirectories} target={state.directoryTarget} onOpen={openFile} onReference={onReference}
        onReview={gitPath => onStateChange({ ...activateWorkspaceTab(state, 'changes'), changeSource: 'workspace', gitPath })}
        onToggle={path => onStateChange({ ...state, expandedDirectories: expandedDirectories.includes(path)
          ? expandedDirectories.filter(entry => entry !== path) : [...expandedDirectories, path] })} /> : null}
      {filePath && workspaceRoot ? <WorkspaceDocument positions={positions.current} key={filePath} workspace={workspaceRoot} path={filePath}
        location={state.documentLocation?.path === filePath ? state.documentLocation : undefined} onReference={onReference} /> : null}
      {(filePath || active === 'files') && !workspaceRoot ? <p className="conversation-workspace-notice">请先选择一个工作区。</p> : null}
      {active && isBrowser(active) ? <WorkspaceBrowser key={active} state={state.browserTabs?.[active] ?? emptyWorkspaceBrowser}
        jump={browserJump?.tab === active ? browserJump.jump : undefined}
        controlledSession={controlledBrowserSession}
        onAttach={onBrowserAttach} onComment={onBrowserComment}
        onNavigate={page => onStateChange({ ...state, browserTabs: { ...state.browserTabs, [active]: page } })} /> : null}
      {active === 'preview' ? <ConversationManagedPreview workspaceRoot={workspaceRoot} plugins={previewPlugins}
        binding={state.managedPreview} onBindingChange={managedPreview => onStateChange({ ...state, managedPreview })}
        onAttach={onBrowserAttach} onComment={onBrowserComment} /> : null}
      {active?.startsWith('side-chat:') ? renderSideChat(active.slice('side-chat:'.length)) : null}
      {active === 'terminal' ? workspaceRoot ? <Suspense fallback={<p className="conversation-workspace-notice">正在载入终端…</p>}>
        <WorkspaceTerminal workspace={workspaceRoot} terminalId={state.terminalId}
          onStart={terminalId => onStateChange({ ...state, terminalId })}
          onStop={() => onStateChange({ ...state, terminalId: undefined })} />
      </Suspense> : <p className="conversation-workspace-notice">请先选择一个工作区。</p> : null}
    </div>
  </section>;
}
