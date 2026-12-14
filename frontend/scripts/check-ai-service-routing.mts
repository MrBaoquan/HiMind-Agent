import assert from 'node:assert/strict';
import { AI_CONNECTIONS_TAB_LABELS, AI_CONNECTIONS_TAB_ORDER } from '../src/pages/aiConnectionsTabs.ts';
import {
  aiServiceMatchesSearch,
  capabilityModel,
  capabilityModels,
  inferPresetCapabilities,
  primaryRouteModel,
  primaryRouteServiceId,
  resolveMediaRoute,
  serviceCapabilities,
  serviceSupportsCapability,
  suggestedServiceId,
} from '../src/pages/aiServiceCapabilities.ts';
import { buildToolConnections, isBindingStoreUnavailable, modelReadinessLabel } from '../src/pages/aiToolConnections.ts';
import type { AcpRuntimeProfileSnapshot, AIProviderImportStatus, CustomAIService, McpTargetDescriptor } from '../src/services/agentApi.ts';

function service(
  id: string,
  model = '',
  media: Record<string, { adapter: string; model: string; models?: string[] }> = {},
  models: string[] = model ? [model] : [],
): CustomAIService {
  return {
    id,
    display_name: id,
    base_url: `https://${id}.example/v1`,
    protocol: 'openai-responses',
    model,
    models,
    image_model: '',
    image_adapter: '',
    media,
    created_at: '',
    updated_at: '',
  } as unknown as CustomAIService;
}

assert.deepEqual(AI_CONNECTIONS_TAB_ORDER, ['mcp', 'services', 'gateway', 'routes', 'acp']);
assert.equal(AI_CONNECTIONS_TAB_LABELS.services, '模型服务');
assert.equal(AI_CONNECTIONS_TAB_LABELS.gateway, '模型网关');
assert.equal(AI_CONNECTIONS_TAB_LABELS.routes, '能力路由');

const imageOnly = service('image-only', '', {
  'image.generate': { adapter: 'openai-images', model: 'gpt-image-1' },
});
const videoOnly = service('video-only', '', {
  'video.generate': { adapter: 'ark-video', model: 'seedance-test' },
});
const chatOnly = service('chat-only', 'chat-model');
const legacyVideo = service('legacy-video', 'seedance-legacy', {
  'video.generate': { adapter: 'ark-video', model: 'seedance-legacy' },
});
assert.deepEqual(serviceCapabilities(imageOnly), ['image.generate']);
assert.deepEqual(serviceCapabilities(videoOnly), ['video.generate']);
assert.deepEqual(serviceCapabilities(legacyVideo), ['video.generate']);
assert.deepEqual(serviceCapabilities(chatOnly), ['chat', 'vision.describe']);

// 模型目录：默认模型在前，其余去重后按声明顺序。界面下拉与后端
// `capability_models` 必须给出同一个列表，否则会展示路由不会用的模型。
const multiChat = service('multi-chat', 'chat-a', {}, ['chat-b', 'chat-a', 'chat-c']);
assert.deepEqual(capabilityModels(multiChat, 'chat'), ['chat-a', 'chat-b', 'chat-c']);
assert.equal(capabilityModel(multiChat, 'chat'), 'chat-a');

const multiImage = service('multi-image', '', {
  'image.generate': { adapter: 'ark-images', model: 'seedream-a', models: ['seedream-b', 'seedream-a'] },
});
assert.deepEqual(capabilityModels(multiImage, 'image.generate'), ['seedream-a', 'seedream-b']);
assert.equal(capabilityModel(multiImage, 'image.generate'), 'seedream-a');

