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
const pack = { id: 'fixture.cover', name: '艺路 cover-key', version: '1.0.0', description: '封面艺术用途', tags: ['品牌'], path: 'C:/fixture/asset-packs/cover', source: 'workspace', license: 'fixture', installed: true, content_sha256: 'a'.repeat(64), resources: [] };
let assetError = false;
let assetPackCount = 1;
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
  plugin: () => <PluginsPage {...props({ registry: { items: [{ id: 'fixture.plugin', name: '插件 cover-key', version: '1.0.0', description: '封面工具', enabled: true, status: 'ready', views: [] }], registry_ready: true }, catalog: [], capabilities: [], dashboardEnabled: false, catalogEnabled: false, loading: false })} />,
  skill: () => <SkillsWorkspacePage {...props({ status: null, catalog: null, clientMatrix: null, workspace: {}, mcpTargets: [], marketplace: [], availablePlugins: [], installTargets: [], dashboardEnabled: false, catalogEnabled: false, error: '', busyAction: '' })} />,
  workflow: () => <WorkflowsPage {...props({ snapshot: { workflows: [], runs: [], library_issues: [{ package_id: 'cover-key', version: '1', message: '工作流读取失败：fixture' }] }, mode: 'library', loading: false, error: '', onRefresh: noop })} />,
  asset_pack: () => <AssetPackPanel mode="installed" />,
  expert: () => <ExpertStudioPanel experts={[{ id: 'fixture.expert', name: '专家 cover-key', version: '1.0.0', description: '封面艺术用途', supported_clients: [], authoring_client: 'codex' }]} activeExpert="" onRefresh={noop} onActivate={forbidden} onNotify={noop} showAuthoring={false} showMarket={false} />,
  instruction: () => <InstructionProjectionPanel embedded clientsTab={false} workspaceRoot="" />,
  mcp: () => <McpConnectionsPanel mcp={mcp} />,
  policy: () => <ManagedCapabilitiesPanel assetKind="all" desired={null} loading={false} error="" registry={null} skillStatus={null} />,
};
function App() {
  const [page, setPage] = useState(alignment ? 'market' : 'installed');
  const [kind, setKind] = useState('asset_pack');
  const [query, setQuery] = useState('');
  window.extensionFixture = { setPage, setKind, setAssetError: value => { assetError = value; }, setAssetPackCount: value => { assetPackCount = value; } };
  const Panel = installedPanels[kind];
  return <ConfirmProvider><main style={{width:'calc(100% - 32px)', maxWidth:1050, height:'calc(100vh - 32px)', margin:16, display:'flex', flexDirection:'column', minWidth:0}}>
    {page === 'installed' ? <InstalledPage kind={kind} counts={{plugin:1,skill:0,workflow:1,expert:1,instruction:7,mcp:1,asset_pack:1,policy:0}} dashboardEnabled onSelectKind={setKind}><Panel /></InstalledPage>
    : page === 'control' ? <div className="extension-search-toolbar"><ExtensionSearch query={query} onQueryChange={setQuery} label="搜索扩展" /></div>
    : page === 'standalone' ? <Panel />
    : page === 'market' ? <ExtensionsPage {...props({ errors: [], plugins: [], installedPlugins: [], skills: [], installedSkills: [], workflows: alignment ? alignmentWorkflows : [], installedWorkflows: [], units: [], instructionPacks: [], experts: [], expertCatalog: [], installTargets: [], workspace, extensionSources: { sources: [] }, extensionSourceSnapshot: null, extensionSourcesLoading: false, extensionSourcesError: '', openSourcesRequest: 0, openMcpRequest: 0, onLoadWorkflowVersions: async () => [], mcp })} />
    : <ExtensionDevelopmentPage {...props({ dashboardEnabled: false, workspace, sources: [], workspaces: [{root:'C:/fixture',name:'fixture',available:true,valid:true,has_catalog:false,extension_count:0}], projects: [], remoteProjects: [], pluginDrafts: [], skillDrafts: [], workflowDrafts: [], expertDrafts: [], instructionDrafts: [], extensionActivations: [], pluginSubmissions: [], skillSubmissions: [], workflowSubmissions: [], availablePlugins: [], invitations: [], accountAuthorized: false, busyAction: '', loading: false })} />}
  </main></ConfirmProvider>;
}
createRoot(document.getElementById('root')).render(<App />);
