import assert from 'node:assert/strict';
import { boundedManagedEvents, managedConversation, managedError, mergeManagedEvents, pairManagedActivities } from '../src/pages/managedConversationModel.ts';
import { readManagedFileReview } from '../src/pages/managedToolReview.ts';
import { readManagedConversationUiState, updateManagedConversationUiState } from '../src/pages/managedConversationUiState.ts';
import type { ManagedEvent } from '../src/services/managedSessions.ts';
import { managedLocalFilePath, managedLocalResult, managedLocalResultPath } from '../src/pages/managedLocalResults.ts';
import { acceptedManagedSubmission, failedManagedSubmission, recoveredManagedMessage, retryDraft } from '../src/pages/managedConversationRetry.ts';
import { formatReviewMessage, parseWebComments } from '../src/pages/conversationReviewComments.ts';
const previewComments = parseWebComments([
  { id: 'local-one', url: 'http://127.0.0.1:40844/?__himind_preview_refresh=17',
    text: 'Inspect http://localhost:40844/debug?token=private',
    preview: 'MyriadBox · HimindPreviewSession · 34554ee358' },
  { id: 'local-two', url: 'http://127.0.0.1:40167/old-refresh?token=legacy',
    text: 'Legacy browser draft for http://127.0.0.1:40167/old-refresh?token=legacy' },
  { id: 'remote-one', url: 'https://docs.example.org/guide', text: 'Review the public docs URL' },
]);
assert.ok(previewComments);
const previewMessage = formatReviewMessage('Please review the rendered exhibit.', [], previewComments);
for (const privateValue of ['127.0.0.1', 'localhost', ':40844', ':40167', '__himind_preview_refresh', 'token=private']) {
  assert.equal(previewMessage.includes(privateValue), false, `managed preview data leaked into the model message: ${privateValue}`);
}
assert.match(previewMessage, /MyriadBox · HimindPreviewSession · 34554ee358/);
assert.match(previewMessage, /https:\/\/docs\.example\.org\/guide/);
console.log('managed conversation: preview source is retained and local preview addresses are removed from model messages');
for (const [code, message] of [
  ['DEEPSEEK_HARNESS_EXECUTION_ACCESS_INVALID', 'Harness 会话权限记录无效，请刷新核对；已有会话不会自动提权。'],
  ['DEEPSEEK_HARNESS_EXECUTION_ACCESS_UNAVAILABLE', 'Harness 不支持所选权限，请核对权限模式后新建对话。'],
  ['DEEPSEEK_HARNESS_WORKSPACE_WRITE_BUSY', '有其他任务正在修改此工作区，消息未发送。请稍后再试。'],
  ['CODEX_WORKSPACE_WRITE_BUSY', '有其他任务正在修改此工作区，消息未发送。请稍后再试。'],
  ['OPENCODE_PROFILE_UNAVAILABLE', '所选 OpenCode 配置不可用，请到「设置 → 执行器」核对。'],
  ['SESSION_EXECUTOR_INSTANCE_INVALID', '执行器配置标识无效，请刷新配置后重新选择。'],
  ['SESSION_EXECUTOR_INSTANCE_UNSUPPORTED', '此执行器暂不支持所选配置实例，请重新选择。'],
  ['SESSION_EXECUTOR_INSTANCE_IMMUTABLE', '已有对话的执行器实例不能切换，请按所需配置新建对话。'],
  ['SESSION_EXECUTOR_BINDING_CONFLICT', '执行器配置或程序已变化，请核对原配置后重连，或新建对话。'],
  ['OPENCODE_WORKSPACE_SANDBOX_UNAVAILABLE', 'OpenCode 未提供工作区写入沙箱，请新建只读或完全访问会话。'],
  ['OPENCODE_EXECUTION_ACCESS_INVALID', 'OpenCode 会话权限记录无效，请刷新核对；已有会话不会自动提权。'],
  ['OPENCODE_NATIVE_MODE_UNCONFIRMED', '无法确认 OpenCode 原生执行模式，请在原客户端核对会话后重新连接。'],
  ['SESSION_EXECUTION_ACCESS_IMMUTABLE', '已有对话不能切换工具权限，请按所需权限新建对话。'],
]) assert.deepEqual(managedError(new Error(code)), { message, detail: code });
console.log('managed conversation: Harness access refusals preserve precise reasons');
const event = (sequence: number, event_type: string, turn_id: string): ManagedEvent => ({ session_id: 'managed:fixture', sequence, observed_at: '1', event: { provider_event_id: `event-${sequence}`, event_type, turn_id, payload: {} } });
const first = [event(1, 'turn.started', 'one'), event(2, 'message.user', 'one')];
const merged = mergeManagedEvents(first, [first[1], event(4, 'turn.completed', 'one'), event(3, 'turn.started', 'two')]);
assert.deepEqual(merged.map(item => item.sequence), [1, 2, 3, 4]);
assert.equal(managedConversation(merged).activeTurn, 'two');
assert.equal(managedConversation(merged).messages.length, 1);
assert.equal(managedConversation([...merged, event(5, 'turn.canceled', 'two')]).outcome, 'turn.canceled');
assert.throws(() => mergeManagedEvents(first, [{ ...first[0], session_id: 'managed:foreign' }]), /SEQUENCE_CONFLICT/);
const data = new Map<string, string>();
const storage = { getItem: (key: string) => data.get(key) ?? null, setItem: (key: string, value: string) => { data.set(key, value); } };
let state = updateManagedConversationUiState('project-a', current => ({
  ...current,
  selectedSessionId: 'managed:a',
  drafts: { ...current.drafts, 'managed:a': '未发送草稿' },
  reading: { ...current.reading, 'managed:a': { top: 420, follow: false } },
}), storage);
assert.equal(state.selectedSessionId, 'managed:a');
assert.deepEqual(readManagedConversationUiState('project-a', storage), state);
assert.equal(readManagedConversationUiState('project-b', storage).selectedSessionId, null);
state = updateManagedConversationUiState('project-a', current => ({
  ...current,
  selectedSessionId: 'managed:b',
  drafts: { ...current.drafts, 'managed:b': '另一段草稿' },
}), storage);
assert.equal(state.drafts['managed:a'], '未发送草稿');
assert.equal(state.drafts['managed:b'], '另一段草稿');
assert.equal(state.reading['managed:a']?.top, 420);
data.set('workspace-conversation-ui.v1:corrupt', '{');
assert.deepEqual(readManagedConversationUiState('corrupt', storage), { selectedSessionId: null, drafts: {}, reading: {} });
data.set('workspace-conversation-ui.v1:future', JSON.stringify({ version: 2, selectedSessionId: 'managed:future' }));
assert.deepEqual(readManagedConversationUiState('future', storage), { selectedSessionId: null, drafts: {}, reading: {} });
console.log('managed conversation: event projection plus project-scoped selection, drafts and reading state passed');
const long=Array.from({length:1200},(_,index)=>event(index+1,'message.assistant','long'));
assert.equal(boundedManagedEvents([],long,'newer').length,200);
assert.equal(boundedManagedEvents([],long,'newer')[0].sequence,1001);
assert.equal(boundedManagedEvents(long.slice(-200),long.slice(900,1000),'older')[199].sequence,1100);
const anchored=updateManagedConversationUiState('anchored',current=>({...current,defaultProvider:'personal.codex',reading:{long:{top:1500,follow:false,anchor:1002,offset:-30}}}),storage);
assert.deepEqual(readManagedConversationUiState('anchored',storage),anchored);
const instancePreference=updateManagedConversationUiState('instance',current=>({...current,defaultOpenCodeInstance:'acp.custom-a'}),storage);
assert.deepEqual(readManagedConversationUiState('instance',storage),instancePreference);
for(const invalid of ['', 'acp.', 'acp.a/b', ' acp.a', 'acp.a ', 'acp.a\n', 'acp.'+'a'.repeat(65)]) {
  storage.setItem('workspace-conversation-ui.v1:invalid-instance', JSON.stringify({version:1,defaultOpenCodeInstance:invalid,drafts:{},reading:{}}));
  assert.equal(readManagedConversationUiState('invalid-instance',storage).defaultOpenCodeInstance,undefined);
}
console.log('managed conversation: bounded history windows, anchor and creation-default roundtrip passed');
const hash = 'a'.repeat(64);
const review = { version: 1, kind: 'file_change', origin: 'host_file_tool', path: 'src/合成.py',
  before_sha256: hash, after_sha256: hash, unified_diff: '', truncated: false, removed_lines: 0, added_lines: 0,
  check: { kind: 'file_readback', outcome: 'succeeded', sha256: hash } };
