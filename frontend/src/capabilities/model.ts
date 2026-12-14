import type { BuiltinAIMcpServer, CodexSkillStatusItem, ExpertSummary, ExtensionDesiredItem, InstructionPackDraft, PluginItem, WorkflowCenterSnapshot } from '../services/agentApi';
import type { AssetPack } from '../services/assetPacks';
import type { InstalledKind, NavigationTarget } from '../types';
import { pluginNeedsRepair } from '../pages/pluginHealth.ts';
import type { SearchCapability } from '../search/model';

export const capabilityTypes = { plugin: '插件', skill: '技能', workflow: '工作流', expert: '专家', instruction: '项目规则', asset_pack: '素材包', mcp: 'MCP 工具', unknown: '未分类' } as const;
export type CapabilityType = keyof typeof capabilityTypes;
export const capabilitySources = { builtin: '系统内置', organization: '组织分配', personal: '个人管理', development: '本机开发', external: '外部接入', unknown: '来源未确认' } as const;
export type CapabilitySource = keyof typeof capabilitySources;
export const capabilityStates = { enabled: '已启用', disabled: '已停用', attention: '需检查', recorded: '已有记录', unknown: '状态待确认' } as const;
export type CapabilityState = keyof typeof capabilityStates;
export type RuleMetadata = { id: string; name: string; version: string; description: string; source: string; origin: string; digest: string; publishedAt?: string | null; confirmedAt?: string | null; testedAt?: string | null; updatedAt: string };
export type AssetMetadata = { id: string; name: string; version: string; description: string; source: string; origin: string; digest: string; installed: boolean; needsCheck: boolean };
export type CapabilityRecord = { key: string; id: string; kind: CapabilityType; name: string; description: string; source: CapabilitySource; sourceLabel: string; version: string; versionLabel: string; states: CapabilityState[]; stateLabel: string; target: NavigationTarget; policyTarget?: NavigationTarget; search: string; stale: boolean };
export type CapabilityInputs = { plugins: PluginItem[]; skills: CodexSkillStatusItem[]; workflows: WorkflowCenterSnapshot | null; experts: ExpertSummary[]; managed: ExtensionDesiredItem[]; pluginFacts?: PluginItem[]; skillFacts?: CodexSkillStatusItem[]; mcp: BuiltinAIMcpServer[]; probes?: Record<string, { pending: boolean; result?: { ok: boolean } }>; rules: RuleMetadata[]; assets: AssetMetadata[] };
export function capabilitySearchItem(item: CapabilityRecord): SearchCapability { return { id: item.id, sourceIdentity: item.key, kind: item.kind === 'unknown' ? 'policy' : item.kind, kindLabel: capabilityTypes[item.kind], target: item.target, name: item.name, description: item.description, source: item.sourceLabel, status: `${item.stale ? '上次记录 · ' : ''}${item.stateLabel}`, version: item.versionLabel }; }
const textMetadata = (value: unknown) => typeof value === 'string' ? value : '';
export function ruleMetadata(draft: InstructionPackDraft): RuleMetadata {
  if (typeof draft?.manifest?.id !== 'string' || !draft.manifest.id || typeof draft.manifest.name !== 'string' || typeof draft.manifest.version !== 'string') throw new Error('CAPABILITY_METADATA_INVALID');
  return { id: draft.manifest.id, name: draft.manifest.name, version: draft.manifest.version, description: textMetadata(draft.manifest.description), source: textMetadata(draft.source), origin: textMetadata(draft.candidate_path) || textMetadata(draft.source_path), digest: textMetadata(draft.published_digest) || textMetadata(draft.candidate_sha256), publishedAt: textMetadata(draft.published_at), confirmedAt: textMetadata(draft.confirmed_at), testedAt: textMetadata(draft.tested_at), updatedAt: textMetadata(draft.updated_at) };
}
export function assetMetadata(pack: AssetPack): AssetMetadata {
  if (typeof pack?.id !== 'string' || !pack.id || typeof pack.name !== 'string' || typeof pack.version !== 'string' || typeof pack.installed !== 'boolean') throw new Error('CAPABILITY_METADATA_INVALID');
  return { id: pack.id, name: pack.name, version: pack.version, description: textMetadata(pack.description), source: textMetadata(pack.source), origin: textMetadata(pack.path), digest: textMetadata(pack.content_sha256), installed: pack.installed, needsCheck: Boolean(pack.conflicted || pack.integrity === 'invalid' || pack.integrity_error) };
}
function sourceOf(raw = '', fallback: CapabilitySource = 'unknown'): CapabilitySource {
  const value = raw.toLowerCase();
  if (/builtin|built-in|system/.test(value)) return 'builtin';
  if (/organization|organisation|managed|control_plane/.test(value)) return 'organization';
  if (/development|dev_mount|workspace_dev/.test(value)) return 'development';
  if (/local_authoring|personal|user|local/.test(value)) return 'personal';
  if (/market|github|external|import/.test(value)) return 'external';
  return fallback;
}
const kindOf = (value: string): CapabilityType => Object.prototype.hasOwnProperty.call(capabilityTypes, value) ? value as CapabilityType : 'unknown';
const manager = (kind: InstalledKind, id?: string, version?: string, source?: string): NavigationTarget => ({ page: 'installed', kind, assetId: id, assetVersion: version, assetSource: source, capabilityView: 'manage' });
export function isOpaqueCapabilityId(value: string) { return /^[a-f0-9]{48,}$/i.test(value); }

