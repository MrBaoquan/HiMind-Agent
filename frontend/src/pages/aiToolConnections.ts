// 「工具接入」的信息架构：把三份注册表（MCP 目标 / 模型分发客户端 / ACP 执行器）
// 按工具身份合并成一行，每个工具在同屏里管好自己的全部接线。
//
// 为什么不把这个合并做进后端：三份清单分别由 MCP 探测、供应商簿记、ACP 登记产生，
// 端上就近合并能立刻验证结构，且不会把「工具身份」这个还在演进的映射固化成协议。
// 映射不确定的地方一律按事实显示（例如只有 MCP、没有模型分发能力的工具标「仅接入」），
// 不猜、不静默回落。

import type {
  AcpRuntimeProfile,
  AcpRuntimeProfileSnapshot,
  AIProviderImportStatus,
  CustomAIService,
  ManagedAIServiceSummary,
  McpTargetDescriptor,
} from '../services/agentApi';
import { acpPresets } from './acpProfileView.ts';
import { clientLabel } from '../utils/clientLabels.ts';

export type ToolCapabilities = { mcp: boolean; model: boolean; exec: boolean };

/**
 * 一个工具在一行里只能有一种状态，三选一（列表徽章、概览统计与筛选共用同一口径）：
 *   attention = 有东西坏了要修（配置异常 / 需更新 / 绑定不可读 / 配置漂移）；
 *   ready     = 本机内置，或至少一条接线有可核对的运行验证；
 *   unverified = 配置已写入或接通，但还没有运行验证；
 *   idle      = 尚未接通任何接线（多是用户未必想接的工具）。
 * 把「能接但没接」和「接坏了」分开，是为了让「待处理」只留真需要处理的，
 * 否则一屏十几个琥珀色标签，真正的异常反而被淹没。
 */
export type ToolState = 'attention' | 'idle' | 'ready' | 'unverified';

export type ToolConnection = {
  ready: boolean;
  needsAction: boolean;
  /** 稳定工具身份：MCP 目标 id / 模型客户端 target / ACP 的 `acp.<id>` 去掉前缀后同一个。 */
  key: string;
  name: string;
  mcp: McpTargetDescriptor | null;
  model: AIProviderImportStatus | null;
  exec: AcpRuntimeProfile | null;
  execStatus: string | null;
  capabilities: ToolCapabilities;
  detected: boolean;
  builtin: boolean;
  state: ToolState;
};

export const BUILTIN_TOOL_KEY = 'himind-ai';

export function isBindingStoreUnavailable(status?: AIProviderImportStatus | null): boolean {
  return status?.sync_reason_codes?.some(code => code.startsWith('binding_store_')) ?? false;
}

/** ACP 预设里的 providerId 就是工具身份（codex / opencode / github-copilot …）。 */
const execPresetKeys = new Set(acpPresets.map((preset) => preset.providerId));

/** 共享展示名优先；MCP 探测给了更具体的名字时用它，最后才回落到 id。 */
function displayName(key: string, mcp: McpTargetDescriptor | null, exec: AcpRuntimeProfile | null): string {
  const shared = clientLabel(key);
  if (shared !== key) return shared;
  if (mcp?.name) return mcp.name;
  if (exec?.display_name) return exec.display_name;
  return key;
}

export function toolState(item: ToolConnection): ToolState {
  if (isBindingStoreUnavailable(item.model)) return 'attention';
  if (item.model && ['needs_update', 'blocked', 'failed', 'conflict'].includes(item.model.sync_state ?? '')) return 'attention';
  if (item.model?.state === 'imported' && item.model.restart_required) return 'attention';
  if (item.builtin) return 'ready';
  const mcp = item.mcp;
  if (mcp && (mcp.state === 'needs_repair' || mcp.state === 'invalid_config')) return 'attention';
  if (mcp?.restart_required) return 'attention';
  if (item.exec?.enabled && ['unavailable', 'unsupported'].includes(item.execStatus ?? '')) return 'attention';
  const verifiedModel = item.model?.state === 'imported'
    && item.model.sync_state === 'synced'
    && item.model.verification_status === 'client_load_verified';
  const verifiedExecutor = Boolean(item.exec?.enabled && item.execStatus === 'ready');
  if (verifiedModel || verifiedExecutor) return 'ready';
  const hasConfiguredConnection = mcp?.state === 'configured'
    || item.model?.state === 'imported'
    || Boolean(item.exec?.enabled);
  return hasConfiguredConnection ? 'unverified' : 'idle';
}

