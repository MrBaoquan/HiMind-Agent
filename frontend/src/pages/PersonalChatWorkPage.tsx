import { useEffect, useRef, useState } from 'react';
import { MessageCircle, RefreshCw, Settings } from 'lucide-react';
import { EmptyState, PageHeader } from '../components/Common';
import { BusyIndicator } from '../components/BusyIndicator';
import { PersonalImChatSession, readPersonalImSessions, type CurrentSession } from '../components/PersonalImChat';
import type { PersonalChatTarget } from '../work/personalChatNavigation';
import './PersonalChatWorkPage.css';

/** Private-channel UI only. These sessions never enter the public work index. */
export function PersonalChatWorkPage({ visible = true, target = {}, revision = 0, onConfigure, onLocationChange }: { visible?: boolean; target?: PersonalChatTarget; revision?: number; onConfigure: () => void; onLocationChange?: (target: PersonalChatTarget) => void }) {
  const [sessions, setSessions] = useState<CurrentSession[]>([]);
  const [selected, setSelected] = useState(target.sessionId || '');
  const selectedRef = useRef(selected); selectedRef.current = selected;
  const [opened, setOpened] = useState<Record<string, CurrentSession | null>>(() => target.sessionId ? { [target.sessionId]: null } : {});
  const [loading, setLoading] = useState(true), [error, setError] = useState(''), [refresh, setRefresh] = useState(0);
  const requested = useRef(target); requested.current = target;
  const scope = JSON.stringify(target);
  useEffect(() => {
    if (!visible) return;
    let active = true;
    const exact = requested.current;
    if (exact.sessionId) { setSelected(exact.sessionId); setOpened(previous => ({ ...previous, [exact.sessionId!]: previous[exact.sessionId!] || null })); }
    setLoading(true); setError('');
    void readPersonalImSessions(exact).then(rows => {
      if (!active) return;
      setSessions(rows);
      if (exact.instanceId && rows.length !== 1) throw new Error('PERSONAL_CHAT_SESSION_UNAVAILABLE');
      const next = exact.sessionId || (exact.instanceId ? rows[0]?.session_id : selectedRef.current || rows[0]?.session_id) || '';
      setSelected(next);
      if (next) setOpened(previous => ({ ...previous, [next]: rows.find(row => row.session_id === next) || previous[next] || null }));
    }).catch(() => { if (active) setError('微信来源暂不可用。当前会话已保留，请重试或检查连接。'); }).finally(() => { if (active) setLoading(false); });
    return () => { active = false; };
  }, [visible, scope, revision, refresh]);
  useEffect(() => { if (selected) onLocationChange?.({ sessionId: selected }); }, [selected, onLocationChange]);
  const select = (id: string) => { setSelected(id); setOpened(previous => ({ ...previous, [id]: sessions.find(row => row.session_id === id) || previous[id] || null })); };
  return <section className="personal-chat-work-page" aria-label="微信工作区">
    <PageHeader title="微信会话" actions={<><button className="btn btn-quiet" title="更新会话" aria-busy={loading} disabled={loading} onClick={() => setRefresh(value => value + 1)}>{loading ? <BusyIndicator size={14} /> : <RefreshCw size={14} />}{loading ? '正在读取…' : '更新会话'}</button><button className="btn btn-quiet" title="连接与授权" onClick={onConfigure}><Settings size={14} />连接与授权</button></>} />
    <p className="personal-chat-scope">沿用微信中的原会话、执行器与授权；微信内容不参与全局查找。</p>
    {error ? <p className="personal-chat-issue" role="status">{error}</p> : null}
    {sessions.length ? <label className="personal-chat-picker">当前会话<select aria-label="选择微信会话" value={selected} disabled={loading} onChange={event => select(event.target.value)}>{selected && !sessions.some(row => row.session_id === selected) ? <option value={selected}>已打开的历史会话</option> : null}{sessions.map(row => <option key={row.session_id} value={row.session_id}>{row.execution_provider_label} · {row.session_suffix} · {row.workspace_label}</option>)}</select></label> : null}
    {sessions.length >= 32 ? <p className="personal-chat-scope" role="status">当前来源最多返回 32 项活跃通道记录。</p> : null}
    {!selected && !loading ? <EmptyState icon={MessageCircle} title={error ? '当前尚未确认微信会话' : '尚未启用微信会话'} text="在连接与授权中完成配对后，可在这里接续同一会话。" /> : null}
    <div className="personal-chat-body">{Object.entries(opened).map(([id, selection]) => <div key={id} hidden={selected !== id} data-private-session-id={id}><PersonalImChatSession sessionId={id} selection={selection || undefined} selectionLoading={loading && selected === id} selectionError={Boolean(error)} visible={visible && selected === id} /></div>)}</div>
  </section>;
}
