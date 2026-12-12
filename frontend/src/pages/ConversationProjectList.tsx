import { useEffect, useLayoutEffect, useState, type ReactNode, type SyntheticEvent } from 'react';
import { ChevronDown, ChevronRight, Folder, FolderOpen, MoreHorizontal, Plus, Settings } from 'lucide-react';
import { ActionMenu, ActionMenuItem } from '../components/ActionMenu';
import type { WorkspaceRegistryProject } from '../services/agentApi';
import { managedSessions, type ManagedCatalog, type ManagedSession } from '../services/managedSessions';
import { projectDisplayName } from './workspaceProjectModel';

export type ConversationSelection = {
  session: ManagedSession;
  summary?: ManagedCatalog['summaries'][string];
  details?: boolean;
  fromProject?: boolean;
};

export type ConversationProjectNavigation = {
  projects: WorkspaceRegistryProject[];
  collapsed: ReadonlySet<string>;
  folderBusy: boolean;
  onToggle: (id: string) => void;
  onOpenFolder: () => void;
  onNewChat: (id: string) => void;
  onManage?: (id: string) => void;
  onSelect: (id: string, selection: ConversationSelection) => void;
};

export function useConversationDirectory({ enabled, revision, projectId, query = '', archived = false, deleted = false, limit }: {
  enabled: boolean; revision: number; projectId?: string; query?: string; archived?: boolean; deleted?: boolean; limit: number;
}) {
  const filter = JSON.stringify([projectId, query, archived, deleted]);
  const [result, setResult] = useState<{ filter: string; revision: number; catalog: ManagedCatalog | null; failed: boolean } | null>(null);
  const [request, setRequest] = useState<{ filter: string; revision: number; cursor?: string } | null>(null);
  const current = result?.filter === filter ? result : null;
  const catalog = current?.catalog ?? null;
  const pending = request?.filter === filter && request.revision === revision ? request : null;
  const failed = Boolean(current?.revision === revision && current.failed);
  const loading = enabled && (current?.revision !== revision || Boolean(pending));

  useEffect(() => {
    if (!enabled || (current?.revision === revision && !pending)) return;
    let canceled = false;
    const cursor = pending?.cursor;
    const pageLimit = cursor ? limit : Math.max(limit, Math.min(catalog?.sessions.length ?? 0, 200));
    void managedSessions.list({ project_id: projectId, query, limit: pageLimit, cursor, ...(deleted ? { deleted: true } : { archived }) }).then(page => {
      if (canceled) return;
      const sessions = page.sessions.filter(session => session.runtime_provider !== 'himind.builtin');
      const known = new Set(cursor ? catalog?.sessions.map(session => session.session_id) : []);
      const merged = cursor && catalog ? {
        ...page, sessions: [...catalog.sessions, ...sessions.filter(session => !known.has(session.session_id))],
        summaries: { ...catalog.summaries, ...page.summaries },
      } : { ...page, sessions };
      setResult({ filter, revision, catalog: merged, failed: false });
      setRequest(null);
    }).catch(() => {
      if (canceled) return;
      setResult({ filter, revision, catalog, failed: true });
      setRequest(null);
    });
    return () => { canceled = true; };
  }, [enabled, filter, revision, projectId, query, archived, deleted, limit, pending, current, catalog]);

  return {
    catalog, loading, failed,
    retry: () => setRequest({ filter, revision }),
    more: () => { if (catalog?.next_cursor && !loading) setRequest({ filter, revision, cursor: catalog.next_cursor }); },
  };
}

type VisibleSessions = (project: string, sessions?: ManagedSession[]) => void;

