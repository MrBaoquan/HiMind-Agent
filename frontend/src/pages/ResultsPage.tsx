import { useEffect, useLayoutEffect, useMemo, useRef, useState } from 'react';
import { ChevronDown, CircleAlert, FileText, Search } from 'lucide-react';
import { PageHeader, EmptyState } from '../components/Common';
import { BusyIndicator } from '../components/BusyIndicator';
import { formatCompactStamp } from '../timeFormat';
import type { NavigationTarget } from '../types';
import type { useResultCatalog } from '../work/useResultCatalog';
import type { ResultItem, ResultKind, ResultState } from '../work/results';
import './ResultsPage.css';
export type ResultListContext = { query: string; kind: ResultKind | ''; project: string; state: ResultState | ''; page: number; scrollTop: number; items?: ResultItem[] };
const kinds = { artifact: '输出文件', evidence: '任务证据', publication: '正式结果' };
const states = { recorded: '已记录', pending: '等待发布', published: '已发布', unavailable: '不可用', unknown: '状态待确认' };
export function ResultsPage({ catalog, runId = '', projectId = '', initialContext, onContextChange, onNavigate }: { catalog: ReturnType<typeof useResultCatalog>; runId?: string; projectId?: string; initialContext?: ResultListContext; onContextChange?: (context: ResultListContext) => void; onNavigate: (target: NavigationTarget) => void }) {
  const [query, setQuery] = useState(initialContext?.query || ''); const [kind, setKind] = useState<ResultKind | ''>(initialContext?.kind || '');
  const [project, setProject] = useState(initialContext?.project || projectId); const [state, setState] = useState<ResultState | ''>(initialContext?.state || ''); const [page, setPage] = useState(initialContext?.page || 0);
  const host = useRef<HTMLElement>(null); const restore = useRef<number | null>(initialContext?.scrollTop || 0);
  const [snapshot, setSnapshot] = useState<ResultItem[] | null>(initialContext?.items || null);
  const [refreshing, setRefreshing] = useState(false);
  useEffect(() => { if (!snapshot && catalog.ready && !refreshing) setSnapshot(catalog.items); }, [snapshot, catalog.ready, catalog.items, refreshing]);
  const items = useMemo(() => snapshot ? snapshot.map(item => catalog.items.find(current => current.id === item.id)?.stale ? { ...item, stale: true } : item) : catalog.items, [snapshot, catalog.items]);
  const hasUpdates = Boolean(snapshot && JSON.stringify(snapshot) !== JSON.stringify(catalog.items));
  const context = useRef<ResultListContext>({ query, kind, project, state, page, scrollTop: initialContext?.scrollTop || 0 });
  context.current = { ...context.current, query, kind, project, state, page, items: snapshot || undefined };
  const scopedItems = useMemo(() => items.filter(item => (!runId || item.runId === runId) && (!projectId || item.projectIds.includes(projectId))), [items, runId, projectId]);
  const rows = useMemo(() => scopedItems.filter(item => (!project || (project === '__unknown' ? !item.projectIds.length : item.projectIds.includes(project))) && (!kind || item.kind === kind) && (!state || item.state === state) && (!query.trim() || query.toLocaleLowerCase().trim().split(/\s+/).every(term => item.search.includes(term)))), [scopedItems, project, kind, state, query]);
  const pages = Math.max(1, Math.ceil(rows.length / 50)); const currentPage = Math.min(page, pages - 1);
  useEffect(() => { if (page !== currentPage) setPage(currentPage); onContextChange?.({ ...context.current, page: currentPage }); }, [query, kind, project, state, page, currentPage, snapshot, onContextChange]);
  useLayoutEffect(() => {
    if (restore.current === null || catalog.loading) return;
    // Shell resets page scroll in its parent layout effect; restore afterward.
    const frame = requestAnimationFrame(() => {
      const main = host.current?.closest<HTMLElement>('.main-content');
      if (!main || restore.current === null) return;
      main.scrollTop = restore.current; context.current.scrollTop = main.scrollTop;
      restore.current = null;
    });
    return () => cancelAnimationFrame(frame);
  }, [catalog.loading, rows.length, query, kind, project, state, currentPage]);
  useLayoutEffect(() => {
    const main = host.current?.closest<HTMLElement>('.main-content');
    const rememberScroll = () => { if (main && restore.current === null) context.current.scrollTop = main.scrollTop; };
    main?.addEventListener('scroll', rememberScroll, { passive: true });
    // Save the last observed position: the outgoing DOM may already be detached.
    return () => { main?.removeEventListener('scroll', rememberScroll); onContextChange?.({ ...context.current }); };
  }, [onContextChange]);
  const resetPage = () => { setPage(0); restore.current = 0; };
  const clearFilters = () => { setQuery(''); setKind(''); setProject(projectId); setState(''); resetPage(); };
  const remember = () => { context.current.scrollTop = host.current?.closest<HTMLElement>('.main-content')?.scrollTop || 0; onContextChange?.(context.current); };
  return <section ref={host} className="results-page" aria-label="交付物">
    <PageHeader title="交付物" actions={<button className="btn btn-quiet" disabled={catalog.loading || refreshing} onClick={() => { setRefreshing(true); void catalog.refresh().finally(() => { setSnapshot(null); setRefreshing(false); }); }}>{catalog.loading || refreshing ? '正在读取…' : '更新记录'}</button>} />
    {runId ? <div className="results-scope"><span>此运行的交付记录</span><code>{runId}</code><button className="btn btn-quiet" onClick={() => onNavigate({ page: 'results', navigation: 'replace' })}>查看全部交付物</button></div> : null}
    {projectId ? <div className="results-scope"><span>此项目的交付记录</span><button className="btn btn-quiet" onClick={() => onNavigate({ page: 'results', navigation: 'replace' })}>查看全部交付物</button></div> : null}
    {hasUpdates && !catalog.loading ? <p className="results-coverage" role="status">来源记录有更新，更新记录后纳入当前列表。</p> : null}
    <div className="results-filters"><label className="results-search"><Search size={16} /><input type="search" aria-label="搜索交付物" placeholder="标题、来源、运行号或版本" value={query} onChange={event => { setQuery(event.target.value); resetPage(); }} /></label>
      <select aria-label="交付物类型" value={kind} onChange={event => { setKind(event.target.value as ResultKind | ''); resetPage(); }}><option value="">全部类型</option>{Object.entries(kinds).map(([key, label]) => <option key={key} value={key}>{label}</option>)}</select>
      <select aria-label="交付物项目范围" value={project} disabled={Boolean(projectId)} onChange={event => { setProject(event.target.value); resetPage(); }}><option value="">全部项目</option>{catalog.registry?.projects.map(project => <option key={project.id} value={project.id}>{project.name}</option>)}{projectId && !catalog.registry?.projects.some(project => project.id === projectId) ? <option value={projectId}>{projectId}</option> : null}<option value="__unknown">未确认项目</option></select>
      <select aria-label="交付物状态" value={state} onChange={event => { setState(event.target.value as ResultState | ''); resetPage(); }}><option value="">全部状态</option>{Object.entries(states).map(([key, label]) => <option key={key} value={key}>{label}</option>)}</select></div>
    {catalog.issues.length ? <div className="results-coverage" role="status"><CircleAlert size={15} /><span>{catalog.issues.join('；')}</span></div> : null}
    {rows.length || catalog.issues.length ? <p className="results-count"><span>{catalog.issues.length ? '已读取' : '共'} {rows.length} 项记录</span><span>展开来源查看版本与证据</span></p> : null}
    {catalog.loading && !rows.length ? <p role="status"><BusyIndicator size={15} />正在读取交付记录…</p> : rows.length ? <div className="results-list">
      <div className="results-columns" aria-hidden="true">
        <span>交付物</span><span>所属项目</span><span>更新时间</span><span>状态</span><span>来源</span>
      </div>
      {rows.slice(currentPage * 50, (currentPage + 1) * 50).map(item => {
        const projectName = catalog.registry?.projects.find(project => project.id === item.projectId)?.name || item.projectId || '未确认项目';
        return <article key={item.id} data-result-id={item.id}>
          <button className="result-primary" data-work-id={item.id} onClick={() => { remember(); onNavigate(item.target); }}>
            <span className="result-name"><FileText size={17} aria-hidden="true" />
              <strong title={item.title}>{item.title}</strong><small>{kinds[item.kind]}</small>
            </span>
            <small className="result-project" title={projectName}>{projectName}</small>
            <time>{formatCompactStamp(item.updatedAt)}</time>
            <span className="result-state" data-state={item.state}>{item.stale ? '上次记录 · ' : ''}{item.stateLabel}</span>
          </button>
          <div className="result-meta">
            <details>
              <summary>{item.sources.length} 个来源引用<ChevronDown size={14} aria-hidden="true" /></summary>
              <p><strong>{item.title}</strong> · {kinds[item.kind]} · {projectName}</p>
              <p>{item.description}</p>
              {item.sha256 ? <code>SHA-256 {item.sha256}</code> : null}
              {item.sources.map(source => <div key={`${source.kind}:${source.id}:${source.version}`}>
                <span>{source.label}</span><code title={source.id}>{source.id}</code><code title="原始来源版本">{source.version}</code>
                <button className="btn btn-quiet" onClick={() => { remember(); onNavigate(source.target); }}>打开来源</button>
              </div>)}
            </details>
          </div>
        </article>;
      })}
    </div> : <div className="results-empty">
      {catalog.issues.length ? <EmptyState icon={FileText} title="当前范围尚无已确认的交付记录" text="可更新记录重试，或打开原工作核对已有证据。" />
        : scopedItems.length ? <>
          <EmptyState icon={Search} title="没有匹配的交付物" />
          <button className="btn" type="button" onClick={clearFilters}>清除筛选</button>
        </> : <EmptyState icon={FileText} title="还没有交付物" text={runId ? '这次运行的输出文件或验收证据会显示在这里。' : '运行产生的输出文件和验收证据会显示在这里。'} />}
    </div>}
    {pages > 1 ? <nav className="results-pagination" aria-label="交付物分页"><span>第 {currentPage + 1} / {pages} 页</span><button className="btn" disabled={!currentPage} onClick={() => { setPage(currentPage - 1); restore.current = 0; }}>上一页</button><button className="btn" disabled={currentPage + 1 >= pages} onClick={() => { setPage(currentPage + 1); restore.current = 0; }}>下一页</button></nav> : null}
    {catalog.hasMorePublications ? <button className="btn" disabled={catalog.loading} onClick={() => { setSnapshot(null); catalog.loadMorePublications(); }}>继续读取正式结果状态</button> : null}
  </section>;
}
