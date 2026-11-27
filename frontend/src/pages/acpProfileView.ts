// AI 客户端（ACP）面板的纯逻辑：ID 派生、状态判读、预设清单。
// 命令行解析和 ACP 无关，放在 lib/commandLine.ts，这里转出去给面板和自检用。
// 这里刻意不依赖 tauri / react，方便 check-acp-profiles.mts 直接跑断言。

import { executableName, formatCommand, slugify, splitCommandLine } from '../lib/commandLine.ts';

// 转出去给面板和 check-acp-profiles.mts 用；上面那两个还要在本文件里计算 ID，所以单独 import。
export { executableName, formatCommand, slugify, splitCommandLine } from '../lib/commandLine.ts';

export type AcpPermissionPolicy = 'deny' | 'allow_once' | 'prompt';

export type AcpPermissionPolicyValue = AcpPermissionPolicy | string;

export type AcpPreset = {
  providerId: string;
  name: string;
  summary: string;
  command: string;
  version: string;
  permissionPolicy: AcpPermissionPolicy;
  requires: string;
  requiresLabel: string;
};

export type AcpProfileLike = {
  provider_id: string;
  display_name: string;
  executable: string;
  args: string[];
  version: string;
  permission_policy: AcpPermissionPolicyValue;
  enabled: boolean;
};

export type AcpProviderLike = {
  provider: string;
  status: string;
  capabilities?: Record<string, unknown>;
};

export type AcpProfileStatusTone = 'success' | 'danger' | 'neutral';

export type AcpProfileStatus = {
  tone: AcpProfileStatusTone;
  label: string;
  reason: string;
};

/** 后端 `probe_executables` 的一条结果：前置命令在不在、在哪、什么版本。 */
export type AcpExecutableReport = {
  available?: boolean;
  path?: string;
  version?: string;
  /** `path` = PATH 命中；`install_location` = 只在已知安装位置找到。 */
  source?: string;
  /** 配置目录存在但命令不在 PATH 时的旁证，只用于文案。 */
  config_dir?: string;
};

export type AcpExecutableReports = Record<string, AcpExecutableReport | undefined>;

const PROVIDER_ID_PATTERN = /^[A-Za-z0-9._-]{1,64}$/;

// 预设写死命令、版本和权限策略，用户只需要点一下「接入」。
export const acpPresets: AcpPreset[] = [
  {
    providerId: 'codex',
    name: 'Codex',
    summary: '接入 Codex，作为工作流的 AI 步骤执行。',
    command: 'npx -y @agentclientprotocol/codex-acp@1.12.0',
    version: '1.12.0',
    permissionPolicy: 'prompt',
    requires: 'npx',
    requiresLabel: 'Node.js（npx）',
  },
  {
    providerId: 'claude',
    name: 'Claude Agent',
    summary: '复用本机 Claude 的登录状态执行 AI 步骤。',
    command: 'npx -y @agentclientprotocol/claude-agent-acp@0.78.0',
    version: '0.78.0',
    permissionPolicy: 'prompt',
    requires: 'npx',
    requiresLabel: 'Node.js（npx）',
  },
  {
    providerId: 'opencode',
    name: 'OpenCode',
    summary: '接入本机安装的 OpenCode。',
    command: 'opencode acp',
    // 这里刻意不写死版本号：OpenCode 桌面版自带 CLI 的版本随安装目录变，
    // 写死的版本号只会在界面上骗人，真实版本由探测结果回填。
    version: '',
    permissionPolicy: 'prompt',
    requires: 'opencode',
    requiresLabel: 'OpenCode',
  },
  {
    providerId: 'github-copilot',
    name: 'GitHub Copilot',
    summary: '接入 GitHub Copilot CLI。',
    command: 'npx -y @github/copilot@1.0.83 --acp',
    version: '1.0.83',
    permissionPolicy: 'prompt',
    requires: 'npx',
    requiresLabel: 'Node.js（npx）',
  },
];

export const acpPolicyOptions: Array<{ value: AcpPermissionPolicy; label: string; description: string }> = [
  { value: 'prompt', label: '每次询问', description: 'Agent 需要授权时，在审批中心确认后继续。' },
  { value: 'deny', label: '不授权', description: '拒绝需要授权的操作，Agent 只做只读工作。' },
  { value: 'allow_once', label: '自动授权', description: '不询问，直接放行 Agent 的操作。' },
];

export function bareProviderId(value: string): string {
  return value.trim().replace(/^acp\./i, '');
}

/**
 * 算出一个存得下去的客户端 ID。
 * 顺序：手填 ID → 名称 → 可执行文件名。新建时统一小写，和预设、工作流侧的品牌识别
 * 一致（工作流按 `provider.includes('codex')` 这类小写子串判断）；编辑时沿用已存 ID，
 * 免得只改了个大小写就变成另一个客户端。
 */
