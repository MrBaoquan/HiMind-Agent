import { readManagedConversationUiState, writeManagedConversationUiState, type StorageLike } from './managedConversationUiState.ts';
import { conversationPathKey } from './conversationWorkspaceTarget.ts';

export const ENTRY_DRAFT_EVENT = 'himind:conversation-entry-draft';
export const entryDraftKey = (scope = '') => `conversation-entry-draft.v1:${encodeURIComponent(conversationPathKey(scope))}`;
const drafts = new Map<string, string>();
const unsaved = new Set<string>();
const limit = (value: unknown) => typeof value === 'string' ? value.slice(0, 32_000) : '';
/** This is a UI draft only. It never creates a session, submits a message, or changes a workspace binding. */
export function readEntryDraft(scope = '', storage: StorageLike = localStorage): string {
  const key = entryDraftKey(scope);
  if (unsaved.has(key) && drafts.has(key)) return drafts.get(key)!;
  try { const value = limit(storage.getItem(key)); drafts.set(key, value); return value; }
  catch { return drafts.get(key) || ''; }
}
export function writeEntryDraft(scope: string, value: string, storage: StorageLike = localStorage) {
  const key = entryDraftKey(scope), content = limit(value); drafts.set(key, content);
  // Keep live input if persistence fails; the caller displays the storage error.
  try { storage.setItem(key, content); unsaved.delete(key); }
  catch (error) { unsaved.add(key); throw error; }
  finally { if (typeof window !== 'undefined') window.dispatchEvent(new CustomEvent(ENTRY_DRAFT_EVENT, { detail: key })); }
}
export function reloadEntryDraft(scope: string, storage: StorageLike = localStorage) {
  drafts.delete(entryDraftKey(scope)); unsaved.delete(entryDraftKey(scope)); return readEntryDraft(scope, storage);
}
export type EntryDraftTransfer = { scope: string; projectId: string; path: string; source: string; target: string };
export function inspectEntryDraft(scope: string, projectId: string, path: string, storage: StorageLike = localStorage): EntryDraftTransfer {
  return { scope, projectId, path, source: readEntryDraft(scope, storage), target: readManagedConversationUiState(projectId, storage).firstDrafts?.[conversationPathKey(path)] || '' };
}
export function transferEntryDraft(request: EntryDraftTransfer, mode: 'replace' | 'append' | 'retain', storage: StorageLike = localStorage) {
  if (!request.projectId || !conversationPathKey(request.path)) throw new Error('ENTRY_DRAFT_TARGET_REQUIRED');
  const source = readEntryDraft(request.scope, storage), current = readManagedConversationUiState(request.projectId, storage);
  const key = conversationPathKey(request.path), target = current.firstDrafts?.[key] || '';
  if (source !== request.source || target !== request.target) throw new Error('ENTRY_DRAFT_CHANGED');
  if (mode === 'retain' || !source) return { sourceCleared: false };
  if (mode === 'replace' && target && source !== target) throw new Error('ENTRY_DRAFT_CONFLICT');
  const content = mode === 'append' && target && target !== source ? `${target}\n\n${source}` : source;
  if (content.length > 32_000) throw new Error('ENTRY_DRAFT_TOO_LONG');
  writeManagedConversationUiState(request.projectId, { ...current, firstDrafts: { ...current.firstDrafts, [key]: content }, selectedSessionId: null }, storage);
  if (readManagedConversationUiState(request.projectId, storage).firstDrafts?.[key] !== content) throw new Error('ENTRY_DRAFT_WRITE_UNCONFIRMED');
  try { writeEntryDraft(request.scope, '', storage); return { sourceCleared: true }; }
  catch { return { sourceCleared: false }; }
}
