import assert from 'node:assert/strict';
import { mergeWorkConversationPage, readWorkConversationPage, workCatalogError, type WorkConversationPage } from '../src/work/catalogPagination.ts';
import { projectWorkItems, projectWorkScopeKey } from '../src/work/projectSnapshot.ts';
import type { AgentActivityItem, MissionView, WorkspaceRegistrySnapshot } from '../src/services/agentApi.ts';

const page = (ids: string[], extra: Partial<WorkConversationPage> = {}): WorkConversationPage => ({
  schema_version: 'work.conversations.v1', snapshot_id: 'source-snapshot', observed_at: '1', omitted: 0,
  sessions: ids.map(id => ({ session_id: id, runtime_provider: 'personal.codex', provider_session_id: id, project_id: 'p', workspace_ref: 'C:/p' })),
  summaries: Object.fromEntries(ids.map(id => [id, { title: id, updated_at: '1', created_at: '1' }])), total: ids.length, ...extra,
});
const calls: unknown[] = [];
const scope = { project_id: 'p', include_children: true, limit: 100 };
const read = async (input: typeof scope & { cursor?: string }) => {
  calls.push(input);
  return input.cursor ? page(['c'], { total: 4, omitted: 1 }) : page(['a', 'b'], { total: 4, next_cursor: 'second' });
};
const first = readWorkConversationPage(read, scope);
assert.equal(readWorkConversationPage(read, { ...scope }), first);
const initial = await first;
assert.deepEqual(calls, [scope], 'the first page renders independently');
const next = await readWorkConversationPage(read, { ...scope, cursor: 'second' });
const all = mergeWorkConversationPage(initial, next);
assert.equal(all.sessions.length, 3); assert.equal(all.omitted, 1);
assert.deepEqual(calls, [scope, { ...scope, cursor: 'second' }]);
assert.throws(() => mergeWorkConversationPage(page(['a']), page(['a'])), /OVERLAP/);
assert.throws(() => mergeWorkConversationPage(page(['a']), page(['b'], { snapshot_id: 'other' })), /SNAPSHOT_CHANGED/);
assert.throws(() => mergeWorkConversationPage(page(['a']), page(['b'], { total: 2 })), /SNAPSHOT_CHANGED/);
assert.throws(() => mergeWorkConversationPage(page(['a'], { total: 3 }), page(['b'], { total: 3 })), /INCOMPLETE/);
await assert.rejects(readWorkConversationPage(async () => page([], { total: 1 }), {}), /INCOMPLETE/);
await assert.rejects(readWorkConversationPage(async () => page(['a'], { total: 4, next_cursor: 'same' }), { cursor: 'same' }), /CURSOR_REPEATED/);
let retryCount = 0;
const retryReader = async () => {
  if (++retryCount === 1) throw new Error('temporary failure');
  return page(['retry']);
};
await assert.rejects(readWorkConversationPage(retryReader, scope), /temporary failure/);
assert.equal((await readWorkConversationPage(retryReader, scope)).total, 1);
assert.match(workCatalogError('WORK_CATALOG_SNAPSHOT_EXPIRED'), /快照已失效/);

const registry = { projects: [{ id: 'p', name: '父项目' }, { id: 'child', name: '子项目', parent_id: 'p' }, { id: 'other', name: '其他' }], workspaces: [
  { project_id: 'p', path: 'C:/p' }, { project_id: 'child', path: 'C:/child' }, { project_id: 'other', path: 'C:/other' },
], tree: [] } as unknown as WorkspaceRegistrySnapshot;
const mission = { mission_id: 'm', title: '任务', status: 'active', objective: '', workspace: { root: 'C:/p' }, tasks: [{ status: 'running', attempt_run_id: 'attempt' }], updated_at: '2' } as MissionView;
const run = (id: string, workspace: string, extra = {}): AgentActivityItem => ({ id, workflow_run_id: id, source: 'workflow', title: id, status: 'failed', progress: null, created_at: '1', updated_at: '3', workspace_root: workspace, ...extra });
const conversations = page(['a', 'b']); conversations.sessions[1].project_id = 'child'; conversations.sessions[1].workspace_ref = 'C:/child';
const input = { projectId: 'p', includeChildren: false, scope: new Set(['p', 'child']), registry, conversations, missions: [mission], activities: [run('attempt', 'C:/p'), run('root', 'C:/child'), run('retry', 'C:/child', { parent_run_id: 'root' }), run('unrelated', 'C:/other')] };
assert.deepEqual(projectWorkItems(input).map(item => item.id), ['mission:m', 'conversation:a']);
const childScope = projectWorkItems({ ...input, includeChildren: true });
assert.equal(childScope.length, 4); assert.equal(childScope[0].id, 'run:root'); assert.equal(childScope[0].statusLabel, '失败');
assert.equal(childScope.find(item => item.id === 'conversation:b')?.projectId, 'child');
assert.equal(typeof childScope.find(item => item.id === 'conversation:b')?.target === 'object', true);
assert.equal(projectWorkScopeKey('p', true, new Set(['child', 'p'])), projectWorkScopeKey('p', true, new Set(['p', 'child'])));
assert.notEqual(projectWorkScopeKey('p', false, input.scope), projectWorkScopeKey('p', true, input.scope));
console.log('Work pagination: frozen-page identity, scope propagation, omission accounting, overlap/change/repeat/incomplete rejection, shared requests and retry, shared roots, child ownership and stable ordering passed.');
