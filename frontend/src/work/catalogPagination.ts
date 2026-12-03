import type { ManagedCatalog } from '../services/managedSessions';

export type WorkConversationPage = ManagedCatalog & {
  schema_version: 'work.conversations.v1'; snapshot_id: string; observed_at: string; omitted: number;
};
export type WorkConversationScope = { project_id?: string; include_children?: boolean };
export type WorkConversationReader = (input: WorkConversationScope & { limit?: number; cursor?: string; query?: string }) => Promise<WorkConversationPage>;

type WorkConversationRequest = Parameters<WorkConversationReader>[0];
const pendingReads = new WeakMap<WorkConversationReader, Map<string, Promise<WorkConversationPage>>>();

export function readWorkConversationPage(read: WorkConversationReader, input: WorkConversationRequest): Promise<WorkConversationPage> {
  const key = JSON.stringify([input.project_id, Boolean(input.include_children), input.limit, input.cursor, input.query]);
  let pending = pendingReads.get(read);
  if (!pending) {
    pending = new Map();
    pendingReads.set(read, pending);
  }
  const active = pending.get(key);
  if (active) return active;
  const operation = Promise.resolve().then(() => read(input)).then(page => {
    const count = page.sessions.length + page.omitted;
    if (page.schema_version !== 'work.conversations.v1' || !page.snapshot_id
      || !Number.isSafeInteger(page.total) || !Number.isSafeInteger(page.omitted) || page.omitted < 0
      || count > page.total || (page.next_cursor && (count === 0 || count === page.total)))
      throw new Error('WORK_CATALOG_PAGE_INVALID');
    if (input.cursor && page.next_cursor === input.cursor) throw new Error('WORK_CATALOG_CURSOR_REPEATED');
    if (!input.cursor && !page.next_cursor && count !== page.total) throw new Error('WORK_CATALOG_SNAPSHOT_INCOMPLETE');
    return page;
  }).finally(() => pending.delete(key));
  pending.set(key, operation);
  return operation;
}

export function mergeWorkConversationPage(previous: WorkConversationPage, next: WorkConversationPage): WorkConversationPage {
  if (!next.snapshot_id || next.schema_version !== 'work.conversations.v1' || next.snapshot_id !== previous.snapshot_id || next.total !== previous.total) throw new Error('WORK_CATALOG_SNAPSHOT_CHANGED');
  const ids = new Set(previous.sessions.map(session => session.session_id));
  if (next.sessions.some(session => ids.has(session.session_id))) throw new Error('WORK_CATALOG_PAGE_OVERLAP');
  const sessions = [...previous.sessions, ...next.sessions];
  const omitted = previous.omitted + next.omitted;
  if (sessions.length + omitted > next.total || (!next.next_cursor && sessions.length + omitted !== next.total)) throw new Error('WORK_CATALOG_SNAPSHOT_INCOMPLETE');
  return { ...next, sessions, summaries: { ...previous.summaries, ...next.summaries }, omitted };
}

export function workCatalogError(error: unknown): string {
  const value = String(error);
  if (/SNAPSHOT_EXPIRED|CURSOR_SCOPE_MISMATCH/.test(value)) return '工作记录快照已失效，请更新记录后继续。';
  if (/SNAPSHOT_TOO_LARGE/.test(value)) return '当前范围记录过多，请缩小项目范围后重试。';
  return '工作记录读取失败，保留当前范围的上次快照。';
}