export function resolveProviderId(input: { mode: 'create' | 'edit'; typedId: string; displayName: string; command: string }): string {
  const raw = bareProviderId(input.typedId) || slugify(input.displayName) || slugify(executableName(input.command));
  return input.mode === 'edit' ? raw : raw.toLowerCase();
}

export function validProviderId(value: string): boolean {
  return PROVIDER_ID_PATTERN.test(value);
}

/**
 * 预设的启动命令默认只写命令名（`opencode acp`），交给 PATH 解析——这样用户切换
 * Node / OpenCode 版本后配置依然有效。只有当命令名不在 PATH、却在本机已知安装位置
 * 找到时（桌面版自带 CLI 就是这种情况），才把绝对路径写进配置，否则用户明明装了
 * OpenCode，界面却只给一句「未安装」。
 */
export function presetCommand(preset: AcpPreset, executables: AcpExecutableReports = {}): string {
  const report = preset.requires ? executables[preset.requires] : undefined;
  const resolved = report?.source === 'install_location' ? (report.path ?? '').trim() : '';
  if (!resolved) return preset.command;
  const tokens = splitCommandLine(preset.command) ?? [];
  return formatCommand(resolved, tokens.slice(1));
}

/** 版本号的口径：探测到的真实版本优先，预设里写死的版本兜底。 */
export function presetVersion(preset: AcpPreset, executables: AcpExecutableReports = {}): string {
  const report = preset.requires ? executables[preset.requires] : undefined;
  return (report?.version ?? '').trim() || preset.version;
}

/** 编辑态的权限策略必须是后端认识的三个值，脏数据一律退回 deny。 */
export function normalizePolicy(value: AcpPermissionPolicyValue): AcpPermissionPolicy {
  return value === 'allow_once' ? 'allow_once' : value === 'prompt' ? 'prompt' : 'deny';
}

function stringValue(value: unknown): string {
  return typeof value === 'string' ? value : '';
}

const INSTALLATION_STAGES = [
  ['configuration', '配置', ['passed', 'failed']],
  ['executable', '启动程序', ['found', 'unavailable']],
  ['process', '启动', ['started', 'failed', 'not_started', 'not_probed']],
  ['adapter', '适配器', ['reported', 'not_reported', 'failed', 'not_probed']],
  ['authentication', '认证', ['passed', 'failed', 'not_probed']],
  ['protocol', '协议握手', ['passed', 'failed', 'not_probed']],
  ['inference', '推理', ['passed', 'failed', 'not_probed']],
] as const;

const INSTALLATION_STATUS: Record<string, string> = {
  passed: '通过', failed: '失败', found: '已找到', unavailable: '未找到',
  started: '已启动', not_started: '未启动', reported: '已报告身份',
  not_reported: '未报告身份', not_probed: '未探测', unknown: '未知',
};

// Only known reason codes become copy. Never render raw remote errors, args or env.
const INSTALLATION_REASON: Record<string, string> = {
  permission_policy_valid: '权限配置有效', permission_policy_invalid: '权限配置无效',
  absolute_file_resolved: '已解析绝对路径', executable_not_resolved: '未解析到程序文件',
  configuration_refresh_does_not_launch_commands: '刷新配置不启动命令',
  launcher_presence_does_not_verify_adapter: '启动程序存在不代表适配器可用',
  no_authentication_observation: '没有认证记录', no_acp_initialize_observation: '未执行协议握手',
  no_prompt_sent: '未发送推理请求', configuration_invalid: '配置无效',
  process_spawn_failed: '程序启动失败', owned_process_spawned: '本次诊断已启动程序',
  initialize_agent_info: '来自协议握手', initialize_omitted_agent_info: '握手未返回身份',
  initialize_accepted: '本次握手已通过', initialize_timeout: '协议握手超时',
  unsupported_protocol_version: '协议版本不支持', initialize_failed: '协议握手失败',
};

function recordValue(value: unknown): Record<string, unknown> | null {
  return value !== null && typeof value === 'object' && !Array.isArray(value)
    ? value as Record<string, unknown> : null;
}

export type AcpInstallationView = {
  available: boolean;
  fields: Array<{ label: string; value: string }>;
  checks: Array<{ id: string; label: string; state: string; status: string; reason: string }>;
  launchable: boolean;
  summary: AcpProfileStatus;
};

