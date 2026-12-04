import assert from 'node:assert/strict';
import { readManagedConversationUiState, writeManagedConversationUiState } from '../src/pages/managedConversationUiState.ts';
import { conversationDraftKey, seedWorkItemDraft, workItemDraftScope } from '../src/pages/workItemConversation.ts';

const data = new Map<string, string>();
const storage = { getItem: (key: string) => data.get(key) ?? null, setItem: (key: string, value: string) => { data.set(key, value); } };
const request = {
  scope: 'work-item:wi-feedback-fixture',
  request_id: 'work-item:wi-feedback-fixture:0',
  project_id: 'fixture-project',
  project_name: 'Fixture',
  path: 'F:/test/workspace',
  draft: 'Review the feedback before sending.',
};
const state = () => readManagedConversationUiState(request.project_id, storage);
const ordinary = conversationDraftKey(request.path);
writeManagedConversationUiState(request.project_id, { ...state(), firstDrafts: { [ordinary]: 'Ordinary draft' } }, storage);
seedWorkItemDraft(request, storage);
assert.equal(state().firstDrafts?.[request.scope], request.draft);
assert.equal(state().firstDrafts?.[ordinary], 'Ordinary draft');
assert.equal(conversationDraftKey(request.path, request.request_id), request.scope);

for (const edit of ['User edit', '']) {
  writeManagedConversationUiState(request.project_id, { ...state(), firstDrafts: { ...state().firstDrafts, [request.scope]: edit } }, storage);
  seedWorkItemDraft({ ...request, request_id: 'work-item:wi-feedback-fixture:1' }, storage);
  assert.equal(state().firstDrafts?.[request.scope], edit);
}
assert.throws(() => seedWorkItemDraft({ ...request, scope: 'unrelated-work-item' }, storage));
assert.equal(workItemDraftScope('ordinary-request'), undefined);
const before = [...data];
seedWorkItemDraft({ ...request, session_id: 'existing-session' }, storage);
assert.deepEqual([...data], before);
console.log('work item conversation draft isolation, edit retention, retry and existing session passed');
