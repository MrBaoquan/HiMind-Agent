import { useEffect, useId, useState } from 'react';
import { Search, Trash2, X } from 'lucide-react';
import { useConfirm } from '../components/ConfirmDialog';
import { ModalSurface } from '../components/ModalSurface';
import { managedSessions, type ManagedCatalog, type ManagedMessageMatch, type ManagedMessageMatches } from '../services/managedSessions';
import type { ConversationSelection } from './ConversationProjectList';
import { conversationDraftsProtectedFromArchive, readManagedConversationUiState } from './managedConversationUiState';
import { useConversationArchivePreference } from './useConversationAutoArchive';

/** Full history uses the existing cursor contract; it is separate from the bounded daily sidebar. */
export function ConversationHistoryDirectory({ projectId, title = '全部会话', onSelect, onClose, search, fallbackFocus }: {
  projectId?: string; title?: string; onSelect: (selection: ConversationSelection) => void; onClose: () => void;
  fallbackFocus?: () => HTMLElement | null;
  search?: {
    project: string;
    session?: string;
    revision: number;
    projects: readonly {id: string; label: string; parent?: string}[];
    onProject: (id: string) => void;
    onMessage: (message: ManagedMessageMatch) => void;
  };
}) {
  const heading = useId();
  const [query, setQuery] = useState('');
  const [status, setStatus] = useState('active');
  const [filter, setFilter] = useState('');
  const [scope, setScope] = useState('conversations');
  const [messageResult, setMessageResult] = useState<{key: string; page: ManagedMessageMatches} | null>(null);
  const [messageBefore, setMessageBefore] = useState<number>();
  const [messagePrevious, setMessagePrevious] = useState<Array<number | undefined>>([]);
  const [projectPage, setProjectPage] = useState(0);
  const [cursor, setCursor] = useState<string>();
  const [previous, setPrevious] = useState<Array<string | undefined>>([]);
  const [page, setPage] = useState<ManagedCatalog | null>(null);
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState('');
  const [retry, setRetry] = useState(0);
  const [organizing, setOrganizing] = useState(false);
  const [archivePlan, setArchivePlan] = useState<{ eligible: string[]; protected: string[] }>();
  const [archiveNotice, setArchiveNotice] = useState('');
  const [selecting, setSelecting] = useState(false);
  const [selectedSessions, setSelectedSessions] = useState<Set<string>>(() => new Set());
  const [batchBusy, setBatchBusy] = useState(false);
  const confirm = useConfirm();
  const archivePreference = useConversationArchivePreference();
  const filtering = query.trim() !== filter;
  const completed = page?.sessions.filter(session => page.summaries[session.session_id]?.completed) ?? [];
  const rows = status === 'completed' ? completed : page?.sessions ?? [];
  const projectMatches = scope === 'projects' ? search?.projects.filter(item =>
    !filter || [item.label, item.parent].some(value => value?.toLocaleLowerCase().includes(filter.toLocaleLowerCase()))) ?? [] : [];
  const isMessageSearch = scope.startsWith('messages-');
  const messageKey = JSON.stringify([scope, filter, messageBefore, search?.project, search?.session, search?.revision]);
  const messagePage = messageResult?.key === messageKey ? messageResult.page : null;
  const selectableRows = status === 'deleted' ? [] : rows;
  const allPageSelected = selectableRows.length > 0 && selectableRows.every(item => selectedSessions.has(item.session_id));
  function toggleSelected(id: string) {
    setSelectedSessions(current => {
      const next = new Set(current);
      if (next.has(id)) next.delete(id); else next.add(id);
      return next;
    });
  }
  async function deleteSelected() {
    if (!selectedSessions.size || batchBusy) return;
    const candidates = rows.filter(item => selectedSessions.has(item.session_id));
    const affected = new Set(conversationDraftsProtectedFromArchive(candidates.map(item => item.session_id)));
    const eligible: typeof candidates = [];
    setBatchBusy(true);
    try {
      for (const session of candidates) {
        const id = session.session_id;
        if (affected.has(id)) continue;
        try {
          const latest = await managedSessions.get(id);
          const blocked = Boolean(latest.turn_state?.active_turn || latest.pending_input?.length
            || latest.turn_state?.outcome_detail === 'unknown' || latest.executor_switch?.pending
            || latest.inbox?.items.some(item => !['failed', 'canceled', 'completed'].includes(item.state)));
          if (blocked) affected.add(id); else eligible.push(session);
        } catch { affected.add(id); }
      }
      if (!eligible.length) {
        setArchiveNotice('选中的会话都需要先处理运行、草稿或待核对状态。');
        return;
      }
      const protectedTitles = candidates.filter(item => affected.has(item.session_id))
        .map(item => page?.summaries[item.session_id]?.title || item.session_id);
      const okay = await confirm({
        title: `删除选中的 ${eligible.length} 个会话？`,
        description: protectedTitles.length
          ? `会话会移到「已删除」，之后可以恢复；另有 ${protectedTitles.length} 个会话因仍在运行、含草稿或回执待核对而保留。`
          : '会话会移到「已删除」，之后可以恢复。',
        details: protectedTitles.length ? <ul>{protectedTitles.slice(0, 6).map(title => <li key={title}>{title}</li>)}{protectedTitles.length > 6 ? <li>另有 {protectedTitles.length - 6} 个</li> : null}</ul> : undefined,
        confirmText: '移到已删除',
        cancelText: '取消',
      });
      if (!okay) return;
      let removed = 0;
      const failed: string[] = [];
      for (const session of eligible) {
        try { await managedSessions.update(session.session_id, { deleted: true, archived: false }); removed += 1; }
        catch { failed.push(session.session_id); }
      }
      setSelectedSessions(new Set());
      setSelecting(false);
      if (removed) {
        setCursor(undefined); setPrevious([]); setRetry(value => value + 1);
        window.dispatchEvent(new Event('conversation:archived'));
      }
      setArchiveNotice(`已删除 ${removed} 个会话${affected.size ? `，保留 ${affected.size} 个` : ''}${failed.length ? `；${failed.length} 个未能删除` : ''}。`);
    } finally { setBatchBusy(false); }
  }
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
  useEffect(() => { setSelecting(false); setSelectedSessions(new Set()); }, [status, filter, cursor, scope]);
  useEffect(() => {
    const refresh = () => setRetry(value => value + 1);
    window.addEventListener('conversation:archived', refresh);
    return () => window.removeEventListener('conversation:archived', refresh);
  }, []);
  useEffect(() => {
    const timer = window.setTimeout(() => {
      setFilter(query.trim()); setCursor(undefined); setPrevious([]);
      setMessageBefore(undefined); setMessagePrevious([]); setProjectPage(0);
    }, 180);
    return () => window.clearTimeout(timer);
  }, [query]);
  useEffect(() => {
    if (scope !== 'conversations') return;
    let cancelled = false; setLoading(true); setError('');
    void managedSessions.list({ project_id: projectId, query: filter, archived: status === 'archived', deleted: status === 'deleted',
      completed: status === 'completed' ? true : undefined, limit: 24, cursor }).then(next => {
      if (!cancelled) { setPage({ ...next, sessions: next.sessions.filter(session => session.runtime_provider !== 'himind.builtin') }); setLoading(false); }
    }).catch(() => { if (!cancelled) { setPage(null); setLoading(false); setError('会话读取失败，请重试。'); } });
    return () => { cancelled = true; };
  }, [projectId, filter, cursor, retry, status, scope]);

  useEffect(() => {
    if (!isMessageSearch || !search || !filter) return;
    let cancelled = false;
    setLoading(true);
    setError('');
    setMessageResult(null);
    const read = scope === 'messages-current'
      ? search.session && managedSessions.searchSessionMessages(search.session, filter, search.revision, messageBefore)
      : scope === 'messages-project'
        ? search.project && managedSessions.searchMessages(search.project, filter, messageBefore)
        : managedSessions.searchAllMessages(filter, messageBefore);
    if (!read) { setLoading(false); return; }
    void read.then(value => { if (!cancelled) { setMessageResult({key: messageKey, page: value}); setLoading(false); } })
      .catch(() => { if (!cancelled) { setError('消息读取失败，请重试。'); setLoading(false); } });
    return () => { cancelled = true; };
  }, [messageKey, retry]);
  return <ModalSurface className="navigation-directory" titleId={heading} onClose={onClose} fallbackFocus={fallbackFocus} dismissOnBackdrop>
    <header><h2 id={heading}>{title}</h2><button type="button" className="btn btn-icon" aria-label="关闭会话目录" onClick={onClose}><X size={16} /></button></header>
    <label className="navigation-directory-search"><Search size={16} aria-hidden="true" /><input data-initial-focus type="search"
      aria-label={isMessageSearch ? '搜索消息正文' : scope === 'projects' ? '搜索项目' : '搜索完整会话历史'}
      placeholder={isMessageSearch ? '输入消息正文' : scope === 'projects' ? '项目名称' : '按标题搜索'}
      maxLength={scope === 'messages-current' ? 120 : 200} value={query} onChange={event => setQuery(event.target.value)} /></label>
    {search ? <div className="navigation-directory-section-filter">
      <select aria-label="搜索范围" value={scope} onChange={event => {
        setScope(event.target.value);
        setMessageBefore(undefined); setMessagePrevious([]); setMessageResult(null); setProjectPage(0);
        setError(''); setLoading(event.target.value === 'conversations' || event.target.value.startsWith('messages-'));
      }}>
        <option value="conversations">会话标题</option>
        {search.projects.length ? <option value="projects">项目</option> : null}
        {search.session ? <option value="messages-current">当前会话正文</option> : null}
        {search.project ? <option value="messages-project">当前项目正文</option> : null}
        <option value="messages-all">全部项目正文</option>
      </select>
    </div> : null}
    {scope === 'conversations' ? <><div className="conversation-directory-filters"><div role="group" aria-label="会话状态">{[
      ['active', '最近'], ['completed', '任务已完成'], ['archived', '已归档'], ['deleted', '已删除'],
    ].map(([key, label]) => <button className="btn btn-quiet" type="button" key={key} aria-pressed={status === key} onClick={() => { setStatus(key); setCursor(undefined); setPrevious([]); }}>{label}</button>)}</div></div>
    {scope === 'conversations' && status !== 'deleted' && rows.length ? <div className="conversation-directory-filters conversation-directory-batch">
      <button className="btn btn-quiet" type="button" aria-pressed={selecting} onClick={() => { setSelecting(value => !value); setSelectedSessions(new Set()); }}>{selecting ? '取消选择' : '批量选择'}</button>
      {selecting ? <><label className="navigation-directory-select-all"><input type="checkbox" checked={allPageSelected} onChange={() => setSelectedSessions(allPageSelected ? new Set() : new Set(selectableRows.map(item => item.session_id)))} />全选本页</label><button className="btn btn-danger" type="button" disabled={batchBusy || !selectedSessions.size} onClick={() => void deleteSelected()}><Trash2 size={14} aria-hidden="true" />删除选中{selectedSessions.size ? ` (${selectedSessions.size})` : ''}</button></> : null}
    </div> : null}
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
        : rows.length ? rows.map(session => {
          const active = selecting && status !== 'deleted';
          const checked = selectedSessions.has(session.session_id);
          return <div className="navigation-directory-row" data-selected={checked} key={session.session_id}>
            {active ? <input type="checkbox" aria-label={`选择 ${page?.summaries[session.session_id]?.title || '新对话'}`} checked={checked} onChange={() => toggleSelected(session.session_id)} /> : null}
            <button type="button" className="navigation-directory-item" onClick={() => {
              if (active) { toggleSelected(session.session_id); return; }
              onClose(); onSelect({ session, summary: page?.summaries[session.session_id], fromProject: Boolean(projectId) });
            }}><strong>{page?.summaries[session.session_id]?.title || '新对话'}</strong><small>{session.workspace_ref}</small></button>
          </div>;
        }) : <p>本页没有匹配的会话。</p>}
    </div>
    <footer><span>第 {previous.length + 1} 页{page ? ` · 共 ${page.total} 个会话` : ''}</span><div>
      <button className="btn" disabled={loading || filtering || !previous.length} onClick={() => { setCursor(previous[previous.length - 1]); setPrevious(value => value.slice(0, -1)); }}>上一页</button>
      <button className="btn" disabled={loading || filtering || !page?.next_cursor} onClick={() => { setPrevious(value => [...value, cursor]); setCursor(page!.next_cursor!); }}>下一页</button>
    </div></footer>
    </> : scope === 'projects' ? <>
      <div className="navigation-directory-list" aria-busy={filtering}>
        {projectMatches.slice(projectPage * 24, (projectPage + 1) * 24).map(project => <button type="button"
          className="navigation-directory-item" key={project.id} onClick={() => { onClose(); search?.onProject(project.id); }}>
          <strong>{project.label}</strong>{project.parent ? <small>{project.parent}</small> : null}
        </button>)}
        {!filtering && !projectMatches.length ? <p>没有匹配的项目。</p> : null}
      </div>
      {projectMatches.length > 24 ? <footer><span>第 {projectPage + 1} 页</span><div>
        <button type="button" className="btn" disabled={filtering || !projectPage} onClick={() => setProjectPage(page => page - 1)}>上一页</button>
        <button type="button" className="btn" disabled={filtering || (projectPage + 1) * 24 >= projectMatches.length} onClick={() => setProjectPage(page => page + 1)}>下一页</button>
      </div></footer> : null}
    </> : isMessageSearch && search ? <>
      <div className="navigation-directory-list" aria-busy={Boolean(filter) && (loading || filtering)}>
        {filtering || filter && loading ? <p role="status">正在查找…</p>
          : error && filter ? <p role="alert">{error}<button type="button" className="btn" onClick={() => setRetry(value => value + 1)}>重试</button></p>
          : filter && messagePage?.matches.length ? messagePage.matches.map(item => <button type="button"
            className="navigation-directory-item" key={item.session_id + ':' + item.sequence} onClick={() => { onClose(); search.onMessage(item); }}>
            <strong>{item.title}{scope === 'messages-all' && item.project_id
              ? ' · ' + (search.projects.find(project => project.id === item.project_id)?.label ?? '') : ''}</strong><small>{item.snippet}</small>
          </button>) : filter ? <p role="status">没有匹配的消息。</p> : null}
      </div>
      {filter && (messagePrevious.length > 0 || messagePage?.next_before != null) ? <footer><span>第 {messagePrevious.length + 1} 页</span><div>
        <button type="button" className="btn" disabled={loading || filtering || !messagePrevious.length} onClick={() => {
          setMessageBefore(messagePrevious[messagePrevious.length - 1]); setMessagePrevious(value => value.slice(0, -1));
        }}>上一页</button>
        <button type="button" className="btn" disabled={loading || filtering || messagePage?.next_before == null} onClick={() => {
          if (messagePage?.next_before == null) return;
          setMessagePrevious(value => [...value, messageBefore]); setMessageBefore(messagePage.next_before);
        }}>下一页</button>
      </div></footer> : null}
    </> : null}
  </ModalSurface>;
}
