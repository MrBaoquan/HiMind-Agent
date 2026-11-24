import type { ManagedEvent, ManagedRequestState, ManagedTurnState } from '../services/managedSessions.ts';
import type { ManagedSubmission } from './managedConversationUiState.ts';

type FailedSubmission = { message: ManagedEvent | null; submission: ManagedSubmission; turnId: string; terminalSequence: number; key: string };

export function failedManagedSubmission(
  sessionId: string,
  events: ManagedEvent[],
  control: ManagedTurnState | null,
  submission?: ManagedSubmission,
): FailedSubmission | null {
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
  if (message) {
    if (!message.event.payload.content || message.event.payload.content.length > 32000) return null;
    if (!submission.turnId && (!submission.providerRequestId || message.event.payload.request_id !== submission.providerRequestId)) return null;
    if (submission.providerRequestId && message.event.payload.request_id
      && message.event.payload.request_id !== submission.providerRequestId) return null;
    if (events.some(row => row.session_id === sessionId && row.sequence > message.sequence && row.event.event_type === 'message.user')) return null;
  } else if (!submission.providerRequestId || events.some(row => row.session_id === sessionId && row.event.event_type === 'message.user')) return null;
  return { message: message ?? null, submission, turnId: turn, terminalSequence: terminal.sequence,
    key: `${sessionId}:${submission.requestId}:${turn}:${terminal.sequence}` };
}

export function acceptedManagedSubmission(result: ManagedRequestState, sessionId: string, submission: ManagedSubmission): boolean {
  if (!('request' in result) || result.request.request_id !== submission.requestId
    || result.request.operation !== 'send' || result.request.state !== 'accepted') return false;
  const payload = result.request.payload;
  if (!payload || typeof payload !== 'object') return false;
  const receipt = payload as { request_id?: unknown; session?: { session_id?: unknown }; turn_id?: unknown; provider_request_id?: unknown };
  return receipt.request_id === submission.requestId && receipt.session?.session_id === sessionId
    && (!submission.turnId || receipt.turn_id === submission.turnId)
    && (!submission.providerRequestId || receipt.provider_request_id === submission.providerRequestId);
}

export function recoveredManagedMessage(result: ManagedRequestState, sessionId: string, candidate: FailedSubmission): ManagedEvent | null {
  if (!acceptedManagedSubmission(result, sessionId, candidate.submission) || !('request' in result)) return null;
  // Older hosts may only support the already visible event path. An explicit
  // null from a newer host rejects recovery, including a newer/unknown turn.
  const message = 'recovery_message' in result ? result.recovery_message : candidate.message;
  if (!message || message.session_id !== sessionId || !Number.isSafeInteger(message.sequence) || message.sequence <= 0
    || message.sequence >= candidate.terminalSequence || message.event.event_type !== 'message.user'
    || message.event.turn_id !== candidate.turnId || !message.event.payload.content?.trim()
    || message.event.payload.content.length > 32000) return null;
  const receipt = result.request.payload as { provider_request_id?: unknown };
  if (('recovery_message' in result || candidate.submission.providerRequestId)
    && message.event.payload.request_id !== receipt.provider_request_id) return null;
  if (candidate.message && (message.sequence !== candidate.message.sequence
    || message.event.provider_event_id !== candidate.message.event.provider_event_id
    || message.event.payload.content !== candidate.message.event.payload.content)) return null;
  return message;
}

export function retryDraft(current: string, original: string, append: boolean):
  { state: 'ready'; content: string } | { state: 'choose' } | { state: 'too_long' } {
  if (current === original) return { state: 'ready', content: current };
  if (current && !append) return { state: 'choose' };
  const content = current ? `${current}\n\n${original}` : original;
  return content.length <= 32000 ? { state: 'ready', content } : { state: 'too_long' };
}
