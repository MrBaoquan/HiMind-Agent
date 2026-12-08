import { useCallback, useEffect, useState } from 'react';
import { listen } from '@tauri-apps/api/event';
import { invoke } from '../services/agentApi';

export type ImDestination = 'message' | 'pending' | 'reply' | 'work_item';

export type ImMessage = {
  request_id: string;
  identity: string;
  provider: string;
  kind: 'direct' | 'group';
  received_at: number;
  unread: boolean;
  conversation_key: string;
  preview: string | null;
};

export type ImOutcome = ImMessage & { pending: boolean; reply: boolean; work_item: boolean };
type ImPage = { messages: ImMessage[]; next_before: number | null };
type ImOutcomes = { outcomes: ImOutcome[]; partial: boolean };
type ImUnread = { group: boolean; direct: boolean };

export function imSourceLabel(message: ImMessage) {
  const platform = message.provider === 'com.himind.dingtalk-inbox' ? '钉钉' : 'IM';
  return platform + (message.kind === 'direct' ? '私聊' : '群 @我');
}

function equalOutcomes(previous: ImOutcome[], next: ImOutcome[]) {
  return previous.length === next.length && next.every((item, index) => {
    const old = previous[index];
    return item.identity === old.identity && item.request_id === old.request_id && item.provider === old.provider
      && item.kind === old.kind && item.received_at === old.received_at && item.unread === old.unread
      && item.conversation_key === old.conversation_key && item.preview === old.preview
      && item.pending === old.pending && item.reply === old.reply && item.work_item === old.work_item;
  });
}

export function useDesktopImInbox(active: boolean, enabled = true) {
  const [unread, setUnread] = useState<ImUnread>({ group: false, direct: false });
  const [outcomes, setOutcomes] = useState<ImOutcome[]>([]);
  const [partial, setPartial] = useState(false);
  const [messages, setMessages] = useState<ImMessage[]>([]);
  const [nextBefore, setNextBefore] = useState<number | null>(null);
  const [messageError, setMessageError] = useState(false);
  const [loading, setLoading] = useState(false);
  const [refreshKey, setRefreshKey] = useState(0);
  const refresh = useCallback(() => setRefreshKey(key => key + 1), []);

  useEffect(() => {
    if (!enabled) return;
    let disposed = false;
    let running = false;
    let queued = false;
    async function read() {
      if (disposed || document.hidden) return;
      if (running) { queued = true; return; }
      running = true;
      do {
        queued = false;
        try {
          const summary = await invoke<ImUnread>('desktop_im_inbox', { request: { action: 'unread' } });
          if (!disposed) setUnread(previous =>
            previous.group === summary.group && previous.direct === summary.direct ? previous : summary);
        } catch {
          // Retain the last readable summary through short ledger contention.
        }
      } while (queued && !disposed && !document.hidden);
      running = false;
    }
    const event = listen('desktop-im-inbox-changed', () => { void read(); }).catch(() => undefined);
    const onVisibility = () => { if (!document.hidden) void read(); };
    const timer = window.setInterval(() => { void read(); }, active ? 750 : 2500);
    document.addEventListener('visibilitychange', onVisibility);
    void read();
    return () => {
      disposed = true;
      clearInterval(timer);
      document.removeEventListener('visibilitychange', onVisibility);
      void event.then(stop => stop?.());
    };
  }, [active, enabled]);

  useEffect(() => {
    if (!enabled) return;
    let disposed = false;
    let running = false;
    let timer: number | undefined;
    async function read() {
      if (disposed || running || document.hidden) return;
      clearTimeout(timer);
      running = true;
      try {
        const snapshot = await invoke<ImOutcomes>('desktop_im_inbox', { request: { action: 'outcomes' } });
        if (!disposed) {
          setOutcomes(previous => equalOutcomes(previous, snapshot.outcomes) ? previous : snapshot.outcomes);
          setPartial(snapshot.partial);
        }
      } catch {
        if (!disposed) { setOutcomes(previous => previous.length ? [] : previous); setPartial(true); }
      } finally {
        running = false;
        if (!disposed && !document.hidden) timer = window.setTimeout(read, active ? 3000 : 12000);
      }
    }
    const onVisibility = () => { if (!document.hidden) void read(); };
    document.addEventListener('visibilitychange', onVisibility);
    void read();
    return () => {
      disposed = true;
      clearTimeout(timer);
      document.removeEventListener('visibilitychange', onVisibility);
    };
  }, [active, enabled, refreshKey]);

  useEffect(() => {
    if (!active || !enabled) return;
    let disposed = false;
    let running = false;
    async function read() {
      if (disposed || running || document.hidden) return;
      running = true;
      try {
        const page = await invoke<ImPage>('desktop_im_inbox', { request: { action: 'messages', before: null } });
        if (disposed) return;
        setMessageError(false);
        setMessages(previous => {
          const ids = new Set(page.messages.map(message => message.identity));
          const oldest = page.messages[page.messages.length - 1]?.received_at ?? 0;
          return page.next_before === null ? page.messages : [
            ...page.messages,
            ...previous.filter(message => !ids.has(message.identity) && message.received_at <= oldest),
          ];
        });
        setNextBefore(previous => previous === null ? page.next_before : previous);
      } catch {
        if (!disposed) setMessageError(true);
      } finally { running = false; }
    }
    const onVisibility = () => { if (!document.hidden) void read(); };
    document.addEventListener('visibilitychange', onVisibility);
    void read();
    const timer = window.setInterval(read, 1500);
    return () => {
      disposed = true;
      clearInterval(timer);
      document.removeEventListener('visibilitychange', onVisibility);
    };
  }, [active, enabled, refreshKey, unread]);

  async function loadMore() {
    if (nextBefore === null || loading) return;
    setLoading(true);
    try {
      const page = await invoke<ImPage>('desktop_im_inbox', { request: { action: 'messages', before: nextBefore } });
      setMessages(previous => {
        const ids = new Set(previous.map(message => message.identity));
        return [...previous, ...page.messages.filter(message => !ids.has(message.identity))];
      });
      setNextBefore(page.next_before);
      setMessageError(false);
    } catch { setMessageError(true); }
    finally { setLoading(false); }
  }

  const open = (request_id: string, destination: ImDestination) =>
    invoke<void>('desktop_im_inbox', { request: { action: 'open', request_id, destination } });

  return { unread, outcomes, partial, messages, messageError, loading, hasMore: nextBefore !== null,
    refresh, loadMore, open };
}
