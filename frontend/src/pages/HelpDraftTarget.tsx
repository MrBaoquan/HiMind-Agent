import { useEffect, useRef, useState } from 'react';
import { agentApi, type ExtensionWorkspaceSettings, type WorkspaceRegistrySnapshot } from '../services/agentApi';
import { managedProviderNames, managedSessions, type ManagedCatalog } from '../services/managedSessions';
import type { HelpRendered } from '../services/help';
import { BusyIndicator } from '../components/BusyIndicator';
import { stageHelpDraft } from './helpDraft';

function normalizedPath(value: string): string {
  const path = value.trim().replace(/^\\\\\?\\UNC\\/i, '\\\\').replace(/^\\\\\?\\/, '').replace(/\//g, '\\');
  return path.replace(/\\+$/, '').toLocaleLowerCase();
}

export function HelpDraftTarget({ rendered, requiresExtensionWorkspace = false, validate, onOpenConversation, onCancel }: {
  rendered: HelpRendered;
  requiresExtensionWorkspace?: boolean;
  validate: () => Promise<HelpRendered>;
  onOpenConversation: (projectId: string, name: string, path: string) => void;
  onCancel: () => void;
}) {
  const [registry, setRegistry] = useState<WorkspaceRegistrySnapshot>();
  const [extensionWorkspace, setExtensionWorkspace] = useState<ExtensionWorkspaceSettings>();
  const [projectId, setProjectId] = useState('');
  const [catalog, setCatalog] = useState<ManagedCatalog>();
  const [targetId, setTargetId] = useState('');
  const [issue, setIssue] = useState('');
  const [busy, setBusy] = useState(false);
  const [retry, setRetry] = useState(0);
  const alive = useRef(true);
  useEffect(() => { alive.current = true; return () => { alive.current = false; }; }, []);
  useEffect(() => {
    let canceled = false;
    setRegistry(undefined); setExtensionWorkspace(undefined); setProjectId(''); setIssue('');
    void Promise.all([
      agentApi.workspaceRegistry(),
      requiresExtensionWorkspace ? agentApi.extensionWorkspace() : Promise.resolve(undefined),
    ]).then(([value, extension]) => {
      if (canceled) return;
      setRegistry(value);
      setExtensionWorkspace(extension);
    })
      .catch(() => { if (!canceled) setIssue('无法读取项目，请重试。'); });
    return () => { canceled = true; };
  }, [retry, requiresExtensionWorkspace]);
  const extensionRootKey = extensionWorkspace?.valid ? normalizedPath(extensionWorkspace.root) : '';
  const eligibleProjects = registry?.projects.filter(project => !requiresExtensionWorkspace || Boolean(extensionRootKey
    && registry.workspaces.some(binding => binding.project_id === project.id
      && normalizedPath(binding.path) === extensionRootKey))) ?? [];
  const selectedBindings = registry?.workspaces.filter(binding => binding.project_id === projectId) ?? [];
  const selectedExtensionBinding = requiresExtensionWorkspace && extensionRootKey
    ? selectedBindings.find(binding => normalizedPath(binding.path) === extensionRootKey)
    : undefined;
  const selectedProjectEligible = Boolean(registry?.projects.some(project => project.id === projectId)
    && (!requiresExtensionWorkspace || selectedExtensionBinding));
  useEffect(() => {
    let canceled = false;
    setCatalog(undefined); setTargetId('');
    if (!projectId || !selectedProjectEligible) return;
    setIssue('');
    void managedSessions.list({ project_id: projectId, include_children: false, archived: false, limit: 100 })
      .then(value => { if (!canceled) setCatalog(value); })
      .catch(() => { if (!canceled) setIssue('无法读取目标对话，请重试。'); });
    return () => { canceled = true; };
  }, [projectId, retry, selectedProjectEligible]);
  const sessions = catalog?.sessions.filter(session => session.project_id === projectId
    && session.runtime_provider !== 'himind.builtin' && !catalog.summaries[session.session_id]?.archived
    && (!requiresExtensionWorkspace || Boolean(session.workspace_ref && normalizedPath(session.workspace_ref) === extensionRootKey))) ?? [];
  const target = sessions.find(session => session.session_id === targetId);

  async function stage() {
    if (!target || !registry || busy) return;
    setBusy(true); setIssue('');
    try {
      const latest = await validate();
      if (!alive.current) return;
      if (latest.status === 'blocked') throw new Error('任务条件已变化，请返回指南检查。');
      if (requiresExtensionWorkspace) {
        if (!rendered.package_sha256 || latest.package_sha256 !== rendered.package_sha256) {
          throw new Error('扩展包版本已变化，请返回帮助条目重新读取后再生成草稿。');
        }
        const [currentWorkspace, currentRegistry] = await Promise.all([
          agentApi.extensionWorkspace(), agentApi.workspaceRegistry(),
        ]);
        const currentRoot = currentWorkspace.valid ? normalizedPath(currentWorkspace.root) : '';
        const currentBinding = currentRegistry.workspaces.find(binding => binding.project_id === projectId
          && currentRoot && normalizedPath(binding.path) === currentRoot);
        if (!currentRoot || !currentBinding || currentRoot !== extensionRootKey) {
          throw new Error('目标项目已不再绑定当前扩展开发工作区，请重新选择；也可复制提示词后手动适配。');
        }
      }
      const live = await managedSessions.get(target.session_id);
      if (requiresExtensionWorkspace && (!live.session.workspace_ref
        || normalizedPath(live.session.workspace_ref) !== extensionRootKey)) {
        throw new Error('目标对话的实际工作区与扩展开发工作区不一致，请重新选择。');
      }
      // get() is authoritative for identity, state and archive-independent existence.
      let confirmation = await managedSessions.list({ project_id: projectId, include_children: false, archived: false, limit: 100 });
      const cursors = new Set<string>();
      while (!confirmation.sessions.some(session => session.session_id === target.session_id) && confirmation.next_cursor) {
        if (cursors.has(confirmation.next_cursor) || cursors.size >= 100) throw new Error('目标列表未能核实，请重新选择。');
        cursors.add(confirmation.next_cursor);
        confirmation = await managedSessions.list({ project_id: projectId, include_children: false, archived: false, limit: 100, cursor: confirmation.next_cursor });
      }
      if (!alive.current) return;
      if (!confirmation.sessions.some(session => session.session_id === target.session_id && session.project_id === projectId
        && session.runtime_provider === target.runtime_provider && !confirmation.summaries[session.session_id]?.archived
        && (!requiresExtensionWorkspace || Boolean(session.workspace_ref && normalizedPath(session.workspace_ref) === extensionRootKey)))) {
        throw new Error('目标对话已变化，请重新选择。');
      }
      stageHelpDraft(projectId, target, live, latest.text);
      const project = registry.projects.find(project => project.id === projectId);
      const path = (requiresExtensionWorkspace ? selectedExtensionBinding : selectedBindings[0])?.path || '';
      onOpenConversation(projectId, project?.name || '', path);
    } catch (error) {
      if (alive.current) setIssue(error instanceof Error ? error.message : '无法放入草稿，请检查目标对话后重试。');
    } finally { if (alive.current) setBusy(false); }
  }

  return <section className="help-target" aria-labelledby="help-target-title">
    <header className="help-target-heading"><h3 id="help-target-title">选择目标对话</h3>
      <p>{requiresExtensionWorkspace
        ? '只显示工作区路径与当前扩展开发工作区完全一致的项目；只放入空草稿，检查后再发送。'
        : '只放入空草稿，检查后再发送。'}</p></header>
    {issue ? <div role="alert" className="help-issue">{issue} <button type="button" className="btn" disabled={busy} onClick={() => setRetry(value => value + 1)}>重新读取</button></div> : null}
    {!registry && !issue ? <p role="status"><BusyIndicator />正在读取项目…</p> : null}
    {requiresExtensionWorkspace && registry && !extensionWorkspace && !issue ? <p role="status"><BusyIndicator />正在核实扩展开发工作区…</p> : null}
    {requiresExtensionWorkspace && extensionWorkspace && !extensionWorkspace.valid
      ? <p role="status">当前没有可用的扩展开发工作区。{extensionWorkspace.error || '请先在扩展开发设置中选择包含扩展目录的工作区。'}可复制提示词并在绑定正确工作区的客户端中适配。</p> : null}
    {registry && (!requiresExtensionWorkspace || extensionWorkspace !== undefined)
      && !eligibleProjects.length && (!requiresExtensionWorkspace || extensionWorkspace?.valid)
      ? <p role="status">{requiresExtensionWorkspace
        ? '找不到路径与当前扩展开发工作区一致的对话项目。请先登记该工作区；也可复制提示词并在绑定正确工作区的客户端中适配。'
        : registry.projects.length ? '没有可选项目。' : '还没有项目。请先在工作区登记项目。'}</p> : null}
    {eligibleProjects.length ? <label>项目<select aria-label="项目" value={projectId} disabled={busy} onChange={event => setProjectId(event.target.value)}>
      <option value="">请选择项目</option>
      {eligibleProjects.map(project => <option key={project.id} value={project.id}>{project.name}</option>)}
    </select></label> : null}
    {projectId && selectedProjectEligible && !catalog && !issue ? <p role="status"><BusyIndicator />正在读取对话…</p> : null}
    {catalog && !sessions.length ? <p role="status">此项目没有可接收的对话。请先在 AI 对话中新建。</p> : null}
    {sessions.length ? <label>目标对话<select aria-label="目标对话" value={targetId} disabled={busy} onChange={event => setTargetId(event.target.value)}>
      <option value="">请选择对话</option>
      {sessions.map(session => <option key={session.session_id} value={session.session_id}>
        {catalog?.summaries[session.session_id]?.title || '新对话'} · {managedProviderNames[session.runtime_provider]} · {session.session_id.slice(-6)}
      </option>)}
    </select></label> : null}
    {catalog?.next_cursor ? <button type="button" className="btn" disabled={busy} onClick={async () => {
      setBusy(true); setIssue('');
      try {
        const page = await managedSessions.list({ project_id: projectId, include_children: false, archived: false, limit: 100, cursor: catalog.next_cursor! });
        setCatalog(current => current ? { ...page, sessions: [...current.sessions, ...page.sessions],
          summaries: { ...current.summaries, ...page.summaries } } : page);
      } catch { setIssue('无法读取更多对话，请重试。'); }
      finally { setBusy(false); }
    }}>更多对话</button> : null}
    <div className="help-actions">
      <button type="button" className="btn" disabled={busy} onClick={onCancel}>取消</button>
      <button type="button" className="btn btn-primary" disabled={!target || busy || rendered.status === 'blocked'} onClick={() => void stage()}>
        {busy ? '正在核实目标…' : '放入目标草稿'}
      </button>
    </div>
  </section>;
}
