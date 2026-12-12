import type { MissionScheduledDelivery, MissionView, WorkflowCenterSnapshot, WorkspaceRegistrySnapshot } from '../services/agentApi';
import type { NavigationTarget } from '../types';
import { conversationWorkspaceBinding } from '../pages/conversationWorkspaceTarget.ts';
import { workTimestamp } from './timestamp.ts';

export type ConversationResultLink = {
  session_id: string; project_id: string; workspace: string; runtime_provider: string; sequence: number;
  message_sequence: number; event_id: string; run_id: string; artifact_id: string; workflow_id: string;
  sha256: string; name: string; updated_at: string;
};
export type ResultLinksSnapshot = { schema_version: 'work.result-links.v1'; items: ConversationResultLink[]; total: number; complete: boolean; unknown_links: number; observed_at: string };
export type PublicationRead = { signature: string; value: MissionScheduledDelivery | null; error?: string };
export type ResultKind = 'artifact' | 'evidence' | 'publication';
export type ResultState = 'recorded' | 'pending' | 'published' | 'unavailable' | 'unknown';
export type ResultReference = { kind: 'workflow' | 'conversation' | 'mission'; id: string; version: string; label: string; target: NavigationTarget; eventId?: string; sequence?: number };
export type ResultItem = {
  id: string; kind: ResultKind; title: string; state: ResultState; stateLabel: string; description: string;
  projectId: string; projectIds: string[]; workspace: string; runId?: string; artifactId?: string; sha256?: string;
  updatedAt: string; target: NavigationTarget; sources: ResultReference[]; stale: boolean; search: string;
};
export function publicationSignature(mission: MissionView) { return [mission.plan_sha256, mission.updated_at, mission.status, mission.handoff?.source_reference].join(':'); }
export function hasPublicationOwner(mission: MissionView) { return ['scheduler', 'scheduler-candidate', 'personal-im-native'].includes(mission.handoff?.source_client || ''); }
export function publicationCandidates(missions: MissionView[]) { return missions.filter(mission => hasPublicationOwner(mission) && ['completed', 'failed', 'canceled'].includes(mission.status)); }
const hash = (value: unknown): value is string => typeof value === 'string' && /^[a-f0-9]{64}$/i.test(value);
export function artifactResultId(run: string, id: string, sha: string) { return `artifact:${encodeURIComponent(run)}:${encodeURIComponent(id)}:${sha}`; }

