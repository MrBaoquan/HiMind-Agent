import { useCallback, useEffect, useRef, useState, useLayoutEffect, useId, useMemo, lazy, Suspense } from 'react';
import { Copy, Activity, ArrowLeft, CheckCircle2, ClipboardList, Clock3, Download, Ellipsis, GitBranch, MessageCircle, PackageCheck, Plus, ShieldCheck, X } from 'lucide-react';
import { BusyIndicator } from '../components/BusyIndicator';
import { EmptyState } from '../components/Common';
import { agentApi, type AgentActivityItem, type MissionAssignmentInput, type MissionAssignmentOptions, type WorkflowCenterItem, type MissionBudgetIncrease, type MissionEvent, type MissionExecutionOption, type MissionMessageInput, type MissionPlanChangeProposal, type MissionRoleAssignment, type MissionSnapshot, type MissionTaskSpec, type MissionView } from '../services/agentApi';
import { formatError } from '../types';
import { useNowTick } from '../timeFormat';
import { ENDED_STATUSES, executionTodoId, missionTodo, clientLabel, activityStatusLabel } from './taskCenterModel';
import { taskStatusLabel } from './taskView';
import { MissionEvidence, MissionTaskEvidence } from './MissionEvidence';
import { MissionWorkspaceOutputs } from './MissionWorkspaceOutputs';
import { MissionScheduledDeliveryEvidence } from './MissionScheduledDeliveryEvidence';
import { MissionBudgetSummary } from './MissionBudgetSummary';
import { MissionExecutionOverview, missionWaitingReason, executionEventLabel as eventLabel } from './MissionExecutionOverview';
import { readMissionSnapshot } from './missionSnapshot';
import { missionWorkspaceReview } from './missionPlanReview';
import { pendingBudgetRequest, retainBudgetRequest, clearBudgetRequest } from './missionBudgetRequest';
import { pendingContinuationRequest, retainContinuationRequest, clearContinuationRequest, type MissionContinuationRequest } from './missionContinuationRequest';
import { RuntimeWorkspaceDialog } from './RuntimeWorkspaceDialog';
import { MissionNativeAttemptDialog } from './MissionNativeAttemptDialog';
import { nativeAbandonReceipt, nativeTakeoverReceipt } from '../services/missionNativeAttempt';
import { MissionDraftEditor } from './MissionDraftEditor';
import { canEditMissionDraft, coordinationKind, missionPendingPlanChange, missionOrigin, oneLine, readLocal, requestsReadOnly, writeLocal } from './missionConversation';
import type { NavigationTarget } from '../types';
import { CollaborationDialog } from './CollaborationDialog';
import { assignmentProblem, bindExpert, canChooseExecutor, changeExecutor, changeRuntimeInstance, changeService, executionCatalog, expertKey, hasMissingTaskAssignment, initialAssignmentRoles, initialTaskRoles, recommendedAssignment, recommendedRole, serviceOptions, taskExecutionForRole } from './missionAssignment';
import {
  canRetryWaitingVerification,
  legacyBudgetExtensionAction,
  legacyVerificationOverrideForTask,
  missionNextAction,
  missionDeliveryUncertain,
  missionManualTakeoverRequired,
  missionRunningTasks,

  missionRunningVerifications,
  missionTaskExecutionLabel,
  missionDeliveryLeaves,
  missionWait,
  missionResponsibility,
  missionResumeAction,
  missionActionActor,
  missionRuntimeBlocked,
  missionProgress,
  missionFlow,
  missionFailureSummary,
  missionStatusLabel,
  missionStage,
  missionVerificationExplanation,
  taskFailureReason,
  MISSION_STAGE_LABELS,

  taskTitle,
} from './missionView';

import { MissionExecutionTimeline } from './MissionExecutionTimeline';
import { MissionDeliveryMatrix } from './MissionDeliveryMatrix';
import { MissionWorkbenchOverview } from './MissionWorkbenchOverview';
import { missionTimelineReturn, missionWorkbench, type MissionTaskSelection, type MissionWorkbenchTab } from './missionWorkbench';
import './MissionVisualWorkbench.css';

const TaskGraph = lazy(() => import('./MissionTaskGraph').then(mod => ({ default: mod.MissionTaskGraph })));
const WORKBENCH_VIEWS = [
  { id: 'overview', label: '总览', icon: Activity },
  { id: 'collaboration', label: '协调对话', icon: MessageCircle },
  { id: 'graph', label: '任务图', icon: GitBranch },
  { id: 'timeline', label: '执行时间线', icon: Clock3 },
  { id: 'delivery', label: '交付', icon: PackageCheck },
] as const;

const COLLAB_ACTIVE_STATUSES = new Set(['draft', 'awaiting_assignment', 'planned', 'awaiting_confirmation', 'active', 'waiting']);

function MissionCoordination({ mission, events, busy, message, onMessageChange, scrollPosition, focusChange, fresh, onTask, onSend, onApply, onWithdraw, onEdit, pending, onCheck, onRetry }: {
  mission: MissionView; events: MissionEvent[]; busy: boolean;
  message: string; onMessageChange: (value: string) => void; scrollPosition: { current: number };
  focusChange: { id: string; revision: number } | null;
  fresh: boolean; onTask: (id: string) => void;
  onSend: (input: MissionMessageInput) => Promise<void>;
  onEdit: () => void; pending?: MissionMessageInput;
  onCheck: () => void; onRetry: () => void;
  onWithdraw: (requestId: string) => Promise<void>;
  onApply: (proposal: MissionPlanChangeProposal, readPaths: string[], writePaths: string[]) => Promise<void>;
}) {
  const conversationRef = useRef<HTMLDivElement>(null);
  useLayoutEffect(() => { if (conversationRef.current) conversationRef.current.scrollTop = scrollPosition.current; }, [scrollPosition]);
  useLayoutEffect(() => {
    if (!focusChange) return;
    const card = Array.from(conversationRef.current?.querySelectorAll<HTMLElement>('[data-change-id]') || [])
      .find(item => item.dataset.changeId === focusChange.id);
    card?.scrollIntoView({block:'nearest'});
  }, [focusChange]);
  const messages = events.filter(event => event.event_type === 'mission_message_submitted');
  const ended = ENDED_STATUSES.has(mission.status);
  const [intent, setIntent] = useState<MissionMessageInput['kind']>('message');
  const canSend = ['active','waiting'].includes(mission.status) && !!mission.plan_sha256
    && mission.confirmation?.plan_sha256 === mission.plan_sha256;
  const suggested = coordinationKind(message);
  const clarify = suggested==='clarify' && intent==='message';
  const kind = intent === 'message' ? (suggested==='clarify' ? 'message' : suggested) : intent;
  const normalized = oneLine(message);
  const retryable = pending && pending.expected_plan_revision === mission.plan_revision && pending.expected_plan_sha256 === mission.plan_sha256;
  const disabled = clarify || !canSend || !fresh || busy || !normalized || !!pending;
  const progressByRequest = new Map<string, { status?: string; answer?: string }>();
  for (const event of events.filter(item => item.event_type === 'mission_instruction_status_changed')) {
    const payload = event.payload as { request_id?: string; status?: string; answer?: string };
    if (payload.request_id) progressByRequest.set(payload.request_id, payload);
  }
  const proposals = events.filter(event => event.event_type === 'mission_plan_change_proposed').map(event => {
    const payload = event.payload as { proposal?: MissionPlanChangeProposal; status?: string; read_scope_delta?: string[]; write_scope_delta?: string[] };
    return { proposal: payload.proposal, status: payload.status || 'proposed', reads: payload.read_scope_delta || [], writes: payload.write_scope_delta || [] };
  }).filter((item): item is { proposal: MissionPlanChangeProposal; status: string; reads: string[]; writes: string[] } => Boolean(item.proposal));
  const statusLabel = (status?: string) => ({
    needs_clarification: '请澄清含义', awaiting_checkpoint: '受影响工作收尾后生效', received: '已接收', analyzing: '正在分析', awaiting_authorization: '待确认新增访问范围',
    awaiting_confirmation: '待确认变更', ready_to_apply: '正在提交', applied: '已应用',
    partially_applied: '部分生效', not_applied: '未应用', failed: '失败', answered: '已回答', recorded: '已记录',
  } as Record<string, string>)[status || ''] || status || '已记录';
  return <section className={ended ? 'mission-coordination is-history' : 'mission-coordination'} aria-label="与协调助手沟通">
    <header><div><span className="mission-coordination-icon"><MessageCircle size={17}/></span><div><h3>与协调助手沟通</h3><p>随时询问进展或补充要求，执行与沟通分别跟踪。</p></div></div></header>
    <div className="mission-conversation" ref={conversationRef} onScroll={event => { scrollPosition.current = event.currentTarget.scrollTop; }} aria-live="polite">
    {mission.objective && (ended || !messages.length) ? <div className="mission-coordination-objective"><h3>任务目标</h3><p>{mission.objective}</p></div> : null}
    {messages.length ? messages.map(event => { const payload = event.payload as { request_id?: string; input?: { kind?: string; message?: string }; status?: string; answer?: string }; const progress = progressByRequest.get(payload.request_id || ''); return <article key={event.event_id} className="mission-message-entry">
      <small>{payload.input?.kind === 'question' ? '你 · 询问' : payload.input?.kind === 'instruction' ? '你 · 要求' : '你'} · {statusLabel(progress?.status || payload.status)}</small>
      <p>{payload.input?.message || event.summary}</p><div>{progress?.answer || payload.answer || '等待协调助手处理'}</div>{(progress?.status || payload.status)==='needs_clarification' && payload.input?.message ? <div className="mission-clarification-actions">{(['question','instruction'] as const).map(kind=><button className="btn" disabled={!fresh || busy || !!pending || !canSend} key={kind} onClick={()=>void onSend({request_id:`agent-ui:clarification:${crypto.randomUUID()}`,expected_plan_revision:mission.plan_revision,expected_plan_sha256:mission.plan_sha256,kind,message:payload.input!.message!}).catch(()=>{})}>{kind==='question'?'只是询问':'这是明确执行要求'}</button>)}</div> : null}
      {payload.request_id && ['received','analyzing','awaiting_checkpoint','awaiting_authorization','awaiting_confirmation','ready_to_apply'].includes(progress?.status || payload.status || '') ? <button className="btn" disabled={!fresh || busy} onClick={()=>void onWithdraw(payload.request_id!)}>撤回未生效要求</button> : null}
    </article>;}) : ended || !mission.objective ? <p className="mission-conversation-empty">{ended ? '这项任务没有协调消息。' : '暂无沟通记录'}</p> : null}
    {proposals.map(({ proposal, status: storedStatus, reads, writes }) => {
      const status = progressByRequest.get(proposal.instruction_request_id)?.status || storedStatus;
      const canApply = fresh && proposal.mission_id === mission.mission_id && ['awaiting_authorization', 'awaiting_confirmation'].includes(status)
        && proposal.expected_plan_revision === mission.plan_revision && proposal.expected_plan_sha256 === mission.plan_sha256;
      return <article className="mission-change-review" key={proposal.request_id} data-change-id={proposal.request_id}>
        <header><div><strong>{proposal.summary}</strong><small>计划 r{proposal.expected_plan_revision} · {statusLabel(status)}</small></div></header>
        <p className="mission-plan-comparison">{proposal.expected_plan_sha256 === mission.plan_sha256 && proposal.expected_plan_revision === mission.plan_revision
          ? <>当前 r{mission.plan_revision} → 提案 r{mission.plan_revision + 1}</>
          : <>基于 r{proposal.expected_plan_revision} · 当前 r{mission.plan_revision}</>}</p>
        {proposal.expected_plan_sha256 === mission.plan_sha256 && proposal.expected_plan_revision === mission.plan_revision ? (() => {
          const changed = new Set([...proposal.updates.map(update => update.task_id), ...proposal.cancel_task_ids]);
          const targets = new Map<string, string[]>();
          for (const {spec} of mission.tasks) {
            for (const parent of [...spec.depends_on, spec.repair_of].filter(Boolean)) {
              const downstream = targets.get(parent) ?? [];
              downstream.push(spec.id);
              targets.set(parent, downstream);
            }
          }
          for (const id of changed) for (const downstream of targets.get(id) ?? []) changed.add(downstream);
          const retained = mission.tasks.filter(task => task.status === 'completed' && !changed.has(task.spec.id));
          const affected = mission.tasks.filter(task => changed.has(task.spec.id) && ['running', 'awaiting_verification'].includes(task.status));
          return <dl className="mission-plan-changes">
            <div><dt>新增 / 修改 / 取消</dt><dd>{proposal.added_tasks.length} / {proposal.updates.length} / {proposal.cancel_task_ids.length}</dd></div>
            <div><dt>保留已完成成果</dt><dd>{retained.length ? retained.map(task => task.spec.title).join('、') : '无'}</dd></div>
            <div><dt>受影响的执行</dt><dd>{affected.length ? affected.map(task => task.spec.title).join('、') : '无'}</dd></div>
            <div><dt>预算</dt><dd>当前提案无增额 · 预算由宿主另行审批</dd></div>
          </dl>;
        })() : null}
        {proposal.rationale ? <p>{proposal.rationale}</p> : null}
        {proposal.added_roles.length ? <p>新增专家：{proposal.added_roles.map(role => role.label).join('、')}</p> : null}
        {proposal.added_tasks.length ? <ul>{proposal.added_tasks.map(task => <li key={task.id}>{task.title}{task.depends_on.length ? ` · 等待 ${task.depends_on.map(id => taskTitle(mission, id)).join('、')}` : ' · 可并行'}</li>)}</ul> : null}
        {proposal.updates?.length ? <div className="mission-change-updates"><strong>调整已有工作</strong>{proposal.updates.map(update => {
          const task = mission.tasks.find(item => item.spec.id === update.task_id);
          const role = [...(mission.assignment?.roles || []), ...proposal.added_roles].find(item => item.role_id === update.role_id);
          const dependencyTitle = (id: string) => [...mission.tasks.map(item => item.spec), ...proposal.added_tasks].find(item => item.id === id)?.title || id;
          return <article key={update.task_id}>
            <strong>{task?.spec.title || update.task_id}</strong>{task ? <button type="button" className="btn btn-quiet" onClick={() => onTask(task.spec.id)}>定位任务</button> : null}
            {update.title != null ? <p>标题 · {task?.spec.title || update.task_id} → {update.title}</p> : null}
            {update.objective != null ? <p>目标：{update.objective}</p> : null}
            {update.depends_on != null ? <p>依赖 · {task?.spec.depends_on.map(dependencyTitle).join('、') || '无'} → {update.depends_on.map(dependencyTitle).join('、') || '无'}</p> : null}
            {update.role_id != null ? <p>改派：{role?.label || update.role_id}</p> : null}
            {update.priority != null ? <p>优先级：{update.priority}</p> : null}
            {update.acceptance_criteria != null ? <p>验收改为：{update.acceptance_criteria.join('；') || '无单项验收声明'}</p> : null}
            {update.required_checks != null ? <p>检查改为：{update.required_checks.join('；') || '无指定命令'}</p> : null}
            {task && ['running', 'awaiting_verification'].includes(task.status) ? <small>当前工作收尾后重新执行</small> : null}
          </article>;
        })}</div> : null}
        {proposal.cancel_task_ids?.length ? <p>撤销未启动工作：{proposal.cancel_task_ids.map(id => mission.tasks.find(task => task.spec.id === id)?.spec.title || id).join('、')}</p> : null}
        {proposal.required_acceptance?.length ? <p>新增整体验收：{proposal.required_acceptance.join('；')}</p> : null}
        {reads.length || writes.length ? <div className="mission-change-scope"><strong>新增访问授权</strong>{reads.map(path => <code key={`r:${path}`}>读取 · {path}</code>)}{writes.map(path => <code key={`w:${path}`}>写入 · {path}</code>)}</div> : null}
        {canApply ? <button type="button" className="btn btn-primary" disabled={busy} onClick={() => void onApply(proposal, reads, writes)}>{busy ? <BusyIndicator size={14}/> : <CheckCircle2 size={14}/>}确认并应用这项变更</button>
          : !['applied', 'partially_applied', 'not_applied', 'failed', 'ready_to_apply', 'awaiting_checkpoint'].includes(status) ? <small>计划版本已变化；此提案不能应用，需要按最新计划重新分析。</small> : null}
      </article>;
    })}
    {ended && message.trim() ? <details className="mission-coordination-draft"><summary>未发送草稿</summary><p>{message}</p></details> : null}
    </div>
    {!ended && !canSend ? <div className="mission-before-plan">
      <small>确认计划后可询问进展、调整执行要求。</small>
      {canEditMissionDraft(mission) && <button className="btn" type="button" disabled={!fresh || busy} onClick={onEdit}>修订需求与完成标准</button>}
    </div> : !ended ? <form onSubmit={event => {
      event.preventDefault();
      if (disabled) return;
      setIntent('message');
      void onSend({ request_id: 'agent-ui:communication:' + crypto.randomUUID(),
        expected_plan_revision: mission.plan_revision, expected_plan_sha256: mission.plan_sha256, kind, message: normalized }).catch(()=>{});
    }}>
      {pending && !busy && <div className="mission-pending-message" role="status">
        <span>送达待核对 · {pending.message.slice(0,80)}</span>
        <button type="button" className="btn" onClick={onCheck}>核对原请求</button>
        {retryable && <button type="button" className="btn" disabled={!fresh} onClick={onRetry}>沿用原编号重试</button>}
      </div>}
      <textarea aria-label="发给协调助手的消息" value={message} onChange={event=>{ onMessageChange(event.target.value); setIntent('message'); }}
        onKeyDown={e=>{if (e.key==='Enter' && !e.nativeEvent.isComposing && !e.shiftKey && !e.altKey) {
          e.preventDefault(); if (!disabled) e.currentTarget.form?.requestSubmit();
        }}} placeholder="询问进展或补充要求，Shift+Enter 换行" maxLength={8000}/>
      <footer><select aria-label="协调消息意图" value={intent} onChange={e=>setIntent(e.target.value as MissionMessageInput['kind'])}>
        <option value="message">{!normalized ? '自动判断' : clarify ? '请选择意图' : suggested==='instruction' ? '自动 · 执行要求' : suggested==='question' ? '自动 · 询问' : '自动 · 由宿主判断'}</option>
        <option value="question">仅询问进展</option><option value="instruction">明确执行要求</option>
      </select><small>{clarify ? '想了解可行性，还是调整计划？' : kind==='question' ? '询问不会改动计划' : '要求经校验后生效'}</small>
      <button className="btn btn-primary" disabled={disabled}>{busy?'提交中':'发送'}</button></footer>
    </form> : null}
  </section>;
}

