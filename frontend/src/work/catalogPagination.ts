import type { ManagedCatalog } from '../services/managedSessions';

export type WorkConversationPage = ManagedCatalog & {
  schema_version: 'work.conversations.v1'; snapshot_id: string; observed_at: string; omitted: number;
};
export type WorkConversationScope = { project_id?: string; include_children?: boolean };
export type WorkConversationReader = (input: WorkConversationScope & { limit?: number; cursor?: string; query?: string }) => Promise<WorkConversationPage>;

export function mergeWorkConversationPage(previous: WorkConversationPage, next: WorkConversationPage): WorkConversationPage {
  if (!next.snapshot_id || next.schema_version !== 'work.conversations.v1' || next.snapshot_id !== previous.snapshot_id || next.total !== previous.total) throw new Error('WORK_CATALOG_SNAPSHOT_CHANGED');
  const ids = new Set(previous.sessions.map(session => session.session_id));
  if (next.sessions.some(session => ids.has(session.session_id))) throw new Error('WORK_CATALOG_PAGE_OVERLAP');
  return { ...next, sessions: [...previous.sessions, ...next.sessions], summaries: { ...previous.summaries, ...next.summaries }, omitted: previous.omitted + next.omitted };
}

/** Collect a source snapshot before mixed-source sorting, never live offset pages. */
export async function readWorkConversationSnapshot(read: WorkConversationReader, scope: WorkConversationScope, cancelled: () => boolean = () => false): Promise<WorkConversationPage> {
  let snapshot: WorkConversationPage | null = null;
  const cursors = new Set<string>();
  let cursor: string | undefined;
  do {
    if (cancelled()) throw new Error('WORK_CATALOG_READ_CANCELLED');
    const page = await read({ ...scope, limit: 200, ...(cursor ? { cursor } : {}) });
    if (cancelled()) throw new Error('WORK_CATALOG_READ_CANCELLED');
    if (page.schema_version !== 'work.conversations.v1' || !page.snapshot_id || !Number.isSafeInteger(page.total) || page.total < 0 || !Number.isSafeInteger(page.omitted) || page.omitted < 0) throw new Error('WORK_CATALOG_PAGE_INVALID');
    snapshot = snapshot ? mergeWorkConversationPage(snapshot, page) : page;
    cursor = page.next_cursor || undefined;
    if (cursor && cursors.has(cursor)) throw new Error('WORK_CATALOG_CURSOR_REPEATED');
    if (cursor) cursors.add(cursor);
  } while (cursor);
  if (snapshot.sessions.length + snapshot.omitted !== snapshot.total) throw new Error('WORK_CATALOG_SNAPSHOT_INCOMPLETE');
  return snapshot;
}

export function workCatalogError(error: unknown): string {
  const value = String(error);
  if (/SNAPSHOT_EXPIRED|CURSOR_SCOPE_MISMATCH/.test(value)) return '工作记录快照已失效，请更新记录后继续。';
  if (/SNAPSHOT_TOO_LARGE/.test(value)) return '当前范围记录过多，请缩小项目范围后重试。';
  return '工作记录读取失败，保留当前范围的上次快照。';
}
