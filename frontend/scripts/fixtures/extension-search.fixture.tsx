import React, { useState } from 'react';
import { createRoot } from 'react-dom/client';
import { ConfirmProvider } from '/src/components/ConfirmDialog';
import { InstalledPage } from '/src/pages/InstalledPage';
import { ExtensionsPage } from '/src/pages/ExtensionsPage';
import { ExtensionDevelopmentPage } from '/src/pages/ExtensionDevelopmentPage';
import { PluginsPage } from '/src/pages/PluginsPage';
import { SkillsWorkspacePage } from '/src/pages/SkillsWorkspacePage';
import { WorkflowsPage } from '/src/pages/WorkflowsPage';
import { AssetPackPanel } from '/src/components/AssetPackPanel';
import { ExpertStudioPanel } from '/src/components/ExpertStudioPanel';
import { InstructionProjectionPanel } from '/src/components/InstructionProjectionPanel';
import { McpConnectionsPanel } from '/src/components/McpConnectionsPanel';
import { ManagedCapabilitiesPanel } from '/src/pages/ManagedCapabilitiesPage';
import { ExtensionSearch } from '/src/components/ExtensionSearch';
import { agentApi } from '/src/services/agentApi';
import { assetPacks } from '/src/services/assetPacks';
import '/styles.css';

const noop = () => {};
const forbidden = async () => { throw new Error('Fixture disallows mutations'); };
const props = values => ({ onRefresh: noop, onLoadPresets: async () => ({presets:[]}), ...values });
const workspace = { root: 'C:/fixture', enabled: true };
const alignment = new URLSearchParams(location.search).has('alignment');
const alignmentWorkflows = [{ workflow_id: 'fixture.release', name: '发布前检查', version: '1.0.0', description: '构建验证与交付检查', source: 'local', managed: false }];
const polishScenario = new URLSearchParams(location.search).get('ui-polish');
const largeMarket = new URLSearchParams(location.search).has('large-market');
const longName = '软件分发助手 · '.repeat(12) + '长中文名称';
const pluginFailureScenario = new URLSearchParams(location.search).has('plugin-failure');
const brand = { url: 'data:image/svg+xml,%3Csvg xmlns=%22http://www.w3.org/2000/svg%22 viewBox=%220 0 32 32%22%3E%3Crect width=%2232%22 height=%2232%22 rx=%227%22 fill=%22%23266b72%22/%3E%3Ccircle cx=%2216%22 cy=%2216%22 r=%226%22 fill=%22white%22/%3E%3C/svg%3E', source: 'author' };
const polishSkill = { skill_id: 'fixture.release-skill', version: '1.4.1', name: longName, description: '用于桌面项目分发和版本检查。', source: 'local', icon: brand,
  risk_summary: 'read_only_by_default; publish_requires_user_confirmation_and_agent_oauth_scope', signature: 'fixture-signature' };
const largeMarketSkills = largeMarket ? Array.from({ length: 6038 }, (_, index) => ({
  ...polishSkill, skill_id: `fixture.large.${index}`, name: `边界技能 ${String(index).padStart(4, '0')}`,
})) : [];
const polishWorkflow = { package: { id: 'fixture.named-workflow', name: '用名称显示角色的工作流', version: '1.0.0', description: '验收角色展示',
  roles: { 'internal-reviewer': { label: '发布复核员' } }, steps: [{ id:'review', title:'复核发布结果', kind:'manual', role_id:'internal-reviewer', depends_on: [] }],
  execution_policy: 'strict', supported_runtimes: [], artifacts: [] }, source:'local', enabled: true, metrics: { terminal_runs: 0 } };
