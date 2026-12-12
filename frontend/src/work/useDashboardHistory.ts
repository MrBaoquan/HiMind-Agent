import { useCallback, useEffect, useRef, useState } from 'react';
import { agentApi, type AgentTaskHistoryItem } from '../services/agentApi';
import { DASHBOARD_HISTORY_LIMIT, type DashboardTaskHistory } from './dashboardHistory';

type Snapshot = { sourceKey: string; items: AgentTaskHistoryItem[]; loading: boolean; error: string };
export function useDashboardHistory(enabled: boolean, sourceKey: string): DashboardTaskHistory {
  const [snapshot, setSnapshot] = useState<Snapshot | null>(null);
  const active = useRef({ enabled, sourceKey }); active.current = { enabled, sourceKey };
  const epoch = useRef(0);
  const pending = useRef<{ sourceKey: string; promise: Promise<void> } | null>(null);
  const refresh = useCallback((): Promise<void> => {
    if (!enabled) return Promise.resolve();
    if (pending.current?.sourceKey === sourceKey) return pending.current.promise;
    const atEpoch = epoch.current;
    const applies = () => epoch.current === atEpoch && active.current.enabled && active.current.sourceKey === sourceKey;
    setSnapshot(previous => ({ sourceKey, items: previous?.sourceKey === sourceKey ? previous.items : [], loading: true, error: previous?.sourceKey === sourceKey ? previous.error : '' }));
    const promise = agentApi.taskHistory(DASHBOARD_HISTORY_LIMIT).then(items => {
      if (applies()) setSnapshot({ sourceKey, items, loading: false, error: '' });
    }).catch(() => {
      if (applies()) setSnapshot(previous => ({ sourceKey, items: previous?.sourceKey === sourceKey ? previous.items : [], loading: false, error: '工作台任务读取失败，保留当前来源的上次记录。' }));
    }).finally(() => { if (pending.current?.promise === promise) pending.current = null; });
    pending.current = { sourceKey, promise };
    return promise;
  }, [enabled, sourceKey]);
  useEffect(() => {
    epoch.current += 1; pending.current = null;
    if (!enabled) { pending.current = null; setSnapshot(null); return; }
    void refresh();
    const timer = window.setInterval(() => { if (document.visibilityState !== 'hidden') void refresh(); }, 30000);
    const visible = () => { if (document.visibilityState === 'visible') void refresh(); };
    document.addEventListener('visibilitychange', visible);
    return () => { epoch.current += 1; pending.current = null; window.clearInterval(timer); document.removeEventListener('visibilitychange', visible); };
  }, [enabled, refresh]);
  const current = enabled && snapshot?.sourceKey === sourceKey ? snapshot : null;
  return { enabled, sourceKey, items: current?.items || [], loading: enabled && (!current || current.loading), error: current?.error || '', refresh };
}