/** Passive projection of the existing report, scoped to this exact profile. */
export function acpInstallationView(profile: AcpProfileLike, provider?: AcpProviderLike): AcpInstallationView {
  const raw = recordValue(provider?.capabilities?.installation);
  const checks = recordValue(raw?.checks);
  const valid = provider?.provider === profile.provider_id
    && raw?.schema_version === 'runtime_installation.v1'
    && raw.provider_id === profile.provider_id && raw.instance_id === profile.provider_id
    && raw.execution_type === 'acp' && checks !== null
    && ['configuration_only', 'initialize_only'].includes(stringValue(raw.readiness_scope));
  if (!valid || !raw || !checks) return {
    available: false, fields: [], checks: [], launchable: false,
    summary: { tone: 'neutral', label: '待验证', reason: '未提供有效安装诊断。' },
  };
  const layers = INSTALLATION_STAGES.map(([id, label, allowed]) => {
    const check = recordValue(checks[id]);
    const observed = stringValue(check?.status);
    let state = (allowed as readonly string[]).includes(observed) ? observed : 'unknown';
    // Passive refresh cannot establish launch/auth/protocol/inference success.
    if (raw.readiness_scope === 'configuration_only' && id !== 'configuration' && id !== 'executable') state = 'not_probed';
    // initialize is not an authentication or inference probe.
    if (id === 'authentication' || id === 'inference') state = 'not_probed';
    return { id, label, state, status: INSTALLATION_STATUS[state], reason: INSTALLATION_REASON[stringValue(check?.reason)] || '未提供可识别原因' };
  });
  const state = (id: string) => layers.find(layer => layer.id === id)?.state;
  const absolute = stringValue(raw.resolved_executable);
  const pathResolved = /^(?:[A-Za-z]:[\\/]|\\\\|\/)/.test(absolute);
  const launchable = state('configuration') === 'passed' && state('executable') === 'found' && pathResolved;
  let summary: AcpProfileStatus = { tone: 'neutral', label: launchable ? '启动项可用' : '待验证', reason: '认证与推理尚未验证。' };
  if (state('protocol') === 'passed') summary = { tone: 'success', label: '握手通过', reason: '认证与推理尚未验证。' };
  const failures: Array<[string, string, string, string]> = [
    ['configuration', 'failed', '配置异常', '检查启动配置和权限策略。'],
    ['executable', 'unavailable', '程序未找到', '检查启动命令的完整路径。'],
    ['process', 'failed', '启动失败', '程序未能启动。'],
    ['adapter', 'failed', '适配器异常', '未能取得适配器身份。'],
    ['protocol', 'failed', '握手失败', '查看协议握手诊断。'],
  ];
  for (const [id, failed, label, reason] of failures) if (state(id) === failed) {
    summary = { tone: 'danger', label, reason }; break;
  }
  const detected = raw.detected_version_source === 'acp_initialize' && state('protocol') === 'passed'
    ? stringValue(raw.detected_version) : '';
  const source = ({ agent: 'Agent 配置', environment: '环境配置', discovered: '自动发现' } as Record<string, string>)[stringValue(raw.configuration_source)] || '其他来源';
  const kind = ({ bootstrap: '引导程序', launcher_script: '启动脚本', program: '程序文件' } as Record<string, string>)[stringValue(raw.executable_kind)] || '未确定';
  return {
    available: true, launchable, summary, checks: layers,
    fields: [
      { label: '配置实例', value: stringValue(raw.instance_id) },
      { label: '执行方式', value: 'ACP' },
      { label: '配置来源', value: source },
      { label: '配置命令', value: stringValue(raw.configured_executable) || '未提供' },
      { label: '解析路径', value: pathResolved ? absolute : '未解析' },
      { label: '程序类型', value: kind },
      { label: '填写版本', value: stringValue(raw.configured_version) || '未填写' },
      { label: '实测适配器版本', value: detected || '未测得' },
      { label: '版本依据', value: detected ? 'ACP 协议握手' : '尚无实测记录' },
      { label: '检查时间', value: stringValue(raw.checked_at) || '未提供' },
      { label: '检查范围', value: raw.readiness_scope === 'configuration_only' ? '配置与程序路径' : '启动与协议握手' },
    ],
  };
}

/**
 * 列表状态判读。「不可用」必须带得出原因，否则用户只会看到一个红色标签。
 * tone 对应 Pill 的 success / danger / neutral。
 */
export function acpProfileStatus(profile: AcpProfileLike, provider?: AcpProviderLike): AcpProfileStatus {
  if (!profile.enabled) return { tone: 'neutral', label: '已停用', reason: '' };
  const installation = acpInstallationView(profile, provider);
  if (installation.available) return installation.summary;
  if (provider?.capabilities?.installation !== undefined || (provider && provider.provider !== profile.provider_id)) return installation.summary;
  if (provider?.status === 'ready') return installation.summary;
  if (provider?.status === 'unsupported') {
    return {
      tone: 'danger',
      label: '配置异常',
      reason: stringValue(provider.capabilities?.error) || '该客户端不被支持，请检查启动命令。',
    };
  }
  const capabilities = provider?.capabilities;
  if (capabilities?.executable_available === false) {
    return { tone: 'danger', label: '不可用', reason: `未找到命令 ${profile.executable}，请点「编辑」填写它的完整路径。` };
  }
  if (capabilities?.permission_policy_valid === false) {
    return { tone: 'danger', label: '不可用', reason: '权限策略无效，请重新选择。' };
  }
  return {
    tone: 'danger',
    label: '不可用',
    reason: stringValue(capabilities?.executable_error) || '启动命令不可用，请检查路径和参数。',
  };
}
