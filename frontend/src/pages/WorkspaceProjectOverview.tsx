import { useEffect, useId, useLayoutEffect, useRef, useState, type CSSProperties } from 'react';
import { ChevronLeft, ChevronRight, FileText, ListTodo, MessageCircle, RefreshCw, X } from 'lucide-react';
import { agentApi, type AgentActivityItem, type MissionView, type WorkflowCenterSnapshot, type WorkspaceRegistrySnapshot } from '../services/agentApi';
import { managedProviderNames } from '../services/managedSessions';
import { formatRelativeStamp } from '../timeFormat';
import { BusyIndicator } from '../components/BusyIndicator';
import { ModalSurface } from '../components/ModalSurface';
import { PanelSplitter } from '../components/PanelSplitter';
import { usePanelWidth } from '../components/usePanelWidth';
import { projectDisplayName } from './workspaceProjectModel';
import type { NavigationTarget } from '../types';
import { mergeWorkConversationPage, readWorkConversationPage, workCatalogError } from '../work/catalogPagination';
import { projectWorkItems, projectWorkScopeKey, workflowSnapshotActivities, type ProjectWorkSnapshot } from '../work/projectSnapshot';
import type { WorkItem } from '../work/model';
import type { ConversationWorkSnapshot } from '../work/conversationActions';

type ActivityKind = 'conversation' | 'task' | 'run';
const labels = { conversation: '对话', task: '协作任务', run: '运行记录' };
const icons = { conversation: MessageCircle, task: ListTodo, run: FileText };
const PAGE_SIZE = 24;
export type ProjectActivityContext = { filter: ActivityKind | 'all' | 'workflow'; scrollTop: number; includeChildren: boolean; page?: number; selected?: string; snapshot?: ProjectWorkSnapshot };

type ProjectActivity = {
  id: string;
  kind: ActivityKind;
  title: string;
  source: string;
  status: string;
  updated: string;
  item: WorkItem;
  open?: () => void;
};

