import '../../src/desktopBootstrap';
import { useGlobalSearchShortcut } from '/src/search/useGlobalSearchShortcut';
// Browser-only UI fixture. Never used as production or native-runtime evidence.
import { createRoot } from 'react-dom/client';
import { useConversationAutoArchive } from '../../src/pages/useConversationAutoArchive';
import { useEffect, useState } from 'react';
import '../../styles.css';
import imageRecoveryPreview from '../../../docs/ui-reviews/conversation-v03/sample-build.png?inline';
import { ConfirmProvider } from '../../src/components/ConfirmDialog';
import { Shell } from '../../src/components/Shell';
import type { NavigationTarget, PageKey } from '../../src/types';
import { BuiltinAiPage } from '../../src/pages/BuiltinAiPage';
import { BuiltinAiProjectConversations } from '../../src/pages/BuiltinAiProjectConversations';
import { WorkspaceConversationPanel } from '../../src/pages/WorkspaceConversationPanel';
import { WorkspaceRegistryPage } from '../../src/pages/WorkspaceRegistryPage';
import { WorkPage } from '../../src/pages/WorkPage';
import { agentApi, type BuiltinAiWorkspaceTarget } from '../../src/services/agentApi';
import { managedSessions, type ManagedCatalog, type ManagedEvent, type ManagedExecutorRecord, type ManagedInboxItem, type ManagedMessageMatch, type ManagedServiceRoute, type ManagedPreview, type ManagedReceipt, type ManagedSession, type ManagedStatus } from '../../src/services/managedSessions';
import { managedConversation } from '../../src/pages/managedConversationModel';
import { seedWorkItemDraft } from '../../src/pages/workItemConversation';
import { conversationHandoff } from '../../src/pages/composeConversationHandoff';
import type { ConversationWorkSnapshot } from '../../src/work/conversationActions';

