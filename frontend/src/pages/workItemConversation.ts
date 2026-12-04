import { conversationPathKey } from './conversationWorkspaceTarget.ts';
import { readManagedConversationUiState, writeManagedConversationUiState, type StorageLike } from './managedConversationUiState.ts';

export type WorkItemConversation = {
  scope: string; request_id: string; project_id: string; project_name: string; path: string; draft: string; session_id?: string;
};

export function workItemDraftScope(requestId?: string): string | undefined {
  return /^(work-item:wi-[A-Za-z0-9-]+):\d{1,2}$/.exec(requestId || '')?.[1];
}

export function conversationDraftKey(path?: string, requestId?: string) {
  return workItemDraftScope(requestId) || conversationPathKey(path);
}

export function seedWorkItemDraft(target: WorkItemConversation, storage: StorageLike = localStorage) {
  if (!target.project_id || !target.path || !target.scope || workItemDraftScope(target.request_id) !== target.scope
    || !target.draft || target.draft.length > 32_000) throw new Error('反馈对话草稿无效');
  if (target.session_id) return;
  const state = readManagedConversationUiState(target.project_id, storage);
  if (Object.prototype.hasOwnProperty.call(state.firstDrafts || {}, target.scope)) return;
  writeManagedConversationUiState(target.project_id, { ...state, firstDrafts: { ...state.firstDrafts, [target.scope]: target.draft } }, storage);
  if (readManagedConversationUiState(target.project_id, storage).firstDrafts?.[target.scope] !== target.draft) {
    throw new Error('无法保存反馈对话草稿');
  }
}
