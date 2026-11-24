import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { fileURLToPath } from 'node:url';
import { helpTemplateArguments, stageHelpDraft } from '../src/pages/helpDraft.ts';
import { readManagedConversationUiState, writeManagedConversationUiState } from '../src/pages/managedConversationUiState.ts';
import type { ManagedStatus, ManagedSession } from '../src/services/managedSessions.ts';

let count = 0;
const target = { session_id: 'test-target', project_id: 'project-a', runtime_provider: 'personal.codex', provider_session_id: 'native-test' } as ManagedSession;
const live = { session: target, turn_state: { active_turn: null }, pending_input: [] } as unknown as ManagedStatus;
function storage() {
  const map = new Map<string, string>();
  return { getItem: (key: string) => map.get(key) ?? null, setItem: (key: string, value: string) => { map.set(key, value); } };
}
function check(name: string, run: () => void) { run(); count += 1; console.log('PASS', name); }
check('omit empty optional parameters and retain required values', () => {
  assert.deepEqual(helpTemplateArguments({ date: '', optionalDate: '', scope: '项目', spaces: ' ' }, ['date']),
    { date: '', scope: '项目', spaces: ' ' });
  assert.deepEqual(helpTemplateArguments({ optionalDate: '2026-11-24' }), { optionalDate: '2026-11-24' });
});
check('stage into an empty draft and retain other state', () => {
  const saved = storage();
  writeManagedConversationUiState('project-a', { selectedSessionId: 'other', drafts: { other: 'existing' }, reading: { other: { top: 80, follow: false } }, defaultProvider: 'personal.codex' }, saved);
  stageHelpDraft('project-a', target, live, 'new request', saved);
  const result = readManagedConversationUiState('project-a', saved);
  assert.equal(result.selectedSessionId, target.session_id);
  assert.equal(result.drafts[target.session_id], 'new request');
  assert.equal(result.drafts.other, 'existing');
  assert.equal(result.reading.other.top, 80);
  assert.equal(result.defaultProvider, 'personal.codex');
});
check('never overwrite an existing draft', () => {
  const saved = storage();
  writeManagedConversationUiState('project-a', { selectedSessionId: null, drafts: { [target.session_id]: 'keep' }, reading: {} }, saved);
  assert.throws(() => stageHelpDraft('project-a', target, live, 'replace', saved), /已有草稿/);
  assert.equal(readManagedConversationUiState('project-a', saved).drafts[target.session_id], 'keep');
});
for (const [name, status] of [
  ['active turn', { ...live, turn_state: { active_turn: { turn_id: 'running' } } }],
  ['missing live state', { ...live, turn_state: undefined }],
  ['pending question', { ...live, pending_input: ['question'] }],
  ['changed project', { ...live, session: { ...target, project_id: 'project-b' } }],
  ['changed provider', { ...live, session: { ...target, runtime_provider: 'personal.claude' } }],
  ['changed identity', { ...live, session: { ...target, session_id: 'other' } }],
] as const) check('reject ' + name, () => {
  const saved = storage();
  assert.throws(() => stageHelpDraft('project-a', target, status as unknown as ManagedStatus, 'request', saved));
  assert.equal(saved.getItem('workspace-conversation-ui.v1:project-a'), null);
});
check('reject unresolved delivery for target', () => {
  const saved = storage();
  saved.setItem('workspace-conversation-pending.v1:project-a', JSON.stringify({ operation: 'send', session_id: target.session_id }));
  assert.throws(() => stageHelpDraft('project-a', target, live, 'request', saved), /待核对/);
});
check('allow unrelated pending delivery', () => {
  const saved = storage();
  saved.setItem('workspace-conversation-pending.v1:project-a', JSON.stringify({ operation: 'send', session_id: 'other' }));
  stageHelpDraft('project-a', target, live, 'request', saved);
  assert.equal(readManagedConversationUiState('project-a', saved).drafts[target.session_id], 'request');
});
check('retain corrupt draft state for recovery', () => {
  const saved = storage();
  saved.setItem('workspace-conversation-ui.v1:project-a', 'broken');
  assert.throws(() => stageHelpDraft('project-a', target, live, 'request', saved), /无法读取/);
  assert.equal(saved.getItem('workspace-conversation-ui.v1:project-a'), 'broken');
});
check('reject oversized or empty templates', () => {
  for (const text of [' ', 'a'.repeat(32_001)]) {
    assert.throws(() => stageHelpDraft('project-a', target, live, text, storage()));
  }
});
check('retain malformed draft maps without normalization', () => {
  for (const drafts of [[], { other: 42 }, { other: 'x'.repeat(32_001) }]) {
    const saved = storage();
    const raw = JSON.stringify({ version: 1, drafts, reading: {} });
    saved.setItem('workspace-conversation-ui.v1:project-a', raw);
    assert.throws(() => stageHelpDraft('project-a', target, live, 'request', saved), /无法读取/);
    assert.equal(saved.getItem('workspace-conversation-ui.v1:project-a'), raw);
  }
});
check('help IPC operations are restricted and use the gateway', () => {
  const source = readFileSync(fileURLToPath(new URL('../../src/help.rs', import.meta.url)), 'utf8');
  assert.match(source, /"search"\s*\|\s*"get"\s*\|\s*"render"/);
  assert.match(source, /gateway\s*\.invoke\(/);
  const service = readFileSync(fileURLToPath(new URL('../src/services/help.ts', import.meta.url)), 'utf8');
  assert.match(service, /'help_request'/);
});
console.log('Help center:', count, 'checks passed');
