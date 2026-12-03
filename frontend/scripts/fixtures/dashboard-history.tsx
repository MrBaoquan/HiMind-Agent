import React, { useState } from 'react';
import { createRoot } from 'react-dom/client';
import { ConfirmProvider } from '/src/components/ConfirmDialog';
import { WorkPage } from '/src/pages/WorkPage';
import { TaskCenterPage } from '/src/pages/TaskCenterPage';
import { useMissionCatalog } from '/src/pages/useMissionCatalog';
import { useWorkCatalog } from '/src/work/useWorkCatalog';
import { useDashboardHistory } from '/src/work/useDashboardHistory';
import { agentApi } from '/src/services/agentApi';
import { managedSessions } from '/src/services/managedSessions';
import '/src/appearance/bootstrap';
import '/styles.css';

const stamp = '2026-12-02T08:00:00Z';
const remote = (id, source, status = 'running') => ({ id, task_type: `工作台 ${source} 任务`, status, progress: 25, detail: `工作台 ${source} 的原始执行记录`, created_at: stamp, updated_at: stamp });
const data = { A: [remote('same-id', 'A'), remote('remote-failed', 'A', 'failed')], B: [remote('same-id', 'B')] };
window.dashboardHistoryCalls = [];
window.dashboardHistoryPending = [];
agentApi.taskHistory = async limit => {
  const source = window.dashboardHistorySource;
  window.dashboardHistoryCalls.push({ source, limit });
  if (window.dashboardHistoryFailure) throw new Error('Fixture unavailable');
  if (window.dashboardHistoryDelay) return new Promise(resolve => window.dashboardHistoryPending.push({ source, resolve }));
  return data[source];
};
agentApi.localActivity = async () => [{ id: 'same-id', source: 'skill', title: '本机任务', status: 'running', progress: null, created_at: stamp, updated_at: stamp }];
agentApi.listMissions = async () => [];
agentApi.workspaceRegistry = async () => ({ projects: [], workspaces: [], tree: [], revision: '1', updated_at: stamp });
agentApi.workActionsSnapshot = async () => ({ schema_version: 'work.actions.v1', states: [], total: 0, complete: true, unknown_inputs: 0 });
managedSessions.list = async () => ({ sessions: [], summaries: {}, total: 0 });
agentApi.workConversationsPage = async () => ({ sessions: [], summaries: {}, total: 0, schema_version: 'work.conversations.v1', snapshot_id: 'dashboard-fixture', observed_at: stamp, omitted: 0 });
managedSessions.onChange = async () => () => {};
function App() {
  const [source, setSource] = useState('A');
  const [enabled, setEnabled] = useState(true);
  const [target, setTarget] = useState({ page: 'work' });
  window.dashboardHistorySource = source;
  const dashboard = useDashboardHistory(enabled, source);
  const missions = useMissionCatalog();
  const work = useWorkCatalog(missions, true, dashboard);
  window.dashboardHistoryFixture = { setSource, setEnabled, refresh: dashboard.refresh, navigate: setTarget };
  return <main className="main-content" style={{ height: '100vh', overflow: 'auto' }}>
    <nav aria-label="夹具导航"><button className="btn" onClick={() => setTarget({ page: 'work' })}>最近工作</button></nav>
    <div hidden={target.page !== 'work'}><WorkPage catalog={work} onNavigate={value => setTarget(typeof value === 'string' ? { page: value } : value)} /></div>
    {target.page === 'tasks' ? <TaskCenterPage currentTask={null} dashboardEnabled={enabled} dashboardHistory={dashboard} missionCatalog={missions}
      initialActivityId={target.activityId} initialActivitySource={target.activitySource} requestedView={target.taskView}
      onLoadTaskHistory={async () => { throw new Error('Shared history must not be fetched by a consumer'); }}
      onLoadLocalActivity={agentApi.localActivity} onOpenDashboard={() => {}} /> : null}
  </main>;
}
createRoot(document.getElementById('root')).render(<ConfirmProvider><App /></ConfirmProvider>);