export function modelReadinessLabel(status?: AIProviderImportStatus | null): string | null {
  if (!status) return null;
  if (isBindingStoreUnavailable(status)) return '绑定记录不可用';
  if (status.sync_state === 'blocked') return '客户端同步受阻';
  if (status.sync_state === 'needs_update') return '客户端配置待同步';
  if (status.sync_state === 'failed') return '客户端同步失败';
  if (status.sync_state === 'conflict') return '客户端配置存在外部修改';
  if (status.state !== 'imported') return null;
  if (status.restart_required) return '配置已写入，重启客户端后生效';
  if (status.verification_status === 'client_load_verified') {
    return status.sync_state === 'synced' ? '客户端加载已验证' : '客户端加载已验证，同步状态待确认';
  }
  if (status.verification_status === 'file_verified') return '配置文件已验证，客户端加载未验证';
  return '配置已写入，客户端加载未验证';
}

// 排序与状态解耦：内置置顶，其余按展示名（同名再按稳定 key）排。
// 状态只用于标签和筛选，不再决定位置——否则接好一个工具、探测一次、同步一次配置，
// 整张表就会重新洗牌，用户回来找不到刚才那一行。
// 工具身份 key 在改名后也不变，所以改名之外的操作不会让行跳动。

function compareTools(left: ToolConnection, right: ToolConnection): number {
  if (left.builtin !== right.builtin) return left.builtin ? -1 : 1;
  return left.name.localeCompare(right.name, 'zh-Hans-CN') || left.key.localeCompare(right.key);
}

export function buildToolConnections(input: {
  targets: McpTargetDescriptor[];
  clients: AIProviderImportStatus[];
  acp: AcpRuntimeProfileSnapshot | null;
}): ToolConnection[] {
  const map = new Map<string, ToolConnection>();
  const ensure = (key: string): ToolConnection => {
    let item = map.get(key);
    if (!item) {
      item = {
        key,
        name: key,
        mcp: null,
        model: null,
        exec: null,
        execStatus: null,
        capabilities: { mcp: false, model: false, exec: false },
        detected: false,
        builtin: key === BUILTIN_TOOL_KEY,
        state: 'idle',
        ready: false,
        needsAction: false,
      };
      map.set(key, item);
    }
    return item;
  };

  for (const target of input.targets) ensure(target.id).mcp = target;
  for (const client of input.clients) ensure(client.target).model = client;
  for (const profile of input.acp?.profiles ?? []) {
    const key = profile.provider_id.replace(/^acp\./i, '');
    const item = ensure(key);
    item.exec = profile;
    item.execStatus = input.acp?.providers.find(provider => provider.provider.replace(/^acp\./i, '') === key)?.status ?? null;
  }

  const items = [...map.values()].map((item) => {
    item.name = displayName(item.key, item.mcp, item.exec);
    item.capabilities = {
      mcp: Boolean(item.mcp),
      model: Boolean(item.model),
      exec: Boolean(item.exec) || execPresetKeys.has(item.key),
    };
    item.detected = Boolean(item.mcp?.detected || item.model?.client_detected || item.model?.state === 'imported' || item.exec);
    item.state = toolState(item);
    item.ready = item.state === 'ready';
    item.needsAction = item.state === 'attention';
    return item;
  });

  return items.sort(compareTools);
}

/** 模型来源的展示名：把簿记里的 `managed` / `custom:<id>` / 空值翻成人话。 */
export function modelSourceLabel(service: string | undefined | null, services: CustomAIService[], managed: ManagedAIServiceSummary): string {
  if (!service) return '未知来源';
  if (service === 'managed') return managed.available ? '工作台 AI 服务' : '工作台 AI 服务（未就绪）';
  if (service.startsWith('custom:')) {
    const id = service.slice('custom:'.length);
    return services.find((candidate) => candidate.id === id)?.display_name ?? '已删除的服务';
  }
  return '其他服务';
}