const searchableService = {
  ...service('searchable-service', 'chat-primary', {
    'image.generate': { adapter: 'openai-images', model: 'image-primary', models: ['image-secondary'] },
    'video.generate': { adapter: 'ark-video', model: 'video-primary', models: ['video-secondary'] },
  }, ['chat-primary', 'chat-secondary']),
  endpoints: [{ protocol: 'anthropic', base_url: 'https://secondary.example/v1' }],
  image_model: 'image-primary',
  model_metadata: { 'metadata-only-model': {} },
} as CustomAIService;
for (const query of ['chat-secondary', 'image-secondary', 'video-secondary', 'metadata-only-model', 'secondary.example']) {
  assert.equal(aiServiceMatchesSearch(searchableService, query), true, `service search must include ${query}`);
}
assert.equal(aiServiceMatchesSearch(searchableService, 'no-such-model'), false);
assert.equal(aiServiceMatchesSearch(searchableService, 'chat secondary'), true, 'service search matches separate query tokens');

// vision 没有显式绑定时跟随对话模型；显式绑定时以绑定为准。
assert.deepEqual(capabilityModels(multiChat, 'vision.describe'), ['chat-a', 'chat-b', 'chat-c']);
const explicitVision = service('vision', 'chat-a', {
  'vision.describe': { adapter: '', model: 'vision-a' },
});
assert.deepEqual(capabilityModels(explicitVision, 'vision.describe'), ['vision-a']);

// 旧数据把媒体模型写进 `model` 且没有别的对话模型：不能当成对话候选，
// 否则打标模型会被当聊天模型发出去（前后端必须同一判定）。
const mediaOnlyChat = service('media-only', 'seedance-legacy', {
  'video.generate': { adapter: 'ark-video', model: 'seedance-legacy' },
});
assert.equal(serviceSupportsCapability(mediaOnlyChat, 'chat'), false);
const chatWithImage = service('chat-with-image', 'gpt-4.1', {
  'image.generate': { adapter: 'openai-images', model: 'gpt-image-1' },
}, ['gpt-4.1']);
assert.deepEqual(capabilityModels(chatWithImage, 'chat'), ['gpt-4.1']);
// 全局 `models` 里的模型照原样是对话候选（与后端一致）：它来自服务自己的模型列表。
const chatListingImageModel = service('chat-listing-image', 'gpt-4.1', {
  'image.generate': { adapter: 'openai-images', model: 'gpt-image-1' },
}, ['gpt-4.1', 'gpt-image-1']);
assert.deepEqual(capabilityModels(chatListingImageModel, 'chat'), ['gpt-4.1', 'gpt-image-1']);

// 主选取值只有一条规则：路由表下标 0（ADR 0023）。备用项与空表都不能被当成主选。
const routeTable = {
  chat: [{ service_id: 'chat-only', model: 'chat-model' }, { service_id: 'image-only', model: '' }],
  'image.generate': [{ service_id: 'image-only', model: '' }],
};
assert.equal(primaryRouteServiceId(routeTable, 'chat'), 'chat-only');
assert.equal(primaryRouteModel(routeTable, 'chat'), 'chat-model');
assert.equal(primaryRouteServiceId(routeTable, 'image.generate'), 'image-only');
assert.equal(primaryRouteModel(routeTable, 'image.generate'), '');
assert.equal(primaryRouteServiceId(routeTable, 'video.generate'), '');
assert.equal(primaryRouteServiceId(undefined, 'chat'), '');

const explicit = resolveMediaRoute([imageOnly, videoOnly], 'image.generate', 'image-only', '');
assert.equal(explicit.state, 'explicit');
assert.equal(explicit.service?.id, 'image-only');

const active = resolveMediaRoute([imageOnly, videoOnly], 'video.generate', '', 'video-only');
assert.equal(active.state, 'active');
assert.equal(active.service?.id, 'video-only');

const unique = resolveMediaRoute([imageOnly, videoOnly], 'image.generate', '', 'chat-only');
assert.equal(unique.state, 'unique');
assert.equal(unique.service?.id, 'image-only');

const ambiguous = resolveMediaRoute([imageOnly, service('image-two', '', {
  'image.generate': { adapter: 'ark-images', model: 'seedream-test' },
})], 'image.generate', '', '');
assert.equal(ambiguous.state, 'ambiguous');
assert.equal(ambiguous.service, null);

const missing = resolveMediaRoute([chatOnly], 'audio.speech', '', 'chat-only');
assert.equal(missing.state, 'missing');

