import React, { useEffect, useRef, useState } from 'react';
import { createRoot } from 'react-dom/client';
import { ConfirmProvider } from '/src/components/ConfirmDialog';
import { Shell } from '/src/components/Shell';
import { WorkspaceProjectOverview } from '/src/pages/WorkspaceProjectOverview';
import { TaskCenterPage } from '/src/pages/TaskCenterPage';
import { WorkflowsPage } from '/src/pages/WorkflowsPage';
import { useMissionCatalog } from '/src/pages/useMissionCatalog';
import { advanceNavigation, navigationIdentity, navigationLocation, navigationMode, popNavigation, returnToNavigation } from '/src/navigationHistory';
import { captureWorkflowViewContext } from '/src/work/viewContext';
import { restoreNavigationFocus } from '/src/components/navigationReturnFocus';
import { agentApi } from '/src/services/agentApi';
import '/src/appearance/bootstrap';
import '/styles.css';
import '/src/pages/WorkspaceRegistryPage.css';
const noop = () => {};
const forbidden = async () => { throw new Error('Read-only navigation fixture'); };
const stamp = '2026-12-02T08:00:00Z';
const registry = { projects: [{ id: 'p', name: '来源项目' }], workspaces: [{ project_id: 'p', path: 'C:/fixture/p' }], tree: [], revision: '1', updated_at: stamp };
const spec = { id: 'task-1', title: '验证交付', objective: '验证结果来源', depends_on: [], read_paths: ['.'], write_paths: [], acceptance_criteria: ['来源一致'], required_checks: [], execution: { role_id: 'reviewer', executor: 'himind.builtin', model: '' }, repair_of: '' };
const mission = { schema_version: 'mission.v1', mission_id: 'navigation-mission', title: '项目导航验证', objective: '保留逐层来源与工作记录', status: 'completed', workspace: { root: 'C:/fixture/p', read_scope: ['.'], write_scope: [] }, acceptance_criteria: ['逐层返回'], plan_revision: 1, plan_sha256: 'plan-1', plan_summary: '导航验证', required_acceptance: [], proposed_tasks: [spec], budget: null, usage: null, handoff: null, workflow: null, assignment: null, confirmation: null, tasks: [{ spec, status: 'completed', attempt_run_id: 'navigation-run', verification_run_id: 'verification-run', verification_passed: true, evidence_refs: ['local-run:navigation-run'] }], created_at: '2026-11-01T00:00:00Z', updated_at: '2026-11-01T00:00:00Z' };
const activity = { id: 'navigation-run', workflow_run_id: 'navigation-run', source: 'workflow', title: '交付验证', status: 'succeeded', progress: 100, mission_id: mission.mission_id, mission_task_id: spec.id, workspace_root: 'C:/fixture/p', created_at: stamp, updated_at: stamp };
const workflow = { package: { id: 'navigation.workflow', name: '交付验证流程', version: '1.0.0', description: '检查来源与阅读位置', steps: [], supported_runtimes: [], artifacts: [], inputs: [] }, enabled: true, source: 'local', view: null, metrics: { terminal_runs: 1, completion_rate: 1, average_duration_seconds: 1, rework_runs: 0, approval_count: 0, feedback_wait_count: 0 } };
const run = { run_id: activity.id, interaction_id: '', status: 'succeeded', current_step_id: '', runtime_provider: 'local', workspace_ref: 'C:/fixture/p', steps: Array.from({ length: 24 }, (_, index) => ({ step_id: `step-${index}`, title: `来源验证步骤 ${index + 1}`, status: 'succeeded', capability_id: 'local.check', attempt: 1, started_at: stamp, finished_at: stamp, error: '' })), approvals: [], artifacts: [{ artifact_id: 'artifact-1', artifact_type: 'file', name: '来源验证报告', uri: 'C:/fixture/p/report.md', sha256: 'a'.repeat(64), size_bytes: 128 }], error: '', created_at: stamp, updated_at: stamp };
const workflowSnapshot = { workflows: [workflow], runs: [{ workflow_id: workflow.package.id, workflow_name: workflow.package.name, run, workspace_root: run.workspace_ref, project_root: run.workspace_ref }], library_issues: [] };
agentApi.listMissions = async () => [mission];
agentApi.localActivity = async () => [activity];
agentApi.missionSnapshot = async id => ({ mission, events: [], cursor: 0 });
agentApi.missionScheduledDelivery = async () => null;
agentApi.workConversationsPage = async () => {
  const sessions = Array.from({ length: 25 }, (_, index) => ({ session_id: `session-${index}`, provider_session_id: `session-${index}`, project_id: 'p', workspace_ref: 'C:/fixture/p', runtime_provider: 'personal.codex' }));
  return { schema_version: 'work.conversations.v1', snapshot_id: 'navigation-snapshot', observed_at: stamp, omitted: 0, sessions, total: sessions.length, summaries: Object.fromEntries(sessions.map(session => [session.session_id, { title: session.session_id, created_at: stamp, updated_at: stamp }])) };
};
const workflowProps = { snapshot: workflowSnapshot, mode: 'runs', loading: false, error: '', onRefresh: noop, onLoadRun: async () => ({ run, workflow, events: [], projections: [], interaction: null }), onLoadPresets: async () => ({ presets: [] }), ...Object.fromEntries(['onVerify', 'onRevealArtifact', 'onApprove', 'onReject', 'onResume', 'onCancel', 'onStart', 'onPreflight', 'onSaveCredentialFile', 'onSaveCredentialSecret', 'onInstallLocal', 'onSetEnabled', 'onRemove', 'onRemoveDevelopment', 'onPickDirectory', 'onSavePreset', 'onDeletePreset'].map(name => [name, forbidden])), onOpenExtensions: noop, onScheduleWorkflow: noop };
function App() {
  const [route, setRoute] = useState({ page: 'workspaces', projectId: 'p' });
  const [frames, setFrames] = useState([]); const history = useRef([]); const focus = useRef(null);
  const [revision, setRevision] = useState(0); const contexts = useRef(new Map()); const workflowContext = useRef(null);
  const saveWorkflow = useRef(value => { workflowContext.current = value; }).current;
  const catalog = useMissionCatalog();
  const label = target => target.page === 'workspaces' ? '项目工作记录' : target.page === 'tasks' ? '协作任务' : target.page === 'workflows' ? '运行记录' : '帮助中心';
  const storeHistory = value => { history.current = value; setFrames(value); };
  const navigate = (target, intent) => {
    focus.current?.();
    let source = route;
    if (route.page === 'workflows' && workflowContext.current) source = { ...route, workflowContext: captureWorkflowViewContext(workflowContext.current) };
    const workId = document.activeElement?.closest('[data-work-id]')?.getAttribute('data-work-id') || (route.page === 'workspaces' ? contexts.current.get('p')?.selected : undefined);
    const frame = { target: navigationLocation(source), label: label(source), ...(workId ? { focus: { workId } } : {}) };
    storeHistory(advanceNavigation(history.current, frame, target, intent || navigationMode(target)));
    setRoute(navigationLocation(target)); setRevision(value => value + 1);
  };
  const back = () => { const previous = popNavigation(history.current); if (!previous.frame) return; storeHistory(previous.stack); navigate(previous.frame.target, 'replace'); focus.current = restoreNavigationFocus(previous.frame); };
  const projectShortcut = () => { const previous = returnToNavigation(history.current, 'workspaces'); if (!previous.frame) return; storeHistory(previous.stack); navigate(previous.frame.target, 'replace'); focus.current = restoreNavigationFocus(previous.frame); };
  useEffect(() => {
    const key = event => { if (event.altKey && event.key === 'ArrowLeft' && !event.defaultPrevented && history.current.length) { event.preventDefault(); back(); } };
    window.addEventListener('keydown', key); return () => window.removeEventListener('keydown', key);
  }, [route, frames]);
  window.navigationFixture = { navigate, stack: () => history.current, route: () => route, workflowContext: () => workflowContext.current };
  const backLabel = frames.length ? `返回${frames[frames.length - 1].label}` : undefined;
  return <Shell currentPage={route.page} onNavigate={navigate} onBack={frames.length ? back : undefined} backLabel={backLabel}
    approvalCount={0} workflowApprovalCount={0} inboxComplete identity={null} dashboardEnabled={false} agentVersion="fixture" updateBusy={false} currentTask={null} activeRunCount={0} activeRun={null} quickPluginViews={[]}
    onOpenPluginView={noop} onOpenSettings={noop} onOpenDashboard={noop} onOpenBuiltinAi={noop} onCheckUpdate={noop} onOpenAgentDirectory={noop} onQuit={noop}>
    <style>{'.nav-project-host { height: calc(100vh - 152px); min-height: 0; } .nav-project-host > .project-overview { height: 100%; }'}</style>
    {route.page === 'workspaces' ? <div className="nav-project-host"><WorkspaceProjectOverview projectId="p" includeChildren={false} scope={new Set(['p'])} registry={registry} missions={catalog.missions} activities={catalog.activities} catalogLoading={catalog.loading} workflowCenter={workflowSnapshot} initialContext={contexts.current.get('p')} onContextChange={value => contexts.current.set('p', value)} onOpenWork={navigate} /></div>
      : route.page === 'tasks' ? <TaskCenterPage currentTask={null} dashboardEnabled={false} missionCatalog={catalog} initialMissionId={route.missionId} initialActivityId={route.activityId} initialActivitySource={route.activitySource} missionNavigationRevision={revision} onLoadTaskHistory={async () => []} onLoadLocalActivity={agentApi.localActivity} onOpenDashboard={noop} onOpenWorkflowRun={runId => navigate({ page: 'workflows', runId })} onBackToSource={frames.length ? back : undefined} sourceBackLabel={backLabel} />
      : route.page === 'workflows' ? <WorkflowsPage {...workflowProps} initialRunId={route.runId || ''} initialContext={route.workflowContext} contextRevision={revision} onContextChange={saveWorkflow} onBackToTasks={frames.length ? back : undefined} backLabel={backLabel} onReturnToProject={frames.length > 1 ? projectShortcut : undefined} />
      : <section><h1>帮助中心</h1><p>此页仅用于验证来源返回，不读取生产服务。</p></section>}
  </Shell>;
}
createRoot(document.getElementById('root')).render(<ConfirmProvider><App /></ConfirmProvider>);
