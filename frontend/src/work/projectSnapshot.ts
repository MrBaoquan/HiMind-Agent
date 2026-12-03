import type { AgentActivityItem, MissionView, WorkflowCenterSnapshot, WorkspaceRegistrySnapshot } from '../services/agentApi';
import type { ManagedCatalog } from '../services/managedSessions';
import type { WorkConversationPage } from './catalogPagination';
import { projectWork, type WorkItem } from './model.ts';
import type { ConversationWorkSnapshot } from './conversationActions';

export type ProjectWorkSnapshot = { scopeKey: string; items: WorkItem[]; observedAt: string; conversationPage?: WorkConversationPage; issues: string[] };
export function projectWorkScopeKey(projectId: string, includeChildren: boolean, scope: Set<string>) {
  return JSON.stringify([projectId, includeChildren, ...(includeChildren ? [...scope].sort() : [])]);
}

/** Old callers may have workflow snapshots; the main host supplies ledger activities. */
export function workflowSnapshotActivities(snapshot: WorkflowCenterSnapshot | null): AgentActivityItem[] {
  return (snapshot?.runs || []).map(item => ({
    id: item.run.run_id, workflow_run_id: item.run.run_id, source: 'workflow', title: item.workflow_name,
    status: item.run.status, pause_kind: item.run.pause_kind || item.waiting_kind, progress: null,
    workspace_root: item.workspace_root || item.project_root || item.run.workspace_ref,
    current_step_id: item.run.current_step_id, created_at: item.run.created_at, updated_at: item.run.updated_at,
    error: item.run.error,
  }));
}

export function projectWorkItems(input: {
  projectId: string; includeChildren: boolean; scope: Set<string>; registry: WorkspaceRegistrySnapshot;
  conversations: ManagedCatalog | null; missions: MissionView[]; activities: AgentActivityItem[];
  conversationStates?: ConversationWorkSnapshot | null;
}): WorkItem[] {
  return projectWork(input).filter(item => item.projectId === input.projectId || Boolean(input.includeChildren && item.projectId && input.scope.has(item.projectId)));
}
