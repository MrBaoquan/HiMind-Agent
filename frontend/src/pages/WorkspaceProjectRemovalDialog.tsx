import { useEffect, useState } from 'react';
import { X } from 'lucide-react';
import { agentApi, type WorkspaceProjectRemovalPreview, type WorkspaceRegistryProject } from '../services/agentApi';
import { BusyIndicator } from '../components/BusyIndicator';
import { ModalSurface } from '../components/ModalSurface';
import { WorkspaceFeedback, workspaceIssue, type WorkspaceIssue } from './WorkspaceFeedback';
import { projectDisplayName } from './workspaceProjectModel';

export function WorkspaceProjectRemovalDialog({ project, revision, parents, onClose, onRemoved }: {
  project: WorkspaceRegistryProject;
  revision: string;
  parents: WorkspaceRegistryProject[];
  onClose: () => void;
  onRemoved: (preview: WorkspaceProjectRemovalPreview) => void;
}) {
  const [parentId, setParentId] = useState('');
  const [preview, setPreview] = useState<WorkspaceProjectRemovalPreview | null>(null);
  const [issue, setIssue] = useState<WorkspaceIssue | null>(null);
  const [loading, setLoading] = useState(true);
  const [busy, setBusy] = useState(false);
  const [retry, setRetry] = useState(0);
  useEffect(() => {
    let canceled = false;
    setLoading(true); setIssue(null); setPreview(null);
    void agentApi.previewWorkspaceProjectRemoval({ project_id: project.id, expected_revision: revision, child_parent_id: parentId })
      .then(result => { if (!canceled) setPreview(result); })
      .catch(error => { if (!canceled) setIssue(workspaceIssue(error, '移除预览读取失败，请重试。')); })
      .finally(() => { if (!canceled) setLoading(false); });
    return () => { canceled = true; };
  }, [project.id, revision, parentId, retry]);

  async function remove() {
    if (!preview || busy || loading || preview.blockers.length) return;
    setBusy(true); setIssue(null);
    try {
      onRemoved(await agentApi.removeWorkspaceProject({ project_id: project.id, expected_revision: preview.revision, child_parent_id: parentId }));
    } catch (error) { setIssue(workspaceIssue(error, '项目未移除，请刷新后重新预览。')); }
    finally { setBusy(false); }
  }

  return <ModalSurface className="workspace-removal-dialog" titleId="workspace-removal-title" fallbackFocus={() => document.querySelector<HTMLButtonElement>('.workspace-registry-detail-head button[title="移除项目"]')} onClose={() => { if (!busy) onClose(); }}>
    <header className="modal-head"><strong id="workspace-removal-title">移除「{projectDisplayName(project)}」</strong><button type="button" className="btn btn-icon" aria-label="关闭" disabled={busy} onClick={onClose}><X size={16} /></button></header>
    <div className="workspace-removal-body">
      <p>解除项目与目录关联，保留本地文件和历史会话。</p>
      <p>登记再次修改前，可恢复本次移除。</p>
      {loading ? <BusyIndicator label="读取移除预览" /> : null}
      {preview ? <>
        <section><h3>解除 {preview.paths.length} 个目录关联</h3><ul>{preview.paths.map(path => <li key={path.id}><code>{path.path}</code></li>)}</ul></section>
        {preview.children.length ? <section><h3>保留 {preview.children.length} 个子项目</h3><ul>{preview.children.map(child => <li key={child.id}>{projectDisplayName(child)}</li>)}</ul>
          <label>子项目移至<select aria-label="子项目移至" value={parentId} disabled={busy} onChange={event => setParentId(event.target.value)}><option value="">作为根项目</option>{parents.map(parent => <option key={parent.id} value={parent.id}>{projectDisplayName(parent)}</option>)}</select></label>
        </section> : null}
        {preview.blockers.length ? <div role="alert"><strong>请先结束以下占用</strong><ul>{preview.blockers.map(blocker => <li key={blocker}>{blocker}</li>)}</ul></div> : null}
      </> : null}
      {issue ? <WorkspaceFeedback issue={issue} onRetry={() => setRetry(value => value + 1)} /> : null}
    </div>
    <footer className="modal-actions"><button type="button" className="btn" disabled={busy} onClick={onClose}>取消</button><button type="button" className="btn btn-danger" disabled={busy || loading || !preview || preview.blockers.length > 0} onClick={() => void remove()}>{busy ? '正在移除…' : '移除项目'}</button></footer>
  </ModalSurface>;
}