const pack = { id: 'fixture.cover', name: '艺路 cover-key', version: '1.0.0', description: '封面艺术用途', tags: ['品牌'], path: 'C:/fixture/asset-packs/cover', source: 'workspace', license: 'fixture', installed: true, content_sha256: 'a'.repeat(64), resources: [] };
const updateCatalogItem = {
  plugin_id: 'fixture.update-plugin', name: '可更新插件', description: '插件版本状态验收。',
  governance: 'optional', version: '2.0.0', release_notes: '', min_agent_version: '',
  artifact_id: 'fixture.update-plugin@2.0.0', file_size: 0, sha256: 'fixture-update-digest',
};
const opaquePluginId = '01742b7aa61666f9eccf12bfa704bad75a7284cb697a6089eafb25e817eea470';
const pluginItems = pluginFailureScenario ? [
  {
    id: 'com.fixture.long-plugin-name',
    name: '运行异常的插件 · '.repeat(5) + '状态恢复专用',
    version: '',
    description: '用于核对失败原因、版本缺失和就近恢复入口。',
    enabled: true,
    status: 'failed',
    error: 'missing field storage',
    failure_count: 4,
    last_failure_at: Date.now() / 1000,
    circuit_open: true,
    source: 'local',
    views: [],
  },
  {
    id: opaquePluginId,
    name: opaquePluginId,
    author_name: '未知作者',
    version: '',
    description: '用于核对哈希名称、未知作者和缺失版本的回退。',
    development: true,
    enabled: true,
    status: 'ready',
    source: 'local',
    entry_size: null,
    views: [],
  },
  { id: 'fixture.disabled-plugin', name: '已停用插件', version: '1.2.0', enabled: false, status: 'ready', source: 'local', views: [] },
  { id: 'fixture.update-plugin', name: '可更新插件', version: '1.0.0', enabled: true, status: 'ready', source: 'local', views: [] },
  {
    id: 'fixture.corrupt-plugin', name: '损坏来源插件', version: '2.1.0', enabled: true, status: 'failed',
    error: 'source archive is corrupted', failure_count: 2, last_failure_at: Date.now() / 1000,
    circuit_open: false, source: 'local', views: [],
  },
] : [{ id: 'fixture.plugin', name: '插件 cover-key', version: '1.0.0', description: '封面工具', enabled: true, status: 'ready', views: [] }];
let assetError = false;
let assetPackCount = 1;
let allowMarketRecovery = false;
assetPacks.request = async operation => {
  if (assetError) throw new Error('素材包读取失败：测试来源暂不可用');
  if (operation === 'list') return { items: Array.from({length: assetPackCount}, (_, index) => index ? {...pack, id: `fixture.cover.${index}`, name: `素材包长列表 ${index}`} : pack), total: assetPackCount, warnings: [] };
  if (operation === 'catalog.list') return { assets: [], warnings: [] };
  throw new Error('Unexpected fixture asset operation: ' + operation);
};
agentApi.instructionPackDrafts = async () => Array.from({length: 7}, (_, index) => ({ manifest: { id: 'fixture.rule.' + index, name: '规则 cover-key ' + index, version: '1.0.0', description: '项目规则用途' }, source: 'fixture', tested_at: 'fixture', confirmed_at: 'fixture', published_at: 'fixture' }));
agentApi.extensionDevelopmentReadiness = async () => ({ ready: true, executor: 'kernel', kernel: {go:{installed:true}}, tools: [], warnings: [] });
const mcp = { servers: [{ server_name: 'fixture-cover-key', display_name: '封面工具 cover-key', transport: 'stdio', command: 'fixture', args: [], enabled: true }], catalog: { entries: [], sources: [], warnings: [] }, probes: {}, loading: false, draft: null, busy: '', error: '', notice: '', confirmDelete: '' };
const installedPanels = {
  plugin: () => <PluginsPage {...props({
    registry: { items: pluginItems, registry_ready: true },
    catalog: pluginFailureScenario ? [updateCatalogItem] : [],
    capabilities: [], dashboardEnabled: false, catalogEnabled: pluginFailureScenario, loading: false,
    onLoadVersions: async id => id === 'fixture.update-plugin' ? [updateCatalogItem] : [],
    onRepair: id => { window.pluginRepairRequested = id; },
  })} />,
  skill: () => <SkillsWorkspacePage {...props({ status: null, catalog: null, clientMatrix: null, workspace: {}, mcpTargets: [], marketplace: [], availablePlugins: [], installTargets: [], dashboardEnabled: false, catalogEnabled: false, error: '', busyAction: '' })} />,
  workflow: () => <WorkflowsPage {...props({ snapshot: { workflows: [], runs: [], library_issues: [{ package_id: 'cover-key', version: '1', message: '工作流读取失败：fixture' }] }, mode: 'library', loading: false, error: '', onRefresh: noop })} />,
  asset_pack: () => <AssetPackPanel mode="installed" />,
  expert: () => <ExpertStudioPanel experts={[{ id: 'fixture.expert', name: '专家 cover-key', version: '1.0.0', description: '封面艺术用途', supported_clients: [], authoring_client: 'codex' }]} activeExpert="" onRefresh={noop} onActivate={forbidden} onNotify={noop} showAuthoring={false} showMarket={false} />,
  instruction: () => <InstructionProjectionPanel embedded clientsTab={false} workspaceRoot="" />,
  mcp: () => <McpConnectionsPanel mcp={mcp} />,
  policy: () => <ManagedCapabilitiesPanel assetKind="all" desired={null} loading={false} error="" registry={null} skillStatus={null} />,
};
function App() {
  const [page, setPage] = useState(largeMarket || alignment || polishScenario === 'market' ? 'market' : polishScenario === 'workflow' || pluginFailureScenario ? 'standalone' : 'installed');
  const [kind, setKind] = useState(pluginFailureScenario ? 'plugin' : polishScenario === 'workflow' ? 'workflow' : 'asset_pack');
  const [query, setQuery] = useState('');
  const [failed, setFailed] = useState(true);
  const [lateMarketSource, setLateMarketSource] = useState(false);
  window.extensionFixture = { setPage, setKind, setAssetError: value => { assetError = value; }, setAssetPackCount: value => { assetPackCount = value; },
    allowMarketRecovery: () => { allowMarketRecovery = true; }, addMarketSource: () => setLateMarketSource(true) };
  const Panel = installedPanels[kind];
  return <ConfirmProvider><main style={{width:'calc(100% - 32px)', maxWidth:1050, height:'calc(100vh - 32px)', margin:16, display:'flex', flexDirection:'column', minWidth:0, container:'agent-main / inline-size'}}>
    {page === 'installed' ? <InstalledPage kind={kind} counts={{plugin:1,skill:0,workflow:1,expert:1,instruction:7,mcp:1,asset_pack:1,policy:0}} dashboardEnabled onSelectKind={setKind}><Panel /></InstalledPage>
    : page === 'control' ? <div className="extension-search-toolbar"><ExtensionSearch query={query} onQueryChange={setQuery} label="搜索扩展" /></div>
    : page === 'standalone' ? polishScenario === 'workflow'
      ? <WorkflowsPage {...props({ mode: 'library', loading: false, error: '', snapshot: { workflows: [polishWorkflow], runs: [], library_issues: failed ? [
        { package_id: 'com.himind.workflow.broken-package', version: '1.0.0', message: 'dependency content changed: C:/' + 'long-path-'.repeat(25) },
      ] : [] }, onRefresh: () => setFailed(false) })} />
      : <Panel />
    : page === 'market' ? <ExtensionsPage {...props({
      errors: polishScenario === 'market' && failed ? [{ kind: 'skill', module: '技能市场', message: '一个远端技能来源暂不可用' }] : [],
      plugins: [], installedPlugins: [], skills: largeMarket
        ? lateMarketSource ? [...largeMarketSkills, { ...polishSkill, name: '迟到来源的技能' }] : largeMarketSkills
        : polishScenario === 'market' ? [polishSkill] : [], installedSkills: [],
      workflows: alignment ? alignmentWorkflows : [], installedWorkflows: [], units: [], instructionPacks: [], experts: [], expertCatalog: [], installTargets: [], workspace,
      extensionSources: { sources: [] }, extensionSourceSnapshot: null, extensionSourcesLoading: false, extensionSourcesError: '', openSourcesRequest: 0, openMcpRequest: 0,
      onLoadWorkflowVersions: async () => [], onLoadSkillVersions: async () => [], onRefresh: () => { if (allowMarketRecovery) setFailed(false); }, mcp,
    })} />
    : <ExtensionDevelopmentPage {...props({ dashboardEnabled: false, workspace, sources: [], workspaces: [{root:'C:/fixture',name:'fixture',available:true,valid:true,has_catalog:false,extension_count:0}], projects: [], remoteProjects: [], pluginDrafts: [], skillDrafts: [], workflowDrafts: [], expertDrafts: [], instructionDrafts: [], extensionActivations: [], pluginSubmissions: [], skillSubmissions: [], workflowSubmissions: [], availablePlugins: [], invitations: [], accountAuthorized: false, busyAction: '', loading: false })} />}
  </main></ConfirmProvider>;
}
createRoot(document.getElementById('root')).render(<App />);
