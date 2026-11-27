import { useEffect, useId, useLayoutEffect, useRef, useState } from 'react';
import { BusyIndicator } from '../components/BusyIndicator';
import { managedSessions, type ManagedEvent, type ManagedWorkflowArtifact } from '../services/managedSessions';

const artifactKey = (artifact: ManagedWorkflowArtifact) => JSON.stringify([artifact.run_id, artifact.artifact_id, artifact.sha256]);

function runTime(value: string) {
  const date = new Date(/^\d+$/.test(value) ? Number(value) * 1000 : value);
  return Number.isFinite(date.getTime())
    ? new Intl.DateTimeFormat('zh-CN', { dateStyle: 'short', timeStyle: 'medium' }).format(date)
    : '';
}

export function ManagedWorkflowArtifactPicker({ source, onClose, onLinked }: {
  source: ManagedEvent;
  onClose: () => void;
  onLinked: (event: ManagedEvent) => void;
}) {
  const dialog = useRef<HTMLDialogElement>(null);
  const title = useId();
  const [loaded, setLoaded] = useState<ManagedWorkflowArtifact[] | null>(null);
  const [selected, setSelected] = useState('');
  const [issue, setIssue] = useState('');
  const [loadVersion, setLoadVersion] = useState(0);
  const [saving, setSaving] = useState(false);

  useLayoutEffect(() => {
    const element = dialog.current!;
    element.showModal();
    return () => element.close();
  }, []);

  useEffect(() => {
    let current = true;
    setIssue('');
    setLoaded(null);
    setSelected('');
    void managedSessions.artifacts(source.session_id).then(result => {
      if (current) setLoaded(result.items);
    }).catch(() => {
      if (current) setIssue('无法读取此工作区的产物。请重试。');
    });
    return () => { current = false; };
  }, [source.session_id, loadVersion]);

  const artifact = loaded?.find(item => artifactKey(item) === selected);
  async function confirm() {
    if (!artifact || saving) return;
    setSaving(true);
    setIssue('');
    try {
      const linked = await managedSessions.linkArtifact(source.session_id, source.sequence, artifact);
      if (!dialog.current?.open) return;
      if (linked.session_id !== source.session_id || linked.event.event_type !== 'host.workflow_artifact'
        || linked.event.turn_id !== source.event.turn_id || linked.event.payload.message_sequence !== source.sequence
        || linked.event.payload.artifact?.run_id !== artifact.run_id || linked.event.payload.artifact.artifact_id !== artifact.artifact_id
        || linked.event.payload.artifact.sha256 !== artifact.sha256) {
        throw new Error('SESSION_ARTIFACT_LINK_MISMATCH');
      }
      onLinked(linked);
    } catch (error) {
      if (!dialog.current?.open) return;
      setIssue(String(error).includes('SOURCE_CHANGED')
        ? '源产物已变更。请重新读取列表并选择。'
        : '未能关联产物。请核对源运行后重试。');
    } finally {
      if (dialog.current?.open) setSaving(false);
    }
  }

  return <dialog ref={dialog} className="workspace-handoff" aria-labelledby={title} onCancel={event => {
    event.preventDefault();
    if (!saving) onClose();
  }}>
    <h2 id={title}>关联工作流产物</h2>
    <p>选择当前工作区的产物。消息和结果卡将保留来源关联。</p>
    {issue ? <p role="alert">{issue}</p> : null}
    {issue ? <button type="button" className="btn" onClick={() => setLoadVersion(value => value + 1)}>重新读取</button> : null}
    {!loaded && !issue ? <p role="status"><BusyIndicator />正在读取产物…</p> : null}
    {loaded && !loaded.length ? <p role="status">此工作区暂无可关联的已完成产物。</p> : null}
    {loaded?.length ? <label>最近的产物<select value={selected} disabled={saving} onChange={event => {
      setSelected(event.target.value);
      setIssue('');
    }}>
      <option value="">请选择产物</option>
      {loaded.map(item => <option key={artifactKey(item)} value={artifactKey(item)}>
        {[item.name, runTime(item.updated_at), item.sha256.slice(0, 8)].filter(Boolean).join(' · ')}
      </option>)}
    </select></label> : null}
    {artifact ? <p className="managed-workflow-artifact-identity">{artifact.workflow_id} · {artifact.artifact_id}</p> : null}
    <div className="workspace-handoff-actions">
      <button type="button" className="btn" disabled={saving} onClick={onClose}>取消</button>
      <button type="button" className="btn btn-primary" disabled={!artifact || saving} onClick={() => void confirm()}>
        {saving ? <><BusyIndicator size={14} />正在关联…</> : '关联产物'}
      </button>
    </div>
  </dialog>;
}
