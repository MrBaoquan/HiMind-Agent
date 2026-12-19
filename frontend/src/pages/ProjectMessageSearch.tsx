import { ArrowUpRight, Search, X } from 'lucide-react';
import { useEffect, useId, useRef, useState } from 'react';
import { ModalSurface } from '../components/ModalSurface';
import { managedSessions, type ManagedMessageMatch } from '../services/managedSessions';

export function ProjectMessageSearch({ project, allAvailable, projectLabels, quote, onOpen, onClose }: {
  project: string;
  quote?: boolean;
  allAvailable: boolean;
  projectLabels?: ReadonlyMap<string, string>;
  onOpen: (match: ManagedMessageMatch) => void;
  onClose: () => void;
}) {
  const heading = useId();
  const [query, setQuery] = useState('');
  const [allProjects, setAllProjects] = useState(false);
  const [items, setItems] = useState<ManagedMessageMatch[]>([]);
  const [next, setNext] = useState<number | null>(null);
  const [status, setStatus] = useState<'idle' | 'loading' | 'ready' | 'error'>('idle');
  const generation = useRef(0);

  async function search(value: string, token: number, before?: number) {
    setStatus('loading');
    try {
      const page = allProjects ? await managedSessions.searchAllMessages(value, before)
        : await managedSessions.searchMessages(project, value, before);
      if (token !== generation.current) return;
      setItems(items => before === undefined ? page.matches : [...items, ...page.matches]);
      setNext(page.next_before);
      setStatus('ready');
    } catch { if (token === generation.current) setStatus('error'); }
  }

  useEffect(() => {
    const token = ++generation.current;
    const value = query.trim();
    setItems([]);
    setNext(null);
    setStatus(value ? 'loading' : 'idle');
    if (!value) return;
    const timer = setTimeout(() => { void search(value, token); }, 200);
    return () => { generation.current += 1; clearTimeout(timer); };
  }, [project, query, allProjects]);

  return <ModalSurface className="conversation-project-search" titleId={heading} onClose={onClose} dismissOnBackdrop>
    <header><h2 id={heading}>{quote ? '选择同项目消息 · 链接与摘录放入草稿' : '搜索项目消息'}</h2><button className="btn btn-icon" type="button" aria-label="关闭项目消息搜索" onClick={onClose}><X size={15} /></button></header>
    <label className="conversation-project-search-input"><Search size={16} aria-hidden="true" />
      <input data-initial-focus type="search" aria-label="搜索消息正文" placeholder="输入消息正文" maxLength={200}
        value={query} onChange={event => setQuery(event.target.value)} />
    </label>
    {allAvailable ? <select aria-label="搜索范围" value={allProjects ? 'all' : 'project'}
      onChange={event => setAllProjects(event.target.value === 'all')}>
      <option value="project">当前项目</option>
      <option value="all">全部项目</option>
    </select> : null}
    <div className="conversation-project-search-results" aria-busy={status === 'loading'} aria-label="消息匹配">
      {items.map(item => <button key={`${item.session_id}:${item.sequence}`} type="button" className="btn" onClick={() => onOpen(item)}>
        <span><strong>{item.title}{allProjects && item.project_id && projectLabels?.has(item.project_id) ? ` · ${projectLabels.get(item.project_id)}` : ''}</strong><small>{item.snippet}</small></span><ArrowUpRight size={14} aria-hidden="true" />
      </button>)}
      <p role="status">{status === 'loading' ? '正在查找…' : status === 'error' ? '暂时无法查找消息' : status === 'ready' && !items.length ? '没有匹配的消息' : ''}</p>
    </div>
    {next !== null ? <footer><button type="button" className="btn" disabled={status === 'loading'} onClick={() => void search(query.trim(), generation.current, next)}>更多匹配</button></footer> : null}
  </ModalSurface>;
}
