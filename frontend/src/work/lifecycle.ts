/** Presentation only. Source states remain available on every work item. */
export type WorkLifecycle = 'draft' | 'ready' | 'queued' | 'running' | 'waiting' | 'ended' | 'unknown';
const ended = new Set(['completed', 'succeeded', 'success', 'done', 'finished', 'failed', 'canceled', 'cancelled']);
export function workLifecycle(status: string): WorkLifecycle {
  if (ended.has(status)) return 'ended';
  if (['running', 'executing', 'in_progress', 'canceling', 'cancelling', 'stopping', 'verifying'].includes(status)) return 'running';
  if (['waiting', 'paused', 'blocked', 'awaiting_approval', 'needs_input'].includes(status)) return 'waiting';
  if (['queued', 'dispatching', 'starting'].includes(status)) return 'queued';
  if (status === 'draft') return 'draft';
  if (['pending', 'planned', 'confirmed', 'created', 'awaiting_assignment', 'awaiting_confirmation'].includes(status)) return 'ready';
  return 'unknown';
}
export const workLifecycleLabels: Record<WorkLifecycle, string> = {
  draft: '草稿', ready: '待启动', queued: '排队中', running: '执行中', waiting: '等待中', ended: '已结束', unknown: '未记录状态',
};
