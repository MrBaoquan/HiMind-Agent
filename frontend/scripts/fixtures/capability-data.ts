import type { CapabilityInputs } from '../../src/capabilities/model';
import type { InstructionPackDraft } from '../../src/services/agentApi';
import type { AssetPack } from '../../src/services/assetPacks';
export const rule = { manifest: { id: 'rule.delivery', name: '交付规则', version: '2.0.0', description: '交付前检查规范' }, instructions: 'SECRET_RULE_BODY', files: { 'private.md': 'SECRET_RULE_FILE' }, source: 'local_authoring', candidate_path: 'C:/fixture/rules', candidate_sha256: 'rule-digest', updated_at: '2026-12-02' } as InstructionPackDraft;
export const asset = { id: 'asset.delivery', name: '交付素材', version: '3.0.0', description: '报告素材模板', path: 'C:/fixture/assets', source: 'local', installed: true, content_sha256: 'asset-digest', resources: [{ id: 'private', type: 'file', path: 'SECRET_ASSET_FILE' }], license: 'MIT' } as AssetPack;
export function capabilityInput(pluginCount = 1): Omit<CapabilityInputs, 'rules' | 'assets'> {
  return {
    plugins: Array.from({ length: pluginCount }, (_, index) => ({ id: `plugin-${String(index).padStart(3, '0')}`, name: `交付插件 ${String(index).padStart(3, '0')}`, version: '1.2.0', enabled: index !== 2, status: index === 2 ? 'failed' : 'ready', development: index === 1, path: `C:/fixture/plugin/${index}`, description: index === 3 ? '长中文说明用于验证能力条目能够稳定换行，不将主要操作挤出窗口。'.repeat(4) : '检查交付内容' })),
    skills: [{ record: { root: 'C:/fixture/skill', manifest: { id: 'skill.delivery', name: '交付技能', version: '1.0.0', scope: 'personal', description: '技能元数据' } }, readiness: { state: 'ready' }, rendered: true }] as CapabilityInputs['skills'],
    workflows: { workflows: [{ package: { id: 'workflow.delivery', name: '交付工作流', version: '4.0.0', description: '逐步检查交付' }, enabled: false, source: 'organization' }], library_issues: [{ package_id: 'workflow.broken', version: '1.0.0' }] } as CapabilityInputs['workflows'],
    experts: [{ id: 'expert.delivery', name: '交付专家', version: '1.0.0', builtin: true, description: '检查交付证据', digest: 'expert-digest', active: true }] as CapabilityInputs['experts'],
    managed: [
      { asset_kind: 'workflow', asset_key: 'workflow.delivery', desired_version: '4.0.0', management: 'organization_managed', source: 'organization', name: '交付工作流', product_id: 'product', desired_state: 'present', intent: 'required' },
      { asset_kind: 'plugin', asset_key: 'managed-plugin', desired_version: '5.0.0', management: 'organization_managed', source: 'organization', name: '分配交付插件', product_id: 'product', desired_state: 'present', intent: 'required' },
      { asset_kind: 'future-type', asset_key: 'future', desired_version: '1.0.0', management: 'organization_managed', source: 'organization', name: '未来类型记录', product_id: 'product', desired_state: 'present', intent: 'required' },
    ],
    pluginFacts: [{ id: 'managed-plugin', version: '5.0.0', enabled: false, name: '分配交付插件', governance: 'managed' }],
    mcp: [{ server_name: 'mcp-delivery', display_name: '交付 MCP', enabled: true, command: 'SECRET_MCP_COMMAND', args: ['SECRET_MCP_ARG'], env: { KEY: 'SECRET_MCP_ENV' }, headers: { Authorization: 'SECRET_MCP_HEADER' } }] as CapabilityInputs['mcp'],
    probes: { 'mcp-delivery': { pending: false, result: { ok: false } } },
  };
}
