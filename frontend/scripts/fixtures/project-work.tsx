import React, { useRef, useState } from 'react';
import { createRoot } from 'react-dom/client';
import { ConfirmProvider } from '/src/components/ConfirmDialog';
import { WorkspaceProjectOverview } from '/src/pages/WorkspaceProjectOverview';
import { agentApi } from '/src/services/agentApi';
import '/src/appearance/bootstrap';
import '/styles.css';
import '/src/pages/WorkspaceRegistryPage.css';

const stamp = 1796198400;
const projects = [{ id: 'p', name: '父项目' }, { id: 'child', name: '子项目', parent_id: 'p' }, { id: 'q', name: '其他项目' }];
const registry = { projects, workspaces: projects.map(project => ({ project_id: project.id, path: `C:/${project.id}` })), tree: [], revision: '1', updated_at: String(stamp) };
const session = (id, project, index) => ({ session_id: id, project_id: project, runtime_provider: 'personal.codex', provider_session_id: id, workspace_ref: `C:/${project}`, index });
const sessions = [...Array.from({ length: 55 }, (_, index) => session(`session-${index}`, 'p', index)), ...Array.from({ length: 10 }, (_, index) => session(`child-${index}`, 'child', 55 + index)), session('other', 'q', 100)];
const mission = (id, project, extra = {}) => ({ mission_id: id, title: `协作任务 ${id}`, objective: '验证项目投影', status: 'completed', workspace: { root: `C:/${project}` }, tasks: [], created_at: String(stamp), updated_at: String(stamp - 90), ...extra });
const missions = [mission('m-active', 'p', { status: 'active', tasks: [{ spec: { id: 'task-1' }, status: 'running', attempt_run_id: 'attempt' }] }), mission('m-done', 'p'), mission('m-child', 'child'), mission('m-other', 'q')];
const run = (id, project, extra = {}) => ({ id, workflow_run_id: id, source: 'workflow', title: `运行 ${id}`, status: 'failed', progress: null, workspace_root: `C:/${project}`, created_at: String(stamp), updated_at: String(stamp - 180), ...extra });
const activities = [...Array.from({ length: 5 }, (_, index) => run(`run-${index}`, 'p')), run('run-child', 'child'), run('retry', 'p', { parent_run_id: 'run-0' }), run('attempt', 'p', { status: 'running', mission_id: 'm-active', mission_task_id: 'task-1' }), run('other-run', 'q')];
const snapshots = new Map(); let sequence = 0;
window.projectWorkCalls = []; window.projectWorkPending = [];
agentApi.workConversationsPage = async input => {
  window.projectWorkCalls.push(input);
  if (window.projectWorkFailure) throw new Error('Fixture source unavailable');
  if (window.projectWorkExpire && input.cursor) throw new Error('WORK_CATALOG_SNAPSHOT_EXPIRED');
  let id, offset;
  if (input.cursor) { [id, offset] = input.cursor.split(':'); offset = Number(offset); }
  else {
    id = `snapshot-${++sequence}`; offset = 0;
    const rows = sessions.filter(session => session.project_id === input.project_id || input.include_children && input.project_id === 'p' && session.project_id === 'child').sort((left, right) => left.index - right.index);
    snapshots.set(id, { scope: [input.project_id, Boolean(input.include_children)].join(':'), rows: rows.map(session => ({ ...session })) });
  }
  const snapshot = snapshots.get(id);
  if (snapshot.scope !== [input.project_id, Boolean(input.include_children)].join(':')) throw new Error('WORK_CATALOG_CURSOR_SCOPE_MISMATCH');
  const rows = snapshot.rows.slice(offset, offset + 17);
  const result = { sessions: rows, summaries: Object.fromEntries(rows.map(session => [session.session_id, { title: session.session_id === 'session-0' ? '项目中的长中文对话标题，用来检查截断与主操作位置' : `对话 ${session.session_id}`, created_at: String(stamp), updated_at: String(stamp - session.index * 60) }])), total: snapshot.rows.length, next_cursor: offset + rows.length < snapshot.rows.length ? `${id}:${offset + rows.length}` : null, snapshot_id: id, observed_at: String(stamp), omitted: 0, schema_version: 'work.conversations.v1' };
  if (window.projectWorkDelay) return new Promise(resolve => window.projectWorkPending.push({ input, resolve: () => resolve(result) }));
  return result;
};
function App() {
  const [project, setProject] = useState('p'); const [includeChildren, setIncludeChildren] = useState(true); const [external, setExternal] = useState(null);
  const contexts = useRef(new Map());
  window.projectWorkFixture = { setProject, setIncludeChildren, addRecord: () => sessions.push(session('new-after-snapshot', 'p', -1)) };
  return <main className="main-content" style={{ height: '100vh', overflow: 'hidden' }}>
    <style>{'.project-overview { height: 100%; }'}</style>
    {external ? <section><h1>来源对象</h1><code data-project-work-target>{JSON.stringify(external)}</code><button className="btn" onClick={() => setExternal(null)}>返回项目工作记录</button></section>
      : <div style={{ height: '100%', minHeight: 0 }}><WorkspaceProjectOverview key={project} projectId={project} includeChildren={includeChildren} scope={new Set(project === 'p' ? ['p', 'child'] : [project])}
        registry={registry} missions={missions} activities={activities} workflowCenter={null} initialContext={contexts.current.get(project)} onContextChange={context => contexts.current.set(project, context)} onOpenWork={setExternal} /></div>}
  </main>;
}
createRoot(document.getElementById('root')).render(<ConfirmProvider><App /></ConfirmProvider>);