const openai = {
  id: 'openai',
  name: 'OpenAI API',
  category: '按量付费',
  description: '',
  base_url: 'https://api.openai.com/v1',
  protocol: 'openai-responses' as const,
  default_model: 'gpt-4.1',
  models: ['gpt-4.1', 'gpt-image-1', 'tts-1'],
};
assert.deepEqual(inferPresetCapabilities(openai), ['chat', 'image.generate', 'image.edit', 'audio.speech']);
assert.deepEqual(inferPresetCapabilities({ ...openai, id: 'wan', default_model: '', models: ['wan2.6-i2v-flash'] }), ['video.generate']);
assert.deepEqual(inferPresetCapabilities({ ...openai, id: 'seedance', default_model: '', models: ['doubao-seedance-2-0-mini'] }), ['video.generate']);
assert.equal(suggestedServiceId('Fish Audio'), 'fish-audio');
assert.match(suggestedServiceId('语音服务'), /^service-[a-z0-9]+$/);

// 工具列表的顺序只由身份（内置优先 + 展示名）决定，探测/同步/修复改变状态后
// 整张表不能重排——用户会以为列表是乱序的。
function target(id: string, name: string, state: string, restartRequired = false): McpTargetDescriptor {
  return { id, name, state, detected: true, supports_auto_configure: false, restart_required: restartRequired } as unknown as McpTargetDescriptor;
}

const beforeRepair = buildToolConnections({
  targets: [target('zeta', 'Zeta', 'configured'), target('alpha', 'Alpha', 'configured')],
  clients: [],
  acp: null,
});
assert.deepEqual(beforeRepair.map(item => item.key), ['alpha', 'zeta']);

const afterRepair = buildToolConnections({
  targets: [target('zeta', 'Zeta', 'needs_repair'), target('alpha', 'Alpha', 'configured')],
  clients: [],
  acp: null,
});
assert.deepEqual(afterRepair.map(item => item.key), ['alpha', 'zeta'], '状态变化不得改变工具列表顺序');

const withBuiltin = buildToolConnections({
  targets: [target('zeta', 'Zeta', 'configured'), target('himind-ai', 'Zzz', 'configured')],
  clients: [],
  acp: null,
});
assert.equal(withBuiltin[0].key, 'himind-ai', '内置工具必须永远排第一');

const unavailableBinding = {
  target: 'codex', state: 'error', client_detected: true,
  detail: '绑定记录不可用', sync_state: 'blocked',
  sync_reason_codes: ['binding_store_no_valid_backup'],
} as AIProviderImportStatus;
assert.equal(isBindingStoreUnavailable(unavailableBinding), true);
assert.equal(isBindingStoreUnavailable({ ...unavailableBinding, sync_reason_codes: ['gateway_profile_unavailable'] }), false);
assert.equal(isBindingStoreUnavailable(null), false);
const unavailableTools = buildToolConnections({ targets: [], clients: [unavailableBinding], acp: null });
assert.equal(unavailableTools[0].state, 'attention', '不可读绑定必须进入待处理，不能当作未接入');
assert.equal(unavailableTools[0].ready, false);

// 接线写入、实际验证和异常必须分开：单个已登记 MCP 不能单独推出工具可运行。
const partialConnected = buildToolConnections({
  targets: [target('codex', 'Codex', 'configured')],
  clients: [{ target: 'codex', state: 'not_imported', client_detected: true } as AIProviderImportStatus],
  acp: null,
});
assert.equal(partialConnected[0].state, 'unverified', '只有 MCP 配置写入、没有运行验证时必须标为待验证');
assert.equal(partialConnected[0].ready, false);
assert.equal(partialConnected[0].needsAction, false);
const mcpRestartPending = buildToolConnections({
  targets: [target('codex', 'Codex', 'configured', true)],
  clients: [],
  acp: null,
});
assert.equal(mcpRestartPending[0].state, 'attention', 'MCP 配置需要重启时不能归为已就绪');
assert.equal(mcpRestartPending[0].ready, false);

