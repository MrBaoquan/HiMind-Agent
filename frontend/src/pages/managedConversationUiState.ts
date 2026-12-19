import { managedProviderNames, type ManagedProvider } from '../services/managedProviders.ts';
import type { ManagedFileReference, ManagedSkillReference } from '../services/managedSessions.ts';
import { parseDiffComments, parseWebComments, type DiffComment, type WebComment } from './conversationReviewComments.ts';

export type ConversationReadingPosition = { top: number; follow: boolean; anchor?: number; offset?: number; revision?: number };
export type ManagedSubmission = { requestId: string; turnId?: string; providerRequestId?: string; modelId?: string; hadAttachments?: boolean; hadReferences?: boolean };
export type ManagedConversationUiState = {
  selectedSessionId: string | null;
  selectedSessionLabel?: { id: string; title: string };
  firstDrafts?: Record<string, string>;
  drafts: Record<string, string>;
  draftFiles?: Record<string, ManagedFileReference[]>;
  draftSkills?: Record<string, ManagedSkillReference[]>;
  draftDiffComments?: Record<string, DiffComment[]>;
  draftWebComments?: Record<string, WebComment[]>;
  reading: Record<string, ConversationReadingPosition>;
  defaultProvider?: ManagedProvider;
  defaultOpenCodeInstance?: string;
  modelSelections?: Record<string, string>;
  lastSubmission?: Record<string, ManagedSubmission>;
};

export interface StorageLike {
  getItem(key: string): string | null;
  setItem(key: string, value: string): void;
  readonly length?: number;
  key?(index: number): string | null;
}

export type ConversationDraftScope = 'drafts' | 'firstDrafts';
export type ConversationDraftCopy = { key: string; content: string };

const MAX_SESSIONS = 200;
const MAX_DRAFT_LENGTH = 32_000;
const emptyState = (): ManagedConversationUiState => ({ selectedSessionId: null, drafts: {}, reading: {} });
const storageKey = (projectId: string) => `workspace-conversation-ui.v1:${projectId}`;
const readThroughKey = 'workspace-conversation-read-through.v1';
const draftPrefix = (projectId: string) => `workspace-conversation-draft.v2:${encodeURIComponent(projectId)}:`;

export function conversationDraftStorageKey(projectId: string, scope: ConversationDraftScope, id: string) {
  return `${draftPrefix(projectId)}${scope}:${encodeURIComponent(id)}`;
}

export function conversationDraftStorageTarget(projectId: string, key: string) {
  const prefix = draftPrefix(projectId);
  if (!key.startsWith(prefix)) return;
  const [scope, encodedId, suffix] = key.slice(prefix.length).split(':', 3);
  if ((scope !== 'drafts' && scope !== 'firstDrafts') || !encodedId || suffix !== undefined) return;
  try { return { scope, id: decodeURIComponent(encodedId) } as const; }
  catch { return undefined; }
}

function parseDrafts(value: unknown): Record<string, string> {
  if (!isRecord(value)) return {};
  return Object.fromEntries(Object.entries(value).filter(([id, text]) =>
    id.length > 0 && typeof text === 'string').map(([id, text]) => [id, (text as string).slice(0, MAX_DRAFT_LENGTH)]));
}

function readDrafts(projectId: string, value: Record<string, unknown>, storage: StorageLike) {
  const result = { drafts: parseDrafts(value.drafts), firstDrafts: parseDrafts(value.firstDrafts) };
  if (!storage.key || storage.length === undefined) return result;
  for (let index = 0; index < storage.length; index += 1) {
    const key = storage.key(index);
    if (!key) continue;
    const target = conversationDraftStorageTarget(projectId, key);
    if (!target) continue;
    const content = storage.getItem(key);
    if (content === null) continue;
    if (content || target.scope === 'firstDrafts' && target.id.startsWith('work-item:wi-')) {
      Object.defineProperty(result[target.scope], target.id, {
        value: content.slice(0, MAX_DRAFT_LENGTH), enumerable: true, configurable: true, writable: true,
      });
    } else delete result[target.scope][target.id];
  }
  return result;
}

export function writeConversationDraft(projectId: string, scope: ConversationDraftScope, id: string, content: string) {
  localStorage.setItem(conversationDraftStorageKey(projectId, scope, id), content.slice(0, MAX_DRAFT_LENGTH));
}

