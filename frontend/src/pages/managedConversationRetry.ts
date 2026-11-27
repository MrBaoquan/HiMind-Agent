import type { ManagedEvent, ManagedRequestState, ManagedTurnState } from '../services/managedSessions.ts';
import type { ManagedSubmission } from './managedConversationUiState.ts';

export function failedManagedSubmission(
  sessionId: string,
  events: ManagedEvent[],
  control: ManagedTurnState | null,
  submission?: ManagedSubmission,
): { message: ManagedEvent; submission: ManagedSubmission; key: string } | null {
  if (!submission || control?.active_turn || control?.outcome_detail === 'unknown') return null;
  const newestFirst = [...events].reverse();
  const terminal = newestFirst.find(row => row.session_id === sessionId
    && ['turn.started', 'turn.completed', 'turn.canceled', 'turn.failed'].includes(row.event.event_type));
  if (!terminal || terminal.event.event_type !== 'turn.failed'
    || !['failed', 'authentication_required'].includes(terminal.event.payload.outcome ?? '')) return null;
  const turn = terminal.event.turn_id;
  if (!turn || (control && (control.outcome !== 'turn.failed' || control.turn_id !== turn))) return null;
  if (submission.turnId && submission.turnId !== turn) return null;
  const message = newestFirst.find(row => row.session_id === sessionId && row.event.turn_id === turn
    && row.event.event_type === 'message.user' && row.sequence < terminal.sequence);
  if (!message?.event.payload.content || message.event.payload.content.length > 32000) return null;
  if (!submission.turnId && (!submission.providerRequestId || message.event.payload.request_id !== submission.providerRequestId)) return null;
  if (submission.providerRequestId && message.event.payload.request_id
    && message.event.payload.request_id !== submission.providerRequestId) return null;
  if (events.some(row => row.session_id === sessionId && row.sequence > message.sequence && row.event.event_type === 'message.user')) return null;
  return { message, submission, key: `${sessionId}:${submission.requestId}:${turn}:${message.sequence}` };
}

export function acceptedManagedSubmission(result: ManagedRequestState, sessionId: string, submission: ManagedSubmission): boolean {
  if (!('request' in result) || result.request.request_id !== submission.requestId || result.request.state !== 'accepted') return false;
  const payload = result.request.payload;
  if (!payload || typeof payload !== 'object') return false;
  const receipt = payload as { request_id?: unknown; session?: { session_id?: unknown }; turn_id?: unknown; provider_request_id?: unknown };
  return receipt.request_id === submission.requestId && receipt.session?.session_id === sessionId
    && (!submission.turnId || receipt.turn_id === submission.turnId)
    && (!submission.providerRequestId || receipt.provider_request_id === submission.providerRequestId);
}

export function retryDraft(current: string, original: string, append: boolean):
  { state: 'ready'; content: string } | { state: 'choose' } | { state: 'too_long' } {
  if (current === original) return { state: 'ready', content: current };
  if (current && !append) return { state: 'choose' };
  const content = current ? `${current}\n\n${original}` : original;
  return content.length <= 32000 ? { state: 'ready', content } : { state: 'too_long' };
}
