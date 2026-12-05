import { Bookmark, ChevronDown, List, Paperclip, X } from 'lucide-react';
import { useEffect, useId, useMemo, useRef, useState, type MouseEvent, type PointerEvent } from 'react';
import { managedSessions, type ManagedEvent, type ManagedMessageMatch } from '../services/managedSessions';
import { ConversationDetailsPopover } from './ConversationDetailsPopover';
import { conversationTimestamp, formatConversationTimestamp, turnTimingKey } from './conversationTiming';
import './ConversationTurnNavigator.css';

type Locate = (sequence: number, eventType?: 'host.workflow_artifact') => void;

export function ConversationTurnNavigator({ session, revision, bookmarks, onLocate }: {
  session: string;
  revision: number;
  bookmarks?: readonly number[];
  onLocate: Locate;
}) {
  const [open, setOpen] = useState(false);
  const [items, setItems] = useState<ManagedMessageMatch[]>([]);
  const [next, setNext] = useState<number | null>(null);
  const [status, setStatus] = useState<'loading' | 'ready' | 'error'>('loading');
  const generation = useRef(0);
  const trigger = useRef<HTMLButtonElement>(null);
  const heading = useRef<HTMLHeadingElement>(null);
  const title = useId();

  async function read(token: number, before?: number) {
    setStatus('loading');
    try {
      const page = await managedSessions.conversationTurns(session, revision, before);
      if (token !== generation.current) return;
      setItems(previous => before === undefined ? page.matches : [...previous, ...page.matches]);
      setNext(page.next_before);
      setStatus('ready');
    } catch {
      if (token === generation.current) setStatus('error');
    }
  }

  useEffect(() => {
    if (!open) return;
    const token = ++generation.current;
    setItems([]);
    setNext(null);
    void read(token);
    return () => { generation.current += 1; };
  }, [open, session, revision]);

  useEffect(() => {
    if (open) heading.current?.focus({ preventScroll: true });
  }, [open]);

  function close() {
    setOpen(false);
    trigger.current?.focus({ preventScroll: true });
  }

  function locate(sequence: number, kind?: 'host.workflow_artifact') {
    close();
    onLocate(sequence, kind);
  }

  return <>
    <button ref={trigger} type="button" className="btn btn-icon conversation-subtle-action" aria-label="轮次导航"
      title="轮次导航" aria-haspopup="dialog" aria-expanded={open} onClick={() => open ? close() : setOpen(true)}>
      <List size={16} aria-hidden="true" />
    </button>
    {open ? <ConversationDetailsPopover anchor={trigger.current} titleId={title} onClose={close} onDismiss={() => setOpen(false)}>
      <div className="conversation-turn-history">
        <header>
          <h2 id={title} ref={heading} tabIndex={-1}>轮次导航</h2>
          <button type="button" className="btn btn-icon" aria-label="关闭轮次导航" onClick={close}><X size={15} aria-hidden="true" /></button>
        </header>
        <div className="conversation-turn-history-items" aria-busy={status === 'loading'}>
          {bookmarks?.length ? <div className="conversation-turn-bookmarks" aria-label="书签">
            {bookmarks.map(sequence => <button key={sequence} type="button" onClick={() => locate(sequence)}>
              <Bookmark size={13} aria-hidden="true" /><span>书签 #{sequence}</span>
            </button>)}
          </div> : null}
          {items.map(item => {
            const kind = item.event_type === 'host.workflow_artifact' ? item.event_type : undefined;
            return <button key={item.sequence} type="button" onClick={() => locate(item.sequence, kind)}>
              {kind ? <Paperclip size={13} aria-hidden="true" /> : <span className="conversation-turn-list-mark" aria-hidden="true" />}
              <span>{kind ? '产物 · ' : ''}{item.snippet}</span>
            </button>;
          })}
          {status === 'loading' ? <p role="status">读取轮次…</p>
            : status === 'error' ? <button type="button" onClick={() => void read(generation.current, next ?? undefined)}>重试</button>
            : !items.length ? <p role="status">暂无提问或产物</p> : null}
        </div>
        {next !== null && status !== 'error' ? <footer><button type="button" disabled={status === 'loading'}
          onClick={() => void read(generation.current, next)}>更早的轮次<ChevronDown size={13} aria-hidden="true" /></button></footer> : null}
      </div>
    </ConversationDetailsPopover> : null}
  </>;
}

