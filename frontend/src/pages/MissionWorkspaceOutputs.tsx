import { useState } from 'react';
import { FileText, FolderOpen } from 'lucide-react';
import { managedSessions } from '../services/managedSessions';
import type { MissionView } from '../services/agentApi';
import { missionDeliveries, missionDeliveryLeaves } from './missionView';

function WorkspaceOutput({ workspace, path }: { workspace: string; path: string }) {
  const [preview, setPreview] = useState<{ text: string } | null>(null);
  const [reading, setReading] = useState(false);
  const [error, setError] = useState('');

  async function read() {
    if (preview) { setPreview(null); return; }
    setReading(true);
    setError('');
    try {
      setPreview(await managedSessions.workspaceRead(workspace, path));
    } catch (cause) {
      setError(String(cause).includes('SESSION_WORKSPACE_REQUIRED')
        ? '请先在项目中登记此工作区，再查看文件。'
        : '无法预览此文件。可在文件夹中查看文件是否仍存在。');
    } finally {
      setReading(false);
    }
  }

  return <li className="mission-workspace-output">
    <button type="button" className="btn btn-quiet" aria-expanded={Boolean(preview)} disabled={reading} onClick={() => void read()}>
      <FileText size={15} aria-hidden="true" />{reading ? '正在读取' : preview ? '收起' : '查看'} {path}
    </button>
    {preview ? <pre aria-label={path}>{preview.text || '文件为空'}</pre> : null}
    {error ? <div className="mission-overview-tools">
      <span role="status">{error}</span>
      <button type="button" className="btn btn-quiet" onClick={async () => {
        try { await managedSessions.workspaceReveal(workspace, path); }
        catch { setError('无法定位此文件，请检查工作区登记和文件位置。'); }
      }}><FolderOpen size={15} aria-hidden="true" />在文件夹中定位 {path}</button>
    </div> : null}
  </li>;
}

export function MissionWorkspaceOutputs({ mission }: { mission: MissionView }) {
  if (mission.status !== 'completed' || !mission.workspace.root
      || !mission.confirmation || mission.confirmation.plan_sha256 !== mission.plan_sha256) return null;
  const approved = new Set(mission.confirmation.approved_paths);
  const paths = [...new Set(missionDeliveries(mission).groups.flatMap(group => missionDeliveryLeaves(group.attempts))
    .filter(task => task.status === 'completed' && task.verification_passed === true
      && task.attempt_run_id && task.verification_run_id && task.attempt_run_id !== task.verification_run_id)
    .flatMap(task => task.spec.write_paths)
    .filter(path => approved.has(path) && !/[:*?]/.test(path)
      && path.split(/[\\/]/).every(part => part && part !== '.' && part !== '..')))];
  if (!paths.length) return null;
  return <section className="mission-detail-panel mission-workspace-outputs" aria-label="工作区成果">
    <h3>工作区成果</h3>
    <p className="muted">这里读取工作区当前文件。文件可能在验收后更新，验收记录见下方。</p>
    <ul>{paths.map(path => <WorkspaceOutput key={path} workspace={mission.workspace.root} path={path} />)}</ul>
  </section>;
}
