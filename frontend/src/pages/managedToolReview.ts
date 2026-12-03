import type { ManagedCommandReview, ManagedEvent, ManagedFileReview, ManagedNativeEditReview, ManagedNativePatchReview, ManagedToolReview, ManagedWorkflowArtifact } from '../services/managedSessions';
import { pairManagedActivities } from './managedConversationModel.ts';

type ChangeReview = Exclude<ManagedToolReview, ManagedCommandReview>;

export type ManagedConversationResult =
  | { row: ManagedEvent; kind: 'change'; review: ChangeReview }
  | { row: ManagedEvent; kind: 'artifact'; artifact: ManagedWorkflowArtifact };

export function completedToolReview(payload: ManagedEvent['event']['payload'], start?: ManagedEvent['event']['payload']) {
  const review = readManagedFileReview(payload.review ?? start?.review);
  return (payload.outcome ?? start?.outcome) === 'succeeded' || review?.kind === 'command_result' ? review : null;
}

export function workflowArtifactFor(row: ManagedEvent) {
  const { event } = row;
  const artifact = event.payload.artifact;
  return event.event_type === 'host.workflow_artifact' && artifact && event.provider_event_id.startsWith('host:workflow-artifact:')
    && /^[a-f0-9]{64}$/.test(artifact.sha256) ? artifact : null;
}

export function conversationResults(entries: ManagedEvent[]): ManagedConversationResult[] {
  const { pairs } = pairManagedActivities(entries);
  const startByCompletion = new Map<number, ManagedEvent['event']['payload']>();
  for (const row of entries) {
    const completed = pairs.get(row.sequence);
    if (completed) startByCompletion.set(completed.sequence, row.event.payload);
  }
  const results: ManagedConversationResult[] = [];
  for (const row of entries) {
    const artifact = workflowArtifactFor(row);
    if (artifact) results.push({ row, kind: 'artifact', artifact });
    if (row.event.event_type !== 'tool.completed') continue;
    const review = completedToolReview(row.event.payload, startByCompletion.get(row.sequence));
    if (review && review.kind !== 'command_result') results.push({ row, kind: 'change', review });
  }
  return results;
}

const text = (value: unknown): value is string => typeof value === 'string' && !/[\x00-\x08\x0b-\x1f\x7f-\x9f]/.test(value);
const bytes = (value: string) => new TextEncoder().encode(value).length;
const relative = (value: unknown): value is string => typeof value === 'string' && Boolean(value) && bytes(value) <= 4096
  && !/[\x00-\x1f\x7f-\x9f\\:]/.test(value)
  && value.split('/').every(part => part && part !== '.' && part !== '..' && !/[ .]$/.test(part));
const exact = (value: object, keys: string[]) => Object.keys(value).length === keys.length
  && keys.every(key => Object.prototype.hasOwnProperty.call(value, key));

/** Fail closed on incomplete or unexpected evidence, including old event shapes. */
export function readManagedFileReview(value: unknown): ManagedToolReview | null {
  if (!value || typeof value !== 'object') return null;
  const patch = value as Partial<ManagedNativePatchReview>;
  if (patch.kind === 'native_patch') {
    if (patch.version !== 1 || patch.origin !== 'codex' || typeof patch.truncated !== 'boolean'
      || !exact(patch, ['version', 'kind', 'origin', 'changes', 'truncated'])
      || !Array.isArray(patch.changes) || !patch.changes.length || patch.changes.length > 8
      || !patch.changes.every(change => change && exact(change, ['path', 'operation', 'diff'])
        && relative(change.path) && ['add', 'update', 'delete'].includes(change.operation) && text(change.diff))
      || patch.changes.reduce((size, change) => size + bytes(change.diff), 0) > 8192) return null;
    return patch as ManagedNativePatchReview;
  }
  const command = value as Partial<ManagedCommandReview>;
  if (command.kind === 'command_result') {
    if (command.version !== 1 || (command.origin !== 'codex' && command.origin !== 'dsh' && command.origin !== 'claude')
      || !exact(command, ['version', 'kind', 'origin', 'cwd', 'command', 'output', 'exit_code', 'truncated'])
      || typeof command.truncated !== 'boolean'
      || (command.cwd !== null && command.cwd !== '.' && !relative(command.cwd))
      || (command.origin === 'codex' && command.cwd === null)
      || (command.origin === 'claude' && command.cwd !== null)
      || !text(command.command) || !command.command.trim() || bytes(command.command) > 2048
      || !text(command.output) || bytes(command.output) > 8192
      || (command.exit_code !== null && (command.origin === 'dsh' || command.origin === 'claude' || typeof command.exit_code !== 'number'
        || !Number.isInteger(command.exit_code) || command.exit_code < -2147483648 || command.exit_code > 2147483647))) return null;
    return command as ManagedCommandReview;
  }
  const native = value as Partial<ManagedNativeEditReview>;
  if (native.kind === 'file_edit') {
    const text = (v: unknown): v is string => typeof v === 'string' && !/[\x00-\x08\x0b-\x1f\x7f]/.test(v);
    if (native.version !== 1 || native.origin !== 'native_tool_result' || typeof native.truncated !== 'boolean'
      || typeof native.path !== 'string' || !native.path || native.path.length > 4096 || /[\x00-\x1f\x7f\\:]/.test(native.path)
      || native.path.split('/').some(part => !part || part === '.' || part === '..' || /[ .]$/.test(part))
      || !Array.isArray(native.fragments) || !native.fragments.length || native.fragments.length > 8
      || native.fragments.some(fragment => !fragment || !text(fragment.old_text) || !text(fragment.new_text))
      || new TextEncoder().encode(native.fragments.map(fragment => fragment.old_text + fragment.new_text).join('')).length > 8192
      || Object.keys(native).some(key => !['version', 'kind', 'origin', 'path', 'fragments', 'truncated'].includes(key))) return null;
    return native as ManagedNativeEditReview;
  }
  const review = value as Partial<ManagedFileReview>;
  const hash = (v: unknown): v is string => typeof v === 'string' && /^[a-f0-9]{64}$/.test(v);
  const count = (v: unknown) => Number.isInteger(v) && (v as number) >= 0 && (v as number) <= 16_384;
  if (review.version !== 1 || review.kind !== 'file_change' || review.origin !== 'host_file_tool'
    || typeof review.path !== 'string' || !review.path || review.path.length > 4096 || /[\x00-\x1f\x7f]/.test(review.path)
    || !hash(review.before_sha256) || !hash(review.after_sha256)
    || typeof review.unified_diff !== 'string' || review.unified_diff.length > 8192
    || typeof review.truncated !== 'boolean' || !count(review.removed_lines) || !count(review.added_lines)
    || review.check?.kind !== 'file_readback' || review.check.outcome !== 'succeeded'
    || review.check.sha256 !== review.after_sha256) return null;
  return review as ManagedFileReview;
}
