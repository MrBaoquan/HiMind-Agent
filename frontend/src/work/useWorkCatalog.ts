import { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import { agentApi, type WorkspaceRegistrySnapshot } from '../services/agentApi';
import { managedSessions } from '../services/managedSessions';
import type { MissionCatalog } from '../pages/useMissionCatalog';
import { projectWork, type CatalogCoverage } from './model';
import { mergeConversationWork, projectConversationActions, type ConversationWorkSnapshot } from './conversationActions';
import { DASHBOARD_HISTORY_LIMIT, type DashboardTaskHistory } from './dashboardHistory';
import { mergeWorkConversationPage, workCatalogError, type WorkConversationPage } from './catalogPagination';

export function useWorkCatalog(missions: MissionCatalog, enabled = true, dashboard?: DashboardTaskHistory) {
  const [conversations, setConversations] = useState<WorkConversationPage | null>(null);
  const [hasNewRecords, setHasNewRecords] = useState(false);
  const [registry, setRegistry] = useState<WorkspaceRegistrySnapshot | null>(null);
  const [error, setError] = useState('');
  const [loading, setLoading] = useState(enabled);
  const current = useRef(conversations); current.current = conversations;
  const pending = useRef<Promise<void> | null>(null);
  const metadataDirty = useRef(false);
  const [runtime, setRuntime] = useState<ConversationWorkSnapshot | null>(null);
  const [runtimeError, setRuntimeError] = useState('');
  const [runtimeLoading, setRuntimeLoading] = useState(enabled);
  const runtimePending = useRef<Promise<void> | null>(null);
  const runtimeDirty = useRef(false);
  const requestedKey = (conversations?.sessions || []).map(row => row.session_id).slice(0, 200).sort().join('\n');
  const runtimeIds = useRef<string[]>([]); runtimeIds.current = requestedKey ? requestedKey.split('\n') : [];
  const readRuntime = useCallback(function refreshRuntime(): Promise<void> {
    if (runtimePending.current) { runtimeDirty.current = true; return runtimePending.current; }
    const operation = agentApi.workActionsSnapshot(runtimeIds.current).then(value => {
      if (value.schema_version !== 'work.actions.v1' || !Array.isArray(value.states)) throw new Error('Invalid work action snapshot');
      setRuntime(previous => mergeConversationWork(previous, value)); setRuntimeError('');
    }).catch(() => setRuntimeError('对话行动读取失败，保留上次事项。')).finally(() => {
      runtimePending.current = null; setRuntimeLoading(false);
      if (runtimeDirty.current) { runtimeDirty.current = false; void refreshRuntime(); }
    });
    runtimePending.current = operation; return operation;
  }, []);
  useEffect(() => { if (enabled) void readRuntime(); }, [enabled, requestedKey, readRuntime]);
  const read = useCallback(function readMetadata(more = false): Promise<void> {
    if (pending.current) { if (!more) metadataDirty.current = true; return pending.current; }
    const cursor = more ? current.current?.next_cursor || undefined : undefined;
    if (more && !cursor) return Promise.resolve();
    setLoading(true);
    const operation = agentApi.workConversationsPage({ limit: 100, ...(cursor ? { cursor } : {}) }).then(value => {
      if (value.schema_version !== 'work.conversations.v1' || !value.snapshot_id) throw new Error('WORK_CATALOG_PAGE_INVALID');
      const next = cursor && current.current ? mergeWorkConversationPage(current.current, value) : value;
      setConversations(next);
      if (!cursor) setHasNewRecords(false);
      setError('');
    }).catch(error => setError(workCatalogError(error))).finally(() => {
      pending.current = null; setLoading(false);
      if (metadataDirty.current) { metadataDirty.current = false; void readMetadata(); }
    });
    pending.current = operation;
    return operation;
  }, []);
  useEffect(() => {
    if (!enabled) return;
    void read();
    void agentApi.workspaceRegistry().then(setRegistry).catch(() => {});
    let stopped = false;
    let unsubscribe: (() => void) | undefined;
    const refresh = () => { if (current.current) setHasNewRecords(true); else void read(); void readRuntime(); };
    void managedSessions.onChange(null, refresh).then(stop => { if (stopped) stop(); else unsubscribe = stop; }).catch(() => {});
    const timer = window.setInterval(() => { if (document.visibilityState !== 'hidden') void readRuntime(); }, 5000);
    const visible = () => { if (document.visibilityState === 'visible') refresh(); };
    document.addEventListener('visibilitychange', visible);
    return () => { stopped = true; unsubscribe?.(); window.clearInterval(timer); document.removeEventListener('visibilitychange', visible); };
  }, [enabled, read, readRuntime]);
  const items = useMemo(() => projectWork({ conversations, conversationStates: runtime, missions: missions.missions, activities: missions.activities || [], registry, dashboard }), [conversations, runtime, missions.missions, missions.activities, registry, dashboard?.items, dashboard?.enabled, dashboard?.sourceKey]);
  const conversationActions = useMemo(() => projectConversationActions(runtime), [runtime]);
  const runtimeIssue = runtimeError || (runtime?.unknown_inputs ? `${runtime.unknown_inputs} 个会话的交互状态暂不可确认。` : runtime && !runtime.complete ? '会话状态与行动尚未完整读取。' : '');
  const coverage: CatalogCoverage[] = [
    { source: 'conversations', label: '对话', state: error ? 'unavailable' : !conversations && loading ? 'loading' : conversations && (conversations.next_cursor || conversations.sessions.length < conversations.total) ? 'partial' : 'complete', count: conversations?.sessions.length || 0, total: conversations?.total, error },
    { source: 'conversation-actions', label: '对话状态与行动', state: runtimeError ? 'unavailable' : runtimeLoading ? 'loading' : runtime?.complete ? 'complete' : 'partial', count: runtime?.states.length || 0, total: runtime?.total, error: runtimeIssue },
    { source: 'missions', label: '协作任务', state: missions.error ? 'unavailable' : missions.loading ? 'loading' : missions.missions.length >= 500 ? 'partial' : 'complete', count: missions.missions.length, error: missions.error },
    { source: 'runs', label: '本机运行', state: missions.activityError ? 'unavailable' : missions.loading ? 'loading' : (missions.activities?.length || 0) >= 200 ? 'partial' : 'complete', count: (missions.activities || []).length, error: missions.activityError },
  ];
  if (dashboard?.enabled) coverage.push({ source: 'dashboard', label: '工作台任务', state: dashboard.error ? 'unavailable' : dashboard.loading ? 'loading' : dashboard.items.length >= DASHBOARD_HISTORY_LIMIT ? 'partial' : 'complete', count: dashboard.items.length, error: dashboard.error });
  return { items, coverage, registry, loading, conversationStates: runtime, conversationActions, conversationActionsComplete: Boolean(runtime?.complete && !runtimeError), conversationActionsIssue: runtimeIssue,
    hasNewRecords, hasMore: Boolean(conversations?.next_cursor), loadMore: () => read(true), refresh: () => Promise.all([read(), readRuntime(), missions.refresh(), dashboard?.refresh()]) };
}
