import { useEffect, useRef, useState } from 'react';
import { MessageCircle, RefreshCw, Settings } from 'lucide-react';
import { EmptyState, PageHeader } from '../components/Common';
import { BusyIndicator } from '../components/BusyIndicator';
import { SecondarySidebarPortal, useSecondarySidebar } from '../components/SecondarySidebarContext';
import { PersonalImChatSession, readPersonalImSessions, type CurrentSession } from '../components/PersonalImChat';
import type { PersonalChatTarget } from '../work/personalChatNavigation';
import './PersonalChatWorkPage.css';

/** Private-channel UI only. These sessions never enter the public work index. */
export function PersonalChatWorkPage({ visible = true, target = {}, revision = 0, onConfigure, onLocationChange }: { visible?: boolean; target?: PersonalChatTarget; revision?: number; onConfigure: () => void; onLocationChange?: (target: PersonalChatTarget) => void }) {
  const [directory, setDirectory] = useState<{ scope: string; rows: CurrentSession[] }>({ scope: '', rows: [] });
  const [selected, setSelected] = useState(target.sessionId || '');
  const selectedRef = useRef(selected); selectedRef.current = selected;
  const [opened, setOpened] = useState<Record<string, CurrentSession | null>>(() => target.sessionId ? { [target.sessionId]: null } : {});
  const [loading, setLoading] = useState(true), [readFailed, setReadFailed] = useState(false), [refresh, setRefresh] = useState(0);
  const requested = useRef(target); requested.current = target;
  const scope = JSON.stringify(target);
  const sidebar = useSecondarySidebar();
  const sessions = directory.scope === scope ? directory.rows : [];
  useEffect(() => {
    if (!visible) return;
    let active = true;
    const exact = requested.current;
    if (exact.sessionId) { setSelected(exact.sessionId); setOpened(previous => ({ ...previous, [exact.sessionId!]: previous[exact.sessionId!] || null })); }
    setLoading(true); setReadFailed(false);
    void readPersonalImSessions(exact).then(rows => {
      if (!active) return;
      if (exact.instanceId && rows.length !== 1) throw new Error('PERSONAL_CHAT_SESSION_UNAVAILABLE');
      setDirectory({ scope, rows });
      const next = exact.sessionId || (exact.instanceId ? rows[0]?.session_id : selectedRef.current || rows[0]?.session_id) || '';
      setSelected(next);
      if (next) setOpened(previous => ({ ...previous, [next]: rows.find(row => row.session_id === next) || previous[next] || null }));
    }).catch(() => { if (active) setReadFailed(true); }).finally(() => { if (active) setLoading(false); });
    return () => { active = false; };
  }, [visible, scope, revision, refresh]);
  useEffect(() => { if (selected) onLocationChange?.({ sessionId: selected }); }, [selected, onLocationChange]);
  const select = (entry: CurrentSession) => {
    setSelected(entry.session_id); setOpened(previous => ({ ...previous, [entry.session_id]: entry })); sidebar?.close();
  };
  const unlisted = selected && !sessions.some(row => row.session_id === selected) ? opened[selected] : null;
  const list = unlisted ? [unlisted, ...sessions] : sessions;
  return <>
    <SecondarySidebarPortal region="personal-chat">
      <header className="region-sidebar-heading"><h1>微信</h1></header>
      <div className="personal-chat-directory" role="group" aria-label="私有会话" data-sidebar-scroll>
        {list.map(row => <button key={row.session_id} type="button" className="personal-chat-session-row"
          data-private-session-entry={row.session_id} aria-current={row.session_id === selected ? 'true' : undefined}
          title={`${row.workspace_label} · ${row.execution_provider_label} · ${row.session_suffix}`} disabled={loading}
          onClick={() => select(row)}>
          <MessageCircle size={17} aria-hidden="true" />
          <span><strong>{row.workspace_label || '微信会话'}</strong><small>{row.execution_provider_label} · {row.session_suffix}</small></span>
        </button>)}
        {!list.length && loading ? <p className="region-sidebar-empty">正在读取会话…</p> : null}
      </div>
    </SecondarySidebarPortal>
    <section className="personal-chat-work-page" aria-label="微信工作区">
    <PageHeader title="微信会话" actions={<><button className="btn btn-quiet" title="更新会话" aria-busy={loading} disabled={loading} onClick={() => setRefresh(value => value + 1)}>{loading ? <BusyIndicator size={14} /> : <RefreshCw size={14} />}{loading ? '正在读取…' : '更新会话'}</button><button className="btn btn-quiet" title="连接与授权" onClick={onConfigure}><Settings size={14} />连接与授权</button></>} />
    <p className="personal-chat-scope">沿用微信中的原会话、执行器与授权；微信内容不参与全局查找。</p>
    {readFailed && selected ? <p className="personal-chat-issue" role="status">{list.length ? '微信来源暂不可用。当前会话已保留，请重试或检查连接。' : '微信来源暂不可用。请更新会话或检查连接。'}</p> : null}
    {sessions.length >= 32 ? <p className="personal-chat-scope" role="status">当前来源最多返回 32 项活跃通道记录。</p> : null}
    {!selected && !loading ? <div role="status"><EmptyState icon={MessageCircle}
      title={readFailed ? '暂时无法读取微信会话' : '尚未启用微信会话'}
      text={readFailed ? '请更新会话重试，或在「连接与授权」中检查连接。' : '完成配对后，可在这里接续微信中的会话。'} /></div> : null}
    <div className="personal-chat-body">{Object.entries(opened).map(([id, selection]) => <div key={id} hidden={selected !== id} data-private-session-id={id}><PersonalImChatSession sessionId={id} selection={selection || undefined} selectionLoading={loading && selected === id} selectionError={readFailed} visible={visible && selected === id} /></div>)}</div>
    </section>
  </>;
}