function MissionPlanFingerprint({ value }: { value: string }) {
  const [copyState, setCopyState] = useState<'idle' | 'copied' | 'failed'>('idle');
  return <div className="mission-plan-fingerprint">
    <div><span>计划 SHA-256</span><button type="button" className="btn" aria-label="复制完整计划 SHA-256" onClick={async () => {
      try { await navigator.clipboard.writeText(value); setCopyState('copied'); }
      catch { setCopyState('failed'); }
    }}><Copy size={14} aria-hidden="true"/>{copyState === 'copied' ? '已复制' : '复制'}</button></div>
    <code tabIndex={0} aria-label="完整计划 SHA-256">{value}</code>
    {copyState !== 'idle' ? <small role="status">{copyState === 'copied' ? '完整摘要已复制' : '复制失败，请选中完整摘要后复制。'}</small> : null}
  </div>;
}

function MissionWorkspaceIdentity({ mission, events, onPrepared }: { mission: MissionView; events: MissionEvent[]; onPrepared: (mission: MissionView) => void }) {
  const recorded = missionWorkspaceReview(mission, events);
  const [scheduled, setScheduled] = useState<{proof?: unknown; loading?: boolean; error?: string}>({});
  const [preparing, setPreparing] = useState(false);
  const [preparationError, setPreparationError] = useState('');
  const canPrepare = mission.status === 'planned' && mission.plan_revision === 0
    && mission.handoff?.source_client === 'personal-im-native' && !recorded;
  async function prepare() {
    setPreparing(true);
    setPreparationError('');
    try {
      onPrepared(await agentApi.prepareMissionWorkspace(mission.mission_id, `agent-ui:prepare:${mission.mission_id}`));
    } catch (cause) {
      setPreparationError(formatError(cause, '候选工作区准备失败'));
    } finally {
      setPreparing(false);
    }
  }
  useEffect(() => {
    if (recorded || mission.handoff?.source_client !== 'scheduler-candidate') {
      setScheduled({});
      return;
    }
    let active = true;
    setScheduled({loading: true});
    void agentApi.missionScheduledDelivery(mission.mission_id, true).then(delivery => {
      if (!active) return;
      if (delivery && (delivery.mission_id !== mission.mission_id || delivery.occurrence_id !== mission.handoff?.source_reference)) {
        setScheduled({error: '准备记录与当前任务不匹配'});
      } else setScheduled({proof: delivery?.workspace_preparation});
    }).catch(cause => { if (active) setScheduled({error: formatError(cause, '候选准备记录读取失败')}); });
    return () => { active = false; };
  }, [mission.mission_id, mission.workspace.root, mission.handoff?.source_client, mission.handoff?.source_reference, recorded?.receiptSha256]);
  const prepared = recorded || missionWorkspaceReview(mission, events, scheduled.proof);
  return <section className="mission-detail-panel mission-plan-workspace" aria-label="计划工作区身份">
    <h3>工作区</h3>
    <dl>
      <div><dt>{prepared ? '独立候选' : '工作目录'}</dt><dd><code>{mission.workspace.root || '未记录'}</code></dd></div>
      {prepared ? <>
        <div><dt>源目录</dt><dd><code>{prepared.sourceRoot}</code></dd></div>
        <div><dt>项目 / 工作区</dt><dd><code>{prepared.projectId} / {prepared.workspaceId}</code></dd></div>
      </> : null}
    </dl>
    {canPrepare ? <button type="button" className="btn" disabled={preparing} onClick={() => void prepare()}>{preparing ? '正在准备候选工作区' : '准备候选工作区'}</button> : null}
    {preparationError ? <p role="alert">{preparationError}</p> : null}
    {prepared ? <details><summary>准备收据与基线</summary><dl>
      <div><dt>源 HEAD</dt><dd><code>{prepared.sourceHead || '未记录'}</code></dd></div>
      <div><dt>候选基线</dt><dd><code>{prepared.baselineHead || '未记录'}</code></dd></div>
      <div><dt>准备收据 SHA-256</dt><dd><code>{prepared.receiptSha256}</code></dd></div>
    </dl><small>来自当前工作区匹配的宿主准备记录；准备收据不代表执行授权。</small></details>
      : mission.handoff?.source_client==='agent-conversation' ? <small>使用来源对话的工作目录，确认计划后才会执行。</small>
      : <small>{scheduled.loading ? '正在读取候选准备记录' : scheduled.error || '缺少匹配当前目录的独立候选收据，尚不能确认与源目录隔离。'}</small>}
  </section>;
}

function MissionPermissionPanel({ mission, events, onSaved }: { mission: MissionView; events: MissionEvent[]; onSaved: (mission: MissionView) => void }) {
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState('');
  const scheduled = mission.handoff?.source_client === 'scheduler' || mission.handoff?.source_client === 'personal-im-native';
  const editable = !scheduled && ['draft','awaiting_assignment','planned','awaiting_confirmation'].includes(mission.status);
  const recovery = [...events].reverse().find(event => event.event_type === 'runtime_workspace_resolved' && event.payload?.plan_sha256 === mission.plan_sha256);
  const full = recovery ? recovery.payload?.mode === 'full_access' : mission.workspace.permission_mode === 'full_access';
  const readOnly = mission.workspace.permission_mode === 'read_only';
  async function save(mode: 'workspace_write' | 'full_access') {
    setBusy(true); setError('');
    try { onSaved(await agentApi.setMissionPermissionMode(mission.mission_id, mission.plan_sha256, mode)); }
    catch (cause) { setError(formatError(cause, '执行权限设置失败')); }
    finally { setBusy(false); }
  }
  return <section className="mission-detail-panel"><h3>执行权限</h3>
    {editable ? <label><span>任务访问模式</span><select value={full ? 'full_access' : 'workspace_write'} disabled={busy} onChange={event => void save(event.target.value as 'workspace_write' | 'full_access')}><option value="workspace_write">工作区访问</option><option value="full_access">完全访问</option></select></label> : <strong>{readOnly ? '只读检查' : full ? '完全访问' : recovery?.payload?.mode === 'files_only' ? '仅文件工具' : '工作区访问'}</strong>}
    <p>运行中计划调整：{mission.workspace.adjustment_mode === 'confirm_changes' ? '每次变更前确认' : '已授权范围内自动调整'}</p>
    <p>{scheduled ? '权限不可在此调整；准备独立候选并确认计划后才可派发。' : full ? <>按当前用户权限访问工作区外文件；ACP 请求自动批准。<br />目标与验收标准仍有效。</> : <>按已确认路径执行；文件、命令与审批由执行器适配器落实。<br />授权不等同系统沙箱。</>}</p>
    {scheduled ? <small>相对路径以独立候选为准。</small> : null}
    {editable ? <small>确认计划后生效，无需逐次确认；不会自动提权。</small> : null}
    {error ? <p role="alert" className="error">{error}</p> : null}
  </section>;
}

const desktopDraftKey = 'mission-intent:task-center';
type DesktopMissionDraft = {
  title:string; objective:string; root:string; writeScope:string; acceptance:string;
  adjustmentMode:'automatic'|'confirm_changes'; workflowId:string; requestId:string;
};
export function CreateMissionDialog({ onClose, onCreated }: { onClose: () => void; onCreated: (mission: MissionView) => void }) {
  const [saved] = useState(()=>readLocal<DesktopMissionDraft>(desktopDraftKey));
  const [title, setTitle] = useState(saved?.title ?? '');
  const [objective, setObjective] = useState(saved?.objective ?? '');
  const [root, setRoot] = useState(saved?.root ?? '');
  const [writeScope, setWriteScope] = useState(saved?.writeScope ?? '.');
  const [permissionMode, setPermissionMode] = useState<'workspace_write' | 'full_access'>('workspace_write');
  const [adjustmentMode, setAdjustmentMode] = useState<'automatic' | 'confirm_changes'>(saved?.adjustmentMode ?? 'automatic');
  const [acceptance, setAcceptance] = useState(saved?.acceptance ?? '');
  const [workflows, setWorkflows] = useState<WorkflowCenterItem[]>([]);
  const [workflowId, setWorkflowId] = useState(saved?.workflowId ?? '');
  const [advancedOpen, setAdvancedOpen] = useState(!!saved?.workflowId);
  const [workflowError, setWorkflowError] = useState('');
  const [workflowLoading, setWorkflowLoading] = useState(false);
  const requestId = useRef(saved?.requestId || `agent-ui:${crypto.randomUUID()}`);
  const restricted = requestsReadOnly([title, objective, acceptance].join('\n'));
  const [storageError,setStorageError] = useState(false);
  useEffect(()=>{
    const draft:DesktopMissionDraft={title,objective,root,writeScope,acceptance,adjustmentMode,workflowId,requestId:requestId.current};
    setStorageError(!writeLocal(desktopDraftKey, title||objective||root||acceptance||workflowId ? draft : undefined));
  },[title,objective,root,writeScope,acceptance,adjustmentMode,workflowId]);
  useEffect(() => {
    if (!advancedOpen) return;
    let active = true;
    setWorkflowLoading(true); setWorkflowError('');
    void agentApi.workflowCenter().then(snapshot => {
      if (active) setWorkflows(snapshot.workflows.filter(item => item.enabled && !item.development && (Object.keys(item.package.roles || {}).length > 0 || item.package.steps.some(step => step.role_id?.trim()))));
    }).catch(cause => { if (active) setWorkflowError(formatError(cause, '固定工作流读取失败，可继续自动组队')); })
      .finally(() => { if (active) setWorkflowLoading(false); });
    return () => { active = false; };
  }, [advancedOpen]);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState('');

  async function submit() {
    if (busy || restricted || !objective.trim() || !root.trim()) return;
    setBusy(true);
    setError('');
    try {
      const selected = workflows.find(item => item.package.id === workflowId);
      if (workflowId && !selected) throw new Error('所选固定工作流不可用，请重新选择或使用自动组队');
      const input = {
        idempotency_key: requestId.current, source_client: 'agent-ui', source_reference: requestId.current,
        title: title.trim() || Array.from(objective.trim().split('\n')[0]).slice(0, 120).join(''), objective: oneLine(objective),
        workspace: { root: root.trim(), permission_mode: permissionMode, adjustment_mode: adjustmentMode, read_scope: ['.'], write_scope: writeScope.split(/[,\n]/).map(value => value.trim()).filter(Boolean) },
        acceptance_criteria: acceptance.split('\n').map(value => value.trim()).filter(Boolean),
      };
      const created = await (selected ? agentApi.createMissionHandoff({
        ...input,
        workflow: { workflow_id: selected.package.id, workflow_version: selected.package.version, workflow_sha256: selected.package_digest, entrypoint: selected.package.default_entrypoint || '' },
        plan_mode: 'generated',
      }) : agentApi.createMissionIntent(input));
      writeLocal(desktopDraftKey);
      onCreated(created);
    } catch (cause) {
      setError(formatError(cause, '协作任务创建失败'));
    } finally {
      setBusy(false);
    }
  }

  return (
    <CollaborationDialog titleId="mission-create-title" onClose={()=>{if(!busy)onClose();}}>
      <section className="collaboration-create-dialog">
        <header><div><span>新建协作任务</span><h2 id="mission-create-title">创建协作任务</h2></div><button type="button" className="btn btn-icon" aria-label="关闭" title="关闭" disabled={busy} onClick={onClose}><X size={16} aria-hidden="true" /></button></header>
        {storageError ? <p role="status">暂时无法保存本机草稿</p> : saved && <small>已恢复本机草稿，请重新核对目录和权限。</small>}
        {restricted && <p role="alert">只读任务请在来源对话中使用独立复核。</p>}
        <fieldset disabled={busy} className="collaboration-create-fields">
          <label><span>需求描述 *</span><textarea required value={objective} onChange={event => setObjective(event.target.value)} placeholder="描述要完成的工作、预期结果和约束" /></label>
          <p className="muted">默认根据需求自动组队，创建后可调整专家、执行器、服务与模型。</p>
          <label><span>任务标题（可选）</span><input value={title} onChange={event => setTitle(event.target.value)} placeholder="留空时使用需求首行" /></label>
          <label><span>工作区根目录 *</span><input required value={root} onChange={event => setRoot(event.target.value)} placeholder="项目的本地绝对路径" /></label>
          <label><span>执行权限</span><select value={permissionMode} onChange={event => setPermissionMode(event.target.value as 'workspace_write' | 'full_access')}><option value="workspace_write">工作区访问</option><option value="full_access">完全访问</option></select></label>
          <small>默认允许修改工作区；确认计划后执行，可在进阶选项缩小范围。</small>
          <small>{permissionMode === 'full_access' ? <>确认计划后，HiMind AI 或 ACP 按当前用户权限运行。<br />ACP 请求自动批准；不会自动提权为管理员。</> : 'HiMind AI 使用工作区沙箱；外部执行器遵循自身访问控制。'}</small>
          <label><span>完成标准</span><textarea value={acceptance} onChange={event => setAcceptance(event.target.value)} placeholder="每行一条可验证标准" /></label>
          <details open={advancedOpen} onToggle={event => setAdvancedOpen(event.currentTarget.open)}>
            <summary>进阶选项：固定工作流与修改范围</summary>
            <label><span>固定工作流（可选）</span><select value={workflowId} onChange={event => setWorkflowId(event.target.value)}><option value="">自动组队（推荐）</option>{workflows.map(item => <option key={item.package.id} value={item.package.id}>{item.package.name} · {item.package.version}</option>)}</select></label>
            {workflowLoading ? <small>正在读取固定工作流</small> : workflowError ? <p className="muted" role="status">{workflowError}</p> : !workflows.length ? <small>暂无已安装的协作工作流，可继续自动组队。</small> : null}
            <label><span>运行中计划调整</span><select value={adjustmentMode} onChange={event => setAdjustmentMode(event.target.value as 'automatic' | 'confirm_changes')}><option value="automatic">授权范围内自动调整</option><option value="confirm_changes">每次变更前确认</option></select></label>
            <small>自动调整遵循现有授权；新增访问范围需另行确认。</small>
            <label><span>允许修改的范围（可选）</span><textarea value={writeScope} onChange={event => setWriteScope(event.target.value)} placeholder="例如：frontend/src，行或逗号分隔；后续确认计划时核对" /></label>
          </details>
        </fieldset>
        {error ? <p className="error" role="alert">{error}</p> : null}
        <footer>{saved&&<button type="button" className="btn" disabled={busy} onClick={()=>{writeLocal(desktopDraftKey);onClose();}}>丢弃草稿</button>}<small>创建草案不会启动执行；随后调整指派、确认计划与权限。</small><button type="button" className="btn btn-primary" disabled={busy || restricted || !objective.trim() || !root.trim()} onClick={() => void submit()}>{busy ? <BusyIndicator size={14} /> : <Plus size={14} />}{busy ? '创建中' : '创建草案'}</button></footer>
      </section>
    </CollaborationDialog>
  );
}

