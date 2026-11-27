import { managedProviderNames, type ManagedProvider } from '../services/managedProviders.ts';

export type ConversationReadingPosition = { top: number; follow: boolean; anchor?: number; offset?: number };
export type ManagedSubmission = { requestId: string; turnId?: string; providerRequestId?: string; hadAttachments?: boolean };
export type ManagedConversationUiState = {
  selectedSessionId: string | null;
  firstDrafts?: Record<string, string>;
  drafts: Record<string, string>;
  reading: Record<string, ConversationReadingPosition>;
  defaultProvider?: ManagedProvider;
  defaultOpenCodeInstance?: string;
  lastSubmission?: Record<string, ManagedSubmission>;
};

export interface StorageLike {
  getItem(key: string): string | null;
  setItem(key: string, value: string): void;
}

const MAX_SESSIONS = 200;
const MAX_DRAFT_LENGTH = 32_000;
const emptyState = (): ManagedConversationUiState => ({ selectedSessionId: null, drafts: {}, reading: {} });
const storageKey = (projectId: string) => `workspace-conversation-ui.v1:${projectId}`;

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

export function readManagedConversationUiState(projectId: string, storage: StorageLike = localStorage): ManagedConversationUiState {
  try {
    const raw = storage.getItem(storageKey(projectId));
    if (!raw) return emptyState();
    const value: unknown = JSON.parse(raw);
    if (!isRecord(value) || value.version !== 1) return emptyState();
    const drafts = boundedEntries(value.drafts, item => typeof item === 'string' ? item.slice(0, MAX_DRAFT_LENGTH) : null);
    const reading = boundedEntries(value.reading, item => {
      if (!isRecord(item) || typeof item.top !== 'number' || !Number.isFinite(item.top)
        || typeof item.follow !== 'boolean') return null;
      return {
        top: Math.max(0, Math.min(item.top, 100_000_000)), follow: item.follow,
        ...(typeof item.anchor === 'number' && Number.isSafeInteger(item.anchor) && item.anchor > 0 ? { anchor: item.anchor } : {}),
        ...(typeof item.offset === 'number' && Number.isFinite(item.offset) ? { offset: Math.max(-100_000, Math.min(item.offset, 100_000)) } : {}),
      };
    });
    const selectedSessionId = typeof value.selectedSessionId === 'string' && value.selectedSessionId.length <= 512
      ? value.selectedSessionId
      : null;
    const defaultProvider = typeof value.defaultProvider === 'string' && Object.prototype.hasOwnProperty.call(managedProviderNames, value.defaultProvider)
      ? value.defaultProvider as ManagedProvider
      : undefined;
    const defaultOpenCodeInstance = typeof value.defaultOpenCodeInstance === 'string'
      && /^acp\.[A-Za-z0-9._-]{1,64}$/.test(value.defaultOpenCodeInstance)
      && value.defaultOpenCodeInstance.trim() === value.defaultOpenCodeInstance ? value.defaultOpenCodeInstance : undefined;
    const lastSubmission = boundedEntries(value.lastSubmission, item => {
      if (!isRecord(item) || typeof item.requestId !== 'string' || !/^[A-Za-z0-9_.:-]{8,128}$/.test(item.requestId)) return null;
      const identity = (value: unknown) => typeof value === 'string' && value.length > 0 && value.length <= 512 && !/[\u0000-\u001f\u007f]/.test(value) ? value : undefined;
      return { requestId: item.requestId, ...(identity(item.turnId) ? { turnId: identity(item.turnId) } : {}), ...(identity(item.providerRequestId) ? { providerRequestId: identity(item.providerRequestId) } : {}), ...(item.hadAttachments === true ? { hadAttachments: true } : {}) };
    });
    const firstDrafts = boundedEntries(value.firstDrafts, item => typeof item === 'string' && item ? item.slice(0, MAX_DRAFT_LENGTH) : null);
    return { selectedSessionId, drafts, reading, ...(Object.keys(firstDrafts).length ? { firstDrafts } : {}), ...(defaultProvider ? { defaultProvider } : {}), ...(defaultOpenCodeInstance ? { defaultOpenCodeInstance } : {}), ...(Object.keys(lastSubmission).length ? { lastSubmission } : {}) };
  } catch {
    return emptyState();
  }
}

export function writeManagedConversationUiState(
  projectId: string,
  state: ManagedConversationUiState,
  storage: StorageLike = localStorage,
): void {
  const bounded = {
    version: 1,
    selectedSessionId: state.selectedSessionId,
    ...(state.firstDrafts ? { firstDrafts: boundedEntries(state.firstDrafts, item => typeof item === 'string' && item ? item.slice(0, MAX_DRAFT_LENGTH) : null) } : {}),
    ...(state.defaultProvider ? { defaultProvider: state.defaultProvider } : {}),
    ...(state.defaultOpenCodeInstance ? { defaultOpenCodeInstance: state.defaultOpenCodeInstance } : {}),
    drafts: Object.fromEntries(Object.entries(state.drafts).slice(-MAX_SESSIONS)),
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

