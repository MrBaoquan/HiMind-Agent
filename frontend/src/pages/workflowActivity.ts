import type { WorkflowCenterSnapshot } from '../services/agentApi';

type WorkflowItem = WorkflowCenterSnapshot['runs'][number];
export function workflowActivity(runs: WorkflowItem[]) {
  const pending = runs.filter(item => ['running', 'waiting', 'queued'].includes(item.run.status));
  const primary = pending.find(item => item.run.status === 'running')
    || pending.find(item => item.run.status === 'waiting') || pending[0];
  const runningCount = pending.filter(item => item.run.status === 'running').length;
  if (!primary) return { runningCount, summary: null };
  const status = primary.run.status as 'queued' | 'running' | 'waiting';
  const uncertain = status === 'waiting' && primary.run.error.startsWith('MISSION_EXECUTOR_DELIVERY_UNCERTAIN');
  const stage = uncertain ? '执行回执待核对'
    : status === 'queued' ? '等待执行'
    : status === 'waiting' ? (['approval', 'feedback', 'form', 'evidence'].includes(primary.interaction_request?.kind || primary.waiting_kind)
      ? '等待你的处理' : '等待外部状态')
    : primary.current_step_title || primary.business_stage || '运行中';
  return { runningCount, summary: {
    title: `工作流 · ${primary.workflow_name || primary.workflow_id || '本机运行'}`,
    runId: primary.run.run_id, status, stage, startedAt: primary.run.created_at,
    count: pending.length,
  } };
}