function TaskExecutionEditor({ mission, task, onSaved }: {
  mission: MissionView; task: MissionTaskSpec; onSaved: (mission: MissionView) => void;
}) {
  const [roleId, setRoleId] = useState(task.execution.role_id);
  const [saving, setSaving] = useState(false);
  const [error, setError] = useState('');
  const roles = mission.assignment?.roles || [];
  useEffect(() => { setRoleId(task.execution.role_id); }, [task.execution.role_id]);
  if (!roles.length) return <small className="muted">历史任务保留原执行绑定；新任务请先指派专家。</small>;
  return <div className="mission-execution-editor">
    <label><span>承担专家</span><select value={roleId} onChange={event => setRoleId(event.target.value)}>{roles.map(role => <option key={role.role_id} value={role.role_id}>{role.label || role.role_id}</option>)}</select></label>
    <button type="button" className="btn" disabled={saving || !roleId || roleId === task.execution.role_id} onClick={async () => {
      const role = roles.find(item => item.role_id === roleId); if (!role) return;
      setSaving(true); setError('');
      try { onSaved(await agentApi.updateMissionTaskExecution(mission.mission_id, task.id, mission.plan_sha256, taskExecutionForRole(role))); }
      catch (cause) { setError(formatError(cause, '任务指派更新失败')); } finally { setSaving(false); }
    }}>保存任务指派</button>
    {error ? <small className="error">{error}</small> : null}
  </div>;
}

type CollaborationTaskDetailProps = {
  newConversationMission?: boolean;
  onOpenConversation?: (target: NavigationTarget) => void;
  missionId: string; initialMessageDraft?: string; onMessageDraftChange?: (message: string) => void; openAssignmentRevision?: number; onBack: () => void; onRefresh: () => Promise<void>;
  onMissionChanged?: (mission: MissionView) => void; relatedActivities?: AgentActivityItem[];
  onMissionViewed?: (mission: MissionView) => void;
  onOpenWorkflowRun?: (runId: string) => void;
  resultTarget?: { missionView?: 'collaboration' | 'delivery'; missionTaskId?: string; resultSha256?: string };
  backLabel?: string;
};

export function CollaborationTaskDetail(props: CollaborationTaskDetailProps) {
  return <MissionWorkbenchDetail key={props.missionId} {...props} />;
}

