import type { StorageLike } from './managedConversationUiState.ts';
import type { ManagedSession, ManagedStatus } from '../services/managedSessions.ts';

// Empty optional fields are absent, so optional dates/enums can remain unselected.
export function helpTemplateArguments(args: Record<string, string>, required: string[] = []): Record<string, string> {
  return Object.fromEntries(Object.entries(args).filter(([name, value]) => value !== '' || required.includes(name)));
}

// Pure local staging, shared with browser checks. It cannot send a message.
export function stageHelpDraft(
  projectId: string, expected: ManagedSession, live: ManagedStatus, text: string,
  storage: StorageLike = localStorage,
): void {
  if (!projectId || expected.project_id !== projectId || live.session.project_id !== projectId
    || live.session.session_id !== expected.session_id || live.session.runtime_provider !== expected.runtime_provider
    || live.session.runtime_provider === 'himind.builtin' || !text.trim() || text.length > 32_000) {
    throw new Error('无法核实目标对话，请重新选择。');
  }
  if (!live.turn_state || live.turn_state.active_turn || live.pending_input?.length) {
    throw new Error('目标对话仍在运行或等待处理，请先回到对话处理。');
  }
  let pending: { operation?: string; session_id?: string; additional?: unknown[] } | null;
  try {
    pending = JSON.parse(storage.getItem('workspace-conversation-pending.v1:' + projectId) || 'null');
  } catch { throw new Error('投递状态无法核实，请先回到目标对话。'); }
  const pendingItems = [pending, ...(Array.isArray(pending?.additional) ? pending.additional : [])];
  if (pendingItems.some(value => {
    if (!value || typeof value !== 'object') return Boolean(value);
    const row = value as { operation?: string; session_id?: string };
    return row.operation !== 'create' && (!row.session_id || row.session_id === expected.session_id);
  })) throw new Error('目标对话有投递待核对，请先处理。');
  const saved = storage.getItem('workspace-conversation-ui.v1:' + projectId);
  let current: Record<string, unknown> = { version: 1, drafts: {}, reading: {} };
  let drafts: Record<string, string> = {};
  if (saved) {
    try {
      const value: unknown = JSON.parse(saved);
      if (!value || typeof value !== 'object' || Array.isArray(value)
        || (value as { version?: unknown }).version !== 1
        || !(value as { drafts?: unknown }).drafts || typeof (value as { drafts?: unknown }).drafts !== 'object'
        || Array.isArray((value as { drafts?: unknown }).drafts)) throw new Error();
      current = value as Record<string, unknown>;
      drafts = current.drafts as Record<string, string>;
      if (Object.entries(drafts).some(([key, text]) => !key || key.length > 512 || typeof text !== 'string' || text.length > 32_000)) throw new Error();
    } catch { throw new Error('已有草稿状态无法读取，请先回到目标对话。'); }
  }
  if (drafts[expected.session_id]) throw new Error('目标已有草稿，请先处理或选择其他对话。');
  if (!(expected.session_id in drafts) && Object.keys(drafts).length >= 200) {
    throw new Error('草稿已达本机上限，请先处理旧草稿。');
  }
  storage.setItem('workspace-conversation-ui.v1:' + projectId, JSON.stringify({
    ...current, selectedSessionId: expected.session_id, drafts: { ...drafts, [expected.session_id]: text },
  }));
}