export function conversationDraftsProtectedFromArchive(candidates: readonly string[]) {
  const requested = new Set(candidates);
  const protectedIds = new Set<string>();
  const referenceFields = ['drafts', 'draftFiles', 'draftSkills', 'draftDiffComments', 'draftWebComments'];
  for (let index = 0; index < localStorage.length; index += 1) {
    const key = localStorage.key(index);
    if (!key) continue;
    const draft = /^workspace-conversation-draft\.v2:[^:]*:drafts:([^:]+)(?::copy:[^:]+)?$/.exec(key);
    if (draft) {
      const session = decodeURIComponent(draft[1]);
      if (requested.has(session) && localStorage.getItem(key)) protectedIds.add(session);
    } else if (key.startsWith('workspace-conversation-ui.v1:')) {
      const state: unknown = JSON.parse(localStorage.getItem(key) || 'null');
      if (!isRecord(state) || state.version !== 1) continue;
      for (const field of referenceFields) {
        const references = state[field];
        if (!isRecord(references)) continue;
        for (const session of candidates) {
          if (Object.prototype.hasOwnProperty.call(references, session) && references[session]) protectedIds.add(session);
        }
      }
    } else if (key.startsWith('workspace-conversation-pending.v1:')) {
      const pending: unknown = JSON.parse(localStorage.getItem(key) || 'null');
      if (!isRecord(pending)) continue;
      const records = [pending, ...(Array.isArray(pending.additional) ? pending.additional : [])];
      for (const record of records) {
        if (isRecord(record) && typeof record.session_id === 'string' && requested.has(record.session_id)) {
          protectedIds.add(record.session_id);
        }
      }
    }
  }
  return [...protectedIds];
}

export function readConversationDraftCopy(draftKey: string): ConversationDraftCopy | undefined {
  const prefix = `${draftKey}:copy:`;
  try {
    for (let index = 0; index < localStorage.length; index += 1) {
      const key = localStorage.key(index);
      if (!key?.startsWith(prefix)) continue;
      const content = localStorage.getItem(key);
      if (content) return { key, content: content.slice(0, MAX_DRAFT_LENGTH) };
    }
  } catch { /* A later focus or storage event can retry access. */ }
}

export function keepConversationDraftCopy(draftKey: string, content: string) {
  const key = `${draftKey}:copy:${crypto.randomUUID()}`;
  localStorage.setItem(key, content.slice(0, MAX_DRAFT_LENGTH));
  return { key, content };
}

export function readConversationReadThrough(): Record<string, number> {
  try {
    return boundedEntries(JSON.parse(localStorage.getItem(readThroughKey) || '{}'),
      item => typeof item === 'number' && Number.isSafeInteger(item) && item >= 0 ? item : null);
  } catch { return {}; }
}

export function writeConversationReadThrough(value: Record<string, number>) {
  try { localStorage.setItem(readThroughKey, JSON.stringify(Object.fromEntries(Object.entries(value).slice(-MAX_SESSIONS)))); }
  catch { /* Live status remains available without local storage. */ }
}
const modelIdentifier = (item: unknown) => typeof item === 'string' && item.length > 0 && item.length <= 2048
  && item.trim() === item && !/[\u0000-\u001f\u007f]/.test(item) ? item : null;

function isRecord(value: unknown): value is Record<string, unknown> {
  return Boolean(value) && typeof value === 'object' && !Array.isArray(value);
}

function boundedEntries<T>(value: unknown, parse: (item: unknown) => T | null): Record<string, T> {
  if (!isRecord(value)) return {};
  return Object.fromEntries(Object.entries(value).slice(-MAX_SESSIONS).flatMap(([key, item]) => {
    if (!key || key.length > 512) return [];
    const parsed = parse(item);
    return parsed === null ? [] : [[key, parsed]];
  }));
}

export function parseDraftFiles(item: unknown): ManagedFileReference[] | null {
  if (!Array.isArray(item)) return null;
  const files = item.slice(0, 8).flatMap(reference => {
    if (!isRecord(reference) || typeof reference.path !== 'string' || !reference.path || reference.path.length > 1024
      || typeof reference.identity !== 'string' || !/^[a-f0-9]{64}$/.test(reference.identity)) return [];
    return [{ path: reference.path, identity: reference.identity }];
  });
  return files.length ? files : null;
}