function MissionWorkbenchDetail({ missionId, newConversationMission, onOpenConversation, initialMessageDraft = '', onMessageDraftChange, resultTarget, openAssignmentRevision = 0, onBack, backLabel = '返回任务列表',
  onRefresh, onMissionChanged, onMissionViewed, relatedActivities = [], onOpenWorkflowRun }: CollaborationTaskDetailProps) {
  const [tab, setDetailTab] = useState<'overview' | 'plan' | 'experts' | 'activity'>('overview');
  const [timelineReturn] = useState(() => missionTimelineReturn.current?.missionId === missionId ? missionTimelineReturn.current : undefined);
  useEffect(() => {
    if (timelineReturn && missionTimelineReturn.current === timelineReturn) missionTimelineReturn.current = undefined;
  }, [timelineReturn]);
  const [viewTab, setViewTab] = useState<MissionWorkbenchTab>(resultTarget?.missionView || (resultTarget?.missionTaskId || resultTarget?.resultSha256 ? 'delivery' : timelineReturn ? 'timeline' : 'overview'));
  useEffect(() => { if (resultTarget?.missionView || resultTarget?.missionTaskId || resultTarget?.resultSha256) setViewTab(resultTarget.missionView || 'delivery'); }, [resultTarget?.missionView, resultTarget?.missionTaskId, resultTarget?.resultSha256, openAssignmentRevision]);
  const [detail, setDetail] = useState<{
    mission: MissionView | null;
    events: MissionEvent[];
    receivedAt: number;
    complete: boolean;
  }>({ mission: null, events: [], receivedAt: 0, complete: false });
  const { mission, events, receivedAt: lastReceivedAt } = detail;
  const setMission = (next: MissionView) => setDetail(current => ({ ...current, mission: next, complete: false }));
  const historyComplete = detail.complete;
  const replayRequired = useRef(false);
  const cursorRef = useRef(0);
  const [error, setError] = useState('');
  const [busy, setBusy] = useState(false);
  const [confirming, setConfirming] = useState(false);
  const [snapshotError, setSnapshotError] = useState('');
  const [notice, setNotice] = useState('');
  useEffect(() => { setNotice(''); }, [missionId, mission?.status]);
  const actionsRef = useRef<HTMLDetailsElement>(null);
  useEffect(() => {
    const dismissOutside = (event: PointerEvent) => {
      const actions = actionsRef.current;
      if (actions?.open && event.target instanceof Node && !actions.contains(event.target)) actions.open = false;
    };
    const dismissWithEscape = (event: KeyboardEvent) => {
      const actions = actionsRef.current;
      if (event.key !== 'Escape' || !actions?.open) return;
      actions.open = false;
      actions.querySelector('summary')?.focus();
      event.preventDefault();
    };
    document.addEventListener('pointerdown', dismissOutside);
    document.addEventListener('keydown', dismissWithEscape);
    return () => {
      document.removeEventListener('pointerdown', dismissOutside);
      document.removeEventListener('keydown', dismissWithEscape);
    };
  }, []);
  const [continuationId, setContinuationId] = useState('');
  const continuationRequest = useRef<MissionContinuationRequest | null>(null);
  const continuationBudgetKey = JSON.stringify(mission?.budget);
  useEffect(() => {
    setContinuationId('');
    continuationRequest.current = pendingContinuationRequest(missionId, mission?.plan_sha256 || '', continuationBudgetKey);
  }, [missionId, mission?.plan_sha256, continuationBudgetKey]);
  const [dispatching, setDispatching] = useState(false);
  const [planning, setPlanning] = useState(false);
  const [followingUp, setFollowingUp] = useState(false);
  const [rechecking, setRechecking] = useState('');
  const [controlling, setControlling] = useState(false);
  const [runtimeWorkspaceOpen, setRuntimeWorkspaceOpen] = useState(false);
  const [nativeAttemptOpen, setNativeAttemptOpen] = useState(false);
  useEffect(() => { setNativeAttemptOpen(false); }, [missionId]);
  const [budgetExtensionOpen, setBudgetExtensionOpen] = useState(false);
  const [assignmentOpen, setAssignmentOpen] = useState(false);
  const [detailsOpen, setDetailsOpen] = useState(false);
  const [narrow, setNarrow] = useState(() => window.innerWidth < 900);
  const workbenchRef = useRef<HTMLElement>(null);
  const detailOrigin = useRef<HTMLElement | null>(null);
  const detailClose = useRef<HTMLButtonElement>(null);
  const tabsId = useId();
  const detailId = useId();
  const [graphVisited, setGraphVisited] = useState(false);
  const [timelineVisited, setTimelineVisited] = useState(viewTab === 'timeline');
  const [timelineTarget, setTimelineTarget] = useState<{ id: string; revision: number }>();
  const mainScroll = useRef<HTMLDivElement>(null);
  const viewScroll = useRef<Partial<Record<MissionWorkbenchTab, number>>>({ timeline: timelineReturn?.scroll });
  const draftKey = 'mission-compose:' + missionId;
  const pendingKey = 'mission-outbox:' + missionId;
  type Draft = { version: string; text: string };
  type Pending = { input: MissionMessageInput; version?: string };
  const [draftState, setDraft] = useState<Draft>(()=>{
    const local=readLocal<Draft>(draftKey);
    return typeof local?.text==='string' && typeof local.version==='string' ? local : {version:crypto.randomUUID(), text:initialMessageDraft};
  });
  const messageDraft = draftState.text;
  const [pending, setPending] = useState(() => {
    const saved=readLocal<Pending>(pendingKey);
    return saved?.input?.request_id && typeof saved.input.message==='string' ? saved : undefined;
  });
  const [editDraft, setEditDraft] = useState(false);
  const setMessageDraft = (text: string) => {
    const next = { text, version: crypto.randomUUID() };
    setDraft(next);
    if (!writeLocal(draftKey, text ? next : undefined)) setError('未能保存协调草稿。');
    onMessageDraftChange?.(text);
  };
  const sending = useRef(false);
  function acknowledge(item: Pending) {
    if (readLocal<Pending>(pendingKey)?.input?.request_id === item.input.request_id) writeLocal(pendingKey);
    setPending(old => old?.input.request_id === item.input.request_id ? undefined : old);
    if (item.version && item.version === readLocal<Draft>(draftKey)?.version) setMessageDraft('');
  }
  useEffect(() => {
    if (!pending || !historyComplete || !mission || mission.mission_id !== missionId) return;
    const seen = events.find(e=>e.event_type === 'mission_message_submitted' && e.payload?.request_id === pending.input.request_id);
    if (seen) acknowledge(pending);
    else if (!sending.current && (pending.input.expected_plan_revision !== mission.plan_revision
      || pending.input.expected_plan_sha256 !== mission.plan_sha256 || ENDED_STATUSES.has(mission.status))) {
      // Old requests cannot be retried against a different plan.
      writeLocal(pendingKey); setPending(undefined);
      setNotice('原计划已变化，请核对记录与草稿。');
    }
  }, [pending, events, historyComplete, mission]);
  const conversationScroll = useRef(0);
  const [selection, setSelection] = useState<MissionTaskSelection | null>(null);
  const [focusChange, setFocusChange] = useState<{ id: string; revision: number } | null>(null);
  const [connectionFailed, setConnectionFailed] = useState(false);
  const now = useNowTick(true);
  const fresh = !connectionFailed && lastReceivedAt > 0 && now - lastReceivedAt < 20000;
  const headerFresh = fresh && detail.complete && mission?.mission_id === missionId;
  useEffect(() => {
    if (!headerFresh || !mission || !onMissionViewed) return;
    const mark = () => { if (document.visibilityState === 'visible') onMissionViewed(mission); };
    mark();
    document.addEventListener('visibilitychange', mark);
    return () => document.removeEventListener('visibilitychange', mark);
  }, [headerFresh, mission, onMissionViewed]);
  const model = useMemo(() => mission ? missionWorkbench(mission, relatedActivities, headerFresh) : null, [mission, relatedActivities, headerFresh]);

  function changeView(view: MissionWorkbenchTab) {
    if (view === 'graph') setGraphVisited(true);
    if (view === 'timeline') setTimelineVisited(true);
    if (mainScroll.current) viewScroll.current[viewTab] = mainScroll.current.scrollTop;
    setViewTab(view);
  }
  useLayoutEffect(() => {
    if (mainScroll.current) mainScroll.current.scrollTop = viewScroll.current[viewTab] ?? 0;
  }, [viewTab, Boolean(mission)]);
  function setTab(next: typeof tab) {
    if (!detailsOpen) detailOrigin.current = document.activeElement as HTMLElement;
    setSelection(null);
    setDetailTab(next);
    setDetailsOpen(true);
  }
  function openTask(next: MissionTaskSelection) {
    if (!detailsOpen) detailOrigin.current = document.activeElement as HTMLElement;
    setSelection(next);
    setDetailsOpen(true);
  }
  function closeDetails() {
    setDetailsOpen(false);
    setSelection(null);
    requestAnimationFrame(() => {
      const origin = detailOrigin.current;
      if (origin?.isConnected && origin.getClientRects().length) origin.focus({ preventScroll: true });
      else document.getElementById(tabsId + '-' + viewTab)?.focus({ preventScroll: true });
    });
  }
  function jumpToTaskView(view: 'graph' | 'timeline' | 'delivery') {
    if (view === 'timeline' && selection) setTimelineTarget({ id: selection.id, revision: Date.now() });
    changeView(view);
    setDetailsOpen(false);
    requestAnimationFrame(() => document.getElementById(tabsId + '-' + view)?.focus({ preventScroll: true }));
  }
  useLayoutEffect(() => {
    const host = workbenchRef.current;
    if (!host) return;
    setNarrow(host.clientWidth < 850 && host.clientWidth > 0);
    const resize = new ResizeObserver(([entry]) => setNarrow(entry.contentRect.width < 850));
    resize.observe(host);
    return () => resize.disconnect();
  }, [Boolean(mission)]);
  useLayoutEffect(() => {
    if (detailsOpen && !narrow) detailClose.current?.focus({ preventScroll: true });
  }, [detailsOpen, narrow]);
  const [messageBusy, setMessageBusy] = useState(false);
  const applyingProposal = useRef(false);
  const openedAssignment = useRef('');
  useEffect(() => {
    const request = `${missionId}:${openAssignmentRevision}`;
    if (mission?.handoff?.source_client === 'agent-conversation' && !newConversationMission) return;
    if (mission?.status === 'awaiting_assignment' && openedAssignment.current !== request) {
      openedAssignment.current = request; setAssignmentOpen(true);
    }
  }, [missionId, mission?.status, mission?.handoff?.source_client, newConversationMission, openAssignmentRevision]);
  const [selectedTaskIds, setSelectedTaskIds] = useState<string[]>([]);
  const [approvedAbsoluteReadPaths, setApprovedAbsoluteReadPaths] = useState<string[]>([]);
  const [approvedAbsoluteWritePaths, setApprovedAbsoluteWritePaths] = useState<string[]>([]);
  const reviewPlanRef = useRef('');

  const pollRevision = useRef(0);
  const loadingPoll = useRef(false);
  const poll = useCallback(async (reset = false) => {
    if (loadingPoll.current && !reset) return;
    const revision = ++pollRevision.current;
    loadingPoll.current = true;
    try {
      const head = cursorRef.current;
      reset ||= replayRequired.current;
      const loaded = await readMissionSnapshot(after => agentApi.missionSnapshot(missionId, after), reset ? 0 : head);
      let snapshot: MissionSnapshot = loaded.snapshot;
      reset = loaded.replace;
      if (revision !== pollRevision.current || snapshot.mission.mission_id !== missionId
          || !Number.isSafeInteger(snapshot.cursor) || snapshot.cursor < head) return;
      const mismatched = Boolean(snapshot.mission.effective_wait && snapshot.mission.effective_wait.cursor !== snapshot.cursor);
      const eventHistoryComplete = !snapshot.requires_snapshot && !mismatched;
      if (mismatched) snapshot = {...snapshot, mission: {...snapshot.mission, effective_wait: null}};
      if (snapshot.mission.status === 'awaiting_confirmation' && snapshot.mission.plan_sha256 && reviewPlanRef.current !== snapshot.mission.plan_sha256) {
        reviewPlanRef.current = snapshot.mission.plan_sha256;
        setSelectedTaskIds(snapshot.mission.proposed_tasks.map(task => task.id));
        setApprovedAbsoluteReadPaths([]);
        setApprovedAbsoluteWritePaths([]);
      }
      const receivedAt = Date.now();
      setDetail(current => ({
        mission: snapshot.mission,
        events: reset ? snapshot.events : mergeEvents(current.events, snapshot.events),
        receivedAt,
        complete: eventHistoryComplete,
      }));
      setConnectionFailed(false);
      onMissionChanged?.(snapshot.mission);
      replayRequired.current = !eventHistoryComplete;
      cursorRef.current = snapshot.cursor;
      setSnapshotError(mismatched ? '状态快照关联不一致，增额与恢复资格暂未确认；请刷新。' : '');
    } catch (cause) {
      if (revision !== pollRevision.current) return;
      setDetail(current => ({
        ...current,
        mission: current.mission ? { ...current.mission, effective_wait: null } : null,
        complete: false,
      }));
      replayRequired.current = true;
      setConnectionFailed(true);
      setSnapshotError(formatError(cause, '协作任务详情读取失败'));
    } finally {
      if (revision === pollRevision.current) loadingPoll.current = false;
    }
  }, [missionId, onMissionChanged]);



  useEffect(() => {
    cursorRef.current = 0;
    setDetail({ mission: null, events: [], receivedAt: 0, complete: false });
    replayRequired.current = false;
    void poll(true);
    const timer = window.setInterval(() => {
      if (document.visibilityState !== 'hidden') void poll();
    }, 5000);
    return () => { ++pollRevision.current; window.clearInterval(timer); };
  }, [missionId, poll]);

  // Store budget time is wall time since confirmation, including every wait.
  // There is no contractual terminal timestamp: never freeze at updated_at.
  if (!mission || !model || mission.mission_id !== missionId) return <section className="mission-detail"><button type="button" className="btn" onClick={onBack}>{backLabel}</button>{snapshotError ? <p className="error" role="alert">{snapshotError}</p> : <div className="collaboration-task-loading"><BusyIndicator size={18} />正在读取任务详情</div>}</section>;
  const stage = missionStage(mission);
  const progress = missionProgress(mission);
  const scheduledDelivery = mission.mission_id === missionId &&
    ['scheduler', 'scheduler-candidate', 'personal-im-native'].includes(mission.handoff?.source_client || '');
  const needsPersonalCandidate = mission.handoff?.source_client === 'personal-im-native'
    && mission.status === 'planned' && !missionWorkspaceReview(mission, events);
  const runningTasks = headerFresh ? missionRunningTasks(mission, relatedActivities) : [];
  const flow = missionFlow(mission);
  const verificationExplanation = missionVerificationExplanation(mission, events, relatedActivities);
  const currentFlowIndex = flow.findIndex(step => step.state === 'current');
  const currentStageIsVerification = currentFlowIndex === 3;
  const runningVerifications = headerFresh ? missionRunningVerifications(mission, relatedActivities) : [];
  const verificationRunLive = runningVerifications.length > 0;
  const verificationStarted = progress.awaitingVerification > 0 && progress.startedVerification > 0;
  const verificationQueued = mission.status === 'active' && progress.awaitingVerification > 0 && !verificationStarted;
  const liveWork = !connectionFailed && lastReceivedAt > 0 && now-lastReceivedAt < 20000 && (runningTasks.length > 0 || verificationRunLive);
  const nativeUnknown = mission.workspace.execution_mode === 'native_tools' && missionDeliveryUncertain(mission);
  const abandonedUnknown = mission.status === 'canceled' && events.some(event => Boolean(nativeAbandonReceipt(event, mission.mission_id)));
  const nativeTakeover = events.some(event => Boolean(nativeTakeoverReceipt(event, mission.mission_id)));
  const detailStatusLabel = abandonedUnknown ? '已放弃编排' : missionStatusLabel(mission, events, relatedActivities);
  const runtimeBlocked = missionRuntimeBlocked(mission, events);
  const wait = missionWait(mission);
  const resumeAction = missionResumeAction(mission, relatedActivities);
  const pendingBudget = pendingBudgetRequest(missionId, mission.plan_sha256);
  const canRevisit = mission.status === 'active' && !mission.tasks.some(task => ['running','ready','awaiting_verification'].includes(task.status))
    && mission.tasks.some(task => task.status === 'failed');
  const detailStageLabel = runtimeBlocked ? '命令环境待处理' : mission.status === 'waiting' && currentFlowIndex >= 0
    ? flow[currentFlowIndex].label
    : MISSION_STAGE_LABELS[stage];

  async function confirmPlan() {
    if (!mission || !canAct || confirming) return;
    setConfirming(true);
    setError('');
    try {
      const selected = eligibleMissionTasks(
        mission.proposed_tasks,
        approvedAbsoluteReadPaths,
        approvedAbsoluteWritePaths,
        selectedTaskIds,
      );
      const selectedIds = selected.map(task => task.id);
      if (!selectedIds.length) {
        throw new Error('至少选择一项已获路径授权的任务');
      }
      const selectedReadPaths = new Set(selected.flatMap(task => task.read_paths.filter(isAbsoluteMissionPath).map(missionPathKey)));
      const selectedWritePaths = new Set(selected.flatMap(task => task.write_paths.filter(isAbsoluteMissionPath).map(missionPathKey)));
      const readApprovals = approvedAbsoluteReadPaths.filter(path => selectedReadPaths.has(missionPathKey(path)));
      const writeApprovals = approvedAbsoluteWritePaths.filter(path => selectedWritePaths.has(missionPathKey(path)));
      await agentApi.confirmMissionPlan(
        mission.mission_id,
        mission.plan_sha256,
        selectedIds,
        [...new Set(selected.flatMap(task => task.write_paths.filter(path => !isAbsoluteMissionPath(path))))],
        readApprovals,
        writeApprovals,
        '本机用户',
      );
      await poll(true);
      await onRefresh();
    } catch (cause) {
      setError(formatError(cause, '计划确认失败'));
    } finally {
      setConfirming(false);
    }
  }

  async function controlMission(action: 'pause' | 'resume' | 'cancel') {
    if (!canAct || controlling) return;
    setControlling(true);
    try {
      setMission(await agentApi.controlMission(missionId, action));
      await poll(true);
      await onRefresh();
    } catch (cause) { setError(formatError(cause, '任务状态更新失败')); }
    finally { setControlling(false); }
  }

  async function reviewCandidateContinuation() {
    if (!mission || !canAct || controlling) return;
    setControlling(true); setError('');
    try {
      if (!continuationRequest.current || continuationRequest.current.mission_id !== missionId
          || continuationRequest.current.expected_plan_sha256 !== mission.plan_sha256) {
        continuationRequest.current = { mission_id: missionId, request_id: `agent-ui:continuation:${crypto.randomUUID()}`,
          expected_plan_sha256: mission.plan_sha256, expires_at: Math.floor(Date.now()/1000) + 60 * 60 };
        retainContinuationRequest(continuationRequest.current, continuationBudgetKey);
      }
      const receipt = await agentApi.requestScheduledMissionContinuation(continuationRequest.current);
      if (['expired', 'approval_rejected', 'revoked'].includes(receipt.status)) {
        clearContinuationRequest(missionId, mission.plan_sha256, continuationBudgetKey);
        continuationRequest.current = null; setContinuationId('');
        setNotice('原续跑申请已关闭；再次审阅可重新申请。');
        return;
      }
      setContinuationId(receipt.id);
      setNotice(receipt.status === 'active' ? '候选续跑授权已生效，可核对任务当前状态。'
        : receipt.status === 'approved' ? '原候选续跑审批已批准，可以应用授权。'
        : '请在「待处理」批准后应用候选续跑授权。');
    } catch (cause) { setError(formatError(cause, '候选续跑授权未创建')); }
    finally { setControlling(false); }
  }

  async function enableCandidateContinuation() {
    if (!canAct || !continuationId || controlling) return;
    setControlling(true); setError('');
    try {
      await agentApi.enableScheduledMissionContinuation(continuationId);
      setNotice('候选续跑授权已生效，任务保持暂停。核对后可恢复未完成工作。');
      await poll(true);
    } catch (cause) { setError(formatError(cause, '候选续跑授权未生效')); }
    finally { setControlling(false); }
  }

  async function sendCoordinationMessage(input: MissionMessageInput) {
    if (!canAct || messageBusy || sending.current || !mission || !['active','waiting'].includes(mission.status)
        || mission.confirmation?.plan_sha256 !== input.expected_plan_sha256
        || mission.plan_revision !== input.expected_plan_revision) throw new Error('状态待核实');
    const stored = readLocal<Pending>(pendingKey);
    if (stored && (!stored.input?.request_id || typeof stored.input.message!=='string')) {
      setError('原消息记录无法读取，请先核对协作历史。'); throw new Error('无法核对原消息');
    }
    if (stored && stored.input.request_id !== input.request_id) {
      setPending(stored); throw new Error('请先核对原消息');
    }
    const item = stored ?? {input, version: input.request_id.startsWith('agent-ui:communication:') ? draftState.version : undefined};
    if (!writeLocal(pendingKey, item)) { setError('无法记录请求，消息未发送。'); throw new Error('本机存储不可用'); }
    sending.current = true;
    setMessageBusy(true); setPending(item); setError('');
    try {
      const result = await agentApi.submitMissionMessage(missionId, item.input);
      if (result.request_id !== item.input.request_id) throw new Error('回执编号不匹配');
      acknowledge(item);
      await poll(true);
    } catch (cause) {
      setError(formatError(cause, '沟通消息送达待核对'));
      throw cause;
    } finally { sending.current = false; setMessageBusy(false); }
  }

  async function applyCoordinationChange(proposal: MissionPlanChangeProposal, readPaths: string[], writePaths: string[]) {
    if (applyingProposal.current || !canAct || messageBusy || proposal.mission_id !== missionId || proposal.expected_plan_revision !== mission.plan_revision
        || proposal.expected_plan_sha256 !== mission.plan_sha256) return;
    applyingProposal.current = true;
    setMessageBusy(true);
    setError('');
    try {
      const result = await agentApi.applyMissionPlanChange({
        mission_id: proposal.mission_id, request_id: proposal.request_id,
        expected_plan_revision: proposal.expected_plan_revision, expected_plan_sha256: proposal.expected_plan_sha256,
        read_paths: readPaths, write_paths: writePaths,
      });
      setNotice(result.status==='applied' ? `已应用：${proposal.summary}` : `已确认，受影响工作收尾后生效：${proposal.summary}`);
      await poll(true);
      await onRefresh();
    } catch (cause) { setError(formatError(cause, '计划变更未应用')); }
    finally { applyingProposal.current = false; setMessageBusy(false); }
  }

  async function dispatchNext() {
    if (!canAct || dispatching) return;
    setDispatching(true);
    setError('');
    try {
      const result = await agentApi.dispatchNextMissionTask(missionId);
      if (!result.accepted && !result.dispatched && result.reason) setError(result.reason);
      if (result.accepted) setError('');
      await poll(true);
      await onRefresh();
    } catch (cause) {
      setError(formatError(cause, '任务派发失败'));
      await poll(true);
    } finally {
      setDispatching(false);
    }
  }

  async function generatePlan() {
    if (!canAct || planning || !mission) return;
    const expectedRevision = mission.plan_revision;
    const requestId = `plan-ui-${expectedRevision}`;
    setPlanning(true);
    setError('');
    try {
      await agentApi.generateMissionPlan(missionId, expectedRevision, requestId);
      await poll(true);
      await onRefresh();
    } catch (cause) {
      setError(formatError(cause, '计划生成失败'));
    } finally {
      setPlanning(false);
    }
  }

  async function generateFollowUp() {
    if (!canAct || followingUp) return;
    setFollowingUp(true);
    setError('');
    try {
      await agentApi.generateMissionFollowUp(missionId);
      await poll(true);
      await onRefresh();
    } catch (cause) {
      setError(formatError(cause, '跟进任务生成失败'));
    } finally {
      setFollowingUp(false);
    }
  }

  async function recheckTask(taskId: string, runId: string, legacyOverride?: { expected_pause_event_id: string; expected_runtime_failure_event_id: string } | null) {
    if (!mission || !canAct || rechecking) return;
    setRechecking(taskId);
    setError('');
    try {
      await agentApi.retryMissionVerification(missionId, taskId, {
        request_id: `agent-ui:recheck:${taskId}:${runId}`,
        expected_plan_sha256: mission.plan_sha256, expected_verification_run_id: runId,
        ...(legacyOverride ? { legacy_verification_override: legacyOverride } : {}),
      });
      await poll(true);
      await onRefresh();
    } catch (cause) { setError(formatError(cause, '重新核验失败')); }
    finally { setRechecking(''); }
  }

  const todo = missionTodo(mission, relatedActivities);
  const userRuns = relatedActivities.filter(item=>item.mission_id===missionId && !ENDED_STATUSES.has(mission.status) && item.status==='waiting' && ['approval','feedback','form','evidence'].includes(item.pause_kind||''));
  const budgetExhausted = mission.status === 'waiting' && wait?.reason === 'budget_exhausted';
  const failedTask = model.deliveries.groups.flatMap(group => missionDeliveryLeaves(group.attempts))
    .find(task => task.status === 'failed');
  const legacyCandidates = mission.tasks.map(task => ({ task, override: legacyVerificationOverrideForTask(mission, events, task) }))
    .filter(item => item.override !== null);
  const legacyRetry = legacyCandidates.find(item => canRetryWaitingVerification(mission, events, item.task));
  const cardTasks = model.tasks;
  const actualConcurrency = model.live;
  const canAct = headerFresh && !missionDeliveryUncertain(mission) && !abandonedUnknown && !nativeTakeover && !missionManualTakeoverRequired(mission);
  const needsAction = headerFresh && (todo || missionDeliveryUncertain(mission) || runtimeBlocked || (wait?.actor === 'user' && !resumeAction?.optional)) ? 1 : 0;
  const selectedTask = selection ? model.facts.get(selection.id) : undefined;
  const selectedEvent = selection?.event?.task_id === selectedTask?.task.spec.id && selection?.event?.mission_id === missionId ? selection?.event : undefined;
  const selectedRun = selectedTask?.task.attempt_run_id;
  const eventMatchesCurrentAttempt = !selectedEvent || [selectedRun, selectedTask?.task.verification_run_id]
    .some(id => id && id === selection?.runId);
  const selectedOverride = selectedTask && legacyVerificationOverrideForTask(mission, events, selectedTask.task);
  const selectedCanRecheck = !!selectedTask && !selectedEvent && canAct && selectedTask.task.verification_passed === false
    && (canRevisit || canRetryWaitingVerification(mission, events, selectedTask.task))
    && !mission.tasks.some(child => child.spec.repair_of === selectedTask.task.spec.id && child.status !== 'canceled')
    && events.some(event => event.task_id === selectedTask.task.spec.id && ['task_baseline_captured', 'verification_retry_requested'].includes(event.event_type));
  const pendingPlanChange = headerFresh && !ENDED_STATUSES.has(mission.status)
    && !nativeUnknown && !abandonedUnknown && !nativeTakeover && !missionManualTakeoverRequired(mission)
    ? missionPendingPlanChange(mission, events) : undefined;
  const uncertain = missionDeliveryUncertain(mission) || missionManualTakeoverRequired(mission);
  const responsibility = uncertain ? '由你核对原执行' : missionResponsibility(mission, relatedActivities);
  const nextAction = abandonedUnknown ? '已放弃后续编排'
    : nativeTakeover ? '已登记人工接管'
    : pendingPlanChange?.title || missionNextAction(mission, events, relatedActivities);
  const failureDetail = failedTask ? taskFailureReason(events, failedTask.spec.id) : '';
  const failedWhileWaiting = failedTask && ['failed', 'waiting'].includes(mission.status);
  const waitingReason = mission.status === 'waiting' && !uncertain ? missionWaitingReason(mission) : '';
  const failedSummary = missionFailureSummary(failureDetail);
  const actionsBlocked = !canAct || messageBusy;
  const approvalRuns = [...new Map(userRuns.filter(item => item.workflow_run_id).map(item =>
    [executionTodoId(item.workflow_run_id!, item.current_step_id || '', item.pause_kind || ''), item] as const)).values()];
  const selectedApproval = !selectedEvent && selectedTask && approvalRuns.find(item =>
    item.mission_task_id === selectedTask.task.spec.id &&
    [selectedTask.task.attempt_run_id, selectedTask.task.verification_run_id].includes(item.workflow_run_id!));
  const selectedCanResume = !selectedEvent && canAct && selectedTask && resumeAction
    && selectedTask.task.status === (resumeAction.kind === 'verification' ? 'awaiting_verification' : 'ready');
  const origin = missionOrigin(mission);
  const attentionCount = Math.max(needsAction, Number(Boolean(pendingPlanChange))) + approvalRuns.length;
  const awaitingDependencies = headerFresh && mission.status === 'active'
    ? [...model.facts.values()].filter(({ task, upstream }) => task.status === 'blocked' && upstream.length).length : 0;
  return (
    <section ref={workbenchRef} className="mission-detail mission-workbench mission-visual-workbench" data-mission-id={mission.mission_id} data-todo-id={todo?.id} data-snapshot-cursor={wait?.cursor} data-wait-reason={wait?.reason} data-wait-actor={headerFresh ? missionActionActor(mission, relatedActivities) : undefined}>
      <header className="mission-detail-head">
        <button type="button" className="btn btn-quiet mission-back" aria-label={backLabel} title={backLabel} onClick={onBack}><ArrowLeft size={17} aria-hidden="true" /></button>
        <h2>{mission.title}</h2>
        {origin && onOpenConversation && <button className="btn btn-quiet mission-origin" type="button" onClick={()=>onOpenConversation(origin)}>来源对话</button>}
        <span className={'collaboration-task-status status-' + (headerFresh ? mission.status : 'unknown')}
          data-running={headerFresh && mission.status === 'active' && Boolean(actualConcurrency)}>{headerFresh ? detailStatusLabel : '状态待核实'}</span>
        <details className="mission-more-actions" ref={actionsRef} onClick={event => { if (event.target instanceof Element && event.target.closest('button')) { event.currentTarget.open = false; event.currentTarget.querySelector('summary')?.focus({ preventScroll: true }); } }}><summary aria-label="任务操作" title="任务操作"><Ellipsis size={18} aria-hidden="true" /></summary><div className="mission-actions-menu">
          {canAct && (pendingBudget || wait?.can_increase_budget) ? <button className="btn" onClick={()=>setBudgetExtensionOpen(true)}>{pendingBudget ? '重试原增额申请' : '主动增加预算并续跑'}</button> : null}
          {canAct && mission.status==='waiting' && mission.handoff?.source_client==='scheduler-candidate' && mission.workspace.execution_mode==='native_tools' ? <>
            <button className="btn" disabled={controlling} onClick={()=>void reviewCandidateContinuation()}>审阅候选续跑授权</button>
            {continuationId ? <button className="btn" disabled={controlling} onClick={()=>void enableCandidateContinuation()}>应用已批准的候选授权</button> : null}
          </> : null}
          {canAct && !ENDED_STATUSES.has(mission.status) ? <p>续跑继续未完成任务；重核只检查同一实现。<br />重做按方案修改交付，保留历史。</p> : null}
          {canAct && mission.status==='active'?<button className="btn" disabled={controlling} onClick={()=>void controlMission('pause')}>暂停后续执行</button>:null}
          {canAct && COLLAB_ACTIVE_STATUSES.has(mission.status)?<button className="btn" disabled={controlling} onClick={()=>void controlMission('cancel')}>取消任务</button>:null}
          <button className="btn" onClick={()=>{setBusy(true);void poll(true).finally(()=>setBusy(false));}}>{busy?'刷新中':'刷新任务'}</button>
        </div></details>
      </header>
      <div className="mission-detail-hero">
        {viewTab === 'overview' && mission.objective ? <section className="mission-overview-objective" aria-label="任务目标">
          <h3 className="sr-only">任务目标</h3>
          <p>{mission.objective}</p>
        </section> : null}
        <dl className="mission-header-metrics mission-detail-progress">
          <div><dt>实际运行</dt><dd>{actualConcurrency ?? '—'}</dd></div>
          {verificationRunLive ? <div><dt>其中独立验收</dt><dd>{runningVerifications.length}</dd></div> : null}
          <div data-attention={headerFresh && attentionCount > 0}><dt>待你处理</dt><dd>{headerFresh ? attentionCount : '—'}</dd></div>
          {awaitingDependencies > 0 && <div><dt>等待依赖</dt><dd>{awaitingDependencies}</dd></div>}
          <div><dt>已验收</dt><dd>{progress.total ? progress.done + '/' + progress.total : '—'}</dd></div>
        </dl>
      </div>
      {error ? <p className="error" role="alert">{error}</p> : null}
      {snapshotError ? <p className="error" role="alert">{snapshotError}</p> : null}
      {!fresh ? <p className="mission-connection-status" role="status">{connectionFailed ? '连接中断' : '快照已过期'} · 保留上次记录，当前运行情况待核实。</p> : null}
      {notice ? <p role="status">{notice}</p> : null}
      {headerFresh && (mission.status !== 'completed' || viewTab !== 'delivery') ? <div className="mission-current-action" data-attention={Boolean(attentionCount || uncertain || mission.status === 'awaiting_confirmation' || mission.status === 'failed')}
        data-failed={mission.status === 'failed'}>
        <div role="status" aria-live="polite" aria-atomic="true"><span className="mission-current-action-label">下一步</span><strong>{nextAction}</strong>
          {pendingPlanChange ? <p>{pendingPlanChange.summary}{pendingPlanChange.description}</p>
            : nativeTakeover || abandonedUnknown ? <p>执行回执仍未知，工作区占用保留。</p>
            : <>
              {failedWhileWaiting ? <p><b>{failedTask.spec.title}</b> · {failedSummary}</p> : null}
              <p className="mission-action-context">{waitingReason && <span><b>当前</b> {waitingReason}</span>}<span><b>处理方</b> {responsibility}</span></p>
            </>}</div>
        {nativeUnknown || abandonedUnknown || nativeTakeover ? <button type="button" className="btn btn-primary" onClick={()=>setNativeAttemptOpen(true)}>{abandonedUnknown ? '查看放弃收据' : nativeTakeover ? '查看接管收据' : '审阅未知执行'}</button>
        : pendingPlanChange ? <button type="button" className="btn btn-primary" onClick={() => {
          setFocusChange({ id: pendingPlanChange.id, revision: Date.now() });
          setDetailsOpen(false);
          changeView('collaboration');
        }}>{pendingPlanChange.action}</button>
        : failedWhileWaiting ? <button className="btn btn-primary" onClick={() => { changeView('delivery'); openTask({ id: failedTask.spec.id, part: 'implementation' }); }}>查看失败原因</button>
        : mission.status==='awaiting_assignment' ? <button className="btn btn-primary" onClick={()=>setAssignmentOpen(true)}>选择协作专家</button>
        : needsPersonalCandidate ? <button className="btn btn-primary" onClick={() => setTab('plan')}>查看工作区授权</button>
        : ['draft','planned'].includes(mission.status) ? <button className="btn btn-primary" disabled={planning} onClick={()=>void generatePlan()}>{planning?'生成中':'生成执行计划'}</button>
        : mission.status==='awaiting_confirmation' ? <button className="btn btn-primary" onClick={()=>setTab('plan')}>审查计划与访问范围</button>
        : runtimeBlocked ? <button className="btn btn-primary" onClick={()=>setRuntimeWorkspaceOpen(true)}>处理命令环境</button>
        : canAct && legacyRetry ? <button className="btn btn-primary" disabled={Boolean(rechecking)} onClick={()=>void recheckTask(legacyRetry.task.spec.id, legacyRetry.task.verification_run_id, legacyRetry.override)}>{rechecking === legacyRetry.task.spec.id ? '提交中' : '确认覆盖并重试核验'}</button>
        : mission.status==='waiting' && budgetExhausted && wait?.can_increase_budget ? <button className="btn btn-primary" onClick={()=>setBudgetExtensionOpen(true)}><Plus size={14}/>{legacyCandidates.length ? '补充核验时限' : '增加预算并继续'}</button>
        : canAct && resumeAction ? <button className={resumeAction.kind === 'verification' ? 'btn btn-primary' : 'btn'} disabled={controlling} onClick={()=>void controlMission('resume')}>{resumeAction.label}</button>
        : approvalRuns.length === 1 && onOpenWorkflowRun ? <button className="btn btn-primary" onClick={() => onOpenWorkflowRun(approvalRuns[0].workflow_run_id!)}>处理执行事项</button>
        : mission.status==='completed' && viewTab !== 'delivery' ? <button className="btn" onClick={()=>changeView('delivery')}>查看交付结果</button>
        : mission.status==='failed' && viewTab !== 'timeline' ? <button className="btn" onClick={()=>changeView('timeline')}>查看失败原因</button>
        : canAct && (verificationRunLive || mission.status==='active') && progress.awaitingVerification > 0 && viewTab !== 'delivery' ? <button className="btn" onClick={()=>changeView('delivery')}>查看验收详情</button>
        : (progress.running > 0 || missionDeliveryUncertain(mission)) && viewTab !== 'timeline' ? <button className="btn" onClick={()=>changeView('timeline')}>查看执行现场</button> : null}

      </div> : null}
      {headerFresh && approvalRuns.length ? <details className="mission-detail-panel"><summary>待处理的执行事项 · {approvalRuns.length} 项</summary>{approvalRuns.map(item=><div className="task-related-execution" key={item.id} data-todo-id={executionTodoId(item.workflow_run_id || item.id, item.current_step_id || '', item.pause_kind || '')}><span>{taskTitle(mission,item.mission_task_id||'') || item.title} · {activityStatusLabel(item)}</span>{onOpenWorkflowRun&&item.workflow_run_id?<button className="btn btn-primary" onClick={()=>onOpenWorkflowRun(item.workflow_run_id!)}>处理执行事项</button>:null}</div>)}</details>:null}
      <div className="mission-workbench-nav">
        <div className="mission-workbench-tabs" role="tablist" aria-label="协作任务内容" onKeyDown={event => {
          const index = WORKBENCH_VIEWS.findIndex(item => item.id === viewTab);
          const count = WORKBENCH_VIEWS.length;
          const target = event.key === 'Home' ? 0 : event.key === 'End' ? count - 1
            : event.key === 'ArrowRight' ? (index + 1) % count : event.key === 'ArrowLeft' ? (index + count - 1) % count : -1;
          if (target < 0) return;
          event.preventDefault();
          const next = WORKBENCH_VIEWS[target].id;
          changeView(next);
          document.getElementById(tabsId + '-' + next)?.focus();
        }}>
          {WORKBENCH_VIEWS.map(({ id, label, icon: Icon }) => <button key={id} type="button" role="tab" id={tabsId + '-' + id}
            aria-controls={tabsId + '-panel-' + id} tabIndex={viewTab === id ? 0 : -1}
            aria-selected={viewTab === id} onClick={() => changeView(id)}><Icon size={15} aria-hidden="true" />{label}</button>)}
        </div>
        <button type="button" className="mission-context-tool" aria-label="任务详情" title="计划与任务设置"
          aria-expanded={detailsOpen && !selection} onClick={() => detailsOpen && !selection ? closeDetails() : setTab('overview')}><ClipboardList size={16}/></button>
      </div>
      <div className={'mission-desktop-workspace' + (detailsOpen && !narrow ? ' has-context-panel' : '')}>
      <div className="mission-workspace-main" ref={mainScroll}>
        <div className="mission-coordination-view" role="tabpanel" hidden={viewTab !== 'collaboration'} id={tabsId + '-panel-collaboration'} aria-labelledby={tabsId + '-collaboration'}>
          <MissionCoordination message={messageDraft} onMessageChange={setMessageDraft} scrollPosition={conversationScroll}
            focusChange={focusChange} mission={mission} events={events} busy={messageBusy} fresh={!actionsBlocked && !ENDED_STATUSES.has(mission.status)}
            onTask={id => { openTask({ id }); }} onSend={sendCoordinationMessage} onApply={applyCoordinationChange}
            pending={pending?.input} onCheck={()=>{setError(''); void poll(true);}}
            onRetry={()=>{if (pending) void sendCoordinationMessage(pending.input).catch(()=>{});}}
            onEdit={()=>setEditDraft(true)}
            onWithdraw={async requestId => { if (actionsBlocked) return; setMessageBusy(true);
              try { await agentApi.withdrawMissionInstruction(mission.mission_id,requestId); await poll(true); }
              catch (cause) { setError(formatError(cause,'要求未撤回')); } finally { setMessageBusy(false); }
            }} />
        </div>
        <div role="tabpanel" hidden={viewTab !== 'overview'} id={tabsId + '-panel-overview'} aria-labelledby={tabsId + '-overview'}>
          {viewTab === 'overview' && mission.status === 'completed' && scheduledDelivery ? <MissionScheduledDeliveryEvidence
            key={JSON.stringify([missionId, mission.handoff?.source_reference, resultTarget?.resultSha256])}
            missionId={missionId} occurrenceId={mission.handoff?.source_reference || ''} missionStatus={mission.status}
            expectedResultSha256={resultTarget?.resultSha256} expectedPlanSha256={mission.plan_sha256}
            progress={progress} /> : null}
          {viewTab === 'overview' ? <MissionWorkbenchOverview mission={mission} model={model} events={events} fresh={headerFresh}
            onSelect={openTask} onView={(view, taskId) => {
              changeView(view);
              if (taskId) {
                if (view === 'timeline') setTimelineTarget({ id: taskId, revision: Date.now() });
                setSelection({ id: taskId });
                setDetailsOpen(false);
                requestAnimationFrame(() => document.getElementById(tabsId + '-' + view)?.focus({ preventScroll: true }));
              }
            }} /> : null}
        </div>
        <div role="tabpanel" hidden={viewTab !== 'graph'} id={tabsId + '-panel-graph'} aria-labelledby={tabsId + '-graph'}>
          {graphVisited ? <Suspense fallback={<BusyIndicator size={16} />}><TaskGraph model={model} missionId={missionId}
            selectedId={selection?.id || ''} onSelect={openTask} narrow={narrow} visible={viewTab === 'graph'} /></Suspense> : null}
        </div>
        <div role="tabpanel" hidden={viewTab !== 'timeline'} id={tabsId + '-panel-timeline'} aria-labelledby={tabsId + '-timeline'}>
          {timelineVisited ? <MissionExecutionTimeline model={model} missionId={missionId} events={events} activities={relatedActivities}
            historyComplete={historyComplete} nativeTools={mission.workspace.execution_mode === 'native_tools'} target={timelineTarget}
            initialLane={timelineReturn?.lane} initialAllEvents={timelineReturn?.allEvents} visible={viewTab === 'timeline'} onSelect={openTask}
            onOpenRun={onOpenWorkflowRun ? (runId, lane, allEvents) => {
              missionTimelineReturn.current = { missionId, lane, allEvents, scroll: mainScroll.current?.scrollTop ?? 0 };
              onOpenWorkflowRun(runId);
            } : undefined} /> : null}
        </div>
      {viewTab==='delivery'?<div className="mission-delivery-view" role="tabpanel" id={tabsId + '-panel-delivery'} aria-labelledby={tabsId + '-delivery'}>
        {scheduledDelivery && mission.handoff ? (
          <div id={tabsId + '-publication'}><MissionScheduledDeliveryEvidence
            key={JSON.stringify([missionId, mission.handoff.source_reference])}
            missionId={missionId}
            occurrenceId={mission.handoff.source_reference}
            missionStatus={mission.status}
            expectedResultSha256={resultTarget?.resultSha256}
            expectedPlanSha256={mission.plan_sha256}
            progress={progress}
          /></div>
        ) : null}
        {resultTarget?.resultSha256 && !scheduledDelivery ? <p role="status">此任务未提供可核验的正式发布来源，无法定位请求版本。</p> : null}
        {!scheduledDelivery ? <section className="mission-detail-panel mission-handoff-verdict" aria-label="验收结论">
          <h3>验收结论</h3>
          <p><strong>{progress.total ? progress.done + '/' + progress.total + ' 组已通过独立验收' : '暂无验收记录'}</strong>
            {progress.awaitingVerification ? <span> · {progress.awaitingVerification} 项待验收</span> : null}</p>
          {failedTask ? <button type="button" className="btn btn-quiet" onClick={() => openTask({ id: failedTask.spec.id, part: 'implementation' })}>
            查看未通过项 · {failedTask.spec.title}
          </button> : null}
        </section> : null}
        {!scheduledDelivery ? <MissionWorkspaceOutputs key={JSON.stringify([missionId, mission.workspace.root, mission.plan_sha256])} mission={mission} /> : null}
        <MissionDeliveryMatrix mission={mission} model={model} events={events} hasPublicationSource={scheduledDelivery} onSelect={openTask}/>
        <MissionEvidence mission={mission} events={events} onOpenRun={onOpenWorkflowRun} targetTaskId={resultTarget?.missionTaskId} targetRevision={openAssignmentRevision}/>
        {mission.status==='completed'?<details className="mission-workflow-save mission-optional-export"><summary>保存为可复用工作流</summary><p>保存后进入“我的能力”，移除本次路径、授权与私有记录。</p><CollaborationWorkflowExportPanel mission={mission}/></details>:null}
      </div>:null}
      </div>
      {detailsOpen ? (() => {
        const content = <>
        <div className="mission-context-head"><strong id={detailId}>{selectedTask ? selectedTask.task.spec.title : '任务详情'}</strong>
          <button ref={detailClose} type="button" className="btn btn-icon mission-context-close" aria-label="关闭任务详情" title="关闭任务详情" onClick={closeDetails}><X size={16}/></button>
        </div>
        {selectedTask ? <section className="mission-secondary-panel mission-selected-task" aria-label="选中任务">
          <dl className="mission-selected-facts">
            <div><dt>状态</dt><dd>{selectedTask.label}</dd></div>
            {selectedTask.role ? <div><dt>执行角色</dt><dd>{selectedTask.role}</dd></div> : null}
            {selectedTask.upstream.length ? <div><dt>{selectedTask.task.status === 'proposed' ? '前置任务' : '未完成前置'}</dt><dd>{selectedTask.upstream.map(id => model.byId.has(id)
              ? <button key={id} type="button" className="btn btn-quiet" onClick={() => openTask({ id })}>{model.byId.get(id)!.spec.title}</button>
              : <code key={id}>{id}</code>)}</dd></div> : null}
          </dl>
          {selectedTask.task.spec.objective ? <p>{selectedTask.task.spec.objective}</p> : null}
          {selectedTask.task.status === 'failed' && !selectedEvent
            ? <p className="mission-selected-failure">{taskFailureReason(events, selectedTask.task.spec.id) || '原执行未通过，查看关联运行。'}</p> : null}
          {selectedEvent ? <details open key={selectedEvent.event_id}><summary>{eventLabel(selectedEvent)}</summary>
            <p>{selectedEvent.summary}</p>
            {selection?.runId && onOpenWorkflowRun ? <button type="button" className="btn btn-quiet" onClick={() => onOpenWorkflowRun(selection.runId!)}>查看来源运行</button> : null}
            <code>{selectedEvent.event_id} · {selectedEvent.occurred_at}</code><pre>{JSON.stringify(selectedEvent.payload, null, 2)}</pre>
          </details> : null}
          <div className="mission-task-view-links">
            {viewTab !== 'graph' ? <button type="button" className="btn" onClick={() => jumpToTaskView('graph')}>在任务图查看</button> : null}
            {viewTab !== 'timeline' ? <button type="button" className="btn" onClick={() => jumpToTaskView('timeline')}>查看时间线</button> : null}
            {viewTab !== 'delivery' ? <button type="button" className="btn" onClick={() => jumpToTaskView('delivery')}>查看交付</button> : null}
            {selectedTask.task.status === 'proposed' ? <button type="button" className="btn" onClick={() => setTab('plan')}>查看计划和权限</button> : null}
            {!selectedEvent && headerFresh && nativeUnknown && selectedTask.task.status === 'running' ? <button type="button" className="btn btn-primary" onClick={() => setNativeAttemptOpen(true)}>审阅未知执行</button> : null}
            {headerFresh && selectedApproval && onOpenWorkflowRun ? <button type="button" className="btn btn-primary"
              onClick={() => onOpenWorkflowRun(selectedApproval.workflow_run_id!)}>处理执行审批</button> : null}
            {!selectedEvent && canAct && selectedTask.live && mission.status === 'active' ? <button type="button" className="btn"
              disabled={controlling} onClick={() => void controlMission('pause')}>暂停后续派发</button> : null}
            {selectedCanResume ? <button type="button" className="btn" disabled={controlling} onClick={() => void controlMission('resume')}>{resumeAction.label}</button> : null}
            {selectedCanRecheck && selectedRun ? <button type="button" className="btn" disabled={Boolean(rechecking)}
              onClick={() => void recheckTask(selectedTask.task.spec.id, selectedTask.task.verification_run_id, selectedOverride)}>
              {selectedOverride ? '确认覆盖并重试核验' : '重新核验同一实现'}
            </button> : null}
          </div>
          {selection?.part === 'artifacts' && scheduledDelivery ? <button type="button" className="btn" onClick={() => {
            jumpToTaskView('delivery');
            requestAnimationFrame(() => document.getElementById(tabsId + '-publication')?.scrollIntoView({ block: 'nearest' }));
          }}>查看正式发布与产物</button> : null}
          {selectedTask.task.status !== 'proposed' && eventMatchesCurrentAttempt && (selection?.part || selectedEvent || selectedTask.task.attempt_run_id || selectedTask.task.evidence_refs.length) ? <MissionTaskEvidence key={JSON.stringify([selection?.id, selection?.part])}
            mission={mission} task={selectedTask.task} events={events} part={selection?.part} onOpenRun={onOpenWorkflowRun} /> : null}
        </section> : <section className="mission-secondary-panel">        <div className="mission-detail-tabs segmented-control" role="tablist" aria-label="任务详细信息">{([{id:'overview',label:'运行概况'},{id:'plan',label:'计划与授权'},{id:'experts',label:'协作专家'},{id:'activity',label:'活动记录'}] as const).map(item=><button key={item.id} role="tab" aria-selected={tab===item.id} onClick={()=>setTab(item.id)}>{item.label}</button>)}</div>
        {tab==='overview'?<>      {!['failed', 'canceled'].includes(mission.status) ? <nav className={`mission-stage-rail${liveWork ? ' is-live' : ''}`} aria-label="协作任务进度">
        {flow.map((step, index) => <div key={step.label} className={`is-${step.state}${step.state === 'current' && currentStageIsVerification && !verificationStarted ? ' is-attention' : ''}${step.state === 'current' && liveWork ? ' is-running' : ''}`} aria-current={step.state === 'current' ? 'step' : undefined}>
          <span>{index < currentFlowIndex || mission.status === 'completed' ? <CheckCircle2 size={13} /> : index + 1}</span><strong>{step.label}</strong>
          {step.state === 'current' ? <small>{currentStageIsVerification ? (verificationRunLive ? '另一位专家核验中' : verificationStarted ? '核验任务已派发' : verificationQueued ? '等待系统安排核验' : '等待任务恢复') : liveWork ? '正在处理' : '当前阶段'}</small> : null}
        </div>)}
      </nav> : null}
      <div className="mission-detail-foot"><span>计划 {mission.plan_sha256 || '尚未生成'}</span><span>快照 {wait ? `${wait.contract_version} · ${wait.cursor}` : '关联未确认'}</span></div><MissionExecutionOverview mission={mission} events={events} activities={headerFresh ? relatedActivities : []}/><MissionBudgetSummary mission={mission} events={events} historyComplete={historyComplete} now={now}/><dl className="task-facts"><div><dt>工作区</dt><dd>{mission.workspace.root || '未记录'}</dd></div><div><dt>来源</dt><dd>{clientLabel(mission.handoff?.source_client || '')}</dd></div><div><dt>当前阶段</dt><dd>{detailStageLabel}</dd></div><div><dt>更新时间</dt><dd>{new Date(mission.updated_at).toLocaleString()}</dd></div></dl></>:null}
      {tab==='plan'?<fieldset disabled={!canAct} className="mission-plan-controls" role="tabpanel" aria-label="执行计划">
      <MissionWorkspaceIdentity mission={mission} events={events} onPrepared={next => { setMission(next); void poll(true); void onRefresh(); }} />
      <MissionPermissionPanel mission={mission} events={events} onSaved={next => { setMission(next); void poll(true); void onRefresh(); }} />
      {mission.status === 'awaiting_confirmation' ? <CollaborationAuthorizationPanel
        mission={mission}
        selectedTaskIds={selectedTaskIds}
        approvedReadPaths={approvedAbsoluteReadPaths}
        approvedWritePaths={approvedAbsoluteWritePaths}
        onToggleReadPath={path => setApprovedAbsoluteReadPaths(current => togglePath(current, path))}
        onToggleWritePath={path => setApprovedAbsoluteWritePaths(current => togglePath(current, path))}
      /> : null}
      <div className="mission-detail-grid">
        <section className="mission-detail-panel mission-plan-approval"><div className="mission-detail-panel-head"><h3>计划与确认</h3><span>r{mission.plan_revision || 0}</span></div>{mission.plan_summary ? <p>{mission.plan_summary}</p> : <p className="muted">还没有执行计划，确认前不会派发写任务。</p>}{!needsPersonalCandidate && (mission.status === 'draft' || mission.status === 'planned') ? <button type="button" className="btn" disabled={planning} onClick={() => void generatePlan()}>{planning ? <BusyIndicator size={14} /> : <ShieldCheck size={14} />}{planning ? '协调中' : '生成执行计划'}</button> : null}{mission.confirmation ? <div className="mission-confirmation"><strong>已确认</strong><small>{mission.confirmation.confirmed_by} · 相对写入：{mission.confirmation.approved_paths.join('、') || '无'} · 绝对读取：{mission.confirmation.approved_absolute_read_paths.join('、') || '无'} · 绝对写入：{mission.confirmation.approved_absolute_write_paths.join('、') || '无'}</small><MissionPlanFingerprint key={mission.confirmation.plan_sha256} value={mission.confirmation.plan_sha256} /></div> : mission.plan_sha256 ? <div className="mission-confirmation is-pending"><strong>等待确认</strong><MissionPlanFingerprint key={mission.plan_sha256} value={mission.plan_sha256} /></div> : null}{mission.status === 'awaiting_confirmation' && mission.plan_sha256 ? <button type="button" className="btn btn-primary" disabled={confirming || eligibleMissionTasks(mission.proposed_tasks, approvedAbsoluteReadPaths, approvedAbsoluteWritePaths, selectedTaskIds).length === 0} onClick={() => void confirmPlan()}>{confirming ? <BusyIndicator size={14} /> : <CheckCircle2 size={14} />}{confirming ? '确认中' : '确认计划并允许派发'}</button> : null}</section>
        <section className="mission-detail-panel">
          <div className="mission-detail-panel-head">
            <h3>{mission.status === 'awaiting_confirmation' ? '待确认任务' : '执行子任务'}</h3>
            <span>{(mission.status === 'awaiting_confirmation' ? mission.proposed_tasks : mission.tasks.map(task => task.spec)).length} 项</span>
          </div>
          {mission.status === 'awaiting_confirmation' && mission.proposed_tasks.length ? (
            <div className="mission-task-list">
              {mission.proposed_tasks.map(task => (
                <div className="mission-task-row task-proposed" key={task.id}>
                  <label className="mission-task-selection">
                    <input type="checkbox" aria-label={`选择任务 ${task.title}`} checked={selectedTaskIds.includes(task.id)} onChange={() => setSelectedTaskIds(current => toggleMissionTaskSelection(mission.proposed_tasks, current, task.id))} />
                    <span>纳入计划</span>
                  </label>
                  <div>
                    <strong>{task.title}</strong>
                    <small>{task.execution.role_id || '未指派专家'} · {task.execution.executor}{task.execution.model ? ` · ${task.execution.model}` : ''}</small>
                    <TaskExecutionEditor mission={mission} task={task} onSaved={next => { setMission(next); void poll(true); void onRefresh(); }} />
                    {task.depends_on.length ? <em>依赖：{task.depends_on.map(id => taskTitle(mission, id)).join('、')}</em> : null}
                    <div className="mission-task-scope" aria-label="任务路径范围"><span>读取：{task.read_paths.length ? task.read_paths.join('、') : '未声明读取路径'}</span><span>写入：{task.write_paths.length ? task.write_paths.join('、') : '无（只读任务）'}</span></div>
                    {task.acceptance_criteria.length ? <em>验收：{task.acceptance_criteria.join('；')}</em> : null}
                    {task.required_checks.length ? <em>宿主检查：{task.required_checks.map(check => <code key={check}>{check}</code>)}</em> : null}
                  </div>
                </div>
              ))}
            </div>
          ) : mission.tasks.length ? (
            <div className="mission-task-list">
              {mission.tasks.map(task => {
                const taskVerificationLive = runningVerifications.some(current => current.spec.id === task.spec.id);
                const verificationStatus = task.status !== 'awaiting_verification' ? ''
                  : taskVerificationLive ? '独立核验进行中'
                  : resumeAction?.kind === 'verification' ? '待手动续跑核验'
                    : mission.status === 'waiting' ? '任务暂停，核验未继续'
                    : task.verification_run_id ? '核验任务已派发' : '待另一位专家核验';
                const statusHelp = task.status !== 'awaiting_verification' ? ''
                  : taskVerificationLive ? verificationExplanation
                  : resumeAction?.kind === 'verification' ? resumeAction.explanation
                    : mission.status === 'waiting' ? '后续派发已暂停；未确认关联核验仍在运行，不启动新核验。'
                    : task.verification_run_id ? '实现专家已提交结果；已派发检查与独立核验，尚需读取运行状态。'
                      : '实现已提交；系统将运行必需检查，并安排专家独立核验。';
                const legacyOverride = legacyVerificationOverrideForTask(mission, events, task);
                const retryAvailable = canRetryWaitingVerification(mission, events, task);
                return (
                  <div className={`mission-task-row task-${task.status}`} key={task.spec.id} data-mission-task-id={task.spec.id}>
                    <span className="mission-task-status">{verificationStatus || missionTaskExecutionLabel(mission, task, relatedActivities)}</span>
                    <div>
                      <strong>{task.spec.title}</strong>
                      <small>{task.spec.execution.role_id || '未指派专家'} · {task.spec.execution.executor}{task.spec.execution.model ? ` · ${task.spec.execution.model}` : ''}</small>
                      {task.spec.depends_on.length ? <em>依赖：{task.spec.depends_on.map(id => taskTitle(mission, id)).join('、')}</em> : null}
                      {statusHelp ? <em>{statusHelp}</em> : null}
                      {task.status === 'failed' ? <em>{taskFailureReason(events, task.spec.id) || '执行或核验未通过，请查看活动记录。'}</em> : null}
                      <MissionTaskEvidence mission={mission} task={task} events={events} onOpenRun={onOpenWorkflowRun}/>
                      {(canRevisit || retryAvailable) && task.verification_passed === false
                        && !mission.tasks.some(child => child.spec.repair_of === task.spec.id && child.status !== 'canceled')
                        && events.some(event => event.task_id === task.spec.id && ['task_baseline_captured', 'verification_retry_requested'].includes(event.event_type))
                        ? <button className="btn" disabled={Boolean(rechecking)} title={legacyOverride ? '本次覆盖绑定指定暂停与失败事件，只重核同一交付' : '只重跑同一实现的必需检查与独立验收，不重做实现'} onClick={()=>void recheckTask(task.spec.id, task.verification_run_id, legacyOverride)}>{rechecking === task.spec.id ? '提交中' : legacyOverride ? '确认覆盖并重试核验' : mission.status === 'waiting' ? '重试核验并继续' : '重新核验同一实现'}</button> : null}
                    </div>
                  </div>
                );
              })}
            </div>
          ) : <p className="muted">确认计划后会在这里出现实际任务；空计划不会派发 Agent。</p>}
          {canRevisit && mission.budget && mission.tasks.filter(task => task.spec.repair_of).length < mission.budget.max_repair_attempts ? <button type="button" className="btn" title="生成失败交付的重做方案，保留原实现和核验历史" disabled={followingUp} onClick={() => void generateFollowUp()}>{followingUp ? <BusyIndicator size={14} /> : <Activity size={14} />}{followingUp ? '协调中' : '生成跟进任务'}</button> : null}
        </section>
      </div>
      {canAct && mission.status === 'active' && !verificationRunLive && mission.tasks.some(task => task.status === 'running' || task.status === 'awaiting_verification') ? (
        <div className="mission-recovery-control">
          <p>{mission.tasks.some(task => task.status === 'awaiting_verification')
            ? mission.workflow?.workflow_id === 'com.himind.workflow.personal-markdown-index'
              ? '点击检查验收。通过后可在原微信会话领取 index.csv 和 summary.md。'
              : '宿主自动派发独立验收；立即检查只核对交付，不重做。'
            : '继续原运行，避免重复执行。'}</p>
          <button type="button" className="btn" disabled={dispatching} onClick={() => void dispatchNext()}>
            {dispatching ? <BusyIndicator size={14} /> : <Activity size={14} />}
            {dispatching ? '检查中' : mission.tasks.some(task => task.status === 'awaiting_verification' && task.verification_run_id) ? '继续独立验收' : mission.tasks.some(task => task.status === 'awaiting_verification') ? '立即检查验收' : '恢复/检查运行'}
          </button>
        </div>
      ) : null}

        {canAct && mission.status === 'active' && !verificationRunLive && mission.tasks.some(task => task.status === 'ready') ? <button type="button" className="btn btn-primary" disabled={dispatching} onClick={() => void dispatchNext()}>{dispatching && liveWork ? <BusyIndicator size={14} /> : <Plus size={14} />}{dispatching ? '提交派发中' : mission.scheduling ? '检查可派发任务' : '继续执行下一项'}</button> : null}
        {relatedActivities.length ? <section className="mission-detail-panel"><h3>执行尝试与重试</h3><p className="muted">子任务及其验收执行归属于本任务，不另计顶层任务。</p>{relatedActivities.map(item=><div className="task-related-execution" key={item.id}><div><strong>{taskTitle(mission,item.mission_task_id||'') || item.title}</strong><small>{item.parent_kind==='retry'?'重试':item.parent_kind==='delegate'?'委派':'执行尝试'} · {activityStatusLabel(item)||taskStatusLabel(item.status)}</small><code>{item.workflow_run_id||item.id}</code></div>{onOpenWorkflowRun&&item.workflow_run_id?<button className="btn" onClick={()=>onOpenWorkflowRun(item.workflow_run_id!)}>查看执行</button>:null}</div>)}</section>:null}
      </fieldset>:null}
      {tab==='experts'?<div role="tabpanel" aria-label="协作专家">
      {mission.workflow ? <section className="mission-detail-panel mission-assignment-summary">
        <div className="mission-detail-panel-head"><div><h3>协作专家</h3><p>{mission.assignment ? `已指派 ${mission.assignment.roles.length} 项职责` : '请选择专家及执行配置'}</p></div>
          {canAct && ['awaiting_assignment', 'planned', 'awaiting_confirmation'].includes(mission.status) ? <button type="button" className="btn btn-primary" onClick={() => setAssignmentOpen(true)}>{mission.assignment ? '调整专家指派' : '选择协作专家'}</button> : null}
        </div>
        {mission.assignment ? <ul className="mission-assignment-summary-list">{mission.assignment.roles.map(role => <li key={role.role_id}>
          <strong>{role.label || role.role_id}</strong><span>{role.expert ? `${role.expert.expert_id} · ${role.expert.expert_version}` : role.expert_selection === 'generic' ? '通用协作专家 · 未固定专门专家' : '历史指派 · 未固定专家版本'}</span>
          <small>{role.executor}{role.service_id ? ` · ${role.service_id}` : ''}{role.model ? ` · ${role.model}` : ''}</small>
        </li>)}</ul> : null}
      </section> : null}
      {!mission.workflow?<p className="muted">此历史任务未绑定协作工作流。</p>:null}</div>:null}
      {tab==='activity'?<div role="tabpanel" aria-label="活动记录">
        <button type="button" className="btn" onClick={() => { changeView('timeline'); closeDetails(); }}>打开执行时间线</button>
      </div>:null}
      </section>}
      </>;
      return narrow ? <CollaborationDialog className="mission-detail-drawer" titleId={detailId} onClose={closeDetails}>
        <div className="mission-narrow-detail">{content}</div>
      </CollaborationDialog> : <aside className="mission-workspace-aside" aria-labelledby={detailId} onKeyDown={event => {
        if (event.key === 'Escape' && !event.defaultPrevented) { event.stopPropagation(); closeDetails(); }
      }}>{content}</aside>;
      })() : null}
      </div>
      {editDraft && <MissionDraftEditor mission={mission} close={()=>setEditDraft(false)} onSaved={next=>{
        setMission(next); onMissionChanged?.(next); setNotice(next.status==='awaiting_assignment'?'需求已保存，请核对分工。':'需求已保存，请重新生成执行计划。');
        void poll(true); void onRefresh();
      }}/>}
      {headerFresh && nativeAttemptOpen ? <MissionNativeAttemptDialog key={missionId} mission={mission} onClose={() => setNativeAttemptOpen(false)} onUpdated={() => { void poll(true); void onRefresh(); }} /> : null}
      {canAct && assignmentOpen ? <CollaborationAssignmentDialog mission={mission} onClose={() => setAssignmentOpen(false)} onAssigned={next => { setMission(next); onMissionChanged?.(next); setAssignmentOpen(false); if(next.handoff?.source_client!=='agent-conversation')setTab('experts'); void poll(true); void onRefresh(); }} /> : null}
      {canAct && runtimeWorkspaceOpen ? <RuntimeWorkspaceDialog mission={mission} onClose={() => setRuntimeWorkspaceOpen(false)} onResolved={next => { setMission(next); onMissionChanged?.(next); setRuntimeWorkspaceOpen(false); void poll(true); void onRefresh(); }} /> : null}
      {canAct && budgetExtensionOpen ? <MissionBudgetExtensionDialog mission={mission} events={events} historyComplete={historyComplete} now={now} reason={wait?.budget_reason || ''} onClose={() => setBudgetExtensionOpen(false)} onUpdated={next => { setMission(next); onMissionChanged?.(next); setBudgetExtensionOpen(false); setNotice(next.status === 'waiting' ? '预算已更新；任务仍在等待，请按当前原因处理。' : '预算已更新；继续尚未完成的任务，交付结果仍需检查与独立验收。'); void poll(true); void onRefresh(); }} /> : null}

    </section>
  );
}

