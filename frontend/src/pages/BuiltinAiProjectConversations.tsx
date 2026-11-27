import { useEffect, useMemo, useState } from 'react';
import { MessageSquareText } from 'lucide-react';
import { BusyIndicator } from '../components/BusyIndicator';
import { agentApi, type WorkspaceRegistrySnapshot } from '../services/agentApi';
import { managedSessions } from '../services/managedSessions';
import { WorkspaceConversationPanel } from './WorkspaceConversationPanel';
import { WorkspaceFeedback, workspaceIssue, type WorkspaceIssue } from './WorkspaceFeedback';
import { descendantProjectIds, projectQualifiedName } from './workspaceProjectModel';
import { conversationPathKey, conversationWorkspaceBinding } from './conversationWorkspaceTarget';
import './BuiltinAiProjectConversations.css';

export function BuiltinAiProjectConversations({ projectId, workspacePath, onProjectChange, onOpenHelp, onOpenWorkflowRun }: {
  projectId: string;
  workspacePath?: string;
  onProjectChange: (id: string) => void;
  onOpenHelp?: () => void;
  onOpenWorkflowRun?: (id: string) => void;
}) {
  const [registry, setRegistry] = useState<WorkspaceRegistrySnapshot | null>(null);
  const [issue, setIssue] = useState<WorkspaceIssue | null>(null);
  const [retry, setRetry] = useState(0);
  const [scope, setScope] = useState<Record<string, boolean>>({});

  useEffect(() => {
    let canceled = false;
    void agentApi.workspaceRegistry().then(snapshot => {
      if (!canceled) setRegistry(snapshot);
    }).catch(error => {
      if (!canceled) setIssue(workspaceIssue(error, '无法读取项目，请重试。'));
    });
    return () => { canceled = true; };
  }, [retry]);

  const projects = useMemo(() => registry?.projects.map(project => ({
    id: project.id,
    name: projectQualifiedName(registry.projects, project),
  })).sort((a, b) => a.name.localeCompare(b.name, 'zh-CN')) ?? [], [registry]);
  const projectLabels = useMemo(() => new Map(projects.map(({ id, name }) => [id, name])), [projects]);
  const targetBinding = useMemo(() => conversationWorkspaceBinding(registry, workspacePath, projectId), [registry, workspacePath, projectId]);
  const activeProjectId = projectId || targetBinding?.project_id || '';
  const scopeIds = useMemo(() => descendantProjectIds(registry?.projects ?? [], activeProjectId), [registry, activeProjectId]);
  const includeChildren = scopeIds.size > 1 && (scope[activeProjectId] ?? true);
  const paths = useMemo(() => {
    const registered = registry?.workspaces.filter(binding => includeChildren
      ? scopeIds.has(binding.project_id) : binding.project_id === activeProjectId) ?? [];
    // A requested child directory inherits its existing project binding only for
    // this conversation. This never writes a new workspace registration.
    if (!workspacePath || !targetBinding || registered.some(binding => conversationPathKey(binding.path) === conversationPathKey(workspacePath))) return registered;
    return [{ ...targetBinding, id: 'conversation-target:' + targetBinding.id, path: workspacePath }, ...registered];
  }, [registry, scopeIds, includeChildren, activeProjectId, workspacePath, targetBinding]);
  const selected = projects.some(project => project.id === activeProjectId);
  const unresolvedDirectory = Boolean(workspacePath) && !targetBinding;
  const initialPath = targetBinding && workspacePath ? paths.find(binding => conversationPathKey(binding.path) === conversationPathKey(workspacePath))?.path : undefined;

  const picker = <div className="conversation-context-picker">
    <label className="workspace-conversations-context-select"><span>项目</span><select aria-label="项目" value={selected ? activeProjectId : ''} onChange={event => onProjectChange(event.target.value)}>
      <option value="">请选择项目</option>
      {projects.map(project => <option key={project.id} value={project.id}>{project.name}</option>)}
    </select></label>
    {scopeIds.size > 1 ? <label className="workspace-conversations-context-select"><span>范围</span><select aria-label="项目数据范围" value={includeChildren ? 'descendants' : 'self'} onChange={event => {
      const include = event.target.value === 'descendants';
      setScope(current => ({ ...current, [activeProjectId]: include }));
    }}>
      <option value="self">仅此项目</option>
      <option value="descendants">包含子项目</option>
    </select></label> : null}
  </div>;

  return <div className="builtin-ai-project-conversations conversation-first-page" aria-label="AI 项目对话">
    {issue ? <WorkspaceFeedback issue={issue} onRetry={() => { setIssue(null); setRetry(value => value + 1); }} /> :
      !registry ? <p className="workspace-conversation-empty" role="status"><BusyIndicator />正在读取项目…</p> :
      selected && !unresolvedDirectory ? <WorkspaceConversationPanel
        key={JSON.stringify([activeProjectId, includeChildren, initialPath])}
        projectId={activeProjectId} includeChildren={includeChildren} paths={paths}
        initialPath={initialPath} projectLabels={projectLabels} context={picker}
        onRevealResult={(path, sessionId) => managedSessions.revealResult(sessionId, path).then(() => undefined)}
        onOpenHelp={onOpenHelp}
        onOpenWorkflowRun={onOpenWorkflowRun}
      /> : <>
        {projects.length ? <div className="workspace-conversations-toolbar builtin-ai-project-picker">{picker}</div> : null}
        <div className="builtin-ai-project-welcome">
          <MessageSquareText size={26} aria-hidden="true" />
          <h2>{unresolvedDirectory ? '此目录尚未关联到项目' : projects.length ? '选择一个项目，开始对话' : '还没有项目'}</h2>
          <p>{unresolvedDirectory ? '请先在工作区关联这个目录，再打开对话。' : projects.length ? '对话、草稿和工作结果会留在各自的项目里。' : '请先在工作区登记项目。'}</p>
          {unresolvedDirectory ? <code>{workspacePath}</code> : null}
          {onOpenHelp ? <button type="button" className="btn" onClick={onOpenHelp}>查看能做什么</button> : null}
        </div>
      </>}
  </div>;
}