assert.deepEqual(readManagedFileReview(review), review);
for (const invalid of [null, {}, { ...review, version: 2 }, { ...review, origin: 'model_claim' },
  { ...review, unified_diff: 'x'.repeat(8193) }, { ...review, path: 'bad\npath' },
  { ...review, check: { ...review.check, sha256: 'b'.repeat(64) } }, { ...review, added_lines: -1 }]) {
  assert.equal(readManagedFileReview(invalid), null);
}
const tool = (sequence: number, kind: string, turn: string, session = 'managed:fixture') => {
  const row = event(sequence, kind, turn);
  row.session_id = session; row.event.payload = { activity_id: 'same-tool-id' };
  return row;
};
const paired = pairManagedActivities([
  tool(1, 'tool.started', 'one'),
  tool(2, 'tool.completed', 'other-turn'),
  tool(3, 'tool.completed', 'one', 'managed:foreign'),
  tool(4, 'tool.completed', 'one'),
]);
assert.equal(paired.pairs.get(1)?.sequence, 4);
assert.deepEqual([...paired.consumed], [4]);
console.log('managed conversation: bounded host evidence validation and session/turn-specific tool result pairing passed');
const nativeReview = { version: 1, kind: 'file_edit', origin: 'native_tool_result', path: 'src/合成.py',
  fragments: [{ old_text: 'before', new_text: 'after' }], truncated: false };