/** Metadata only: a stored artifact or completed task is never a published result. */
export function projectResults(input: { workflows: WorkflowCenterSnapshot | null; missions: MissionView[]; links: ResultLinksSnapshot | null; publications: Record<string, PublicationRead>; registry: WorkspaceRegistrySnapshot | null; linksStale?: boolean; workflowsStale?: boolean; missionsStale?: boolean }): ResultItem[] {
  const items = new Map<string, ResultItem>();
  const projectForPath = (path: string) => conversationWorkspaceBinding(input.registry, path)?.project_id || '';
  const addSource = (item: ResultItem, source: ResultReference, projectId: string) => {
    if (!item.sources.some(previous => previous.kind === source.kind && previous.id === source.id && previous.version === source.version)) item.sources.push(source);
    if (projectId && !item.projectIds.includes(projectId)) item.projectIds.push(projectId);
  };
  for (const owner of input.workflows?.runs || []) for (const artifact of owner.run.artifacts || []) {
    if (!artifact.artifact_id || !hash(artifact.sha256)) continue;
    const id = artifactResultId(owner.run.run_id, artifact.artifact_id, artifact.sha256);
    const workspace = owner.workspace_root || owner.project_root || owner.run.workspace_ref || '';
    const projectId = projectForPath(workspace);
    const target: NavigationTarget = { page: 'workflows', runId: owner.run.run_id, artifactId: artifact.artifact_id, artifactSha256: artifact.sha256 };
    const row: ResultItem = { id, kind: 'artifact', title: artifact.name || artifact.artifact_id, state: 'recorded', stateLabel: '文件记录',
      description: '来自原运行的输出元数据；文件可用性与版本由来源核验。', projectId, projectIds: projectId ? [projectId] : [], workspace,
      runId: owner.run.run_id, artifactId: artifact.artifact_id, sha256: artifact.sha256, updatedAt: owner.run.updated_at,
      target, sources: [], stale: Boolean(input.workflowsStale), search: '' };
    const existing = items.get(id) || row;
    addSource(existing, { kind: 'workflow', id: owner.run.run_id, version: artifact.sha256, label: owner.workflow_name || '运行记录', target }, projectId);
    items.set(id, existing);
  }
  for (const link of input.links?.items || []) {
    if (!link.run_id || !link.artifact_id || !hash(link.sha256)) continue;
    const id = artifactResultId(link.run_id, link.artifact_id, link.sha256);
    const target: NavigationTarget = { page: 'workflows', runId: link.run_id, artifactId: link.artifact_id, artifactSha256: link.sha256 };
    const item = items.get(id) || { id, kind: 'artifact' as const, title: link.name || link.artifact_id, state: 'recorded' as const, stateLabel: '文件记录',
      description: '会话已关联的运行输出；打开来源后核验当前版本。', projectId: link.project_id, projectIds: [] as string[], workspace: link.workspace,
      runId: link.run_id, artifactId: link.artifact_id, sha256: link.sha256, updatedAt: link.updated_at, target, sources: [], stale: Boolean(input.linksStale), search: '' };
    addSource(item, { kind: 'conversation', id: link.session_id, version: `${link.event_id}:${link.sequence}`, label: `关联会话 · 消息 ${link.message_sequence}`,
      target: { page: 'builtin-ai', sessionId: link.session_id, projectId: link.project_id, workspace: link.workspace }, eventId: link.event_id, sequence: link.sequence }, link.project_id);
    item.stale ||= Boolean(input.linksStale);
    if (workTimestamp(link.updated_at) > workTimestamp(item.updatedAt)) item.updatedAt = link.updated_at;
    items.set(id, item);
  }
  for (const mission of input.missions) {
    const projectId = projectForPath(mission.workspace.root);
    for (const task of mission.tasks || []) {
      if (!task.attempt_run_id && !task.verification_run_id && !task.evidence_refs?.length) continue;
      const target: NavigationTarget = { page: 'tasks', missionId: mission.mission_id, missionView: 'delivery', missionTaskId: task.spec.id };
      const id = `evidence:${encodeURIComponent(mission.mission_id)}:${encodeURIComponent(task.spec.id)}:${task.attempt_run_id}:${task.verification_run_id}:${mission.plan_sha256}`;
      items.set(id, { id, kind: 'evidence', title: task.spec.title || task.spec.id, state: 'recorded', stateLabel: '证据记录', description: '实现、检查与验收引用；结论和候选关联以源任务为准。',
        projectId, projectIds: projectId ? [projectId] : [], workspace: mission.workspace.root, runId: task.attempt_run_id || undefined, updatedAt: mission.updated_at, target,
        sources: [{ kind: 'mission', id: mission.mission_id, version: `${mission.plan_sha256}:${task.attempt_run_id}:${task.verification_run_id}`, label: mission.title, target }], stale: Boolean(input.missionsStale),
        search: [task.spec.id, task.attempt_run_id, task.verification_run_id, ...(task.evidence_refs || [])].join(' ') });
    }
    if (!hasPublicationOwner(mission) || !['completed', 'failed', 'canceled'].includes(mission.status)) continue;
    const read = input.publications[mission.mission_id];
    const value = read?.value;
    const identity = Boolean(value && value.mission_id === mission.mission_id && value.occurrence_id === mission.handoff?.source_reference);
    const validPublished = Boolean(identity && value?.result_state === 'available' && value.result_refs?.plan_sha256 === mission.plan_sha256 && hash(value.result_sha256));
    const state: ResultState = validPublished ? 'published' : identity && value?.result_state === 'publication_pending' ? 'pending' : identity && value?.result_state === 'unavailable' ? 'unavailable' : 'unknown';
    const version = validPublished ? value!.result_sha256! : mission.plan_sha256;
    const target: NavigationTarget = { page: 'tasks', missionId: mission.mission_id, missionView: 'delivery', ...(validPublished ? { resultSha256: value!.result_sha256! } : {}) };
    const id = `publication:${encodeURIComponent(mission.mission_id)}:${encodeURIComponent(mission.handoff?.source_reference || '')}:${version}`;
    items.set(id, { id, kind: 'publication', title: mission.title, state, stateLabel: ({ published: '已发布', pending: '等待发布', unavailable: '无可用发布结果', unknown: read ? '未确认发布状态' : '结果状态待确认' } as const)[state as 'published' | 'pending' | 'unavailable' | 'unknown'],
      description: read?.error ? '来源暂不可用，保留上次发布记录。' : state === 'published' ? '源发布记录与本次任务、触发和计划一致。' : value?.reason_code || (read ? '未获得身份一致的正式发布引用。' : '等待原发布模块提供结果状态。'),
      projectId: identity && value?.project_id || projectId, projectIds: [...new Set([projectId, identity && value?.project_id || ''].filter(Boolean))], workspace: mission.workspace.root,
      updatedAt: mission.updated_at, sha256: validPublished ? version : undefined, target,
      sources: [{ kind: 'mission', id: mission.mission_id, version, label: mission.title, target }], stale: Boolean(input.missionsStale || read?.error || read && read.signature !== publicationSignature(mission)), search: mission.handoff?.source_reference || '' });
  }
  return [...items.values()].map(item => ({ ...item, search: [item.search, item.title, item.id, item.workspace, item.runId, item.artifactId, item.sha256, ...item.sources.flatMap(source => [source.id, source.label, source.version])].join(' ').toLocaleLowerCase() }))
    .sort((left, right) => workTimestamp(right.updatedAt) - workTimestamp(left.updatedAt) || left.id.localeCompare(right.id));
}
