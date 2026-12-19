import { useEffect, useLayoutEffect, useMemo, useRef, useState } from 'react';
import { ArrowUpRight, Check, Copy, Library, RefreshCw, Search } from 'lucide-react';
import { EmptyState, PageHeader } from '../components/Common';
import { capabilitySources, capabilityStates, capabilityTypes, isOpaqueCapabilityId, type CapabilitySource, type CapabilityState, type CapabilityType } from '../capabilities/model';
import type { useCapabilityCatalog } from '../capabilities/useCapabilityCatalog';
import type { InstalledKind, NavigationTarget } from '../types';
import { copyText } from '../lib/clipboard';
import './CapabilityLibraryPage.css';
export type CapabilityListContext = { query: string; kind: CapabilityType | ''; source: CapabilitySource | ''; state: CapabilityState | ''; page: number; selected: string; scrollTop: number };
export function CapabilityLibraryPage({ catalog, initialContext, onContextChange, onNavigate, onManageKind }: { catalog: ReturnType<typeof useCapabilityCatalog>; initialContext?: CapabilityListContext; onContextChange?: (context: CapabilityListContext) => void; onNavigate: (target: NavigationTarget) => void; onManageKind: (kind: InstalledKind) => void }) {
  const [query, setQuery] = useState(initialContext?.query || ''), [kind, setKind] = useState<CapabilityType | ''>(initialContext?.kind || ''), [source, setSource] = useState<CapabilitySource | ''>(initialContext?.source || ''), [state, setState] = useState<CapabilityState | ''>(initialContext?.state || ''), [page, setPage] = useState(initialContext?.page || 0);
  const [selected, setSelected] = useState(initialContext?.selected || '');
  const [copiedIdentity, setCopiedIdentity] = useState('');
  const host = useRef<HTMLElement>(null), restore = useRef<number | null>(initialContext?.scrollTop || 0);
  const context = useRef<CapabilityListContext>({ query, kind, source, state, page, selected, scrollTop: initialContext?.scrollTop || 0 });
  context.current = { ...context.current, query, kind, source, state, page, selected };
  const rows = useMemo(() => catalog.items.filter(item => (!kind || item.kind === kind) && (!source || item.source === source) && (!state || item.states.includes(state)) && (!query.trim() || query.toLocaleLowerCase().trim().split(/\s+/).every(term => item.search.includes(term)))), [catalog.items, kind, source, state, query]);
  const pages = Math.max(1, Math.ceil(rows.length / 50)), currentPage = Math.min(page, pages - 1);
  useEffect(() => { if (catalog.loading) return; if (page !== currentPage) setPage(currentPage); onContextChange?.({ ...context.current, page: currentPage }); }, [catalog.loading, query, kind, source, state, currentPage, page, selected, onContextChange]);
  useLayoutEffect(() => {
    if (restore.current === null || catalog.loading) return;
    const frame = requestAnimationFrame(() => { const main = host.current?.closest<HTMLElement>('.main-content'); if (!main || restore.current === null) return; main.scrollTop = restore.current; context.current.scrollTop = main.scrollTop; restore.current = null; });
    return () => cancelAnimationFrame(frame);
  }, [catalog.loading, rows.length, query, kind, source, state, currentPage]);
  useLayoutEffect(() => { const main = host.current?.closest<HTMLElement>('.main-content'); const scroll = () => { if (main && restore.current === null) context.current.scrollTop = main.scrollTop; }; main?.addEventListener('scroll', scroll, { passive: true }); return () => { main?.removeEventListener('scroll', scroll); onContextChange?.({ ...context.current }); }; }, [onContextChange]);
  const reset = () => { setPage(0); restore.current = 0; };
  const open = (key: string, target: NavigationTarget) => { setSelected(key); context.current.selected = key; context.current.scrollTop = host.current?.closest<HTMLElement>('.main-content')?.scrollTop || 0; onContextChange?.(context.current); onNavigate(target); };
  return <section className="capability-library-page" ref={host} aria-label="能力库">
    <PageHeader title="能力库" actions={<><button className="btn btn-quiet" onClick={() => onNavigate('extensions')}>获取扩展<ArrowUpRight size={14} /></button><button className="btn btn-quiet" disabled={catalog.loading} onClick={() => void catalog.refresh()}><RefreshCw size={14} />{catalog.loading ? '正在读取…' : '更新目录'}</button></>} />
    <p className="capability-library-intro">查看已安装、接入或分配的能力。权限由来源决定。</p>
    <div className="capability-library-filters"><label><Search size={16} /><input type="search" aria-label="搜索能力库" placeholder="名称、ID、版本或用途" value={query} onChange={event => { setQuery(event.target.value); reset(); }} /></label>
      <select aria-label="能力类型" value={kind} onChange={event => { setKind(event.target.value as CapabilityType | ''); reset(); }}><option value="">全部类型</option>{Object.entries(capabilityTypes).filter(([key]) => key !== 'unknown' || catalog.items.some(item => item.kind === 'unknown')).map(([key, label]) => <option key={key} value={key}>{label}</option>)}</select>
      <select aria-label="能力来源" value={source} onChange={event => { setSource(event.target.value as CapabilitySource | ''); reset(); }}><option value="">全部来源</option>{Object.entries(capabilitySources).map(([key, label]) => <option key={key} value={key}>{label}</option>)}</select>
      <select aria-label="能力状态" value={state} onChange={event => { setState(event.target.value as CapabilityState | ''); reset(); }}><option value="">全部状态</option>{Object.entries(capabilityStates).map(([key, label]) => <option key={key} value={key}>{label}</option>)}</select></div>
    {catalog.issues.length ? <p className="capability-library-coverage" role="status">{catalog.issues.join('；')}</p> : null}
    {selected && !catalog.loading && !catalog.items.some(item => item.key === selected) ? <p className="capability-library-coverage" role="status">原选中版本已不在当前目录中，请核对来源。</p> : null}
    <div className="capability-library-count"><span>已读取 {rows.length} 项记录</span><label>分类管理<select aria-label="打开分类管理" value="" onChange={event => { if (event.target.value) onManageKind(event.target.value as InstalledKind); }}><option value="">选择管理入口</option>{Object.entries(capabilityTypes).filter(([key]) => key !== 'unknown').map(([key, label]) => <option key={key} value={key}>{label}</option>)}<option value="policy">组织与内置策略</option></select></label></div>
    {rows.length ? <div className="capability-library-list">
      {rows.slice(currentPage * 50, (currentPage + 1) * 50).map(item =>
        <article key={item.key} data-capability-key={item.key}>
          <button data-work-id={`capability:${item.key}`} className="capability-library-primary" onClick={() => open(item.key, item.target)}>
            <span>
              <strong>{item.name}</strong>
              {item.description ? <small>{item.description}</small> : null}
            </span>
            <small className="capability-library-origin">{capabilityTypes[item.kind]} · {item.sourceLabel} · {item.versionLabel}</small>
            <span className="capability-library-state" data-attention={item.stale || item.states.includes('attention') || item.states.includes('unknown')}>
              {item.stale ? '上次记录 · ' : ''}{item.stateLabel}
            </span>
            <ArrowUpRight size={15} />
          </button>
          {isOpaqueCapabilityId(item.id) ? <div className="capability-library-identity">
            <code title={item.id}>{item.id}</code>
            <button type="button" className="btn btn-quiet" onClick={async () => setCopiedIdentity(await copyText(item.id) ? item.key : '')}>
              {copiedIdentity === item.key ? <Check size={13} /> : <Copy size={13} />}{copiedIdentity === item.key ? '已复制' : '复制 ID'}
            </button>
          </div> : null}
          {item.policyTarget ? <button className="btn btn-quiet capability-policy-link" onClick={() => open(item.key, item.policyTarget!)}>查看分配策略</button> : null}
        </article>)}
    </div> : <EmptyState icon={Library} title={catalog.loading ? '正在读取能力目录' : catalog.issues.length ? '此范围尚无已确认的能力记录' : '暂无匹配的能力记录'} text="调整类型、来源或状态，也可进入分类管理核对原记录。" />}
    {pages > 1 ? <nav className="capability-library-pagination" aria-label="能力库分页"><span>第 {currentPage + 1} / {pages} 页</span><button className="btn" disabled={!currentPage} onClick={() => { setPage(currentPage - 1); restore.current = 0; }}>上一页</button><button className="btn" disabled={currentPage + 1 === pages} onClick={() => { setPage(currentPage + 1); restore.current = 0; }}>下一页</button></nav> : null}
  </section>;
}