assert.deepEqual(readManagedFileReview(nativeReview), nativeReview);
for (const invalid of [{ ...nativeReview, origin: 'model_claim' }, { ...nativeReview, path: '../secret' },
  { ...nativeReview, path: 'C:/private' }, { ...nativeReview, fragments: [] },
  { ...nativeReview, fragments: [{ old_text: '合'.repeat(3000), new_text: '' }] },
  { ...nativeReview, fragments: [{ old_text: 'bad\rtext', new_text: '' }] },
  { ...nativeReview, check: { outcome: 'succeeded' } }, { ...nativeReview, fragments: [{ old_text: null, new_text: '' }] }]) {
  assert.equal(readManagedFileReview(invalid), null);
}
console.log('managed conversation: bounded native edit fragments reject invalid scope and unsupported check claims');

const claudeCommand = { version: 1, kind: 'command_result', origin: 'claude', cwd: null,
  command: 'printf test', output: '[exit code: 0]\n<img src=x>', exit_code: null, truncated: false };
assert.deepEqual(readManagedFileReview(claudeCommand), claudeCommand);
for (const invalid of [{ ...claudeCommand, exit_code: 0 }, { ...claudeCommand, exit_code: 7 },
  { ...claudeCommand, cwd: '.' }, { ...claudeCommand, cwd: 'src' },
  { ...claudeCommand, output: '合'.repeat(3000) }, { ...claudeCommand, command: 'bad\rcommand' },
  { ...claudeCommand, check: { outcome: 'succeeded' } }]) assert.equal(readManagedFileReview(invalid), null);
for (const [code, hint] of [
  ['CLAUDE_EXECUTION_ACCESS_UNAVAILABLE', '暂未提供工作区写入沙箱'],
  ['CLAUDE_EXECUTION_ACCESS_INVALID', '已有会话不会自动提权'],
  ['CLAUDE_FILE_GRANT_MODE_MISMATCH', '不能混用本轮指定文件授权'],
]) {
  const error = managedError(new Error(code));
  assert.ok(error.message.includes(hint));
  assert.equal(error.detail, code);
}
console.log('managed conversation: Claude command evidence keeps unknown exit/cwd and precise permission errors');

