import { useEffect, useId, useRef, useState } from 'react';
import { BusyIndicator } from '../components/BusyIndicator';
import type { MissionScheduleHistory, Schedule } from '../services/agentApi';
import type { ScheduleAuthorization, ScheduleAuthorizationActions, ScheduleAuthorizationRequest } from '../services/scheduleAuthorization';
import { formatStamp } from '../timeFormat';
import './ScheduleAuthorization.css';

const STATUS: Record<string, string> = { awaiting_approval: '等待本人审批', active: '已批准', revoked: '已撤销', approval_rejected: '未获批准', expired: '已到期', needs_attention: '需要处理' };

type Props = ScheduleAuthorizationActions & {
  visible?: boolean;
  schedule: Schedule;
  onLoadHistory: (id: string, before?: number | null) => Promise<MissionScheduleHistory>;
  onChanged: () => void;
};

export function ScheduleAuthorizationPanel({ visible = true, schedule, onLoadHistory, onLoadScheduleAuthorization, onRequestScheduleAuthorization, onEnableScheduleAuthorization, onRevokeScheduleAuthorization, onOpenApprovals, onChanged }: Props) {
  const readOnly = schedule.input.permission_mode === 'read_only';
  const title = readOnly ? '自动只读检查' : '自动代码候选';
  const [authorization, setAuthorization] = useState<ScheduleAuthorization | null>(null);
  const [history, setHistory] = useState<MissionScheduleHistory | null>(null);
  const [historyError, setHistoryError] = useState('');
  const [historyBusy, setHistoryBusy] = useState(false);
  const [historyRetry, setHistoryRetry] = useState(0);
  const historyRequest = useRef(0);
  const historyFocus = useRef<HTMLButtonElement | null>(null);
  const historyRetryButton = useRef<HTMLButtonElement>(null);
  const templateSelect = useRef<HTMLSelectElement>(null);
  const [expanded, setExpanded] = useState(false);
  const [busy, setBusy] = useState('');
  const [actionError, setActionError] = useState('');
  const [formError, setFormError] = useState('');
  const [authorizationReadError, setAuthorizationReadError] = useState(false);
  const [loading, setLoading] = useState(true);
  const [reload, setReload] = useState(0);
  const [templateId, setTemplateId] = useState('');
  const templateLabelId = useId();
  const templateHelpId = useId();
  const formErrorId = useId();
  const [readPaths, setReadPaths] = useState('.');
  const [writePaths, setWritePaths] = useState('');
  const [rounds, setRounds] = useState(8);
  const [minutes, setMinutes] = useState(30);
  const [tasks, setTasks] = useState(4);
  const [tokens, setTokens] = useState('100000');
  const [uses, setUses] = useState(3);
  const [days, setDays] = useState(7);
  const pendingRequest = useRef<{ signature: string; input: ScheduleAuthorizationRequest } | null>(null);
  useEffect(() => {
    if (!visible) return;
    let active = true;
    async function refresh() {
      if (!onLoadScheduleAuthorization) { if (active) setLoading(false); return; }
      try {
        const next = await onLoadScheduleAuthorization(schedule.id);
        if (active) { setAuthorization(next); setLoading(false); setAuthorizationReadError(false); }
      } catch { if (active) { setAuthorizationReadError(true); setLoading(false); } }
    }
    void refresh();
    const timer = window.setInterval(() => { if (document.visibilityState !== 'hidden') void refresh(); }, 5000);
    return () => { active = false; window.clearInterval(timer); };
  }, [visible,schedule.id, onLoadScheduleAuthorization, reload]);
  useEffect(() => {
    if (!expanded) return;
    const request = ++historyRequest.current;
    setHistory(null); setTemplateId(''); setHistoryError(''); setHistoryBusy(true);
    void onLoadHistory(schedule.id).then(next => {
      if (historyRequest.current === request) setHistory(next);
    }, () => {
      if (historyRequest.current === request) setHistoryError('无法读取任务模板，请重试。');
    }).finally(() => {
      if (historyRequest.current === request) setHistoryBusy(false);
    });
    return () => { historyRequest.current++; };
  }, [schedule.id, expanded, onLoadHistory, historyRetry]);

  useEffect(() => {
    if (historyBusy || !historyFocus.current) return;
    const origin = historyFocus.current;
    historyFocus.current = null;
    const active = document.activeElement;
    if (!expanded || (active !== origin && active !== document.body)) return;
    (historyError ? historyRetryButton.current : templateSelect.current)?.focus({ preventScroll: true });
  }, [expanded, historyBusy, historyError]);

  function rememberHistoryFocus(button: HTMLButtonElement) {
    historyFocus.current = document.activeElement === button ? button : null;
  }

  async function loadOlderTemplates() {
    if (historyBusy || history?.next_before == null) return;
    const request = ++historyRequest.current;
    setHistoryBusy(true); setHistoryError('');
    try {
      const next = await onLoadHistory(schedule.id, history.next_before);
      if (historyRequest.current === request) setHistory(current => {
        const loaded = new Map((current?.occurrences || []).map(item => [item.id, item]));
        for (const item of next.occurrences) if (!loaded.has(item.id)) loaded.set(item.id, item);
        return { ...next, occurrences: [...loaded.values()] };
      });
    } catch {
      if (historyRequest.current === request) setHistoryError('无法读取更早的任务模板，请重试。');
    } finally {
      if (historyRequest.current === request) setHistoryBusy(false);
    }
  }

  async function submit(event: React.FormEvent) {
    event.preventDefault();
    if (!onRequestScheduleAuthorization) return;
    const reads = readPaths.split('\n').map(value => value.trim()).filter(Boolean);
    const writes = readOnly ? [] : writePaths.split('\n').map(value => value.trim()).filter(Boolean);
    if (!templateId || !reads.length || (!readOnly && !writes.length)) {
      setFormError(readOnly ? '请选择已确认的只读任务模板，并填写读取范围。' : '请选择已确认团队和计划的任务，并填写读取与候选改动范围。');
      return;
    }
    setBusy('request'); setFormError('');
    try {
      const signature = JSON.stringify({ schedule: schedule.id, templateId, reads, writes, tasks, rounds, minutes, tokens, days, uses });
      const input: ScheduleAuthorizationRequest = pendingRequest.current?.signature === signature ? pendingRequest.current.input : { contract_version: 'scheduled_candidate_policy.v2', schedule_id: schedule.id, template_mission_id: templateId, read_paths: reads, write_paths: writes, max_tasks: tasks,
        budget: { max_rounds: rounds, max_minutes: minutes, max_repair_attempts: 0, max_total_tokens: tokens.trim() ? Number(tokens) : null },
        expires_at: Math.floor(Date.now() / 1000) + days * 86400, max_occurrences: uses };
      pendingRequest.current = { signature, input };
      const result = await onRequestScheduleAuthorization(input);
      setAuthorization(result); setExpanded(false);
    } catch (failure) { setFormError(String(failure instanceof Error ? failure.message : failure)); }
    finally { setBusy(''); }
  }

  async function change(action: 'enable' | 'revoke') {
    if (!authorization) return;
    if (action === 'enable' && authorization.policy.schema_version !== 'scheduled_candidate_policy.v2') return;
    setBusy(action); setActionError('');
    try {
      if (action === 'enable' && onEnableScheduleAuthorization) setAuthorization(await onEnableScheduleAuthorization(authorization.reference.id));
      if (action === 'revoke' && onRevokeScheduleAuthorization) { await onRevokeScheduleAuthorization(authorization.reference.id); setAuthorization({ ...authorization, status: 'revoked' }); }
      onChanged();
    } catch (failure) { setActionError(String(failure instanceof Error ? failure.message : failure)); }
    finally { setBusy(''); }
  }

  const nativeContract = authorization?.policy.schema_version === 'scheduled_candidate_policy.v2';
  const enabled = nativeContract && schedule.input.approval_policy === 'preauthorized' && authorization?.status === 'active';
  const templates = [...new Map((history?.occurrences || [])
    .filter(item => item.mission_id && !item.mission_unavailable)
    .map(item => [item.mission_id, item])).values()];
  return <section className="workflow-section schedule-authorization" aria-label={title}>
    <div className="schedule-authorization-head"><div><strong>{title}</strong><p>{readOnly ? '到点执行已授权的只读检查，经独立复核后发布结果。' : '在授权范围内自动确认并执行计划，独立复核后发布候选结果。'}</p></div>
      {authorization ? <span className="schedule-authorization-status">{nativeContract ? enabled ? '已启用' : STATUS[authorization.status] : '旧合同 · 需重新审批'}</span> : null}
    </div>
    {authorizationReadError ? <div role="alert" className="workflow-inline-error">无法读取预授权合同。 <button className="btn" type="button" onClick={() => setReload(value => value + 1)}>重试读取合同</button></div> : null}
    {actionError ? <div role="alert" className="workflow-inline-error">{actionError}</div> : null}
    {loading ? <p role="status"><BusyIndicator size={14} />正在读取预授权合同</p> : !onRequestScheduleAuthorization ? <p>预授权入口暂未就绪。</p> : null}
    {authorization ? <>
      <div className="schedule-authorization-facts"><div><span>运行次数</span><strong>{authorization.used_occurrences} / {authorization.policy.max_occurrences}</strong></div><div><span>有效期至</span><strong>{formatStamp(authorization.policy.expires_at)}</strong></div><div><span>{readOnly ? '读取范围' : '候选改动范围'}</span><strong>{(readOnly ? authorization.policy.read_paths : authorization.policy.write_paths).join('、')}</strong></div></div>
      <details><summary>查看已提交合同</summary><dl><dt>固定团队与模型</dt>{authorization.policy.roles.map(role => <dd key={role.role_id}>{role.label || role.role_id} · {role.model} · {role.expert?.expert_version || '通用协作专家'}</dd>)}<dt>执行限额</dt><dd>{authorization.policy.budget.max_rounds} 轮 · {authorization.policy.budget.max_minutes} 分钟 · 最多 {authorization.policy.max_tasks} 项任务</dd><dt>原工作区</dt><dd>{authorization.policy.source_root}</dd></dl><pre>{JSON.stringify(authorization.policy, null, 2)}</pre></details>
      {nativeContract && authorization.status === 'awaiting_approval' ? <p role="status">合同已提交，请由本人在全局审批中心决定。{onOpenApprovals ? <button className="btn" type="button" onClick={onOpenApprovals}>打开审批中心</button> : null}</p> : null}
      <div className="schedule-authorization-actions">
        {nativeContract && authorization.status === 'active' && !enabled ? <button className="btn btn-primary" type="button" disabled={Boolean(busy)} onClick={() => void change('enable')}>启用此预授权</button> : null}
        {['active', 'awaiting_approval'].includes(authorization.status) ? <button className="btn" type="button" disabled={Boolean(busy)} onClick={() => void change('revoke')}>撤销预授权</button> : null}
      </div>
    </> : !loading ? <p>{readOnly ? '先确认一次只读任务，再复用其团队、模型和方法。' : '先确认一次原生开发任务，再复用其团队、模型和方法。'}</p> : null}
    {onRequestScheduleAuthorization ? <button className="btn" type="button" disabled={Boolean(busy)} aria-expanded={expanded} onClick={() => { historyFocus.current = null; setFormError(''); setExpanded(value => !value); }}>{expanded ? '收起设置' : authorization ? '新建预授权合同' : `设置${title}`}</button> : null}
    {expanded ? <form onSubmit={event => void submit(event)} className="schedule-authorization-form">
      <label className="schedule-authorization-wide">
        <span id={templateLabelId}>任务模板</span>
        <select ref={templateSelect} aria-labelledby={templateLabelId} aria-describedby={formError ? `${templateHelpId} ${formErrorId}` : templateHelpId} value={templateId} onChange={event => { setTemplateId(event.target.value); setFormError(''); }} disabled={historyBusy || Boolean(busy)} required>
          <option value="">选择本计划中的任务</option>
          {templates.map(item => <option key={item.mission_id} value={item.mission_id}>{item.mission_id} · {formatStamp(item.recorded_at)}</option>)}
        </select>
        <small id={templateHelpId}>{readOnly ? '请选择已确认团队和计划的原生只读任务。' : '请选择已确认团队和计划的原生开发任务，提交时会再次核对。'}</small>
      </label>
      {historyBusy ? <p role="status" className="schedule-authorization-wide"><BusyIndicator size={14} />正在读取任务模板</p> : null}
      {historyError ? <div role="alert" className="workflow-inline-error schedule-authorization-wide">{historyError} <button ref={historyRetryButton} className="btn" type="button" disabled={historyBusy || Boolean(busy)} onClick={event => { rememberHistoryFocus(event.currentTarget); if (history) void loadOlderTemplates(); else setHistoryRetry(value => value + 1); }}>重试读取模板</button></div> : null}
      {history && !templates.length ? <p className="schedule-authorization-wide">已加载记录无可用模板。请创建任务并确认团队和计划。</p> : null}
      {history?.next_before != null ? <div className="schedule-authorization-actions schedule-authorization-wide"><button className="btn" type="button" disabled={historyBusy || Boolean(busy)} onClick={event => { rememberHistoryFocus(event.currentTarget); void loadOlderTemplates(); }}>查看更早的任务</button></div> : null}
      <label><span>读取范围（每行一项）</span><textarea value={readPaths} onChange={event => setReadPaths(event.target.value)} rows={3} required /></label>
      {readOnly ? null : <label><span>候选改动范围（每行一项）</span><textarea value={writePaths} onChange={event => setWritePaths(event.target.value)} placeholder="例如 frontend/src" rows={3} required /></label>}
      <label><span>每次最多任务数</span><input type="number" min={1} max={16} value={tasks} onChange={event => setTasks(Number(event.target.value))} required /></label>
      <label><span>每次最多执行轮数</span><input type="number" min={1} max={64} value={rounds} onChange={event => setRounds(Number(event.target.value))} required /></label>
      <label><span>每次总时限（分钟）</span><input type="number" min={1} max={240} value={minutes} onChange={event => setMinutes(Number(event.target.value))} required /></label>
      <label><span>执行 token 停止阈值（可选）</span><input type="number" min={1} value={tokens} onChange={event => setTokens(event.target.value)} /></label>
      <label><span>最多触发次数</span><input type="number" min={1} max={1000} value={uses} onChange={event => setUses(Number(event.target.value))} required /></label>
      <label><span>有效天数</span><input type="number" min={1} max={366} value={days} onChange={event => setDays(Number(event.target.value))} required /></label>
      <div className="schedule-authorization-wide schedule-authorization-contract">
        {readOnly ? <p>在独立副本执行只读检查，复核通过后发布结果。</p> : <><p>结果保存到候选目录，HiMind 不会自动应用到源工作区。</p>
        <p>执行已确认的功能检查，再由独立执行器只读复核。</p>
        <p>读写范围是执行约定。完全访问可读写候选目录之外的文件。</p></>}
        <p>token 累计计量，单次请求可能超限。</p>
        <p>总时限包含冻结、规划、执行和复核。</p>
        <p>规划最多两次，每次四分钟。失败后等待人工处理。</p>
      </div>
      {formError ? <div id={formErrorId} role="alert" className="workflow-inline-error schedule-authorization-wide">{formError}</div> : null}
      <div className="schedule-authorization-actions schedule-authorization-wide"><button className="btn btn-primary" type="submit" disabled={Boolean(busy) || historyBusy || !templateId}>{busy === 'request' ? <BusyIndicator size={14} /> : null}提交预授权审批</button></div>
    </form> : null}
  </section>;
}
