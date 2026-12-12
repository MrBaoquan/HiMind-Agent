import type { AgentActivityItem, MissionView, WorkspaceRegistrySnapshot } from '../services/agentApi';
import type { ManagedCatalog } from '../services/managedSessions';
import type { NavigationTarget } from '../types';
import { activityStatusLabel, projectTasks, taskLifecycle } from '../pages/taskCenterModel.ts';
import { conversationWorkspaceBinding } from '../pages/conversationWorkspaceTarget.ts';
import { missionStatusLabel } from '../pages/missionView.ts';
import { taskStatusLabel } from '../pages/taskView.ts';
import { conversationWorkStatus, type ConversationWorkSnapshot } from './conversationActions.ts';
import { workLifecycleLabels, type WorkLifecycle } from './lifecycle.ts';
import { workTimestamp } from './timestamp.ts';
import { dashboardTaskActivities, type DashboardTaskHistory } from './dashboardHistory.ts';
export { workTimestamp } from './timestamp.ts';

export type WorkKind = 'conversation' | 'mission' | 'run' | 'dashboard-task';
export type WorkSourceReference = { kind: WorkKind; id: string; ownerId?: string; version?: string };
export type WorkItem = {
  id: string; source: WorkSourceReference; kind: WorkKind; title: string; projectId: string;
  workspace: string; provider: string; rawStatus: string; lifecycle: WorkLifecycle; statusLabel: string;
  updatedAt: string; pinned: boolean; needsUser: boolean; target: NavigationTarget; search: string;
};
export type CatalogCoverage = { source: 'conversations' | 'conversation-actions' | 'missions' | 'runs' | 'dashboard'; label: string; state: 'loading' | 'complete' | 'partial' | 'unavailable'; count: number; total?: number; error?: string };
export function compareWork(left: WorkItem, right: WorkItem) {
  return workTimestamp(right.updatedAt) - workTimestamp(left.updatedAt) || left.id.localeCompare(right.id);
}
export function projectWork(input: { conversations: ManagedCatalog | null; conversationStates?: ConversationWorkSnapshot | null; missions: MissionView[]; activities: AgentActivityItem[]; registry?: WorkspaceRegistrySnapshot | null; dashboard?: Pick<DashboardTaskHistory, 'enabled' | 'sourceKey' | 'items'> }): WorkItem[] {
  const rows: WorkItem[] = [];
  const projects = input.registry?.projects || [];
  const projectForPath = (path: string) => conversationWorkspaceBinding(input.registry || null, path)?.project_id || '';
  const states = new Map(input.conversationStates?.states.map(row => [row.session.session_id, row]));
  const sessions = new Map([...states.values()].map(row => [row.session.session_id, row.session]));
  for (const session of input.conversations?.sessions || []) sessions.set(session.session_id, session);
  for (const session of sessions.values()) {
    const summary = input.conversations?.summaries[session.session_id];
    const state = states.get(session.session_id);
    if (session.runtime_provider === 'himind.builtin' || summary?.archived || summary?.deleted) continue;
    const projectId = session.project_id || '';
    const project = projects.find(item => item.id === projectId);
    const title = summary?.custom_title?.trim() || state?.title?.trim() || summary?.title?.trim() || '新对话';
    const status = state ? conversationWorkStatus(state) : { rawStatus: '', lifecycle: 'unknown' as const, statusLabel: '对话', needsUser: false };
    rows.push({
      id: `conversation:${session.session_id}`, source: { kind: 'conversation', id: session.session_id }, kind: 'conversation', title,
      projectId, workspace: session.workspace_ref || '', provider: session.runtime_provider, ...status,
      updatedAt: state?.updated_at || summary?.updated_at || '', pinned: Boolean(summary?.pinned),
      target: { page: 'builtin-ai', sessionId: session.session_id, projectId, workspace: session.workspace_ref || '', projectName: project?.name || projectId || '个人工作' },
      search: [title, session.session_id, session.workspace_ref, project?.name, session.runtime_provider].join(' '),
    });
  }
  for (const row of projectTasks(input.missions, input.activities).rows) {
    const lifecycle = taskLifecycle(row, input.activities);
    const statusLabel = row.mission
      ? row.mission.status === 'active' && lifecycle === 'ready' ? workLifecycleLabels.ready : missionStatusLabel(row.mission, [], input.activities)
      : activityStatusLabel(row.activity!) || taskStatusLabel(row.status);
    const runId = row.activity?.workflow_run_id;
    rows.push({
      id: row.mission ? row.id : `run:${runId || row.activity!.id}`, source: { kind: row.kind === 'mission' ? 'mission' : 'run', id: row.mission?.mission_id || runId || row.activity!.id },
      kind: row.kind === 'mission' ? 'mission' : 'run', title: row.title, projectId: projectForPath(row.workspace), workspace: row.workspace,
      provider: row.client, rawStatus: row.status, lifecycle, statusLabel, updatedAt: row.updatedAt,
      pinned: false, needsUser: row.needsUser,
      target: row.mission ? { page: 'tasks', missionId: row.mission.mission_id }
        : runId ? { page: 'workflows', runId } : { page: 'tasks', activityId: row.activity!.id, taskView: 'independent' },
      search: row.search,
    });
  }
  if (input.dashboard?.enabled) for (const row of projectTasks([], dashboardTaskActivities(input.dashboard.items)).rows) {
    const activity = row.activity!;
    rows.push({
      id: `dashboard-task:${encodeURIComponent(input.dashboard.sourceKey)}:${activity.id}`,
      source: { kind: 'dashboard-task', id: activity.id, ownerId: input.dashboard.sourceKey, version: activity.updated_at },
      kind: 'dashboard-task', title: row.title, projectId: '', workspace: '', provider: '工作台',
      rawStatus: row.status, lifecycle: taskLifecycle(row), statusLabel: activityStatusLabel(activity) || taskStatusLabel(row.status),
      updatedAt: row.updatedAt, pinned: false, needsUser: false,
      target: { page: 'tasks', activityId: activity.id, activitySource: 'dashboard', taskView: 'independent' },
      search: [row.search, '工作台 Dashboard'].join(' '),
    });
  }
  const unique = new Map<string, WorkItem>();
  for (const row of rows) {
    const previous = unique.get(row.id);
    if (!previous || workTimestamp(row.updatedAt) > workTimestamp(previous.updatedAt)) unique.set(row.id, row);
  }
  return [...unique.values()].sort(compareWork);
}