function MissionBudgetExtensionDialog({ mission, events, historyComplete, now, reason, onClose, onUpdated }: {
  mission: MissionView; events: MissionEvent[]; historyComplete: boolean; now: number; reason: string; onClose: () => void; onUpdated: (mission: MissionView) => void;
}) {
  const saved = pendingBudgetRequest(mission.mission_id, mission.plan_sha256);
  const [additionalRounds, setAdditionalRounds] = useState(String(saved?.additional_rounds || 0));
  const [additionalMinutes, setAdditionalMinutes] = useState(String(saved?.additional_minutes || 0));
  const [additionalRepairs, setAdditionalRepairs] = useState(String(saved?.additional_repair_attempts || 0));
  const [additionalTokens, setAdditionalTokens] = useState(saved?.additional_tokens == null ? '' : String(saved.additional_tokens));
  const [unlimitedTokens, setUnlimitedTokens] = useState(saved?.unlimited_tokens || false);
  const [additionalCost, setAdditionalCost] = useState(saved?.additional_cost == null ? '' : String(saved.additional_cost));
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState('');
  const [authorizeLegacyRecovery, setAuthorizeLegacyRecovery] = useState(Boolean(saved?.legacy_verification_override));
  const tokenLimited = mission.budget?.max_total_tokens !== null && mission.budget?.max_total_tokens !== undefined;
  const costLimited = mission.budget?.max_cost !== null && mission.budget?.max_cost !== undefined;
  const legacyOverrideCandidate = historyComplete
    ? mission.tasks.map(task => legacyVerificationOverrideForTask(mission, events, task)).find(value => value !== null) || null
    : null;
  const budgetAction = legacyBudgetExtensionAction(Boolean(legacyOverrideCandidate), authorizeLegacyRecovery);

  async function submit() {
    if (busy || !mission.budget) return;
    setBusy(true);
    setError('');
    try {
      const parseInteger = (value: string, label: string, maximum: number) => {
        const parsed = Number(value || '0');
        if (!Number.isSafeInteger(parsed) || parsed < 0 || parsed > maximum) throw new Error(`${label}必须是有效的非负整数`);
        return parsed;
      };
      if (legacyOverrideCandidate && !authorizeLegacyRecovery) {
        throw new Error('请明确授权本次覆盖旧版暂停归属缺失');
      }
      const legacyTimeOnly = Boolean(legacyOverrideCandidate);
      const rounds = legacyTimeOnly ? 0 : parseInteger(additionalRounds, '追加轮次', 4_294_967_295);
      const minutes = parseInteger(additionalMinutes, '追加时长', 525_600);
      const repairs = legacyTimeOnly ? 0 : parseInteger(additionalRepairs, '追加返工次数', 4_294_967_295);
      const tokens = legacyTimeOnly ? null : !unlimitedTokens && additionalTokens.trim() ? parseInteger(additionalTokens, '追加 Token', 9_000_000_000_000_000) : null;
      const cost = legacyTimeOnly ? null : additionalCost.trim() ? Number(additionalCost) : null;
      if (cost !== null && (!Number.isFinite(cost) || cost <= 0)) throw new Error('追加成本额度必须是大于 0 的有效数字');
      if (unlimitedTokens && tokens !== null) throw new Error('请选择追加 Token 或不限 Token');
      if (!rounds && !minutes && !repairs && !tokens && !unlimitedTokens && !cost) throw new Error('请至少增加一项预算');
      const timeOnly = rounds === 0 && minutes > 0 && repairs === 0 && tokens === null && !unlimitedTokens && cost === null;
      if (authorizeLegacyRecovery && (!legacyOverrideCandidate || !timeOnly)) {
        throw new Error('旧记录人工覆盖只允许在完整事件记录下单独增加核验时限');
      }
      const input = retainBudgetRequest(mission.mission_id, {
        expected_plan_sha256: mission.plan_sha256,
        additional_rounds: rounds,
        additional_minutes: minutes,
        additional_repair_attempts: repairs,
        additional_tokens: tokens,
        unlimited_tokens: legacyTimeOnly ? false : unlimitedTokens,
        additional_cost: cost,
        ...(authorizeLegacyRecovery && legacyOverrideCandidate ? { legacy_verification_override: legacyOverrideCandidate } : {}),
      });
      const next = await agentApi.increaseMissionBudget(mission.mission_id, input);
      clearBudgetRequest(mission.mission_id, mission.plan_sha256);
      onUpdated(next);
    } catch (cause) {
      setError(formatError(cause, '预算更新失败'));
    } finally {
      setBusy(false);
    }
  }

  return <CollaborationDialog titleId="mission-budget-title" onClose={onClose}>
    <section className="collaboration-create-dialog collaboration-budget-dialog">
      <header><div><span>{missionWait(mission)?.reason === 'budget_exhausted' ? '预算已用尽' : '主动调整本任务预算'}</span><h2 id="mission-budget-title">{legacyOverrideCandidate ? '补充核验时限' : '增加预算并继续'}</h2></div><button type="button" className="btn btn-icon" aria-label="关闭" title="关闭" onClick={onClose}><X size={16} aria-hidden="true" /></button></header>
      <p className="mission-budget-reason">{reason || '仅追加所填额度；系统复核限制与环境，可能仍需等待。'}</p>
      <MissionBudgetSummary mission={mission} events={events} historyComplete={historyComplete} now={now}/>
      {saved ? <p role="status">有待确认的增额申请，可用原参数重试。<br />改参数会新增额度，请先刷新核对上次结果。</p> : null}
      <div className="collaboration-create-fields mission-budget-fields">
        {legacyOverrideCandidate ? <label><span>追加时长（分钟）</span><input type="number" min="1" max="525600" step="1" value={additionalMinutes} onChange={event => setAdditionalMinutes(event.target.value)} /></label> : <>
        <label><span>追加派发轮次</span><input type="number" min="0" step="1" value={additionalRounds} onChange={event => setAdditionalRounds(event.target.value)} /></label>
        <label><span>追加返工次数</span><input type="number" min="0" step="1" value={additionalRepairs} onChange={event => setAdditionalRepairs(event.target.value)} /></label>
        <label><span>追加时长（分钟）</span><input type="number" min="0" max="525600" step="1" value={additionalMinutes} onChange={event => setAdditionalMinutes(event.target.value)} /></label>
        {tokenLimited ? <>
          <label><span>追加 Token</span><input type="number" min="1" step="1" value={additionalTokens} disabled={unlimitedTokens} onChange={event => setAdditionalTokens(event.target.value)} placeholder="留空表示不追加" /></label>
          <label className="mission-budget-toggle"><input type="checkbox" checked={unlimitedTokens} onChange={event => setUnlimitedTokens(event.target.checked)} /><span>移除 Token 上限</span></label>
        </> : null}
        {costLimited ? <label><span>追加成本额度</span><input type="number" min="0.000001" step="any" value={additionalCost} onChange={event => setAdditionalCost(event.target.value)} placeholder="留空表示不追加" /></label> : null}
        </>}
      </div>
      {legacyOverrideCandidate ? <>
        <label className="mission-budget-toggle"><input type="checkbox" checked={authorizeLegacyRecovery} onChange={event => setAuthorizeLegacyRecovery(event.target.checked)} /><span>我授权覆盖旧记录的暂停归属缺失，以重试同一交付核验</span></label>
        <p className="mission-budget-reason" role="status">{budgetAction.description}</p>
      </> : null}
      {error ? <p className="error" role="alert">{error}</p> : null}
      <footer><small>{legacyOverrideCandidate ? '不会重做实现或增加返工次数。' : '续跑未完成任务并复核限额；响应丢失可按原参数重试。'}</small><button type="button" className="btn btn-primary" disabled={busy || budgetAction.disabled} onClick={() => void submit()}>{busy ? <BusyIndicator size={14} /> : <Plus size={14} />}{busy ? '更新中' : budgetAction.label}</button></footer>
    </section>
  </CollaborationDialog>;
}

