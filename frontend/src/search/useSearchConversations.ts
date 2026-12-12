import { useCallback, useEffect, useRef, useState } from 'react';
import { agentApi } from '../services/agentApi';
import { mergeWorkConversationPage, workCatalogError, type WorkConversationPage } from '../work/catalogPagination';

/** Query-specific, cancellable reads from the existing safe metadata snapshot. */
export function useSearchConversations(query: string) {
  const key = query.trim();
  const [retryRevision, setRetryRevision] = useState(0);
  const [state, setState] = useState<{ key: string; page: WorkConversationPage | null; loading: boolean; error: string; expired?: boolean }>({ key: '', page: null, loading: false, error: '' });
  const current = useRef(state); current.current = state;
  const revision = useRef(0), pendingMore = useRef(false);
  useEffect(() => {
    const token = ++revision.current; pendingMore.current = false;
    setState({ key, page: null, loading: Boolean(key), error: '' });
    if (!key) return;
    const timer = window.setTimeout(() => {
      void agentApi.workConversationsPage({ query: key, limit: 50 }).then(page => {
        if (token !== revision.current) return;
        if (page.schema_version !== 'work.conversations.v1' || !page.snapshot_id || !Array.isArray(page.sessions)) throw new Error('WORK_CATALOG_PAGE_INVALID');
        setState({ key, page, loading: false, error: '' });
      }).catch(() => { if (token === revision.current) setState({ key, page: null, loading: false, error: '会话匹配读取失败，请重试。' }); });
    }, 200);
    return () => { window.clearTimeout(timer); revision.current++; };
  }, [key, retryRevision]);
  const loadMore = useCallback(async () => {
    const previous = current.current; const cursor = previous.page?.next_cursor;
    if (!cursor || pendingMore.current || previous.key !== key) return;
    const token = revision.current; pendingMore.current = true;
    setState(value => ({ ...value, loading: true, error: '' }));
    try {
      const page = await agentApi.workConversationsPage({ query: key, limit: 50, cursor });
      if (page.next_cursor === cursor) throw new Error('WORK_CATALOG_CURSOR_REPEATED');
      if (token === revision.current) setState(value => ({ ...value, page: mergeWorkConversationPage(previous.page!, page), loading: false }));
    } catch (error) { if (token === revision.current) { const expired = /SNAPSHOT_EXPIRED|CURSOR_SCOPE_MISMATCH/.test(String(error)); setState(value => ({ ...value, loading: false, expired, error: expired ? workCatalogError(error) : '会话匹配读取失败，保留已读取的匹配项。' })); } }
    finally { if (token === revision.current) pendingMore.current = false; }
  }, [key]);
  return { page: state.key === key ? state.page : null, loading: Boolean(key) && (state.key !== key || state.loading), error: state.key === key ? state.error : '', expired: state.key === key && Boolean(state.expired), loadMore, retry: () => setRetryRevision(value => value + 1) };
}