export function parseDraftSkills(item: unknown): ManagedSkillReference[] | null {
  if (!Array.isArray(item)) return null;
  const entries = item.slice(0, 8).flatMap(reference => {
    if (!isRecord(reference) || typeof reference.name !== 'string' || !/^[A-Za-z][A-Za-z0-9_.:-]{0,159}$/.test(reference.name)
      || typeof reference.id !== 'string' || !/^[a-f0-9]{64}$/.test(reference.id)
      || typeof reference.revision !== 'string' || !/^[a-f0-9]{64}$/.test(reference.revision)) return [];
    if (reference.package != null && reference.native_package != null) return [];
    const pkg = reference.package ?? reference.native_package;
    if (pkg != null && (!isRecord(pkg) || typeof pkg.id !== 'string' || typeof pkg.version !== 'string'
      || !/^[\w.-]{1,128}$/.test(pkg.id) || !/^[\w.+-]{1,128}$/.test(pkg.version))) return [];
    const packageRef = isRecord(pkg) && typeof pkg.id === 'string' && typeof pkg.version === 'string'
      ? { id: pkg.id, version: pkg.version } : undefined;
    return [{ name: reference.name, id: reference.id, revision: reference.revision,
      ...(packageRef ? reference.native_package ? { native_package: packageRef } : { package: packageRef } : {}) }];
  });
  return entries.length ? entries : null;
}

export function readManagedConversationUiState(projectId: string, storage: StorageLike = localStorage): ManagedConversationUiState {
  try {
    const raw = storage.getItem(storageKey(projectId));
    const parsed: unknown = raw ? JSON.parse(raw) : null;
    const value = isRecord(parsed) && parsed.version === 1 ? parsed : {};
    const { drafts, firstDrafts } = readDrafts(projectId, value, storage);
    const draftFiles = boundedEntries(value.draftFiles, parseDraftFiles);
    const draftSkills = boundedEntries(value.draftSkills, parseDraftSkills);
    const draftDiffComments = boundedEntries(value.draftDiffComments, parseDiffComments);
    const draftWebComments = boundedEntries(value.draftWebComments, parseWebComments);
    const reading = boundedEntries(value.reading, item => {
      if (!isRecord(item) || typeof item.top !== 'number' || !Number.isFinite(item.top)
        || typeof item.follow !== 'boolean') return null;
      return {
        top: Math.max(0, Math.min(item.top, 100_000_000)), follow: item.follow,
        ...(typeof item.anchor === 'number' && Number.isSafeInteger(item.anchor) && item.anchor > 0 ? { anchor: item.anchor } : {}),
        ...(typeof item.revision === 'number' && Number.isSafeInteger(item.revision) && item.revision >= 0 ? { revision: item.revision } : {}),
        ...(typeof item.offset === 'number' && Number.isFinite(item.offset) ? { offset: Math.max(-100_000, Math.min(item.offset, 100_000)) } : {}),
      };
    });
    const selectedSessionId = typeof value.selectedSessionId === 'string' && value.selectedSessionId.length <= 512
      ? value.selectedSessionId
      : null;
    const storedLabel = value.selectedSessionLabel;
    const selectedSessionLabel = selectedSessionId && isRecord(storedLabel) && storedLabel.id === selectedSessionId
      && typeof storedLabel.title === 'string' && storedLabel.title.length <= 512
      ? { id: selectedSessionId, title: storedLabel.title } : undefined;
    const defaultProvider = typeof value.defaultProvider === 'string' && Object.prototype.hasOwnProperty.call(managedProviderNames, value.defaultProvider)
      ? value.defaultProvider as ManagedProvider
      : undefined;
    const defaultOpenCodeInstance = typeof value.defaultOpenCodeInstance === 'string'
      && /^acp\.[A-Za-z0-9._-]{1,64}$/.test(value.defaultOpenCodeInstance)
      && value.defaultOpenCodeInstance.trim() === value.defaultOpenCodeInstance ? value.defaultOpenCodeInstance : undefined;
    const modelSelections = boundedEntries(value.modelSelections, modelIdentifier);
    const lastSubmission = boundedEntries(value.lastSubmission, item => {
      if (!isRecord(item) || typeof item.requestId !== 'string' || !/^[A-Za-z0-9_.:-]{8,128}$/.test(item.requestId)) return null;
      const identity = (value: unknown) => typeof value === 'string' && value.length > 0 && value.length <= 512 && !/[\u0000-\u001f\u007f]/.test(value) ? value : undefined;
      const modelId = typeof item.modelId === 'string' && /^[A-Za-z0-9][A-Za-z0-9._:+\/-]{0,159}$/.test(item.modelId) ? item.modelId : undefined;
      return { requestId: item.requestId, ...(identity(item.turnId) ? { turnId: identity(item.turnId) } : {}), ...(identity(item.providerRequestId) ? { providerRequestId: identity(item.providerRequestId) } : {}), ...(modelId ? { modelId } : {}), ...(item.hadAttachments === true ? { hadAttachments: true } : {}), ...(item.hadReferences === true ? { hadReferences: true } : {}) };
    });
    return { selectedSessionId, drafts, reading, ...(Object.keys(draftFiles).length ? { draftFiles } : {}), ...(Object.keys(draftSkills).length ? { draftSkills } : {}), ...(Object.keys(draftDiffComments).length ? { draftDiffComments } : {}), ...(Object.keys(draftWebComments).length ? { draftWebComments } : {}), ...(selectedSessionLabel ? { selectedSessionLabel } : {}), ...(Object.keys(firstDrafts).length ? { firstDrafts } : {}), ...(defaultProvider ? { defaultProvider } : {}), ...(defaultOpenCodeInstance ? { defaultOpenCodeInstance } : {}), ...(Object.keys(modelSelections).length ? { modelSelections } : {}), ...(Object.keys(lastSubmission).length ? { lastSubmission } : {}) };
  } catch {
    return emptyState();
  }
}

