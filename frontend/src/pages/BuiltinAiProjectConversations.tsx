import { useEffect, useMemo, useRef, useState, type ReactNode } from 'react';
import { createPortal } from 'react-dom';
import { ArrowLeft, ChevronDown, ChevronRight, Folder, FolderOpen, MessageSquare, MoreHorizontal, SlidersHorizontal, X } from 'lucide-react';
import { useConversationSidebar } from '../components/ConversationSidebarContext';
import { FirstWorkspaceTitle } from '../components/HiMindBrand';
import { BusyIndicator } from '../components/BusyIndicator';
import { ModalSurface } from '../components/ModalSurface';
import { agentApi, type WorkspaceRegistrySnapshot } from '../services/agentApi';
import { managedSessions } from '../services/managedSessions';
import { WorkspaceConversationPanel } from './WorkspaceConversationPanel';
import type { ConversationSelection } from './ConversationProjectList';
import type { ConversationActionTarget } from '../work/requestLocation';
import type { NavigationTarget } from '../types';
import type { ConversationWorkSnapshot } from '../work/conversationActions';
import { WorkspaceFeedback, workspaceIssue, type WorkspaceIssue } from './WorkspaceFeedback';
import { descendantProjectIds, projectDisplayName, projectQualifiedName } from './workspaceProjectModel';
import { conversationPathKey, conversationWorkspaceBinding } from './conversationWorkspaceTarget';
import { ConversationEntryDraft } from './ConversationEntryDraft';
import { inspectEntryDraft, readEntryDraft, transferEntryDraft, type EntryDraftTransfer } from './conversationEntryDraftModel';
import './BuiltinAiProjectConversations.css';

