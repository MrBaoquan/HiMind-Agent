import type { ApprovalItem, WorkflowCenterSnapshot } from '../services/agentApi';
import type { NavigationTarget } from '../types';
import { executionTodoId, workflowNeedsUser, type MissionTodo } from '../pages/taskCenterModel.ts';
import type { ImDestination, ImOutcome } from './useDesktopImInbox';

type WaitingRun = WorkflowCenterSnapshot['runs'][number];
type ActionKind = 'approval' | 'mission' | 'workflow' | 'conversation' | 'im';
export type ActionItem = {
  id: string; legacyId: string; kind: ActionKind;
  source: { kind: ActionKind; id: string; ownerId?: string; version: string };
  title: string; reason: string; target: NavigationTarget; supportedActions: Array<'open' | 'approve' | 'reject'>;
  approval?: ApprovalItem; mission?: MissionTodo; workflow?: WaitingRun;
  im?: { message: ImOutcome; destination: ImDestination };
};
export type ActionCatalog = {
  items: ActionItem[]; total: number; complete: boolean; issues: string[];
  approvals: ApprovalItem[]; missionTodos: MissionTodo[]; workflowRuns: WaitingRun[];
  conversationActions: ActionItem[];
  imActions: ActionItem[];
};
export function workflowActionId(workflow: WaitingRun) {
  return workflow.interaction_request
    ? `interaction:${encodeURIComponent(workflow.run.run_id)}:${encodeURIComponent(workflow.interaction_request.id)}`
    : executionTodoId(workflow.run.run_id, workflow.run.current_step_id, workflow.waiting_kind);
}

/** A read-only projection. Every mutation continues through its existing owner. */
export function buildActionCatalog(input: {
  approvals: ApprovalItem[]; missionTodos: MissionTodo[]; workflowRuns: WaitingRun[];
  conversationActions?: ActionItem[];
  imOutcomes?: ImOutcome[];
  issues?: string[]; partial?: boolean;
}): ActionCatalog {
  const items = new Map<string, ActionItem>();
  for (const approval of input.approvals) {
    const id = `approval:${approval.id}`;
    items.set(id, { id, legacyId: id, kind: 'approval', source: { kind: 'approval', id: approval.id, version: approval.created_at || '' },
      title: approval.title, reason: approval.description, target: 'inbox', supportedActions: ['approve', 'reject'], approval });
  }
  for (const mission of input.missionTodos) {
    const id = mission.id;
    items.set(id, { id, legacyId: id, kind: 'mission', source: { kind: 'mission', id: mission.missionId, version: String(mission.cursor ?? mission.id) },
      title: mission.title, reason: mission.action, target: { page: 'tasks', missionId: mission.missionId }, supportedActions: ['open'], mission });
  }
  for (const workflow of input.workflowRuns.filter(workflowNeedsUser)) {
    const request = workflow.interaction_request;
    const legacyId = executionTodoId(workflow.run.run_id, workflow.run.current_step_id, request?.kind || workflow.waiting_kind);
    const id = workflowActionId(workflow);
    items.set(id, { id, legacyId, kind: 'workflow',
      source: { kind: 'workflow', id: request?.id || legacyId, ownerId: workflow.run.run_id, version: request?.source_event_id || request?.created_at || workflow.run.updated_at },
      title: request?.title || workflow.workflow_name || workflow.workflow_id, reason: request?.description || workflow.waiting_reason || '',
      target: { page: 'workflows', runId: workflow.run.run_id }, supportedActions: ['open'], workflow });
  }
  for (const action of input.conversationActions || []) if (action.kind === 'conversation') items.set(action.id, action);
  for (const message of input.imOutcomes || []) {
    const destinations = [
      ['pending', message.pending, '待确认'],
      ['reply', message.reply, '审阅回复'],
    ] as const;
    for (const [destination, waiting, title] of destinations) {
      if (!waiting) continue;
      const id = `im:${message.identity}:${destination}`;
      items.set(id, { id, legacyId: id, kind: 'im',
        source: { kind: 'im', id: message.request_id, version: destination },
        title, reason: message.preview || '', target: 'inbox',
        supportedActions: ['open'], im: { message, destination } });
    }
  }
  const values = [...items.values()];
  const issues = [...new Set((input.issues || []).filter(Boolean))];
  return { items: values, total: values.length, complete: !input.partial && !issues.length, issues,
    approvals: values.flatMap(item => item.approval ? [item.approval] : []),
    missionTodos: values.flatMap(item => item.mission ? [item.mission] : []),
    workflowRuns: values.flatMap(item => item.workflow ? [item.workflow] : []),
    conversationActions: values.filter(item => item.kind === 'conversation'),
    imActions: values.filter(item => item.kind === 'im'),
  };
}
