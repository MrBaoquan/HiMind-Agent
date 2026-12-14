import assert from 'node:assert/strict';
import { assetMetadata, capabilitySearchItem, capabilityTypes, isOpaqueCapabilityId, projectCapabilities, ruleMetadata } from '../src/capabilities/model.ts';
import { searchCatalog } from '../src/search/model.ts';
import { capabilityInput, rule, asset } from './fixtures/capability-data.ts';
import type { CapabilityInputs } from '../src/capabilities/model.ts';
const input = { ...capabilityInput(4), rules: [ruleMetadata(rule)], assets: [assetMetadata(asset)] };
const rows = projectCapabilities(input);
assert.deepEqual(new Set(rows.map(item => item.kind)), new Set(Object.keys(capabilityTypes)));
assert.ok(!rows.some(item => item.kind === 'policy'), 'policy is a management source, not a capability kind');
const targets = rows.map(item => item.target).filter(item => typeof item !== 'string');
assert.ok(targets.every(item => item.page === 'installed' && item.capabilityView === 'manage'));
assert.equal(rows.find(item => item.id === 'managed-plugin')?.source, 'organization');
assert.equal(rows.find(item => item.id === 'managed-plugin')?.version, '5.0.0');
assert.equal(rows.find(item => item.id === 'workflow.delivery')?.policyTarget?.kind, 'policy');
assert.equal(rows.find(item => item.id === 'future')?.kind, 'unknown');
const opaqueId = 'f'.repeat(64);
const opaque = projectCapabilities({ ...input, plugins: [{ id: opaqueId, enabled: true } as never] }).find(item => item.id === opaqueId)!;
assert.equal(opaque.name, '插件 · ffffffff');
assert.equal(opaque.versionLabel, '未记录版本');
assert.equal(isOpaqueCapabilityId(opaque.id), true);
assert.equal(isOpaqueCapabilityId('com.himind.delivery'), false);
console.log('PASS actual-types-policy-source-unknown-type-and-owner-targets');

const plugin = input.plugins[0];
const duplicateInput = { ...input, plugins: [plugin, plugin, { ...plugin, version: '2.0.0' }, { ...plugin, path: 'C:/other-origin' }], skills: [{ ...input.skills[0], record: { ...input.skills[0].record, manifest: { ...input.skills[0].record.manifest, id: plugin.id, name: plugin.name } } }] } as CapabilityInputs;
const distinct = projectCapabilities(duplicateInput).filter(item => item.id === plugin.id);
assert.equal(distinct.length, 4, 'identical records dedupe; kind/version/origin identities remain separate');
assert.equal(new Set(distinct.map(item => item.key)).size, 4);
console.log('PASS same-name-kind-version-origin-identity');

const disabled = rows.find(item => item.id === 'plugin-002')!;
assert.ok(disabled.states.includes('disabled') && disabled.states.includes('attention'));
const mcp = rows.find(item => item.kind === 'mcp')!;
assert.ok(mcp.states.includes('enabled') && mcp.states.includes('attention'));
assert.ok(mcp.stateLabel.includes('上次测试未通过'));
assert.ok(rows.some(item => item.id === 'workflow.broken' && item.states.includes('attention')));
const stale = projectCapabilities(input, new Set(['instruction', 'mcp']));
assert.ok(stale.filter(item => ['instruction', 'mcp'].includes(item.kind)).every(item => item.stale));
assert.ok(!stale.find(item => item.kind === 'plugin')?.stale);
console.log('PASS independent-enablement-attention-broken-and-stale-facts');

const projected = JSON.stringify(rows), searchable = JSON.stringify(rows.map(capabilitySearchItem));
for (const token of ['SECRET_RULE_BODY', 'SECRET_RULE_FILE', 'SECRET_ASSET_FILE', 'SECRET_MCP_COMMAND', 'SECRET_MCP_ARG', 'SECRET_MCP_ENV', 'SECRET_MCP_HEADER']) {
  assert.ok(!projected.includes(token)); assert.ok(!searchable.includes(token));
}
const search = query => searchCatalog(query, { work: [], results: [], registry: null, capabilities: rows.map(capabilitySearchItem) }).filter(item => item.category === 'capabilities');
for (const id of ['rule.delivery', 'asset.delivery', 'mcp-delivery']) { const found = search(id); assert.equal(found.length, 1); assert.deepEqual(found[0].action.target, rows.find(item => item.id === id)?.target); }
assert.equal(search('3.0.0')[0].action.target.assetVersion, '3.0.0');
console.log('PASS metadata-only-search-original-version-targets-no-contents-or-secrets');

for (const malformed of [null, {}, { manifest: { id: {}, name: 'x', version: '1' } }]) assert.throws(() => ruleMetadata(malformed as never), /CAPABILITY_METADATA_INVALID/);
for (const malformed of [null, {}, { id: 'x', name: 'x', version: '1', installed: 'true' }]) assert.throws(() => assetMetadata(malformed as never), /CAPABILITY_METADATA_INVALID/);
assert.equal(ruleMetadata({ ...rule, source: {} } as never).source, '');
assert.equal(projectCapabilities({ ...input, assets: [{ ...input.assets[0], installed: false }] }).filter(item => item.kind === 'asset_pack').length, 0);
assert.equal(projectCapabilities({ ...input, plugins: [{ id: 'provider', kind: 'provider' }] }).filter(item => item.id === 'provider').length, 0);
console.log('PASS malformed-supplements-uninstalled-assets-and-provider-exclusions');
