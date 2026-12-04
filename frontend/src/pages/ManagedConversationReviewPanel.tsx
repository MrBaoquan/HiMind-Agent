import { ChevronRight, FileCode2, Folder } from 'lucide-react';
import { lazy, Suspense, useEffect, useId, useState, type CSSProperties, type ReactNode } from 'react';
import { PanelSplitter } from '../components/PanelSplitter';
import { usePanelWidth } from '../components/usePanelWidth';
import { managedSessions, type ManagedArtifactPreview } from '../services/managedSessions';
import { AssistantMarkdown, ManagedResultContent, type ConversationResourceAccess } from './ManagedConversationTimeline';
import type { ManagedConversationResult } from './managedToolReview';
import type { DiffCommentControls } from './conversationReviewComments';

export function resultLabel(result: ManagedConversationResult) {
  if (result.kind === 'artifact') return result.artifact.name;
  const { review } = result;
  if (review.kind !== 'native_patch') return review.path;
  return review.changes.length === 1 ? review.changes[0].path : `${review.changes[0].path} 等 ${review.changes.length} 个文件`;
}

const PdfPreview = lazy(() => import('./WorkspacePdfPreview'));

export function ConversationMediaPreview({ preview, name }: {
  preview: Extract<ManagedArtifactPreview, { kind: 'pdf' | 'image' }>;
  name: string;
}) {
  if (preview.kind === 'pdf') return <Suspense fallback={<p className="conversation-workspace-notice" role="status">正在载入 PDF 预览…</p>}>
    <PdfPreview base64={preview.base64} />
  </Suspense>;
  return <img className="conversation-workspace-artifact-image" src={preview.url} alt={name} />;
}

function ArtifactPreview({ result }: { result: Extract<ManagedConversationResult, { kind: 'artifact' }> }) {
  const { session_id, sequence } = result.row;
  const [preview, setPreview] = useState<ManagedArtifactPreview>();
  const [issue, setIssue] = useState('');
  useEffect(() => {
    let current = true;
    void managedSessions.artifactPreview(session_id, sequence).then(value => {
      if (current) setPreview(value);
    }, error => {
      if (!current) return;
      const detail = String(error);
      setIssue(detail.includes('PREVIEW_TOO_LARGE') ? '产物超过预览上限。'
        : detail.includes('PREVIEW_FORMAT') ? '此产物格式暂不能预览。' : '无法验证或读取此产物。');
    });
    return () => { current = false; };
  }, [session_id, sequence]);

  if (!preview) return <p className="conversation-workspace-notice" role="status">{issue || '正在验证产物…'}</p>;
  if (preview.kind === 'pdf' || preview.kind === 'image') return <ConversationMediaPreview preview={preview} name={result.artifact.name} />;
  if (preview.kind === 'markdown') return <div className="conversation-workspace-artifact-markdown"><AssistantMarkdown content={preview.text} /></div>;
  return <pre className="conversation-workspace-document" tabIndex={0} aria-label="产物内容">{preview.text}</pre>;
}

function diffCounts(diff: string) {
  let added = 0;
  let removed = 0;
  for (const line of diff.split('\n')) {
    if (line.startsWith('+') && !line.startsWith('+++')) added++;
    if (line.startsWith('-') && !line.startsWith('---')) removed++;
  }
  return { added, removed };
}

export function ChangeCounts({ added, removed }: { added: number; removed: number }) {
  return <span className="conversation-change-counts" aria-label={`新增 ${added} 行，删除 ${removed} 行`}><span>+{added}</span><span>−{removed}</span></span>;
}

export function resultCounts(result: ManagedConversationResult) {
  if (result.kind !== 'change') return null;
  const { review } = result;
  if (review.kind === 'file_change') return { added: review.added_lines, removed: review.removed_lines };
  if (review.kind !== 'native_patch' || review.truncated || review.changes.some(change => !change.diff.trim())) return null;
  return review.changes.reduce((total, file) => {
    const counts = diffCounts(file.diff);
    return { added: total.added + counts.added, removed: total.removed + counts.removed };
  }, { added: 0, removed: 0 });
}

