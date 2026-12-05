import { List, X } from 'lucide-react';
import { useEffect, useId, useRef, useState } from 'react';
import { ModalSurface } from '../components/ModalSurface';
import { managedSessions, type ManagedMessageMatch } from '../services/managedSessions';

export function ConversationTurnNavigator({ session, revision, bookmarks, onLocate }: {
  session: string;
  revision: number;
  bookmarks?: readonly number[];
  onLocate: (sequence: number, eventType?: 'host.workflow_artifact') => void;
}) {
  const [open, setOpen] = useState(false);
  const [items, setItems] = useState<ManagedMessageMatch[]>([]);
  const [next, setNext] = useState<number | null>(null);
  const [status, setStatus] = useState<'loading' | 'ready' | 'error'>('loading');
  const generation = useRef(0);
  const trigger = useRef<HTMLButtonElement>(null);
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

  function close() {
    setOpen(false);
    requestAnimationFrame(() => trigger.current?.focus({ preventScroll: true }));
  }

  return <>
    <button ref={trigger} type="button" className="btn btn-icon conversation-subtle-action" aria-label="轮次导航"
      title="轮次导航" aria-expanded={open} onClick={() => setOpen(true)}><List size={16} aria-hidden="true" /></button>
    {open ? <ModalSurface className="conversation-project-search" titleId={title} onClose={close} dismissOnBackdrop>
      <header><h2 id={title}>轮次导航</h2>
        <button type="button" className="btn btn-icon" aria-label="关闭轮次导航" title="关闭轮次导航" onClick={close}>
          <X size={15} aria-hidden="true" />
        </button>
      </header>
      {bookmarks?.length ? <div className="conversation-project-search-results" aria-label="书签">
        {bookmarks.map(sequence => <button key={sequence} type="button" className="btn" onClick={() => {
          close();
          onLocate(sequence);
        }}><span>书签 #{sequence}</span></button>)}
      </div> : null}
      <div className="conversation-project-search-results" aria-busy={status === 'loading'}>
        {items.map(item => <button key={item.sequence} type="button" className="btn" onClick={() => {
          close();
          onLocate(item.sequence, item.event_type === 'host.workflow_artifact' ? item.event_type : undefined);
        }}><span><small>{item.event_type === 'host.workflow_artifact' ? '产物 · ' : ''}{item.snippet}</small></span></button>)}
        {status === 'loading' ? <p role="status">读取轮次…</p>
          : status === 'error' ? <button type="button" className="btn btn-quiet" onClick={() => void read(generation.current, next ?? undefined)}>重试</button>
          : !items.length ? <p role="status">暂无提问或产物</p> : null}
      </div>
      {next !== null && status !== 'error' ? <footer><button type="button" className="btn" disabled={status === 'loading'}
        onClick={() => void read(generation.current, next)}>更早的轮次</button></footer> : null}
    </ModalSurface> : null}
  </>;
}
