import { useCallback, useEffect, useState } from 'react';
import { managedSessions, type ManagedCatalog } from '../services/managedSessions';

export function useConversationDirectory({ enabled, revision, projectId, workspace, query = '', archived = false, deleted = false, limit }: {
  enabled: boolean; revision: number; projectId?: string; workspace?: string; query?: string; archived?: boolean | null; deleted?: boolean; limit: number;
}) {
  const filter = JSON.stringify([projectId, workspace, query, archived, deleted]);
  const [result, setResult] = useState<{ filter: string; revision: number; catalog: ManagedCatalog | null; failed: boolean; failedCursor?: string } | null>(null);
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
    void managedSessions.list({ project_id: projectId, workspace_root: workspace, query, limit: pageLimit, cursor, ...(deleted ? { deleted: true } : archived === null ? {} : { archived }) }).then(page => {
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
      setResult({ filter, revision, catalog, failed: true, failedCursor: cursor });
      setRequest(null);
    });
    return () => { canceled = true; };
  }, [enabled, filter, revision, projectId, workspace, query, archived, deleted, limit, pending, current, catalog]);

  const next = catalog?.next_cursor;
  const more = useCallback(() => {
    if (enabled && next && !loading) setRequest({ filter, revision, cursor: next });
  }, [enabled, filter, revision, loading, next]);

  return {
    catalog, loading, failed, more,
    retry: () => setRequest({ filter, revision, cursor: failed ? current?.failedCursor : undefined }),
  };
}

