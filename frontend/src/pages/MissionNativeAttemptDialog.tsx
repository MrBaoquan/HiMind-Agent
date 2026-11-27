import { useEffect, useRef, useState } from 'react';
import { BusyIndicator } from '../components/BusyIndicator';
import { agentApi, type MissionEvent, type MissionView } from '../services/agentApi';
import { formatError } from '../types';
import { CollaborationDialog } from './CollaborationDialog';
import { clearNativeDisposition, nativeDispositionReceipt, pendingNativeDisposition, retainNativeDisposition, reviewedNativeAttempt, type NativeDispositionRequest, type NativeExecutorEvent, type NativeExecutorEvents } from '../services/missionNativeAttempt';
import './MissionNativeAttemptDialog.css';

const risks = ['执行回执仍为未知。', '原生命令是否停止尚未证实。', '不自动重试或重发原尝试。', '保留原运行、日志和工作区占用。'];
const eventLabels: Record<string, string> = { 'thread.started': '原生会话已建立', 'session.started': '原生会话已建立', 'turn.started': '原生轮次已开始', 'prompt.dispatch_started': '原生请求开始派发', 'prompt.failed': '观察到请求失败', 'item.started': '操作已开始', 'item.updated': '操作记录更新', 'item.completed': '操作已结束', 'turn.completed': '观察到轮次结束', 'turn.failed': '观察到轮次失败', error: '执行器错误', other: '其他原生事件' };
const itemLabels: Record<string, string> = { command_execution: '命令', file_change: '文件变更', agent_message: '回答', reasoning: '分析', mcp_tool_call: '工具调用', web_search: '网络搜索', todo_list: '任务清单', error: '错误', other: '其他操作' };

