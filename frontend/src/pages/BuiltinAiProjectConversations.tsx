import { useEffect, useId, useMemo, useRef, useState, type ReactNode } from 'react';
import { FolderOpen, MoreHorizontal, X } from 'lucide-react';
import { BusyIndicator } from '../components/BusyIndicator';
import { ModalSurface } from '../components/ModalSurface';
import { agentApi, type WorkspaceRegistrySnapshot } from '../services/agentApi';
import { managedSessions } from '../services/managedSessions';
import { WorkspaceConversationPanel } from './WorkspaceConversationPanel';
import { WorkspaceSessionHistoryPanel } from './WorkspaceSessionHistoryPanel';
import { WorkspaceFeedback, workspaceIssue, type WorkspaceIssue } from './WorkspaceFeedback';
import { descendantProjectIds, projectQualifiedName } from './workspaceProjectModel';
import { conversationPathKey, conversationWorkspaceBinding } from './conversationWorkspaceTarget';
import './BuiltinAiProjectConversations.css';

export function BuiltinAiProjectConversations({ active = true, requestKey = '', chooseUniqueProject = false, projectId, workspacePath: requestedPath, onProjectChange, onOpenWorkflowRun, onManageProject }: {
  active?: boolean;
  requestKey?: string;
  chooseUniqueProject?: boolean;
  projectId: string;
  workspacePath?: string;
  onProjectChange: (id: string) => void;
  onOpenWorkflowRun?: (id: string) => void;
  onManageProject?: (id: string) => void;
}) {
  const [registry, setRegistry] = useState<WorkspaceRegistrySnapshot | null>(null);
  const [issue, setIssue] = useState<WorkspaceIssue | null>(null);
  const [retry, setRetry] = useState(0);
  const [scope, setScope] = useState<Record<string, boolean>>({});
  const [openedFolder, setOpenedFolder] = useState<{ project: string; path: string; request: string } | null>(null);
  const [folder, setFolder] = useState<{ path: string; name: string; project: string } | null>(null);
  const [folderBusy, setFolderBusy] = useState(false);
  const [folderIssue, setFolderIssue] = useState<WorkspaceIssue | null>(null);
  const [externalHistory, setExternalHistory] = useState(false);
  const externalTitleId = useId();
  const registryRevision = useRef(0);
  const registryRead = useRef<Promise<WorkspaceRegistrySnapshot> | null>(null);
  const hasRegistry = useRef(false);
  hasRegistry.current = Boolean(registry);
  const workspacePath = openedFolder?.project === projectId && openedFolder.request === requestKey ? openedFolder.path : requestedPath;

  async function openFolder(path?: string) {
    if (folderBusy) return;
    setFolderBusy(true); setFolderIssue(null);
    try {
      const chosen = path || (await agentApi.pickWorkspaceDirectory()).path;
      if (!chosen) return;
      const revision = ++registryRevision.current;
      const fresh = await agentApi.workspaceRegistry();
      if (revision === registryRevision.current) { setRegistry(fresh); setIssue(null); }
      const binding = conversationWorkspaceBinding(fresh, chosen);
      if (binding) {
        setOpenedFolder({ project: binding.project_id, path: chosen, request: requestKey });
        onProjectChange(binding.project_id);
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
      setOpenedFolder({ project: id, path: folder.path, request: requestKey });
      onProjectChange(id); setFolder(null);
    } catch (error) { setFolderIssue(workspaceIssue(error, '目录未关联，请核对后重试。')); }
    finally { setFolderBusy(false); }
  }

  useEffect(() => {
    if (!active) setExternalHistory(false);
    if (!active && hasRegistry.current) return;
    let canceled = false;
    const read = () => {
      const revision = ++registryRevision.current;
      const pending = registryRead.current ?? agentApi.workspaceRegistry();
      registryRead.current = pending;
      void pending.then(snapshot => {
        if (!canceled && revision === registryRevision.current) { setRegistry(snapshot); setIssue(null); }
      }).catch(error => {
        if (active && !canceled && revision === registryRevision.current) setIssue(workspaceIssue(error, '无法读取项目，请重试。'));
      }).finally(() => {
        if (registryRead.current === pending) registryRead.current = null;
      });
    };
    // Warm just the project directory while the user is on another page.
    const warmup = active ? undefined : window.setTimeout(read, 250);
    if (active) read();
    return () => { canceled = true; window.clearTimeout(warmup); };
  }, [active, retry]);

  const projects = useMemo(() => registry?.projects.map(project => ({
    id: project.id,
    name: projectQualifiedName(registry.projects, project),
  })).sort((a, b) => a.name.localeCompare(b.name, 'zh-CN')) ?? [], [registry]);
  const projectLabels = useMemo(() => new Map(projects.map(({ id, name }) => [id, name])), [projects]);
  const historyProjectNames = useMemo(() => Object.fromEntries(projectLabels), [projectLabels]);
  const usableProjects = useMemo(() => {
    const registered = new Set(registry?.workspaces.map(item => item.project_id));
    return projects.filter(project => registered.has(project.id));
  }, [projects, registry]);
  const targetBinding = useMemo(() => conversationWorkspaceBinding(registry, workspacePath, projectId), [registry, workspacePath, projectId]);
  const availableProjectId = projects.some(project => project.id === projectId) ? projectId : '';
  const activeProjectId = availableProjectId || targetBinding?.project_id
    || (chooseUniqueProject && !workspacePath && usableProjects.length === 1 ? usableProjects[0].id : '');
  const scopeIds = useMemo(() => descendantProjectIds(registry?.projects ?? [], activeProjectId), [registry, activeProjectId]);
  const includeChildren = scopeIds.size > 1 && (scope[activeProjectId] ?? false);
  const paths = useMemo(() => {
    const registered = (registry?.workspaces.filter(binding => includeChildren
      ? scopeIds.has(binding.project_id) : binding.project_id === activeProjectId) ?? [])
      .sort((a, b) => Number(b.project_id === activeProjectId) - Number(a.project_id === activeProjectId));
    // A requested child directory inherits its existing project binding only for
    // this conversation. This never writes a new workspace registration.
    if (!workspacePath || !targetBinding || registered.some(binding => conversationPathKey(binding.path) === conversationPathKey(workspacePath))) return registered;
    return [{ ...targetBinding, id: 'conversation-target:' + targetBinding.id, path: workspacePath }, ...registered];
  }, [registry, scopeIds, includeChildren, activeProjectId, workspacePath, targetBinding]);
  const selected = projects.some(project => project.id === activeProjectId);
  const unresolvedDirectory = Boolean(workspacePath) && !targetBinding && Boolean(registry);
  const initialPath = targetBinding && workspacePath ? paths.find(binding => conversationPathKey(binding.path) === conversationPathKey(workspacePath))?.path : undefined;

  const picker = (directory?: ReactNode) => <div className="conversation-context-picker">
    <label className="workspace-conversations-context-select"><span>项目</span><select aria-label="项目" value={selected ? activeProjectId : ''} title={projectLabels.get(activeProjectId)} onChange={event => {
      setOpenedFolder(null);
      onProjectChange(event.target.value);
    }}>
      <option value="">请选择项目</option>
      {projects.map(project => <option key={project.id} value={project.id}>{project.name}</option>)}
    </select></label>
    <details className="conversation-project-menu" onKeyDown={event => { if (event.key === 'Escape') { event.currentTarget.open = false; event.currentTarget.querySelector('summary')?.focus(); } }} onBlur={event => { if (!event.currentTarget.contains(event.relatedTarget as Node | null)) event.currentTarget.open = false; }} onClick={event => { if (event.target instanceof Element && event.target.closest('button')) event.currentTarget.open = false; }}>
      <summary className="btn btn-icon conversation-subtle-action" aria-label={directory ? '项目与目录' : '项目操作'} title={directory ? '项目与目录' : '项目操作'}>{directory ? <FolderOpen size={16} aria-hidden="true" /> : <MoreHorizontal size={16} aria-hidden="true" />}</summary>
      <div>{directory ? <div className="conversation-project-directory">{directory}</div> : null}<button type="button" className="btn" disabled={folderBusy} onClick={() => void openFolder()}><FolderOpen size={16} aria-hidden="true" />打开文件夹</button>
        {scopeIds.size > 1 ? <label className="workspace-conversations-context-select"><span>历史范围</span><select aria-label="项目数据范围" value={includeChildren ? 'descendants' : 'self'} onChange={event => {
          const include = event.target.value === 'descendants';
          setScope(current => ({ ...current, [activeProjectId]: include }));
        }}><option value="self">仅此项目</option><option value="descendants">包含子项目</option></select></label> : null}
        {selected && onManageProject ? <button type="button" className="btn" onClick={() => onManageProject(activeProjectId)}>管理项目</button> : null}</div>
    </details>
  </div>;

  return <div className="builtin-ai-project-conversations conversation-first-page" aria-label="AI 项目对话">
    {folderIssue && !folder ? <WorkspaceFeedback issue={folderIssue} onRetry={() => void openFolder()} /> : null}
    {issue ? <WorkspaceFeedback issue={issue} onRetry={() => { setIssue(null); setRetry(value => value + 1); }} /> : null}
    {selected && !unresolvedDirectory ? <WorkspaceConversationPanel
        key={JSON.stringify([activeProjectId, includeChildren, initialPath])}
        active={active} projectId={activeProjectId} includeChildren={includeChildren} paths={paths}
        initialPath={initialPath} projectLabels={projectLabels} context={picker}
        onRevealResult={(path, sessionId) => managedSessions.revealResult(sessionId, path).then(() => undefined)}
        onOpenWorkflowRun={onOpenWorkflowRun}
        onAddDirectory={() => void openFolder()}
        onOpenExternalHistory={() => setExternalHistory(true)}
      /> : <>
        <div className="workspace-conversations-toolbar builtin-ai-project-picker"><strong>对话</strong></div>
        <div className="builtin-ai-project-welcome">
          <h2 tabIndex={-1} data-conversation-entry>{unresolvedDirectory ? '关联工作目录' : '开始新对话'}</h2>
          {!registry && !issue ? <p role="status"><BusyIndicator />正在读取项目…</p> : null}
          {unresolvedDirectory ? <code>{workspacePath}</code> : null}
          <div className="conversation-start-actions">
            {projects.length && !unresolvedDirectory ? <label><span className="sr-only">项目</span><select aria-label="项目" value="" onChange={event => { if (event.target.value) onProjectChange(event.target.value); }}>
              <option value="">选择项目</option>{projects.map(project => <option key={project.id} value={project.id}>{project.name}</option>)}
            </select></label> : null}
            <button type="button" className={projects.length && !unresolvedDirectory ? 'btn' : 'btn btn-primary'} disabled={folderBusy} onClick={() => void openFolder(unresolvedDirectory ? workspacePath : undefined)}><FolderOpen size={16} aria-hidden="true" />{folderBusy ? '正在打开…' : unresolvedDirectory ? '关联此目录' : '打开文件夹'}</button>
          </div>
        </div>
      </>}
    {active && externalHistory && selected ? <ModalSurface className="conversation-external-history" titleId={externalTitleId} onClose={() => setExternalHistory(false)}>
      <header className="modal-head"><strong id={externalTitleId}>外部会话历史</strong><button type="button" className="btn btn-icon" aria-label="关闭外部会话历史" data-initial-focus onClick={() => setExternalHistory(false)}><X size={16} aria-hidden="true" /></button></header>
      <WorkspaceSessionHistoryPanel projectId={activeProjectId} includeChildren={includeChildren} projectNames={historyProjectNames} externalOnly />
    </ModalSurface> : null}
    {active && folder ? <ModalSurface className="conversation-folder-dialog" titleId="conversation-folder-title" fallbackFocus={() => document.querySelector<HTMLElement>('.conversation-project-menu > summary, .builtin-ai-project-welcome button')} onClose={() => { if (!folderBusy) setFolder(null); }}>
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