/** Safe metadata only. Enablement is not runtime availability or an execution grant. */
export function projectCapabilities(input: CapabilityInputs, staleKinds: ReadonlySet<CapabilityType> = new Set()): CapabilityRecord[] {
  const rows: CapabilityRecord[] = [];
  const policies = new Map(input.managed.map(item => [`${item.asset_kind}:${item.asset_key}`, item]));
  const seen = new Set<string>();
  const add = (item: Omit<CapabilityRecord, 'key' | 'versionLabel' | 'sourceLabel' | 'search' | 'stale'> & { origin?: string; versionLabel?: string; policyOnly?: boolean }) => {
    const sourceLabel = capabilitySources[item.source];
    const name = item.name === item.id && isOpaqueCapabilityId(item.id)
      ? `${capabilityTypes[item.kind]} · ${item.id.slice(0, 8)}`
      : item.name;
    const key = [item.kind, item.id, item.version, item.source, item.origin || '', item.policyOnly ? 'policy' : 'owned'].map(encodeURIComponent).join(':');
    if (rows.some(row => row.key === key)) return;
    const { origin: _origin, policyOnly: _policy, ...record } = item;
    rows.push({ ...record, name, key, versionLabel: item.versionLabel ?? (item.version ? `v${item.version}` : '未记录版本'), sourceLabel, search: [item.id, name, item.description, item.version, sourceLabel, capabilityTypes[item.kind], item.stateLabel].join(' ').toLocaleLowerCase(), stale: staleKinds.has(item.kind) });
    seen.add(`${item.kind}:${item.id}`);
  };
  const plugin = (item: PluginItem, policy?: ExtensionDesiredItem) => {
    const source = policy ? sourceOf(policy.source, policy.management === 'builtin' ? 'builtin' : 'organization') : item.development ? 'development' : item.governance === 'required' ? 'builtin' : sourceOf(item.governance, 'personal');
    const repair = pluginNeedsRepair(item); const states: CapabilityState[] = [item.enabled === true ? 'enabled' : item.enabled === false ? 'disabled' : 'unknown', ...(repair ? ['attention' as const] : [])];
    add({ id: item.id, kind: 'plugin', name: item.name || policy?.name || item.id, version: item.version || '', source, description: item.description || '', states, stateLabel: [item.enabled === true ? '已启用' : item.enabled === false ? '已停用' : '启用状态待确认', repair ? '需检查' : ''].filter(Boolean).join(' · '), target: manager(policy ? 'policy' : 'plugin', item.id, item.version, capabilitySources[source]), origin: item.path || '', policyOnly: Boolean(policy) });
  };
  const skill = (item: CodexSkillStatusItem, policy?: ExtensionDesiredItem) => {
    const manifest = item.record.manifest, readiness = item.readiness.state;
    const source = policy ? sourceOf(policy.source, policy.management === 'builtin' ? 'builtin' : 'organization') : item.record.development ? 'development' : sourceOf(manifest.scope, 'personal');
    const attention = ['blocked', 'unavailable', 'degraded', 'missing_dependencies'].includes(readiness);
    add({ id: manifest.id, kind: 'skill', name: manifest.name, version: manifest.version, source, description: manifest.description || '', states: attention ? ['attention'] : readiness === 'ready' ? ['recorded'] : ['unknown'], stateLabel: attention ? '需检查' : readiness === 'ready' ? item.rendered ? '已分发 · 已就绪' : '已就绪 · 未分发' : '就绪状态待确认', target: manager(policy ? 'policy' : 'skill', manifest.id, manifest.version, capabilitySources[source]), origin: item.record.root, policyOnly: Boolean(policy) });
  };
  input.plugins.filter(item => item.kind !== 'provider').forEach(item => plugin(item));
  input.skills.forEach(item => skill(item));
  for (const item of input.workflows?.workflows || []) {
    const policy = policies.get(`workflow:${item.package.id}`), source = item.development ? 'development' : sourceOf(item.source, policy ? 'organization' : 'personal');
    add({ id: item.package.id, kind: 'workflow', name: item.package.name, version: item.package.version, source, description: item.package.description, states: [item.enabled ? 'enabled' : 'disabled'], stateLabel: item.enabled ? '已启用' : '已停用', target: manager('workflow', item.package.id, item.package.version, capabilitySources[source]), ...(policy ? { policyTarget: manager('policy', policy.asset_key, policy.desired_version, capabilitySources[source]) } : {}) });
  }
  for (const issue of input.workflows?.library_issues || []) add({ id: issue.package_id, kind: 'workflow', name: issue.package_id || '无法读取的工作流记录', version: issue.version, source: 'unknown', description: '此安装记录未能读取，打开来源管理核对。', states: ['attention'], stateLabel: '读取需检查', target: manager('workflow', issue.package_id || undefined, issue.version, capabilitySources.unknown), origin: 'unreadable' });
  for (const item of input.experts) { const source = item.builtin ? 'builtin' : 'personal'; add({ id: item.id, kind: 'expert', name: item.name, version: item.version, source, description: item.description, states: ['recorded'], stateLabel: item.active ? '当前选择' : '已安装', target: manager('expert', item.id, item.version, capabilitySources[source]), origin: item.digest }); }
  for (const item of input.rules) { const source = sourceOf(item.source); add({ id: item.id, kind: 'instruction', name: item.name, version: item.version, source, description: item.description, states: ['recorded'], stateLabel: item.publishedAt ? '已发布规则' : item.confirmedAt ? '已确认' : item.testedAt ? '已检查' : '规则草稿', target: manager('instruction', item.id, item.version, capabilitySources[source]), origin: `${item.origin}:${item.digest}` }); }
  for (const item of input.assets.filter(item => item.installed)) { const source = sourceOf(item.source); add({ id: item.id, kind: 'asset_pack', name: item.name, version: item.version, source, description: item.description, states: ['recorded', ...(item.needsCheck ? ['attention' as const] : [])], stateLabel: item.needsCheck ? '已安装 · 需检查' : '已安装', target: manager('asset_pack', item.id, item.version, capabilitySources[source]), origin: `${item.origin}:${item.digest}` }); }
  for (const item of input.mcp) {
    const probe = input.probes?.[item.server_name];
    const failed = probe && !probe.pending && probe.result?.ok === false;
    add({ id: item.server_name, kind: 'mcp', name: item.display_name || item.server_name, version: '', source: 'external', description: 'MCP 工具连接；测试结果请到来源管理核对。', states: [item.enabled ? 'enabled' : 'disabled', ...(failed ? ['attention' as const] : [])], stateLabel: !item.enabled ? '已停用' : failed ? '已启用 · 上次测试未通过' : probe?.pending ? '已启用 · 正在测试' : probe?.result?.ok ? '已启用 · 上次测试通过' : '已启用 · 未测试', target: manager('mcp', item.server_name, undefined, capabilitySources.external) });
  }
  for (const policy of input.managed) {
    if (seen.has(`${policy.asset_kind}:${policy.asset_key}`)) continue;
    const fact = policy.asset_kind === 'plugin' ? input.pluginFacts?.find(item => item.id === policy.asset_key) : undefined;
    const skillFact = policy.asset_kind === 'skill' ? input.skillFacts?.find(item => item.record.manifest.id === policy.asset_key) : undefined;
    if (fact) { plugin(fact, policy); continue; }
    if (skillFact) { skill(skillFact, policy); continue; }
    const kind = kindOf(policy.asset_kind), source = sourceOf(policy.source, policy.management === 'builtin' ? 'builtin' : 'organization');
    add({ id: policy.asset_key, kind, name: policy.name || policy.asset_key, version: policy.desired_version || '', versionLabel: policy.desired_version ? `期望 v${policy.desired_version}` : '策略记录', source, description: '分配策略已记录，实际安装与可操作范围请到来源管理核对。', states: ['recorded'], stateLabel: policy.desired_state === 'absent' ? '策略要求移除' : policy.desired_state === 'optional' ? '可选策略' : '分配策略', target: manager('policy', policy.asset_key, policy.desired_version, capabilitySources[source]), origin: policy.product_id, policyOnly: true });
  }
  const order = Object.keys(capabilityTypes);
  return rows.sort((a, b) => order.indexOf(a.kind) - order.indexOf(b.kind) || a.name.localeCompare(b.name) || b.version.localeCompare(a.version, undefined, { numeric: true }) || a.key.localeCompare(b.key));
}