export function WorkspaceProjectOverview({ projectId, includeChildren, scope, registry, missions, activities, conversationStates, workflowCenter, catalogIssue, catalogLoading = false,
  initialContext, onContextChange, onOpenWork, onOpenConversation, onOpenActivityConversation, onOpenMission, onOpenWorkflowRun }: {
  projectId: string;
  includeChildren: boolean;
  scope: Set<string>;
  registry: WorkspaceRegistrySnapshot;
  missions: MissionView[];
  activities?: AgentActivityItem[];
  conversationStates?: ConversationWorkSnapshot | null;
  workflowCenter: WorkflowCenterSnapshot | null;
  catalogIssue?: string;
  catalogLoading?: boolean;
  initialContext?: ProjectActivityContext;
  onContextChange?: (context: ProjectActivityContext) => void;
  onOpenWork?: (target: NavigationTarget) => void;
  onOpenConversation?: (projectId: string, sessionId: string) => void;
  onOpenActivityConversation?: (projectId: string, sessionId: string, name: string, path: string) => void;
  onOpenMission?: (missionId: string) => void;
  onOpenWorkflowRun?: (runId: string) => void;
}) {
  const detailId = useId();
  const titleId = useId();
  const detailTrigger = useRef<HTMLButtonElement>(null);
  const detailPane = usePanelWidth('himind.project.detail.width', { initial: 316, min: 260, max: 456, contentMin: 420 });
  const scopeKey = projectWorkScopeKey(projectId, includeChildren, scope);
  const cached = initialContext?.snapshot?.scopeKey === scopeKey ? initialContext.snapshot : null;
  const [snapshot, setSnapshot] = useState<ProjectWorkSnapshot | null>(cached);
  const snapshotRef = useRef(snapshot); snapshotRef.current = snapshot;
  const current = snapshot?.scopeKey === scopeKey ? snapshot : null;
  const [filter, setFilter] = useState<ActivityKind | 'all'>(initialContext?.filter === 'workflow' ? 'run' : initialContext?.filter ?? 'all');
  const [page, setPage] = useState(cached ? initialContext?.page || 0 : 0);
  const activityScroll = useRef<HTMLDivElement>(null);
  const position = useRef(cached ? initialContext?.scrollTop || 0 : 0);
  const restoreScroll = useRef<number | null>(position.current);
  const [selected, setSelected] = useState(cached ? initialContext?.selected || '' : '');
  const [error, setError] = useState('');
  const [loading, setLoading] = useState(!cached);
  const [intent, setIntent] = useState<{ scope: string; cursor?: string }>();
  const request = intent?.scope === scopeKey ? intent : undefined;
  const hasConversationLink = Boolean(onOpenWork || onOpenConversation);
  const source = useRef({ registry, missions, activities, conversationStates, workflowCenter, scope, catalogIssue });
  source.current = { registry, missions, activities, conversationStates, workflowCenter, scope, catalogIssue };
  useEffect(() => {
    if (catalogLoading) { setLoading(true); return; }
    const previous = snapshotRef.current?.scopeKey === scopeKey ? snapshotRef.current : null;
    if (previous && !request) { setLoading(false); return; }
    const cursor = request?.cursor;
    let cancelled = false;
    const input = source.current;
    setLoading(true); setError('');
    void (async () => {
      const response = hasConversationLink ? await readWorkConversationPage(agentApi.workConversationsPage, {
        project_id: projectId, include_children: includeChildren, limit: 100, ...(cursor ? { cursor } : {}),
      }) : null;
      if (cancelled) return;
      const conversations = response && cursor && previous?.conversationPage
        ? mergeWorkConversationPage(previous.conversationPage, response) : response;
      const runs = input.activities ?? workflowSnapshotActivities(input.workflowCenter);
      const items = projectWorkItems({ projectId, includeChildren, scope: input.scope, registry: input.registry, conversations, conversationStates: input.conversationStates, missions: input.missions, activities: runs });
      const issues = [input.catalogIssue || '', input.missions.length >= 500 ? '协作任务来源仅返回最近 500 项。' : '', runs.length >= 200 ? '运行来源仅返回最近 200 项。' : '', conversations?.omitted ? `${conversations.omitted} 项会话已删除或不可用，未显示其元数据。` : ''].filter(Boolean);
      setSnapshot({ scopeKey, items, issues, observedAt: previous && cursor ? previous.observedAt : new Date().toISOString(), conversationPage: conversations ?? undefined });
      if (!cursor) { setPage(0); setSelected(''); position.current = 0; restoreScroll.current = 0; }
    })().catch(reason => { if (!cancelled) setError(workCatalogError(reason)); }).finally(() => { if (!cancelled) setLoading(false); });
    return () => { cancelled = true; };
  }, [hasConversationLink, projectId, includeChildren, scopeKey, request, catalogLoading]);
  const conversationPage = current?.conversationPage;
  const nextCursor = conversationPage?.next_cursor || undefined;

  const rows: ProjectActivity[] = (current?.items || []).map(item => {
    const kind: ActivityKind = item.kind === 'conversation' ? 'conversation' : item.kind === 'mission' ? 'task' : 'run';
    let open: (() => void) | undefined;
    const project = registry.projects.find(project => project.id === item.projectId);
    if (onOpenWork) open = () => onOpenWork(item.target);
    else if (kind === 'conversation') {
      if (onOpenActivityConversation) open = () => onOpenActivityConversation(item.projectId, item.source.id, project ? projectDisplayName(project) : item.projectId, item.workspace);
      else if (onOpenConversation) open = () => onOpenConversation(item.projectId, item.source.id);
    } else if (kind === 'task' && onOpenMission) open = () => onOpenMission(item.source.id);
    else if (typeof item.target !== 'string' && item.target.runId && onOpenWorkflowRun) { const id = item.target.runId; open = () => onOpenWorkflowRun(id); }
    return { id: item.id, kind, title: item.title, source: `${managedProviderNames[item.provider as keyof typeof managedProviderNames] || item.provider} · ${project ? projectDisplayName(project) : item.projectId}`, status: item.needsUser ? `待我处理 · ${item.statusLabel}` : item.statusLabel, updated: item.updatedAt, item, open };
  });
  const filtered = rows.filter(row => filter === 'all' || row.kind === filter);
  const totalPages = Math.max(1, Math.ceil(filtered.length / PAGE_SIZE));
  const currentPage = Math.min(Math.max(0, page), totalPages - 1);
  const visible = filtered.slice(currentPage * PAGE_SIZE, (currentPage + 1) * PAGE_SIZE);
  const active = visible.find(row => row.id === selected);
  const docked = Boolean(active && detailPane.available >= 740);
  const contextRef = useRef<ProjectActivityContext>({ filter, scrollTop: position.current, includeChildren });
  contextRef.current = { filter, scrollTop: position.current, includeChildren, page: currentPage, selected, snapshot: current || undefined };
  const saveContext = () => onContextChange?.(contextRef.current);
  useEffect(() => { saveContext(); }, [filter, currentPage, selected, current, includeChildren]);
  useEffect(() => () => onContextChange?.(contextRef.current), [onContextChange]);
  useLayoutEffect(() => {
    const scroll = activityScroll.current;
    if (!scroll || restoreScroll.current === null || !current) return;
    scroll.scrollTop = restoreScroll.current;
    position.current = scroll.scrollTop;
    restoreScroll.current = null;
  }, [current, currentPage, filter]);
  function changePage(next: number) { setSelected(''); position.current = 0; restoreScroll.current = 0; setPage(next); }
  function changeFilter(next: ActivityKind | 'all') {
    setSelected('');
    setFilter(next);
    setPage(0); position.current = 0; restoreScroll.current = 0;
    if (activityScroll.current) activityScroll.current.scrollTop = 0;
  }
  const closeDetail = () => {
    setSelected('');
    requestAnimationFrame(() => detailTrigger.current?.focus({ preventScroll: true }));
  };
  const detailContent = active ? <section id={detailId} className="project-overview-detail" aria-labelledby={titleId} onKeyDown={event => {
    if (docked && event.key === 'Escape' && !event.defaultPrevented) closeDetail();
  }}>
    <header>
      <span>{labels[active.kind]}详情</span>
      <button type="button" className="btn btn-icon" aria-label="关闭详情" onClick={closeDetail}><X size={16} aria-hidden="true" /></button>
    </header>
    <div>
      <h3 id={titleId} tabIndex={-1} data-initial-focus>{active.title}</h3>
      <p>{[active.source, active.status].filter(Boolean).join(' · ')}</p>
      {active.item.workspace ? <code className="project-work-directory">{active.item.workspace}</code> : null}
      <button type="button" className="btn" disabled={!active.open} onClick={() => {
        saveContext();
        active.open?.();
      }}>
        {active.kind === 'run' ? '查看运行记录' : `打开${labels[active.kind]}`}<ChevronRight size={14} aria-hidden="true" />
      </button>
    </div>
  </section> : null;
  return <div ref={detailPane.host} className={`workspace-registry-detail-section project-overview${docked ? ' has-detail' : ''}`}
    style={{ '--project-inspector-width': `${detailPane.width}px` } as CSSProperties} role="region" aria-label="项目活动">
    <div className="project-overview-main">
    <div className="project-work-snapshot-heading"><span>{current ? `本次快照 · ${new Date(current.observedAt).toLocaleTimeString('zh-CN', { hour: '2-digit', minute: '2-digit' })}` : '工作记录'}{loading ? ' · 读取中' : ''}</span>{onOpenWork ? <button className="btn btn-quiet" onClick={() => onOpenWork({ page: 'results', projectId })}>查看项目交付物</button> : null}<button type="button" className="btn btn-quiet" disabled={loading} onClick={() => setIntent({ scope: scopeKey })}><RefreshCw size={14} aria-hidden="true" />更新记录</button></div>
    <div className="project-overview-filters" role="group" aria-label="项目活动类型">
      <button type="button" aria-pressed={filter === 'all'} onClick={() => changeFilter('all')}>全部工作</button>
      {(Object.keys(labels) as ActivityKind[]).map(kind => <button type="button" key={kind} aria-pressed={filter === kind} onClick={() => changeFilter(kind)}>{labels[kind]}</button>)}
    </div>
    <div className="project-overview-scroll" ref={activityScroll} onScroll={event => {
      if (restoreScroll.current === null) { position.current = event.currentTarget.scrollTop; contextRef.current.scrollTop = position.current; saveContext(); }
    }}>
    {error ? <div className="project-overview-message" role="status">{error}<button type="button" className="btn" onClick={() => setIntent({ scope: scopeKey, cursor: request?.cursor })}>重试</button></div> : null}
    {catalogIssue ? <p className="project-overview-message" role="status">{catalogIssue}</p> : null}
    {current?.issues.length ? <p className="project-overview-message" role="status">{current.issues.join('；')}</p> : null}
    {visible.length ? <>
      <div className="project-overview-columns" aria-hidden="true"><span>名称</span><span>状态</span><span>更新</span></div>
      <ul className="project-overview-list">
        {visible.map(row => {
          const Icon = icons[row.kind];
          const key = row.id;
          const expanded = selected === key;
          return <li key={key}>
            <button type="button" className="project-overview-row" data-work-id={row.id} ref={node => { if (node && expanded) detailTrigger.current = node; }} aria-expanded={expanded} aria-controls={expanded ? detailId : undefined}
              onClick={event => { detailTrigger.current = event.currentTarget; setSelected(expanded ? '' : key); }}>
              <span className="project-overview-identity"><Icon size={16} aria-hidden="true" />
                <span><strong>{row.title}</strong><small>{row.source}</small></span>
              </span>
              <span className="project-overview-status">{row.status}</span>
              <time title={row.updated}>{formatRelativeStamp(row.updated) || '—'}</time>
            </button>
          </li>;
        })}
      </ul>
    </> : loading && !current ? <p className="project-overview-message" role="status"><BusyIndicator size={14} />读取项目工作记录…</p>
      : !error ? <p className="project-overview-message">暂无匹配的项目工作</p> : null}
    </div>
    {current ? <nav className="project-work-pagination" aria-label="项目工作分页"><span>{current.issues.length || catalogIssue || nextCursor ? '已读取' : '共'} {filtered.length} 项 · 第 {currentPage + 1} / {totalPages} 页</span><div>
      {nextCursor && (filter === 'all' || filter === 'conversation') ? <button type="button" className="btn btn-quiet" disabled={loading}
        onClick={() => setIntent({ scope: scopeKey, cursor: nextCursor })}>加载更多对话（{conversationPage?.sessions.length}/{conversationPage?.total}）</button> : null}<button type="button" className="btn btn-quiet" disabled={currentPage === 0} onClick={() => changePage(currentPage - 1)}><ChevronLeft size={14} aria-hidden="true" />上一页</button><button type="button" className="btn btn-quiet" disabled={currentPage + 1 >= totalPages} onClick={() => changePage(currentPage + 1)}>下一页<ChevronRight size={14} aria-hidden="true" /></button></div></nav> : null}
    </div>
    {docked ? <>
      <PanelSplitter label="调整项目活动详情宽度" controls={detailId} width={detailPane.width} min={260} max={detailPane.max}
        defaultWidth={316} side="right" onResize={detailPane.resize} onSave={detailPane.save} />
      {detailContent}
    </> : active ? <ModalSurface className="project-overview-modal" titleId={titleId} onClose={closeDetail} dismissOnBackdrop
      fallbackFocus={() => detailTrigger.current}>{detailContent}</ModalSurface> : null}
  </div>;
}
