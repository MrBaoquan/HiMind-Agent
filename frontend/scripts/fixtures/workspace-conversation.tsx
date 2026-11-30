// Browser-only UI fixture. Never used as production or native-runtime evidence.
import { createRoot } from 'react-dom/client';
import { useState } from 'react';
import '../../styles.css';
import { ConfirmProvider } from '../../src/components/ConfirmDialog';
import { Shell } from '../../src/components/Shell';
import type { NavigationTarget, PageKey } from '../../src/types';
import { BuiltinAiPage } from '../../src/pages/BuiltinAiPage';
import { BuiltinAiProjectConversations } from '../../src/pages/BuiltinAiProjectConversations';
import { WorkspaceConversationPanel } from '../../src/pages/WorkspaceConversationPanel';
import { WorkspaceRegistryPage } from '../../src/pages/WorkspaceRegistryPage';
import { agentApi } from '../../src/services/agentApi';
import { managedSessions, type ManagedCatalog, type ManagedEvent, type ManagedExecutorRecord, type ManagedPreview, type ManagedReceipt, type ManagedSession } from '../../src/services/managedSessions';
import { managedConversation } from '../../src/pages/managedConversationModel';

const storage = 'managed-conversation-browser-backend';
const isV03 = new URLSearchParams(location.search).has('v03');
const fixtureProjectName = isV03 ? 'HiMind-Agent' : '项目会话夹具';
type Backend = { sessions: ManagedSession[]; events: ManagedEvent[]; receipts: Record<string, ManagedReceipt>; interrupted: string[]; executionAccess?: Record<string, string>; runtimeInstances?: Record<string, string>; organization?: Record<string, { title?: string; pinned?: boolean; archived?: boolean; deleted?: boolean }> };
const backend: Backend = JSON.parse(localStorage.getItem(storage) || 'null') || { sessions: [], events: [], receipts: {}, interrupted: [] };
const previews = new Map<string, ManagedPreview>();
const rejected = new Set<string>();
const pastedImages = new Map<string, string>();
function recordImageAction(action: 'issued' | 'consumed' | 'released' | 'replaced', session: string, grant: string) {
  const actions = JSON.parse(sessionStorage.getItem('fixture-v03-image-actions') || '[]');
  sessionStorage.setItem('fixture-v03-image-actions', JSON.stringify([...actions, { action, session, grant }]));
}
function save() { localStorage.setItem(storage, JSON.stringify(backend)); }
function append(session: string, type: string, turn: string, content = '', payload: ManagedEvent['event']['payload'] = {}) {
  const sequence = backend.events.filter(event => event.session_id === session).length + 1;
  backend.events.push({ session_id: session, sequence, observed_at: '1794981081', event: { provider_event_id: `${session}-${sequence}`, event_type: type, turn_id: turn, payload: { content, ...payload } } }); save();
}
agentApi.startBuiltinAiSession = async () => { sessionStorage.setItem('fixture-retired-start-called', 'true'); throw new Error('Retired transport must never start'); };
agentApi.openExternalUrl = async url => { sessionStorage.setItem('fixture-opened-external-url', url); };
agentApi.listWorkspaceCandidates = async () => ({ candidates: [] });
agentApi.listWorkspaceSessionHistory = async () => {
  sessionStorage.setItem('fixture-external-history-read', 'true');
  return { sessions: [], total: 0, sources: [] };
};
agentApi.acpRuntimeProfiles = async () => {
  const count = Number(sessionStorage.getItem('fixture-acp-profile-reads') || '0') + 1;
  sessionStorage.setItem('fixture-acp-profile-reads', String(count));
  const responses = JSON.parse(sessionStorage.getItem('fixture-acp-profile-responses') || '[]');
  const response = responses.shift();
  sessionStorage.setItem('fixture-acp-profile-responses', JSON.stringify(responses));
  const configured = JSON.parse(sessionStorage.getItem('fixture-acp-profiles') || 'null');
  const profile = (provider_id: string, enabled = true) => ({ provider_id, display_name: `配置 ${provider_id}`, executable: provider_id === 'acp.office' ? 'C:/Program Files/OpenCode Desktop/resources/opencode-cli.exe' : 'C:/Program Files/OpenCode/opencode.exe', args: ['acp'], version: 'configured-version', permission_policy: 'deny', enabled });
  const profiles = response?.profiles ?? configured ?? (new URLSearchParams(location.search).has('instance-profiles-empty') ? [] : [profile('acp.opencode'), profile('acp.office'), profile('acp.disabled', false), { ...profile('acp.other-adapter'), executable: 'node.exe' }]);
  try {
    if (response?.hold) await new Promise(resolve => window.addEventListener('fixture-release-profiles', resolve, { once: true }));
    if (response?.delay) await new Promise(resolve => setTimeout(resolve, response.delay));
    if (response?.fail || sessionStorage.getItem('fixture-acp-profiles-fail') === 'true') throw new Error('Synthetic profile read failure');
    return { profiles, providers: [] };
  } finally {
    const completed = JSON.parse(sessionStorage.getItem('fixture-acp-profile-completed') || '[]');
    sessionStorage.setItem('fixture-acp-profile-completed', JSON.stringify([...completed, count]));
  }
};
agentApi.probeAcpRuntimeProfile = async () => { sessionStorage.setItem('fixture-unexpected-probe', 'true'); throw new Error('Passive selection must never probe'); };
const fixturePaths = [{ id: 'fixture-path', project_id: 'fixture-project', path: 'C:/fixture/项目目录', role: 'root', source: 'fixture', confidence: 'verified', created_at: '1' }];
if (isV03 && !new URLSearchParams(location.search).has('v03-fresh') && !localStorage.getItem(storage)) {
  const threads = [
    {
      id: 'managed:v03-build', title: '优化扩展构建反馈',
      question: '扩展构建时进度图标不转。能帮我看一下吗？',
      answer: '可以。把卡住时的截图贴到这里，我会先核对界面停在了哪个构建阶段。',
    },
    {
      id: 'managed:v03-release', title: '梳理扩展发布计划',
      question: '发布扩展之前应该确认什么？',
      answer: '先核对目标版本、构建产物，以及需要回退时可用的上一版本。',
    },
  ];
  backend.organization = {};
  for (const thread of threads) {
    const turn = `${thread.id}:initial`;
    backend.sessions.push({
      session_id: thread.id, runtime_provider: 'personal.codex', workspace_ref: fixturePaths[0].path,
      project_id: 'fixture-project', provider_session_id: thread.id,
    });
    backend.organization[thread.id] = { title: thread.title };
    append(thread.id, 'turn.started', turn);
    append(thread.id, 'message.user', turn, thread.question);
    append(thread.id, 'message.assistant', turn, thread.answer);
    append(thread.id, 'turn.completed', turn);
  }
  localStorage.setItem('workspace-conversation-ui.v1:fixture-project', JSON.stringify({
    version: 1, selectedSessionId: threads[0].id, drafts: {}, reading: {},
  }));
}
const fixtureRegistry = { projects: new URLSearchParams(location.search).has('empty-registry') ? [] : [{ id: 'fixture-project', name: fixtureProjectName, aliases: [] } as never], tree: [], workspaces: new URLSearchParams(location.search).has('empty-registry') ? [] : [...fixturePaths], updated_at: '1', revision: 'fixture-revision' };
if (new URLSearchParams(location.search).has('multiple-projects')) {
  fixtureRegistry.projects.push({ id: 'other-project', name: '另一个项目', aliases: [] } as never);
  fixtureRegistry.workspaces.push({ ...fixturePaths[0], id: 'other-path', project_id: 'other-project', path: 'C:/other/project' });
}
agentApi.pickWorkspaceDirectory = async () => ({ path: new URLSearchParams(location.search).has('registered-folder') ? fixturePaths[0].path + '/已有子目录' : 'C:/新目录/我的项目' });
agentApi.upsertWorkspaceProject = async input => {
  sessionStorage.setItem('fixture-register-input', JSON.stringify(input));
  if (new URLSearchParams(location.search).has('registration-conflict')) throw new Error('PATH_CONFLICT: 目录已关联');
  const project = { id: 'new-project', name: input.name, aliases: [] };
  fixtureRegistry.projects.push(project as never);
  fixtureRegistry.workspaces.push({ ...fixturePaths[0], id: 'new-path', project_id: project.id, path: String(input.initial_path) });
  return project as never;
};
agentApi.bindWorkspacePath = async input => {
  fixtureRegistry.workspaces.push({ ...fixturePaths[0], id: 'new-path', project_id: String(input.project_ref), path: String(input.path) });
  return {} as never;
};
agentApi.workspaceRegistry = async () => {
  if (new URLSearchParams(location.search).has('registry-error') && !sessionStorage.getItem('fixture-registry-retried')) {
    sessionStorage.setItem('fixture-registry-retried', '1');
    throw new Error('Fixture registry unavailable');
  }
  return { ...fixtureRegistry, tree: fixtureRegistry.projects.map(project => ({ project, paths: fixtureRegistry.workspaces.filter(path => path.project_id === project.id), children: [] })) };
};
managedSessions.list = async input => {
  if (new URLSearchParams(location.search).has('hold-catalog') && !sessionStorage.getItem('fixture-catalog-released')) {
    await new Promise(resolve => window.addEventListener('fixture-release-catalog', resolve, { once: true }));
    sessionStorage.setItem('fixture-catalog-released', 'true');
  }
  if (new URLSearchParams(location.search).has('catalog-error') && !sessionStorage.getItem('fixture-catalog-retried')) {
    sessionStorage.setItem('fixture-catalog-retried', '1');
    throw new Error('session access migration found unsupported custom schema objects');
  }
  const summaries: ManagedCatalog['summaries'] = Object.fromEntries(backend.sessions.map(session => {
    const organization = backend.organization?.[session.session_id];
    return [session.session_id, { title: organization?.title || backend.events.find(event => event.session_id === session.session_id && event.event.event_type === 'message.user')?.event.payload.content || null, created_at: '1794981081', updated_at: '1794981081', custom_title: organization?.title || null, pinned: Boolean(organization?.pinned), archived: Boolean(organization?.archived), deleted: Boolean(organization?.deleted) }];
  }));
  const sessions = backend.sessions.filter(session => {
    const summary = summaries[session.session_id];
    return (!input.project_id || session.project_id === input.project_id)
      && summary.deleted === Boolean(input.deleted)
      && (input.archived === undefined || summary.archived === input.archived)
      && (summary.title || '新对话').toLowerCase().includes((input.query || '').toLowerCase());
  }).sort((a, b) => Number(summaries[b.session_id].pinned) - Number(summaries[a.session_id].pinned));
  return { sessions, total: sessions.length, summaries };
};
managedSessions.update = async (session_id, patch) => {
  if (new URLSearchParams(location.search).has('organization-error') && !sessionStorage.getItem('fixture-organization-retried')) {
    sessionStorage.setItem('fixture-organization-retried', '1');
    throw new Error('Fixture organization unavailable');
  }
  if (!backend.sessions.some(session => session.session_id === session_id)) throw new Error('SESSION_NOT_FOUND');
  backend.organization ??= {};
  backend.organization[session_id] = { ...backend.organization[session_id], ...patch, ...(patch.deleted === false ? { archived: false } : {}) };
  save(); return { session_id };
};
managedSessions.create = async input => {
  sessionStorage.setItem('fixture-last-create-input', JSON.stringify(input));
  sessionStorage.setItem('fixture-create-count', String(Number(sessionStorage.getItem('fixture-create-count') || '0') + 1));
  if (input.runtime_provider === 'acp.opencode' && new URLSearchParams(location.search).has('opencode-profile-missing')) throw new Error('OPENCODE_PROFILE_UNAVAILABLE');
  const session: ManagedSession = { session_id: `managed:${crypto.randomUUID()}`, runtime_provider: input.runtime_provider, workspace_ref: input.workspace_root, project_id: input.project_id, provider_session_id: `native-${backend.sessions.length + 1}` };
  if (input.execution_access) backend.executionAccess = { ...backend.executionAccess, [session.session_id]: input.execution_access };
  if (input.runtime_instance_id) backend.runtimeInstances = { ...backend.runtimeInstances, [session.session_id]: input.runtime_instance_id };
  const receipt = { session, request_id: input.request_id }; backend.sessions.unshift(session); backend.receipts[input.request_id] = receipt; save();
  if (new URLSearchParams(location.search).has('instance-create-uncertain')) throw new Error('SESSION_CREATE_OUTCOME_UNCERTAIN');
  return receipt;
};
function fixtureTurn(id: string) {
  const events=backend.events.filter(event=>event.session_id===id);
  const state=managedConversation(events);
  const turn = events.findLast(row=>row.event.event_type==='turn.started')?.event.turn_id;
  const detail = events.findLast(row=>row.event.turn_id===turn && row.event.event_type===state.outcome)?.event.payload.outcome;
  return { as_of_sequence: events.at(-1)?.sequence || 0, active_turn: state.activeTurn, outcome: state.outcome, turn_id: turn,
    outcome_detail: detail === 'unknown' || detail === 'authentication_required' ? detail : null };
}
function fixtureAccess(id: string) {
  const provider = backend.sessions.find(session => session.session_id === id)?.runtime_provider;
  return backend.executionAccess?.[id] ?? (provider === 'personal.claude' ? 'selected_workspace_files'
    : provider === 'acp.deepseek-harness' || provider === 'acp.opencode' ? 'read_only' : 'text_suggestions');
}
function fixtureExecutor(id: string): ManagedExecutorRecord | undefined {
  const params = new URLSearchParams(location.search);
  const state = params.get('executor-record');
  if (!state && !params.has('instance-selection')) return undefined;
  if (state && state !== 'bound') return { state: state === 'unbound' ? 'unbound' : 'unavailable' };
  const session = backend.sessions.find(session => session.session_id === id)!;
  const acp = params.has('executor-acp') || session.runtime_provider === 'acp.opencode';
  return { state: 'bound', binding: {
    schema_version: 'session_executor.v1',
    instance: { provider_id: session.runtime_provider, instance_id: backend.runtimeInstances?.[id] || `fixture-${session.provider_session_id}`, execution_type: acp ? 'acp' : 'app_server',
      configuration_source: 'synthetic-host-fixture', configuration_sha256: 'a'.repeat(64),
      executable: `C:\\Program Files\\执行器目录\\${'long nested directory\\'.repeat(8)}fixture.exe`, executable_sha256: 'b'.repeat(64), executable_hash_scope: 'launcher_file_only' },
    version: { configured: 'user-entered-v0', reported_name: 'synthetic-executor', reported_version: 'actual-v1', source: acp ? 'acp_initialize' : 'cli_version' },
    observed_at: '2026-11-25T12:00:00Z',
  } };
}
managedSessions.get = async id => ({
  session: backend.sessions.find(session => session.session_id === id)!,
  executor: fixtureExecutor(id),
  deleted: Boolean(backend.organization?.[id]?.deleted),
  turn_state: fixtureTurn(id),
  pending_input: JSON.parse(sessionStorage.getItem('fixture-pending-input') || '{}')[id] ?? null,
  subscription: { state: sessionStorage.getItem('fixture-stream-state') || new URLSearchParams(location.search).get('fixture-stream') || 'live', stale: sessionStorage.getItem('fixture-stream-state') === 'stale' },
  runtime_capabilities: { supports_turn_steer: backend.sessions.find(session => session.session_id === id)?.runtime_provider === 'personal.codex' && new URLSearchParams(location.search).has('steer'), supports_message_queue: false, supports_turn_interrupt: sessionStorage.getItem('fixture-native-interrupt') !== 'false', supports_image_context: (backend.sessions.find(session => session.session_id === id)?.runtime_provider === 'personal.codex' || (new URLSearchParams(location.search).has('image-capability-mismatch') && backend.sessions.find(session => session.session_id === id)?.runtime_provider === 'acp.deepseek-harness')) && !new URLSearchParams(location.search).has('image-unsupported'), execution_access: fixtureAccess(id) },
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
  const openCodePolicy = sessionStorage.getItem('fixture-opencode-policy');
  const policyVerification = session.runtime_provider === 'acp.opencode' && openCodePolicy !== 'absent'
    ? { session_policy_verified: openCodePolicy !== 'false' } : {};
  if (session.runtime_provider === 'acp.opencode' && params.has('opencode-models')) {
    const model = sessionStorage.getItem('fixture-opencode-model') || 'himind/route-a/model-a';
    const choice = model.split('/');
    return { session_id: id, runtime_provider: session.runtime_provider, executor: fixtureExecutor(id), state: 'ready', current_model: {provider: choice[0], model: choice.slice(1).join('/')}, current_source: 'native_configuration', last_used_model: null,
      new_conversation_default: {provider: 'himind', model: 'route-a/model-a'}, can_change_model: true, current_model_id: model,
      available_models: [{id: 'himind/route-a/model-a',label: 'Model A · route-a'}, {id: 'himind/route-b/model-b',label: 'Model B · route-b'}], execution_access: fixtureAccess(id), ...policyVerification, observed_at: '1794981081000' };
  }
  return { session_id: params.has('settings-mismatch') ? 'different-session' : id, runtime_provider: session.runtime_provider, executor: fixtureExecutor(id), state: unknown ? 'unavailable' : 'ready', current_model: unknown ? null : { model: codex ? 'existing-codex-model' : 'existing-dsh-model', provider: 'existing-route', reasoning_effort: 'low' }, current_source: unknown ? 'unknown' : codex ? 'native_configuration' : 'session_selection', last_used_model: codex || unknown ? null : { model: 'previous-dsh-model', provider: 'existing-route' }, new_conversation_default: unknown ? null : { model: 'new-default-model', provider: 'default-route', reasoning_effort: 'high' }, can_change_model: false, execution_access: fixtureAccess(id), ...policyVerification, observed_at: '1794981081000' };
};
managedSessions.setModel = async (id, model) => {
  sessionStorage.setItem('fixture-opencode-requested-model', model);
  if (new URLSearchParams(location.search).has('opencode-model-error') && !sessionStorage.getItem('fixture-opencode-model-failed')) {
    sessionStorage.setItem('fixture-opencode-model-failed','1'); throw new Error('SESSION_MODEL_CHANGE_UNCONFIRMED');
  }
  sessionStorage.setItem('fixture-opencode-model',model);
  return managedSessions.settings(id);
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
  if (pastedImages.get(grant) === _id) {
    pastedImages.delete(grant);
    recordImageAction('released', _id, grant);
  }
  return { released: true };
};
managedSessions.pasteImage = async (session, file) => {
  if (!isV03 || backend.sessions.find(row => row.session_id === session)?.runtime_provider !== 'personal.codex'
    || new URLSearchParams(location.search).has('image-unsupported')) throw new Error('SESSION_RUNTIME_PROVIDER_UNSUPPORTED');
  if (file.type !== 'image/png' && file.type !== 'image/jpeg') throw new Error('CODEX_IMAGE_FORMAT_UNSUPPORTED');
  const preview_url = await new Promise<string>((resolve, reject) => {
    const reader = new FileReader();
    reader.onload = () => resolve(String(reader.result));
    reader.onerror = () => reject(reader.error);
    reader.readAsDataURL(file);
  });
  const id = crypto.randomUUID();
  for (const [grant, owner] of pastedImages) {
    if (owner !== session) continue;
    pastedImages.delete(grant);
    recordImageAction('replaced', session, grant);
  }
  pastedImages.set(id, session);
  recordImageAction('issued', session, id);
  return { id, name: file.type === 'image/png' ? '截图.png' : '截图.jpg', preview_url };
};
managedSessions.send = async (id, content, request, grant, imageGrant) => {
  const attempts = JSON.parse(sessionStorage.getItem('fixture-send-attempts') || '[]');
  sessionStorage.setItem('fixture-send-attempts', JSON.stringify([...attempts, { id, request }]));
  if (new URLSearchParams(location.search).has('codex-write-busy')
    && backend.sessions.find(session => session.session_id === id)?.runtime_provider === 'personal.codex') {
    rejected.add(request);
    throw new Error('CODEX_WORKSPACE_WRITE_BUSY');
  }
  if (new URLSearchParams(location.search).has('harness-write-busy')
    && backend.sessions.find(session => session.session_id === id)?.runtime_provider === 'acp.deepseek-harness') {
    rejected.add(request);
    throw new Error('DEEPSEEK_HARNESS_WORKSPACE_WRITE_BUSY');
  }
  sessionStorage.setItem('fixture-last-file-grant', grant || '');
  sessionStorage.setItem('fixture-last-image-grant', imageGrant || '');
  if (new URLSearchParams(location.search).has('rejected')) {
    rejected.add(request);
    throw new Error('CODEX_THREAD_UNAVAILABLE');
  }
  if (isV03 && imageGrant) {
    if (pastedImages.get(imageGrant) !== id) throw new Error('CODEX_IMAGE_GRANT_INVALID');
    pastedImages.delete(imageGrant);
    recordImageAction('consumed', id, imageGrant);
  }
  const turn = `turn-${backend.events.length + 1}`;
  const scenario = new URLSearchParams(location.search);
  const resultFixture = scenario.has('turn-failure');
  const receipt = { session: backend.sessions.find(session => session.session_id === id)!, request_id: request, turn_id: turn, ...(resultFixture ? { provider_request_id: `provider-${request}` } : {}) };
  backend.receipts[request] = receipt; append(id, 'turn.started', turn); append(id, 'message.user', turn, content, { ...(imageGrant ? { image_count: 1 } : {}), ...(resultFixture ? { request_id: `provider-${request}` } : {}) });
  const harnessIdle = new URLSearchParams(location.search).get('harness-idle');
  if (receipt.session.runtime_provider === 'acp.deepseek-harness' && harnessIdle) {
    const outcome = harnessIdle === 'unknown' ? 'unknown' : 'authentication_required';
    append(id, 'turn.failed', turn, '', { outcome });
    return receipt;
  }
  if (resultFixture) {
    if (!scenario.has('text-failure')) {
      append(id, 'message.assistant', turn, '[结果文件](src/result%20file.md#L12) · [已删除](src/deleted.md) · [越界](../private.md) · [协议](file:///C:/private.md) · [网络](https://example.invalid/docs)');
      append(id, 'tool.completed', turn, '', { activity_id: 'result-edit', outcome: 'succeeded', review: {
        version: 1, kind: 'file_edit', origin: 'native_tool_result', path: 'src/edited.md', fragments: [{ old_text: 'before', new_text: 'after' }], truncated: false,
      } });
    }
    append(id, 'turn.failed', turn, '', { outcome: 'failed' });
    return receipt;
  }
  if ((receipt.session.runtime_provider === 'personal.claude' && new URLSearchParams(location.search).has('claude-auth-error'))
    || (receipt.session.runtime_provider === 'acp.deepseek-harness' && new URLSearchParams(location.search).has('harness-auth-error'))) {
    append(id, 'turn.failed', turn, '', { outcome: 'authentication_required' });
    return receipt;
  }
  if (new URLSearchParams(location.search).has('plain-answer')) {
    append(id, 'message.assistant', turn, '这是可以重新生成的文字回复。');
    append(id, 'turn.completed', turn);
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
  backend.interrupted.push(turn); save();
  if (new URLSearchParams(location.search).has('stop-confirmation-pending')) {
    window.addEventListener('fixture-confirm-stop', () => append(id, 'turn.canceled', turn), { once: true });
  } else append(id, 'turn.canceled', turn);
  return {};
};
managedSessions.reconcile = async () => ({});
managedSessions.request = async (id, reconcile) => {
  const params = new URLSearchParams(location.search);
  const calls = JSON.parse(sessionStorage.getItem('fixture-request-reads') || '[]');
  calls.push({ id, reconcile: Boolean(reconcile) }); sessionStorage.setItem('fixture-request-reads', JSON.stringify(calls));
  if (params.has('instance-create-uncertain') && sessionStorage.getItem('fixture-instance-receipt-visible') !== 'true') return { request: { request_id: id, state: 'indeterminate', payload: {} } };
  if (params.has('retry-delayed')) await new Promise<void>(resolve => window.addEventListener('fixture-settle-retry', () => resolve(), { once: true }));
  if (!reconcile && params.has('turn-failure') && !params.has('request-unconfirmed') && backend.receipts[id]) {
    const receipt = backend.receipts[id];
    return { request: { request_id: id, operation: 'send', state: 'accepted', payload: params.has('request-mismatch') ? { ...receipt, session: { ...receipt.session, session_id: 'managed:other' } } : receipt } };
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
  const workspaceTarget = target === 'home' ? null : target === 'extension' || target === 'missing'
    ? { kind: 'extension-workspace' as const, name: '扩展工作区', path }
    : { kind: 'project' as const, projectId: 'fixture-project', name: fixtureProjectName, path };
  return <div style={{ height: '100vh', display: 'flex', flexDirection: 'column', minHeight: 0 }}>
    {!new URLSearchParams(location.search).has('visual-only') ? <button type="button" onClick={() => { setChild(true); setRevision(value => value + 1); }}>打开指定子目录</button> : null}
    <BuiltinAiPage active workspaceTarget={workspaceTarget} workspaceRequestRevision={revision} />
  </div>;
}
function ConversationShellFixture() {
  const [page, setPage] = useState<PageKey>(new URLSearchParams(location.search).has('workspace-entry') ? 'workspaces' : 'builtin-ai');
  const [target, setTarget] = useState({ kind: 'project' as const, projectId: 'fixture-project', name: fixtureProjectName, path: fixturePaths[0].path });
  const [revision, setRevision] = useState(1);
  const navigate = (target: NavigationTarget) => setPage(typeof target === 'string' ? target : target.page);
  return <ConfirmProvider>
    <Shell currentPage={page} approvalCount={0} workflowApprovalCount={0} identity={null} dashboardEnabled={false} agentVersion="fixture"
      updateBusy={false} currentTask={null} activeRunCount={0} activeRun={null}
      quickPluginViews={[{ plugin_id: 'fixture', view_id: 'tools', plugin_name: '示例工具', title: '打开示例', icon: 'wrench' } as never]}
      onNavigate={navigate} onOpenBuiltinAi={() => navigate('builtin-ai')} onOpenDashboard={() => navigate('dashboard')}
      onOpenSettings={() => navigate('settings')} onOpenPluginView={() => {}} onCheckUpdate={() => {}} onOpenAgentDirectory={() => {}} onQuit={() => {}}>
      <div className={`builtin-ai-page-host ${page === 'builtin-ai' ? 'active' : 'inactive'}`} aria-hidden={page !== 'builtin-ai'}>
        <BuiltinAiPage active={page === 'builtin-ai'} workspaceRequestRevision={revision} workspaceTarget={target} onManageProject={() => navigate('workspaces')} />
      </div>
      {page === 'workspaces' && new URLSearchParams(location.search).has('workspace-entry') ? <WorkspaceRegistryPage initialProjectId={target.projectId} onOpenConversation={(project, path) => {
        setTarget({ kind: 'project', projectId: project.id, name: project.name, path: path || '' });
        setRevision(value => value + 1); navigate('builtin-ai');
      }} /> : page === 'builtin-ai' ? null : <h1>普通页面</h1>}
    </Shell>
  </ConfirmProvider>;
}
const workspaceEntry = new URLSearchParams(location.search).has('workspace-entry');
createRoot(document.getElementById('root')!).render(new URLSearchParams(location.search).has('shell-entry') || workspaceEntry ? <ConversationShellFixture /> : new URLSearchParams(location.search).has('unified-entry') ? <UnifiedAiFixture /> :
<main className="workspace-registry" style={{ height: 'calc(100vh - 32px)', minHeight: 0, display: 'flex', padding: '16px', overflow: 'hidden' }}>
  {new URLSearchParams(location.search).has('ai-entry')
    ? <ProjectAiFixture />
    : <WorkspaceConversationPanel projectId="fixture-project" includeChildren={false} paths={fixturePaths} onRevealResult={new URLSearchParams(location.search).has('result-actions') ? revealResult : undefined} />}
</main>);