const driftedTool = buildToolConnections({
  targets: [target('codex', 'Codex', 'configured')],
  clients: [{ target: 'codex', state: 'imported', client_detected: true, sync_state: 'conflict' } as AIProviderImportStatus],
  acp: null,
});
assert.equal(driftedTool[0].state, 'attention', '配置漂移的工具必须归入待处理');
assert.equal(driftedTool[0].ready, false, '待处理工具不得同时计入已就绪');


const fileWrittenModel = buildToolConnections({
  targets: [target('codex', 'Codex', 'configured')],
  clients: [{ target: 'codex', state: 'imported', client_detected: true, sync_state: 'synced', verification_status: 'file_verified' } as AIProviderImportStatus],
  acp: null,
});
assert.equal(fileWrittenModel[0].state, 'unverified', '文件已验证但客户端未验证时必须归为待验证');
assert.equal(modelReadinessLabel(fileWrittenModel[0].model), '配置文件已验证，客户端加载未验证');

const restartRequiredModel = buildToolConnections({
  targets: [],
  clients: [{ target: 'codex', state: 'imported', client_detected: true, sync_state: 'synced', verification_status: 'client_load_verified', restart_required: true } as AIProviderImportStatus],
  acp: null,
});
assert.equal(restartRequiredModel[0].state, 'attention', '客户端要求重启时不能计为就绪');
assert.equal(modelReadinessLabel(restartRequiredModel[0].model), '配置已写入，重启客户端后生效');

const blockedSyncModel = buildToolConnections({
  targets: [target('codex', 'Codex', 'configured')],
  clients: [{ target: 'codex', state: 'imported', client_detected: true, sync_state: 'blocked', verification_status: 'client_load_verified' } as AIProviderImportStatus],
  acp: null,
});
assert.equal(blockedSyncModel[0].state, 'attention', '同步受阻不能被其他已接入接线掩盖');
assert.equal(modelReadinessLabel(blockedSyncModel[0].model), '客户端同步受阻');

const verifiedModel = buildToolConnections({
  targets: [target('codex', 'Codex', 'configured')],
  clients: [{ target: 'codex', state: 'imported', client_detected: true, sync_state: 'synced', verification_status: 'client_load_verified' } as AIProviderImportStatus],
  acp: null,
});
assert.equal(verifiedModel[0].state, 'ready', '仅已验证加载且同步完成的模型接线可归为就绪');
assert.equal(modelReadinessLabel(verifiedModel[0].model), '客户端加载已验证');
assert.equal(modelReadinessLabel({ state: 'imported', verification_status: 'client_load_verified' } as AIProviderImportStatus), '客户端加载已验证，同步状态待确认');

const verifiedExecutor = buildToolConnections({
  targets: [],
  clients: [],
  acp: {
    profiles: [{ provider_id: 'acp.codex', display_name: 'Codex', executable: 'codex', args: [], version: '', permission_policy: 'prompt', enabled: true }],
    providers: [{ provider: 'acp.codex', status: 'ready' }],
  } as AcpRuntimeProfileSnapshot,
});
assert.equal(verifiedExecutor[0].state, 'ready', '只有 ACP 返回可用运行状态时执行器接线才可计为就绪');

const unavailableExecutor = buildToolConnections({
  targets: [],
  clients: [],
  acp: {
    profiles: [{ provider_id: 'acp.codex', display_name: 'Codex', executable: 'codex', args: [], version: '', permission_policy: 'prompt', enabled: true }],
    providers: [{ provider: 'acp.codex', status: 'unavailable' }],
  } as AcpRuntimeProfileSnapshot,
});
assert.equal(unavailableExecutor[0].state, 'attention', 'ACP 明确报告不可用时必须进入待处理');

const idleTool = buildToolConnections({
  targets: [target('codex', 'Codex', 'not_configured')],
  clients: [{ target: 'codex', state: 'not_imported', client_detected: true } as AIProviderImportStatus],
  acp: null,
});
assert.equal(idleTool[0].state, 'idle');
assert.equal(idleTool[0].ready, false);
console.log('AI service routing checks passed');
