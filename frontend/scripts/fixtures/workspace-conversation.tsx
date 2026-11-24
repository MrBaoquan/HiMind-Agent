// Browser-only UI fixture. Never used as production or native-runtime evidence.
import { createRoot } from 'react-dom/client';
import { useState } from 'react';
import '../../styles.css';
import { ConfirmProvider } from '../../src/components/ConfirmDialog';
import { BuiltinAiPage } from '../../src/pages/BuiltinAiPage';
import { BuiltinAiProjectConversations } from '../../src/pages/BuiltinAiProjectConversations';
import { WorkspaceConversationPanel } from '../../src/pages/WorkspaceConversationPanel';
import { WorkspaceRegistryPage } from '../../src/pages/WorkspaceRegistryPage';
import { agentApi } from '../../src/services/agentApi';
import { managedSessions, type ManagedCatalog, type ManagedEvent, type ManagedPreview, type ManagedReceipt, type ManagedSession } from '../../src/services/managedSessions';
import { managedConversation } from '../../src/pages/managedConversationModel';

const storage = 'managed-conversation-browser-backend';
type Backend = { sessions: ManagedSession[]; events: ManagedEvent[]; receipts: Record<string, ManagedReceipt>; interrupted: string[]; executionAccess?: Record<string, string>; organization?: Record<string, { title?: string; pinned?: boolean; archived?: boolean }> };
const backend: Backend = JSON.parse(localStorage.getItem(storage) || 'null') || { sessions: [], events: [], receipts: {}, interrupted: [] };
const previews = new Map<string, ManagedPreview>();
const rejected = new Set<string>();
function save() { localStorage.setItem(storage, JSON.stringify(backend)); }
function append(session: string, type: string, turn: string, content = '', payload: ManagedEvent['event']['payload'] = {}) {
  const sequence = backend.events.filter(event => event.session_id === session).length + 1;
  backend.events.push({ session_id: session, sequence, observed_at: '1794981081', event: { provider_event_id: `${session}-${sequence}`, event_type: type, turn_id: turn, payload: { content, ...payload } } }); save();
}
agentApi.startBuiltinAiSession = async () => { sessionStorage.setItem('fixture-retired-start-called', 'true'); throw new Error('Retired transport must never start'); };
agentApi.openExternalUrl = async url => { sessionStorage.setItem('fixture-opened-external-url', url); };
agentApi.listWorkspaceCandidates = async () => ({ candidates: [] });
agentApi.listWorkspaceSessionHistory = async () => ({ sessions: [], total: 0, sources: [] });
const fixturePaths = [{ id: 'fixture-path', project_id: 'fixture-project', path: 'C:/fixture/项目目录', role: 'root', source: 'fixture', confidence: 'verified', created_at: '1' }];
agentApi.workspaceRegistry = async () => {
  if (new URLSearchParams(location.search).has('registry-error') && !sessionStorage.getItem('fixture-registry-retried')) {
    sessionStorage.setItem('fixture-registry-retried', '1');
    throw new Error('Fixture registry unavailable');
  }
  return { projects: [{ id: 'fixture-project', name: '项目会话夹具', aliases: [] } as never], tree: [], workspaces: fixturePaths, updated_at: '1' };
};
managedSessions.list = async input => {
  const summaries: ManagedCatalog['summaries'] = Object.fromEntries(backend.sessions.map(session => {
    const organization = backend.organization?.[session.session_id];
    return [session.session_id, { title: organization?.title || backend.events.find(event => event.session_id === session.session_id && event.event.event_type === 'message.user')?.event.payload.content || null, created_at: '1794981081', updated_at: '1794981081', custom_title: organization?.title || null, pinned: Boolean(organization?.pinned), archived: Boolean(organization?.archived) }];
  }));
  const sessions = backend.sessions.filter(session => (input.archived === undefined || summaries[session.session_id].archived === input.archived) && (summaries[session.session_id].title || '新对话').toLowerCase().includes((input.query || '').toLowerCase())).sort((a,b) => Number(summaries[b.session_id].pinned) - Number(summaries[a.session_id].pinned));
  return { sessions, total: sessions.length, summaries };
};
managedSessions.update = async (session_id, patch) => {
  if (new URLSearchParams(location.search).has('organization-error') && !sessionStorage.getItem('fixture-organization-retried')) {
    sessionStorage.setItem('fixture-organization-retried', '1');
    throw new Error('Fixture organization unavailable');
  }
  if (!backend.sessions.some(session => session.session_id === session_id)) throw new Error('SESSION_NOT_FOUND');
  backend.organization ??= {};
  backend.organization[session_id] = { ...backend.organization[session_id], ...patch };
  save(); return { session_id };
};
managedSessions.create = async input => {
  sessionStorage.setItem('fixture-last-create-input', JSON.stringify(input));
  const session: ManagedSession = { session_id: `managed:${crypto.randomUUID()}`, runtime_provider: input.runtime_provider, workspace_ref: input.workspace_root, project_id: input.project_id, provider_session_id: `native-${backend.sessions.length + 1}` };
  if (input.execution_access) backend.executionAccess = { ...backend.executionAccess, [session.session_id]: input.execution_access };
  const receipt = { session, request_id: input.request_id }; backend.sessions.unshift(session); backend.receipts[input.request_id] = receipt; save(); return receipt;
};
function fixtureTurn(id: string) {
  const events=backend.events.filter(event=>event.session_id===id);
  const state=managedConversation(events);
  const turn = events.findLast(row=>row.event.event_type==='turn.started')?.event.turn_id;
  const detail = events.findLast(row=>row.event.turn_id===turn && row.event.event_type===state.outcome)?.event.payload.outcome;
  return { as_of_sequence: events.at(-1)?.sequence || 0, active_turn: state.activeTurn, outcome: state.outcome, turn_id: turn,
    outcome_detail: detail === 'unknown' || detail === 'authentication_required' ? detail : null };
}
managedSessions.get = async id => ({
  session: backend.sessions.find(session => session.session_id === id)!,
  turn_state: fixtureTurn(id),
  pending_input: JSON.parse(sessionStorage.getItem('fixture-pending-input') || '{}')[id] ?? null,
  subscription: { state: new URLSearchParams(location.search).get('fixture-stream') || 'live', stale: false },
  runtime_capabilities: { supports_turn_interrupt: true, supports_turn_steer: backend.sessions.find(session => session.session_id === id)?.runtime_provider === 'personal.codex' && new URLSearchParams(location.search).has('steer'), supports_message_queue: false, supports_image_context: backend.sessions.find(session => session.session_id === id)?.runtime_provider === 'personal.codex' && !new URLSearchParams(location.search).has('image-unsupported'), execution_access: backend.sessions.find(session => session.session_id === id)?.runtime_provider === 'personal.claude' ? 'selected_workspace_files' : backend.executionAccess?.[id] || 'text_suggestions' },
});
managedSessions.settings = async id => {
  const params = new URLSearchParams(location.search);
  const reads: string[] = JSON.parse(sessionStorage.getItem('fixture-settings-reads') || '[]');
  reads.push(id); sessionStorage.setItem('fixture-settings-reads', JSON.stringify(reads));
  if (params.has('settings-error') && !sessionStorage.getItem('fixture-settings-retried')) {
    sessionStorage.setItem('fixture-settings-retried', '1'); throw new Error('Fixture metadata unavailable');
  }
  if (params.has('settings-delayed') && reads.length === 1) await new Promise<void>(resolve => window.addEventListener('fixture-settle-settings', () => resolve(), { once: true }));
  const session = backend.sessions.find(session => session.session_id === id)!;
  const unknown = params.has('settings-unknown');
  const codex = session.runtime_provider === 'personal.codex';
  return { session_id: params.has('settings-mismatch') ? 'different-session' : id, runtime_provider: session.runtime_provider, state: unknown ? 'unavailable' : 'ready', current_model: unknown ? null : { model: codex ? 'existing-codex-model' : 'existing-dsh-model', provider: 'existing-route', reasoning_effort: 'low' }, current_source: unknown ? 'unknown' : codex ? 'native_configuration' : 'session_selection', last_used_model: codex || unknown ? null : { model: 'previous-dsh-model', provider: 'existing-route' }, new_conversation_default: unknown ? null : { model: 'new-default-model', provider: 'default-route', reasoning_effort: 'high' }, can_change_model: false, execution_access: codex ? (backend.executionAccess?.[id] || 'text_suggestions') : 'native_runtime', observed_at: '1794981081000' };
};
managedSessions.events = async (id, cursor, direction = 'after') => {
  const events=backend.events.filter(event=>event.session_id===id);
  const position=Number(cursor?.split(':').at(-1) || 0);
  const page=direction==='latest' ? events.slice(-100) : direction==='before' ? events.filter(row=>row.sequence<position).slice(-100) : events.filter(row=>row.sequence>position).slice(0,100);
  const first=page[0]?.sequence ?? position;
  const last=page.at(-1)?.sequence ?? position;
  const calls=JSON.parse(sessionStorage.getItem('fixture-history-reads') || '[]');
  calls.push({ id,cursor,direction,count:page.length });
  sessionStorage.setItem('fixture-history-reads',JSON.stringify(calls.slice(-100)));
  return { events: page, cursor: `${id}:${last}`, previous_cursor: `${id}:${first}`, head_sequence:events.at(-1)?.sequence||0, turn_state:fixtureTurn(id), has_more:events.some(row=>row.sequence>last),has_previous:events.some(row=>row.sequence<first),preview: direction==='before' ? null : previews.get(id) };
};
window.addEventListener('fixture-append-history', () => {
  const session=backend.sessions[0];
  if (session) append(session.session_id,'message.assistant','long-active','读取旧页期间到达的新消息');
});
window.addEventListener('fixture-start-next-turn', () => {
  const session = backend.sessions[0];
  if (session) {
    append(session.session_id, 'turn.started', 'fixture-concurrent-turn');
    append(session.session_id, 'message.user', 'fixture-concurrent-turn', '其他入口开始的新轮次');
  }
});
managedSessions.selectFiles = async (id, writable) => {
  if (backend.sessions.find(session => session.session_id === id)?.runtime_provider !== 'personal.claude') throw new Error('SESSION_RUNTIME_PROVIDER_UNSUPPORTED');
  if (new URLSearchParams(location.search).has('file-outside-workspace')) throw new Error('CLAUDE_FILE_OUTSIDE_WORKSPACE');
  return { id: crypto.randomUUID(), files: ['tests/合成文件.txt'], writable };
};
managedSessions.selectImage = async id => {
  if (backend.sessions.find(session => session.session_id === id)?.runtime_provider !== 'personal.codex') throw new Error('SESSION_RUNTIME_PROVIDER_UNSUPPORTED');
  if (new URLSearchParams(location.search).has('image-error')) throw new Error('CODEX_IMAGE_OUTSIDE_WORKSPACE');
  if (new URLSearchParams(location.search).has('image-cancel')) return null;
  const grant = { id: crypto.randomUUID(), name: 'diagram.png' };
  sessionStorage.setItem('fixture-last-selected-image-grant', grant.id);
  return grant;
};
managedSessions.releaseImage = async (_id, grant) => {
  const released: string[] = JSON.parse(sessionStorage.getItem('fixture-released-image-grants') || '[]');
  released.push(grant);
  sessionStorage.setItem('fixture-released-image-grants', JSON.stringify(released));
  return { released: true };
};
managedSessions.send = async (id, content, request, grant, imageGrant) => {
  sessionStorage.setItem('fixture-last-file-grant', grant || '');
  sessionStorage.setItem('fixture-last-image-grant', imageGrant || '');
  if (new URLSearchParams(location.search).has('rejected')) {
    rejected.add(request);
    throw new Error('CODEX_THREAD_UNAVAILABLE');
  }
  const turn = `turn-${backend.events.length + 1}`;
  const resultFixture = new URLSearchParams(location.search).has('turn-failure');
  const receipt = { session: backend.sessions.find(session => session.session_id === id)!, request_id: request, turn_id: turn, ...(resultFixture ? { provider_request_id: `provider-${request}` } : {}) };
  backend.receipts[request] = receipt; append(id, 'turn.started', turn); append(id, 'message.user', turn, content, { ...(imageGrant ? { image_count: 1 } : {}), ...(resultFixture ? { request_id: `provider-${request}` } : {}) });
  const harnessIdle = new URLSearchParams(location.search).get('harness-idle');
  if (receipt.session.runtime_provider === 'acp.deepseek-harness' && harnessIdle) {
    const outcome = harnessIdle === 'unknown' ? 'unknown' : 'authentication_required';
    append(id, 'turn.failed', turn, '', { outcome });
    return receipt;
  }
  if (resultFixture) {
    if (new URLSearchParams(location.search).has('long-failure')) {
      for (let index = 0; index < 260; index++) append(id, 'tool.completed', turn, '', { activity_id: `long-${index}`, outcome: 'succeeded' });
    }
    append(id, 'message.assistant', turn, '[结果文件](src/result%20file.md#L12) · [已删除](src/deleted.md) · [越界](../private.md) · [协议](file:///C:/private.md) · [网络](https://example.invalid/docs)');
    append(id, 'tool.completed', turn, '', { activity_id: 'result-edit', outcome: 'succeeded', review: {
      version: 1, kind: 'file_edit', origin: 'native_tool_result', path: 'src/edited.md', fragments: [{ old_text: 'before', new_text: 'after' }], truncated: false,
    } });
    append(id, 'turn.failed', turn, '', { outcome: 'failed' });
    return receipt;
  }
  if (receipt.session.runtime_provider === 'personal.claude' && new URLSearchParams(location.search).has('claude-auth-error')) {
    append(id, 'turn.failed', turn, '', { outcome: 'authentication_required' });
    return receipt;
  }
  if (new URLSearchParams(location.search).has('markdown')) {
    append(id, 'tool.started', turn, '', { label: '查询项目', activity_id: 'lookup' });
    const preview: ManagedPreview = { turn_id: turn, after_provider_sequence: null, settled_event_id: null, content: '## 预览标题' };
    previews.set(id, preview);
    window.addEventListener('fixture-complete-turn', () => {
      append(id, 'tool.completed', turn, '', { activity_id: 'lookup', outcome: 'failed' });
      append(id, 'message.assistant', turn, [
        '## 回答标题',
        '',
        '**强调文本** 与 `行内代码`',
        '',
        '| 键 | 值 |',
        '| - | - |',
        '| one | two |',
        '',
        '```javascript',
        'const greeting = "你好";',
        '```',
        '',
        '[正常链接](https://example.invalid/docs) · [本地文件](file:///C:/test) · [脚本链接](javascript:noop)',
        '',
        '![远程图片](https://example.invalid/pixel.png)',
        '',
        '<iframe src="https://example.invalid/frame"></iframe>',
      ].join('\n'));
      preview.settled_event_id = backend.events.at(-1)?.event.provider_event_id ?? null;
    }, { once: true });
    window.addEventListener('fixture-end-turn', () => {
      append(id, 'turn.completed', turn);
      previews.delete(id);
    }, { once: true });
  }
  if (new URLSearchParams(location.search).has('uncertain')) throw new Error(`SESSION_SEND_OUTCOME_UNCERTAIN:${request}`);
  return receipt;
};
managedSessions.interrupt = async (id, turn) => {
  if (!turn) throw new Error('fixture expected exact turn');
  backend.interrupted.push(turn);
  if (new URLSearchParams(location.search).has('stop-delayed')) {
    window.addEventListener('fixture-finish-stop', () => append(id, 'turn.canceled', turn), { once: true });
  } else append(id, 'turn.canceled', turn);
  return {};
};
managedSessions.steer = async (id, content, request, expected) => {
  const params = new URLSearchParams(location.search);
  const calls = JSON.parse(sessionStorage.getItem('fixture-steer-calls') || '[]');
  calls.push({ id, content, request, expected }); sessionStorage.setItem('fixture-steer-calls', JSON.stringify(calls));
  if (params.has('steer-before-ledger') && calls.length === 1) throw new Error('fixture IPC unavailable');
  if (params.has('steer-delayed')) await new Promise<void>(resolve => window.addEventListener('fixture-settle-steer', () => resolve(), { once: true }));
  if (params.has('steer-expired') || fixtureTurn(id).active_turn !== expected) {
    rejected.add(request); throw new Error('SESSION_TURN_CHANGED');
  }
  const receipt: ManagedReceipt = { session: backend.sessions.find(session => session.session_id === id)!, request_id: request,
    provider_request_id: `provider-${request}`, turn_id: expected, operation: 'steer' };
  backend.receipts[request] = receipt;
  append(id, 'message.user', expected, content, { request_id: receipt.provider_request_id });
  if (params.has('steer-uncertain')) throw new Error('SESSION_STEER_OUTCOME_UNCERTAIN');
  return receipt;
};
managedSessions.reconcile = async () => ({});
managedSessions.request = async (id, reconcile) => {
  const params = new URLSearchParams(location.search);
  const calls = JSON.parse(sessionStorage.getItem('fixture-request-reads') || '[]');
  calls.push({ id, reconcile: Boolean(reconcile) }); sessionStorage.setItem('fixture-request-reads', JSON.stringify(calls));
  if (params.has('steer-before-ledger') && !backend.receipts[id] && !rejected.has(id)) {
    if (params.has('steer-prepared-race')
      && calls.filter((call: { id: string; reconcile: boolean }) => call.id === id && call.reconcile).length > 1) {
      return { request: { request_id: id, operation: 'steer', state: 'prepared', payload: {} } };
    }
    throw new Error('SESSION_REQUEST_NOT_FOUND');
  }
  if (params.has('retry-delayed')) await new Promise<void>(resolve => window.addEventListener('fixture-settle-retry', () => resolve(), { once: true }));
  if (!reconcile && params.has('turn-failure') && !params.has('request-unconfirmed') && backend.receipts[id]) {
    const receipt = backend.receipts[id];
    const message = backend.events.find(row => row.session_id === receipt.session.session_id && row.event.payload.request_id === receipt.provider_request_id);
    const recoveryMessage = message ? { ...message, event: { ...message.event, payload: { ...message.event.payload } } } : null;
    if (recoveryMessage && params.has('recovery-mismatch')) recoveryMessage.event.turn_id = 'foreign-turn';
    return { request: { request_id: id, operation: params.has('request-operation') ? 'create' : 'send', state: 'accepted', payload: params.has('request-mismatch') ? { ...receipt, session: { ...receipt.session, session_id: 'managed:other' } } : receipt },
      ...(params.has('legacy-request') ? {} : { recovery_message: params.has('recovery-unavailable') ? null : recoveryMessage }) };
  }
  return (reconcile ? backend.receipts[id] : undefined)
    || { request: { request_id: id, state: rejected.has(id) ? 'rejected' : 'indeterminate', payload: {} } };
};
async function revealResult(path: string, sessionId: string) {
  const calls = JSON.parse(sessionStorage.getItem('fixture-result-reveals') || '[]');
  calls.push({ path, sessionId }); sessionStorage.setItem('fixture-result-reveals', JSON.stringify(calls));
  if (new URLSearchParams(location.search).has('reveal-delayed')) await new Promise<void>(resolve => window.addEventListener('fixture-settle-reveal', () => resolve(), { once: true }));
  if (path.includes('deleted')) throw new Error('SESSION_RESULT_NOT_FOUND');
}
function ProjectAiFixture() {
  const [projectId, setProjectId] = useState('');
  return <BuiltinAiProjectConversations projectId={projectId} onProjectChange={setProjectId} />;
}
function UnifiedAiFixture() {
  const [child, setChild] = useState(false);
  const [revision, setRevision] = useState(1);
  const target = new URLSearchParams(location.search).get('target');
  const root = target === 'missing' ? 'C:/unregistered' : fixturePaths[0].path;
  const path = child || target === 'extension' ? root + '/嵌套工作区' : root;
  const workspaceTarget = target === 'extension' || target === 'missing'
    ? { kind: 'extension-workspace' as const, name: '扩展工作区', path }
    : { kind: 'project' as const, projectId: 'fixture-project', name: '项目会话夹具', path };
  return <div style={{ height: '100vh', display: 'flex', flexDirection: 'column', minHeight: 0 }}>
    {!new URLSearchParams(location.search).has('visual-only') ? <button type="button" onClick={() => { setChild(true); setRevision(value => value + 1); }}>打开指定子目录</button> : null}
    <BuiltinAiPage active workspaceTarget={workspaceTarget} workspaceRequestRevision={revision} />
  </div>;
}
const workspaceEntry = new URLSearchParams(location.search).has('workspace-entry');
createRoot(document.getElementById('root')!).render(new URLSearchParams(location.search).has('unified-entry') ? <UnifiedAiFixture /> : workspaceEntry
  ? <ConfirmProvider><div className="shell">
      <div className="app-menu-bar" aria-hidden="true">桌面菜单</div>
      <div className="shell-body"><aside className="sidebar" aria-hidden="true" /><main className="main"><div className="main-content"><WorkspaceRegistryPage /></div></main></div>
    </div></ConfirmProvider>
  : <main className="workspace-registry" style={{ height: 'calc(100vh - 32px)', minHeight: 0, display: 'flex', padding: '16px', overflow: 'hidden' }}>
  {new URLSearchParams(location.search).has('ai-entry')
    ? <ProjectAiFixture />
    : <WorkspaceConversationPanel projectId="fixture-project" includeChildren={false} paths={fixturePaths} onRevealResult={new URLSearchParams(location.search).has('result-actions') ? revealResult : undefined} />}
</main>);