export function writeManagedConversationUiState(
  projectId: string,
  state: ManagedConversationUiState,
  storage: StorageLike = localStorage,
  writeDrafts = true,
): void {
  const separateDrafts = Boolean(storage.key && storage.length !== undefined);
  let legacy: Record<string, unknown> = {};
  if (separateDrafts) {
    const raw = storage.getItem(storageKey(projectId));
    const value: unknown = raw ? JSON.parse(raw) : null;
    if (isRecord(value) && value.version === 1) legacy = value;
    if (writeDrafts) {
      const stored = readDrafts(projectId, legacy, storage);
      for (const scope of ['drafts', 'firstDrafts'] as const) {
        const next = state[scope] ?? {};
        for (const id of new Set([...Object.keys(stored[scope]), ...Object.keys(next)])) {
          if (stored[scope][id] !== next[id]) {
            storage.setItem(conversationDraftStorageKey(projectId, scope, id), (next[id] ?? '').slice(0, MAX_DRAFT_LENGTH));
          }
        }
      }
    }
  }
  const bounded = {
    version: 1,
    selectedSessionId: state.selectedSessionId,
    ...(state.selectedSessionLabel && state.selectedSessionLabel.id === state.selectedSessionId
      ? { selectedSessionLabel: { id: state.selectedSessionLabel.id, title: state.selectedSessionLabel.title.slice(0, 512) } } : {}),
    firstDrafts: parseDrafts(separateDrafts ? legacy.firstDrafts : state.firstDrafts),
    ...(state.defaultProvider ? { defaultProvider: state.defaultProvider } : {}),
    ...(state.defaultOpenCodeInstance ? { defaultOpenCodeInstance: state.defaultOpenCodeInstance } : {}),
    ...(state.modelSelections ? { modelSelections: boundedEntries(state.modelSelections, modelIdentifier) } : {}),
    drafts: parseDrafts(separateDrafts ? legacy.drafts : state.drafts),
    ...(state.draftFiles ? { draftFiles: boundedEntries(state.draftFiles, parseDraftFiles) } : {}),
    ...(state.draftSkills ? { draftSkills: boundedEntries(state.draftSkills, parseDraftSkills) } : {}),
    ...(state.draftDiffComments ? { draftDiffComments: boundedEntries(state.draftDiffComments, parseDiffComments) } : {}),
    ...(state.draftWebComments ? { draftWebComments: boundedEntries(state.draftWebComments, parseWebComments) } : {}),
    reading: Object.fromEntries(Object.entries(state.reading).slice(-MAX_SESSIONS)),
    ...(state.lastSubmission ? { lastSubmission: Object.fromEntries(Object.entries(state.lastSubmission).slice(-MAX_SESSIONS)) } : {}),
  };
  storage.setItem(storageKey(projectId), JSON.stringify(bounded));
}

export function updateManagedConversationUiState(
  projectId: string,
  update: (state: ManagedConversationUiState) => ManagedConversationUiState,
  storage: StorageLike = localStorage,
): ManagedConversationUiState {
  const next = update(readManagedConversationUiState(projectId, storage));
  writeManagedConversationUiState(projectId, next, storage);
  return next;
}