import { mockConversationMissions } from './conversation-mission.js';
agentApi.conversationMissions = async () => [];
if (new URLSearchParams(location.search).has('mission-handoff')) mockConversationMissions();
const storage = 'managed-conversation-browser-backend';
const queueEnabled = new URLSearchParams(location.search).has('queue');
const sendRecovery = new URLSearchParams(location.search).get('send-recovery');
const isV03 = new URLSearchParams(location.search).has('v03');
const workspacePreview = new URLSearchParams(location.search).has('workspace-preview');
const livePreview = new URLSearchParams(location.search).has('live-preview');
const conversationServicePreview = new URLSearchParams(location.search).has('conversation-service');
const workBuddyServicePreview = new URLSearchParams(location.search).has('workbuddy-service');
const streamTiming = new URLSearchParams(location.search).get('stream-timing');
const approvalPreview = new URLSearchParams(location.search).has('approval-preview');
const sideChatPreview = new URLSearchParams(location.search).has('side-chat');
const nativeForkPreview = new URLSearchParams(location.search).has('native-fork');
const nativeRevertPreview = new URLSearchParams(location.search).has('native-revert');
const acpCommandsPreview = new URLSearchParams(location.search).has('acp-commands');
const contextStress = new URLSearchParams(location.search).has('context-stress');
const fixtureProjectName = contextStress ? '项目看板 · 跨团队交付与版本管理 · 需要完整保留的长项目名称' : workspacePreview || new URLSearchParams(location.search).has('alignment-project') ? '项目看板' : isV03 ? 'HiMind-Agent' : '项目会话夹具';
type Backend = { sessions: ManagedSession[]; events: ManagedEvent[]; receipts: Record<string, ManagedReceipt>; interrupted: string[]; inbox?: ManagedInboxItem[]; pauses?: Record<string, string>; executionAccess?: Record<string, string>; runtimeInstances?: Record<string, string>; organization?: Record<string, { title?: string; pinned?: boolean; archived?: boolean; deleted?: boolean; completed?: boolean; updated_at?: string }>; sideChats?: Record<string, string>; branches?: Record<string, string> };
const backend: Backend = JSON.parse(localStorage.getItem(storage) || 'null') || { sessions: [], events: [], receipts: {}, interrupted: [] };
const previews = new Map<string, ManagedPreview>();
const uiPolishSample = new URLSearchParams(location.search).has('ui-polish');
if (new URLSearchParams(location.search).has('native-extensions')) {
  const portable = { id: '1'.repeat(64), name: 'work-log', display_name: '工作日志助手', description: '将对话整理为工作日志',
    scope: 'admin', source: 'HiMind Skill Store', version: '0.9.2', delivery: 'guidance' } as const;
  const native = { ...portable, id: '2'.repeat(64), display_name: '原生同名技能', scope: 'repo', source: '项目原生目录', delivery: 'native' } as const;
  managedSessions.skills = async scope => uiPolishSample
    ? Array.from({ length: 24 }, (_, index) => ({ ...portable, id: String(index + 4).padStart(64, '0'),
      display_name: index ? `项目技能 ${index}` : '长技能名称'.repeat(25), description: 'C:/fixture/' + 'long-project-path-'.repeat(25) }))
    : scope.runtime_provider === 'personal.codex' ? [native, portable] : [portable];
  managedSessions.referenceSkill = async (_, id) => ({ id, name: 'work-log', revision: '3'.repeat(64),
    ...(id === portable.id ? { package: { id: 'com.himind.skill.work-log', version: '0.9.2' } } : {}) });
  const source = 'plugin:com.himind.work-log';
  managedSessions.capabilities = async () => ['work-log.entry.upsert', 'work-log.entry.read', 'work-log.entry.delete'].map((id, index) => ({
    id, source, name: ['保存工作日志', '读回工作日志', '删除工作日志'][index], description: '', version: '0.33.2',
    revision: '4'.repeat(64), risk: index === 1 ? 'read_only' : 'local_write', approval_required: index === 0, allowed: index !== 2, schema: {},
  }));
  managedSessions.invokeCapability = async (_, capability, request_id, args) => {
    const entry = { entry_id: 'isolated-fixture-log', date: args.date, title: '隔离测试日志' };
    return { capability_id: capability.id, source, version: capability.version, request_id, state: 'executed',
      result: { entries: [entry] } };
  };
}
const timingStreams = new Map<string, { id: string; size: number }>();
const rejected = new Set<string>();
if (new URLSearchParams(location.search).has('conversation-tools')) {
  let probeCount = 0;
  managedSessions.conversationTools = async () => ({
    state:'loaded', workspace: uiPolishSample ? 'C:/fixture/' + 'long-project-path-'.repeat(25) : 'C:/fixture/dashboard-web', executor:{ instance:'personal.codex', version:'0.150.1' },
    native_permission:'native', skills_observed:true, mcp_observed:true, registered_observed:true,
    skills:[{ name:'项目核对', scope:'repo', version:'1.2.0', source:'HiMind', discovery:'discovered', dependencies:['fixture-mcp'] },
      ...(uiPolishSample ? Array.from({ length: 24 }, (_, index) => ({ name: index === 12 ? '未发现的诊断技能' : `技能 ${index}`,
        scope: 'repo', source: 'C:/fixture/' + 'long-source-'.repeat(26), discovery: index === 12 ? 'missing' as const : 'discovered' as const, dependencies: [] })) : [])],
    servers:[{ name:'himind-agent-development', registration:'reported', state:'connected', tools:6 }],
    downstream:[{ id:'fixture-mcp', name:'项目工具', enabled:true, permission:'managed_approval' }],
  });
  managedSessions.probeConversationTool = async (_, id) => {
    const connected = ++probeCount > 1;
    return { id, state:connected ? 'connected' : 'failed', tool_count:connected ? 1 : 0, observed_at:'2026-12-03T12:00:00Z' };
  };
}
if (conversationServicePreview) {
  const groups = ['primary', 'backup'].map(id => ({ id, name: id, models: ['shared-model'], protocol: 'openai-responses', codex_compatible: true }));
  managedSessions.serviceCatalog = async id => {
    const selected: ManagedServiceRoute | null = JSON.parse(localStorage.getItem('fixture-route:' + id) || 'null');
    return { groups, selected, accepted: null, pending: Boolean(selected), supported: true, selection_available: true };
  };
  managedSessions.selectService = async (id, service_id, model_id) => {
    const route = service_id && model_id ? { service_id, model_id, protocol: 'openai-responses', revision: 'test' } : null;
    localStorage.setItem('fixture-route:' + id, JSON.stringify(route));
    return { selected: route, accepted: null, pending: Boolean(route) };
  };
  managedSessions.onServiceDirectoryChange = async () => () => {};
  agentApi.openSettingsWindow = async (_, _section, _tab, aiTab, field) => {
    sessionStorage.setItem('fixture-service-settings', JSON.stringify({ aiTab, field }));
  };
}
if (workBuddyServicePreview) {
  agentApi.conversationExecutors = async () => [
    { provider_id: 'personal.codex', state: 'installed' },
    { provider_id: 'acp.workbuddy', state: 'sign_in', registered_service_available: true },
  ];
  const groups = ['primary', 'backup', 'responses'].map(id => ({
    id, name: id, models: ['shared-model'], protocol: id === 'responses' ? 'openai-responses' : 'openai-chat',
    codex_compatible: true, compatible: id !== 'responses', revision: 'test',
  }));
  const catalog = (selected: ManagedServiceRoute | null) => ({
    groups, selected, accepted: null, pending: Boolean(selected), supported: true, selection_available: true,
  });
  managedSessions.workBuddyDraftServices = async (service_id, model_id) =>
    catalog(service_id && model_id ? { service_id, model_id, protocol: 'openai-chat', revision: 'test' } : null);
  managedSessions.serviceCatalog = async id => catalog(JSON.parse(sessionStorage.getItem('fixture-workbuddy-route:' + id) || 'null'));
  managedSessions.onServiceDirectoryChange = async () => () => {};
}
const imageStorage = 'fixture-unsent-image-drafts';
type ImageDraft = Awaited<ReturnType<typeof managedSessions.pasteImage>> & { session: string };
const imageDrafts: Record<string, ImageDraft> = JSON.parse(sessionStorage.getItem(imageStorage) || '{}');
const pastedImages = new Map(Object.values(imageDrafts).map(image => [image.id, image.session]));
function rememberFixtureImage(session: string, grant: Omit<ImageDraft, 'session'>) {
  pastedImages.set(grant.id, session);
  imageDrafts[grant.id] = { ...grant, session };
  sessionStorage.setItem(imageStorage, JSON.stringify(imageDrafts));
  return grant;
}
function forgetFixtureImage(id: string) {
  pastedImages.delete(id);
  delete imageDrafts[id];
  sessionStorage.setItem(imageStorage, JSON.stringify(imageDrafts));
}
managedSessions.listDraftImages = async session => ({
  images: Object.values(imageDrafts).filter(image => image.session === session),
});
function recordImageAction(action: 'issued' | 'consumed' | 'released' | 'replaced', session: string, grant: string) {
  const actions = JSON.parse(sessionStorage.getItem('fixture-v03-image-actions') || '[]');
  sessionStorage.setItem('fixture-v03-image-actions', JSON.stringify([...actions, { action, session, grant }]));
}
function save() { localStorage.setItem(storage, JSON.stringify(backend)); }
function append(session: string, type: string, turn: string, content = '', payload: ManagedEvent['event']['payload'] = {}) {
  const sequence = backend.events.filter(event => event.session_id === session).length + 1;
  const owner = backend.sessions.find(item => item.session_id === session);
  backend.events.push({ session_id: session, sequence, observed_at: '1794981081', event: { runtime_provider: owner?.runtime_provider, provider_session_id: owner?.provider_session_id, provider_event_id: `${session}-${sequence}`, event_type: type, turn_id: turn, payload: { content, ...payload } } }); save();
  if (livePreview) window.dispatchEvent(new CustomEvent('fixture-conversation-changed', { detail: session }));
}
if (acpCommandsPreview) {
  const sessionId = 'managed:acp-command-preview';
  if (!backend.sessions.some(session => session.session_id === sessionId)) {
    backend.sessions.unshift({ session_id: sessionId, runtime_provider: 'acp.opencode',
      workspace_ref: 'C:/fixture/dashboard-web', project_id: 'fixture-project', provider_session_id: 'acp-command-preview' });
    (backend.organization ||= {})[sessionId] = { title: 'OpenCode 原生指令' };
    save();
  }
  managedSessions.acpCommands = async session => session === sessionId
    ? [{ name: 'summarize', description: '整理当前工作', argument_hint: '主题', revision: '1'.repeat(64) },
      { name: 'review', description: '生成审阅摘要', revision: '2'.repeat(64) }] : [];
  managedSessions.runAcpCommand = async (session, request, content, revision) => {
    if (session !== sessionId) throw new Error('SESSION_COMMAND_UNSUPPORTED');
    if (fixtureTurn(session).active_turn) throw new Error('SESSION_COMMAND_BUSY');
    const previous = backend.receipts[request];
    if (previous) return previous;
    const item: ManagedInboxItem = { inbox_id: (backend.inbox?.length ?? 0) + 1, item_id: 'acp-' + request,
      request_id: request, session_id: session, content, native_command: 'acp', editable: false,
      state: 'queued', revision: 1, created_at: 1, updated_at: 1 };
    (backend.inbox ||= []).push(item);
    const receipt: ManagedReceipt = { session: backend.sessions.find(row => row.session_id === session)!,
      request_id: request, delivery_state: 'queued', inbox_item: { ...item } };
    backend.receipts[request] = receipt;
    save();
    window.setTimeout(() => {
      if (sessionStorage.getItem('fixture-acp-command-withdrawn') === revision) {
        item.state = 'failed';
        item.command_error = 'SESSION_COMMAND_STALE';
        (backend.pauses ||= {})[session] = 'failed';
        save();
        window.dispatchEvent(new CustomEvent('fixture-conversation-changed', { detail: session }));
        return;
      }
      item.state = 'completed';
      const turn = 'acp-turn-' + item.inbox_id;
      append(session, 'turn.started', turn);
      append(session, 'message.user', turn, content);
      append(session, 'message.assistant', turn, '已运行执行器原生指令。');
      append(session, 'turn.completed', turn);
    }, 150);
    return receipt;
  };
}
function fixtureInbox(id: string) {
  const items = (backend.inbox || []).filter(item => item.session_id === id &&
    (['queued', 'dispatching', 'delivery_unknown', 'failed'].includes(item.state) || item.native_command === 'compact' && item.state === 'accepted'));
  const unknown = items.find(item => item.state === 'delivery_unknown');
  return { items, paused_reason: backend.pauses?.[id], active_item_id: unknown?.item_id };
}
window.addEventListener('fixture-seed-failed-attachment', () => {
  const session = backend.sessions.find(item => item.session_id === 'managed:workspace-preview');
  if (!session) return;
  const inbox = backend.inbox ||= [];
  inbox.push({ inbox_id: 900, item_id: 'failed-image-recovery', session_id: session.session_id,
    request_id: 'failed-image-request', content: '检查刚才选的截图', editable: false, had_attachments: true,
    state: 'failed', revision: 1, created_at: 1, updated_at: 1 });
  save();
  window.dispatchEvent(new CustomEvent('fixture-conversation-changed', { detail: session.session_id }));
});
function advanceFixtureInbox(id: string) {
  if (!queueEnabled || fixtureTurn(id).active_turn || backend.pauses?.[id]) return;
  if (fixtureInbox(id).items.some(item => item.steer_request_id)) return;
  if (fixtureInbox(id).items.some(item => item.native_command === 'compact' && item.state === 'accepted')) return;
  const item = fixtureInbox(id).items.find(row => row.state === 'queued');
  if (!item) return;
  item.state = 'accepted';
  item.turn_id = 'queue-turn-' + item.inbox_id;
  backend.receipts[item.request_id] = { session: backend.sessions.find(session => session.session_id === id)!, request_id: item.request_id, provider_request_id: 'queue-provider-' + item.request_id, turn_id: item.turn_id, delivery_state: 'accepted' };
  append(id, 'turn.started', item.turn_id);
  append(id, 'message.user', item.turn_id, item.content, { request_id: 'queue-provider-' + item.request_id, image_count: item.image_count });
  if (sendRecovery && item.model_id === 'gpt-6-luna') {
    item.state = 'failed';
    (backend.pauses ||= {})[id] = 'failed';
    append(id, 'turn.failed', item.turn_id, '', {
      outcome: 'failed', failure: { kind: 'model_unavailable', http_status: 404, model: 'gpt-6-luna' },
    });
  } else if (sendRecovery) {
    item.state = 'completed';
    append(id, 'message.assistant', item.turn_id, '原对话已继续。');
    append(id, 'turn.completed', item.turn_id);
  }
}
window.addEventListener('fixture-compact-complete', () => {
  const item = backend.inbox?.find(row => row.native_command === 'compact' && row.state === 'accepted');
  if (!item) return;
  item.state = 'completed';
  const id = item.session_id, turn = `compact-turn-${item.inbox_id}`;
  append(id, 'turn.started', turn);
  append(id, 'context.compaction.completed', turn);
  append(id, 'turn.completed', turn);
  advanceFixtureInbox(id);
});
window.addEventListener('fixture-queue-complete', () => {
  const id = backend.sessions[0]?.session_id;
  if (!id) return;
  const turn = fixtureTurn(id).active_turn;
  if (turn) append(id, 'turn.completed', turn);
  advanceFixtureInbox(id);
});
window.addEventListener('fixture-queue-unknown', () => {
  const id = backend.sessions[0]?.session_id;
  if (!id) return;
  const item = fixtureInbox(id).items.find(row => row.state === 'queued');
  if (!item) return;
  item.state = 'delivery_unknown';
  (backend.pauses ||= {})[id] = 'delivery_unknown';
  save();
});
window.addEventListener('fixture-seed-long-inbox', () => {
  const session = backend.sessions[0]?.session_id;
  if (!session) return;
  const items = backend.inbox ||= [];
  for (let index = 1; index <= 24; index++) {
    const id = 1000 + index;
    const state = index === 24 ? 'delivery_unknown' : index === 23 ? 'failed' : 'queued';
    items.push({ inbox_id: id, item_id: `long-inbox-${id}`, session_id: session,
      request_id: `long-inbox-request-${id}`, content: `待处理样本 ${index}`, editable: state === 'queued',
      state, revision: 1, created_at: id, updated_at: id });
  }
  (backend.pauses ||= {})[session] = 'delivery_unknown';
  save();
  window.dispatchEvent(new CustomEvent('fixture-conversation-changed', { detail: session }));
});
agentApi.startBuiltinAiSession = async () => { sessionStorage.setItem('fixture-retired-start-called', 'true'); throw new Error('Retired transport must never start'); };
agentApi.openExternalUrl = async url => { sessionStorage.setItem('fixture-opened-external-url', url); };
agentApi.listWorkspaceCandidates = async () => ({ candidates: [] });
agentApi.listWorkspaceSessionHistory = async () => {
  sessionStorage.setItem('fixture-external-history-read', 'true');
  return { sessions: [], total: 0, sources: [] };
};
if (new URLSearchParams(location.search).has('executor-onboarding')) {
  let state: 'missing' | 'sign_in' | 'check_account' | 'ready' = 'missing';
  agentApi.conversationExecutors = async () => [
    { provider_id: 'personal.codex', state: 'installed' },
    { provider_id: 'acp.opencode', state: 'installed', source: 'desktop_update', version: '2.4.4',
      instances: [
        { instance_id: 'acp.opencode', label: 'OpenCode', state: 'installed', source: 'desktop_update',
          resolved_executable: 'C:/OpenCode/2.4.4-x64/opencode-cli.exe', configured_executable: 'C:/Old/OpenCode/2.2.7-x64/opencode-cli.exe' },
        { instance_id: 'acp.fixed', label: '固定版本', state: 'disabled' },
      ],
    },
    { provider_id: 'acp.workbuddy', state },
  ];
  agentApi.setupWorkBuddy = async action => {
    const previous = JSON.parse(sessionStorage.getItem('fixture-executor-setup') || '[]');
    sessionStorage.setItem('fixture-executor-setup', JSON.stringify([...previous, action]));
    state = action === 'install' ? 'sign_in' : action === 'login' ? 'check_account' : 'ready';
    return { provider_id: 'acp.workbuddy', state };
  };
}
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
if (new URLSearchParams(location.search).has('antigravity')) {
  const params = new URLSearchParams(location.search);
  agentApi.conversationExecutors = async () => [{ provider_id: 'acp.antigravity', state: params.has('missing') ? 'missing' : 'installed', source: 'local' }];
}
agentApi.probeAcpRuntimeProfile = async () => { sessionStorage.setItem('fixture-unexpected-probe', 'true'); throw new Error('Passive selection must never probe'); };
const fixturePaths = [{ id: 'fixture-path', project_id: 'fixture-project', path: contextStress ? 'C:/工作区/跨团队交付/版本管理/包含很长名称的子目录/dashboard-web' : workspacePreview ? 'C:/fixture/dashboard-web' : 'C:/fixture/项目目录', role: 'root', source: 'fixture', confidence: 'verified', created_at: '1' }];
if (contextStress) fixturePaths.push({ ...fixturePaths[0], id: 'fixture-second-path', path: 'C:/工作区/跨团队交付/另一个工作目录' });
if (workspacePreview && !backend.sessions.some(session => session.session_id === 'managed:workspace-preview')) {
  const session_id = 'managed:workspace-preview';
  const turn = session_id + ':release';
  backend.sessions.unshift({ session_id, runtime_provider: 'personal.codex', workspace_ref: fixturePaths[0].path, project_id: 'fixture-project', provider_session_id: 'workspace-preview' });
  backend.organization = { ...backend.organization, [session_id]: { title: '发布前检查' } };
  append(session_id, 'message.user', turn, '先核对发布配置，准备构建前检查。');
  append(session_id, 'turn.started', turn);
  for (const label of ['读取发布配置', '核对构建目标']) {
    append(session_id, 'tool.completed', turn, '', { label, outcome: 'succeeded' });
  }
  append(session_id, 'tool.completed', turn, '', { label: '更新构建检查', outcome: 'succeeded', review: {
    version: 1, kind: 'native_patch', origin: 'codex', truncated: false, changes: [
      { path: 'scripts/verify-release.mjs', operation: 'update', diff: '@@ -1 +1,2 @@\n await verifyBuild();\n+await verifyArtifacts();' },
      { path: 'config/release.json', operation: 'update', diff: '@@ -1,3 +1,3 @@\n {\n-  "verifyArtifacts": false\n+  "verifyArtifacts": true\n }' },
    ],
  } });
  append(session_id, 'message.assistant', turn, '构建检查已更新。发布前还需跑一次应用构建并核对安装包清单。');
  append(session_id, 'turn.completed', turn);
  localStorage.setItem('workspace-conversation-ui.v1:fixture-project', JSON.stringify({
    version: 1, selectedSessionId: session_id, drafts: {}, reading: {},
  }));
  if (sendRecovery) {
    (backend.executionAccess ||= {})[session_id] = 'full_access';
    const item: ManagedInboxItem = { inbox_id: 1, item_id: 'previous-attempt', session_id,
      request_id: 'previous-request', content: '等待恢复的消息', editable: true,
      state: sendRecovery === 'unknown' ? 'delivery_unknown' : 'failed',
      revision: 1, created_at: 1, updated_at: 1 };
    if (item.state === 'failed') item.delivery_error = 'CODEX_THREAD_UNAVAILABLE';
    if (sendRecovery === 'image') {
      item.editable = false;
      item.had_attachments = true;
      item.image_recoverable = true;
      item.delivery_error = 'CODEX_IMAGE_INPUT_UNSUPPORTED';
    }
    (backend.inbox ||= []).push(item);
    (backend.pauses ||= {})[session_id] = item.state === 'failed' ? 'failed' : 'delivery_unknown';
    if (sendRecovery === 'fifo') backend.inbox.push({
      ...item, inbox_id: 2, item_id: 'previous-queued', request_id: 'previous-queued-request',
      content: '更早排队的消息', state: 'queued', delivery_error: undefined,
    });
    save();
  }
}
if (workspacePreview && !backend.sessions.some(session => session.session_id === 'managed:workspace-preview-followup')) {
  const session_id = 'managed:workspace-preview-followup';
  backend.sessions.push({ session_id, runtime_provider: 'personal.codex', workspace_ref: fixturePaths[0].path,
    project_id: 'fixture-project', provider_session_id: 'workspace-preview-followup' });
  backend.organization = { ...backend.organization, [session_id]: { title: '优化项目筛选体验' } };
  append(session_id, 'message.user', session_id, '检查项目列表里的筛选条件。');
  append(session_id, 'message.assistant', session_id, '先确认当前筛选规则，再核对切换项目后是否保留用户选择。');
  append(session_id, 'turn.completed', session_id);
}
if (new URLSearchParams(location.search).has('reading-polish')) {
  const session = 'managed:workspace-preview';
  if (!backend.events.some(row => row.event.turn_id === 'reading-polish-1')) {
    for (let i = 1; i <= 90; i++) {
      const turn = 'reading-polish-' + i;
      append(session, 'message.user', turn, `阅读回归 ${String(i).padStart(3, '0')}`);
      append(session, 'message.assistant', turn, '这一条用于验证滚动位置、历史定位和最新消息跟随。\n\n' + '保留工作区和草稿，向上阅读时不跳回底部。'.repeat(5));
      if (i === 1 && new URLSearchParams(location.search).has('result-nav')) {
        const message_sequence = backend.events.at(-1)!.sequence;
        append(session, 'host.workflow_artifact', turn, '', { message_sequence,
          artifact: { name: '历史验收记录.md', sha256: 'a'.repeat(64), workflow_id: 'fixture-workflow',
            run_id: 'fixture-run', artifact_id: 'fixture-artifact', updated_at: '1794981081' } });
        backend.events.at(-1)!.event.provider_event_id = 'host:workflow-artifact:' + 'b'.repeat(64);
        append(session, 'host.workflow_artifact', turn + '-mismatch', '', { message_sequence,
          artifact: { name: '来源轮次不符.md', sha256: 'c'.repeat(64), workflow_id: 'fixture-workflow',
            run_id: 'fixture-run', artifact_id: 'invalid-artifact', updated_at: '1794981081' } });
        backend.events.at(-1)!.event.provider_event_id = 'host:workflow-artifact:' + 'd'.repeat(64);
        save();
      }
      append(session, 'turn.completed', turn);
    }
  }
  window.addEventListener('fixture-polish-message', () => {
    const turn = 'reading-incoming-' + Date.now();
    append(session, 'message.assistant', turn, '新增消息：验证阅读历史时保持位置，以及回到底部后重新跟随。');
    append(session, 'turn.completed', turn);
    window.dispatchEvent(new CustomEvent('fixture-conversation-changed', { detail: session }));
  });
  if (new URLSearchParams(location.search).has('conversation-timing')) {
    const native = backend.sessions.find(row => row.session_id === session)!;
    const nativeEvent = (kind: string, turn: string, content: string, time?: number, payload: ManagedEvent['event']['payload'] = {}, segment = native.provider_session_id) => {
      append(session, kind, turn, content, payload);
      Object.assign(backend.events.at(-1)!.event, { runtime_provider: 'personal.codex', provider_session_id: segment, occurred_at_ms: time });
      save();
    };
    const current = Date.now();
    const yesterday = new Date(current);
    yesterday.setDate(yesterday.getDate() - 1);
    yesterday.setHours(14, 32, 12, 0);
    const past = yesterday.getTime();
    nativeEvent('host.service.switched', '', '');
    nativeEvent('turn.started', 'time-tools', '', past - 50_000);
    nativeEvent('message.user', 'time-tools', '昨日带工具的提问', past);
    for (const step of ['搜索线索', '读取结果']) {
      nativeEvent('tool.started', 'time-tools', '', undefined, { activity_id: step, label: step });
      nativeEvent('tool.completed', 'time-tools', '', undefined, { activity_id: step, label: step, outcome: 'succeeded' });
    }
    nativeEvent('message.assistant', 'time-tools', '昨日带工具的回复 [验证记录](https://example.invalid/long-path)\n\n~~~bash\necho internal-tool-trace\n~~~', past - 2000);
    nativeEvent('turn.completed', 'time-tools', '', past - 2000, { outcome:'succeeded', turn_duration_ms:48_000 });
    nativeEvent('turn.started', 'time-short', '', current - 3000);
    nativeEvent('message.user', 'time-short', '今日的短问答', current - 2800);
    nativeEvent('message.assistant', 'time-short', '简短的回复', current - 1000);
    nativeEvent('turn.completed', 'time-short', '', current - 500, { outcome:'succeeded', turn_duration_ms:2500 });
    nativeEvent('turn.started', 'time-invalid', '', past, {}, 'foreign-native-segment');
    nativeEvent('message.assistant', 'time-invalid', '起点不属于这个执行段');
    nativeEvent('turn.completed', 'time-invalid', '', past + 90_000);
    nativeEvent('message.user', 'time-nearby', '同一分钟的后续提问', current - 2800);
    nativeEvent('tool.started', 'time-nearby', '', undefined, { activity_id: 'single-command', label: '检查摘要' });
    nativeEvent('tool.completed', 'time-nearby', '', undefined, { activity_id: 'single-command', outcome: 'succeeded',
      review: { version: 1, kind: 'command_result', origin: 'codex', command: 'status', cwd: '.', output: '单步检查通过', exit_code: 0, truncated: false } });
    nativeEvent('tool.completed', 'time-nearby', '', undefined, { activity_id: 'failed-command', outcome: 'failed',
      review: { version: 1, kind: 'command_result', origin: 'codex', command: 'status', cwd: '.', output: '单步检查失败', exit_code: 7, truncated: false } });
    nativeEvent('turn.completed', 'time-nearby', '');
    nativeEvent('turn.started', 'time-active', '', current - 48_000);
    nativeEvent('message.user', 'time-active', '当前轮仍在运行', current - 47_000);
    window.addEventListener('fixture-stop-timing', () => {
      nativeEvent('turn.canceled', 'time-active', '', current + 1000, { outcome:'canceled', turn_duration_ms:49_000 });
    }, { once:true });
  }
}
if (nativeForkPreview && !sessionStorage.getItem('fixture-applied-revert') && !backend.events.some(row => row.event.turn_id === 'fixture-later-native-turn')) {
  const session = 'managed:workspace-preview';
  append(session, 'turn.started', 'fixture-later-native-turn');
  append(session, 'message.user', 'fixture-later-native-turn', '验证撤回边界');
  append(session, 'message.assistant', 'fixture-later-native-turn', '只留在来源会话的后续回复');
  append(session, 'turn.completed', 'fixture-later-native-turn');
}
if (nativeRevertPreview) {
  managedSessions.revertConversation = async (id, request, turn) => {
    const saved = JSON.parse(sessionStorage.getItem('fixture-applied-revert') || 'null');
    if (saved && saved.request_id === request) return saved;
    if (!turn) throw new Error('SESSION_REQUEST_NOT_FOUND');
    const boundary = backend.events.find(row => row.session_id === id && row.event.turn_id === turn);
    if (!boundary) throw new Error('SESSION_REVERT_BOUNDARY_CHANGED');
    backend.events = backend.events.filter(row => row.session_id !== id || row.sequence < boundary.sequence);
    const receipt = { session_id: id, request_id: request, removed_count: 1 };
    sessionStorage.setItem('fixture-applied-revert', JSON.stringify(receipt));
    save();
    if (new URLSearchParams(location.search).has('revert-reply-lost')) throw new Error('SESSION_REVERT_OUTCOME_UNCERTAIN');
    return receipt;
  };
}
if (workspacePreview && livePreview && !new URLSearchParams(location.search).has('conversation-flow')
  && !sessionStorage.getItem('fixture-preview-interaction-seeded')) {
  const id = 'managed:workspace-preview';
  append(id, 'turn.started', 'preview-question');
  append(id, 'message.user', 'preview-question', '整理一份可以直接发给团队的发布检查单。');
  sessionStorage.setItem('fixture-preview-interaction-seeded', '1');
}
if (workspacePreview && livePreview && approvalPreview && !sessionStorage.getItem('fixture-preview-command-seeded')) {
  const id = 'managed:workspace-preview';
  append(id, 'turn.started', 'preview-command');
  append(id, 'message.user', 'preview-command', '检查当前工作区的 Git 状态。');
  sessionStorage.setItem('fixture-preview-command-seeded', '1');
}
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
if (workspacePreview) {
  const previewProjects = [
    { id: 'preview-release', name: '交付工具' },
    { id: 'preview-integrations', name: '集成测试' },
    { id: 'preview-design', name: '设计资料' },
  ];
  for (const project of previewProjects) {
    fixtureRegistry.projects.push({ ...project, aliases: [] } as never);
    fixtureRegistry.workspaces.push({ ...fixturePaths[0], id: `path:${project.id}`, project_id: project.id, path: `C:/fixture/${project.id}` });
  }
  const addPreviewThread = (id: string, title: string, updated_at: string, pinned = false) => {
    const session_id = `managed:${id}`;
    if (backend.sessions.some(session => session.session_id === session_id)) return;
    backend.sessions.push({ session_id, runtime_provider: 'personal.codex', workspace_ref: 'C:/fixture/preview-release',
      project_id: 'preview-release', provider_session_id: id });
    backend.organization ??= {};
    backend.organization[session_id] = { title, updated_at, pinned };
    append(session_id, 'message.user', `turn:${id}`, title);
    append(session_id, 'message.assistant', `turn:${id}`, `已整理「${title}」的检查记录。`);
    append(session_id, 'turn.completed', `turn:${id}`);
  };
  addPreviewThread('preview-release-notes', '整理安装包发布说明', '1794981079');
  addPreviewThread('preview-release-checklist', '部署回滚清单', '1794981078', true);
  if (new URLSearchParams(location.search).has('project-history-stress')) {
    for (let i = 1; i <= 101; i += 1) {
      addPreviewThread(`preview-release-build-${i}`, `交付构建记录 ${i}`, String(1794981100 + i));
    }
  }
  save();
}
const craftProjects = Number(new URLSearchParams(location.search).get('craft-projects') || 0);
if (workspacePreview && craftProjects) {
  for (let i = fixtureRegistry.projects.length; i < craftProjects; i++) fixtureRegistry.projects.push({ id: 'craft-project-' + i,
    name: '项目 ' + String(i).padStart(2, '0') + ' · 较长的中文项目名称', aliases: [], updated_at: String(i) } as never);
  for (let i = 0; i < (craftProjects >= 50 ? 32 : 8); i++) {
    const session_id = 'managed:craft-recent-' + i;
    if (backend.sessions.some(session => session.session_id === session_id)) continue;
    backend.sessions.push({ session_id, runtime_provider: 'personal.codex', workspace_ref: 'C:/fixture/preview-release',
      project_id: 'preview-release', provider_session_id: 'craft-recent-' + i });
    (backend.organization ||= {})[session_id] = { title: '最近工作记录 ' + i, updated_at: String(1794981200 + i) };
  }
  save();
}
if (new URLSearchParams(location.search).has('section-preview')) {
  fixtureRegistry.projects.push({ id: 'section-child', name: '视频流程', parent_id: 'fixture-project', aliases: [], updated_at: '9999999999' } as never);
  fixtureRegistry.workspaces.push({ ...fixturePaths[0], id: 'section-child-path', project_id: 'section-child', path: 'C:/fixture/video-flow' });
  if (!backend.sessions.some(session => session.session_id === 'managed:section-child')) {
    backend.sessions.push({ session_id: 'managed:section-child', runtime_provider: 'personal.codex', provider_session_id: 'section-child', project_id: 'section-child', workspace_ref: 'C:/fixture/video-flow' });
    (backend.organization ||= {})['managed:section-child'] = { title: '剪辑流程检查', updated_at: '1794981111' };
    append('managed:section-child', 'message.user', 'section-turn', '核对剪辑流程');
    append('managed:section-child', 'message.assistant', 'section-turn', '剪辑流程可用。');
    append('managed:section-child', 'turn.completed', 'section-turn');
    save();
  }
}
agentApi.pickWorkspaceDirectory = async () => ({ path: new URLSearchParams(location.search).has('registered-folder') ? fixturePaths[0].path + '/已有子目录' : 'C:/新目录/我的项目' });
agentApi.createScratchConversationWorkspace = async () => agentApi.upsertWorkspaceProject({
  name: '临时对话 1234abcd', initial_path: 'C:/fixture/conversation-workspaces/1234abcd1234abcd1234abcd1234abcd', create_only: true,
});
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
  return { ...fixtureRegistry, projects: [...fixtureRegistry.projects], workspaces: [...fixtureRegistry.workspaces], tree: fixtureRegistry.projects.map(project => ({ project, paths: fixtureRegistry.workspaces.filter(path => path.project_id === project.id), children: [] })) };
};
managedSessions.gitWorkspaces = async project => {
  if (!new URLSearchParams(location.search).has('git-workspaces') || project !== 'fixture-project') return { workspaces: [], incomplete: false };
  return { workspaces: [
    { path: fixturePaths[0].path, main: true, branch: 'trunk', external: false, locked: false, target_path: null, target_branch: null },
    { path: 'C:/fixture/linked-workspace', main: false, branch: 'feature/linked', external: true, locked: false, target_path: fixturePaths[0].path, target_branch: 'trunk' },
  ], incomplete: false };
};
managedSessions.gitWorkspaceStatus = async (_project, workspace) => {
  const calls = JSON.parse(sessionStorage.getItem('fixture-git-status-reads') || '[]');
  sessionStorage.setItem('fixture-git-status-reads', JSON.stringify([...calls, workspace]));
  return { has_local_changes: workspace !== fixturePaths[0].path && !new URLSearchParams(location.search).has('git-integration'),
    has_submodules: false, ahead: null, behind: null };
};
if (new URLSearchParams(location.search).has('git-integration')) {
  const tip = 'a'.repeat(40);
  const previous = 'b'.repeat(40);
  const target = 'c'.repeat(40);
  let integration: Awaited<ReturnType<typeof managedSessions.integrateGitWorkspace>> | null = null;
  managedSessions.reviewGitWorkspace = async (_project, _workspace, through) => ({
    source_head: tip, target_head: integration?.prepared ?? target,
    target_branch: 'trunk', target_path: fixturePaths[0].path, source_dirty: false, target_dirty: false,
    reviewed_commit: through || tip, source_commits: [tip, previous], truncated: false, pull_requests: true,
    diff: through ? 'diff for first change' : 'diff includes follow-up', integration,
  });
  managedSessions.integrateGitWorkspace = async (_project, _workspace, source_head, target_head, method, through_commit) => {
    sessionStorage.setItem('fixture-git-integration-call', JSON.stringify({ source_head, target_head, method, through_commit }));
    integration = { state: 'integrated', source_head, target_head, through_commit, prepared: 'd'.repeat(40), checkout: '' };
    return integration;
  };
  managedSessions.createWorkspacePullRequest = async (_project, _workspace, source_head, target_head, title) => {
    sessionStorage.setItem('fixture-git-pr-call', JSON.stringify({ source_head, target_head, title }));
    integration = { state: 'remote_open', source_head, target_head, prepared: null, checkout: '',
      pull_request: { number: 12, url: 'https://github.com/fixture/workspace/pull/12', repository: 'fixture/workspace' } };
    return integration;
  };
  managedSessions.refreshWorkspacePullRequest = async () => {
    if (!integration?.pull_request) throw new Error('PROJECT_GIT_PR_UNAVAILABLE');
    integration = { ...integration, state: 'remote_pending_sync', prepared: 'e'.repeat(40) };
    return integration;
  };
  managedSessions.synchronizeWorkspacePullRequest = async () => {
    if (integration?.state !== 'remote_pending_sync') throw new Error('PROJECT_GIT_PR_UNAVAILABLE');
    integration = { ...integration, state: 'integrated' };
    return integration;
  };
}
managedSessions.list = async input => {
  if (new URLSearchParams(location.search).has('section-preview')) {
    const calls = JSON.parse(sessionStorage.getItem('fixture-directory-reads') || '[]');
    sessionStorage.setItem('fixture-directory-reads', JSON.stringify([...calls, input]));
  }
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
    return [session.session_id, { title: organization?.title || backend.events.find(event => event.session_id === session.session_id && event.event.event_type === 'message.user')?.event.payload.content || null, created_at: '1794981081', updated_at: organization?.updated_at || '1794981081', custom_title: organization?.title || null, pinned: Boolean(organization?.pinned), archived: Boolean(organization?.archived), deleted: Boolean(organization?.deleted), completed: Boolean(organization?.completed) }];
  }));
  const sessions = backend.sessions.filter(session => {
    const summary = summaries[session.session_id];
    return (!input.project_id || session.project_id === input.project_id)
      && (!input.workspace_root || session.workspace_ref === input.workspace_root)
      && summary.deleted === Boolean(input.deleted)
      && (input.archived === undefined || summary.archived === input.archived)
      && (input.completed === undefined || summary.completed === input.completed)
      && (summary.title || '新对话').toLowerCase().includes((input.query || '').toLowerCase());
  }).sort((a, b) => Number(summaries[b.session_id].pinned) - Number(summaries[a.session_id].pinned)
    || Number(summaries[b.session_id].updated_at) - Number(summaries[a.session_id].updated_at));
  const offset = Number(input.cursor || 0);
  const page = sessions.slice(offset, offset + (input.limit ?? 100));
  return {
    sessions: page,
    total: sessions.length,
    summaries: Object.fromEntries(page.map(session => [session.session_id, summaries[session.session_id]])),
    next_cursor: offset + page.length < sessions.length ? String(offset + page.length) : null,
  };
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
  const lifecycle: string[] = JSON.parse(sessionStorage.getItem('fixture-model-lifecycle') || '[]');
  lifecycle.push('create'); sessionStorage.setItem('fixture-model-lifecycle', JSON.stringify(lifecycle));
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
  const terminal = events.findLast(row=>row.event.turn_id===turn && row.event.event_type===state.outcome)?.event.payload;
  const detail = terminal?.outcome;
  return { as_of_sequence: events.at(-1)?.sequence || 0, active_turn: state.activeTurn, outcome: state.outcome, turn_id: turn,
    outcome_detail: detail === 'unknown' || detail === 'authentication_required' ? detail : null, failure: terminal?.failure };
}
function fixtureAccess(id: string) {
  const provider = backend.sessions.find(session => session.session_id === id)?.runtime_provider;
  return backend.executionAccess?.[id] ?? (provider === 'personal.claude' ? 'selected_workspace_files'
    : provider === 'acp.deepseek-harness' || provider === 'acp.opencode' ? 'read_only' : 'text_suggestions');
}
function fixtureExecutor(id: string): ManagedExecutorRecord | undefined {
  const params = new URLSearchParams(location.search);
  const state = params.get('executor-record');
  if (!state && !params.has('instance-selection') && !acpCommandsPreview) return undefined;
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
const workspaceFiles = new Map([
  ['README.md', '# 项目看板\n\n发布前运行构建验证，并核对安装包清单。'],
  ['config/release.json', '{\n  "verifyArtifacts": true\n}'],
  ['scripts/verify-release.mjs', 'await verifyBuild();\nawait verifyArtifacts();\n'],
  ['src/draft.md', '# 工作区草稿\n'],
  ['src/result file.md', Array.from({ length: 32 }, (_, index) => '示例第 ' + (index + 1) + ' 行').join('\n')],
  ['src/edited.md', '原生编辑结果'],
  ['reports/edited.md', '同名文件'],
  ['reports/a%20b.md', '编码路径'],
  ['reports/100%done.md', '百分号路径'],
  ['reports/file#L12', '字面位置'],
  ['native/100%done.md', '原生百分号路径'],
  ['native/a%20b.md', '原生转义路径'],
  ['native/file#L12', '原生字面位置'],
  ['src/preview.png', ''],
  ['src/preview.pdf', ''],
]);
if (new URLSearchParams(location.search).has('context-instructions')) {
  workspaceFiles.set('AGENTS.md', '保留工作区验收记录。');
  workspaceFiles.set('nested/CLAUDE.md', '子目录示例。');
}
if (workspacePreview && !livePreview) {
  const path = 'config/release.json';
  const after = workspaceFiles.get(path)!;
  managedSessions.searchContent = async (_, query) => ({ truncated: false, scanned_files: workspaceFiles.size,
    matches: [...workspaceFiles].flatMap(([path, content]) => content.split('\n').flatMap((preview, row) =>
      preview.includes(query) ? [{ path, line: row + 1, column: preview.indexOf(query) + 1, preview }] : [])) });
  managedSessions.snapshots = async () => ({ turns: [{ turnId: 'fixture-1', concurrent: false, partial: false,
    restoreEligible: true, files: [{ path, before: after.replace('true', 'false'), after }] }] });
  managedSessions.restoreSnapshot = async () => { throw new Error('Read-only fixture'); };
  managedSessions.branchDiff = async (_, base, file) => ({ base, merge_base: '1234567890', truncated: false,
    files: [{ path, status: 'M' }], patch: file ? '@@ -2 +2 @@\n-  "verifyArtifacts": false\n+  "verifyArtifacts": true' : '' });
  managedSessions.searchFiles = async (workspace, query) => {
    if (workspace !== fixturePaths[0].path) return [];
    return [...workspaceFiles.keys()].filter(path => path.toLowerCase().includes(query.toLowerCase()));
  };
}
managedSessions.workspaceDirectory = async (_workspace, query) => {
  const prefix = query ? query + '/' : '';
  const entries = new Map<string, { name: string; path: string; directory: boolean }>();
  for (const path of workspaceFiles.keys()) {
    if (!path.startsWith(prefix)) continue;
    const [name, nested] = path.slice(prefix.length).split('/');
    entries.set(name, { name, path: prefix + name, directory: Boolean(nested) });
  }
  return { entries: [...entries.values()].sort((a, b) => Number(b.directory) - Number(a.directory) || a.name.localeCompare(b.name)), truncated: false };
};
managedSessions.workspaceRead = async (_workspace, path) => {
  const text = workspaceFiles.get(path);
  if (text === undefined) throw new Error('SESSION_WORKSPACE_RESOURCE_UNAVAILABLE');
  return { text };
};
managedSessions.locateResult = async (sessionId, requested) => {
  const session = backend.sessions.find(item => item.session_id === sessionId);
  const root = session?.workspace_ref ?? fixturePaths[0].path;
  const path = requested.startsWith(root + '/') ? requested.slice(root.length + 1) : requested;
  if (/^[A-Za-z]:\/|^\//.test(path)) throw new Error('SESSION_RESULT_OUTSIDE_WORKSPACE');
  const directory = [...workspaceFiles.keys()].some(file => file.startsWith(path + '/'));
  if (!directory && !workspaceFiles.has(path)) throw new Error('SESSION_RESULT_NOT_FOUND');
  return { path, absolute_path: root + '/' + path, directory };
};
managedSessions.workspacePreviewMedia = async (_workspace, path) => {
  if (path.endsWith('.png')) return { kind: 'image', url: 'data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVQIHWP4z8DwHwAFgAI/ScLttAAAAABJRU5ErkJggg==' };
  throw new Error('SESSION_ARTIFACT_PREVIEW_FORMAT');
};
managedSessions.workspaceReveal = async (workspace, path) => {
  sessionStorage.setItem('fixture-workspace-reveal', JSON.stringify({ workspace, path }));
  return { revealed: true };
};
managedSessions.workspaceChanges = async () => ({ repository: true, entries: [
  { path: 'config/release.json', staged: 'M', unstaged: 'M' },
  { path: 'src/draft.md', staged: '?', unstaged: '?' },
], truncated: false });
managedSessions.workspaceDiff = async () => ({
  staged: '@@ -1 +1 @@\n-false\n+true\n',
  unstaged: '@@ -1 +1 @@\n-true\n+true, // 已核对\n',
  truncated: false,
});
const fixtureTerminals = new Map<string, { output: string; exit: number | null }>();
managedSessions.terminalOpen = async (id, workspace) => {
  fixtureTerminals.set(id, { output: workspace + '>\r\n', exit: null });
  return { opened: true };
};
managedSessions.terminalResize = async () => ({ accepted: true });
managedSessions.terminalWrite = async (id, input) => {
  const terminal = fixtureTerminals.get(id);
  if (!terminal) throw new Error('SESSION_TERMINAL_UNAVAILABLE');
  terminal.output += input.includes('\r') ? '\r\nHIMIND_TERMINAL_READBACK\r\n' : input;
  if (input.includes('\r')) terminal.exit = 7;
  return { accepted: true };
};
managedSessions.terminalPoll = async (id, cursor) => {
  const terminal = fixtureTerminals.get(id);
  if (!terminal) throw new Error('SESSION_TERMINAL_UNAVAILABLE');
  const output = new TextEncoder().encode(terminal.output);
  return { cursor: output.length, reset: false, data: btoa(String.fromCharCode(...output.slice(cursor))), exit_code: terminal.exit };
};
managedSessions.terminalClose = async id => {
  fixtureTerminals.delete(id);
  sessionStorage.setItem('fixture-terminal-closed', id);
  return { closed: true };
};
managedSessions.referenceFile = async (_workspace, path) => {
  if (!workspaceFiles.has(path)) throw new Error('SESSION_FILE_REFERENCE_STALE');
  return { path, identity: 'a'.repeat(64) };
};
if (livePreview) {
  managedSessions.searchFiles = async (workspace, query) => {
    if (workspace !== fixturePaths[0].path) return [];
    return ['config/release.json', 'scripts/verify-release.mjs'].filter(path => path.includes(query));
  };
  const fixtureSkills: typeof managedSessions.skills = async (scope, forceReload = false) => {
    const workspace = scope.workspace_root;
    const reads = JSON.parse(sessionStorage.getItem('fixture-skill-catalog-reads') || '[]');
    sessionStorage.setItem('fixture-skill-catalog-reads', JSON.stringify([...reads, { workspace, forceReload }]));
    if (workspace !== fixturePaths[0].path) return [];
    return [
      { id: 'b'.repeat(64), name: 'review', display_name: '代码审查', description: '检查变更中的缺陷', scope: 'repo', delivery: 'native' },
      { id: 'c'.repeat(64), name: 'release-check', display_name: '发布检查', description: '核对发布准备情况', scope: 'user', delivery: 'native' },
    ];
  };
  if (!new URLSearchParams(location.search).has('native-extensions')) {
    managedSessions.skills = fixtureSkills;
    managedSessions.referenceSkill = async (scope, id) => {
      if (scope.workspace_root !== fixturePaths[0].path || id !== 'b'.repeat(64)) throw new Error('CODEX_SKILL_REFERENCE_STALE');
      return { id, name: 'review', revision: 'd'.repeat(64) };
    };
  }
  managedSessions.onChange = async (id, refresh) => {
    const changed = (event: Event) => {
      if ((event as CustomEvent).detail === id) refresh();
    };
    window.addEventListener('fixture-conversation-changed', changed);
    return () => window.removeEventListener('fixture-conversation-changed', changed);
  };
  managedSessions.onPreview = async (id, refresh) => {
    const changed = (event: Event) => {
      if ((event as CustomEvent).detail === id) refresh();
    };
    window.addEventListener('fixture-preview-changed', changed);
    return () => window.removeEventListener('fixture-preview-changed', changed);
  };
  managedSessions.livePreview = async (session, known) => {
    const preview = previews.get(session);
    const stream = timingStreams.get(session);
    if (!preview || !stream) return null;
    const tail = new TextEncoder().encode(preview.continuation ?? preview.content);
    const tail_start = stream.size - tail.length;
    const delta = known?.id === stream.id && known.size >= tail_start && known.size <= stream.size
      && (!preview.continuation || known.size > 16 * 1024)
      ? new TextDecoder().decode(tail.slice(known.size - tail_start)) : null;
    const result = { ...stream, tail_start, preview: delta === null ? preview : null, delta };
    if (streamTiming) window.dispatchEvent(new CustomEvent('fixture-stream-timing', { detail: { session, stage: 'previewRead',
      bytes: new TextEncoder().encode(JSON.stringify(result)).length } }));
    return result;
  };
  managedSessions.answerQuestion = async (id, request, answers) => {
    if (request.turn_id !== fixtureTurn(id).active_turn || sessionStorage.getItem('fixture-question-answered')) {
      throw new Error('SESSION_INTERACTION_EXPIRED');
    }
    sessionStorage.setItem('fixture-question-answered', JSON.stringify(answers));
    append(id, 'message.assistant', request.turn_id, `收到。我会按「${answers.priority}」整理检查单。`);
    append(id, 'turn.completed', request.turn_id);
    return { submitted: true };
  };
  managedSessions.decideApproval = async (id, request, decision) => {
    if (request.turn_id !== fixtureTurn(id).active_turn || sessionStorage.getItem('fixture-command-decision')) {
      throw new Error('SESSION_INTERACTION_EXPIRED');
    }
    sessionStorage.setItem('fixture-command-decision', decision);
    append(id, 'message.assistant', request.turn_id, decision === 'accept' ? '已收到本次授权。' : '已拒绝执行该命令。');
    append(id, 'turn.completed', request.turn_id);
    return { submitted: true };
  };
}
if (new URLSearchParams(location.search).has('context-preview')) {
  managedSessions.compact = async (id, request) => {
    const session = backend.sessions.find(row => row.session_id === id)!;
    if (fixtureTurn(id).active_turn || fixtureInbox(id).items.length) throw new Error('SESSION_COMPACTION_BUSY');
    const inbox = backend.inbox ||= [];
    const item: ManagedInboxItem = { inbox_id: inbox.length + 1, item_id: 'compact-' + request, request_id: request,
      session_id: id, content: '/compact', native_command: 'compact', editable:false, state:'accepted', revision:1, created_at:1, updated_at:1 };
    inbox.push(item);
    save();
    window.dispatchEvent(new CustomEvent('fixture-conversation-changed', {detail:id}));
    return {session, request_id:request, operation:'compact', delivery_state:'queued', inbox_item:item};
  };
  managedSessions.contextUsage = async id => {
    const session = backend.sessions.find(session => session.session_id === id);
    if (session?.runtime_provider !== 'personal.codex') throw new Error('SESSION_COMMAND_UNSUPPORTED');
    const reads = JSON.parse(sessionStorage.getItem('fixture-context-reads') || '[]');
    sessionStorage.setItem('fixture-context-reads', JSON.stringify([...reads, id]));
    return { usage: { used_tokens: 8240, window_tokens: 128000 } };
  };
  managedSessions.conversationUsage = async id => {
    const { usage } = await managedSessions.contextUsage(id);
    const turn = { requests: 2, input: 13, output: 7, cache_read: 3, cache_write: null, reasoning: 1 };
    return { context: usage, tokens: { source: 'personal.codex', turn,
      session: { ...turn, requests: 4, input: 112, output: 29, cache_read: 3 } },
      performance: { latest_first_output: { ms: 245, model: 'fixture-codex-model' },
        latest_speed: { tps: 24.5, model: 'fixture-codex-model' },
        average_speed: { tps: 23, samples: 3 } } };
  };
}
if (sideChatPreview) {
  managedSessions.createSideChat = async (id, request) => {
    sessionStorage.setItem('fixture-side-creates', String(Number(sessionStorage.getItem('fixture-side-creates')) + 1));
    const source = backend.sessions.find(session => session.session_id === id);
    if (!source || source.runtime_provider !== 'personal.codex') throw new Error('SESSION_SIDE_CHAT_UNAVAILABLE');
    const previous = backend.receipts[request];
    if (previous) return previous;
    const child = { ...source, session_id: 'managed:' + crypto.randomUUID(), provider_session_id: crypto.randomUUID() };
    backend.sessions.push(child);
    (backend.sideChats ||= {})[child.session_id] = id;
    (backend.organization ||= {})[child.session_id] = { title: '侧会话', updated_at: '1794982081' };
    const receipt = { session: child, request_id: request };
    backend.receipts[request] = receipt;
    if (new URLSearchParams(location.search).has('side-scroll')) {
      for (let index = 1; index <= 18; index++) {
        const turn = `side-history-${index}`;
        append(child.session_id, 'turn.started', turn);
        append(child.session_id, 'message.assistant', turn, `侧会话历史 ${index}\n\n这是一段用于验证独立阅读位置的记录。`);
        append(child.session_id, 'turn.completed', turn);
      }
    }
    append(child.session_id, 'turn.started', 'child-only-turn');
    append(child.session_id, 'message.assistant', 'child-only-turn', '侧会话独立回复');
    append(child.session_id, 'turn.completed', 'child-only-turn');
    if (new URLSearchParams(location.search).has('side-reply-lost')) throw new Error('SESSION_SIDE_CHAT_UNCERTAIN');
    return receipt;
  };
  managedSessions.sideChatResult = async (id, sequence) => {
    const message = backend.events.find(row => row.session_id === id && row.sequence === sequence && row.event.event_type === 'message.assistant');
    const source = backend.sideChats?.[id];
    if (!source || !message?.event.payload.content) throw new Error('SESSION_SIDE_CHAT_RESULT_REQUIRED');
    return { source_session_id: source, content: message.event.payload.content };
  };
}
if (nativeForkPreview) {
  managedSessions.forkConversation = async (id, request, turn) => {
    const source = backend.sessions.find(session => session.session_id === id);
    const retained = backend.events.filter(row => row.session_id === id);
    const boundary = retained.findIndex(row => row.event.turn_id === turn && row.event.event_type === 'turn.completed');
    if (!source || boundary < 0) throw new Error('SESSION_FORK_TURN_UNAVAILABLE');
    const child = { ...source, session_id: 'managed:' + crypto.randomUUID(), provider_session_id: crypto.randomUUID() };
    backend.sessions.push(child);
    (backend.branches ||= {})[child.session_id] = id;
    (backend.organization ||= {})[child.session_id] = { title: '对话分支', updated_at: '1794982081' };
    backend.events.push(...retained.slice(0, boundary + 1).map(row => ({ ...row, session_id: child.session_id })));
    const receipt = { session: child, request_id: request };
    backend.receipts[request] = receipt;
    save();
    return receipt;
  };
}
let managedBackgroundIds = ['12345'];
managedSessions.backgroundActivity = async id => ({ groups:
  new URLSearchParams(location.search).has('background-activity') && managedBackgroundIds.length
    ? [{ owner: 'fixture-owner', segment: id, process_ids: managedBackgroundIds }] : [],
});
managedSessions.stopBackgroundActivity = async (id, processId, snapshot) => {
  if (snapshot.segment !== id || snapshot.owner !== 'fixture-owner' || !managedBackgroundIds.includes(processId)) {
    throw new Error('SESSION_BACKGROUND_OWNER_CHANGED');
  }
  sessionStorage.setItem('fixture-background-stop', JSON.stringify({ id, processId }));
  managedBackgroundIds = managedBackgroundIds.filter(value => value !== processId);
  return { active: false };
};
managedSessions.get = async id => ({
  session: backend.sessions.find(session => session.session_id === id)!,
  ...(new URLSearchParams(location.search).has('context-preview') ? {
    dates: { created_at: '1794982000', last_activity_at: '1794982081' },
  } : {}),
  executor: fixtureExecutor(id),
  deleted: Boolean(backend.organization?.[id]?.deleted),
  history_revision: Number(JSON.parse(sessionStorage.getItem('fixture-applied-revert') || 'null')?.session_id === id),
  ...(sideChatPreview || nativeForkPreview ? { side_chat: {
    source_session_id: backend.sideChats?.[id] || null,
    source_branch_id: backend.branches?.[id] || null,
    inherited_turn_count: backend.sideChats?.[id] ? 1 : null,
    children: Object.entries(backend.sideChats ?? {}).flatMap(([child, source]) => source === id
      ? [{ session_id: child, title: backend.organization?.[child]?.title ?? '侧会话' }] : []),
  } } : {}),
  native_commands: new URLSearchParams(location.search).has('context-preview') &&
    backend.sessions.find(session => session.session_id === id)?.runtime_provider === 'personal.codex' ? ['context', 'compact'] : [],
  turn_state: fixtureTurn(id),
  ...(queueEnabled ? { inbox: fixtureInbox(id) } : {}),
  pending_input: JSON.parse(sessionStorage.getItem('fixture-pending-input') || '{}')[id] ?? null,
  questions: livePreview && fixtureTurn(id).active_turn === 'preview-command' && !sessionStorage.getItem('fixture-command-decision') ? [{
    id: 'fixture-preview-approval', turn_id: 'preview-command', questions: [],
    approval: { detail: 'git status --short', cwd: fixturePaths[0].path, reason: '确认发布前有哪些改动。' },
  }] : livePreview && fixtureTurn(id).active_turn === 'preview-question' && !sessionStorage.getItem('fixture-question-answered') ? [{
    id: 'fixture-preview-question', turn_id: 'preview-question', questions: [{
      id: 'priority', header: '发布范围', question: '这次优先核对哪一部分？', secret: false, allow_custom: true,
      options: [
        { label: '发布前验证', description: '确认构建、测试和上线前检查。' },
        { label: '回滚准备', description: '确认备份位置、回退步骤和负责人。' },
      ],
    }],
  }] : [],
  subscription: { state: sessionStorage.getItem('fixture-stream-state') || new URLSearchParams(location.search).get('fixture-stream') || 'live', stale: sessionStorage.getItem('fixture-stream-state') === 'stale' },
  runtime_capabilities: { supports_side_chat: sideChatPreview && backend.sessions.find(session => session.session_id === id)?.runtime_provider === 'personal.codex', supports_native_fork: nativeForkPreview && !location.search.includes('summary-branch') && backend.sessions.find(session => session.session_id === id)?.runtime_provider === 'personal.codex', supports_turn_steer: backend.sessions.find(session => session.session_id === id)?.runtime_provider === 'personal.codex' && new URLSearchParams(location.search).has('steer'), supports_message_queue: new URLSearchParams(location.search).has('queue'), supports_turn_interrupt: sessionStorage.getItem('fixture-native-interrupt') !== 'false', supports_image_context: (backend.sessions.find(session => session.session_id === id)?.runtime_provider === 'personal.codex' || (new URLSearchParams(location.search).has('image-capability-mismatch') && backend.sessions.find(session => session.session_id === id)?.runtime_provider === 'acp.deepseek-harness')) && !new URLSearchParams(location.search).has('image-unsupported'), execution_access: fixtureAccess(id) },
});
managedSessions.codexModels = async () => sendRecovery ? [
  { id: 'gpt-6-luna', label: 'GPT-6 Luna' },
  { id: 'gpt-6.2-sol', label: 'GPT-6.2 Sol' },
] : [
  { id: 'gpt-5.6-sol', label: 'GPT-5.6 Sol', reasoning_efforts: ['low', 'high'] },
  { id: 'gpt-5.6-terra', label: 'GPT-5.6 Terra' },
];
if (new URLSearchParams(location.search).has('action-location')) {
  const originalGet = managedSessions.get;
  managedSessions.get = async id => {
    const value = await originalGet(id);
    if (sessionStorage.getItem('fixture-action-questions-unavailable')) return { ...value, questions: undefined };
    const first = value.questions?.find(request => request.id === 'fixture-preview-question');
    return first ? { ...value, questions: [...value.questions!, { ...first, id: 'fixture-preview-question-second',
      questions: first.questions.map(question => ({ ...question, question: '第二条追问：这次优先核对哪一部分？' })) }] } : value;
  };
}
managedSessions.acpModels = async (_workspace, provider) => [{
  id: provider === 'acp.deepseek-harness' ? JSON.stringify(['himind', 'fixture-model']) : 'himind/route-b/model-b',
  label: provider === 'acp.deepseek-harness' ? 'Harness Model' : 'Model B · route-b',
}];
managedSessions.settings = async id => {
  const params = new URLSearchParams(location.search);
  const reads: string[] = JSON.parse(sessionStorage.getItem('fixture-settings-reads') || '[]');
  reads.push(id); sessionStorage.setItem('fixture-settings-reads', JSON.stringify(reads));
  if (params.has('settings-error') && !sessionStorage.getItem('fixture-settings-retried')) {
    sessionStorage.setItem('fixture-settings-retried', '1'); throw new Error('Fixture metadata unavailable');
  }
  if (params.has('settings-delayed') && reads.length === 1) await new Promise<void>(resolve => window.addEventListener('fixture-settle-settings', () => resolve(), { once: true }));
  const session = backend.sessions.find(session => session.session_id === id)!;
  if (session.runtime_provider === 'acp.antigravity') {
    const model = sessionStorage.getItem('fixture-opencode-model') || 'gemini-fixture-a';
    return { session_id: id, runtime_provider: session.runtime_provider, state: 'ready', current_model: { model },
      current_source: 'native_configuration', last_used_model: null, new_conversation_default: { model: 'gemini-fixture-a' },
      can_change_model: true, current_model_id: model, available_models: [{ id: 'gemini-fixture-a', label: 'Gemini Fixture A' }, { id: 'gemini-fixture-b', label: 'Gemini Fixture B' }], execution_access: fixtureAccess(id), observed_at: '1' };
  }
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
  if (session.runtime_provider === 'acp.deepseek-harness' && sessionStorage.getItem('fixture-opencode-model')) {
    const model = sessionStorage.getItem('fixture-opencode-model')!;
    return { session_id: id, runtime_provider: session.runtime_provider, state: 'ready',
      current_model: { provider: 'himind', model: 'fixture-model' }, current_source: 'session_selection',
      last_used_model: null, new_conversation_default: null, can_change_model: true, current_model_id: model,
      available_models: [{ id: model, label: 'Harness Model' }], execution_access: fixtureAccess(id), observed_at: '1794981081000' };
  }
  return { session_id: params.has('settings-mismatch') ? 'different-session' : id, runtime_provider: session.runtime_provider, executor: fixtureExecutor(id), state: unknown ? 'unavailable' : 'ready', current_model: unknown ? null : { model: codex ? 'existing-codex-model' : 'existing-dsh-model', provider: 'existing-route', reasoning_effort: 'low' }, current_source: unknown ? 'unknown' : codex ? 'native_configuration' : 'session_selection', last_used_model: codex || unknown ? null : { model: 'previous-dsh-model', provider: 'existing-route' }, new_conversation_default: unknown ? null : { model: 'new-default-model', provider: 'default-route', reasoning_effort: 'high' }, can_change_model: false, execution_access: fixtureAccess(id), ...policyVerification, observed_at: '1794981081000' };
};
managedSessions.setModel = async (id, model) => {
  sessionStorage.setItem('fixture-opencode-requested-model', model);
  const lifecycle: string[] = JSON.parse(sessionStorage.getItem('fixture-model-lifecycle') || '[]');
  lifecycle.push('model.set'); sessionStorage.setItem('fixture-model-lifecycle', JSON.stringify(lifecycle));
  if (new URLSearchParams(location.search).has('harness-model-error')) throw new Error('SESSION_MODEL_CHANGE_UNCONFIRMED');
  if (new URLSearchParams(location.search).has('opencode-model-error') && !sessionStorage.getItem('fixture-opencode-model-failed')) {
    sessionStorage.setItem('fixture-opencode-model-failed','1'); throw new Error('SESSION_MODEL_CHANGE_UNCONFIRMED');
  }
  sessionStorage.setItem('fixture-opencode-model',model);
  return managedSessions.settings(id);
};
function visibleFixtureArtifact(row: ManagedEvent) {
  if (!new URLSearchParams(location.search).has('result-nav') || row.event.event_type !== 'host.workflow_artifact') return true;
  const message = backend.events.find(other => other.session_id === row.session_id
    && other.sequence === row.event.payload.message_sequence && other.sequence < row.sequence);
  return Boolean(message && message.event.turn_id === row.event.turn_id
    && ['message.user', 'message.assistant'].includes(message.event.event_type)
    && row.event.provider_event_id.startsWith('host:workflow-artifact:'));
}
managedSessions.events = async (id, cursor, direction = 'after', limit = 100) => {
  const hidden = sessionStorage.getItem('fixture-hidden-message');
  const events=backend.events.filter(event=>event.session_id===id && `${id}:${event.sequence}` !== hidden && visibleFixtureArtifact(event));
  const position=Number(cursor?.split(':').at(-1) || 0);
  const page=direction==='latest' ? events.slice(-limit) : direction==='before' ? events.filter(row=>row.sequence<position).slice(-limit) : events.filter(row=>row.sequence>position).slice(0,limit);
  const first=page[0]?.sequence ?? position;
  const last=page.at(-1)?.sequence ?? position;
  const calls=JSON.parse(sessionStorage.getItem('fixture-history-reads') || '[]');
  calls.push({ id,cursor,direction,count:page.length,limit });
  sessionStorage.setItem('fixture-history-reads',JSON.stringify(calls.slice(-100)));
  const result = { events: page, cursor: `${id}:${last}`, previous_cursor: `${id}:${first}`, head_sequence:events.at(-1)?.sequence||0, history_revision: Number(JSON.parse(sessionStorage.getItem('fixture-applied-revert') || 'null')?.session_id === id), turn_state:fixtureTurn(id), has_more:events.some(row=>row.sequence>last),has_previous:events.some(row=>row.sequence<first),preview: direction==='before' ? null : previews.get(id) };
  if (streamTiming) window.dispatchEvent(new CustomEvent('fixture-stream-timing', { detail: { session: id, stage: 'events', bytes: new TextEncoder().encode(JSON.stringify(result)).length } }));
  return result;
};
managedSessions.handoffContext = async (id, boundary) => {
  const session = backend.sessions.find(row => row.session_id === id);
  if (!session || backend.organization?.[id]?.deleted) throw new Error('SESSION_NOT_FOUND');
  const page = boundary ? await managedSessions.events(id, `${id}:${boundary.sequence + 1}`, 'before')
    : await managedSessions.events(id, undefined, 'latest');
  if (boundary && !page.events.some(row => row.sequence === boundary.sequence
    && row.event.turn_id === boundary.turn && row.event.event_type === 'turn.completed')) {
    throw new Error('SESSION_HANDOFF_BOUNDARY_INVALID');
  }
  const through = boundary?.sequence ?? page.head_sequence;
  const { history } = conversationHandoff(session, { ...page, head_sequence: through }, '');
  return { session_id: id, history_revision: page.history_revision ?? 0, through, text: history };
};
const fixtureSearchProjectMessages = async (project: string | null, query: string, before?: number) => {
  const found = backend.events.map((row, index) => ({ row, index: index + 1 })).reverse().filter(({ row, index }) => {
    const owner = backend.sessions.find(session => session.session_id === row.session_id);
    return owner?.project_id && (!project || owner.project_id === project) && !backend.organization?.[row.session_id]?.deleted
      && (before === undefined || index < before)
      && ['message.assistant', 'message.user'].includes(row.event.event_type)
      && row.event.payload.content?.toLowerCase().includes(query.toLowerCase());
  });
  return { matches: found.slice(0, 50).map(({ row }) => ({ session_id: row.session_id, sequence: row.sequence,
    title: backend.organization?.[row.session_id]?.title || '新对话', snippet: row.event.payload.content!,
    project_id: backend.sessions.find(session => session.session_id === row.session_id)?.project_id })),
    next_before: found.length > 50 ? found[49].index : null };
};
managedSessions.searchMessages = fixtureSearchProjectMessages;
managedSessions.searchAllMessages = (query, before) => fixtureSearchProjectMessages(null, query, before);
const fixtureSearchSession = async (id: string, query: string | undefined, revision: number, before?: number) => {
  const appliedRevert = JSON.parse(sessionStorage.getItem('fixture-applied-revert') || 'null');
  if (revision !== Number(appliedRevert?.session_id === id)) throw new Error('SESSION_MESSAGE_HISTORY_CHANGED');
  const hidden = sessionStorage.getItem('fixture-hidden-message');
  const matches = backend.events.filter(row => row.session_id === id && (before === undefined || row.sequence < before)
    && `${id}:${row.sequence}` !== hidden && !backend.organization?.[id]?.deleted && visibleFixtureArtifact(row)
    && (query === undefined ? ['message.user', 'host.workflow_artifact'].includes(row.event.event_type) : ['message.assistant', 'message.user'].includes(row.event.event_type))
    && (query === undefined ? (row.event.payload.artifact?.name || row.event.payload.content)?.trim()
      : row.event.payload.content?.toLowerCase().includes(query.trim().toLowerCase())))
    .sort((left, right) => right.sequence - left.sequence);
  const calls = JSON.parse(sessionStorage.getItem('fixture-session-search-reads') || '[]');
  sessionStorage.setItem('fixture-session-search-reads', JSON.stringify([...calls, { id, query, revision, before }]));
  return {
    matches: matches.slice(0, 50).map(row => ({ session_id: id, sequence: row.sequence,
      title: backend.organization?.[id]?.title || '新对话',
      event_type: row.event.event_type as ManagedMessageMatch['event_type'],
      snippet: (row.event.payload.artifact?.name || row.event.payload.content || '').slice(0, 160) })),
    next_before: matches.length > 50 ? matches[49].sequence : null,
  };
};
managedSessions.searchSessionMessages = fixtureSearchSession;
managedSessions.conversationTurns = (id, revision, before) => fixtureSearchSession(id, undefined, revision, before);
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
  rememberFixtureImage(id, grant);
  sessionStorage.setItem('fixture-last-selected-image-grant', grant.id);
  return grant;
};
managedSessions.releaseImage = async (_id, grant) => {
  const released: string[] = JSON.parse(sessionStorage.getItem('fixture-released-image-grants') || '[]');
  released.push(grant);
  sessionStorage.setItem('fixture-released-image-grants', JSON.stringify(released));
  if (pastedImages.get(grant) === _id) {
    forgetFixtureImage(grant);
    recordImageAction('released', _id, grant);
  }
  return { released: true };
};
managedSessions.restoreImage = async ({ session_id, item_id, revision }) => {
  const item = fixtureInbox(session_id).items.find(row => row.item_id === item_id && row.revision === revision);
  if (item?.state !== 'failed' || !item.image_recoverable) throw new Error('CODEX_IMAGE_SELECTION_EXPIRED');
  return Array.from({ length: item.image_count ?? 1 }, () => {
    const id = crypto.randomUUID();
    recordImageAction('issued', session_id, id);
    return rememberFixtureImage(session_id, { id, name: '截图.png', preview_url: imageRecoveryPreview });
  });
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
  recordImageAction('issued', session, id);
  return rememberFixtureImage(session, { id, name: file.type === 'image/png' ? '截图.png' : '截图.jpg', preview_url });
};
managedSessions.send = async (id, content, request, grant, imageGrantIds = [], model, files, skills, _provider, effort) => {
  const lifecycle: string[] = JSON.parse(sessionStorage.getItem('fixture-model-lifecycle') || '[]');
  lifecycle.push('send'); sessionStorage.setItem('fixture-model-lifecycle', JSON.stringify(lifecycle));
  const attempts = JSON.parse(sessionStorage.getItem('fixture-send-attempts') || '[]');
  sessionStorage.setItem('fixture-send-attempts', JSON.stringify([...attempts, { id, request,
    ...(files?.length ? { files } : {}), ...(skills?.length ? { skills } : {}), ...(effort ? { effort, model } : {}),
  }]));
  if (queueEnabled) {
    const inbox = backend.inbox ||= [];
    const existing = inbox.find(item => item.request_id === request);
    if (!existing && imageGrantIds.length) {
      if (imageGrantIds.some(grantId => pastedImages.get(grantId) !== id)) throw new Error('CODEX_IMAGE_SELECTION_EXPIRED');
      for (const grantId of imageGrantIds) {
        forgetFixtureImage(grantId);
        recordImageAction('consumed', id, grantId);
      }
    }
    const item: ManagedInboxItem = existing || {
      inbox_id: inbox.length + 1, item_id: 'inbox-' + request, request_id: request, session_id: id,
      content, model_id: model, state: 'queued', revision: 1, editable: !imageGrantIds.length, created_at: 1, updated_at: 1,
      ...(imageGrantIds.length ? { had_attachments: true, image_count: imageGrantIds.length } : {}),
      ...(files?.length ? { file_references: files.map(file => file.path) } : {}),
      ...(skills?.length ? { skill_references: skills.map(skill => skill.name) } : {}),
    };
    if (!existing) {
      if (sendRecovery && backend.pauses?.[id] === 'failed'
        && !fixtureInbox(id).items.some(row => row.state !== 'failed')) delete backend.pauses[id];
      inbox.push(item);
    }
    save();
    const admission: ManagedReceipt = { session: backend.sessions.find(session => session.session_id === id)!, request_id: request, provider_request_id: 'queue-provider-' + request, delivery_state: 'queued', inbox_item: { ...item } };
    advanceFixtureInbox(id);
    return admission;
  }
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
  sessionStorage.setItem('fixture-last-image-grant', imageGrantIds[0] || '');
  sessionStorage.setItem('fixture-last-sent-model', model || '');
  if (new URLSearchParams(location.search).has('rejected')) {
    rejected.add(request);
    throw new Error('CODEX_THREAD_UNAVAILABLE');
  }
  if (isV03 && imageGrantIds.length) {
    if (imageGrantIds.some(grantId => pastedImages.get(grantId) !== id)) throw new Error('CODEX_IMAGE_GRANT_INVALID');
    for (const grantId of imageGrantIds) {
      forgetFixtureImage(grantId);
      recordImageAction('consumed', id, grantId);
    }
  }
  const turn = `turn-${backend.events.length + 1}`;
  const scenario = new URLSearchParams(location.search);
  const resultFixture = scenario.has('turn-failure');
  const receipt = { session: backend.sessions.find(session => session.session_id === id)!, request_id: request, turn_id: turn, ...(resultFixture ? { provider_request_id: `provider-${request}` } : {}) };
  backend.receipts[request] = receipt; append(id, 'turn.started', turn); append(id, 'message.user', turn, content, { ...(imageGrantIds.length ? { image_count: imageGrantIds.length } : {}), ...(resultFixture ? { request_id: `provider-${request}` } : {}) });
  if (streamTiming) {
    const time = (stage: string, sequence?: number) => window.dispatchEvent(new CustomEvent('fixture-stream-timing', { detail: { session: id, stage, sequence } }));
    time('admitted');
    const parts = streamTiming === 'long' ? 24 : streamTiming === 'tools' ? 8 : 3;
    const text = (i: number) => streamTiming === 'long'
      ? ('## 流式块 ' + i + '\n\n' + '工作区 Markdown 段落。 '.repeat(128) + '\n\n')
      : ('## 流式块 ' + i + '\n\n正文。\n\n');
    let content = '';
    setTimeout(() => {
      time('dispatched');
      for (let i = 0; i < parts; i++) setTimeout(() => {
        if (i === 0) time('firstText');
        content += text(i);
        const buffer = new TextEncoder().encode(content);
        timingStreams.set(id, { id: turn, size: buffer.length });
        let end = Math.min(buffer.length, 16 * 1024);
        while ((buffer[end] & 0xc0) === 0x80) end--;
        let tail = Math.max(0, buffer.length - 12 * 1024);
        while ((buffer[tail] & 0xc0) === 0x80) tail++;
        if (end < buffer.length) {
          end = 4 * 1024;
          while ((buffer[end] & 0xc0) === 0x80) end--;
        }
        const decoder = new TextDecoder();
        previews.set(id, { turn_id: turn, after_provider_sequence: null, settled_event_id: null,
          content: decoder.decode(buffer.slice(0, end)), ...(tail > end ? { continuation: decoder.decode(buffer.slice(tail)) } : {}) });
        if (streamTiming === 'tools') {
          append(id, 'tool.started', turn, '', { label: '读取夹具', activity_id: 'tool-' + i });
          append(id, 'tool.completed', turn, '', { outcome: 'succeeded', activity_id: 'tool-' + i });
        }
        window.dispatchEvent(new CustomEvent('fixture-preview-changed', { detail: id }));
      }, 40 * i + 20);
      setTimeout(() => {
        previews.delete(id);
        timingStreams.delete(id);
        append(id, 'message.assistant', turn, content + '最终回执。');
        const sequence = backend.events.at(-1)!.sequence;
        append(id, 'turn.completed', turn);
        time('settled', sequence);
      }, 40 * parts + 180);
    }, 30);
    return receipt;
  }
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
    append(id, 'turn.failed', turn, '', { outcome: 'failed',
      ...(scenario.has('native-model-not-found') ? { failure: { kind: 'model_unavailable' } } : {}) });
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
  if (queueEnabled) (backend.pauses ||= {})[id] = 'interrupted';
  backend.interrupted.push(turn); save();
  if (new URLSearchParams(location.search).has('stop-confirmation-pending')) {
    window.addEventListener('fixture-confirm-stop', () => append(id, 'turn.canceled', turn), { once: true });
  } else append(id, 'turn.canceled', turn);
  return {};
};
managedSessions.updateInbox = async (id, item, revision, content) => {
  const row = fixtureInbox(id).items.find(entry => entry.item_id === item && entry.revision === revision && entry.state === 'queued');
  if (!row) throw new Error('SESSION_INBOX_STATE_CHANGED');
  row.content = content;
  row.revision++;
  save();
  return fixtureInbox(id);
};
managedSessions.cancelInbox = async (id, item, revision) => {
  const row = fixtureInbox(id).items.find(entry => entry.item_id === item && entry.revision === revision && entry.state === 'queued');
  if (!row) throw new Error('SESSION_INBOX_STATE_CHANGED');
  row.state = 'canceled';
  save();
  return fixtureInbox(id);
};
managedSessions.dismissFailedInbox = async (id, item, revision) => {
  const row = fixtureInbox(id).items.find(entry => entry.item_id === item && entry.revision === revision && entry.state === 'failed');
  if (!row) throw new Error('SESSION_INBOX_STATE_CHANGED');
  row.state = 'canceled';
  save();
  return fixtureInbox(id);
};
managedSessions.reorderInbox = async (item, neighbor) => {
  const items = backend.inbox ?? [];
  const first = items.findIndex(entry => entry.item_id === item.item_id && entry.revision === item.revision && entry.state === 'queued');
  const second = items.findIndex(entry => entry.item_id === neighbor.item_id && entry.revision === neighbor.revision && entry.state === 'queued');
  if (first < 0 || second < 0 || item.session_id !== neighbor.session_id) throw new Error('SESSION_INBOX_STATE_CHANGED');
  items[first].revision++;
  items[second].revision++;
  [items[first], items[second]] = [items[second], items[first]];
  save();
  return fixtureInbox(item.session_id);
};
managedSessions.resumeInbox = async id => {
  if (backend.pauses?.[id] === 'delivery_unknown') throw new Error('SESSION_DELIVERY_RECONCILE_REQUIRED');
  if (backend.pauses) delete backend.pauses[id];
  save();
  advanceFixtureInbox(id);
  return fixtureInbox(id);
};
managedSessions.steer = async (id, content, request, expected) => {
  const params = new URLSearchParams(location.search);
  const attempts = JSON.parse(sessionStorage.getItem('fixture-steer-calls') || '[]');
  const call = { id, expected, request, content };
  attempts.push(call);
  sessionStorage.setItem('fixture-steer-calls', JSON.stringify(attempts));
  if (params.has('steer-before-ledger') && attempts.length === 1) {
    throw new Error('SESSION_REQUEST_NOT_FOUND');
  }
  if (params.has('steer-delayed')) {
    window.addEventListener('fixture-start-next-turn', () => {
      append(id, 'turn.completed', expected);
      append(id, 'turn.started', 'turn-next');
    }, { once: true });
    await new Promise<void>(resolve => window.addEventListener('fixture-settle-steer', () => resolve(), { once: true }));
    if (fixtureTurn(id).active_turn !== expected) {
      rejected.add(request);
      throw new Error('SESSION_STEER_REJECTED');
    }
  }
  if (params.has('steer-expired')) {
    rejected.add(request);
    throw new Error('SESSION_STEER_REJECTED');
  }
  if (fixtureTurn(id).active_turn !== expected) {
    rejected.add(request);
    throw new Error('SESSION_STEER_REJECTED');
  }
  const receipt = { session: backend.sessions.find(session => session.session_id === id)!, request_id: request, turn_id: expected, operation: 'steer' as const };
  backend.receipts[request] = receipt;
  append(id, 'message.user', expected, content);
  if (params.has('steer-uncertain')) throw new Error('SESSION_STEER_OUTCOME_UNCERTAIN');
  return receipt;
};
managedSessions.reconcile = async () => ({});
managedSessions.deleteUnresolved = async session_id => {
  if ((backend.pauses || {})[session_id] !== 'delivery_unknown') throw new Error('SESSION_RECOVERY_ALREADY_RESOLVED');
  (backend.organization ||= {})[session_id] = { ...backend.organization[session_id], archived: false, deleted: true };
  save();
  return { session_id, deleted: true };
};
managedSessions.steerInbox = async (item, expected) => {
  const row = fixtureInbox(item.session_id).items.find(entry => entry.item_id === item.item_id && entry.revision === item.revision && entry.state === 'queued');
  if (!row || row.file_references?.length || row.skill_references?.length || row.had_attachments) throw new Error('SESSION_INBOX_STATE_CHANGED');
  const request = 'inbox-steer:' + row.item_id;
  row.revision++;
  if (row.content.startsWith('拒绝')) {
    save();
    throw new Error('SESSION_STEER_REJECTED');
  }
  const receipt = await managedSessions.steer(row.session_id, row.content, request, expected);
  if (row.content.startsWith('待确认')) {
    row.state = 'delivery_unknown';
    row.steer_request_id = request;
    save();
    throw new Error('SESSION_STEER_OUTCOME_UNCERTAIN:' + request);
  }
  row.state = 'completed';
  save();
  return receipt;
};
managedSessions.request = async (id, reconcile) => {
  const params = new URLSearchParams(location.search);
  const calls = JSON.parse(sessionStorage.getItem('fixture-request-reads') || '[]');
  calls.push({ id, reconcile: Boolean(reconcile) }); sessionStorage.setItem('fixture-request-reads', JSON.stringify(calls));
  const promotion = backend.inbox?.find(item => item.steer_request_id === id);
  if (promotion && reconcile && backend.receipts[id]) {
    promotion.state = 'completed';
    delete promotion.steer_request_id;
    save();
    advanceFixtureInbox(promotion.session_id);
    return backend.receipts[id];
  }
  if (reconcile && params.has('steer-before-ledger') && !backend.receipts[id]) {
    const steerCalls = JSON.parse(sessionStorage.getItem('fixture-steer-calls') || '[]') as { request: string }[];
    if (steerCalls.some(call => call.request === id)) {
      if (params.has('steer-prepared-race')) {
        const previousReconcile = calls.slice(0, -1).some((call: { id: string; reconcile: boolean }) => call.id === id && call.reconcile);
        if (previousReconcile) return { request: { request_id: id, state: 'prepared', payload: {} } };
      }
      throw new Error('SESSION_REQUEST_NOT_FOUND');
    }
  }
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
  return <ConfirmProvider><BuiltinAiProjectConversations projectId={projectId} onProjectChange={setProjectId} /></ConfirmProvider>;
}
function UnifiedAiFixture() {
  const [child, setChild] = useState(false);
  const [revision, setRevision] = useState(1);
  const [workItem, setWorkItem] = useState<{ projectId: string; name: string; path: string; requestId: string }>();
  const target = new URLSearchParams(location.search).get('target');
  const root = target === 'missing' ? 'C:/unregistered' : fixturePaths[0].path;
  const path = child || target === 'extension' ? root + '/嵌套工作区' : root;
  const workspaceTarget = workItem ? { kind: 'project' as const, ...workItem } : target === 'home' ? null : target === 'extension' || target === 'missing'
    ? { kind: 'extension-workspace' as const, name: '扩展工作区', path }
    : { kind: 'project' as const, projectId: 'fixture-project', name: fixtureProjectName, path };
  return <ConfirmProvider><div style={{ height: '100vh', display: 'flex', flexDirection: 'column', minHeight: 0 }}>
    {!new URLSearchParams(location.search).has('visual-only') ? <button type="button" onClick={() => { setChild(true); setRevision(value => value + 1); }}>打开指定子目录</button> : null}
    {target === 'work-item' ? <button type="button" onClick={async () => {
      const path = 'C:/fixture/newly-registered';
      const project = await agentApi.upsertWorkspaceProject({ name: '反馈工作项目', initial_path: path, create_only: true });
      const requestId = 'work-item:wi-newly-registered:0';
      seedWorkItemDraft({ scope: 'work-item:wi-newly-registered', request_id: requestId, project_id: project.id,
        project_name: project.name, path, draft: '先核对这条反馈，再由我发送。' });
      setWorkItem({ projectId: project.id, name: project.name, path, requestId });
      setRevision(value => value + 1);
    }}>打开反馈草稿</button> : null}
    <BuiltinAiPage active workspaceTarget={workspaceTarget} workspaceRequestRevision={revision}
      newConversationRequest={workItem ? revision : 0} workItemRequest={workItem?.requestId} />
  </div></ConfirmProvider>;
}
const recordConversationLocation = (target: NavigationTarget) => { (window as Window & { conversationFixtureLocation?: NavigationTarget }).conversationFixtureLocation = target; };
function ConversationShellFixture() {
  const [statePhase, setStatePhase] = useState(0);
  const sidebarState = new URLSearchParams(location.search).has('sidebar-state');
  const sidebarSnapshot: ConversationWorkSnapshot | undefined = sidebarState ? {
    schema_version: 'work.actions.v1', total: 1, complete: true, unknown_inputs: 0,
    states: backend.sessions.filter(session => session.session_id === 'managed:workspace-preview-followup').map(session => {
      const active = statePhase === 1 || statePhase === 2;
      return {
        session, title: '优化项目筛选体验', updated_at: '1', owner_available: active, paused_reason: null, queued_count: 0, queue_revision: '0',
        input_state: active ? 'available' : 'not_active',
        requests: statePhase === 2 ? [{ id: 'sidebar-question', kind: 'question', turn_id: 'sidebar-turn' }] : [],
        turn_state: { as_of_sequence: statePhase ? 3 + statePhase : 3, active_turn: active ? 'sidebar-turn' : '',
          turn_id: statePhase ? 'sidebar-turn' : session.session_id, outcome: statePhase === 3 ? 'turn.failed' : active ? '' : 'turn.completed' },
      };
    }),
  } : undefined;
  useEffect(() => {
    if (!sidebarState) return;
    function advance() {
      const id = 'managed:workspace-preview-followup';
      append(id, 'message.assistant', 'sidebar-turn', '侧栏状态验证');
      if (backend.events.filter(event => event.session_id === id).length === 6) append(id, 'turn.completed', 'sidebar-turn');
      setStatePhase(value => value + 1);
    }
    window.addEventListener('fixture-advance-sidebar-state', advance);
    return () => window.removeEventListener('fixture-advance-sidebar-state', advance);
  }, [sidebarState]);
  const [page, setPage] = useState<PageKey>(new URLSearchParams(location.search).has('work-entry') ? 'work' : new URLSearchParams(location.search).has('workspace-entry') ? 'workspaces' : 'builtin-ai');
  const openGlobalSearch = () => sessionStorage.setItem('fixture-global-search-opened', 'true');
  useGlobalSearchShortcut(true, openGlobalSearch);
  const [target, setTarget] = useState<Extract<BuiltinAiWorkspaceTarget, { kind: 'project' }> | null>(
    new URLSearchParams(location.search).get('target') === 'home' ? null
      : { kind: 'project', projectId: 'fixture-project', name: fixtureProjectName, path: fixturePaths[0].path },
  );
  const [revision, setRevision] = useState(1);
  const [newConversationRequest, setNewConversationRequest] = useState(0);
  const navigate = (target: NavigationTarget) => {
    const page = target === 'work' && !new URLSearchParams(location.search).has('product-preview') ? 'builtin-ai' : typeof target === 'string' ? target : target.page;
    if (typeof target !== 'string' && target.newConversation) {
      setTarget(current => current ? { ...current, sessionId: undefined } : null); setRevision(value => value + 1); setNewConversationRequest(value => value + 1);
    } else if (typeof target !== 'string' && target.sessionId) {
      setTarget({ kind: 'project', projectId: target.projectId || 'fixture-project', name: fixtureProjectName, path: target.workspace || fixturePaths[0].path, sessionId: target.sessionId, action: target.conversationAction });
      setRevision(value => value + 1);
    }
    if (workspacePreview && new URLSearchParams(location.search).has('product-preview') && page !== 'builtin-ai') {
      location.assign(`/scripts/fixtures/desktop-ui.html?product-preview&page=${encodeURIComponent(page)}`);
    } else setPage(page);
  };
  (window as Window & { navigateConversationFixture?: (target: NavigationTarget) => void }).navigateConversationFixture = navigate;
  return <ConfirmProvider>
    <Shell currentPage={page} approvalCount={0} workflowApprovalCount={0} identity={null} dashboardEnabled={false} agentVersion="fixture"
      updateBusy={false} currentTask={null} activeRunCount={0}
      quickPluginViews={[{ plugin_id: 'fixture', view_id: 'tools', plugin_name: '示例工具', title: '打开示例', icon: 'wrench' } as never]}
      onNavigate={navigate} onOpenSearch={openGlobalSearch} onOpenBuiltinAi={() => navigate('builtin-ai')} onOpenDashboard={() => navigate('dashboard')}
      onOpenSettings={() => navigate('settings')} onOpenPluginView={() => {}} onCheckUpdate={() => {}} onOpenAgentDirectory={() => {}} onQuit={() => {}}>
      <div className={`builtin-ai-page-host ${page === 'builtin-ai' ? 'active' : 'inactive'}`}>
        <BuiltinAiPage active={page === 'builtin-ai'} conversationStates={sidebarSnapshot} workspaceRequestRevision={revision} newConversationRequest={newConversationRequest} workspaceTarget={target} onManageProject={() => navigate('workspaces')} onLocationChange={recordConversationLocation} />
      </div>
      {page === 'work' && new URLSearchParams(location.search).has('work-entry') ? <WorkPage catalog={{ items: [], registry: fixtureRegistry, coverage: [], loading: false, refresh: async () => {}, hasMore: false } as never} onNavigate={navigate} /> : page === 'workspaces' && new URLSearchParams(location.search).has('workspace-entry') ? <WorkspaceRegistryPage initialProjectId={target?.projectId} onOpenConversation={(project, path, sessionId) => {
        setTarget({ kind: 'project', projectId: project.id, name: project.name, path: path || '', sessionId });
        setRevision(value => value + 1); navigate('builtin-ai');
      }} /> : page === 'builtin-ai' || page === 'plugin-apps' ? null : <h1>普通页面</h1>}
    </Shell>
  </ConfirmProvider>;
}
const workspaceEntry = new URLSearchParams(location.search).has('workspace-entry');
const resultSidebar = new URLSearchParams(location.search).has('result-sidebar');
if (resultSidebar) managedSessions.artifactSource = async (sessionId, sequence) => {
  const artifact = backend.events.find(row => row.session_id === sessionId && row.sequence === sequence)?.event.payload.artifact;
  if (!artifact) throw new Error('SESSION_ARTIFACT_SOURCE_VERIFICATION_FAILED');
  return { run_id: artifact.run_id, artifact_id: artifact.artifact_id };
};
if (resultSidebar) managedSessions.artifactPreview = async (sessionId, sequence) => {
  const artifact = backend.events.find(row => row.session_id === sessionId && row.sequence === sequence)?.event.payload.artifact;
  if (artifact?.artifact_id === 'artifact-markdown') return { kind: 'markdown', text: '# 发布说明\n\n**验证已完成**' };
  if (artifact?.artifact_id === 'artifact-code') return { kind: 'text', text: 'const buildPassed = true;' };
  if (artifact?.artifact_id === 'artifact-image') return {
    kind: 'image', url: 'data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMCAO+jP1sAAAAASUVORK5CYII=',
  };
  if (artifact?.artifact_id === 'artifact-fixture') {
    const stream = (tone: string) => {
      const code = tone + ' rg 25 25 130 85 re f\n';
      return '<< /Length ' + code.length + ' >>\nstream\n' + code + 'endstream';
    };
    const objects = [
      '<< /Type /Catalog /Pages 2 0 R >>',
      '<< /Type /Pages /Kids [3 0 R 4 0 R] /Count 2 >>',
      '<< /Type /Page /Parent 2 0 R /MediaBox [0 0 180 140] /Resources <<>> /Contents 5 0 R >>',
      '<< /Type /Page /Parent 2 0 R /MediaBox [0 0 180 140] /Resources <<>> /Contents 6 0 R >>',
      stream('0.25 0.2 0.6'),
      stream('0.3 0.65 0.4'),
    ];
    let pdf = '%PDF-1.4\n';
    const offsets = objects.map((object, index) => {
      const offset = pdf.length;
      pdf += (index + 1) + ' 0 obj\n' + object + '\nendobj\n';
      return offset.toString().padStart(10, '0') + ' 00000 n \n';
    });
    const indexStart = pdf.length;
    pdf += 'xref\n0 7\n0000000000 65535 f \n' + offsets.join('')
      + 'trailer\n<< /Size 7 /Root 1 0 R >>\nstartxref\n' + indexStart + '\n%%EOF\n';
    return { kind: 'pdf', base64: btoa(pdf) };
  }
  throw new Error('SESSION_ARTIFACT_SOURCE_CHANGED');
};
if (new URLSearchParams(location.search).has('archive-completed')) {
  const rows = (backend.organization ||= {});
  for (const id of ['managed:workspace-preview', 'managed:workspace-preview-followup']) {
    rows[id] = { ...rows[id], completed: true };
  }
  const key = 'workspace-conversation-ui.v1:fixture-project';
  if (!sessionStorage.getItem('fixture-archive-started')) {
    const ui = JSON.parse(localStorage.getItem(key) || '{}');
    ui.drafts = { ...ui.drafts, 'managed:workspace-preview-followup': '仍需处理的草稿' };
    localStorage.setItem(key, JSON.stringify(ui));
    sessionStorage.setItem('fixture-archive-started', 'true');
  }
  save();
  managedSessions.taskDelivery = async id => ({
    completed: rows[id]?.completed === true,
    summary: sessionStorage.getItem('fixture-delivery:' + id),
  });
  managedSessions.markTaskComplete = async (id, completed, summary) => {
    rows[id] = { ...rows[id], completed };
    if (completed && summary !== undefined) sessionStorage.setItem('fixture-delivery:' + id, summary);
    if (!completed) sessionStorage.removeItem('fixture-delivery:' + id);
    save();
    return { completed };
  };
  managedSessions.archiveCandidates = async days => {
    sessionStorage.setItem('fixture-archive-after', String(days));
    return { session_ids: Object.keys(rows).filter(id => rows[id].completed && !rows[id].archived) };
  };
  managedSessions.archiveCompleted = async (ids, drafts, apply) => {
    const eligible = ids.filter(id => rows[id]?.completed && !rows[id]?.archived && !drafts.includes(id));
    if (apply) {
      for (const id of eligible) rows[id].archived = true;
      save();
    }
    return { eligible, protected: ids.filter(id => !eligible.includes(id)) };
  };
}
if (new URLSearchParams(location.search).has('executor-switch')) {
  const read = managedSessions.get;
  const matrix = new URLSearchParams(location.search).has('executor-matrix');
  const targets: ManagedSession['runtime_provider'][] = ['personal.codex', 'acp.opencode', 'acp.deepseek-harness', 'personal.claude', 'acp.workbuddy'];
  type Switch = { provider: ManagedSession['runtime_provider']; handoff: string; access: string; selection_id: string };
  type Segment = NonNullable<ManagedStatus['executor_switch']>['segments'][number];
  const state: { pending: Switch | null; segments: Segment[]; first_request?: string; failure?: 'create_unknown' | 'delivery_unknown' | 'not_delivered'; } =
    JSON.parse(sessionStorage.getItem('fixture-executor-switch') || 'null') || { pending: null, segments: [] };
  const persist = () => sessionStorage.setItem('fixture-executor-switch', JSON.stringify(state));
  const accessFor = (id: string) => state.segments.length || backend.executionAccess?.[id]
    ? fixtureAccess(id) : matrix ? 'read_only' : 'workspace_write';
  const accessOptions = (provider: ManagedSession['runtime_provider']) => provider === 'personal.codex'
    ? ['read_only', 'workspace_write', 'full_access'] : provider === 'personal.claude'
      ? ['read_only', 'approval_required', 'full_access'] : ['read_only', 'full_access'];
  let preview: { id: string; provider: ManagedSession['runtime_provider']; access: string; token: string } | undefined;
  managedSessions.get = async id => {
    const result = await read(id);
    const snapshot = structuredClone(state);
    if (sessionStorage.getItem('fixture-stale-executor-status') === 'armed') {
      sessionStorage.setItem('fixture-stale-executor-status', 'waiting');
      await new Promise<void>(resolve => window.addEventListener('fixture-settle-executor-status', () => resolve(), { once: true }));
    }
    return {
      ...result,
      runtime_capabilities: {
        ...result.runtime_capabilities,
        execution_access: accessFor(id),
        editable_execution_access: accessOptions(result.session.runtime_provider),
      },
      executor_switch: { available: true, pending: snapshot.pending, segments: snapshot.segments, first_request: snapshot.first_request,
        ...(matrix ? { targets: targets.filter(target => target !== result.session.runtime_provider) } : {}) },
    };
  };
  managedSessions.changeExecutionAccess = async (id, execution_access) => {
    backend.executionAccess = { ...backend.executionAccess, [id]: execution_access };
    save();
    return { execution_access };
  };
  managedSessions.previewExecutorSwitch = async (id, provider, requested) => {
    if (sessionStorage.getItem('fixture-executor-unavailable') === '1') throw new Error('OPENCODE_PROFILE_UNAVAILABLE');
    const source_access = accessFor(id);
    const access_options = accessOptions(provider);
    const access = requested ?? (access_options.includes(source_access) ? source_access : null);
    if (access && !access_options.includes(access)) throw new Error('SESSION_SWITCH_ACCESS_UNSUPPORTED');
    preview = access ? { id, provider, access, token: crypto.randomUUID() } : undefined;
    return { provider, access, access_options, source_access, preview_token: preview?.token ?? null, handoff: '沿用项目筛选与构建约束。' };
  };
  managedSessions.selectExecutorSwitch = async (id, provider, handoff, access, token) => {
    if (!preview || preview.id !== id || preview.provider !== provider || preview.access !== access || preview.token !== token) {
      throw new Error('SESSION_SWITCH_PREVIEW_EXPIRED');
    }
    preview = undefined;
    state.pending = { provider, handoff, access, selection_id: crypto.randomUUID() };
    persist();
    return { pending: state.pending };
  };
  managedSessions.cancelExecutorSwitch = async () => {
    state.pending = null;
    persist();
    return { pending: null };
  };
  managedSessions.executorHandoff = async (_id, change) => {
    if (!state.pending) throw new Error('SESSION_SWITCH_SELECTION_CHANGED');
    if (change) {
      if (change.selection_id !== state.pending.selection_id) throw new Error('SESSION_SWITCH_SELECTION_CHANGED');
      state.pending.handoff = change.handoff;
      state.pending.selection_id = crypto.randomUUID();
      persist();
    }
    return { handoff: state.pending.handoff, history_revision: 0, through: 20, editable: !state.first_request,
      provider: state.pending.provider, selection_id: state.pending.selection_id };
  };
  managedSessions.executorSwitchReceipt = async (_id, request, reconcile) => {
    if (state.first_request !== request || !state.failure) {
      const receipt = backend.receipts[request];
      return { request_id: request, state: receipt ? 'admitted' : 'not_tracked', admission: receipt };
    }
    const stateBefore = state.failure;
    const reads = JSON.parse(sessionStorage.getItem('fixture-switch-checks') || '[]');
    sessionStorage.setItem('fixture-switch-checks', JSON.stringify([...reads, { request, reconcile: Boolean(reconcile) }]));
    if (reconcile && (stateBefore === 'not_delivered' || sessionStorage.getItem('fixture-switch-late-creation') === '1')) {
      state.first_request = undefined;
      state.failure = undefined;
      if (stateBefore === 'create_unknown') {
        const session = backend.sessions.find(row => row.session_id === _id)!;
        const pending = state.pending!;
        state.segments.push({ number: state.segments.length + 1, provider: pending.provider, native_session_id: crypto.randomUUID(), executor: null });
        session.runtime_provider = pending.provider;
        session.provider_session_id = state.segments.at(-1)!.native_session_id;
        state.pending = null;
        save();
      }
      persist();
      return { request_id: request, state: 'not_delivered' };
    }
    return { request_id: request, state: stateBefore === 'create_unknown' && sessionStorage.getItem('fixture-switch-late-creation') === '1'
      ? 'check_creation' : stateBefore };
  };
  managedSessions.send = async (id, content, request, _file, _image, model, _references, _skills, expectedProvider, _effort, selection) => {
    const session = backend.sessions.find(row => row.session_id === id)!;
    const previous = backend.receipts[request];
    if (previous) return previous;
    const provider = state.pending?.provider ?? session.runtime_provider;
    if (expectedProvider && expectedProvider !== provider || selection && selection !== state.pending?.selection_id) throw new Error('SESSION_SWITCH_SELECTION_CHANGED');
    const failure = sessionStorage.getItem('fixture-switch-failure') as typeof state.failure;
    if (failure && state.pending) {
      state.first_request = request;
      state.failure = failure;
      sessionStorage.removeItem('fixture-switch-failure');
      const attempts = JSON.parse(sessionStorage.getItem('fixture-switch-attempts') || '[]');
      sessionStorage.setItem('fixture-switch-attempts', JSON.stringify([...attempts, request]));
      persist();
      await new Promise<void>(resolve => window.addEventListener('fixture-switch-finish-send', () => resolve(), { once: true }));
      throw new Error(failure === 'create_unknown' ? 'SESSION_SWITCH_CREATE_PENDING:fixture' : 'SESSION_SWITCH_DELIVERY_PENDING');
    }
    const choices = JSON.parse(sessionStorage.getItem('fixture-executor-send-choices') || '[]');
    choices.push({ provider, model, expectedProvider });
    sessionStorage.setItem('fixture-executor-send-choices', JSON.stringify(choices));
    if (state.pending) {
      const from = session.runtime_provider;
      const { provider: to, access, handoff } = state.pending;
      const carried = JSON.parse(sessionStorage.getItem('fixture-switch-handoffs') || '[]');
      sessionStorage.setItem('fixture-switch-handoffs', JSON.stringify([...carried, handoff]));
      state.segments.push({ number: state.segments.length + 1, provider: to, native_session_id: crypto.randomUUID(), executor: null });
      state.pending = null;
      session.runtime_provider = to;
      session.provider_session_id = state.segments[state.segments.length - 1].native_session_id;
      backend.executionAccess = { ...backend.executionAccess, [id]: access };
      persist();
      append(id, 'host.executor.switched', '', '', { from, to });
    }
    const turn = crypto.randomUUID();
    const receipt: ManagedReceipt = { session: { ...session }, request_id: request, turn_id: turn, delivery_state: 'accepted' };
    backend.receipts[request] = receipt;
    save();
    append(id, 'turn.started', turn);
    append(id, 'message.user', turn, content);
    append(id, 'message.assistant', turn, '已由 ' + session.runtime_provider + ' 续答。');
    append(id, 'turn.completed', turn);
    return receipt;
  };
}
if (new URLSearchParams(location.search).has('conversation-flow')) {
  const readStatus = managedSessions.get;
  const readEvents = managedSessions.events;
  const readRequest = managedSessions.request;
  const create = managedSessions.create;
  const readModels = managedSessions.codexModels;
  const waitFor = (event: string) => new Promise<void>(resolve => window.addEventListener(event, () => resolve(), { once: true }));
  const increment = (key: string) => {
    const count = Number(sessionStorage.getItem(key) || 0) + 1;
    sessionStorage.setItem(key, String(count));
    return count;
  };
  let newSession = '';
  let delayedReceipt: ManagedReceipt | undefined;
  let offline = false;
  const phase = (name: string) => performance.mark('fixture-flow:' + name);
  window.addEventListener('fixture-flow-disconnect', () => { offline = true; });
  window.addEventListener('fixture-flow-reconnect', () => {
    offline = false;
    window.dispatchEvent(new Event('online'));
  });
  window.addEventListener('fixture-flow-invalidate-prefetch', () => {
    const session_id = 'managed:workspace-preview-followup';
    const removed = backend.events.find(row => row.session_id === session_id && row.event.event_type === 'message.assistant');
    if (removed) sessionStorage.setItem('fixture-hidden-message', session_id + ':' + removed.sequence);
    sessionStorage.setItem('fixture-applied-revert', JSON.stringify({ session_id }));
  });
  managedSessions.events = async (...args) => {
    if (offline) throw new Error('fixture transport unavailable');
    if (args[2] === 'latest' && sessionStorage.getItem('fixture-flow-hold-latest') === args[0]) {
      increment('fixture-flow-held-latest');
      await waitFor('fixture-flow-release-latest');
    }
    return readEvents(...args);
  };
  managedSessions.request = async (id, reconcile) => {
    if (offline) throw new Error('fixture transport unavailable');
    if (delayedReceipt?.request_id === id) {
      increment(reconcile ? 'fixture-flow-reconcile' : 'fixture-flow-readback');
      return delayedReceipt;
    }
    return readRequest(id, reconcile);
  };
  let releaseStatus!: () => void;
  const statusGate = new Promise<void>(resolve => { releaseStatus = resolve; });
  window.addEventListener('fixture-flow-release-status', releaseStatus);
  managedSessions.create = async input => {
    increment('fixture-flow-create');
    await waitFor('fixture-flow-release-create');
    if (sessionStorage.getItem('fixture-flow-create-uncertain') === '1') {
      throw new Error('SESSION_CREATE_OUTCOME_UNCERTAIN');
    }
    const receipt = await create(input);
    newSession = receipt.session.session_id;
    return receipt;
  };
  managedSessions.get = async id => {
    if (offline) throw new Error('fixture transport unavailable');
    if (id === newSession) {
      increment('fixture-flow-status');
      await statusGate;
    }
    const value = await readStatus(id);
    return { ...value, executor_switch: { available: sessionStorage.getItem('fixture-flow-no-access') !== '1', pending: null, segments: [] } };
  };
  managedSessions.previewExecutorSwitch = async () => { throw new Error('OPENCODE_PROFILE_UNAVAILABLE'); };
  managedSessions.onServiceDirectoryChange = async refresh => {
    window.addEventListener('fixture-flow-directory', refresh);
    return () => window.removeEventListener('fixture-flow-directory', refresh);
  };
  managedSessions.codexModels = async path => {
    const count = increment('fixture-flow-models');
    await waitFor('fixture-flow-release-models');
    if (count === 2) throw new Error('Model catalog temporarily unavailable');
    return readModels(path);
  };
  managedSessions.send = async (id, content, request, _file, imageGrants) => {
    const count = increment('fixture-flow-send');
    const session = backend.sessions.find(item => item.session_id === id)!;
    const turn = 'fixture-flow-turn-' + count;
    const appendTurn = (kind: string, text = '', payload: ManagedEvent['event']['payload'] = {}) => {
      append(id, kind, turn, text, payload);
      Object.assign(backend.events.at(-1)!.event, { runtime_provider: session.runtime_provider, provider_session_id: session.provider_session_id });
      save();
    };
    const digest = await crypto.subtle.digest('SHA-256', new TextEncoder().encode(id + ':' + request));
    const providerRequest = 'himind-' + Array.from(new Uint8Array(digest), byte => byte.toString(16).padStart(2, '0')).join('');
    const receipt: ManagedReceipt = { session, request_id: request, turn_id: turn, provider_request_id: providerRequest, delivery_state: 'accepted' };
    phase('received-' + count);
    const begin = () => {
      phase('started-' + count);
      append(id, 'turn.started', turn);
      append(id, 'message.user', turn, content, { request_id: providerRequest });
    };
    const streamedCode = Array.from({ length: 24 }, (_, index) => 'line-' + (index + 1)).join('\n');
    const streamedIntro = '已完成的 Markdown 段落。' + '读取原会话的工具结果后继续编辑。'.repeat(20);
    const longStreamTail = '\n\n' + '锚点之后的流式正文。'.repeat(420);
    const complete = () => {
      phase('reply-' + count);
      if (sessionStorage.getItem('fixture-flow-stream-tools') === '1') {
        previews.delete(id);
        appendTurn('tool.completed', '', { label: '核对隔离样本', activity_id: turn + '-tool', outcome: 'succeeded' });
        appendTurn('tool.started', '', { label: '读取样本输出', activity_id: turn + '-read' });
        appendTurn('tool.completed', '', { label: '读取样本输出', activity_id: turn + '-read', outcome: 'succeeded' });
        appendTurn('message.assistant', streamedIntro + '\n\n' + '短回复 ' + count + '。\n\n~~~text\n' + streamedCode + '\n~~~'
          + '\n\n| 验收 | 文件 |' + ' 编号 |'.repeat(16) + '\n|' + ' --- |'.repeat(18)
          + '\n| long-cell | [证据](C:/fixture/dashboard-web/src/a.ts:3) |' + ' SAMPLE_012345 |'.repeat(16));
        appendTurn('turn.completed');
        return;
      }
      append(id, 'message.assistant', turn, `短回复 ${count}。`);
      append(id, 'turn.completed', turn);
    };
    window.addEventListener('fixture-flow-complete-' + count, complete, { once: true });
    if (sessionStorage.getItem('fixture-flow-stream-tools') === '1') {
      const publish = (content: string) => {
        previews.set(id, { turn_id: turn, after_provider_sequence: null, settled_event_id: null, content });
        timingStreams.set(id, { id: turn, size: new TextEncoder().encode(content).length });
        window.dispatchEvent(new CustomEvent('fixture-preview-changed', { detail: id }));
      };
      window.addEventListener('fixture-flow-preview-' + count, () => {
        appendTurn('tool.started', '', { label: '核对隔离样本', activity_id: turn + '-tool' });
        publish(streamedIntro + '\n\n片段 A');
      }, { once: true });
      window.addEventListener('fixture-flow-extend-' + count, () => {
        publish(streamedIntro + '\n\n片段 A 和后续字词');
      }, { once: true });
      window.addEventListener('fixture-flow-long-preview-' + count, () => {
        publish(streamedIntro + '\n\n片段 A' + longStreamTail);
      }, { once: true });
      window.addEventListener('fixture-flow-long-extend-' + count, () => {
        publish(streamedIntro + '\n\n片段 A' + longStreamTail + '\n\n继续输出');
      }, { once: true });
    }
    if (sessionStorage.getItem('fixture-flow-reversed') === '1') {
      const differentRequest = () => append(id, 'message.user', turn + '-older', content, { request_id: 'a-different-submission' });
      window.addEventListener('fixture-flow-unrelated-' + count, differentRequest, { once: true });
      window.addEventListener('fixture-flow-start-' + count, () => {
        phase('started-' + count);
        append(id, 'turn.started', turn);
        append(id, 'message.user', turn, content, { request_id: providerRequest, image_count: imageGrants?.length });
      }, { once: true });
      await waitFor('fixture-flow-receipt-' + count);
      return receipt;
    }
    if (sessionStorage.getItem('fixture-flow-send-disconnect') === '1') {
      begin();
      delayedReceipt = receipt;
      offline = true;
      throw new Error('fixture transport disconnected before receipt');
    }
    if (id === newSession) {
      begin();
      await waitFor('fixture-flow-release-send');
    } else {
      window.addEventListener('fixture-flow-start-' + count, begin, { once: true });
    }
    backend.receipts[request] = receipt;
    save();
    return receipt;
  };
}
type FirstSubmissionFixture = Awaited<ReturnType<typeof managedSessions.sendFirst>>;
const firstSubmissionKey = (id: string) => 'fixture-first-submission:' + id;
managedSessions.firstSubmission = async (request_id, check) => {
  if (check) sessionStorage.setItem('fixture-first-checked', request_id);
  const receipt = sessionStorage.getItem(firstSubmissionKey(request_id));
  if (!receipt) throw new Error('SESSION_REQUEST_NOT_FOUND');
  return JSON.parse(receipt) as FirstSubmissionFixture;
};
managedSessions.sendFirst = async input => {
  if (workBuddyServicePreview) sessionStorage.setItem('fixture-workbuddy-first', JSON.stringify(input));
  const count = Number(sessionStorage.getItem('fixture-first-submissions') || 0) + 1;
  sessionStorage.setItem('fixture-first-submissions', String(count));
  const { content, model_id, reasoning_effort, file_references, skill_references, ...create } = input;
  const finish = (state: FirstSubmissionFixture['state'], creation: ManagedReceipt | null,
    submission: ManagedReceipt | null, reason: string | null = null) => {
    const result = { request_id: input.request_id, state, creation, submission, reason };
    sessionStorage.setItem(firstSubmissionKey(input.request_id), JSON.stringify(result));
    return result;
  };
  let creation: ManagedReceipt;
  try {
    creation = await managedSessions.create(create);
  } catch (error) {
    if (String(error).includes('SESSION_CREATE_OUTCOME_UNCERTAIN')) return finish('unknown', null, null);
    return finish('rejected', null, null, String(error));
  }
  const session = creation.session;
  const id = session.session_id;
  if (workBuddyServicePreview) sessionStorage.setItem('fixture-workbuddy-route:' + id, JSON.stringify(input.service_route));
  if ((session.runtime_provider === 'acp.deepseek-harness' || session.runtime_provider === 'acp.opencode' || session.runtime_provider === 'acp.antigravity') && model_id) {
    try {
      const confirmed = await managedSessions.setModel(id, model_id);
      if (confirmed.current_model_id !== model_id || confirmed.state === 'unavailable') throw new Error();
    } catch {
      return finish('rejected', creation, null, 'SESSION_FIRST_MODEL_UNCONFIRMED');
    }
  }
  try {
    const messageId = crypto.randomUUID();
    const receipt = await managedSessions.send(id, content, messageId, undefined, [], model_id,
      file_references, skill_references, session.runtime_provider, reasoning_effort);
    const submission: ManagedReceipt = { ...receipt, delivery_state: 'queued',
      inbox_item: receipt.inbox_item ?? {
        inbox_id: 1, item_id: 'fixture-inbox-' + messageId, request_id: messageId, session_id: id,
        content, state: 'queued', revision: 1, editable: true, created_at: 1, updated_at: 1,
      } };
    const result = finish('accepted', creation, submission);
    if (sessionStorage.getItem('fixture-first-drop-receipt') === '1') {
      await new Promise<void>(() => { /* Reload simulates the caller losing the response after admission. */ });
    }
    return result;
  } catch (error) {
    return finish('rejected', creation, null, String(error));
  }
};

if (new URLSearchParams(location.search).has('antigravity')) {
  managedSessions.acpModels = async () => {
    if (new URLSearchParams(location.search).has('auth')) throw new Error('ANTIGRAVITY_AUTH_REQUIRED');
    return [{ id: 'gemini-fixture-a', label: 'Gemini Fixture A' }, { id: 'gemini-fixture-b', label: 'Gemini Fixture B' }];
  };
}
function AutoArchiveFixture() {
  useConversationAutoArchive(true, count => sessionStorage.setItem('fixture-auto-archived', String(count)));
  return null;
}
createRoot(document.getElementById('root')!).render(<>{new URLSearchParams(location.search).has('archive-completed') ? <AutoArchiveFixture /> : null}{new URLSearchParams(location.search).has('shell-entry') || new URLSearchParams(location.search).has('work-entry') || workspaceEntry ? <ConversationShellFixture /> : new URLSearchParams(location.search).has('unified-entry') ? <UnifiedAiFixture /> :
<main className="workspace-registry" style={{ height: 'calc(100vh - 32px)', minHeight: 0, display: 'flex', padding: '16px', overflow: 'hidden' }}>
  {new URLSearchParams(location.search).has('ai-entry')
    ? <ProjectAiFixture />
    : <WorkspaceConversationPanel projectId="fixture-project" includeChildren={false} paths={fixturePaths} onRevealResult={new URLSearchParams(location.search).has('result-actions') ? revealResult : undefined}
      {...(new URLSearchParams(location.search).has('handoff-from-work-item') ? { initialPath: fixturePaths[0].path,
        initialSessionId: 'managed:workspace-preview', workItemRequest: 'work-item:wi-handoff-fixture:0' } : {})}
      onOpenWorkflowRun={resultSidebar ? run => sessionStorage.setItem('fixture-opened-result-run', run) : undefined} />}
</main>}</>);
