import { strict as assert } from 'node:assert';
import { SETTINGS_CATALOG, settingsFieldMatches } from '../src/settingsCatalog.ts';
import { settingsWindowTarget } from '../src/settingsWindowTarget.ts';
import { settingsRoute } from '../src/settingsRoutes.ts';

assert.equal(new Set(SETTINGS_CATALOG.map(field => field.id)).size, SETTINGS_CATALOG.length);
const cases = [
  ['开机自启', 'general', undefined], ['完全放行', 'approval', undefined], ['Unreal', 'tooling', 'tools'],
  ['存储占用', 'data', 'storage'], ['数据目录', 'data', 'storage'], ['等待确认时间', 'approval', undefined],
  ['审批提醒', 'notifications', undefined], ['备份', 'data', 'backup'], ['微信', 'channels', 'personal-im'],
  ['远程控制', 'tooling', 'remote-clients'], ['技能', 'tooling', 'skills'], ['GitHub', 'accounts', undefined],
  ['模型', 'model-services', undefined], ['范围授权', 'approval', undefined], ['纸感', 'appearance', undefined],
  ['密度', 'appearance', undefined], ['Webhook', 'channels', 'outbound'],
  ['运行环境', 'diagnostics', 'environment'], ['环境存储', 'diagnostics', 'environment'],
  ['API密钥', 'model-services', undefined], ['模型中转', 'model-services', undefined],
  ['推送订阅', 'notifications', undefined], ['自动通过', 'approval', undefined],
] as const;
for (const [query, key, tab] of cases) {
  const first = settingsFieldMatches(query)[0];
  assert.ok(first, `Missing search: ${query}`);
  assert.equal(first.key, key, query);
  assert.equal(first.tab, tab, query);
}
for (const field of SETTINGS_CATALOG) assert.ok(settingsFieldMatches(field.label).some(hit => hit.id === field.id), field.label);
for (const [section, tab, expected, expectedTab] of [
  ['services', 'personal-im', 'channels', 'personal-im'], ['services', 'remote-clients', 'tooling', 'remote-clients'],
  ['services', 'connectors', 'connectors', null], ['diagnostics', 'backup', 'data', 'backup'],
  ['environment', '', 'diagnostics', 'environment'], ['diagnostics', 'environment', 'diagnostics', 'environment'],
  ['diagnostics', 'storage', 'data', 'storage'], ['backup', '', 'data', 'backup'], ['logs', '', 'diagnostics', 'logs'],
] as const) {
  const route = settingsRoute({ section, tab });
  assert.equal(route.section, expected); assert.equal(route.tab, expectedTab);
}
assert.equal(settingsRoute({ section: 'not-real' }).section, 'general');
assert.equal(settingsWindowTarget({ panel: 'ai', aiTab: 'mcp' }).railKey, 'tool-integrations');
assert.equal(settingsWindowTarget({ section: 'executors' }).railKey, 'executors');
assert.equal(settingsWindowTarget({ panel: 'ai', aiTab: 'gateway' }).railKey, 'model-services');
assert.equal(settingsWindowTarget({ field: 'model-routes' }).aiTab, 'routes');
const instance = settingsWindowTarget({ field: 'executor-opencode-instance-acp.Custom_v2' });
assert.equal(instance.railKey, 'executors');
assert.equal(instance.field, 'executor-opencode-instance-acp.Custom_v2');
console.log(`Settings catalog: ${SETTINGS_CATALOG.length} unique fields, ${cases.length} search paths, exact labels and nine legacy routes passed.`);