assert.deepEqual(managedLocalResult('src/result%20file.md#L12-L20'), { path: 'src/result file.md', line: 12, endLine: 20 });
assert.deepEqual(managedLocalResult('file:///C:/工作区/file%23L12.md:9:4'), { path: 'C:/工作区/file#L12.md', line: 9, column: 4 });
assert.equal(managedLocalResult('file://server/share/private'), null);
assert.equal(managedLocalResultPath('C:\\workspace\\result.md:12:4'), 'C:/workspace/result.md');
assert.equal(managedLocalResultPath('reports/a%2520b.md'), 'reports/a%20b.md');
assert.equal(managedLocalResultPath('reports/100%25done.md'), 'reports/100%done.md');
assert.equal(managedLocalResultPath('reports/file%23L12'), 'reports/file#L12');
for (const path of ['native/a%20b.md', 'native/100%done.md', 'native/file#L12', 'native/%2e%2e/secret.md']) {
  assert.equal(managedLocalFilePath(path), path);
  assert.equal(managedLocalFilePath(managedLocalFilePath(path)!), path);
}
assert.equal(managedLocalFilePath('native/file.md:12'), null, 'native paths never strip source locations');
assert.equal(managedLocalResultPath('native/file.md:12'), 'native/file.md');
assert.equal(managedLocalResultPath('native/100%done.md'), null, 'malformed URI encoding is not a native literal path');
for (const invalid of ['file://server/private.md', 'https://example.invalid', 'javascript:noop', '//server/share', '%2f%2fserver/share', '../secret', 'src/%2e%2e/secret', '#section', 'src/file.md%00', 'C:relative', 'file.md?mode=run']) {
  assert.equal(managedLocalResultPath(invalid), null, invalid);
}
for (const invalid of ['file:///C:/private.md', 'https://example.invalid', '//server/share', '../secret', 'src/file.md\0', 'C:relative', 'file.md?mode=run']) {
  assert.equal(managedLocalFilePath(invalid), null, invalid);
}
const submission = { requestId: 'request-failed-01', turnId: 'failed-turn', providerRequestId: 'provider-failed-01' };
const retryUser = event(2, 'message.user', 'failed-turn');
retryUser.event.payload = { content: '修复这一个功能', request_id: submission.providerRequestId };
const retryTerminal = event(3, 'turn.failed', 'failed-turn');
retryTerminal.event.payload = { outcome: 'failed' };
const failedEvents = [event(1, 'turn.started', 'failed-turn'), retryUser, retryTerminal];
assert.equal(failedManagedSubmission('managed:fixture', failedEvents, null, submission)?.message.sequence, 2);
assert.equal(failedManagedSubmission('managed:fixture', failedEvents, { as_of_sequence: 3, outcome: 'turn.failed', active_turn: '', turn_id: 'failed-turn', outcome_detail: 'unknown' }, submission), null);
assert.equal(failedManagedSubmission('managed:fixture', [...failedEvents, event(4, 'turn.started', 'next-turn')], null, submission), null);
assert.equal(failedManagedSubmission('managed:other', failedEvents, null, submission), null);
assert.equal(failedManagedSubmission('managed:fixture', failedEvents, null, { ...submission, providerRequestId: 'different' }), null);
const acceptedState = { request: { request_id: submission.requestId, operation: 'send', state: 'accepted', payload: { request_id: submission.requestId, session: { session_id: 'managed:fixture' }, turn_id: submission.turnId, provider_request_id: submission.providerRequestId } } };
assert.equal(acceptedManagedSubmission(acceptedState, 'managed:fixture', submission), true);
assert.equal(acceptedManagedSubmission({ request: { ...acceptedState.request, state: 'indeterminate' } }, 'managed:fixture', submission), false);
assert.equal(acceptedManagedSubmission(acceptedState, 'managed:other', submission), false);
assert.equal(acceptedManagedSubmission({ request: { ...acceptedState.request, operation: 'create' } }, 'managed:fixture', submission), false);
const longTerminal = { ...retryTerminal, sequence: 263 };
const longEvents = [...Array.from({ length: 260 }, (_, index) => event(index + 3, 'tool.completed', 'failed-turn')), longTerminal];
const longCandidate = failedManagedSubmission('managed:fixture', longEvents, null, submission)!;
assert.ok(longCandidate && !longCandidate.message);
assert.equal(recoveredManagedMessage({ ...acceptedState, recovery_message: retryUser }, 'managed:fixture', longCandidate), retryUser);
assert.equal(recoveredManagedMessage(acceptedState, 'managed:fixture', longCandidate), null, 'a missing event cannot use an unverified fallback');
assert.equal(recoveredManagedMessage({ ...acceptedState, recovery_message: null }, 'managed:fixture', longCandidate), null);
for (const message of [
  { ...retryUser, session_id: 'managed:other' },
  { ...retryUser, sequence: 263 },
  { ...retryUser, event: { ...retryUser.event, turn_id: 'other-turn' } },
  { ...retryUser, event: { ...retryUser.event, event_type: 'message.assistant' } },
  { ...retryUser, event: { ...retryUser.event, payload: { ...retryUser.event.payload, request_id: 'foreign-request' } } },
  { ...retryUser, event: { ...retryUser.event, payload: { ...retryUser.event.payload, content: 'x'.repeat(32001) } } },
]) assert.equal(recoveredManagedMessage({ ...acceptedState, recovery_message: message }, 'managed:fixture', longCandidate), null);
const shortCandidate = failedManagedSubmission('managed:fixture', failedEvents, null, submission)!;
assert.equal(recoveredManagedMessage(acceptedState, 'managed:fixture', shortCandidate), retryUser, 'visible-event legacy host path remains supported');
assert.equal(recoveredManagedMessage({ ...acceptedState, recovery_message: null }, 'managed:fixture', shortCandidate), null, 'explicit host rejection cannot fall back to visible events');

assert.deepEqual(retryDraft('现有草稿', '原消息', false), { state: 'choose' });
assert.deepEqual(retryDraft('现有草稿', '原消息', true), { state: 'ready', content: '现有草稿\n\n原消息' });
assert.deepEqual(retryDraft('原消息', '原消息', true), { state: 'ready', content: '原消息' });
assert.deepEqual(retryDraft('x'.repeat(31999), '原消息', true), { state: 'too_long' });
const withSubmission = updateManagedConversationUiState('retry-fixture', current => ({ ...current, lastSubmission: { 'managed:fixture': submission } }), storage);
assert.deepEqual(readManagedConversationUiState('retry-fixture', storage).lastSubmission, withSubmission.lastSubmission);
console.log('managed conversation: local result filtering and confirmed-failure draft recovery preserve scope, request identity and existing drafts');
