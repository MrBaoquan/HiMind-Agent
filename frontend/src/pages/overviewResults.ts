import type { ManagedConversationResult } from './managedToolReview';

/** Only combine reviews from the same known turn and native session segment. */
export function overviewResults(results: readonly ManagedConversationResult[]) {
  let artifact: Extract<ManagedConversationResult, {kind: 'artifact'}> | undefined;
  const changes = results.filter(result => result.kind === 'change');
  for (const item of results) {
    if (item.kind === 'artifact' && (!artifact || item.row.sequence > artifact.row.sequence)) artifact = item;
  }
  changes.sort((a, b) => b.row.sequence - a.row.sequence);
  const latest = changes[0]?.row;
  const paths = new Set<string>();
  const reviews = changes.filter(({ row }) => row === latest || (latest.event.turn_id &&
    row.session_id === latest.session_id && row.event.turn_id === latest.event.turn_id &&
    row.event.provider_session_id === latest.event.provider_session_id &&
    row.event.runtime_provider === latest.event.runtime_provider)).map(({ row, review }) => {
      const files = review.kind === 'native_patch' ? [...new Set(review.changes.map(c => c.path))] : [review.path];
      files.forEach(path => paths.add(path));
      return { sequence: row.sequence, files, truncated: review.truncated };
    });
  return { reviews, artifact, count: paths.size, truncated: reviews.some(review => review.truncated) };
}

import type { ManagedEvent, WorkspaceGitChanges } from '../services/managedSessions';

// The history window is ordered oldest first. Never borrow a plan from an earlier turn.
export function overviewPlan(events: readonly ManagedEvent[]) {
  let latest: ManagedEvent | undefined;
  let ended = false;
  for (let i = events.length - 1; i >= 0; i--) {
    const row = events[i], event = row.event;
    if (!event.turn_id) {
      if (['message.user', 'turn.started', 'executor.changed'].includes(event.event_type)) return;
      continue;
    }
    latest ??= row;
    if (row.session_id !== latest.session_id || event.turn_id !== latest.event.turn_id ||
        event.provider_session_id !== latest.event.provider_session_id || event.runtime_provider !== 'personal.codex') return;
    if (['turn.failed','turn.canceled','turn.completed'].includes(event.event_type)) ended = true;
    if (event.event_type !== 'plan.updated') continue;
    const steps = event.payload.plan;
    if (!Array.isArray(steps) || !steps.length || !steps.every(item => typeof item?.step === 'string' &&
        item.step.trim() && ['pending','inProgress','completed'].includes(item.status))) return;
    return { steps, ended, done: steps.filter(s => s.status === 'completed').length };
  }
}

export function overviewGit(value: WorkspaceGitChanges) {
  if (!value.repository) return '非 Git 仓库';
  const count = new Set(value.entries.map(entry => entry.path)).size;
  if (!count && !value.truncated) return '无文件变更';
  const lines = value.truncated ? undefined : value.lines;
  return `${count}${value.truncated ? '+' : ''} 个文件` + (lines ? ` · +${lines.added} −${lines.deleted}` : '');
}
