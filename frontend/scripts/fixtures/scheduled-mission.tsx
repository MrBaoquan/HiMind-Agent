// Browser-only fixture; never evidence of production execution.
import { createRoot } from 'react-dom/client';
import '../../styles.css';
import '../../src/themes/index.css';
import { SchedulesPage } from '../../src/pages/SchedulesPage';
import type { Schedule, MissionScheduleOccurrence } from '../../src/services/agentApi';
import type { ScheduleAuthorization } from '../../src/services/scheduleAuthorization';

const plans: Schedule[] = [];
const occurrences: MissionScheduleOccurrence[] = [];
const requests: string[] = [];
const query = new URLSearchParams(location.search);
if (query.has('timing')) {
  document.documentElement.dataset.visualStyle = 'himind';
  document.documentElement.dataset.density = 'comfortable';
}
if (query.has('missing-workflow')) {
  plans.push({ id: 'fixture-missing-workflow-plan', name: '已有工作流计划', kind: 'workflow', target_id: 'workflow-removed-from-catalog', input: {}, cron: '0 9 * * *', enabled: true, created_at: '1000', updated_at: '1000', next_run_at: '2000', last_run_at: '', last_run_id: '', last_status: '', last_error: '' });
  sessionStorage.setItem('fixture-schedule-writes', '0');
  sessionStorage.setItem('fixture-workflow-reloads', '0');
}
if (query.has('failure-presentation')) {
  plans.push({ id: 'failure-plan', name: 'AI 工作流计划', kind: 'workflow', target_id: 'fixture-workflow', input: {}, cron: '0 9 * * *', enabled: true, created_at: '1000', updated_at: '1000', next_run_at: '2000', last_run_at: '1500', last_run_id: 'failed-run', last_status: 'failed', last_error: 'AI Service rejected inference (HTTP 401)' });
}
if (query.has('ui-polish')) {
  plans.push({
    id: 'fixture-schedule', name: '开源热榜日报 · ' + '长中文标题'.repeat(10), kind: 'workflow', target_id: 'fixture-workflow',
    input: { workspace_root: 'C:/fixtures/' + 'very-long-workspace-'.repeat(12) }, cron: '0 9 * * *', enabled: true,
    created_at: '1000', updated_at: '1000', next_run_at: '2000', last_run_at: '1500', last_run_id: 'fixture-failed-run', last_status: 'failed',
    last_error: 'plugin capability tech-radar.collect failed: ' + JSON.stringify({ code: -32000, message: '本次没有采集到任何仓库，请检查主题或稍后重试。' }),
  });
}
if (!query.has('ui-polish')) Object.assign(window, { __TAURI_INTERNALS__: { invoke: async (command: string) => {
  if (command !== 'plugin:personal-im|pairing') throw new Error(`Unexpected fixture IPC ${command}`);
  return { instances: [
    { instance_id: 'fixture-weixin-device', generation: 2, active: true, sender_verified: true },
    { instance_id: 'fixture-disabled-device', generation: 1, active: false, sender_verified: true },
  ] };
} } });
let registryAttempts = 0;
let triggerAttempts = 0;
let authorization: ScheduleAuthorization | null = null;
const historyControl = { initialFailures: 0, olderFailures: 0, revokeFailures: 0 };
(window as unknown as { fixtureHistory: typeof historyControl }).fixtureHistory = historyControl;
if (query.has('auth-template')) {
  const native = query.has('legacy-plan') ? {} : { execution_mode: 'native_tools', permission_mode: 'workspace_write' };
  plans.push({ id: 'candidate-plan', name: '定时优化项目', kind: 'mission', target_id: 'workspace', input: { project_id: 'project', title: '改善列表', objective: '优化项目列表反馈', acceptance_criteria: ['交付代码候选'], approval_policy: 'human_confirm', ...native }, cron: '0 8 * * *', enabled: true, mission_workspace_root: 'C:/fixture/HiMind-Agent', created_at: '1000', updated_at: '1000', next_run_at: '2000', last_run_at: '', last_run_id: '', last_status: '', last_error: '' });
  occurrences.push({ cursor: 1, id: 'manual-template', trigger: 'manual', recorded_at: 1000, scheduled_at: null, covered_until: null, status: 'created', mission_id: 'confirmed-template', mission_status: 'completed' });
  if (query.has('overlap')) occurrences.unshift({cursor:2,id:'overlap',trigger:'automatic',recorded_at:1100,scheduled_at:1100,covered_until:null,status:'skipped',error:'同一源工作区的计划仍在生成代码候选，本次已跳过；下次按计划重试'});
}
if (query.has('custom-period')) plans[0].cron = '15 8,14 * 3,6 *';
if (query.has('locked-input')) {
  const input = plans[0].input;
  input.execution_mode = 'native_tools';
  input.permission_mode = 'full_access';
  input.approval_policy = 'preauthorized';
  input.authorization = { id: 'existing-contract', revision: 2, policy_sha256: 'f'.repeat(64) };
  sessionStorage.setItem('fixture-original-input', JSON.stringify(input));
}
if (query.has('legacy-contract')) {
  authorization = {
    reference: { id: 'legacy-contract', revision: 1, policy_sha256: 'e'.repeat(64) },
    status: 'active', approval_id: 'legacy-approval', used_occurrences: 0, created_at: 1000,
    policy: {
      schema_version: 'scheduled_candidate_policy.v1', title: '改善列表', objective: '优化项目列表反馈',
      source_root: 'C:/fixture/HiMind-Agent', read_paths: ['.'], write_paths: ['frontend/src'], roles: [],
      budget: { max_rounds: 8, max_minutes: 30, max_repair_attempts: 0, max_total_tokens: 100000, max_cost: null },
      expires_at: 2000, max_occurrences: 3, max_tasks: 4,
    },
  };
}
(window as unknown as { fixtureApproval: () => void }).fixtureApproval = () => { if (authorization) authorization.status = 'active'; };