function mergeEvents(current: MissionEvent[], next: MissionEvent[]) {
  const byId = new Map(current.map(event => [event.event_id, event]));
  for (const event of next) byId.set(event.event_id, event);
  return [...byId.values()].sort((left, right) => left.sequence - right.sequence);
}

function CollaborationAssignmentDialog({ mission, onClose, onAssigned }: { mission: MissionView; onClose: () => void; onAssigned: (mission: MissionView) => void }) {
  const [options, setOptions] = useState<MissionAssignmentOptions | null>(null);
  const [roles, setRoles] = useState<MissionRoleAssignment[]>([]);
  const [taskRoles, setTaskRoles] = useState<Record<string, string>>({});
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState('');
  const [customize,setCustomize]=useState(false);
  const [recommended, setRecommended] = useState(true);
  const inactiveRoles = useRef(new Map<string, MissionRoleAssignment>());
  const initializedMission = useRef('');
  const [catalogRevision, setCatalogRevision] = useState(0);
  const [reloading, setReloading] = useState(true);

  useEffect(() => {
    let active = true;
    setReloading(true); setError('');
    if (initializedMission.current !== mission.mission_id) setOptions(null);
    void agentApi.missionAssignmentOptions(mission.mission_id).then(next => {
      if (!active) return;
      setOptions(next);
      if (initializedMission.current !== mission.mission_id) {
        const initial = initialAssignmentRoles(mission, next);
        setRoles(initial);
        setTaskRoles(initialTaskRoles(mission, initial));
        setRecommended(mission.assignment?.recommended ?? true);
        inactiveRoles.current.clear();
        initializedMission.current = mission.mission_id;
      }
    }).catch(cause => { if (active) setError(formatError(cause, '指派选项读取失败')); })
      .finally(() => { if (active) setReloading(false); });
    return () => { active = false; };
  }, [mission.mission_id, catalogRevision]);

  function useRecommended() {
    if (!options) return;
    setRecommended(roles.every(role => {
      const pin = options.roles.find(option => option.role_id === role.role_id)?.recommended_expert;
      return !role.expert || (role.expert.expert_id === pin?.expert_id
        && role.expert.expert_version === pin.expert_version && role.expert.expert_digest === pin.expert_digest);
    }));
    setRoles(current => current.map(role => {
      const option = options.roles.find(value => value.role_id === role.role_id);
      if (!option) return role;
      return recommendedAssignment(role, option, options);
    }));
  }

  function toggleRole(roleId: string) {
    const option = options?.roles.find(value => value.role_id === roleId);
    if (!options || !option?.optional) return;
    setRecommended(false);
    const existing = roles.find(role => role.role_id === roleId);
    if (existing) {
      inactiveRoles.current.set(roleId, existing);
      setRoles(current => current.filter(role => role.role_id !== roleId));
    } else {
      const restored = inactiveRoles.current.get(roleId) || bindExpert(recommendedRole(option, options), undefined);
      setRoles(current => [...current, restored]);
    }
  }

  async function submit() {
    if (!options || busy || reloading) return;
    const problems = roles.map(role => assignmentProblem(role, options)).filter(Boolean);
    const missingTaskRole = hasMissingTaskAssignment(mission, taskRoles, roles);
    if (problems.length) {
      setError(problems[0]);
      return;
    }
    if (missingTaskRole) {
      setError('请为每项计划任务选择已启用且有指派的职责');
      return;
    }
    setBusy(true); setError('');
    try {
      const input: MissionAssignmentInput = {
        roles: roles.map(role => ({ ...role, service_id: role.service_id.trim(), model: role.model.trim() })),
        task_roles: mission.proposed_tasks.map(task => ({ task_id: task.id, role_id: taskRoles[task.id] || '' })),
        applied_by: '本机用户', recommended,
      };
      onAssigned(await agentApi.assignMissionRoles(mission.mission_id, input));
    } catch (cause) { setError(formatError(cause, '角色指派失败')); }
    finally { setBusy(false); }
  }

  const problems = options ? roles.map(role => ({ roleId: role.role_id, message: assignmentProblem(role, options) })).filter(item => item.message) : [];
  const missingTaskRole = hasMissingTaskAssignment(mission, taskRoles, roles);

  const showRecommendation = mission.handoff?.source_client==='agent-conversation' && !customize && !mission.assignment
    && roles.length>0 && !problems.length && !missingTaskRole && !mission.proposed_tasks.length;
  return (
    <CollaborationDialog titleId="mission-assignment-title" onClose={onClose} className={showRecommendation?'mission-quick-assignment':undefined}>
      <section className="collaboration-create-dialog collaboration-assignment-dialog" aria-labelledby="mission-assignment-title" aria-busy={reloading}>
        <header>
          <div><span>{showRecommendation?'分工 → 生成计划 → 审查与确认':'需求对应的协作职责'}</span><h2 id="mission-assignment-title">选择协作专家</h2><small>{showRecommendation ? mission.title : options ? `${options.workflow_id}@${options.workflow_version}` : reloading ? '正在读取职责与推荐' : '职责目录未就绪'}</small></div>
          <button type="button" className="btn btn-icon" aria-label="关闭" title="关闭" onClick={onClose}><X size={16} aria-hidden="true" /></button>
        </header>
        {!showRecommendation && <p>核对执行配置，也可为职责选择专门专家。</p>}
        {options?.recommendation_warnings?.length ? showRecommendation ?
          <details className="mission-team-warnings">
            <summary>{options.recommendation_warnings[0]} · 查看推荐说明</summary>
            <ul>{options.recommendation_warnings.slice(1).map((warning,index)=><li key={index}>{warning}</li>)}</ul>
          </details> :
          <div role="status"><strong>推荐说明与局限</strong><ul>{options.recommendation_warnings.map((warning, index) => <li key={index}>{warning}</li>)}</ul></div> : null}
        {error ? <p className="error" role="alert">{error}</p> : null}
        {options?.executors.some(executor => executor.available && executor.reason) ? <div role="status">{options.executors.filter(executor => executor.available && executor.reason).map(executor => <p key={executor.executor}>{executor.reason}</p>)}<small>默认模型可用于普通任务；自动代码候选需固定模型。</small></div> : null}
        {options && reloading ? <p role="status"><BusyIndicator size={14} />正在重新加载目录</p> : null}
        {options && showRecommendation ? <div className="collaboration-assignment-list">
          <strong>推荐分工 · {roles.length} 个职责</strong>
          {roles.map(role=>{
            const option=options.roles.find(item=>item.role_id===role.role_id);
            const executor=options.executors.find(item=>item.executor===role.executor);
            const expert=options.experts.find(item=>item.id===role.expert?.expert_id);
            return <article className="mission-team-proposal" key={role.role_id}>
              <strong>{role.label||role.role_id} · {expert?.name||'通用协作专家'}</strong>
              <small>{option?.brief||option?.recommendation_reason}</small>
              <span>{[executor?.label||role.executor,role.runtime_instance_id,role.service_id,role.model||'默认模型'].filter(Boolean).join(' · ')}</span>
            </article>;
          })}
          <button className="btn" type="button" onClick={()=>setCustomize(true)}>调整分工</button>
        </div> : options ? <div className="collaboration-assignment-list">{options.roles.map(option => {
          const assigned = roles.find(role => role.role_id === option.role_id);
          const enabled = !!assigned;
          const value = assigned || inactiveRoles.current.get(option.role_id) || recommendedRole(option, options);
          const selectedExpert = value.expert ? options.experts.find(expert => expert.id === value.expert?.expert_id && expert.version === value.expert?.expert_version && expert.digest === value.expert?.expert_digest) : undefined;
          const selectedExpertKey = value.expert ? `${value.expert.expert_id}@${value.expert.expert_version}:${value.expert.expert_digest}` : '';
          const selectedExecutor = options.executors.find(executor => executor.executor === value.executor);
          const selectedCatalog = executionCatalog(selectedExecutor, value.runtime_instance_id);
          const instances = selectedExecutor?.instances || [];
          const services = serviceOptions(selectedExecutor, value.runtime_instance_id);
          const models = (selectedCatalog?.models || []).filter(model => model.service_id === value.service_id);
          const nativeDefault = value.executor === 'personal.codex' || value.executor.startsWith('acp.');
          const problem = enabled ? assignmentProblem(value, options) : '';
          return <article className="collaboration-assignment-role" key={option.role_id}>
            <div className="collaboration-assignment-role-heading"><strong>{option.label || option.role_id}{option.optional ? '（可选）' : ''}</strong><small>{option.brief || option.role_id}</small>{option.recommendation_reason ? <small>推荐理由：{option.recommendation_reason}</small> : <small>暂无专家推荐，请手动选择。</small>}<em className={`collaboration-assignment-availability is-${option.availability}`}>{option.availability === 'available' ? '执行配置可用' : option.unavailable_reason || '推荐配置不可用，可更换执行器'}</em>{option.optional ? <button type="button" className="btn" role="switch" aria-label={`${option.label || option.role_id}职责`} aria-checked={enabled} onClick={() => toggleRole(option.role_id)}>{enabled ? '已启用' : '未启用'}</button> : null}{problem ? <em className="collaboration-assignment-problem" role="status">{problem}</em> : null}</div>
            <label><span>专门专家（可选）</span><select aria-label={`${option.label || option.role_id}专门专家`} value={selectedExpertKey} disabled={!enabled} onChange={event => { setRecommended(false); const expert = options.experts.find(item => expertKey(item) === event.target.value); setRoles(current => current.map(role => role.role_id === option.role_id ? bindExpert(role, expert) : role)); }}><option value="">使用通用协作专家</option>{value.expert && !selectedExpert ? <option value={selectedExpertKey} disabled>所选专家已不在目录，请重新选择</option> : null}{options.experts.map(expert => <option key={expertKey(expert)} value={expertKey(expert)}>{expert.name} · {expert.version}</option>)}</select><small>{selectedExpert ? `已固定版本 · 摘要 ${selectedExpert.digest.slice(0, 12)}…` : enabled ? '负责人将结合任务提示词、工作区上下文和验收标准执行' : '启用此职责后可选择专门专家，或使用通用协作专家'}</small></label>
            <label><span>执行器 *</span><select aria-label={`${option.label || option.role_id}执行器`} value={value.executor} disabled={!enabled} onChange={event => { const executor = options.executors.find(item => item.executor === event.target.value); if (!executor) return; setRecommended(false); setRoles(current => current.map(role => role.role_id === option.role_id ? changeExecutor(role, executor) : role)); }}><option value="">请选择宿主执行器</option>{value.executor && !selectedExecutor ? <option value={value.executor} disabled>已固定：{value.executor}</option> : null}{options.executors.map(executor => <option key={executor.executor} value={executor.executor} disabled={!canChooseExecutor(executor)}>{executor.label}{canChooseExecutor(executor) ? '' : ` · ${executor.reason || '不可用'}`}</option>)}</select></label>
            <label><span>配置实例</span><select aria-label={`${option.label || option.role_id}配置实例`} value={value.runtime_instance_id ?? ''} disabled={!enabled || !selectedExecutor || (!instances.length && value.runtime_instance_id == null)} onChange={event => { setRecommended(false); setRoles(current => current.map(role => role.role_id === option.role_id ? changeRuntimeInstance(role, selectedExecutor, event.target.value) : role)); }}><option value="">使用默认配置{selectedExecutor && !selectedExecutor.available ? ' · 不可用' : ''}</option>{value.runtime_instance_id != null && !instances.some(instance => instance.runtime_instance_id === value.runtime_instance_id) ? <option value={value.runtime_instance_id} disabled>已固定：{value.runtime_instance_id} · 不在目录中</option> : null}{instances.map(instance => <option key={instance.runtime_instance_id} value={instance.runtime_instance_id} disabled={!instance.available}>{instance.label || instance.runtime_instance_id} · {instance.runtime_instance_id}{instance.available ? '' : ` · ${instance.reason || '不可用'}`}</option>)}</select><small>{value.runtime_instance_id != null ? `固定实例：${value.runtime_instance_id}；不可用时需重新选择` : '未固定实例，沿用执行器默认配置'}</small></label>
            <label><span>服务 *</span><select aria-label={`${option.label || option.role_id}服务`} value={value.service_id} disabled={!enabled || !selectedCatalog?.available || selectedCatalog.models.length === 0 || value.executor === 'personal.codex'} onChange={event => { setRecommended(false); setRoles(current => current.map(role => role.role_id === option.role_id ? changeService(role, selectedExecutor, event.target.value) : role)); }}><option value="">{value.executor === 'personal.codex' ? 'Codex 当前账号' : services.length ? '请选择服务' : '由执行器自身配置'}</option>{value.service_id && !services.some(service => service.id === value.service_id) ? <option value={value.service_id} disabled>已固定：{value.service_id}</option> : null}{services.filter(service => service.id).map(service => <option key={service.id} value={service.id}>{service.label || service.id}</option>)}</select></label>
            <label><span>模型 *</span><select aria-label={`${option.label || option.role_id}模型`} value={value.model} disabled={!enabled || !selectedCatalog?.available || selectedCatalog.models.length === 0 || (!value.service_id && value.executor !== 'personal.codex')} onChange={event => { setRecommended(false); setRoles(current => current.map(role => role.role_id === option.role_id ? { ...role, model: event.target.value } : role)); }}><option value="">{nativeDefault ? '使用客户端默认模型' : models.length ? '请选择模型' : '由执行器自身配置'}</option>{value.model && !models.some(model => model.alias === value.model) ? <option value={value.model} disabled>已固定：{value.model}</option> : null}{models.map(model => <option key={model.alias} value={model.alias}>{model.label || model.alias}</option>)}</select></label>
          </article>;
        })}</div> : reloading ? <div className="collaboration-task-loading"><BusyIndicator size={16} />正在读取职责目录</div> : <p role="status">指派目录尚未读取，可重新加载。</p>}
        {mission.proposed_tasks.length ? <div className="collaboration-task-role-map"><strong>任务与职责映射 *</strong>{mission.proposed_tasks.map(task => <label key={task.id}><span>{task.title}</span><select aria-label={`${task.title}承担专家`} value={taskRoles[task.id] || ''} onChange={event => { setRecommended(false); setTaskRoles(current => ({ ...current, [task.id]: event.target.value })); }}><option value="">请选择承担专家</option>{taskRoles[task.id] && !roles.some(role => role.role_id === taskRoles[task.id]) ? <option value={taskRoles[task.id]} disabled>原职责未启用，请重新选择</option> : null}{roles.map(role => <option key={role.role_id} value={role.role_id}>{role.label || role.role_id}</option>)}</select></label>)}</div> : null}
        {missingTaskRole ? <p className="error" role="status">请为每项计划任务选择已启用且有指派的职责。</p> : null}
        <footer className="collaboration-assignment-actions"><small>{showRecommendation?'应用分工后生成计划，确认后才会执行。':'应用指派后可继续确认计划与访问范围。'}</small>{!showRecommendation&&<><button type="button" className="btn" disabled={busy || reloading} onClick={() => setCatalogRevision(value => value + 1)}>重新加载目录</button><button type="button" className="btn" disabled={!options || busy || reloading} onClick={useRecommended}>使用推荐服务与模型</button></>}<button type="button" className="btn btn-primary" disabled={!options || busy || reloading || roles.length === 0 || problems.length > 0 || missingTaskRole} onClick={() => void submit()}>{busy ? <BusyIndicator size={14} /> : <ShieldCheck size={14} />}{busy ? '应用中' : '应用角色指派'}</button></footer>
      </section>
    </CollaborationDialog>
  );
}