export function ManagedConversationReviewPanel({ selection, results, fileIndex, onSelect, onSelectFile, resources, onOpenWorkflowRun, diffComments, sourceControls }: {
  sourceControls?: ReactNode;
  selection: ManagedConversationResult;
  results: ManagedConversationResult[];
  fileIndex: number;
  onSelect: (result: ManagedConversationResult) => void;
  onSelectFile: (index: number) => void;
  resources?: ConversationResourceAccess;
  onOpenWorkflowRun?: (runId: string) => void;
  diffComments?: Omit<DiffCommentControls, 'source' | 'path'>;
}) {
  const filesId = useId();
  const filePane = usePanelWidth('himind.conversation.review-files.width', { initial: 158, min: 120, max: 260, contentMin: 310 });
  const files = selection.kind === 'change' && selection.review.kind === 'native_patch' ? selection.review.changes : [];
  const folders = new Map<string, Array<{ name: string; index: number; path: string; diff: string }>>();
  for (const [index, { path, diff }] of files.entries()) {
    const slash = path.lastIndexOf('/');
    const folder = slash === -1 ? '' : path.slice(0, slash);
    const entries = folders.get(folder) ?? [];
    entries.push({ name: path.slice(slash + 1), index, path, diff });
    folders.set(folder, entries);
  }
  const options = results.some(item => item.row.sequence === selection.row.sequence) ? results : [...results, selection];
  const totals = resultCounts(selection);
  return <>
    <div className="conversation-result-toolbar">
      {sourceControls || <strong>{selection.kind === 'change' ? '本轮变更' : '工作流产物'}</strong>}
      {selection.kind === 'change' ? <span>{files.length || 1} 个文件</span> : null}
      {totals ? <ChangeCounts {...totals} /> : null}
      {options.length > 1 ? <select aria-label="会话结果" value={selection.row.sequence} onChange={event => {
        const result = options.find(item => item.row.sequence === Number(event.target.value));
        if (result) onSelect(result);
      }}>
        {options.map(item => <option key={item.row.sequence} value={item.row.sequence}>{resultLabel(item)} · #{item.row.sequence}</option>)}
      </select> : null}
    </div>
    {files.length > 1 ? <div className="conversation-result-file-picker">
      <label>变更文件<select aria-label="选择变更文件" value={fileIndex} onChange={event => onSelectFile(Number(event.target.value))}>
        {files.map(({ path }, index) => <option key={index} value={index}>{path}</option>)}
      </select></label>
    </div> : null}
    <div ref={filePane.host} className="conversation-result-body" style={{ '--result-files-width': `${filePane.width}px` } as CSSProperties}>
      <div className="conversation-result-scroll">
        <ManagedResultContent key={selection.row.sequence} result={selection} fileIndex={fileIndex} comments={diffComments && {
          ...diffComments, source: { kind: 'turn', sequence: selection.row.sequence },
        }}
          resources={resources} onOpenWorkflowRun={onOpenWorkflowRun} />
        {selection.kind === 'artifact' ? <ArtifactPreview key={'preview-' + selection.row.sequence} result={selection} /> : null}
      </div>
      {files.length > 1 ? <>
        <PanelSplitter label="调整变更文件列表宽度" controls={filesId} width={filePane.width} min={120} max={filePane.max}
          defaultWidth={158} side="right" onResize={filePane.resize} onSave={filePane.save} />
        <nav id={filesId} className="conversation-result-files" aria-label="变更文件">
        <strong>变更文件 <span>{files.length}</span></strong>
        {[...folders].map(([folder, entries]) => <details open key={folder}>
          <summary title={folder}><ChevronRight size={12} aria-hidden="true" /><Folder size={13} aria-hidden="true" /><span>{folder || '工作区根目录'}</span></summary>
          {entries.map(({ name, path, index, diff }) => <button type="button" className="btn" key={index}
            aria-label={path} aria-pressed={index === fileIndex} title={path} onClick={() => onSelectFile(index)}>
            <FileCode2 size={14} aria-hidden="true" /><span>{name}</span>
            {diff.trim() && selection.kind === 'change' && selection.review.kind === 'native_patch' && !selection.review.truncated ? <ChangeCounts {...diffCounts(diff)} /> : null}
          </button>)}
        </details>)}
        </nav>
      </> : null}
    </div>
  </>;
}
