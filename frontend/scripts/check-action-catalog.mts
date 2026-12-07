import assert from 'node:assert/strict';
import { buildActionCatalog } from '../src/work/actionCatalog.ts';
import type { ApprovalItem, WorkflowCenterSnapshot } from '../src/services/agentApi.ts';
import type { MissionTodo } from '../src/pages/taskCenterModel.ts';
type Run = WorkflowCenterSnapshot['runs'][number];
const approval: ApprovalItem = { id: 'a1', title: '执行命令', request_type: 'command', description: '核对命令', created_at: '100' };
const mission: MissionTodo = { id: 'mission:m1:confirmation:revision-2', missionId: 'm1', kind: 'confirmation', title: '任务', action: '确认计划', cursor: 4 };
const run = (id: string, patch: Record<string, unknown> = {}): Run => ({ workflow_id: 'w1', workflow_name: '检查', waiting_kind: 'feedback', waiting_reason: '提供反馈',
  run: { run_id: id, current_step_id: 's1', status: 'waiting', updated_at: '123' },
  interaction_request: { schema_version: 'interaction_request.v1', id: 'request-1', run_id: id, step_id: 's1', kind: 'feedback', title: '补充反馈', description: '源请求', required_action: 'submit_feedback', status: 'pending', source_event_id: 'e7' }, ...patch } as Run);
const active = run('r1');
const catalog = buildActionCatalog({ approvals: [approval, approval], missionTodos: [mission, mission], workflowRuns: [active, active, run('r2')] });
assert.equal(catalog.total, 4, 'duplicates of the same source request collapse; the same request ID in another run remains distinct');
assert.equal(catalog.approvals.length, 1);
assert.equal(catalog.missionTodos.length, 1);
assert.equal(catalog.workflowRuns.length, 2);
assert.equal(catalog.items.find(item => item.kind === 'mission')?.source.version, '4');
const workflow = catalog.items.find(item => item.workflow?.run.run_id === 'r1')!;
assert.equal(workflow.source.id, 'request-1'); assert.equal(workflow.source.ownerId, 'r1'); assert.equal(workflow.source.version, 'e7');
assert.deepEqual(workflow.supportedActions, ['open'], 'a source navigation does not fabricate an inline approval handler');
assert.deepEqual(workflow.target, { page: 'workflows', runId: 'r1' });
for (const patch of [
  { status: 'resolved' }, { status: 'expired' }, { status: 'future' }, { run_id: 'another' }, { step_id: 'another' }, { id: '' }, { kind: 'external_wait' },
]) {
  const item = run('r1'); item.interaction_request = { ...item.interaction_request!, ...patch };
  assert.equal(buildActionCatalog({ approvals: [], missionTodos: [], workflowRuns: [item] }).total, 0, JSON.stringify(patch));
}
const legacy = run('legacy', { interaction_request: null });
assert.equal(buildActionCatalog({ approvals: [], missionTodos: [], workflowRuns: [legacy] }).total, 1);
legacy.waiting_kind = 'external_wait';
assert.equal(buildActionCatalog({ approvals: [], missionTodos: [], workflowRuns: [legacy] }).total, 0);
const unavailable = buildActionCatalog({ approvals: [approval], missionTodos: [], workflowRuns: [], issues: ['来源不可用', '来源不可用'] });
assert.equal(unavailable.complete, false); assert.equal(unavailable.total, 1); assert.deepEqual(unavailable.issues, ['来源不可用']);
assert.equal(buildActionCatalog({ approvals: [], missionTodos: [], workflowRuns: [], partial: true }).complete, false);
const im = { identity: 'stable-im', request_id: 'message-source', provider: 'com.himind.dingtalk-inbox',
  kind: 'direct' as const, received_at: 100, unread: true, conversation_key: 'conversation',
  preview: null, pending: true, reply: true, work_item: false };
const imCatalog = (messages = [im]) => buildActionCatalog({
  approvals: [approval], missionTodos: [mission], workflowRuns: [active], imOutcomes: messages,
});
assert.equal(imCatalog([im, { ...im, unread: false }]).total, 5);
assert.deepEqual(imCatalog().imActions.map(item => item.im?.destination), ['pending', 'reply']);
assert.ok(imCatalog().imActions.every(item => item.reason === ''), 'private message remains redacted');
assert.equal(imCatalog([{ ...im, unread: false }]).total, 5, 'read receipt does not settle business actions');
assert.equal(imCatalog([{ ...im, pending: false, reply: false, work_item: true }]).total, 3);
console.log('Action catalog: scoped request identity, deduplication, original version, seven invalid/stale requests, legacy source compatibility and partial coverage passed.');
