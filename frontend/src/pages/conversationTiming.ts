import type { ManagedEvent } from '../services/managedSessions';

const messageClock = new Intl.DateTimeFormat('zh-CN', { hour: '2-digit', minute: '2-digit' });
const messageDay = new Intl.DateTimeFormat('zh-CN', { month: '2-digit', day: '2-digit' });
const messageDayWithYear = new Intl.DateTimeFormat('zh-CN', { year: 'numeric', month: '2-digit', day: '2-digit' });

export function formatMessageClock(time: Date) {
  return messageClock.format(time);
}

export function nativeTimestamp(value?: number | null) {
  return value != null && Number.isSafeInteger(value) && value > 0 && value <= 253_402_300_799_999 ? value : undefined;
}

export function recordedTimestamp(value?: string) {
  if (!value) return undefined;
  return nativeTimestamp(/^\d+$/.test(value) ? Number(value) * 1000 : Date.parse(value));
}

export function conversationTimestamp(row: ManagedEvent) {
  const native = nativeTimestamp(row.event.occurred_at_ms);
  return { value: native ?? recordedTimestamp(row.observed_at), recorded: native === undefined };
}

export function formatConversationTimestamp(ms: number) {
  const date = new Date(ms);
  const today = new Date();
  const yesterday = new Date(today);
  yesterday.setDate(today.getDate() - 1);
  const time = formatMessageClock(date);
  if (date.toDateString() === today.toDateString()) return '今天 ' + time;
  if (date.toDateString() === yesterday.toDateString()) return '昨天 ' + time;
  const day = (date.getFullYear() === today.getFullYear() ? messageDay : messageDayWithYear).format(date);
  return day + ' ' + time;
}

export function turnTimingKey({event}: ManagedEvent) {
  if (!event.runtime_provider || !event.provider_session_id || !event.turn_id) return undefined;
  return JSON.stringify([event.runtime_provider, event.provider_session_id, event.turn_id]);
}

export function conversationTurnTiming(events: readonly ManagedEvent[]) {
  const starts = new Map<string, number>();
  const terminal = new Set<string>();
  const elapsed = new Map<string, number>();
  for (const row of events) {
    const {event} = row;
    const key = turnTimingKey(row);
    if (!key) continue;
    const time = nativeTimestamp(event.occurred_at_ms);
    if (event.event_type === 'turn.started' && time !== undefined) {
      starts.set(key, time);
    } else if (['turn.completed', 'turn.canceled', 'turn.failed'].includes(event.event_type)) {
      if (event.payload.outcome === 'unknown') continue;
      terminal.add(key);
      const start = starts.get(key);
      if (start !== undefined && time !== undefined && time < start) continue;
      const native = nativeTimestamp(event.payload.turn_duration_ms);
      const difference = time !== undefined && start !== undefined && time > start ? time - start : undefined;
      if (native !== undefined && difference !== undefined && Math.abs(native - difference) >= 1000) continue;
      const duration = native ?? difference;
      if (duration !== undefined) elapsed.set(key, duration);
    }
  }
  return {starts, elapsed, terminal};
}

export function formatTurnDuration(ms: number) {
  const seconds = Math.floor(ms / 1000);
  if (seconds === 0) return '不到 1 秒';
  if (seconds < 60) return `${seconds} 秒`;
  const minutes = Math.floor(seconds / 60);
  if (minutes < 60) return `${minutes} 分 ${seconds % 60} 秒`;
  return `${Math.floor(minutes / 60)} 小时 ${minutes % 60} 分`;
}