export function MissionNativeAttemptDialog({ mission, onClose, onUpdated }: {
  mission: MissionView; onClose: () => void; onUpdated: () => void;
}) {
  const [read, setRead] = useState<NativeExecutorEvents | null>(null);
  const [events, setEvents] = useState<NativeExecutorEvent[]>([]);
  const [receipt, setReceipt] = useState<MissionEvent | null>(null);
  const [kind, setKind] = useState<'abandon' | 'takeover'>('abandon');
  const submitting = useRef(false);
  const [pending, setPending] = useState<NativeDispositionRequest | null>(null);
  const [checks, setChecks] = useState<boolean[]>(risks.map(() => false));
  const [reason, setReason] = useState('');
  const [busy, setBusy] = useState('');
  const [error, setError] = useState('');
  const [storageError, setStorageError] = useState(false);
  const revision = useRef(0);

  async function reconcile() {
    const result = await agentApi.getMissionAttemptDisposition(mission.mission_id);
    if (!result) return false;
    const retained = pendingNativeDisposition(mission.mission_id);
    const decision = nativeDispositionReceipt(result, mission.mission_id, retained ?? undefined);
    if (!decision) throw new Error('收据归属不符，请保留请求并核对任务活动。');
    setReceipt(decision);
    if (retained) { clearNativeDisposition(mission.mission_id); setPending(null); }
    onUpdated();
    return true;
  }

  async function load() {
    const current = ++revision.current;
    setBusy('read'); setError(''); setStorageError(false); setRead(null); setEvents([]); setChecks(risks.map(() => false));
    try {
      try { const retained = pendingNativeDisposition(mission.mission_id); setPending(retained); if (retained) { setReason(retained.reason); setKind(retained.schema_version === 'mission.attempt.takeover.v2' ? 'takeover' : 'abandon'); } }
      catch (cause) { setStorageError(true); throw cause; }
      if (await reconcile()) return;
      // Reading an original ACP journal does not grant disposition authority.
      // The shared passive reader validates its exact provider/run binding;
      // reviewedNativeAttempt retains the separate supported-write gate.
      const tasks = mission.workspace.execution_mode === 'native_tools'
        ? mission.tasks.filter(task => task.status === 'running' && task.attempt_run_id) : [];
      if (tasks.length !== 1) throw new Error('未找到唯一的原生实现尝试，请先核对任务运行记录。');
      const result = await agentApi.readMissionExecutorEvents({ mission_id: mission.mission_id, run_id: tasks[0].attempt_run_id, after_sequence: 0, limit: 500 });
      if (current !== revision.current) return;
      if (result.mission_id !== mission.mission_id || result.run_id !== tasks[0].attempt_run_id || result.observation_only !== true) throw new Error('原生事件归属不符，请重新核对。');
      setRead(result); setEvents(result.page.events);
    } catch (cause) { if (current === revision.current) setError(formatError(cause, '原生记录读取失败')); }
    finally { if (current === revision.current) setBusy(''); }
  }
  useEffect(() => { void load(); return () => { ++revision.current; }; }, [mission.mission_id, mission.plan_sha256]);

  async function loadMore() {
    if (!read || busy) return;
    setBusy('read'); setError('');
    try {
      const next = await agentApi.readMissionExecutorEvents({ mission_id: mission.mission_id, run_id: read.run_id, after_sequence: read.page.next_sequence, limit: 500 });
      if (next.executor_identity !== read.executor_identity || next.mission_id !== read.mission_id || next.run_id !== read.run_id
          || next.page.last_sequence !== read.page.last_sequence || next.page.after_sequence !== read.page.next_sequence
          || next.page.evidence?.native_thread_id !== read.page.evidence?.native_thread_id) {
        setRead(null); setEvents([]); setChecks(risks.map(() => false));
        throw new Error('原生日志已更新，请重新读取并审阅。');
      }
      setRead(next); setEvents(previous => [...previous, ...next.page.events]);
    } catch (cause) { setError(formatError(cause, '后续事件读取失败')); }
    finally { setBusy(''); }
  }

  const reviewed = reviewedNativeAttempt(mission, read);
  const fullyRead = Boolean(read && !read.page.has_more && events.length === read.page.last_sequence);
  const canSubmit = Boolean(reviewed && fullyRead && checks.every(Boolean) && reason.trim()
    && new TextEncoder().encode(reason.trim()).length <= 2000 && !busy && !pending && !receipt && !storageError);

  async function submit() {
    if (!canSubmit || !reviewed || submitting.current) return;
    submitting.current = true;
    const request: NativeDispositionRequest = { ...reviewed, schema_version: kind === 'takeover' ? 'mission.attempt.takeover.v2' : 'mission.attempt.abandon.v1',
      request_id: 'agent-ui-' + kind + '-' + crypto.randomUUID(), reason: reason.trim(),
      acknowledge_delivery_unknown: true, acknowledge_native_stop_unproven: true,
      acknowledge_no_automatic_retry: true, acknowledge_workspace_claim_retained: true };
    setBusy('submit'); setError('');
    try {
      // A failed local save prevents dispatch. Only one request is ever in flight.
      try { retainNativeDisposition(request); }
      catch { setStorageError(true); setError('无法保存原请求，未提交审批。请恢复本机存储后重新读取。'); return; }
      setPending(request);
      const result = request.schema_version === 'mission.attempt.takeover.v2'
        ? await agentApi.takeoverMissionAttempt(request) : await agentApi.abandonMissionAttempt(request);
      if (result.status === 'not_recorded' && result.disposition === null) {
        clearNativeDisposition(mission.mission_id); setPending(null); setChecks(risks.map(() => false));
        setError(result.error || '未记录处置决定，原任务保持。'); return;
      }
      const decision = nativeDispositionReceipt(result.disposition, mission.mission_id, request);
      if (result.status !== 'recorded' || !decision) throw new Error('未取得有效处置收据');
      setReceipt(decision); clearNativeDisposition(mission.mission_id); onUpdated();
    } catch (cause) {
      setError('未确认处置结果，已保留原请求。请核对原请求，不要重复提交。' + formatError(cause, ''));
    } finally { submitting.current = false; setBusy(''); }
  }

  return <CollaborationDialog titleId="native-attempt-title" onClose={() => { if (!busy) onClose(); }}>
    <section className="collaboration-create-dialog native-attempt-dialog">
      <header><div><h2 id="native-attempt-title">审阅未知执行</h2><p>原生记录只供核对，不证明命令仍在运行或已经停止。</p></div><button type="button" className="btn" disabled={Boolean(busy)} onClick={onClose}>关闭</button></header>
      {busy ? <p role="status"><BusyIndicator size={16}/>{busy === 'submit' ? '等待正式审批及处置回执' : '正在读取原生记录'}</p> : null}
      {receipt ? <section className="native-attempt-receipt" role="status"><h3>{receipt.event_type === 'mission_attempt_takeover_recorded' ? '已登记人工接管' : '已放弃后续编排'}</h3>{receipt.event_type === 'mission_attempt_takeover_recorded' ? <p>后续编排已暂停，等待人工核对。</p> : null}<p>执行回执仍未知；原生停止与业务完成未证实，工作区占用保留。</p><p>收据：<code>{receipt.event_id}</code></p><time dateTime={receipt.occurred_at}>{new Date(receipt.occurred_at).toLocaleString()}</time></section> : <>
        {read ? <>
          <dl className="native-attempt-facts"><div><dt>原运行</dt><dd>{read.run_id}</dd></div><div><dt>原生会话</dt><dd>{read.page.evidence?.native_thread_id || '未观察到'}</dd></div><div><dt>计划版本</dt><dd>r{mission.plan_revision} · {mission.plan_sha256}</dd></div><div><dt>精确尝试</dt><dd>{read.executor_identity}</dd></div><div><dt>日志游标</dt><dd>{read.page.evidence?.observed_through_sequence ?? '未提供'}</dd></div><div><dt>未观察到结束的命令</dt><dd>{read.page.evidence?.unfinished_command_count ?? '未知'} 项</dd></div></dl>
          {!events.length ? <p role="note">尚无原生事件，当前不能提交处置。</p> : <details><summary>原生事件 · 已读取 {events.length}/{read.page.last_sequence} 条</summary><ol className="native-attempt-events">{events.map(event => <li key={event.sequence}><span>{event.sequence} · {eventLabels[event.observation.event_kind] || '原生事件'}{event.observation.item_kind ? ' · ' + (itemLabels[event.observation.item_kind] || '操作') : ''}</span>{event.observation.exit_code !== null ? <small>退出码 {event.observation.exit_code}</small> : null}<time dateTime={event.observed_at}>{new Date(event.observed_at).toLocaleString()}</time></li>)}</ol></details>}
          {read.page.has_more ? <button type="button" className="btn" disabled={Boolean(busy)} onClick={() => void loadMore()}>读取后续事件</button> : null}
          {!reviewed ? <p role="note">当前记录不满足精确处置条件；原任务保持。</p> : null}
        </> : null}
        {pending ? <section role="note"><p>原处置请求待核对，禁止重复提交。</p><code className="native-attempt-request">{pending.request_id}</code><button type="button" className="btn" disabled={Boolean(busy)} onClick={() => { setBusy('read'); setError(''); void reconcile().then(found => { if (!found) setError('尚未取得原请求的处置收据，请核对「待处理」及活动记录。'); }).catch(cause => setError(formatError(cause, '回执核对失败'))).finally(() => setBusy('')); }}>核对原请求</button></section> : reviewed ? <section className="native-attempt-confirm"><h3>人工处置未知执行</h3><fieldset className="native-attempt-kind" disabled={Boolean(busy)}><legend>处置方式</legend><label><input type="radio" name="native-disposition" checked={kind === 'abandon'} onChange={() => { setKind('abandon'); setChecks(risks.map(() => false)); }}/><span>放弃后续编排</span></label><label><input type="radio" name="native-disposition" checked={kind === 'takeover'} onChange={() => { setKind('takeover'); setChecks(risks.map(() => false)); }}/><span>人工接管</span></label></fieldset><p>{kind === 'takeover' ? '暂停后续编排，等待人工核对；原尝试不重发，原记录和占用保留。' : '原尝试不重发，原记录和占用保留。'}提交后需正式审批。</p>{risks.map((risk, index) => <label key={risk}><input type="checkbox" checked={checks[index]} disabled={Boolean(busy)} onChange={event => setChecks(previous => previous.map((value, at) => at === index ? event.target.checked : value))}/><span>{risk}</span></label>)}<div className="collaboration-create-fields"><label>{kind === 'takeover' ? '接管原因' : '放弃原因'}<textarea value={reason} disabled={Boolean(busy)} onChange={event => setReason(event.target.value)} maxLength={2000}/></label></div><button type="button" className="btn" disabled={!canSubmit} onClick={() => void submit()}>{kind === 'takeover' ? '提交正式接管审批' : '提交正式放弃审批'}</button>{!fullyRead ? <small>请先读取全部原生事件。</small> : null}</section> : null}
      </>}
      {error ? <p className="error" role="alert">{error}</p> : null}
      {!receipt && !pending ? <footer><button type="button" className="btn" disabled={Boolean(busy)} onClick={() => void load()}>重新读取记录</button></footer> : null}
    </section>
  </CollaborationDialog>;
}
