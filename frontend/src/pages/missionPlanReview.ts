import type { MissionEvent, MissionView } from '../services/agentApi';

const record = (value: unknown): Record<string, unknown> | null =>
  value !== null && typeof value === 'object' && !Array.isArray(value) ? value as Record<string, unknown> : null;
const text = (value: unknown): string => typeof value === 'string' ? value.trim() : '';
const pathKey = (value: string): string => {
  const normalized = value.replace(/\\/g, '/').replace(/\/+$/, '');
  return /^[a-z]:\//i.test(normalized) ? normalized.toLowerCase() : normalized;
};

/** Display host-recorded provenance only when it belongs to this exact snapshot.
 * This is a presentation check, not a new grant or a cryptographic attestation. */
export function missionWorkspaceReview(mission: MissionView, events: MissionEvent[], scheduledPreparation?: unknown) {
  for (const event of [...events].reverse()) {
    if (event.event_type !== 'mission_workspace_prepared' || event.mission_id !== mission.mission_id) continue;
    const proof = record(event.payload?.workspace_receipt);
    const candidate = record(proof?.candidate);
    const target = record(proof?.target);
    const sourceWorkspace = record(target?.workspace);
    const sourceRoot = text(candidate?.source_root);
    const candidateRoot = text(candidate?.candidate_root);
    const receiptSha256 = text(event.payload?.workspace_receipt_sha256);
    if (!candidate || proof?.schema_version !== 'mission_prepared_workspace.v1'
      || proof.mission_id !== mission.mission_id || proof.expected_plan_revision !== 0 || target?.mission_id !== mission.mission_id
      || candidate.occurrence_id !== target.occurrence_id
      || !sourceRoot || !candidateRoot || pathKey(candidateRoot) !== pathKey(mission.workspace.root)
      || pathKey(sourceRoot) === pathKey(candidateRoot) || pathKey(text(sourceWorkspace?.root)) !== pathKey(sourceRoot)
      || !/^[a-f0-9]{64}$/.test(receiptSha256)
      || !text(target.project_id) || !text(target.workspace_id)
      || (mission.handoff?.source_reference && target.occurrence_id !== mission.handoff.source_reference)) continue;
    return {
      sourceRoot,
      candidateRoot,
      projectId: text(target.project_id),
      workspaceId: text(target.workspace_id),
      sourceHead: text(candidate.source_head),
      baselineHead: text(candidate.baseline_head),
      receiptSha256,
    };
  }
  const prepared = record(scheduledPreparation);
  const sourceRoot = text(prepared?.source_root), candidateRoot = text(prepared?.candidate_root);
  const receiptSha256 = text(prepared?.receipt_sha256);
  if (prepared?.schema_version !== 'scheduled_workspace_preparation_review.v1'
    || prepared.provenance !== 'validated_host_snapshot'
    || mission.handoff?.source_client !== 'scheduler-candidate'
    || prepared.mission_id !== mission.mission_id
    || !mission.handoff?.source_reference || prepared.occurrence_id !== mission.handoff.source_reference
    || !sourceRoot || !candidateRoot || pathKey(candidateRoot) !== pathKey(mission.workspace.root)
    || pathKey(sourceRoot) === pathKey(candidateRoot)
    || !/^[a-f0-9]{64}$/.test(receiptSha256)
    || !/^[a-f0-9]{64}$/.test(text(prepared.source_manifest_sha256))
    || !text(prepared.project_id) || !text(prepared.workspace_id)) return null;
  return {
    sourceRoot, candidateRoot, projectId: text(prepared.project_id), workspaceId: text(prepared.workspace_id),
    sourceHead: text(prepared.source_head), baselineHead: text(prepared.baseline_head), receiptSha256,
  };
}
