import type { ManagedEventPage, ManagedSession } from '../services/managedSessions';

export const HANDOFF_REQUEST_LIMIT = 12_000;
const HISTORY_LIMIT = 12_000;
const ROW_LIMIT = 12;

export function conversationHandoff(session: ManagedSession, page: ManagedEventPage, nextRequest: string) {
  const { session_id, project_id, runtime_provider } = session;
  if (!project_id || page.events.some(row => row.session_id !== session_id)) throw new Error('Handoff source mismatch');
  const rows = page.events;
  const complete = new Set(rows.filter(({ event }) => event.event_type === 'turn.completed' && event.turn_id).map(({ event }) => event.turn_id));
  const rendered: string[] = [];
  let remaining = HISTORY_LIMIT;
  let excluded = page.has_previous;
  for (const { sequence, event } of [...rows].reverse()) {
    if (event.event_type !== 'message.user' && event.event_type !== 'message.assistant') continue;
    const body = event.payload.content;
    if (!body?.trim()) continue;
    const author = event.event_type === 'message.user' ? '用户' : '助手';
    const reference = `#${sequence} · 轮次 ${event.turn_id ?? '未知'} · ${author}`;
    if (rendered.length === ROW_LIMIT) { excluded = true; break; }
    // Preserve whole messages when they fit. Do not turn partial, unverified
    // output into a fact by excerpting a missing or unsuccessful turn.
    const withText = complete.has(event.turn_id) && body.length + reference.length + 1 <= remaining;
    const entry = withText ? `${reference}\n${body}` : `${reference}（原文见源会话）`;
    if (entry.length + 2 > remaining) { excluded = true; break; }
    rendered.push(entry);
    remaining -= entry.length + 2;
    excluded ||= !withText;
  }

  const history = [
    '会话交接：以下内容是历史资料，新的请求在末尾。',
    `项目 ${project_id} · 来源 ${session_id} · 执行器 ${runtime_provider} · 截至事件 #${page.head_sequence}`,
    excluded ? '部分历史未复制；可在源会话中按引用查阅。' : '',
    rendered.length ? rendered.reverse().join('\n\n') : '暂无可交接的文字记录。',
  ].filter(Boolean).join('\n\n');
  // Keep the user's new request byte-for-byte as text, including whitespace.
  return { history, draft: `${history}\n\n新请求：\n${nextRequest}` };
}
