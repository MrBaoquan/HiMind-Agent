import assert from 'node:assert/strict';
import { advanceNavigation, navigationIdentity, navigationLocation, navigationMode, popNavigation, returnToNavigation, type NavigationFrame } from '../src/navigationHistory.ts';
import { workflowLibraryContext } from '../src/work/viewContext.ts';

const project: NavigationFrame = { target: { page: 'workspaces', projectId: 'child-project' }, label: '项目工作记录', focus: { workId: 'mission:m1' } };
const mission: NavigationFrame = { target: { page: 'tasks', missionId: 'm1' }, label: '协作任务' };
const run: NavigationFrame = { target: { page: 'workflows', runId: 'run-1' }, label: '运行记录' };
let stack = advanceNavigation([], project, mission.target);
stack = advanceNavigation(stack, mission, run.target);
stack = advanceNavigation(stack, run, { page: 'workflows', runId: 'run-1', artifactId: 'artifact-1' });
assert.deepEqual(stack.map(frame => frame.target.page), ['workspaces', 'tasks', 'workflows']);
for (const expected of [run, mission, project]) {
  const previous = popNavigation(stack); assert.deepEqual(previous.frame, expected); stack = previous.stack;
}
assert.deepEqual(popNavigation(stack), { frame: null, stack: [] });
const route = [project, mission, run];
assert.deepEqual(returnToNavigation(route, 'workspaces'), { frame: project, stack: [] });
assert.deepEqual(returnToNavigation([project, mission, { ...project, target: { page: 'workspaces', projectId: 'other' } }, run], 'workspaces').frame?.target, { page: 'workspaces', projectId: 'other' });
assert.equal(returnToNavigation(route, 'schedules').stack, route, 'missing shortcut leaves the stack untouched');
assert.equal(returnToNavigation([project, { label: '项目', target: { page: 'workspaces', projectId: 'overview-project' } }, run], 'workspaces', frame => frame.label === '项目工作记录').frame, project);
assert.equal(workflowLibraryContext().view, 'library'); assert.notEqual(workflowLibraryContext(), workflowLibraryContext(), 'new workflow selection gets an isolated display context');
assert.deepEqual(advanceNavigation(route, run, 'work'), [], 'primary navigation starts a root view');
assert.equal(advanceNavigation(route, run, run.target), route, 'reopening one object never adds a duplicate frame');
assert.equal(navigationIdentity({ page: 'workflows', runId: 'run-1', workflowId: 'definition' }), navigationIdentity(run.target));
assert.equal(navigationIdentity({ page: 'tasks', activityId: 'local-1', activitySource: 'local' }), navigationIdentity({ page: 'tasks', activityId: 'local-1' }));
assert.equal(advanceNavigation(route, run, project.target, 'replace'), route, 'back applies a location without pushing another frame');
assert.equal(navigationMode({ page: 'inbox', navigation: 'push' }), 'push');
assert.equal(navigationMode({ page: 'workflows', runId: 'r', navigation: 'root' }), 'root');
assert.deepEqual(navigationLocation({ page: 'tasks', missionId: 'm', navigation: 'push', activityId: undefined }), { page: 'tasks', missionId: 'm' });
assert.equal(navigationIdentity({ page: 'builtin-ai', conversationAction: { requestId: 'q', turnId: 't' } }), navigationIdentity({ conversationAction: { turnId: 't', requestId: 'q' }, page: 'builtin-ai', navigation: 'push' }));
let bounded: NavigationFrame[] = [];
for (let index = 0; index < 32; index++) bounded = advanceNavigation(bounded, { label: '来源', target: { page: 'tasks', missionId: String(index) } }, { page: 'tasks', missionId: String(index + 1) });
assert.equal(bounded.length, 24); assert.equal(bounded[0].target.missionId, '8');
assert.equal(route.length, 3, 'history operations do not mutate existing frames');
console.log('Navigation history: exact project/mission/run/artifact chain, source focus identity, nearest project shortcut, root/replace/repeat semantics, explicit global entry, canonical identity and bounded history passed.');
