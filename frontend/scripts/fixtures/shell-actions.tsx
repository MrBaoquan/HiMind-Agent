// Isolated component regression; production acceptance uses the real Agent.
import { createRoot } from 'react-dom/client';
import { useState } from 'react';
import '../../styles.css';
import { Shell } from '../../src/components/Shell';
import type { PageKey } from '../../src/types';

function Fixture() {
  const params = new URLSearchParams(window.location.search);
  const [page, setPage] = useState<PageKey>('workspaces');
  const [count, setCount] = useState(0);
  const [dashboardTask, setDashboardTask] = useState(false);
  const [action, setAction] = useState('');
  const [updateBusy, setUpdateBusy] = useState(params.has('busy'));
  return <Shell currentPage={page} approvalCount={0} workflowApprovalCount={0} identity={null}
    dashboardEnabled={params.has('dashboard')} agentVersion="fixture" updateBusy={updateBusy}
    currentTask={dashboardTask ? { task_id: 'fixture', task_type: 'command', execution_id: 'fixture', status: 'running' } : null}
    activeRunCount={count} quickPluginViews={[]}
    activeExecution={count === 1 && !dashboardTask ? { target: { page: 'workflows', runId: 'fixture-run' }, title: '样例运行', statusLabel: '执行检查' } : undefined}
    onNavigate={target => {
      setPage(typeof target === 'string' ? target : target.page);
      if (typeof target !== 'string' && target.runId) setAction(target.runId);
    }}
    onOpenPluginView={() => {}} onOpenSettings={() => {}} onOpenAccountSettings={() => setAction('account-settings')} onOpenDashboard={() => setAction('dashboard')} onOpenBuiltinAi={() => {}}
    onCheckUpdate={() => { setAction('update'); setUpdateBusy(true); }} onOpenAgentDirectory={() => setAction('directory')} onQuit={() => setAction('quit')}
    onBack={params.has('back') ? () => setAction('back') : undefined} backLabel="返回来源">
    <h1>{page}</h1>
    <output aria-label="调用结果">{action}</output>
    <button onClick={() => setCount(1)}>启动一项</button>
    <button onClick={() => setCount(12)}>启动多项</button>
    <button onClick={() => { setCount(0); setDashboardTask(false); }}>结束任务</button>
    <button onClick={() => setDashboardTask(true)}>工作台任务</button>
  </Shell>;
}
createRoot(document.getElementById('root')!).render(<Fixture />);
