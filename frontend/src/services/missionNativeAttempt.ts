import type { MissionEvent, MissionView } from '../services/agentApi';

export type NativeEvidence = {
  schema_version: string; observed_through_sequence: number; native_thread_id: string | null;
  terminal_observation: string; terminal_event_count: number; unfinished_command_count: number;
  automatic_retry_allowed: boolean; native_stop_proven: boolean; business_completion_proven: boolean;
};
export type NativeExecutorEvent = {
  sequence: number; observed_at: string;
  observation: { event_kind: string; item_kind: string | null; status: string | null; native_item_id: string | null; exit_code: number | null };
};
export type NativeExecutorEvents = {
  schema_version: string; mission_id: string; run_id: string; executor_identity: string; observation_only: boolean;
  page: { events: NativeExecutorEvent[]; evidence: NativeEvidence | null; after_sequence: number; next_sequence: number; last_sequence: number; has_more: boolean };
};
const eventLabels: Record<string, string> = { 'thread.started': '原生会话已建立', 'session.started': '原生会话已建立', 'turn.started': '原生轮次已开始', 'prompt.dispatch_started': '原生请求开始派发', 'prompt.failed': '观察到请求失败', 'prompt.completed': '观察到请求结束', 'item.started': '操作已开始', 'item.updated': '操作记录更新', 'item.completed': '操作已结束', 'turn.completed': '观察到轮次结束', 'turn.failed': '观察到轮次失败', error: '执行器错误', other: '其他原生事件' };
const itemLabels: Record<string, string> = { command_execution: '命令', file_change: '文件变更', agent_message: '回答', reasoning: '分析', mcp_tool_call: '工具调用', web_search: '网络搜索', todo_list: '任务清单', error: '错误', other: '其他操作' };

export function nativeObservationLabel(observation: NativeExecutorEvent['observation']) {
  const event = eventLabels[observation.event_kind] || '其他原生事件';
  const item = observation.item_kind ? itemLabels[observation.item_kind] || '其他操作' : '';
  return item ? event + ' · ' + item : event;
}

export type NativeAbandonRequest = {
  schema_version: 'mission.attempt.abandon.v1'; mission_id: string; request_id: string;
  expected_plan_revision: number; expected_plan_sha256: string; task_id: string; run_id: string; step_id: string; attempt: number;
  expected_native_thread_id: string; expected_observed_through_sequence: number;
  acknowledge_delivery_unknown: true; acknowledge_native_stop_unproven: true;
  acknowledge_no_automatic_retry: true; acknowledge_workspace_claim_retained: true; reason: string;
};
export type NativeTakeoverRequest = Omit<NativeAbandonRequest, 'schema_version'> & { schema_version: 'mission.attempt.takeover.v2' };
export type NativeDispositionRequest = NativeAbandonRequest | NativeTakeoverRequest;
export type NativeAbandonOutcome = {
  status: 'recorded' | 'not_recorded'; disposition: MissionEvent | null; error?: string;
};

/** Presentation eligibility is conservative. The core rechecks every identity
 * under its dispatch lock after the separate formal approval. */
export function reviewedNativeAttempt(mission: MissionView, read: NativeExecutorEvents | null) {
  const wait = mission.effective_wait;
  if (!read || read.schema_version !== 'mission_executor_events.v1' || read.observation_only !== true
      || read.mission_id !== mission.mission_id || mission.workspace.execution_mode !== 'native_tools'
      || !['active', 'waiting'].includes(mission.status) || !mission.plan_sha256
      || wait?.contract_version !== 'mission.wait.v1' || wait.plan_sha256 !== mission.plan_sha256
      || wait.reason !== 'executor_reconciliation_required' || wait.can_resume !== false
      || mission.confirmation?.plan_sha256 !== mission.plan_sha256) return null;
  const tasks = mission.tasks.filter(task => ['running', 'awaiting_verification'].includes(task.status));
  if (tasks.length !== 1) return null;
  const task = tasks[0];
  const evidence = read.page.evidence;
  const prefix = read.run_id + ':' + task.spec.id + ':';
  if (task.status !== 'running' || task.spec.execution.executor !== 'personal.codex'
      || task.attempt_run_id !== read.run_id || task.verification_run_id || task.verification_passed != null
      || !read.executor_identity.startsWith(prefix)) return null;
  const suffix = read.executor_identity.slice(prefix.length);
  const attempt = Number(suffix);
  if (!/^[1-9][0-9]*$/.test(suffix) || !Number.isSafeInteger(attempt) || attempt > 4294967295
      || !evidence || evidence.schema_version !== 'codex_native_evidence.v1'
      || !evidence.native_thread_id || !/^[A-Za-z0-9_:.\/-]{1,512}$/.test(evidence.native_thread_id)
      || !Number.isSafeInteger(evidence.observed_through_sequence) || evidence.observed_through_sequence < 1
      || evidence.observed_through_sequence > 20000 || evidence.observed_through_sequence !== read.page.last_sequence
      || evidence.terminal_observation !== 'not_observed' || evidence.terminal_event_count !== 0
      || evidence.automatic_retry_allowed !== false || evidence.native_stop_proven !== false
      || evidence.business_completion_proven !== false) return null;
  return { mission_id: mission.mission_id, expected_plan_revision: mission.plan_revision,
    expected_plan_sha256: mission.plan_sha256, task_id: task.spec.id, run_id: read.run_id,
    step_id: task.spec.id, attempt, expected_native_thread_id: evidence.native_thread_id,
    expected_observed_through_sequence: evidence.observed_through_sequence };
}

