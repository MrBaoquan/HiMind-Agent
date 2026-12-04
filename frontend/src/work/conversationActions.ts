import type { ManagedSession, ManagedTurnState } from '../services/managedSessions';
import type { ActionItem } from './actionCatalog';
import type { WorkLifecycle } from './lifecycle';

export type ConversationWorkState = {
  session: ManagedSession; title: string; updated_at: string; turn_state: ManagedTurnState;
  paused_reason?: string | null; active_item_id?: string | null; queued_count: number; queue_revision: string;
  owner_available?: boolean; input_state: 'available' | 'unknown' | 'not_active' | 'not_exposed';
  requests: Array<{ id: string; turn_id: string; kind: 'approval' | 'question' }> | null;
  retained_requests?: boolean;
};
export type ConversationWorkSnapshot = {
  schema_version: 'work.actions.v1'; states: ConversationWorkState[]; total: number; complete: boolean; unknown_inputs: number;
};
export const CONVERSATION_ALERTS_KEY = 'himind.conversation.alerts.v1';
export const normalizeConversationAlerts = (value: unknown) => value === true;

export function conversationAlertEntries(snapshot: ConversationWorkSnapshot) {
  return snapshot.states.flatMap(row => {
    const session = row.session.session_id;
    const title = row.title || '对话';
    const entries = requests(row).filter(request => request.kind === 'approval' && !row.retained_requests)
      .map(request => ({ key: JSON.stringify([session, request.turn_id, request.id]), session, text: `「${title}」需要审批` }));
    if (!row.turn_state.active_turn && row.turn_state.outcome === 'turn.completed' && row.turn_state.turn_id) {
      entries.push({ key: JSON.stringify([session, row.turn_state.turn_id, 'completed']), session, text: `「${title}」有新的回复` });
    }
    return entries;
  });
}
export function mergeConversationWork(previous: ConversationWorkSnapshot | null, incoming: ConversationWorkSnapshot): ConversationWorkSnapshot {
  const old = new Map(previous?.states.map(row => [row.session.session_id, row]));
  const states = incoming.states.map(row => {
    const before = old.get(row.session.session_id);
    if (row.input_state === 'unknown' && row.turn_state.active_turn && before?.turn_state.active_turn === row.turn_state.active_turn && before.requests?.length) {
      return { ...row, requests: before.requests, retained_requests: true };
    }
    return row;
  });
  if (incoming.total > incoming.states.length) {
    const known = new Set(states.map(row => row.session.session_id));
    for (const row of previous?.states || []) if (!known.has(row.session.session_id) && (row.requests?.length || row.paused_reason)) {
      states.push({ ...row, input_state: 'unknown', retained_requests: true });
    }
  }
  return { ...incoming, states };
}
function requests(row: ConversationWorkState) {
  return (row.input_state === 'available' || row.retained_requests ? row.requests || [] : []).filter(request => request.id
    && request.turn_id === row.turn_state.active_turn && (request.kind === 'approval' || request.kind === 'question'));
}
function pausedAction(row: ConversationWorkState) {
  return ['interrupted', 'failed', 'delivery_unknown', 'outcome_unknown'].includes(row.paused_reason || '')
    && (row.queued_count > 0 || row.active_item_id || ['delivery_unknown', 'outcome_unknown'].includes(row.paused_reason || ''));
}
export function conversationWorkStatus(row: ConversationWorkState): { lifecycle: WorkLifecycle; rawStatus: string; statusLabel: string; needsUser: boolean } {
  const pending = requests(row);
  const needsUser = Boolean(pending.length || pausedAction(row));
  if (row.turn_state.active_turn) {
    if (pending.length && !row.retained_requests) return { lifecycle: 'waiting', rawStatus: 'waiting_input', statusLabel: pending.some(item => item.kind === 'approval') ? '待审批' : '待回答', needsUser };
    if (row.owner_available) return { lifecycle: 'running', rawStatus: 'running', statusLabel: '执行中', needsUser };
    return { lifecycle: 'unknown', rawStatus: 'active_owner_unknown', statusLabel: '状态待核对', needsUser };
  }
  if (pausedAction(row)) return { lifecycle: 'waiting', rawStatus: row.paused_reason || 'paused', statusLabel: '待接续消息', needsUser };
  if (row.queued_count > 0) return { lifecycle: 'queued', rawStatus: 'queued', statusLabel: '排队中', needsUser };
  if (row.turn_state.outcome_detail === 'unknown') return { lifecycle: 'unknown', rawStatus: 'outcome_unknown', statusLabel: '结果待核对', needsUser };
  const labels: Record<string, string> = { 'turn.completed': '已完成', 'turn.failed': '失败', 'turn.canceled': '已取消' };
  if (labels[row.turn_state.outcome]) return { lifecycle: 'ended', rawStatus: row.turn_state.outcome, statusLabel: labels[row.turn_state.outcome], needsUser };
  return { lifecycle: 'ready', rawStatus: 'not_started', statusLabel: '未开始', needsUser };
}
export function projectConversationActions(snapshot: ConversationWorkSnapshot | null): ActionItem[] {
  const items: ActionItem[] = [];
  for (const row of snapshot?.states || []) {
    const sessionId = row.session.session_id;
    const target = { page: 'builtin-ai' as const, sessionId, projectId: row.session.project_id || '', workspace: row.session.workspace_ref || '' };
    for (const request of requests(row)) {
      const id = `conversation:${encodeURIComponent(sessionId)}:${encodeURIComponent(request.turn_id)}:${encodeURIComponent(request.id)}`;
      items.push({ id, legacyId: id, kind: 'conversation', source: { kind: 'conversation', id: request.id, ownerId: sessionId, version: `${request.turn_id}:${row.turn_state.as_of_sequence}` },
        title: row.title || '对话', reason: `${row.retained_requests ? '上次记录 · ' : ''}${request.kind === 'approval' ? '需要确认操作' : '等待回答'}`,
        target: { ...target, conversationAction: { requestId: request.id, turnId: request.turn_id } }, supportedActions: ['open'] });
    }
    if (pausedAction(row)) {
      const id = `conversation-queue:${encodeURIComponent(sessionId)}:${encodeURIComponent(row.active_item_id || row.queue_revision)}`;
      items.push({ id, legacyId: id, kind: 'conversation', source: { kind: 'conversation', id: row.active_item_id || sessionId, ownerId: sessionId, version: row.queue_revision },
        title: row.title || '对话', reason: row.paused_reason === 'delivery_unknown' || row.paused_reason === 'outcome_unknown' ? '核对消息投递与执行结果' : '查看待接续消息', target, supportedActions: ['open'] });
    }
  }
  return [...new Map(items.map(item => [item.id, item])).values()];
}
