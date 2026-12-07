import React, { useMemo, useRef, useState } from 'react';
import { createRoot } from 'react-dom/client';
import { ConfirmProvider } from '/src/components/ConfirmDialog';
import { Shell } from '/src/components/Shell';
import { ResultsPage } from '/src/pages/ResultsPage';
import { WorkflowsPage } from '/src/pages/WorkflowsPage';
import { TaskCenterPage } from '/src/pages/TaskCenterPage';
import { useResultCatalog } from '/src/work/useResultCatalog';
import { agentApi } from '/src/services/agentApi';
import { advanceNavigation, navigationLocation, navigationMode, popNavigation } from '/src/navigationHistory';
import { restoreNavigationFocus } from '/src/components/navigationReturnFocus';
import { artifactHash, registry, workflows, run, workflow, links, mission, delivery } from './result-catalog-data';
import '/src/appearance/bootstrap';
import '/styles.css';
const noop = () => {}, stats = { links: 0, workflowRefresh: 0, publication: [], concurrent: 0, maximum: 0, mutations: 0, previews: [] };
const control = { linkFailure: false, publicationFailure: false, deliveryMismatch: false, artifactMode: 'current' };
const forbidden = async () => { stats.mutations++; throw new Error('Read-only result fixture cannot execute or preview'); };
agentApi.workResultLinks = async () => { stats.links++; if (control.linkFailure) throw new Error('offline-links'); return structuredClone(links); };
agentApi.workspaceRegistry = async () => structuredClone(registry);
agentApi.localActivity = async () => [];
agentApi.missionScheduledDelivery = async id => {
  stats.publication.push(id); stats.concurrent++; stats.maximum = Math.max(stats.maximum, stats.concurrent);
  try { await new Promise(resolve => setTimeout(resolve, 15)); if (control.publicationFailure) throw new Error('offline-publication'); return { ...delivery(id), ...(control.deliveryMismatch ? { result_sha256: 'e'.repeat(64) } : {}) }; }
  finally { stats.concurrent--; }
};
agentApi.missionSnapshot = async id => ({ mission: mission(id), events: [], cursor: 0 });
agentApi.readMissionScheduledDeliveryArtifact = forbidden;
agentApi.previewWorkflowArtifact = async (runId, artifactId, sha256) => {
  stats.previews.push({ runId, artifactId, sha256 });
  if (runId !== 'result-run' || artifactId !== 'file-55' || sha256 !== artifactHash) throw Error('SESSION_ARTIFACT_SOURCE_CHANGED');
  return { kind: 'markdown', text: '已核对的交付文件 #55' };
};
const loadRun = async id => ({ run: { ...run, run_id: id, artifacts: control.artifactMode === 'missing' ? [] : run.artifacts.map(item => ({ ...item, sha256: control.artifactMode === 'changed' ? 'b'.repeat(64) : artifactHash })) }, workflow, events: [], projections: [], interaction: null });
const workflowProps = { snapshot: workflows, mode: 'runs', loading: false, error: '', onRefresh: noop, onLoadRun: loadRun, onLoadPresets: async () => ({ presets: [] }), ...Object.fromEntries(['onVerify', 'onRevealArtifact', 'onApprove', 'onReject', 'onResume', 'onCancel', 'onStart', 'onPreflight', 'onSaveCredentialFile', 'onSaveCredentialSecret', 'onInstallLocal', 'onSetEnabled', 'onRemove', 'onRemoveDevelopment', 'onPickDirectory', 'onSavePreset', 'onDeletePreset'].map(name => [name, forbidden])), onOpenExtensions: noop, onScheduleWorkflow: noop };
function App() {
  const [route, setRoute] = useState({ page: 'results' }); const [revision, setRevision] = useState(0);
  const [missions, setMissions] = useState([mission()]); const [workflowSnapshot, setWorkflowSnapshot] = useState(workflows);
  const missionCatalog = useMemo(() => ({ missions, activities: [], error: '', loading: false, refresh: async () => {}, upsert: noop }), [missions]);
  const catalog = useResultCatalog({ enabled: route.page === 'results', workflows: workflowSnapshot, workflowError: '', refreshWorkflows: async () => { stats.workflowRefresh++; }, missions: missionCatalog, registry });
  const contexts = useRef(new Map()); const scopeKey = JSON.stringify({ runId: route.runId || '', projectId: route.projectId || '' });
  const saveContext = useMemo(() => value => contexts.current.set(scopeKey, value), [scopeKey]);
  const [frames, setFrames] = useState([]); const history = useRef([]); const focus = useRef(null);
  const updateHistory = value => { history.current = value; setFrames(value); };
  const navigate = (target, mode) => {
    focus.current?.(); const active = document.activeElement?.closest('[data-work-id]');
    updateHistory(advanceNavigation(history.current, { target: route, label: route.page === 'results' ? '交付物' : route.page === 'workflows' ? '运行记录' : '协作任务', ...(active ? { focus: { workId: active.dataset.workId } } : {}) }, target, mode || navigationMode(target)));
    setRoute(navigationLocation(target)); setRevision(value => value + 1);
  };
  const back = () => { const previous = popNavigation(history.current); if (!previous.frame) return; updateHistory(previous.stack); navigate(previous.frame.target, 'replace'); focus.current = restoreNavigationFocus(previous.frame); };
  window.resultFixture = { navigate, stats, control, ready: catalog.ready, items: catalog.items, setBatch: (count, updatedAt) => setMissions(Array.from({ length: count }, (_, index) => ({ ...mission(`mission-${index + 1}`), ...(updatedAt ? { updated_at: updatedAt } : {}) }))), addNew: () => setWorkflowSnapshot(previous => ({ ...previous, runs: [{ ...workflows.runs[0], run: { ...run, run_id: 'new-run', updated_at: '2026-12-03T00:00:00Z' } }, ...previous.runs] })), route, context: () => contexts.current.get(scopeKey) };
  const backLabel = frames.length ? `返回${frames[frames.length - 1].label}` : '';
  return <Shell currentPage={route.page} onNavigate={navigate} onBack={frames.length ? back : undefined} backLabel={backLabel} approvalCount={0} workflowApprovalCount={0} inboxComplete identity={null} dashboardEnabled={false} agentVersion="fixture" updateBusy={false} currentTask={null} activeRunCount={0} quickPluginViews={[]} onOpenPluginView={noop} onOpenSettings={noop} onOpenDashboard={noop} onOpenBuiltinAi={noop} onCheckUpdate={noop} onOpenAgentDirectory={noop} onQuit={noop}>
    {route.page === 'results' ? <ResultsPage key={scopeKey} catalog={catalog} runId={route.runId} projectId={route.projectId} initialContext={contexts.current.get(scopeKey)} onContextChange={saveContext} onNavigate={navigate} />
      : route.page === 'workflows' ? <WorkflowsPage {...workflowProps} initialRunId={route.runId || ''} initialArtifactId={route.artifactId} initialArtifactSha256={route.artifactSha256} contextRevision={revision} onOpenResults={runId => navigate({ page: 'results', runId })} onBackToTasks={frames.length ? back : undefined} backLabel={backLabel} />
      : route.page === 'tasks' ? <TaskCenterPage currentTask={null} dashboardEnabled={false} missionCatalog={missionCatalog} initialMissionId={route.missionId} missionResultTarget={route} missionNavigationRevision={revision} onLoadTaskHistory={async () => []} onLoadLocalActivity={async () => []} onOpenDashboard={noop} onOpenWorkflowRun={runId => navigate({ page: 'workflows', runId })} onBackToSource={frames.length ? back : undefined} sourceBackLabel={backLabel} />
      : <section><h1>关联会话</h1><code>{route.sessionId}</code></section>}
  </Shell>;
}
createRoot(document.getElementById('root')).render(<ConfirmProvider><App /></ConfirmProvider>);
