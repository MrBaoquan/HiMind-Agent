import type { AgentActivityItem, AgentTaskHistoryItem } from '../services/agentApi';
import { taskTypeLabel } from '../pages/taskView.ts';

export const DASHBOARD_HISTORY_LIMIT = 100;
export type DashboardTaskHistory = {
  enabled: boolean; sourceKey: string; items: AgentTaskHistoryItem[]; loading: boolean; error: string;
  refresh: () => Promise<void>;
};

/** The Dashboard remains the record owner; this adapter adds no execution or action facts. */
export function dashboardTaskActivities(items: AgentTaskHistoryItem[]): AgentActivityItem[] {
  return items.map(item => ({ ...item, source: 'dashboard', title: taskTypeLabel(item.task_type), progress: item.progress ?? null }));
}

export function activitySelectionKey(item: Pick<AgentActivityItem, 'id' | 'source'>) {
  return item.source === 'dashboard' ? `dashboard-task:${item.id}` : `activity:${item.id}`;
}