function CollaborationAuthorizationPanel({ mission, selectedTaskIds, approvedReadPaths, approvedWritePaths, onToggleReadPath, onToggleWritePath }: {
  mission: MissionView;
  selectedTaskIds: string[];
  approvedReadPaths: string[];
  approvedWritePaths: string[];
  onToggleReadPath: (path: string) => void;
  onToggleWritePath: (path: string) => void;
}) {
  const choices = collectAbsolutePathChoices(mission.proposed_tasks);
  if (!choices.length) return null;

  const includedTasks = eligibleMissionTasks(mission.proposed_tasks, approvedReadPaths, approvedWritePaths, selectedTaskIds);
  const includedIds = new Set(includedTasks.map(task => task.id));
  const excludedTasks = mission.proposed_tasks.filter(task => !includedIds.has(task.id));

  return (
    <section className="mission-detail-panel mission-path-authorization" aria-labelledby="mission-path-authorization-title">
      <div className="mission-detail-panel-head">
        <div>
          <h3 id="mission-path-authorization-title">绝对路径授权</h3>
          <small>{includedTasks.length}/{mission.proposed_tasks.length} 项任务将纳入确认</small>
        </div>
        <ShieldCheck size={16} aria-hidden="true" />
      </div>
      <p>先选允许访问的路径；未授权任务不会派发。</p>
      <div className="mission-path-choice-list">
        {choices.map(choice => (
          <article className="mission-path-choice" key={choice.key}>
            <div className="mission-path-choice-info">
              <code title={choice.path}>{choice.path}</code>
              <small>{isPathWithinWorkspace(choice.path, mission.workspace.root) ? '工作区内绝对路径' : '工作区外绝对路径 · 需扩展授权'}</small>
              <small>读取：{choice.readTasks.map(task => task.title).join('、') || '无'}；写入：{choice.writeTasks.map(task => task.title).join('、') || '无'}</small>
            </div>
            <div className="mission-path-permissions">
              {choice.readTasks.length ? (
                <label>
                  <input type="checkbox" aria-label={`允许读取绝对路径 ${choice.path}`} checked={hasPath(approvedReadPaths, choice.path)} onChange={() => onToggleReadPath(choice.path)} />
                  <span>允许读取</span>
                </label>
              ) : null}
              {choice.writeTasks.length ? (
                <label>
                  <input type="checkbox" aria-label={`允许写入绝对路径 ${choice.path}`} checked={hasPath(approvedWritePaths, choice.path)} onChange={() => onToggleWritePath(choice.path)} />
                  <span>允许写入</span>
                </label>
              ) : null}
            </div>
          </article>
        ))}
      </div>
      {excludedTasks.length ? (
        <div className="mission-path-excluded" role="status">
          <strong>不会派发的任务</strong>
          <ul>{excludedTasks.map(task => <li key={task.id}><span>{task.title}</span><small>{missionTaskExclusionReason(task, includedIds, approvedReadPaths, approvedWritePaths, mission.proposed_tasks)}</small></li>)}</ul>
        </div>
      ) : <p className="mission-path-ready" role="status">当前计划任务所需的绝对路径均已授权。</p>}
    </section>
  );
}

