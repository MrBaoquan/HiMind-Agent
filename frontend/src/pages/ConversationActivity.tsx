import { useEffect, useRef, useState } from 'react';
import { Clock, Square } from 'lucide-react';
import { managedSessions, type ManagedBackgroundActivity, type ManagedEvent } from '../services/managedSessions';

export function ConversationActivity({ sessionId, observeBackground, activeTurn, pendingTools, locate }: {
  sessionId: string;
  observeBackground: boolean;
  activeTurn: string;
  pendingTools: ManagedEvent[];
  locate: (sequence: number) => void;
}) {
  const [snapshot, setSnapshot] = useState<ManagedBackgroundActivity>();
  const [stale, setStale] = useState(false);
  const [stopIssue, setStopIssue] = useState('');
  const [stopping, setStopping] = useState<string>();
  const [refresh, setRefresh] = useState(0);
  const affectedStop = useRef<string | undefined>(undefined);
  useEffect(() => {
    if (!observeBackground) {
      setSnapshot(undefined);
      setStale(false);
      setStopIssue('');
      return;
    }
    let disposed = false;
    let timer: number;
    let reading = false;
    async function read() {
      if (disposed || reading || document.hidden || affectedStop.current) return;
      reading = true;
      let delay = 12000;
      try {
        const next = await managedSessions.backgroundActivity(sessionId);
        if (disposed || affectedStop.current) return;
        setSnapshot(next);
        setStale(false);
        if (!next.process_ids.length) setStopIssue('');
        delay = next.process_ids.length ? 4000 : 12000;
      } catch {
        if (disposed || affectedStop.current) return;
        setStale(true);
        delay = 30000;
      } finally {
        reading = false;
        if (!disposed && !affectedStop.current && !document.hidden) timer = window.setTimeout(read, delay);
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
  }, [observeBackground, refresh, sessionId]);

  async function stop(processId: string) {
    if (!snapshot || stale || affectedStop.current) return;
    affectedStop.current = processId;
    setStopping(processId);
    setStopIssue('');
    try {
      const result = await managedSessions.stopBackgroundActivity(sessionId, processId, snapshot);
      if (result.active) setStopIssue('终端仍在运行');
      else setSnapshot({ ...snapshot, process_ids: snapshot.process_ids.filter(id => id !== processId) });
    } catch {
      setStale(true);
      setStopIssue('停止结果待核对');
    } finally {
      affectedStop.current = undefined;
      setStopping(undefined);
      setRefresh(version => version + 1);
    }
  }

  const terminals = observeBackground ? snapshot?.process_ids ?? [] : [];
  const latest = pendingTools[pendingTools.length - 1];
  if (!terminals.length && !latest && !stopIssue) return null;
  return <details className="conversation-composer-activity">
    <summary>
      <Clock size={13} aria-hidden="true" />
      <span>{terminals.length ? `后台终端 · ${terminals.length}` : latest?.event.payload.label || '工具活动'}</span>
      <small>{terminals.length ? stale ? '状态待核对' : '进行中'
        : latest?.event.turn_id === activeTurn ? '进行中' : '结果待核对'}</small>
    </summary>
    <ul>
      {terminals.map(processId => <li key={processId}>
        <span>终端 {processId}</span>
        <button type="button" className="btn btn-icon" disabled={stale || Boolean(stopping)}
          onClick={() => void stop(processId)} aria-label={`停止后台终端 ${processId}`} title="停止后台终端">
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