export function nativeAbandonReceipt(event: MissionEvent | null, missionId: string) {
  if (event?.mission_id !== missionId || event.event_type !== 'mission_attempt_abandoned') return null;
  const payload = event.payload;
  if (payload.delivery_state !== 'unknown' || payload.native_stop_proven !== false
      || payload.business_completion_proven !== false || payload.automatic_retry_allowed !== false
      || payload.workspace_claim_retained !== true) return null;
  return event;
}

// The legacy key is intentionally shared: an existing unknown abandonment and a
// new takeover must never become two separately dispatchable requests.
const pendingKey = (missionId: string) => 'himind.native-abandon.v1:' + missionId;
const requestFields = ['schema_version', 'mission_id', 'request_id', 'expected_plan_revision',
  'expected_plan_sha256', 'task_id', 'run_id', 'step_id', 'attempt', 'expected_native_thread_id',
  'expected_observed_through_sequence', 'acknowledge_delivery_unknown', 'acknowledge_native_stop_unproven',
  'acknowledge_no_automatic_retry', 'acknowledge_workspace_claim_retained', 'reason'] as const;

function validRequest(value: unknown, missionId: string): value is NativeDispositionRequest {
  if (!value || typeof value !== 'object') return false;
  const request = value as Record<string, unknown>;
  const id = (key: string) => typeof request[key] === 'string' && /^[A-Za-z0-9_:.\/-]{1,160}$/.test(request[key] as string);
  return Object.keys(request).length === requestFields.length && requestFields.every(key => key in request)
    && ['mission.attempt.abandon.v1', 'mission.attempt.takeover.v2'].includes(request.schema_version as string)
    && request.mission_id === missionId && ['mission_id', 'request_id', 'task_id', 'run_id', 'step_id'].every(id)
    && Number.isSafeInteger(request.expected_plan_revision) && Number(request.expected_plan_revision) > 0
    && typeof request.expected_plan_sha256 === 'string' && /^[a-fA-F0-9]{64}$/.test(request.expected_plan_sha256)
    && Number.isSafeInteger(request.attempt) && Number(request.attempt) > 0 && Number(request.attempt) <= 4294967295
    && typeof request.expected_native_thread_id === 'string' && /^[A-Za-z0-9_:.\/-]{1,512}$/.test(request.expected_native_thread_id)
    && Number.isSafeInteger(request.expected_observed_through_sequence)
    && Number(request.expected_observed_through_sequence) > 0 && Number(request.expected_observed_through_sequence) <= 20000
    && ['acknowledge_delivery_unknown', 'acknowledge_native_stop_unproven', 'acknowledge_no_automatic_retry', 'acknowledge_workspace_claim_retained'].every(key => request[key] === true)
    && typeof request.reason === 'string' && Boolean(request.reason.trim()) && new TextEncoder().encode(request.reason).length <= 2000;
}

export function sameNativeDisposition(left: NativeDispositionRequest, right: NativeDispositionRequest) {
  return requestFields.every(key => left[key] === right[key]);
}

export function nativeTakeoverReceipt(event: MissionEvent | null, missionId: string) {
  if (event?.mission_id !== missionId || event.event_type !== 'mission_attempt_takeover_recorded') return null;
  const payload = event.payload;
  if (payload.delivery_state !== 'unknown' || payload.native_stop_proven !== false
      || payload.business_completion_proven !== false || payload.automatic_retry_allowed !== false
      || payload.workspace_claim_retained !== true || !validRequest(payload.request, missionId)
      || payload.request.schema_version !== 'mission.attempt.takeover.v2' || event.task_id !== payload.request.task_id) return null;
  return event;
}

export function nativeDispositionReceipt(event: MissionEvent | null, missionId: string, expected?: NativeDispositionRequest) {
  const decision = nativeAbandonReceipt(event, missionId) || nativeTakeoverReceipt(event, missionId);
  if (!decision || !validRequest(decision.payload.request, missionId)) return null;
  const request = decision.payload.request;
  if (decision.task_id !== request.task_id || (decision.event_type === 'mission_attempt_abandoned') !== (request.schema_version === 'mission.attempt.abandon.v1')
      || (expected && !sameNativeDisposition(request, expected))) return null;
  return decision;
}

/** Save before sending. Missing acknowledgement never permits replacement or
 * automatic replay, including reloads and switching the selected disposition. */
export function retainNativeDisposition(request: NativeDispositionRequest) {
  if (!validRequest(request, request.mission_id)) throw new Error('处置请求无效，未提交审批。');
  const existing = pendingNativeDisposition(request.mission_id);
  if (existing && !sameNativeDisposition(existing, request)) throw new Error('原处置请求待核对，禁止覆盖或重复提交。');
  localStorage.setItem(pendingKey(request.mission_id), JSON.stringify(request));
}
export function pendingNativeDisposition(missionId: string): NativeDispositionRequest | null {
  const raw = localStorage.getItem(pendingKey(missionId));
  if (!raw) return null;
  const value: unknown = JSON.parse(raw);
  if (!validRequest(value, missionId)) throw new Error('原处置请求无法读取，请保留记录并核对任务活动。');
  return value;
}
export function clearNativeDisposition(missionId: string) { localStorage.removeItem(pendingKey(missionId)); }
// Compatibility names retain the same storage and uncertainty rules.
export const retainNativeAbandon = retainNativeDisposition;
export const pendingNativeAbandon = pendingNativeDisposition;
export const clearNativeAbandon = clearNativeDisposition;