createRoot(document.getElementById('root')!).render(
  <div className="app-shell"><main className="main-content">
    <SchedulesPage
      snapshot={query.has('missing-workflow') ? { workflows: [], runs: [], library_issues: [] } as unknown as WorkflowCenterSnapshot : null}
      skills={[]}
      onRefreshWorkflows={() => { if (query.has('missing-workflow')) sessionStorage.setItem('fixture-workflow-reloads', String(Number(sessionStorage.getItem('fixture-workflow-reloads')) + 1)); }}
      onLoadSchedules={async () => {
        if (query.has('store-error')) throw new Error('定时计划文件损坏，调度已暂停。');
        return { schedules: [...plans], target_kinds: ['workflow', 'skill', 'mission'], now: '1000', store_path: 'fixture', timezone: '+0800' };
      }}
      onLoadWorkspaceRegistry={async () => {
        if (query.has('registry-error') && registryAttempts++ === 0) throw new Error('unavailable');
        return { projects: query.has('empty') ? [] : [{ id: 'project', name: '测试项目' }], tree: [], workspaces: [{ id: 'workspace', project_id: 'project', path: 'C:/fixture/HiMind-Agent', role: 'root', source: 'fixture', confidence: 'verified', created_at: '1000' }], updated_at: '1000' };
      }}
      onSaveSchedule={async input => {
        if (query.has('missing-workflow')) sessionStorage.setItem('fixture-schedule-writes', String(Number(sessionStorage.getItem('fixture-schedule-writes')) + 1));
        if (query.has('legacy-plan')) {
          const old = plans[0];
          const sameInput = JSON.stringify(input.input) === JSON.stringify(old.input);
          if (input.input?.execution_mode !== 'native_tools'
            && (input.enabled !== false || input.name !== old.name || input.cron !== old.cron
              || input.target_id !== old.target_id || !sameInput)) {
            throw new Error('旧计划只允许原样停用');
          }
        }
        const plan = { ...input, id: input.id!, input: input.input || {}, name: input.name || '', cron: input.cron, enabled: input.enabled ?? true, mission_workspace_root: 'C:/fixture/HiMind-Agent', next_run_at: '2000', created_at: '1000', updated_at: '1000', last_run_at: '', last_run_id: '', last_error: '', last_status: '' } as Schedule;
        const index = plans.findIndex(item => item.id === plan.id);
        if (index >= 0) plans[index] = plan; else plans.push(plan);
        sessionStorage.setItem('fixture-plans', JSON.stringify(plans));
        return plan.id;
      }}
      onDeleteSchedule={async id => { plans.splice(plans.findIndex(plan => plan.id === id), 1); }}
      onLoadScheduleAuthorization={async () => structuredClone(authorization)}
      onRequestScheduleAuthorization={async input => {
        if (query.has('template-history') && input.template_mission_id !== 'confirmed-template') throw new Error('任务尚未确认团队和计划，请先在协作任务中确认。');
        sessionStorage.setItem('fixture-authorization-request', JSON.stringify(input));
        authorization = { reference: { id: 'auth-fixture', revision: 1, policy_sha256: 'a'.repeat(64) }, status: 'awaiting_approval', approval_id: 'approval-fixture', used_occurrences: 0, created_at: 1000,
          policy: { ...input, schema_version: input.contract_version, budget: { ...input.budget, max_cost: null }, title: '改善列表', objective: '优化项目列表反馈', source_root: 'C:/fixture/HiMind-Agent', roles: [{ role_id: 'implementer', label: '实现', executor: 'personal.codex', model: 'cli:codex:fixture', expert: { expert_id: 'expert', expert_version: '1.0.0' } }] } };
        return structuredClone(authorization);
      }}
      onEnableScheduleAuthorization={async () => {
        if (!authorization || authorization.status !== 'active') throw new Error('尚未由用户批准');
        plans[0].input.approval_policy = 'preauthorized'; plans[0].input.authorization = authorization.reference;
        return structuredClone(authorization);
      }}
      onRevokeScheduleAuthorization={async () => {
        if (historyControl.revokeFailures > 0) { historyControl.revokeFailures--; throw new Error('无法撤销预授权。'); }
        if (authorization) authorization.status = 'revoked';
      }}
      onOpenApprovals={() => sessionStorage.setItem('fixture-approvals-opened', 'true')}
      onLoadMissionHistory={async (_id, before) => {
        if (!query.has('template-history')) return { occurrences: [...occurrences] };
        const key = before == null ? 'initialFailures' : 'olderFailures';
        if (historyControl[key] > 0) { historyControl[key]--; throw new Error('fixture history offline'); }
        const current: MissionScheduleOccurrence = { cursor: 21, id: 'unconfirmed', trigger: 'manual', recorded_at: 1100, scheduled_at: null, covered_until: null, status: 'created', mission_id: 'unconfirmed-template', mission_status: 'awaiting_assignment' };
        return before == null
          ? { occurrences: [current, { ...current, id: 'unconfirmed-repeat', cursor: 22 }, { ...current, id: 'unavailable', cursor: 23, mission_id: 'unavailable-template', mission_unavailable: true }], next_before: 21 }
          : { occurrences: [current, ...occurrences], next_before: null };
      }}
      onTriggerMission={async (_id, requestId) => {
        requests.push(requestId);
        sessionStorage.setItem('fixture-requests', JSON.stringify(requests));
        if (query.has('trigger-error') && triggerAttempts++ === 0) throw new Error('连接中断，请重试');
        const occurrence: MissionScheduleOccurrence = { cursor: 1, id: 'occurrence', trigger: 'manual', recorded_at: 1000, scheduled_at: null, covered_until: null, status: 'created', mission_id: 'mission-fixture', mission_status: 'awaiting_assignment' };
        occurrences.push(occurrence);
        return { occurrence };
      }}
      onOpenMission={id => sessionStorage.setItem('fixture-mission', id)}
      onOpenWorkflow={id => sessionStorage.setItem('fixture-workflow', id)}
      onOpenWorkflowRun={id => sessionStorage.setItem('fixture-workflow-run', id)}
      onOpenWorkspaces={() => sessionStorage.setItem('fixture-workspaces', 'opened')}
      onRunTarget={async () => undefined}
      onRunSkill={async () => undefined}
      onLoadWorkflowPresets={async () => ({ presets: [] })}
      onPreflightWorkflow={async () => { throw new Error('unused'); }}
      onLoadSkillRuns={async () => ({ runs: [] })}
      onRevealSkillRun={async () => undefined}
      onPickDirectory={async () => null}
      presetTargetId=""
      onOpenExtensions={() => undefined}
    />
  </main></div>,
);
