import type { ExpertSummary, MissionAssignmentOptions, MissionExecutionBinding, MissionExecutionOption, MissionRoleAssignment, MissionRoleOption, MissionView } from '../services/agentApi';

export function expertKey(expert: { id: string; version: string; digest: string }) {
  return `${expert.id}@${expert.version}:${expert.digest}`;
}

export function bindExpert(role: MissionRoleAssignment, expert: ExpertSummary | undefined): MissionRoleAssignment {
  return {
    ...role,
    expert: expert ? { expert_id: expert.id, expert_version: expert.version, expert_digest: expert.digest } : null,
    expert_selection: expert ? 'specialized' : 'generic',
  };
}

export function recommendedRole(option: MissionRoleOption, options: MissionAssignmentOptions): MissionRoleAssignment {
  const pin = option.recommended_expert;
  const expert = pin && options.experts.find(value => value.id === pin.expert_id && value.version === pin.expert_version && value.digest === pin.expert_digest);
  const executor = options.executors.find(value => value.executor === option.recommended_executor);
  const model = executor?.models.find(value => value.alias === option.recommended_model && value.service_id === option.recommended_service_id);
  return bindExpert({
    role_id: option.role_id, label: option.label, executor: option.recommended_executor,
    service_id: model?.service_id || '', model: model?.alias || '',
  }, expert || undefined);
}

export function initialAssignmentRoles(mission: MissionView, options: MissionAssignmentOptions): MissionRoleAssignment[] {
  const referenced = new Set(mission.proposed_tasks.map(task =>
    mission.assignment?.task_roles.find(mapping => mapping.task_id === task.id)?.role_id || task.execution.role_id));
  return options.roles.flatMap(option => {
    const existing = mission.assignment?.roles.find(role => role.role_id === option.role_id);
    if (existing) return [{
      ...existing,
      label: option.label,
      expert_selection: existing.expert_selection ?? (existing.expert ? 'specialized' : 'generic'),
    }];
    const role = recommendedRole(option, options);
    // An omitted optional role in a saved assignment is a deliberate choice.
    if (option.optional && !referenced.has(option.role_id) && (mission.assignment || !role.expert)) return [];
    return [bindExpert(role, undefined)];
  });
}

export function initialTaskRoles(mission: MissionView, roles: MissionRoleAssignment[]): Record<string, string> {
  const fallback = roles.find(role => role.expert)?.role_id || roles[0]?.role_id || '';
  return Object.fromEntries(mission.proposed_tasks.map(task => [task.id,
    mission.assignment?.task_roles.find(mapping => mapping.task_id === task.id)?.role_id || task.execution.role_id || fallback]));
}

export function hasMissingTaskAssignment(mission: MissionView, taskRoles: Record<string, string>, roles: MissionRoleAssignment[]): boolean {
  return mission.proposed_tasks.some(task => !roles.some(role => role.role_id === taskRoles[task.id]));
}

export function executionCatalog(executor: MissionExecutionOption | undefined, instanceId?: string | null) {
  return instanceId == null ? executor : executor?.instances?.find(instance => instance.runtime_instance_id === instanceId);
}

export function canChooseExecutor(executor: MissionExecutionOption) {
  return executor.available || !!executor.instances?.some(instance => instance.available);
}

export function serviceOptions(executor: MissionExecutionOption | undefined, instanceId?: string | null) {
  return [...new Map((executionCatalog(executor, instanceId)?.models || []).map(model => [model.service_id, { id: model.service_id, label: model.service_label }])).values()];
}

export function changeExecutor(role: MissionRoleAssignment, executor: MissionExecutionOption): MissionRoleAssignment {
  if (role.executor === executor.executor) return role;
  const { runtime_instance_id: _instance, ...unbound } = role;
  const first = executor.models[0];
  return { ...unbound, executor: executor.executor, service_id: first?.service_id || '', model: first?.alias || '' };
}

export function changeRuntimeInstance(role: MissionRoleAssignment, executor: MissionExecutionOption | undefined, instanceId: string): MissionRoleAssignment {
  const requested = instanceId || undefined;
  if ((role.runtime_instance_id ?? undefined) === requested) return role;
  const { runtime_instance_id: _instance, ...unbound } = role;
  const first = executionCatalog(executor, requested)?.models[0];
  return { ...unbound, ...(requested ? { runtime_instance_id: requested } : {}), service_id: first?.service_id || '', model: first?.alias || '' };
}

export function recommendedAssignment(role: MissionRoleAssignment, option: MissionRoleOption, options: MissionAssignmentOptions): MissionRoleAssignment {
  const defaults = recommendedRole(option, options);
  const { runtime_instance_id: _instance, ...unbound } = role;
  return { ...unbound, executor: defaults.executor, service_id: defaults.service_id, model: defaults.model };
}

export function taskExecutionForRole(role: MissionRoleAssignment): MissionExecutionBinding {
  return { role_id: role.role_id, executor: role.executor, ...(role.runtime_instance_id == null ? {} : { runtime_instance_id: role.runtime_instance_id }), service_id: role.service_id, model: role.model, expert: role.expert };
}

export function changeService(role: MissionRoleAssignment, executor: MissionExecutionOption | undefined, serviceId: string): MissionRoleAssignment {
  if (role.service_id === serviceId) return role;
  return { ...role, service_id: serviceId, model: executionCatalog(executor, role.runtime_instance_id)?.models.find(model => model.service_id === serviceId)?.alias || '' };
}

export function assignmentProblem(role: MissionRoleAssignment, options: MissionAssignmentOptions): string {
  const pin = role.expert;
  if ((role.expert_selection === 'generic' && pin) || (role.expert_selection === 'specialized' && !pin)) return '专家选择记录与固定版本不一致，请重新选择';
  if (pin && !options.experts.some(expert => expert.id === pin.expert_id && expert.version === pin.expert_version && expert.digest === pin.expert_digest)) return '所选专家不在当前目录，请重新加载或改用通用专家';
  const executor = options.executors.find(option => option.executor === role.executor);
  const selected = executionCatalog(executor, role.runtime_instance_id);
  if (executor && role.runtime_instance_id != null && !selected) return '所选执行器配置不在当前目录中，请重新加载或重新选择';
  if (!selected?.available) return selected?.reason || '所选执行器不可用';
  if ((role.executor === 'personal.codex' || role.executor.startsWith('acp.')) && !role.model && !role.service_id) return '';
  if (role.executor === 'personal.codex' && selected.models.length === 0 && selected.reason) return selected.reason;
  if ((role.executor === 'himind.builtin' || selected.models.length > 0) && !selected.models.some(model => model.alias === role.model && model.service_id === role.service_id)) return '请选择可用服务与模型';
  if (selected.models.length === 0 && (role.model || role.service_id)) return '该执行器不接受服务或模型覆盖';
  return '';
}
