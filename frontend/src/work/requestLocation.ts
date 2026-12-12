import type { ManagedQuestionRequest } from '../services/managedSessions';
export type ConversationActionTarget = { requestId: string; turnId: string };
export function locateConversationRequest(questions: ManagedQuestionRequest[] | undefined, activeTurn: string | undefined, target?: ConversationActionTarget) {
  const current = questions?.filter(question => question.turn_id === activeTurn) || [];
  if (!target) return { state: 'not_requested' as const, question: current[0] };
  if (activeTurn !== undefined && activeTurn !== target.turnId) return { state: 'expired' as const, question: current[0] };
  if (activeTurn === undefined || questions === undefined) return { state: 'unknown' as const, question: undefined };
  const exact = current.find(question => question.id === target.requestId && question.turn_id === target.turnId);
  return { state: exact ? 'available' as const : 'expired' as const, question: exact || current[0] };
}