export function BuiltinAiProjectConversations({ active = true, conversationStates, requestKey = '', draftRequestKey = '', requestDraft = false, workItemRequest, chooseUniqueProject = false, projectId, workspacePath: requestedPath, sessionId, actionTarget, messageSequence, onProjectChange, onOpenWorkflowRun, onOpenWorkflow, onOpenMission, onManageSkills, onManageProject, onBackToProjectActivity, onLocationChange }: {
  active?: boolean;
  conversationStates?: ConversationWorkSnapshot | null;
  requestKey?: string;
  draftRequestKey?: string;
  requestDraft?: boolean;
  workItemRequest?: string;
  chooseUniqueProject?: boolean;
  projectId: string;
  messageSequence?: number;
  onOpenMission?: (id: string) => void;
  workspacePath?: string;
  sessionId?: string;
  actionTarget?: ConversationActionTarget;
  onProjectChange: (id: string) => void;
  onOpenWorkflowRun?: (id: string) => void;
  onOpenWorkflow?: (workflow: import('./ConversationCapabilities').ConversationWorkflowSelection) => void;
  onManageSkills?: () => void;
  onManageProject?: (id: string) => void;
  onBackToProjectActivity?: () => void;
  onLocationChange?: (target: NavigationTarget) => void;
}) {
  const [registry, setRegistry] = useState<WorkspaceRegistrySnapshot | null>(null);
  const [issue, setIssue] = useState<WorkspaceIssue | null>(null);
  const [retry, setRetry] = useState(0);
  const [scope, setScope] = useState<Record<string, boolean>>({});
  const applicationSidebar = useConversationSidebar();
  const [projectExpansion, setProjectExpansion] = useState<Record<string, boolean>>(() => {
    try { const value = JSON.parse(localStorage.getItem('himind.project-expansion.v1') || '{}'); return value && typeof value === 'object' && !Array.isArray(value) ? value : {}; } catch { return {}; }
  });
  const preferredProject = useRef(projectId);
  useEffect(() => {
    try { localStorage.setItem('himind.project-expansion.v1', JSON.stringify(projectExpansion)); } catch { /* expansion remains in memory */ }
  }, [projectExpansion]);

  const [navigationTarget, setNavigationTarget] = useState<{ project: string; request: string; selection?: ConversationSelection } | null>(null);
  const [openedFolder, setOpenedFolder] = useState<{ project: string; path: string; request: string } | null>(null);
  const [folder, setFolder] = useState<{ path: string; name: string; project: string } | null>(null);
  const [folderBusy, setFolderBusy] = useState(false);
  const [folderIssue, setFolderIssue] = useState<WorkspaceIssue | null>(null);
  const [entryIssue, setEntryIssue] = useState('');
  const [entryContinuation, setEntryContinuation] = useState<{ request: EntryDraftTransfer; proceed: () => void } | null>(null);
  const [entryRevision, setEntryRevision] = useState(0);
  const [entryMode, setEntryMode] = useState<string | null>(null);
  const registryRequest = workItemRequest ? requestKey : '';
  const [loadedRegistryRequest, setLoadedRegistryRequest] = useState('');
  const resolvingHandoff = registryRequest !== loadedRegistryRequest && Boolean(registryRequest);
  const entryScope = requestedPath || '';
  function continueEntry(id: string, path: string | undefined, proceed: () => void) {
    if (!path || sessionId || selected && paths.length) { proceed(); return; }
    const request = inspectEntryDraft(entryScope, id, path);
    if (!request.source) { proceed(); return; }
    if (request.target && request.source !== request.target) { setEntryIssue(''); setEntryContinuation({ request, proceed }); return; }
    try {
      const result = transferEntryDraft(request, 'replace');
      setEntryIssue(result.sourceCleared ? '' : '草稿已带入目录，原入口的本机缓存暂未清理。');
      setEntryRevision(value => value + 1); proceed();
    } catch { setEntryContinuation({ request, proceed }); setEntryIssue('草稿尚未带入目录，原输入已保留。请重试或先复制草稿。'); }
  }
  function resolveEntry(mode: 'append' | 'retain') {
    if (!entryContinuation) return;
    try {
      transferEntryDraft(entryContinuation.request, mode);
      setEntryIssue(mode === 'retain' ? '新内容已保留，可从「未关联草稿」继续。' : ''); setEntryRevision(value => value + 1); entryContinuation.proceed(); setEntryContinuation(null);
    } catch (error) {
      const code = error instanceof Error ? error.message : '';
      setEntryIssue(code === 'ENTRY_DRAFT_TOO_LONG' ? '合并后超过 32000 字，请缩短其中一份草稿后再试。' : code === 'ENTRY_DRAFT_CHANGED' ? '其中一份草稿已变化，请取消后重新选择目录。' : '草稿未能保存，原输入已保留。请重试或先复制草稿。');
    }
  }
  const registryRevision = useRef(0);
  const registryRead = useRef<{ request: string; pending: Promise<WorkspaceRegistrySnapshot> } | null>(null);
  const hasRegistry = useRef(false);
  hasRegistry.current = Boolean(registry);
  const folderTarget = openedFolder?.project === projectId && openedFolder.request === requestKey ? openedFolder : null;
  const workspacePath = folderTarget?.path ?? requestedPath;

  function chooseProject(id: string, selection?: ConversationSelection) {
    applicationSidebar?.activate();
    setEntryMode(null);
    setOpenedFolder(null);
    setNavigationTarget({ project: id, request: requestKey, selection });
    onProjectChange(id);
  }

  function openProjectDraft(id: string) {
    continueEntry(id, registry?.workspaces.find(item => item.project_id === id)?.path, () => {
      setProjectExpansion(current => ({ ...current, [id]: true }));
      chooseProject(id);
    });
  }

  async function startScratch() {
    if (folderBusy) return;
    applicationSidebar?.activate();
    setFolderBusy(true); setFolderIssue(null);
    try {
      const project = await agentApi.createScratchConversationWorkspace();
      const revision = ++registryRevision.current;
      const fresh = await agentApi.workspaceRegistry();
      if (revision !== registryRevision.current) return;
      setRegistry(fresh);
      const binding = fresh.workspaces.find(row => row.project_id === project.id);
      if (!binding) throw new Error('临时目录未登记');
      continueEntry(project.id, binding.path, () => {
        setEntryMode(null); setNavigationTarget(null);
        setOpenedFolder({ project: project.id, path: binding.path, request: requestKey });
        onProjectChange(project.id);
      });
    } catch (error) { setFolderIssue(workspaceIssue(error, '未能打开临时目录。请先查看项目列表，草稿已保留。')); }
    finally { setFolderBusy(false); }
  }

  async function openFolder(path?: string) {
    if (folderBusy) return;
    applicationSidebar?.activate();
    setFolderBusy(true); setFolderIssue(null);
    try {
      const chosen = path || (await agentApi.pickWorkspaceDirectory()).path;
      if (!chosen) return;
      const revision = ++registryRevision.current;
      const fresh = await agentApi.workspaceRegistry();
      if (revision === registryRevision.current) { setRegistry(fresh); setIssue(null); }
      const binding = conversationWorkspaceBinding(fresh, chosen);
      if (binding) {
        continueEntry(binding.project_id, chosen, () => {
          setEntryMode(null);
          setNavigationTarget(null);
          setOpenedFolder({ project: binding.project_id, path: chosen, request: requestKey });
          onProjectChange(binding.project_id);
        });
      } else {
        setFolder({ path: chosen, name: chosen.split(/[\\/]/).filter(Boolean).pop() || '新项目', project: projectId && !fresh.workspaces.some(item => item.project_id === projectId) ? projectId : '' });
      }
    } catch (error) { setFolderIssue(workspaceIssue(error, '文件夹未打开，请重试。')); }
    finally { setFolderBusy(false); }
  }

  async function registerFolder() {
    if (!folder || folderBusy || (!folder.project && !folder.name.trim())) return;
    setFolderBusy(true); setFolderIssue(null);
    try {
      const id = folder.project || (await agentApi.upsertWorkspaceProject({ name: folder.name.trim(), initial_path: folder.path, create_only: true })).id;
      if (folder.project) await agentApi.bindWorkspacePath({ project_ref: id, path: folder.path });
      const revision = ++registryRevision.current;
      const fresh = await agentApi.workspaceRegistry();
      if (revision === registryRevision.current) { setRegistry(fresh); setIssue(null); }
      const chosenPath = folder.path;
      setFolder(null);
      continueEntry(id, chosenPath, () => {
        setEntryMode(null);
        setNavigationTarget(null);
        setOpenedFolder({ project: id, path: chosenPath, request: requestKey });
        onProjectChange(id);
      });
    } catch (error) { setFolderIssue(workspaceIssue(error, '目录未关联，请核对后重试。')); }
    finally { setFolderBusy(false); }
  }

  useEffect(() => {
    if (!active && hasRegistry.current) return;
    let canceled = false;
    const read = () => {
      const revision = ++registryRevision.current;
      const previous = registryRead.current;
      const pending = previous?.request === registryRequest ? previous.pending : agentApi.workspaceRegistry();
      registryRead.current = { request: registryRequest, pending };
      void pending.then(snapshot => {
        if (!canceled && revision === registryRevision.current) {
          setRegistry(snapshot);
          setLoadedRegistryRequest(registryRequest);
          setIssue(null);
        }
      }).catch(error => {
        if (!canceled && revision === registryRevision.current) setIssue(workspaceIssue(error, '无法读取项目，请重试。'));
      }).finally(() => {
        if (registryRead.current?.pending === pending) registryRead.current = null;
      });
    };
    // Warm just the project directory while the user is on another page.
    const warmup = active ? undefined : window.setTimeout(read, 250);
    if (active) read();
    return () => { canceled = true; window.clearTimeout(warmup); };
  }, [active, retry, registryRequest]);

  const projects = useMemo(() => registry?.projects.map(project => ({
    id: project.id,
    name: projectQualifiedName(registry.projects, project),
  })).sort((a, b) => a.name.localeCompare(b.name, 'zh-CN')) ?? [], [registry]);
  const projectLabels = useMemo(() => new Map(projects.map(({ id, name }) => [id, name])), [projects]);
  const usableProjects = useMemo(() => {
    const registered = new Set(registry?.workspaces.map(item => item.project_id));
    return projects.filter(project => registered.has(project.id));
  }, [projects, registry]);
  const targetBinding = useMemo(() => conversationWorkspaceBinding(registry, workspacePath, projectId), [registry, workspacePath, projectId]);
  const availableProjectId = projects.some(project => project.id === projectId) ? projectId : '';
  const activeProjectId = entryMode === requestKey ? '' : availableProjectId || targetBinding?.project_id
    || (chooseUniqueProject && !workspacePath && usableProjects.length === 1 ? usableProjects[0].id : '');
  if (!preferredProject.current && activeProjectId) preferredProject.current = activeProjectId;
  const collapsedProjects = useMemo(() => new Set((registry?.projects ?? []).filter(project =>
    !(projectExpansion[project.id] ?? project.id === preferredProject.current)).map(project => project.id)), [registry, projectExpansion, activeProjectId]);
  const navigationProjects = useMemo(() => [...(registry?.projects ?? [])]
    .sort((a, b) => (b.updated_at || b.created_at || '').localeCompare(a.updated_at || a.created_at || '')
      || projectDisplayName(a).localeCompare(projectDisplayName(b), 'zh-CN')), [registry]);
  const navigation = navigationTarget?.request === requestKey && navigationTarget.project === projectId ? navigationTarget : null;
  const panelProjectId = navigation?.selection ? navigation.project : activeProjectId;
  const scopeIds = useMemo(() => descendantProjectIds(registry?.projects ?? [], activeProjectId), [registry, activeProjectId]);
  const includeChildren = scopeIds.size > 1 && (scope[activeProjectId] ?? false);
  const paths = useMemo(() => {
    if (entryMode === requestKey) return [];
    const registered = (registry?.workspaces.filter(binding => includeChildren
      ? scopeIds.has(binding.project_id) : binding.project_id === activeProjectId) ?? [])
      .sort((a, b) => Number(b.project_id === activeProjectId) - Number(a.project_id === activeProjectId));
    // A requested child directory inherits its existing project binding only for
    // this conversation. This never writes a new workspace registration.
    if (!workspacePath || !targetBinding || registered.some(binding => conversationPathKey(binding.path) === conversationPathKey(workspacePath))) return registered;
    return [{ ...targetBinding, id: 'conversation-target:' + targetBinding.id, path: workspacePath }, ...registered];
  }, [registry, scopeIds, includeChildren, activeProjectId, workspacePath, targetBinding, entryMode, requestKey]);
  const selected = projects.some(project => project.id === activeProjectId);
  const unresolvedDirectory = Boolean(workspacePath) && !targetBinding && Boolean(registry);
  const initialPath = targetBinding && workspacePath ? paths.find(binding => conversationPathKey(binding.path) === conversationPathKey(workspacePath))?.path : undefined;

  const scratch = registry?.projects.some(project => project.id === activeProjectId && /^临时对话 [0-9a-f]{8}$/.test(project.name))
    && paths.some(binding => /[\\/]conversation-workspaces[\\/][0-9a-f]{32}$/i.test(binding.path));
  const scratchButton = <button type="button" className="btn btn-quiet" disabled={folderBusy} onClick={() => void startScratch()}
    title="独立空目录，默认仅文字。可改名或移除登记。"><MessageSquare size={15} aria-hidden="true" />临时对话</button>;
  const picker = (directory?: ReactNode, showProject = true) => {
    const actions = <div className="conversation-context-actions">
      {scratchButton}
      <button type="button" className="conversation-context-action" disabled={folderBusy} onClick={() => void openFolder()}><FolderOpen size={15} aria-hidden="true" /><span>{folderBusy ? '正在打开…' : '打开文件夹'}</span></button>
      {scopeIds.size > 1 ? <label className="conversation-context-scope"><span>包含子项目会话</span><input type="checkbox" role="switch" aria-label="包含子项目会话" checked={includeChildren} onChange={event => {
        const include = event.target.checked;
        setScope(current => ({ ...current, [activeProjectId]: include }));
      }} /></label> : null}
      {selected && onManageProject ? <button type="button" className="conversation-context-action" onClick={() => onManageProject(activeProjectId)}><SlidersHorizontal size={15} aria-hidden="true" /><span>管理项目</span><ChevronRight size={13} aria-hidden="true" /></button> : null}
    </div>;
    return <div className="conversation-context-picker">
      <div className="conversation-context-summary">
        {showProject ? <label className="conversation-context-project">
          <span className="conversation-context-project-icon"><Folder size={17} aria-hidden="true" /></span>
          <span className="conversation-context-project-copy"><span>当前项目</span><select aria-label="项目" value={selected ? activeProjectId : ''} title={projectLabels.get(activeProjectId)} onChange={event => {
            setOpenedFolder(null); setNavigationTarget(null); onProjectChange(event.target.value);
          }}><option value="">请选择项目</option>{projects.map(project => <option key={project.id} value={project.id}>{project.name}</option>)}</select></span>
          <ChevronDown size={13} aria-hidden="true" />
        </label> : null}
        {directory ? <div className="conversation-context-directory" title={workspacePath || initialPath}>{directory}</div> : null}
      </div>
      {onBackToProjectActivity ? <button type="button" className="conversation-context-action" onClick={onBackToProjectActivity}><ArrowLeft size={15} aria-hidden="true" /><span>返回项目工作记录</span></button> : null}
      {directory ? actions : <details className="conversation-project-menu" onKeyDown={event => { if (event.key === 'Escape') { event.currentTarget.open = false; event.currentTarget.querySelector('summary')?.focus(); } }} onBlur={event => { if (!event.currentTarget.contains(event.relatedTarget as Node | null)) event.currentTarget.open = false; }} onClick={event => { if (event.target instanceof Element && event.target.closest('button')) event.currentTarget.open = false; }}>
        <summary className="btn btn-icon conversation-subtle-action" aria-label="项目操作" title="项目操作"><MoreHorizontal size={16} aria-hidden="true" /></summary>{actions}
      </details>}
    </div>;
  };

  const firstWorkspace = registry && !unresolvedDirectory && !projects.length;
  const welcome = <div className="builtin-ai-project-welcome">
    {firstWorkspace ? <FirstWorkspaceTitle title="开始新对话" /> : (
      <h2 tabIndex={-1} data-conversation-entry>{unresolvedDirectory ? '为草稿关联工作目录' : '开始新对话'}</h2>
    )}
    {!registry && !issue ? <p role="status"><BusyIndicator />正在读取项目…</p> : null}
    {unresolvedDirectory ? <code>{workspacePath}</code> : null}
    <ConversationEntryDraft scope={entryScope} busy={folderBusy} label={unresolvedDirectory ? '关联此目录继续' : '选择工作目录'} onContinue={() => void openFolder(unresolvedDirectory ? workspacePath : undefined)} />
    <div className="conversation-start-actions">
      {projects.length && !unresolvedDirectory ? <label><span className="sr-only">项目</span><select aria-label="项目" value="" onChange={event => {
        if (event.target.value) openProjectDraft(event.target.value);
      }}>
        <option value="">最近项目</option>{navigationProjects.map(project => <option key={project.id} value={project.id}>{projectLabels.get(project.id)}</option>)}
      </select></label> : null}
      {!unresolvedDirectory && scratchButton}
      {!unresolvedDirectory && <small>临时对话使用独立空目录，记录和文件会保留在本机。</small>}
    </div>

  </div>;

  return <div className="builtin-ai-project-conversations conversation-first-page" aria-label="AI 项目对话">
    {!registry && applicationSidebar?.host ? createPortal(<div className="main-sidebar-loading" role="status">
      {issue ? <><span>项目暂未读入</span><button className="btn btn-quiet" onClick={() => { setIssue(null); setRetry(value => value + 1); }}>重试</button></> : <><BusyIndicator size={14} /><span>读取项目与对话…</span></>}
    </div>, applicationSidebar.host) : null}
    {folderIssue && !folder ? <WorkspaceFeedback issue={folderIssue} onRetry={() => void openFolder()} /> : null}
    {issue ? <WorkspaceFeedback issue={issue} onRetry={() => { setIssue(null); setRetry(value => value + 1); }} /> : null}
    {entryIssue && !entryContinuation ? <p className="conversation-entry-notice" role="status">{entryIssue}</p> : null}
    {scratch && <div className="conversation-entry-notice">临时目录 · 权限以输入框为准，关闭后保留内容。
      {onManageProject ? <button type="button" className="btn btn-quiet" onClick={() => onManageProject(activeProjectId)}>改名转为项目或移除登记</button> : '在项目管理中改名转为项目或移除登记。'}
      移除登记会保留磁盘文件。</div>}
    {selected && readEntryDraft(entryScope) ? <div className="conversation-entry-notice"><button className="btn btn-quiet" onClick={() => { setEntryMode(requestKey); setOpenedFolder(null); setNavigationTarget(null); }}>未关联草稿</button></div> : null}
    {resolvingHandoff ? <div className="builtin-ai-project-welcome">
      {!issue ? <p role="status"><BusyIndicator />正在读取项目…</p> : null}
    </div> : registry && !unresolvedDirectory ? <WorkspaceConversationPanel
        key={JSON.stringify([panelProjectId, includeChildren, initialPath, sessionId ? requestKey : '', draftRequestKey, entryRevision, !selected && Boolean(navigation?.selection)])}
        active={active} projectId={panelProjectId} includeChildren={includeChildren} paths={paths}
        conversationStates={conversationStates}
        initialPath={initialPath} initialSessionId={sessionId} initialActionTarget={actionTarget} initialMessageSequence={messageSequence} initialSelection={navigation?.selection}
        initialDraft={requestDraft || Boolean(folderTarget) || Boolean(navigation && !navigation.selection)} initialReadingView={Boolean(folderTarget)}
        workItemRequest={initialPath && !sessionId && !navigation && !folderTarget ? workItemRequest : undefined}
        projectLabels={projectLabels} context={selected ? picker : undefined}
        welcome={!selected || !paths.length ? welcome : undefined}
        projectNavigation={{
          projects: navigationProjects,
          registryRevision: registry.revision || registry.updated_at,
          collapsed: collapsedProjects,
          folderBusy,
          onToggle: id => setProjectExpansion(current => ({ ...current, [id]: collapsedProjects.has(id) })),
          onOpenFolder: () => void openFolder(),
          onNewChat: openProjectDraft,
          onManage: onManageProject,
          onOpenProject: id => { setProjectExpansion(current => ({ ...current, [id]: true })); chooseProject(id); },
          onSelect: chooseProject,
        }}
        onRevealResult={(path, sessionId) => managedSessions.revealResult(sessionId, path).then(() => undefined)}
        onOpenWorkflowRun={onOpenWorkflowRun}
        onOpenWorkflow={onOpenWorkflow}
        onOpenMission={onOpenMission}
        onManageSkills={onManageSkills}
        onLocationChange={onLocationChange}
        onAddDirectory={() => void openFolder()}
      /> : <>
        <div className="workspace-conversations-toolbar builtin-ai-project-picker"><strong>对话</strong></div>
        {welcome}
      </>}
    {active && entryContinuation ? <ModalSurface className="conversation-entry-conflict" titleId="conversation-entry-conflict-title" onClose={() => { setEntryContinuation(null); setEntryIssue(''); }}>
      <header className="modal-head"><strong id="conversation-entry-conflict-title">{entryContinuation.request.target ? '此目录已有草稿' : '继续目录草稿'}</strong><button className="btn btn-icon" aria-label="取消草稿衔接" onClick={() => { setEntryContinuation(null); setEntryIssue(''); }}><X size={16} /></button></header>
      <p>可把新内容追加到目录草稿；也可继续原草稿，新内容会保留在此入口。</p>
      <div className="conversation-entry-conflict-drafts"><section><h3>目录原草稿</h3><p>{entryContinuation.request.target}</p></section><section><h3>新写的内容</h3><p>{entryContinuation.request.source}</p></section></div>
      {entryIssue ? <p role="status">{entryIssue}</p> : null}
      <div className="conversation-entry-conflict-actions"><button className="btn" onClick={() => resolveEntry('retain')}>继续原草稿</button><button className="btn btn-primary" onClick={() => resolveEntry('append')}>追加新内容</button></div>
    </ModalSurface> : null}
    {active && folder ? <ModalSurface className="conversation-folder-dialog" titleId="conversation-folder-title" fallbackFocus={() => document.querySelector<HTMLElement>('.conversation-projects > details > summary, .conversation-project-menu > summary, .builtin-ai-project-welcome button')} onClose={() => { if (!folderBusy) setFolder(null); }}>
      <header className="modal-head"><strong id="conversation-folder-title">关联项目目录</strong><button type="button" className="btn btn-icon" aria-label="关闭" disabled={folderBusy} onClick={() => setFolder(null)}><X size={16} /></button></header>
      <form onSubmit={event => { event.preventDefault(); void registerFolder(); }}>
        <div className="conversation-folder-body">
          <code>{folder.path}</code>
          <label>项目<select aria-label="关联到项目" value={folder.project} disabled={folderBusy} onChange={event => setFolder({ ...folder, project: event.target.value })}><option value="">创建新项目</option>{projects.map(project => <option key={project.id} value={project.id}>{project.name}</option>)}</select></label>
          {!folder.project ? <label>项目名称<input aria-label="项目名称" value={folder.name} maxLength={120} required disabled={folderBusy} onChange={event => setFolder({ ...folder, name: event.target.value })} /></label> : null}
          {folderIssue ? <WorkspaceFeedback issue={folderIssue} /> : null}
        </div>
        <footer className="modal-actions"><button type="button" className="btn" disabled={folderBusy} onClick={() => setFolder(null)}>取消</button><button type="submit" className="btn btn-primary" disabled={folderBusy || (!folder.project && !folder.name.trim())}>{folderBusy ? '正在关联…' : '关联并打开对话'}</button></footer>
      </form>
    </ModalSurface> : null}
  </div>;
}
