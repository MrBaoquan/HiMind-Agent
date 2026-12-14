import assert from 'node:assert/strict';
import test from 'node:test';
import { overviewGit, overviewPlan, overviewResults } from '../src/pages/overviewResults.ts';

const edit = (sequence, path, turn_id = 'turn', provider_session_id = 'segment') => ({
  kind: 'change', row: { sequence, session_id: 'session', event: { turn_id, provider_session_id } },
  review: { kind: 'file_edit', path, truncated: false },
});

test('empty history', () => assert.equal(overviewResults([]).count, 0));
test('merge paths across reviews, preserve targets and truncation', () => {
  const patch = edit(2, 'a');
  patch.review = {kind: 'native_patch', changes: [{path:'a'}, {path:'b'}, {path:'a'}], truncated: true};
  const result = overviewResults([patch, edit(5, 'a'), edit(3, 'c')]);
  assert.equal(result.count, 3);
  assert.deepEqual(result.reviews.map(r => r.sequence), [5, 3, 2]);
  assert.equal(result.truncated, true);
});
test('exclude other turns and native segments', () => {
  assert.equal(overviewResults([edit(8,'a'), edit(3,'b','old'), edit(4,'c','turn','other')]).count, 1);
});
test('do not infer a shared turn from empty IDs', () => {
  assert.equal(overviewResults([edit(1,'a',''), edit(2,'b','')]).count, 1);
});
test('keep newest artifact independently of changes', () => {
  const artifact = sequence => ({ kind:'artifact', row:{sequence}, artifact:{name:`result-${sequence}`} });
  const result = overviewResults([artifact(6), edit(8,'a'), artifact(2)]);
  assert.equal(result.artifact.artifact.name, 'result-6');
  assert.equal(result.count, 1);
});

const frame = (event_type, statuses = [], turn_id = 'turn') => ({session_id:'s',event:{
  event_type, turn_id, runtime_provider:'personal.codex', provider_session_id:'p',
  payload:{plan:statuses.map(status => ({status,step:'检查'}))},
}});
const plan = frame('plan.updated',['completed','inProgress','pending']);
test('latest plan revision survives tool events', () => {
  const result = overviewPlan([frame('plan.updated',['pending']),plan,frame('tool.started')]);
  assert.equal(result.done,1);
  assert.equal(result.steps.length,3);
  assert.equal(result.ended,false);
});
test('terminal event does not complete unfinished steps', () => {
  const result = overviewPlan([plan,frame('turn.canceled')]);
  assert.equal(result.ended,true);
  assert.equal(result.done,1);
});
test('reject stale, cleared, malformed and prose plans', () => {
  for (const row of [frame('turn.started',[],'new'),frame('plan.updated'),frame('plan.updated',['wrong'])])
    assert.equal(overviewPlan([plan,row]),undefined);
  assert.equal(overviewPlan([frame('message.assistant',['completed'])]),undefined);
});
test('Git files are unique and counts respect incomplete snapshots', () => {
  const value = {repository:true, entries:[{path:'a'},{path:'a'},{path:'b'}],lines:{added:15,deleted:4}};
  assert.equal(overviewGit(value),'2 个文件 · +15 −4');
  assert.equal(overviewGit({...value,truncated:true}),'2+ 个文件');
  assert.equal(overviewGit({...value,lines:undefined}),'2 个文件');
  assert.equal(overviewGit({...value,entries:[]}),'无文件变更');
  assert.equal(overviewGit({...value,repository:false}),'非 Git 仓库');
});
