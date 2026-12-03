import { useEffect, useId, useState } from 'react';
import { Search, X, MessageSquare } from 'lucide-react';
import { ModalSurface } from '../components/ModalSurface';
import { managedSessions, type ManagedCatalog } from '../services/managedSessions';
import type { ConversationSelection } from './ConversationProjectList';

/** Full history uses the existing cursor contract; it is separate from the bounded daily sidebar. */
export function ConversationHistoryDirectory({ projectId, title = '全部会话', onSelect, onClose, onSearchMessages }: {
  projectId?: string; title?: string; onSelect: (selection: ConversationSelection) => void; onClose: () => void; onSearchMessages?: () => void;
}) {
  const heading = useId();
  const [query, setQuery] = useState('');
  const [status, setStatus] = useState('active');
  const [filter, setFilter] = useState('');
  const [cursor, setCursor] = useState<string>();
  const [previous, setPrevious] = useState<Array<string | undefined>>([]);
  const [page, setPage] = useState<ManagedCatalog | null>(null);
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState('');
  const [retry, setRetry] = useState(0);
  const filtering = query.trim() !== filter;
  useEffect(() => {
    const timer = window.setTimeout(() => { setFilter(query.trim()); setCursor(undefined); setPrevious([]); }, 180);
    return () => window.clearTimeout(timer);
  }, [query]);
  useEffect(() => {
    let cancelled = false; setLoading(true); setError('');
    void managedSessions.list({ project_id: projectId, query: filter, archived: status === 'archived', deleted: status === 'deleted', limit: 24, cursor }).then(next => {
      if (!cancelled) { setPage({ ...next, sessions: next.sessions.filter(session => session.runtime_provider !== 'himind.builtin') }); setLoading(false); }
    }).catch(() => { if (!cancelled) { setPage(null); setLoading(false); setError('会话读取失败，请重试。'); } });
    return () => { cancelled = true; };
  }, [projectId, filter, cursor, retry, status]);
  return <ModalSurface className="navigation-directory" titleId={heading} onClose={onClose} dismissOnBackdrop>
    <header><h2 id={heading}>{title}</h2><button type="button" className="btn btn-icon" aria-label="关闭会话目录" onClick={onClose}><X size={16} /></button></header>
    <label className="navigation-directory-search"><Search size={16} /><input data-initial-focus type="search" aria-label="搜索完整会话历史" placeholder="按标题搜索" value={query} onChange={event => setQuery(event.target.value)} /></label>
    <div className="conversation-directory-filters"><div role="group" aria-label="会话状态">{[
      ['active', '最近'], ['archived', '已归档'], ['deleted', '已删除'],
    ].map(([key, label]) => <button className="btn btn-quiet" type="button" key={key} aria-pressed={status === key} onClick={() => { setStatus(key); setCursor(undefined); setPrevious([]); }}>{label}</button>)}</div>
      {onSearchMessages ? <button type="button" className="btn btn-quiet" onClick={() => { onClose(); onSearchMessages(); }}><MessageSquare size={14} />搜索当前项目消息</button> : null}</div>
    <div className="navigation-directory-list" aria-busy={loading || filtering}>
      {loading || filtering ? <p role="status">正在读取会话…</p> : error ? <p role="alert">{error}<button className="btn" onClick={() => setRetry(value => value + 1)}>重试</button></p>
        : page?.sessions.length ? page.sessions.map(session => <button type="button" className="navigation-directory-item" key={session.session_id}
          onClick={() => { onClose(); onSelect({ session, summary: page.summaries[session.session_id], fromProject: Boolean(projectId) }); }}>
          <strong>{page.summaries[session.session_id]?.title || '新对话'}</strong><small>{session.workspace_ref}</small></button>) : <p>没有匹配的会话。</p>}
    </div>
    <footer><span>第 {previous.length + 1} 页{page ? ` · 共 ${page.total} 个会话` : ''}</span><div>
      <button className="btn" disabled={loading || filtering || !previous.length} onClick={() => { setCursor(previous[previous.length - 1]); setPrevious(value => value.slice(0, -1)); }}>上一页</button>
      <button className="btn" disabled={loading || filtering || !page?.next_cursor} onClick={() => { setPrevious(value => [...value, cursor]); setCursor(page!.next_cursor!); }}>下一页</button>
    </div></footer>
  </ModalSurface>;
}