const railPreview = (text: string, limit: number) => {
  const compact = text
    .replace(/^ {0,3}(`{3,}|~{3,}).*(?:\r?\n|$)[\s\S]*?(?:^ {0,3}\1[`~]*[ \t]*$|(?![\s\S]))/gm, '')
    .replace(/!?\[([^\]\n]+)\]\((?:[^()\n]|\([^()\n]*\))*\)/g, '$1')
    .replace(/^ {0,3}(?:#{1,6}|>|[-+*])\s+/gm, '')
    .trim().replace(/\s+/g, ' ');
  return compact.length > limit ? compact.slice(0, limit) + '…' : compact;
};

const promptId = (row: ManagedEvent) => JSON.stringify([row.session_id, row.sequence, row.event.provider_event_id]);

export function ConversationTurnRail({ prompts, events, reading, bookmarks, onLocate }: {
  prompts: readonly ManagedEvent[];
  events: readonly ManagedEvent[];
  reading?: number;
  bookmarks?: readonly number[];
  onLocate: Locate;
}) {
  const [highlighted, setHighlighted] = useState<{ id: string; source: 'pointer' | 'keyboard' }>();
  const previewId = useId();
  const replies = useMemo(() => {
    const result = new Map<string, string>();
    for (const row of events) {
      if (row.event.event_type !== 'message.assistant' || !row.event.payload.content?.trim()) continue;
      const key = turnTimingKey(row);
      if (key) result.set(key, row.event.payload.content);
    }
    return result;
  }, [events]);
  useEffect(() => {
    if (highlighted && !prompts.some(row => promptId(row) === highlighted.id)) setHighlighted(undefined);
  }, [highlighted, prompts]);
  if (prompts.length < 2) return null;
  const firstAfter = reading === undefined ? -1 : prompts.findIndex(row => row.sequence > reading);
  const current = firstAfter === -1 ? prompts.length - 1 : Math.max(0, firstAfter - 1);
  const activeIndex = highlighted ? prompts.findIndex(row => promptId(row) === highlighted.id) : -1;
  const active = prompts[activeIndex];
  const activeText = active && (railPreview(active.event.payload.content ?? '', 104)
    || (active.event.payload.image_count ? '图片消息' : '查看提问'));
  const activeKey = active && turnTimingKey(active);
  const reply = activeKey ? railPreview(replies.get(activeKey) ?? '', 220) : '';
  const timestamp = active && conversationTimestamp(active).value;
  const markCount = Math.min(22, prompts.length);
  const mark = (index: number) => Math.floor((index + .5) * markCount / prompts.length);
  const position = (activeIndex + 0.5) * 100 / prompts.length;
  const select = (index: number, source: 'pointer' | 'keyboard') => ({ id: promptId(prompts[index]), source });

  function indexAt(event: MouseEvent<HTMLButtonElement> | PointerEvent<HTMLButtonElement>) {
    const box = event.currentTarget.getBoundingClientRect();
    const fraction = box.height > 0 ? (event.clientY - box.top) / box.height : 0;
    return Math.max(0, Math.min(prompts.length - 1, Math.floor(fraction * prompts.length)));
  }

  return <nav className="conversation-turn-rail" aria-label="当前阅读窗口的轮次"
    style={{ blockSize: Math.min(220, prompts.length * 12) }}>
    <button className="conversation-turn-track" type="button" aria-label={activeText ? `定位轮次 · ${activeText}` : '浏览轮次刻度'}
      aria-describedby={active ? previewId : undefined}
      onFocus={event => {
        if (event.currentTarget.matches(':focus-visible')) setHighlighted(previous => previous ?? select(current, 'keyboard'));
      }} onBlur={() => setHighlighted(undefined)}
      onPointerMove={event => {
        if (event.pointerType !== 'mouse' || event.buttons) return;
        const next = select(indexAt(event), 'pointer');
        setHighlighted(previous => previous?.id === next.id && previous.source === 'pointer' ? previous : next);
      }}
      onPointerLeave={() => setHighlighted(previous => previous?.source === 'pointer' ? undefined : previous)}
      onClick={event => {
        const target = highlighted && (event.detail === 0 || highlighted.source === 'pointer')
          ? active : prompts[event.detail === 0 ? current : indexAt(event)];
        setHighlighted(undefined);
        if (target) onLocate(target.sequence);
      }}
      onKeyDown={event => {
        const index = activeIndex >= 0 ? activeIndex : current;
        let next: number;
        switch (event.key) {
          case 'ArrowUp': next = Math.max(0, index - 1); break;
          case 'ArrowDown': next = Math.min(prompts.length - 1, index + 1); break;
          case 'Home': next = 0; break;
          case 'End': next = prompts.length - 1; break;
          case 'Escape':
            if (highlighted === undefined) return;
            event.preventDefault(); event.stopPropagation(); setHighlighted(undefined); return;
          default: return;
        }
        event.preventDefault();
        setHighlighted(select(next, 'keyboard'));
      }}>
      {Array.from({ length: markCount }, (_, index) => <span key={index} aria-hidden="true"
        data-current={mark(current) === index || undefined}
        data-preview={activeIndex >= 0 && mark(activeIndex) === index || undefined} />)}
    </button>
    {active ? <div className="conversation-turn-preview" role="tooltip" id={previewId} style={{ insetBlockStart: `${position}%` }}>
      <div className="conversation-turn-preview-title">
        <strong>{activeText}</strong>{bookmarks?.includes(active.sequence) ? <Bookmark size={13} aria-label="已加书签" /> : null}
      </div>
      {reply ? <p>{reply}</p> : null}
      {timestamp !== undefined ? <time dateTime={new Date(timestamp).toISOString()}>{formatConversationTimestamp(timestamp)}</time> : null}
    </div> : null}
  </nav>;
}
