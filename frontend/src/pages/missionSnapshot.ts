import type { MissionEvent, MissionSnapshot } from '../services/agentApi';

/** The store owns the global clock. A numerical gap can belong to another Mission. */
export async function readMissionSnapshot(read: (after: number) => Promise<MissionSnapshot>, after: number) {
  async function load(start: number) {
    const events = new Map<string, MissionEvent>();
    const idsBySequence = new Map<number, string>();
    let cursor = start;
    let identity = '';
    for (let page = 0; page <= 32; page++) {
      const snapshot = await read(cursor);
      const head = snapshot.mission.effective_wait?.cursor;
      const missionId = snapshot.mission.mission_id;
      if (identity && missionId !== identity) throw new Error('事件分页归属不一致，请重新读取');
      identity = missionId;
      if (!Number.isSafeInteger(snapshot.cursor) || snapshot.cursor < cursor) throw new Error('事件游标无效，请重新读取');
      for (const event of snapshot.events) {
        if (event.mission_id && event.mission_id !== identity || !Number.isSafeInteger(event.sequence)
          || event.sequence <= 0 || event.sequence > snapshot.cursor || !event.event_id) {
          throw new Error('事件归属或序列无效，请重新读取');
        }
        const previous = events.get(event.event_id);
        const existingId = idsBySequence.get(event.sequence);
        if (previous && previous.sequence !== event.sequence || existingId && existingId !== event.event_id) {
          throw new Error('事件序列冲突，请重新读取');
        }
        if (event.sequence <= cursor && !previous) continue;
        if (!previous) events.set(event.event_id, event);
        idsBySequence.set(event.sequence, event.event_id);
      }
      if (typeof head !== 'number' || snapshot.cursor >= head) {
        const sorted = [...events.values()].sort((a, b) => a.sequence - b.sequence);
        return { snapshot: { ...snapshot, events: sorted }, replace: start === 0 };
      }
      if (snapshot.cursor <= cursor) throw new Error('事件分页未推进，状态资格尚未确认；请重新读取');
      cursor = snapshot.cursor;
    }
    throw new Error('事件历史过长，尚未取得完整状态快照；请重新读取');
  }

  const result = await load(after);
  if (!result.snapshot.requires_snapshot || after === 0) return result;
  return load(0);
}
