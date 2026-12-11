import type { AgentActivityItem, MissionEvent, MissionTaskSpec, MissionTaskView, MissionView } from '../services/agentApi';
import { missionDeliveries, missionRunningTasks, missionRunningVerifications, missionTaskAttemptResolution, missionTaskDeliveryUncertain, missionTaskExecutionLabel } from './missionView';

export type MissionWorkbenchTab = 'overview' | 'collaboration' | 'graph' | 'timeline' | 'delivery';
export type MissionEvidencePart = 'implementation' | 'checks' | 'verification' | 'artifacts';
export type MissionTaskSelection = { id: string; part?: MissionEvidencePart; event?: MissionEvent; runId?: string };

// The workflow run page can unmount the Mission. Keep one return location for that navigation.
export const missionTimelineReturn: {
  current?: { missionId: string; scroll: number; lane: string; allEvents: boolean };
} = {};

export function missionWorkbench(mission: MissionView, activities: AgentActivityItem[], fresh: boolean) {
  const tasks: MissionTaskView[] = mission.status === 'awaiting_confirmation'
    ? mission.proposed_tasks.map(spec => ({ spec, status: 'proposed', attempt_run_id: '', verification_run_id: '', verification_passed: null, evidence_refs: [] }))
    : mission.tasks;
  const byId = new Map(tasks.map(task => [task.spec.id, task]));
  const roles = new Map(mission.assignment?.roles.map(role => [role.role_id, role.label]));
  const implementations = new Set(fresh ? missionRunningTasks(mission, activities).map(task => task.spec.id) : []);
  const verifications = new Set(fresh ? missionRunningVerifications(mission, activities).map(task => task.spec.id) : []);
  const deliveries = missionDeliveries(mission);
  const facts = new Map(tasks.map(task => {
    const { spec, status } = task;
    const verification = verifications.has(spec.id);
    const live = verification || implementations.has(spec.id);
    const label = !fresh && ['running', 'awaiting_verification'].includes(status) ? '运行状态待核实'
      : verification ? '独立验收中'
      : status === 'awaiting_verification' ? (task.verification_run_id ? '已派发验收' : '待独立验收')
      : status === 'completed' ? '已验收'
      : missionTaskExecutionLabel(mission, task, fresh ? activities : []);
    const upstream = (spec.depends_on || []).filter(id => {
      const parent = byId.get(id);
      return parent?.status !== 'completed' || parent.verification_passed !== true;
    });
    const role = [roles.get(spec.execution?.role_id) || spec.execution?.role_id, spec.execution?.executor].filter(Boolean).join(' · ');
    const uncertain = fresh && ['active', 'waiting'].includes(mission.status)
      && (Boolean(missionTaskAttemptResolution(task)) || missionTaskDeliveryUncertain(mission, task, activities));
    return [spec.id, { task, label, live, verification, upstream, role, uncertain }];
  }));
  return { tasks, byId, facts, deliveries, live: fresh ? implementations.size + verifications.size : null };
}

export type MissionWorkbench = ReturnType<typeof missionWorkbench>;

export function workbenchTaskEvents(events: MissionEvent[], missionId: string) {
  const grouped = new Map<string, MissionEvent[]>();
  for (const event of events) {
    if (event.mission_id !== missionId) continue;
    const lane = grouped.get(event.task_id) ?? [];
    lane.push(event);
    grouped.set(event.task_id, lane);
  }
  return grouped;
}

export function taskSpecTopology(specs: MissionTaskSpec[]) {
  return specs.map(({ id, depends_on, repair_of }) => ({ id, dependencies: depends_on || [], parent: repair_of || '' }));
}
