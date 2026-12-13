import type { ConfirmOptions } from '../components/ConfirmDialog';
import { agentApi } from '../services/agentApi';
import { clientLabel } from '../utils/clientLabels';

export async function updateAIClient(
  target: string,
  confirm: (options: ConfirmOptions) => Promise<boolean>,
  expectedService?: string,
) {
  const plan = await agentApi.planAIClientSync(target);
  if (expectedService && plan.service !== expectedService) {
    return { blocked: true, message: '绑定来源已变更，请在工具接入查看当前来源。' } as const;
  }
  if (plan.blocked || !plan.desired_revision) {
    return { blocked: true, message: plan.detail || '无法读取同步计划，请检查客户端绑定。' } as const;
  }
  const drifted = plan.sync_state === 'conflict';
  if (drifted) {
    if (!plan.drift_detail) return { blocked: true, message: '无法读取外部修改的差异，请检查客户端配置。' } as const;
    const accepted = await confirm({
      title: '覆盖 ' + clientLabel(target) + ' 的外部修改？',
      description: plan.drift_detail,
      confirmText: '确认差异并覆盖更新',
    });
    if (!accepted) return;
  }
  return { result: await agentApi.syncAIClient(target, plan.desired_revision, drifted) } as const;
}
