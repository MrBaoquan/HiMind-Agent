import { ArrowDown, ArrowUp, FolderSearch, Search, X } from 'lucide-react';
import { useEffect, useRef, useState } from 'react';
import { managedSessions, type ManagedMessageMatch } from '../services/managedSessions';

export function ConversationFind({ session, revision, onLocate, onSearchProject, onClose }: {
  session: string;
  revision: number;
  onLocate: (sequence: number) => void;
  onSearchProject?: () => void;
  onClose: () => void;
}) {
  const [query, setQuery] = useState('');
  const [matches, setMatches] = useState<ManagedMessageMatch[]>([]);
  const [selected, setSelected] = useState(-1);
  const [status, setStatus] = useState<'idle' | 'reading' | 'ready' | 'error'>('idle');
  const [next, setNext] = useState<number | null>(null);
  const generation = useRef(0);
  const input = useRef<HTMLInputElement>(null);
  useEffect(() => { input.current?.focus(); }, []);

  useEffect(() => {
    const token = ++generation.current;
    setMatches([]);
    setNext(null);
    setSelected(-1);
    const needle = query.trim();
    if (!needle) { setStatus('idle'); return; }
    setStatus('reading');
    const timer = setTimeout(async () => {
      try {
        const page = await managedSessions.searchSessionMessages(session, needle, revision);
        if (token !== generation.current) return;
        setMatches(page.matches);
        setNext(page.next_before);
        setStatus('ready');
      } catch { if (token === generation.current) setStatus('error'); }
    }, 200);
    return () => { generation.current += 1; clearTimeout(timer); };
  }, [session, revision, query]);

  async function move(previous: boolean) {
    if (!matches.length || status === 'reading') return;
    if (!previous && selected === matches.length - 1 && next !== null) {
      const token = generation.current;
      setStatus('reading');
      try {
        const page = await managedSessions.searchSessionMessages(session, query.trim(), revision, next);
        if (token !== generation.current) return;
        setNext(page.next_before);
        if (page.matches.length) {
          setMatches([...matches, ...page.matches]);
          setSelected(matches.length);
          onLocate(page.matches[0].sequence);
        }
        setStatus('ready');
      } catch { if (token === generation.current) setStatus('error'); }
      return;
    }
    const index = selected < 0 ? (previous && next === null ? matches.length - 1 : 0)
      : (selected + (previous ? -1 : 1) + matches.length) % matches.length;
    setSelected(index);
    onLocate(matches[index].sequence);
  }

  return <form className="conversation-find" role="search" aria-label="在当前会话中查找" onSubmit={event => {
    event.preventDefault(); void move(false);
  }} onKeyDownCapture={event => {
    if (event.key === 'Escape') { event.preventDefault(); event.stopPropagation(); onClose(); }
    if (event.key === 'Enter' && event.shiftKey && !event.nativeEvent.isComposing) { event.preventDefault(); void move(true); }
  }}>
    <Search size={14} aria-hidden="true" />
    <input ref={input} type="text" role="searchbox" aria-label="查找消息" placeholder="查找消息" value={query} maxLength={120}
      onChange={event => setQuery(event.target.value)} />
    <span role="status">{status === 'reading' ? '查找中…' : status === 'error' ? '查找失败'
      : status === 'ready' && !matches.length ? '未找到'
      : matches.length ? `${Math.max(0, selected + 1)} / ${matches.length}${next !== null ? '+' : ''}` : ''}</span>
    <button className="btn btn-icon" type="button" aria-label="上一个匹配消息" title="上一个匹配消息"
      disabled={!matches.length || status === 'reading'} onClick={() => void move(true)}><ArrowUp size={14} aria-hidden="true" /></button>
    <button className="btn btn-icon" type="submit" aria-label="下一个匹配消息" title="下一个匹配消息"
      disabled={!matches.length || status === 'reading'}><ArrowDown size={14} aria-hidden="true" /></button>
    {onSearchProject ? <button className="btn btn-icon" type="button" aria-label="搜索项目消息" title="搜索项目消息"
      onClick={onSearchProject}><FolderSearch size={14} aria-hidden="true" /></button> : null}
    <button className="btn btn-icon" type="button" aria-label="关闭消息查找" title="关闭消息查找"
      onClick={onClose}><X size={14} aria-hidden="true" /></button>
  </form>;
}
