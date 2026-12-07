import { useEffect, useState } from 'react';
import { agentApi } from '../services/agentApi';
import type { ManagedArtifactPreview } from '../services/managedSessions';
import { AssistantMarkdown } from './ManagedConversationTimeline';
import { ConversationMediaPreview } from './ManagedConversationReviewPanel';

export function WorkflowArtifactPreview({ runId, artifact, defaultOpen }: {
  runId: string;
  artifact: { artifact_id: string; name: string; sha256: string };
  defaultOpen: boolean;
}) {
  const [open, setOpen] = useState(defaultOpen);
  const [preview, setPreview] = useState<ManagedArtifactPreview>();
  const [issue, setIssue] = useState('');
  const [revision, setRevision] = useState(0);
  const { artifact_id: artifactId, name, sha256 } = artifact;
  useEffect(() => {
    if (!open) return;
    let current = true;
    setPreview(undefined);
    setIssue('');
    void agentApi.previewWorkflowArtifact(runId, artifactId, sha256).then(value => {
      if (current) setPreview(value);
    }, error => {
      if (!current) return;
      const reason = String(error);
      setIssue(reason.includes('PREVIEW_TOO_LARGE') ? '文件超过预览上限。'
        : reason.includes('PREVIEW_FORMAT') ? '此文件格式暂不支持预览。' : '文件或来源版本暂无法验证。');
    });
    return () => { current = false; };
  }, [open, runId, artifactId, sha256, revision]);

  return <details className="workflow-artifact-preview" open={open} onToggle={event => setOpen(event.currentTarget.open)}>
    <summary aria-label={'预览 ' + name}>预览文件</summary>
    {open ? preview?.kind === 'pdf' || preview?.kind === 'image' ? <ConversationMediaPreview preview={preview} name={name} />
      : preview?.kind === 'markdown' ? <div className="conversation-workspace-artifact-markdown"><AssistantMarkdown content={preview.text} /></div>
      : preview?.kind === 'text' ? <pre className="conversation-workspace-document" tabIndex={0} aria-label="文件内容">{preview.text}</pre>
      : <div className="workflow-artifact-preview-status"><span role="status">{issue || '正在验证并读取文件…'}</span>
        {issue ? <button className="btn" type="button" onClick={() => setRevision(value => value + 1)}>重新读取</button> : null}</div> : null}
  </details>;
}
