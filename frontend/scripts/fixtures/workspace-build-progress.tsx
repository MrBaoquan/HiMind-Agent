import { StrictMode, type ComponentProps } from 'react';
import { createRoot } from 'react-dom/client';
import { ConfirmProvider } from '../../src/components/ConfirmDialog';
import { ExtensionDevelopmentPage } from '../../src/pages/ExtensionDevelopmentPage';
import { agentApi } from '../../src/services/agentApi';

type Stage = 'building' | 'activating' | 'refreshing';
type FixtureControl = {
  currentStage: Stage | null;
  releaseBuild?: () => void;
  releaseActivation?: () => void;
  releaseRefresh?: () => void;
};

declare global {
  interface Window {
    workspaceBuildProgressFixture: FixtureControl;
  }
}

const root = 'C:\\workspace';
const project = {
  id: 'project-demo',
  kind: 'plugin',
  extension_id: 'com.example.progress-demo',
  name: '示例插件',
  description: '',
  version: '1.0.0',
  workspace_path: `${root}\\extensions\\progress-demo`,
  workspace_available: true,
  source: 'local',
  source_repository: '',
  source_default_branch: 'main',
  source_subdirectory: '',
  source_commit: '',
  updated_at: '2026-11-23T00:00:00.000Z',
};

const emptyAsync = async () => undefined;
const props = {
  dashboardEnabled: false,
  workspace: { root, valid: true, error: '', extension_count: 1 },
  sources: [],
  workspaces: [{
    root,
    name: '构建反馈验收工作区',
    available: true,
    has_catalog: true,
    valid: true,
    catalog_path: `${root}\\extensions.json`,
    repository: '',
    default_branch: 'main',
    extension_count: 1,
    error: '',
  }],
  projects: [project],
  remoteProjects: [],
  pluginDrafts: [],
  skillDrafts: [],
  workflowDrafts: [],
  expertDrafts: [],
  instructionDrafts: [],
  extensionActivations: [],
  pluginSubmissions: [],
  skillSubmissions: [],
  workflowSubmissions: [],
  availablePlugins: [],
  invitations: [],
  accountAuthorized: false,
  busyAction: null,
  loading: false,
  onRefresh: () => undefined,
  onCreate: async () => project,
  onOpenProject: emptyAsync,
  onAssociateProject: emptyAsync,
  onBuild: emptyAsync,
  onBuildWorkspace: async (_projects: unknown[], onProgress?: (progress: { done: number; total: number; name: string; stage: Stage }) => void) => {
    const control = window.workspaceBuildProgressFixture;
    const hold = (stage: Stage, field: 'releaseBuild' | 'releaseActivation' | 'releaseRefresh') => new Promise<void>(resolve => {
      control.currentStage = stage;
      onProgress?.({ done: 1, total: 1, name: '示例插件', stage });
      control[field] = resolve;
    });
    await hold('building', 'releaseBuild');
    await hold('activating', 'releaseActivation');
    await hold('refreshing', 'releaseRefresh');
    control.currentStage = null;
    return { succeeded: 1, failures: [], skipped: [] };
  },
  onDevelopWithAi: () => undefined,
  onDevelopWorkspaceWithAi: () => undefined,
  onSubmit: emptyAsync,
  onPublishInstruction: emptyAsync,
  onOpenFolder: () => undefined,
  onAddWorkspace: emptyAsync,
  onRemoveWorkspace: emptyAsync,
  onRemove: emptyAsync,
  onUpdateSource: emptyAsync,
  onSetDistributionTargets: emptyAsync,
  onPublishDistribution: emptyAsync,
  onLoadCollaboration: async () => ({ members: [], invitations: [] }),
  onSearchCollaborators: async () => [],
  onInviteCollaborator: emptyAsync,
  onRemoveCollaborator: emptyAsync,
  onRespondInvitation: emptyAsync,
} as unknown as ComponentProps<typeof ExtensionDevelopmentPage>;

const api = agentApi as unknown as Record<string, (...args: unknown[]) => Promise<unknown>>;
api.extensionDevelopmentReadiness = async () => ({
  plugin: { installed: false, usable: false, version: '' },
  kernel: { capabilities: [], go: { installed: true, path: null, version: '', error: null } },
  provider: 'builtin',
  builtin: { installed: false, id: '', version: '' },
  scaffold_requires_plugin: false,
});
api.listBuiltinAiSessions = async () => [];
api.planExtensionBuild = async (projectIds: unknown) => {
  const ids = projectIds as string[];
  return {
    nodes: ids.map(id => ({
      project_id: id,
      kind: 'plugin',
      extension_id: project.extension_id,
      name: project.name,
      version: project.version,
      workspace_path: project.workspace_path,
      dependencies: [],
      warnings: [],
    })),
    order: ids,
    reused: [],
    blockers: [],
    warnings: [],
  };
};

window.workspaceBuildProgressFixture = { currentStage: null };
const alignment = new URLSearchParams(location.search).has('alignment');
const duplicateSourceCount = new URLSearchParams(location.search).has('duplicate-source-count');
const workspaces = alignment ? [
  { ...props.workspaces[0], name: '项目扩展' },
  { ...props.workspaces[0], root: 'C:/extensions/archives', name: '发布扩展', extension_count: 0 },
] : duplicateSourceCount ? [
  { ...props.workspaces[0], root: 'C:/extensions/archives', name: '归档扩展', extension_count: 0 },
] : props.workspaces;
const pageProps = duplicateSourceCount ? {
  ...props,
  workspace: { ...props.workspace, extension_count: 58 },
  sources: [{ kind: 'local', repository: root, name: '主仓本地源' }],
  projects: [],
} as ComponentProps<typeof ExtensionDevelopmentPage> : props;
const development = <ExtensionDevelopmentPage {...pageProps} workspaces={workspaces} />;
createRoot(document.getElementById('root')!).render(
  <StrictMode>
    <ConfirmProvider>
      {alignment ? <div className="main"><div className="main-content">{development}</div></div> : development}
    </ConfirmProvider>
  </StrictMode>,
);