function ProjectChats({ id, revision, enabled, onVisibleSessions, render }: {
  id: string; revision: number; enabled: boolean; onVisibleSessions: VisibleSessions; render: (catalog: ManagedCatalog) => ReactNode;
}) {
  const { catalog, loading, failed, retry, more } = useConversationDirectory({ enabled, revision, projectId: id, limit: 8 });
  useLayoutEffect(() => {
    if (!catalog) return;
    onVisibleSessions(id, catalog.sessions);
    return () => onVisibleSessions(id);
  }, [id, catalog, onVisibleSessions]);
  return <div className="conversation-project-chats">
    {catalog ? render(catalog) : null}
    {failed ? <button type="button" className="conversation-project-more" disabled={loading} onClick={retry}>重试读取会话</button>
      : loading && !catalog ? <p role="status">正在读取会话…</p>
      : catalog?.next_cursor ? <button type="button" className="conversation-project-more" disabled={loading} onClick={more}>查看更多</button>
      : catalog && !catalog.sessions.length ? <p>暂无会话</p> : null}
  </div>;
}

export function ConversationProjectList({ navigation, currentProject, revision, enabled, disabled, section, onVisibleSessions, render }: {
  navigation: ConversationProjectNavigation;
  currentProject: string;
  revision: number;
  enabled: boolean;
  disabled: boolean;
  section: { open: boolean; onToggle: (event: SyntheticEvent<HTMLDetailsElement>) => void };
  onVisibleSessions: VisibleSessions;
  render: (catalog: ManagedCatalog) => ReactNode;
}) {
  const { projects, collapsed, folderBusy, onToggle, onOpenFolder, onNewChat, onManage } = navigation;
  const children = new Map<string, WorkspaceRegistryProject[]>();
  const known = new Set(projects.map(project => project.id));
  for (const project of projects) {
    const parent = project.parent_id && known.has(project.parent_id) ? project.parent_id : '';
    const group = children.get(parent);
    if (group) group.push(project);
    else children.set(parent, [project]);
  }

  function renderProjects(parent: string): ReactNode {
    return children.get(parent)?.map(project => {
      const open = !collapsed.has(project.id);
      const name = projectDisplayName(project);
      const Icon = open ? FolderOpen : Folder;
      const Chevron = open ? ChevronDown : ChevronRight;
      return <div key={project.id} className="conversation-project-group">
        <div className="conversation-project-row" data-current={currentProject === project.id}>
          <button type="button" className="conversation-project-toggle" aria-expanded={open} aria-current={currentProject === project.id ? 'location' : undefined}
            title={name} onClick={() => onToggle(project.id)}><Icon size={15} aria-hidden="true" /><span>{name}</span><Chevron size={12} aria-hidden="true" /></button>
          <button type="button" className="conversation-project-icon conversation-project-new" aria-label={`新建对话 · ${name}`} title={`新建对话 · ${name}`}
            disabled={disabled} onClick={() => onNewChat(project.id)}><Plus size={15} aria-hidden="true" /></button>
          {onManage ? <ActionMenu className="conversation-project-actions" icon={<MoreHorizontal size={14} />} title={`项目操作 · ${name}`}>
            {close => <ActionMenuItem icon={<Settings size={15} />} label="管理项目" onClick={() => { close(); onManage(project.id); }} />}
          </ActionMenu> : null}
        </div>
        {open ? <div className="conversation-project-children">
          <ProjectChats id={project.id} revision={revision} enabled={enabled && section.open}
            onVisibleSessions={onVisibleSessions} render={render} />
          {renderProjects(project.id)}
        </div> : null}
      </div>;
    });
  }

  return <div className="conversation-projects">
    <details className="workspace-conversations-list-section" {...section}>
      <summary><span>项目</span><ChevronDown size={13} aria-hidden="true" /></summary>
      <div aria-label="项目列表" role="group">{renderProjects('')}</div>
    </details>
    <button type="button" className="conversation-project-icon conversation-project-add" aria-label="打开项目文件夹" title="打开项目文件夹"
      disabled={disabled || folderBusy} onClick={onOpenFolder}><Plus size={15} aria-hidden="true" /></button>
  </div>;
}
