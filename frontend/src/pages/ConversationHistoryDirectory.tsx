import { useEffect, useId, useState } from 'react';
import { Search, X, MessageSquare } from 'lucide-react';
import { ModalSurface } from '../components/ModalSurface';
import { managedSessions, type ManagedCatalog } from '../services/managedSessions';
import type { ConversationSelection } from './ConversationProjectList';
import { conversationDraftsProtectedFromArchive, readManagedConversationUiState } from './managedConversationUiState';
import { useConversationArchivePreference } from './useConversationAutoArchive';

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
  const [organizing, setOrganizing] = useState(false);
  const [archivePlan, setArchivePlan] = useState<{ eligible: string[]; protected: string[] }>();
  const [archiveNotice, setArchiveNotice] = useState('');
  const archivePreference = useConversationArchivePreference();
  const filtering = query.trim() !== filter;
  const completed = page?.sessions.filter(session => page.summaries[session.session_id]?.completed) ?? [];
  const rows = status === 'completed' ? completed : page?.sessions ?? [];
  async function archive(apply: boolean) {
    setOrganizing(true);
    setArchiveNotice('');
    try {
      const candidates = apply ? archivePlan?.eligible ?? [] : completed.map(item => item.session_id);
      const drafts = new Set(conversationDraftsProtectedFromArchive(candidates));
      const projects = new Set(['', ...completed.map(item => item.project_id || '')]);
      for (const project of projects) {
        const ui = readManagedConversationUiState(project);
        for (const map of [ui.drafts, ui.draftFiles, ui.draftSkills, ui.draftDiffComments, ui.draftWebComments]) {
          for (const id of candidates) {
            if (map?.[id]) drafts.add(id);
          }
        }
      }
      const result = await managedSessions.archiveCompleted(
        candidates, [...drafts], apply);
      if (apply) {
        setArchivePlan(undefined);
        setArchiveNotice(`已归档 ${result.eligible.length} 个会话${result.protected.length ? `，保留 ${result.protected.length} 个状态有变化的会话` : ''}。`);
        setCursor(undefined);
        setPrevious([]);
        setRetry(value => value + 1);
      } else {
        setArchivePlan(result);
      }
    } catch {
      setArchiveNotice('会话整理未完成，请重新核对。');
    } finally { setOrganizing(false); }
  }
  useEffect(() => { setArchivePlan(undefined); }, [projectId, filter, cursor, status]);
  useEffect(() => {
    const refresh = () => setRetry(value => value + 1);
    window.addEventListener('conversation:archived', refresh);
    return () => window.removeEventListener('conversation:archived', refresh);
  }, []);
  useEffect(() => {
    const timer = window.setTimeout(() => { setFilter(query.trim()); setCursor(undefined); setPrevious([]); }, 180);
    return () => window.clearTimeout(timer);
  }, [query]);
  useEffect(() => {
    let cancelled = false; setLoading(true); setError('');
    void managedSessions.list({ project_id: projectId, query: filter, archived: status === 'archived', deleted: status === 'deleted',
      completed: status === 'completed' ? true : undefined, limit: 24, cursor }).then(next => {
      if (!cancelled) { setPage({ ...next, sessions: next.sessions.filter(session => session.runtime_provider !== 'himind.builtin') }); setLoading(false); }
    }).catch(() => { if (!cancelled) { setPage(null); setLoading(false); setError('会话读取失败，请重试。'); } });
    return () => { cancelled = true; };
  }, [projectId, filter, cursor, retry, status]);
  return <ModalSurface className="navigation-directory" titleId={heading} onClose={onClose} dismissOnBackdrop>
    <header><h2 id={heading}>{title}</h2><button type="button" className="btn btn-icon" aria-label="关闭会话目录" onClick={onClose}><X size={16} /></button></header>
    <label className="navigation-directory-search"><Search size={16} /><input data-initial-focus type="search" aria-label="搜索完整会话历史" placeholder="按标题搜索" value={query} onChange={event => setQuery(event.target.value)} /></label>
    <div className="conversation-directory-filters"><div role="group" aria-label="会话状态">{[
      ['active', '最近'], ['completed', '任务已完成'], ['archived', '已归档'], ['deleted', '已删除'],
    ].map(([key, label]) => <button className="btn btn-quiet" type="button" key={key} aria-pressed={status === key} onClick={() => { setStatus(key); setCursor(undefined); setPrevious([]); }}>{label}</button>)}</div>
      {onSearchMessages ? <button type="button" className="btn btn-quiet" onClick={() => { onClose(); onSearchMessages(); }}><MessageSquare size={14} />搜索当前项目消息</button> : null}</div>
    {status === 'completed' && completed.length ? <div className="conversation-directory-filters">
      {archivePlan ? <>
        <span role="status">本页可归档 {archivePlan.eligible.length} 个，保留 {archivePlan.protected.length} 个。</span>
        <button type="button" className="btn" disabled={organizing || !archivePlan.eligible.length} onClick={() => void archive(true)}>归档这些会话</button>
        <button type="button" className="btn" disabled={organizing} onClick={() => setArchivePlan(undefined)}>取消</button>
      </> : <button type="button" className="btn" disabled={organizing || loading || filtering} onClick={() => void archive(false)}>核对本页可归档会话</button>}
    </div> : null}
    {status === 'completed' ? <div className="conversation-directory-filters">
      <label>自动归档 <select value={archivePreference.value} onChange={event => {
        const days = Number(event.target.value);
        archivePreference.update(days === 7 || days === 30 ? days : 0);
      }}>
        <option value={0}>关闭</option>
        <option value={7}>完成 7 天后</option>
        <option value={30}>完成 30 天后</option>
      </select></label>
      {archivePreference.error ? <span role="alert">暂时无法保存归档偏好。</span> : null}
    </div> : null}
    {archiveNotice ? <p role="status">{archiveNotice}</p> : null}
    <div className="navigation-directory-list" aria-busy={loading || filtering}>
      {loading || filtering ? <p role="status">正在读取会话…</p> : error ? <p role="alert">{error}<button className="btn" onClick={() => setRetry(value => value + 1)}>重试</button></p>
        : rows.length ? rows.map(session => <button type="button" className="navigation-directory-item" key={session.session_id}
          onClick={() => { onClose(); onSelect({ session, summary: page?.summaries[session.session_id], fromProject: Boolean(projectId) }); }}>
          <strong>{page?.summaries[session.session_id]?.title || '新对话'}</strong><small>{session.workspace_ref}</small></button>) : <p>本页没有匹配的会话。</p>}
    </div>
    <footer><span>第 {previous.length + 1} 页{page ? ` · 共 ${page.total} 个会话` : ''}</span><div>
      <button className="btn" disabled={loading || filtering || !previous.length} onClick={() => { setCursor(previous[previous.length - 1]); setPrevious(value => value.slice(0, -1)); }}>上一页</button>
      <button className="btn" disabled={loading || filtering || !page?.next_cursor} onClick={() => { setPrevious(value => [...value, cursor]); setCursor(page!.next_cursor!); }}>下一页</button>
    </div></footer>
  </ModalSurface>;
}
