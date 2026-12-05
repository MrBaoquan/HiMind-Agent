import { useEffect, useRef, useState } from 'react';
import { Clock, Square } from 'lucide-react';
import { managedSessions, type ManagedBackgroundActivity, type ManagedEvent } from '../services/managedSessions';
import { formatTurnDuration } from './conversationTiming';

function RunningTime({ startedAt }: { startedAt: number }) {
  const [now, setNow] = useState(Date.now);
  useEffect(() => {
    const tick = () => setNow(Date.now());
    tick();
    const timer = window.setInterval(tick, 1000);
    return () => window.clearInterval(timer);
  }, [startedAt]);
  return now - startedAt >= 10_000 ? <>运行中 · {formatTurnDuration(now - startedAt)}</> : <>运行中</>;
}

export function ConversationActivity({ sessionId, nativeSessionId, observeBackground, activeTurn, startedAt, pendingTools, locate }: {
  sessionId: string;
  nativeSessionId?: string;
  observeBackground: boolean;
  activeTurn: string;
  startedAt?: number;
  pendingTools: ManagedEvent[];
  locate: (sequence: number) => void;
}) {
  const [groups, setGroups] = useState<ManagedBackgroundActivity[]>([]);
  const [stale, setStale] = useState(false);
  const [stopIssue, setStopIssue] = useState('');
  const [stopping, setStopping] = useState(false);
  const [refresh, setRefresh] = useState(0);
  const stoppingRef = useRef(false);
  const stopVersion = useRef(0);
  useEffect(() => {
    if (!observeBackground) {
      setGroups([]);
      setStale(false);
      setStopIssue('');
      return;
    }
    let disposed = false;
    let timer: number;
    let reading = false;
    async function read() {
      if (disposed || reading || document.hidden || stoppingRef.current) return;
      reading = true;
      const version = stopVersion.current;
      let delay = 12000;
      try {
        const next = await managedSessions.backgroundActivity(sessionId);
        if (disposed || version !== stopVersion.current) return;
        setGroups(next.groups);
        setStale(false);
        if (!next.groups.length) setStopIssue('');
        delay = next.groups.length ? 4000 : 12000;
      } catch {
        if (disposed || version !== stopVersion.current) return;
        setStale(true);
        delay = 30000;
      } finally {
        reading = false;
        if (!disposed && !stoppingRef.current && !document.hidden) timer = window.setTimeout(read, delay);
      }
    }
    const wake = () => {
      window.clearTimeout(timer);
      if (!document.hidden) void read();
    };
    void read();
    document.addEventListener('visibilitychange', wake);
    return () => {
      disposed = true;
      window.clearTimeout(timer);
      document.removeEventListener('visibilitychange', wake);
    };
  }, [observeBackground, refresh, sessionId, nativeSessionId]);

  async function stop(group: ManagedBackgroundActivity, processId: string) {
    if (stale || stoppingRef.current) return;
    stoppingRef.current = true;
    stopVersion.current++;
    setStopping(true);
    setStopIssue('');
    try {
      const result = await managedSessions.stopBackgroundActivity(sessionId, processId, group);
      if (result.active) setStopIssue('终端仍在运行');
      else setGroups(current => current.flatMap(row => {
        if (row.segment !== group.segment || row.owner !== group.owner) return [row];
        const process_ids = row.process_ids.filter(id => id !== processId);
        return process_ids.length ? [{ ...row, process_ids }] : [];
      }));
    } catch {
      setStale(true);
      setStopIssue('停止结果待核对');
    } finally {
      stoppingRef.current = false;
      setStopping(false);
      setRefresh(version => version + 1);
    }
  }

  const terminals = observeBackground ? groups.flatMap(group => group.process_ids.map(processId => ({ group, processId }))) : [];
  const latest = pendingTools[pendingTools.length - 1];
  const running = activeTurn && startedAt !== undefined ? <RunningTime startedAt={startedAt} /> : null;
  if (!terminals.length && !latest && !stopIssue) return running ? <div className="conversation-composer-activity conversation-running-time">
    <Clock size={13} aria-hidden="true" /><small>{running}</small>
  </div> : null;
  return <details className="conversation-composer-activity">
    <summary>
      <Clock size={13} aria-hidden="true" />
      <span>{terminals.length ? `后台终端 · ${terminals.length}` : latest?.event.payload.label || '工具活动'}</span>
      <small>{running ?? (terminals.length ? stale ? '状态待核对' : '进行中'
        : latest?.event.turn_id === activeTurn ? '进行中' : '结果待核对')}</small>
    </summary>
    <ul>
      {terminals.map(({ group, processId }) => <li key={group.segment + ':' + processId}>
        <span>终端 {processId}</span>
        <button type="button" className="btn btn-icon" disabled={stale || stopping}
          onClick={() => void stop(group, processId)} aria-label={`停止后台终端 ${processId}`} title="停止后台终端">
          <Square size={13} aria-hidden="true" />
        </button>
      </li>)}
      {pendingTools.slice(-6).map(row => <li key={row.sequence}>
        <button type="button" className="btn btn-quiet" onClick={() => locate(row.sequence)}>
          {row.event.payload.label || '工具活动'}
        </button>
        <small>{row.event.turn_id === activeTurn ? '进行中' : '结果待核对'}</small>
      </li>)}
    </ul>
    {stopIssue ? <small role="status">{stopIssue}</small> : null}
  </details>;
}
