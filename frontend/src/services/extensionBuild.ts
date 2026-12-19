import type { agentApi as AgentApi, ExtensionProjectKind } from './agentApi';

export type ExtensionBuildStage = 'building' | 'confirming' | 'activating' | 'refreshing';
type BuildApi = typeof AgentApi;

export function supportsDevelopment(kind?: ExtensionProjectKind) {
  return kind === 'skill' || kind === 'workflow' || kind === 'plugin';
}

export function normalizeFsPath(value: string) {
  let normalized = value.trim().replace(/\\/g, '/');
  // Windows canonicalize() returns extended-length paths. The backend uses
  // the same normalization when it keys activation receipts and workspaces.
  normalized = normalized.replace(/^\/\/\?\/UNC\//i, '//').replace(/^\/\/\?\//, '');
  return normalized.replace(/\/+$/, '').toLowerCase();
}

export async function enableLocalCandidate(
  api: Pick<BuildApi, 'activateExtensionCandidate'>,
  kind: ExtensionProjectKind,
  input: Parameters<BuildApi['activateExtensionCandidate']>[1],
  target: string,
) {
  const { activation } = await api.activateExtensionCandidate(kind, input);
  if (!activation || activation.kind !== kind || activation.extension_id !== input.id
    || activation.version !== input.version || activation.candidate_sha256 !== input.candidate_sha256
    || normalizeFsPath(activation.target.workspace_root) !== normalizeFsPath(target)) {
    throw new Error('本机启用收据与构建候选不匹配，请刷新后重试');
  }
  if (activation.status !== 'active') throw new Error('本机开发版未完全启用，请检查激活记录');
  return activation;
}

export async function buildLocalProject(
  agentApi: BuildApi,
  projectId: string,
  onProgress?: (stage: ExtensionBuildStage) => void,
) {
  onProgress?.('building');
  const candidate = await agentApi.buildExtensionProject(projectId);
  onProgress?.('confirming');
  if (candidate.kind === 'plugin') {
    const { id, version } = candidate.draft.manifest;
    const sha256 = candidate.draft.candidate_sha256;
    await agentApi.testPluginDraft(id, version, sha256);
    await agentApi.confirmPluginDraft(id, version, sha256);
  } else if (candidate.kind === 'skill') {
    const { id, version } = candidate.draft.manifest;
    const sha256 = candidate.draft.candidate_sha256;
    await agentApi.testSkillDraft(id, version, sha256);
    await agentApi.confirmSkillDraft(id, version, sha256);
  } else if (candidate.kind === 'workflow') {
    const { package_id: id, version, candidate_sha256: sha256 } = candidate.draft;
    await agentApi.testWorkflowDraft(id, version, sha256);
    await agentApi.confirmWorkflowDraft(id, version, sha256);
  } else if (candidate.kind === 'expert') {
    const { id, version } = candidate.draft.definition;
    const sha256 = candidate.draft.candidate_sha256;
    await agentApi.testExpertDraft(id, version, sha256);
    await agentApi.confirmExpertDraft(id, version, sha256);
  } else {
    const { id, version } = candidate.draft.manifest;
    const sha256 = candidate.draft.candidate_sha256;
    await agentApi.testInstructionPackDraft(id, version, sha256);
    await agentApi.confirmInstructionPackDraft(id, version, sha256);
  }
  if (candidate.kind === 'expert' || candidate.kind === 'instruction') return;
  const workspace = candidate.kind === 'workflow'
    ? candidate.draft.workspace_root || candidate.draft.source_root
    : candidate.draft.workspace_path;
  if (!workspace) throw new Error('候选缺少构建工作区，无法启用开发版');
  onProgress?.('activating');
  const { id, version } = candidate.kind === 'workflow'
    ? { id: candidate.draft.package_id, version: candidate.draft.version }
    : candidate.draft.manifest;
  await enableLocalCandidate(agentApi, candidate.kind, {
    id, version, workspace_root: workspace, candidate_sha256: candidate.draft.candidate_sha256,
  }, candidate.kind === 'workflow' ? candidate.draft.source_root : workspace);
}
