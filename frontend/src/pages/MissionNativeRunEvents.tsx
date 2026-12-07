import { useState } from 'react';
import { agentApi } from '../services/agentApi';
import { nativeObservationLabel, type NativeExecutorEvent, type NativeExecutorEvents } from '../services/missionNativeAttempt';

const PAGE_SIZE = 80;

export function MissionNativeRunEvents({ missionId, runId, stepId }: {
  missionId: string; runId: string; stepId: string;
}) {
  const [record, setRecord] = useState<NativeExecutorEvents>();
  const [events, setEvents] = useState<NativeExecutorEvent[]>([]);
  const [loading, setLoading] = useState(false);
  const [error, setError] = useState('');

  async function load(after: number) {
    if (loading) return;
    setLoading(true);
    setError('');
    try {
      const next = await agentApi.readMissionExecutorEvents({ mission_id: missionId, run_id: runId, after_sequence: after, limit: PAGE_SIZE });
      const prefix = runId + ':' + stepId + ':';
      const attempt = next.executor_identity.startsWith(prefix) ? next.executor_identity.slice(prefix.length) : '';
      const page = next.page;
      if (next.schema_version !== 'mission_executor_events.v1' || next.observation_only !== true
          || next.mission_id !== missionId || next.run_id !== runId || !/^[1-9][0-9]*$/.test(attempt)) {
        throw new Error('原生记录归属不匹配。');
      }
      if (after > 0 && record && (next.executor_identity !== record.executor_identity ||
          page.evidence?.native_thread_id !== record.page.evidence?.native_thread_id || page.last_sequence < record.page.last_sequence)) {
        throw new Error('原生尝试或日志已变化，请从头读取。');
      }
      if (page.after_sequence !== after || page.next_sequence !== after + page.events.length ||
          page.next_sequence > page.last_sequence || page.has_more !== (page.next_sequence < page.last_sequence) ||
          page.events.some((event, index) => event.sequence !== after + index + 1)) {
        throw new Error('原生记录分页有缺口，请从头读取。');
      }
      setRecord(next);
      setEvents(previous => after ? [...previous, ...page.events] : page.events);
    } catch (cause) {
      setError(cause instanceof Error && cause.message.startsWith('原生') ? cause.message : '原生记录未上报或暂不可读取。');
    } finally {
      setLoading(false);
    }
  }

  return <section className="mission-native-run-events" aria-label="原生事件">
    {record ? <p className="muted"><code>{stepId}</code> · 尝试 {record.executor_identity.slice(record.executor_identity.lastIndexOf(':') + 1)}
      {record.page.has_more ? ' · 还有更晚的观察记录' : ''}</p> : null}
    {!record || error ? <button type="button" className="btn btn-quiet" disabled={loading} onClick={() => void load(0)}>
      {loading ? '正在读取' : error ? '重新读取原生事件' : '读取原生事件'}
    </button> : null}
    {error ? <p role="status">{error}</p> : null}
    {record && !events.length && !error ? <p className="muted">暂无原生事件。</p> : null}
    {events.length ? <ol>{events.map(event => {
      const { observation } = event;
      return <li key={event.sequence}>
        <time dateTime={event.observed_at}>{Number.isFinite(Date.parse(event.observed_at)) ? new Date(event.observed_at).toLocaleString() : '未上报'}</time>
        <span>{nativeObservationLabel(observation)}</span>
        {observation.exit_code != null ? <small>退出码 {observation.exit_code}</small> : null}
        {observation.native_item_id ? <details><summary>记录 ID</summary><code>{observation.native_item_id}</code></details> : null}
      </li>;
    })}</ol> : null}
    {record && !error ? <button type="button" className="btn btn-quiet" disabled={loading}
      onClick={() => void load(record.page.next_sequence)}>{loading ? '正在读取' : record.page.has_more ? '读取下一页原生事件' : '检查后续原生事件'}</button> : null}
  </section>;
}
