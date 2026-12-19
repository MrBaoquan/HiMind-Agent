import { useEffect, useMemo, useRef, useState } from 'react';
import { ArrowRight, CircleAlert, FolderOpen, ListTodo, MessageCircle, Plus, Search, Workflow } from 'lucide-react';
import { FirstWorkspaceTitle } from '../components/HiMindBrand';
import { BusyIndicator } from '../components/BusyIndicator';
import { EmptyState, PageHeader } from '../components/Common';
import { formatCompactStamp } from '../timeFormat';
import type { NavigationTarget, WorkViewRequest } from '../types';
import type { useWorkCatalog } from '../work/useWorkCatalog';
import { workLifecycleLabels, type WorkLifecycle } from '../work/lifecycle';
import type { WorkKind } from '../work/model';
import { ConversationEntryDraft } from './ConversationEntryDraft';
import './WorkPage.css';

export function WorkPage({ catalog, requestedView, onNavigate }: { catalog: ReturnType<typeof useWorkCatalog>; requestedView?: { view: WorkViewRequest; revision: number }; onNavigate: (target: NavigationTarget) => void }) {
  const [query, setQuery] = useState('');
  const [view, setView] = useState<'recent' | 'pinned'>('recent');
  const [kind, setKind] = useState<WorkKind | ''>('');
  const [project, setProject] = useState('');
  const [status, setStatus] = useState<WorkLifecycle | ''>('');
  const [newMenu, setNewMenu] = useState(false);
  useEffect(() => {
    if (!requestedView) return;
    setQuery(''); setProject(''); setView(requestedView.view === 'pinned' ? 'pinned' : 'recent');
    setStatus(requestedView.view === 'running' || requestedView.view === 'waiting' ? requestedView.view : '');
    setKind(requestedView.view === 'conversations' ? 'conversation' : requestedView.view === 'missions' ? 'mission' : requestedView.view === 'runs' ? 'run' : '');
  }, [requestedView]);
  const newRoot = useRef<HTMLDivElement>(null);
  const newTrigger = useRef<HTMLButtonElement>(null);
  useEffect(() => {
    if (!newMenu) return;
    const close = (event: PointerEvent) => { if (!newRoot.current?.contains(event.target as Node)) setNewMenu(false); };
    document.addEventListener('pointerdown', close);
    return () => document.removeEventListener('pointerdown', close);
  }, [newMenu]);
  const create = (target: NavigationTarget) => { setNewMenu(false); onNavigate(target); };
  const rows = useMemo(() => catalog.items.filter(item => (!query.trim() || item.search.toLocaleLowerCase().includes(query.trim().toLocaleLowerCase()))
    && (view !== 'pinned' || item.pinned) && (!kind || item.kind === kind) && (!status || item.lifecycle === status)
    && (!project || (project === '__personal' ? !item.projectId : item.projectId === project))), [catalog.items, query, view, kind, project, status]);
  const incomplete = catalog.coverage.filter(source => source.state !== 'complete');
  const filtered = Boolean(query.trim() || kind || project || status || view === 'pinned');
  const liveView = requestedView?.view === 'running' || requestedView?.view === 'waiting';
  const entryOnly = Boolean(!liveView && !filtered && catalog.registry && !catalog.registry.workspaces.length
    && !catalog.items.length && !catalog.loading && !incomplete.length);
  const unavailable = incomplete.some(source => source.state === 'unavailable');
  const emptyTitle = unavailable ? '部分工作来源暂不可用'
    : incomplete.length ? '已读取的来源暂无匹配'
    : status === 'running' ? '当前没有运行中的工作'
    : status === 'waiting' ? '当前没有待处理的工作'
    : view === 'pinned' ? '还没有匹配的置顶对话'
    : filtered ? '没有匹配的工作' : '还没有工作记录';
  const emptyDescription = unavailable ? '可刷新工作列表并重试读取。'
    : incomplete.length ? undefined
    : filtered ? '可调整类型、状态或项目范围。' : '对话、协作任务与运行记录会汇总在这里。';
  const clearFilters = () => { setQuery(''); setKind(''); setProject(''); setStatus(''); setView('recent'); };
  return <section className="work-page" aria-label="工作">
    <PageHeader title="工作" actions={<div className="work-new" ref={newRoot} onKeyDown={event => { if (event.key === 'Escape' && newMenu) { event.stopPropagation(); setNewMenu(false); newTrigger.current?.focus(); } }}><button ref={newTrigger} className="btn btn-primary" type="button" aria-expanded={newMenu} onClick={() => setNewMenu(value => !value)}><Plus size={15} />新建</button>
      {newMenu ? <div className="work-new-options" role="group" aria-label="新建工作">
        <button className="btn" onClick={() => create({ page: 'builtin-ai', newConversation: true })}><MessageCircle size={15} />新对话</button>
        <button className="btn" onClick={() => create({ page: 'tasks', taskView: 'create' })}><ListTodo size={15} />协作任务</button>
        <button className="btn" onClick={() => create('workflows')}><Workflow size={15} />运行工作流</button>
      </div> : null}</div>} />
    {entryOnly ? <div className="work-entry-draft"><FirstWorkspaceTitle title="开始一份新对话" /><ConversationEntryDraft label="继续对话" onContinue={() => create({ page: 'builtin-ai', newConversation: true })} /></div> : <>
    <div className="work-controls">
      <div className="work-toolbar">
        <label className="work-search"><Search size={16} aria-hidden="true" /><input type="search" aria-label="搜索工作" placeholder="搜索标题、目录或编号" value={query} onChange={event => setQuery(event.target.value)} /></label>
        <label>项目<select aria-label="工作项目范围" value={project} onChange={event => setProject(event.target.value)}><option value="">全部范围</option><option value="__personal">个人 / 未关联项目</option>{catalog.registry?.projects.map(item => <option key={item.id} value={item.id}>{item.name}</option>)}</select></label>
        <label>状态<select aria-label="工作状态" value={status} onChange={event => setStatus(event.target.value as WorkLifecycle | '')}><option value="">全部状态</option>{(['draft', 'ready', 'queued', 'running', 'waiting', 'ended', 'unknown'] as const).map(key => <option value={key} key={key}>{workLifecycleLabels[key]}</option>)}</select></label>
      </div>
      <div className="work-views">
        <div role="group" aria-label="保存视图">{(['recent', 'pinned'] as const).map(key => <button type="button" key={key} aria-pressed={view === key} onClick={() => setView(key)}>{key === 'recent' ? '最近' : '置顶对话'}</button>)}</div>
        <div role="group" aria-label="工作类型">{([{ key: '', label: '全部类型' }, { key: 'conversation', label: '对话' }, { key: 'mission', label: '协作任务' }, { key: 'run', label: '运行记录' }, { key: 'dashboard-task', label: '工作台任务' }] as const).map(item => <button key={item.key} type="button" aria-pressed={kind === item.key} onClick={() => setKind(item.key)}>{item.label}</button>)}</div>
      </div>
    </div>
    <div className="work-list-heading"><span>{incomplete.length ? '已读取' : '共'} {rows.length} 项工作</span><button type="button" className="btn btn-quiet" disabled={catalog.loading} onClick={() => { void catalog.refresh(); }}>{catalog.loading ? '正在更新…' : '刷新'}</button></div>
    {catalog.hasNewRecords ? <p className="work-coverage" role="status">有更新的工作记录，刷新后查看；当前列表和阅读位置已保留。</p> : null}
    {incomplete.length ? <div className="work-coverage" role="status"><CircleAlert size={15} aria-hidden="true" /><span>{incomplete.map(source => source.error || `${source.label}${source.state === 'loading' ? '读取中' : `已读取 ${source.count}${source.total === undefined ? ' 项，来源可能仍有较早记录' : ` / ${source.total} 项`}`}`).join('；')}</span></div> : null}
    {catalog.loading && !catalog.items.length ? <div className="work-loading"><BusyIndicator size={16} />正在读取工作</div>
      : rows.length ? <div className="work-list" aria-label="工作列表">{rows.map(item => {
        const Icon = item.kind === 'conversation' ? MessageCircle : item.kind === 'mission' ? ListTodo : Workflow;
        return <button type="button" className="work-row" data-lifecycle={item.lifecycle} key={item.id} data-work-id={item.id} onClick={() => onNavigate(item.target)}>
          <Icon size={18} aria-hidden="true" /><span className="work-row-main"><strong title={item.title}>{item.title}</strong><span><span>{({ conversation: '对话', mission: '协作任务', run: '运行记录', 'dashboard-task': '工作台任务' })[item.kind]}</span><span><FolderOpen size={12} aria-hidden="true" />{catalog.registry?.projects.find(project => project.id === item.projectId)?.name || (item.projectId ? item.projectId : item.kind === 'dashboard-task' ? '工作台来源' : '个人 / 未关联项目')}</span><span title={item.workspace}>{item.workspace || '未记录目录'}</span></span></span>
          <span className="work-row-state" title={item.rawStatus || undefined}>{item.needsUser ? <strong>待我处理</strong> : null}<span>{item.statusLabel}</span></span><time dateTime={item.updatedAt}>{formatCompactStamp(item.updatedAt)}</time><ArrowRight size={15} aria-hidden="true" />
        </button>;
      })}</div> : <div className="work-empty">
        <EmptyState icon={status === 'running' ? Workflow : status === 'waiting' ? ListTodo : MessageCircle} title={emptyTitle} text={emptyDescription} />
        {filtered ? <button type="button" className="btn" onClick={clearFilters}>清除筛选</button>
          : !incomplete.length ? <button type="button" className="btn btn-primary" onClick={() => onNavigate('builtin-ai')}>开始对话</button> : null}
      </div>}
    {catalog.hasMore ? <div className="work-load-more"><button type="button" className="btn" disabled={catalog.loading} onClick={() => { void catalog.loadMore(); }}>{catalog.loading ? '正在读取…' : '读取更早对话'}</button></div> : null}
    </>}
  </section>;
}