function collectAbsolutePathChoices(tasks: MissionTaskSpec[]) {
  const choices = new Map<string, { key: string; path: string; readTasks: MissionTaskSpec[]; writeTasks: MissionTaskSpec[] }>();
  for (const task of tasks) {
    for (const [paths, kind] of [[task.read_paths, 'read'], [task.write_paths, 'write']] as const) {
      for (const path of paths.filter(isAbsoluteMissionPath)) {
        const key = missionPathKey(path);
        const choice = choices.get(key) ?? { key, path, readTasks: [], writeTasks: [] };
        const relatedTasks = kind === 'read' ? choice.readTasks : choice.writeTasks;
        if (!relatedTasks.some(item => item.id === task.id)) relatedTasks.push(task);
        choices.set(key, choice);
      }
    }
  }
  return [...choices.values()].sort((left, right) => left.path.localeCompare(right.path));
}

function eligibleMissionTasks(tasks: MissionTaskSpec[], approvedReadPaths: string[], approvedWritePaths: string[], selectedTaskIds?: string[]) {
  const selected = new Set(tasks
    .filter(task => (!selectedTaskIds || selectedTaskIds.includes(task.id)) && taskUsesAuthorizedAbsolutePaths(task, approvedReadPaths, approvedWritePaths))
    .map(task => task.id));
  let changed = true;
  while (changed) {
    changed = false;
    for (const task of tasks) {
      if (selected.has(task.id) && task.depends_on.some(dependency => !selected.has(dependency))) {
        selected.delete(task.id);
        changed = true;
      }
    }
  }
  return tasks.filter(task => selected.has(task.id));
}

function taskUsesAuthorizedAbsolutePaths(task: MissionTaskSpec, approvedReadPaths: string[], approvedWritePaths: string[]) {
  return task.read_paths.filter(isAbsoluteMissionPath).every(path => hasPath(approvedReadPaths, path))
    && task.write_paths.filter(isAbsoluteMissionPath).every(path => hasPath(approvedWritePaths, path));
}

function CollaborationWorkflowExportPanel({ mission }: { mission: MissionView }) {
  const [workflowId, setWorkflowId] = useState(`com.himind.workflow.${mission.mission_id.replace(/[^a-zA-Z0-9._-]/g, '-')}`);
  const [version, setVersion] = useState('1.0.0');
  const [name, setName] = useState(`${mission.title} 协作流程`);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState('');
  const [notice, setNotice] = useState('');
  async function exportWorkflow() {
    if (busy) return;
    setBusy(true); setError(''); setNotice('');
    try {
      const saved = await agentApi.saveMissionWorkflow(mission.mission_id, workflowId.trim(), version.trim(), name.trim(), 'start');
      setNotice(`${saved.package.name} · ${saved.package.version} 已保存到“我的能力”，创建新任务时可选择此工作流。`);
    } catch (cause) { setError(formatError(cause, '协作工作流导出失败')); }
    finally { setBusy(false); }
  }
  return <section className="mission-detail-panel collaboration-export-panel" aria-labelledby="mission-export-title">
    <div className="mission-detail-panel-head"><div><h3 id="mission-export-title">沉淀为协作工作流</h3><small>只提取已验证的角色、步骤与验收；不会发布</small></div><Download size={16} aria-hidden="true" /></div>
    <p>仅保留可复用角色、步骤和验收。</p>
    <p>本次路径、对话、运行记录与用量不会导出。</p>
    <p>保存后可在新工作区复用，每次执行重新确认访问范围。</p>
    {error ? <p className="error" role="alert">{error}</p> : null}
    {notice ? <p className="collaboration-export-notice" role="status">{notice}</p> : null}
    <div className="collaboration-export-fields">
      <label><span>工作流 ID</span><input value={workflowId} onChange={event => setWorkflowId(event.target.value)} /></label>
      <label><span>版本</span><input value={version} onChange={event => setVersion(event.target.value)} /></label>
      <label><span>名称</span><input value={name} onChange={event => setName(event.target.value)} /></label>
      <button type="button" className="btn" disabled={busy || !workflowId.trim() || !version.trim() || !name.trim()} onClick={() => void exportWorkflow()}>{busy ? <BusyIndicator size={14} /> : <Download size={14} />}{busy ? '保存中' : '保存到我的能力'}</button>
    </div>
  </section>;
}

function missionTaskExclusionReason(task: MissionTaskSpec, includedIds: Set<string>, approvedReadPaths: string[], approvedWritePaths: string[], tasks: MissionTaskSpec[]) {
  const deniedRead = task.read_paths.find(path => isAbsoluteMissionPath(path) && !hasPath(approvedReadPaths, path));
  if (deniedRead) return `未授权读取：${deniedRead}`;
  const deniedWrite = task.write_paths.find(path => isAbsoluteMissionPath(path) && !hasPath(approvedWritePaths, path));
  if (deniedWrite) return `未授权写入：${deniedWrite}`;
  const missingDependency = task.depends_on.find(id => !includedIds.has(id));
  return missingDependency ? `依赖任务未纳入：${tasks.find(item => item.id === missingDependency)?.title || missingDependency}` : '未纳入本次计划';
}

function isAbsoluteMissionPath(path: string) {
  const normalized = path.trim().replace(/\\/g, '/');
  return /^[A-Za-z]:\//.test(normalized);
}

function missionPathKey(path: string) {
  return path.trim().replace(/\\/g, '/').replace(/\/+$/, '').toLowerCase();
}

function hasPath(paths: string[], path: string) {
  const key = missionPathKey(path);
  return paths.some(item => missionPathKey(item) === key);
}

function togglePath(paths: string[], path: string) {
  return hasPath(paths, path) ? paths.filter(item => missionPathKey(item) !== missionPathKey(path)) : [...paths, path];
}

function isPathWithinWorkspace(path: string, root: string) {
  const target = missionPathKey(path);
  const base = missionPathKey(root);
  return target === base || target.startsWith(`${base}/`);
}

function toggleMissionTaskSelection(tasks: MissionTaskSpec[], current: string[], taskId: string) {
  const selected = new Set(current);
  if (selected.has(taskId)) {
    selected.delete(taskId);
    let changed = true;
    while (changed) {
      changed = false;
      for (const task of tasks) {
        if (selected.has(task.id) && task.depends_on.some(id => !selected.has(id))) {
          selected.delete(task.id);
          changed = true;
        }
      }
    }
  } else {
    const include = (id: string) => {
      if (selected.has(id)) return;
      selected.add(id);
      tasks.find(task => task.id === id)?.depends_on.forEach(include);
    };
    include(taskId);
  }
  return tasks.filter(task => selected.has(task.id)).map(task => task.id);
}
