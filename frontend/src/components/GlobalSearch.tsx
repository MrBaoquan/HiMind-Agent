import { useContext, useEffect, useId, useMemo, useState } from 'react';
import { ArrowUpRight, ChevronDown, Search, X } from 'lucide-react';
import { ModalSurface } from './ModalSurface';
import { BusyIndicator } from './BusyIndicator';
import { searchCatalog, searchCategories, type SearchAction, type SearchCategory, type SearchCapability } from '../search/model';
import { useSearchConversations } from '../search/useSearchConversations';
import { projectWork, type WorkItem } from '../work/model';
import type { useResultCatalog } from '../work/useResultCatalog';
import type { WorkspaceRegistrySnapshot } from '../services/agentApi';
import './GlobalSearch.css';
import { PluginApplicationContext } from './PluginApplicationContext';

export function GlobalSearch({ work, registry, results, capabilities, issues = [], onAction, onClose }: { work: WorkItem[]; registry: WorkspaceRegistrySnapshot | null; results: ReturnType<typeof useResultCatalog>; capabilities: SearchCapability[]; issues?: string[]; onAction: (action: Exclude<SearchAction, { kind: 'plugin' }>) => void; onClose: () => void }) {
  const pluginApps = useContext(PluginApplicationContext);
  const [query, setQuery] = useState(''), [category, setCategory] = useState<SearchCategory | ''>('');
  const [limit, setLimit] = useState(50), [activeId, setActiveId] = useState('');
  const titleId = useId(), listId = useId();
  const conversations = useSearchConversations(query);
  const conversationMatches = useMemo(() => projectWork({ conversations: conversations.page, missions: [], activities: [], registry }), [conversations.page, registry]);
  const entries = useMemo(() => searchCatalog(query, { work, registry, results: results.items, capabilities, conversationMatches, applications: pluginApps?.applications }),
    [query, work, registry, results.items, capabilities, conversationMatches, pluginApps?.applications]);
  const matching = entries.filter(item => !category || item.category === category), visible = matching.slice(0, limit);
  const activeIndex = Math.max(0, visible.findIndex(item => item.id === activeId));
  const active = visible[activeIndex];
  const select = (action: SearchAction) => {
    onClose();
    if (action.kind === 'plugin') pluginApps?.open(action.pluginId);
    else onAction(action);
  };
  useEffect(() => { setLimit(50); setActiveId(''); }, [query, category]);
  useEffect(() => { if (active) document.getElementById(`${listId}-${active.id}`)?.scrollIntoView({ block: 'nearest' }); }, [active?.id, listId]);
  const notices = [...issues, ...results.issues, conversations.page?.next_cursor ? `会话匹配已读取 ${conversations.page.sessions.length} / ${conversations.page.total} 项，可继续读取。` : '', conversations.page?.omitted ? `${conversations.page.omitted} 项会话已删除或不可用。` : ''].filter(Boolean);
  return <ModalSurface className="global-search" titleId={titleId} onClose={onClose} dismissOnBackdrop>
    <header><h2 id={titleId}>全局查找</h2><button className="btn btn-icon" aria-label="关闭全局查找" onClick={onClose}><X size={17} /></button></header>
    <label className="global-search-input"><Search size={18} /><input data-initial-focus type="search" role="combobox" aria-label="搜索工作、项目、交付物、能力和设置" aria-autocomplete="list" aria-expanded="true" aria-controls={listId} aria-activedescendant={active ? `${listId}-${active.id}` : undefined} maxLength={200} placeholder="名称、路径、编号或设置项" value={query} onChange={event => setQuery(event.target.value)} onKeyDown={event => {
      if (event.nativeEvent.isComposing || event.altKey || event.ctrlKey || event.metaKey) return;
      if (event.key === 'ArrowDown' || event.key === 'ArrowUp') { event.preventDefault(); if (visible.length) setActiveId(visible[(activeIndex + (event.key === 'ArrowDown' ? 1 : visible.length - 1)) % visible.length].id); }
      else if (event.key === 'Enter' && active) { event.preventDefault(); select(active.action); }
    }} /></label>
    <div className="global-search-categories" aria-label="查找范围"><button className={!category ? 'active' : ''} aria-pressed={!category} onClick={() => setCategory('')}>全部</button>{Object.entries(searchCategories).map(([key, label]) => <button key={key} className={category === key ? 'active' : ''} aria-pressed={category === key} onClick={() => setCategory(key as SearchCategory)}>{label}<span>{entries.filter(item => item.category === key).length}</span></button>)}</div>
    <p className="global-search-hint">搜索名称、路径和编号；会话正文与设置值不参与检索。</p>
    {conversations.error ? <p className="global-search-error" role="status">{conversations.error}</p> : null}
    {notices.length ? <details className="global-search-coverage"><summary>来源覆盖说明 · {notices.length} 项<ChevronDown size={14} aria-hidden="true" /></summary><ul>{notices.map((notice, index) => <li key={index}>{notice}</li>)}</ul></details> : null}
    <div className="global-search-options" role="listbox" id={listId} aria-label="查找结果" aria-busy={conversations.loading || results.loading}>
      {visible.map((item, index) => <button role="option" id={`${listId}-${item.id}`} key={item.id} tabIndex={-1} aria-selected={index === activeIndex} data-search-id={item.id} onMouseMove={() => setActiveId(item.id)} onClick={() => select(item.action)}>
        <span className="global-search-kind">{searchCategories[item.category]}</span>
        <span className="global-search-option-copy"><strong title={item.title}>{item.title}</strong>{item.detail ? <small title={item.detail}>{item.detail}</small> : null}</span>
        <ArrowUpRight size={15} aria-hidden="true" />
      </button>)}
      {!visible.length ? <p className="global-search-empty">{conversations.loading ? '正在查找会话元数据…' : conversations.error ? '会话来源暂不可用，可重试或查找其他范围。' : '暂无匹配项，可缩短关键词或切换范围。'}</p> : null}
    </div>
    <footer><span>{conversations.loading || results.loading ? <><BusyIndicator size={13} /> 正在读取来源</> : `${matching.length} 个已读取的匹配项`}</span>{visible.length < matching.length ? <button className="btn btn-quiet" onClick={() => setLimit(value => value + 50)}>显示更多匹配项</button> : null}{conversations.page?.next_cursor && !conversations.expired ? <button className="btn btn-quiet" disabled={conversations.loading} onClick={() => void conversations.loadMore()}>继续读取会话匹配</button> : conversations.error && query ? <button className="btn btn-quiet" disabled={conversations.loading} onClick={conversations.retry}>{conversations.expired ? '重新查找会话' : '重试会话查找'}</button> : null}<span>↑ ↓ 选择 · Enter 打开 · Esc 关闭</span></footer>
  </ModalSurface>;
}
