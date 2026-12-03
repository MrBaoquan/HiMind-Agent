import { ArrowDown, ArrowUp, Search, X } from 'lucide-react';
import { useEffect, useRef, useState } from 'react';
import { managedSessions } from '../services/managedSessions';

const MAX_MATCHES = 500;

export function ConversationFind({ session, revision, onLocate, onClose }: {
  session: string;
  revision: number;
  onLocate: (sequence: number) => void;
  onClose: () => void;
}) {
  const [query, setQuery] = useState('');
  const [matches, setMatches] = useState<number[]>([]);
  const [selected, setSelected] = useState(-1);
  const [status, setStatus] = useState<'idle' | 'reading' | 'ready' | 'limit' | 'error'>('idle');
  const input = useRef<HTMLInputElement>(null);
  useEffect(() => { input.current?.focus(); }, []);

  useEffect(() => {
    setMatches([]);
    setSelected(-1);
    const needle = query.trim().toLocaleLowerCase();
    if (!needle) { setStatus('idle'); return; }
    setStatus('reading');
    let active = true;
    const timer = setTimeout(async () => {
      try {
        const found: number[] = [];
        let page = await managedSessions.events(session, undefined, 'latest');
        const initialRevision = page.history_revision ?? 0;
        while (active) {
          if ((page.history_revision ?? 0) !== initialRevision) { setStatus('error'); return; }
          for (const { sequence, event } of [...page.events].reverse()) {
            if ((event.event_type === 'message.user' || event.event_type === 'message.assistant')
              && event.payload.content?.toLocaleLowerCase().includes(needle)) found.push(sequence);
            if (found.length > MAX_MATCHES) break;
          }
          if (found.length > MAX_MATCHES || !page.has_previous) break;
          const previous = page.previous_cursor;
          page = await managedSessions.events(session, previous, 'before');
          if (page.previous_cursor === previous) break;
        }
        if (!active) return;
        setMatches(found.slice(0, MAX_MATCHES));
        setStatus(found.length > MAX_MATCHES ? 'limit' : 'ready');
      } catch { if (active) setStatus('error'); }
    }, 200);
    return () => { active = false; clearTimeout(timer); };
  }, [session, revision, query]);

  function move(previous: boolean) {
    if (!matches.length) return;
    const index = selected < 0 ? (previous ? matches.length - 1 : 0)
      : (selected + (previous ? -1 : 1) + matches.length) % matches.length;
    setSelected(index);
    onLocate(matches[index]);
  }

  return <form className="conversation-find" role="search" aria-label="在当前会话中查找" onSubmit={event => {
    event.preventDefault(); move(false);
  }} onKeyDownCapture={event => {
    if (event.key === 'Escape') { event.preventDefault(); event.stopPropagation(); onClose(); }
    if (event.key === 'Enter' && event.shiftKey && !event.nativeEvent.isComposing) { event.preventDefault(); move(true); }
  }}>
    <Search size={14} aria-hidden="true" />
    <input ref={input} type="text" role="searchbox" aria-label="查找消息" placeholder="查找消息" value={query} maxLength={120}
      onChange={event => setQuery(event.target.value)} />
    <span role="status">{status === 'reading' ? '查找中…' : status === 'error' ? '查找失败'
      : status === 'limit' ? `${Math.max(0, selected + 1)} / ${MAX_MATCHES}+`
      : status === 'ready' && !matches.length ? '未找到' : matches.length ? `${selected + 1} / ${matches.length}` : ''}</span>
    <button className="btn btn-icon" type="button" aria-label="上一个匹配消息" title="上一个匹配消息"
      disabled={!matches.length} onClick={() => move(true)}><ArrowUp size={14} aria-hidden="true" /></button>
    <button className="btn btn-icon" type="submit" aria-label="下一个匹配消息" title="下一个匹配消息"
      disabled={!matches.length}><ArrowDown size={14} aria-hidden="true" /></button>
    <button className="btn btn-icon" type="button" aria-label="关闭消息查找" title="关闭消息查找"
      onClick={onClose}><X size={14} aria-hidden="true" /></button>
  </form>;
}
