import assert from 'node:assert/strict';
import { projectWork, workTimestamp } from '../src/work/model.ts';
import { workLifecycle } from '../src/work/lifecycle.ts';
import type { AgentActivityItem, AgentTaskHistoryItem, MissionView } from '../src/services/agentApi.ts';
import type { ManagedCatalog } from '../src/services/managedSessions.ts';

const mission = { mission_id: 'm1', title: '同名工作', objective: '目标', status: 'running', workspace: { root: 'C:/project' },
  tasks: [{ attempt_run_id: 'attempt-1' }, { attempt_run_id: 'attempt-2' }, { attempt_run_id: 'attempt-3' }], updated_at: '2026-12-02T08:00:00Z', handoff: null } as MissionView;
const activity = (id: string, values: Partial<AgentActivityItem> = {}): AgentActivityItem => ({ id, title: '同名工作', source: 'workflow', status: 'running', progress: null, created_at: '1796198400', updated_at: '1796198400', workspace_root: 'C:/project', workflow_run_id: id, ...values });
const conversations: ManagedCatalog = { total: 3, sessions: [
  { session_id: 's1', project_id: 'p1', workspace_ref: 'C:/project', provider_session_id: 'native-s1', runtime_provider: 'personal.codex' },
  { session_id: 's2', project_id: 'p1', workspace_ref: 'C:/project', provider_session_id: 'native-s2', runtime_provider: 'personal.codex' },
  { session_id: 'archived', provider_session_id: 'old', runtime_provider: 'personal.codex' },
], summaries: { s1: { title: '同名工作', pinned: true, updated_at: '1796198401', created_at: '1' }, s2: { title: '同名工作', updated_at: '1796198400', created_at: '1' }, archived: { archived: true, updated_at: '1', created_at: '1' } } };
const rows = projectWork({ conversations, missions: [mission], activities: [
  ...[1, 2, 3].map(index => activity(`attempt-${index}`)),
  activity('separate'), activity('separate-child', { parent_run_id: 'separate' }),
  activity('unknown-parent', { mission_id: 'not-readable' }),
  activity('separate-copy', { workflow_run_id: 'separate', updated_at: '1796198399' }),
] });
assert.equal(rows.length, 5, 'three attempts and child runs fold under their explicit root; same titles remain distinct');
assert.equal(rows.filter(item => item.kind === 'mission').length, 1);
assert.equal(rows.filter(item => item.kind === 'conversation').length, 2);
assert.equal(rows.filter(item => item.kind === 'run').length, 2);
assert.equal(rows[0].id, 'conversation:s1', 'numeric seconds and ISO timestamps share a sort scale');
assert.equal(rows.find(item => item.id === 'run:separate')?.updatedAt, '1796198400', 'duplicate source references prefer the newest source record');
assert.equal(rows.find(item => item.id === 'conversation:s1')?.pinned, true);
assert.deepEqual(rows.find(item => item.id === 'mission:m1')?.target, { page: 'tasks', missionId: 'm1' });
assert.equal(rows.find(item => item.id === 'mission:m1')?.rawStatus, 'running');
assert.deepEqual(rows.find(item => item.id === 'run:separate')?.target, { page: 'workflows', runId: 'separate' });
const conversation = rows.find(item => item.id === 'conversation:s1')!;
assert.equal(typeof conversation.target === 'object' && conversation.target.sessionId, 's1');
assert.equal(conversation.lifecycle, 'unknown', 'metadata without runtime status does not fabricate an execution state');
assert.equal(conversation.needsUser, false);
assert.equal(workLifecycle('waiting'), 'waiting');
assert.equal(workLifecycle('queued'), 'queued');
assert.equal(workLifecycle('awaiting_confirmation'), 'ready');
assert.equal(workLifecycle('future_state'), 'unknown');
assert.equal(workTimestamp('2026-12-02T08:00:00Z'), workTimestamp('1796198400'));
assert.equal(workTimestamp('unix-ms:1796198400000'), workTimestamp('1796198400'));
for (const [status, expected] of [['running', 'unknown'], ['awaiting_verification', 'waiting'], ['ready', 'ready'], ['failed', 'unknown']] as const) {
  const active = { ...mission, status: 'active', tasks: [{ status }] } as MissionView;
  assert.equal(projectWork({ conversations: null, missions: [active], activities: [] })[0].lifecycle, expected, `active root / ${status}`);
}
const occupied = { ...mission, status: 'active', tasks: [{ status: 'running', spec: { id: 'task-1' }, attempt_run_id: 'current-attempt' }] } as MissionView;
const owned = activity('current-attempt', { mission_id: mission.mission_id, mission_task_id: 'task-1' });
assert.equal(projectWork({ conversations: null, missions: [occupied], activities: [owned] })[0].lifecycle, 'running');
assert.equal(projectWork({ conversations: null, missions: [occupied], activities: [{ ...owned, mission_task_id: 'other' }] })[0].lifecycle, 'unknown');
assert.equal(projectWork({ conversations: null, missions: [occupied], activities: [{ ...owned, workflow_run_id: 'old-attempt' }] }).find(row => row.kind === 'mission')?.lifecycle, 'unknown');
assert.equal(projectWork({ conversations: null, missions: [occupied], activities: [{ ...owned, status: 'waiting' }] })[0].lifecycle, 'waiting');
assert.equal(projectWork({ conversations: null, missions: [], activities: [activity('queued', { status: 'pending' })] })[0].lifecycle, 'queued');
assert.equal(projectWork({ conversations: null, missions: [], activities: [activity('failed', { status: 'failed' })] })[0].statusLabel, '失败');
console.log('Work catalog: root identity, explicit hierarchy, source routes, timestamp ordering, metadata boundaries and six lifecycle states passed.');

const dashboard = { enabled: true, sourceKey: 'workbench-A:agent-1', items: [{ id: 'separate', task_type: 'agent_run', status: 'waiting', progress: 10, detail: '来源执行记录', created_at: '2026-12-02T08:00:00Z', updated_at: '2026-12-02T08:01:00Z' } as AgentTaskHistoryItem] };
const withDashboard = projectWork({ conversations: null, missions: [], activities: [activity('separate')], dashboard });
assert.equal(withDashboard.length, 2, 'local and Dashboard IDs never merge');
const remote = withDashboard.find(item => item.kind === 'dashboard-task')!;
assert.equal(remote.source.id, 'separate');
assert.equal(remote.source.ownerId, dashboard.sourceKey);
assert.equal(remote.source.version, dashboard.items[0].updated_at);
assert.equal(remote.needsUser, false, 'a waiting Dashboard status is not a native input request');
assert.equal(remote.workspace, '', 'missing project/directory facts stay missing');
assert.deepEqual(remote.target, { page: 'tasks', activityId: 'separate', activitySource: 'dashboard', taskView: 'independent' });
assert.equal(projectWork({ conversations: null, missions: [], activities: [], dashboard: { ...dashboard, enabled: false } }).length, 0);
assert.notEqual(remote.id, projectWork({ conversations: null, missions: [], activities: [], dashboard: { ...dashboard, sourceKey: 'workbench-B:agent-1' } })[0].id);
console.log('Dashboard work projection: namespaced identity, original detail target, source version, unknown ownership and no invented action passed.');
