import { ChevronRight, Copy, FileCode2, Folder, FolderOpen, Plus, RotateCw } from 'lucide-react';
import { useEffect, useLayoutEffect, useRef, useState, type CSSProperties } from 'react';
import { copyText } from '../lib/clipboard';
import { managedSessions, type ManagedArtifactPreview, type WorkspaceDirectoryEntry, type WorkspaceGitChanges, type WorkspaceGitDiff, type WorkspaceGitEntry, type WorkspaceListing } from '../services/managedSessions';
import { PanelSplitter } from '../components/PanelSplitter';
import { usePanelWidth } from '../components/usePanelWidth';
import { ConversationMediaPreview } from './ManagedConversationReviewPanel';
import type { ConversationResourceTarget } from './managedLocalResults';
import { UnifiedDiff } from './ConversationDiff';
import type { DiffCommentControls } from './conversationReviewComments';

function useWorkspaceResource<T>(load: () => Promise<T>, key: string, reload: number) {
  const [result, setResult] = useState<{ key: string; reload: number; value?: T; error?: string }>();
  useEffect(() => {
    let current = true;
    void load().then(
      value => { if (current) setResult({ key, reload, value }); },
      error => { if (current) setResult({ key, reload, error: String(error) }); },
    );
    return () => { current = false; };
    // The key identifies both the workspace and the requested resource.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [key, reload]);
  return result?.key === key && result.reload === reload ? result : undefined;
}

type FileActions = {
  onOpen?: (path: string) => void;
  onReference?: (path: string) => Promise<boolean>;
};

function Refresh({ onClick, label }: { onClick: () => void; label: string }) {
  return <button type="button" className="btn btn-icon" title={label} aria-label={label} onClick={onClick}>
    <RotateCw size={14} aria-hidden="true" />
  </button>;
}

function FileActionButtons({ workspace, path, onOpen, onReference }: FileActions & { workspace: string; path: string }) {
  const [notice, setNotice] = useState('');
  return <div className="conversation-workspace-file-actions">
    {onOpen ? <button type="button" className="btn btn-icon" aria-label="查看文件内容" title="查看文件内容" onClick={() => onOpen(path)}>
      <FileCode2 size={14} aria-hidden="true" />
    </button> : null}
    <button type="button" className="btn btn-icon" aria-label="复制相对路径" title="复制相对路径" onClick={async () => {
      const copied = await copyText(path).catch(() => false);
      setNotice(copied ? '已复制相对路径' : '无法复制路径');
    }}><Copy size={14} aria-hidden="true" /></button>
    <button type="button" className="btn btn-icon" aria-label="在文件夹中定位" title="在文件夹中定位" onClick={async () => {
      try {
        await managedSessions.workspaceReveal(workspace, path);
        setNotice('');
      } catch {
        setNotice('无法定位该文件');
      }
    }}><FolderOpen size={14} aria-hidden="true" /></button>
    {onReference && !path.split('/').some(part => part.startsWith('.')) ? <button type="button" className="btn btn-icon"
      aria-label="引用到草稿" title="引用到草稿" onClick={async () => {
        const added = await onReference(path);
        setNotice(added ? '已引用到草稿' : '无法引用该文件');
      }}><Plus size={15} aria-hidden="true" /></button> : null}
    {notice ? <span className="conversation-workspace-file-notice" role="status">{notice}</span> : null}
  </div>;
}

function DirectoryBranch({ workspace, path, reload, expanded, target, onToggle, onOpen }: {
  workspace: string;
  path: string;
  reload: number;
  expanded: readonly string[];
  target?: string;
  onToggle: (path: string) => void;
  onOpen: (path: string) => void;
}) {
  const directory = useWorkspaceResource<WorkspaceListing<WorkspaceDirectoryEntry>>(
    () => managedSessions.workspaceDirectory(workspace, path), JSON.stringify([workspace, path]), reload,
  );
  const active = useRef<HTMLButtonElement>(null);
  useLayoutEffect(() => { active.current?.scrollIntoView({ block: 'nearest' }); }, [target, directory]);
  if (!directory) return <p className="conversation-workspace-notice" role="status">正在读取目录…</p>;
  if (!directory.value) return <p className="conversation-workspace-notice" role="status">无法读取此目录。</p>;
  if (!directory.value.entries.length) return <p className="conversation-workspace-notice">目录为空</p>;
  return <ul className="conversation-workspace-file-list">
    {directory.value.entries.map(entry => <li key={entry.path}>
      {entry.directory ? <>
        <button type="button" className="btn" aria-expanded={expanded.includes(entry.path)} title={entry.path}
          aria-current={entry.path === target ? 'location' : undefined} ref={entry.path === target ? active : undefined} onClick={() => onToggle(entry.path)}>
          <ChevronRight size={13} aria-hidden="true" /><Folder size={14} aria-hidden="true" /><span>{entry.name}</span>
        </button>
        {expanded.includes(entry.path) ? <DirectoryBranch workspace={workspace} path={entry.path} reload={reload}
          expanded={expanded} target={target} onToggle={onToggle} onOpen={onOpen} /> : null}
      </> : <button type="button" className="btn" title={entry.path} onClick={() => onOpen(entry.path)}>
        <FileCode2 size={14} aria-hidden="true" /><span>{entry.name}</span>
      </button>}
    </li>)}
    {directory.value.truncated ? <li className="conversation-workspace-notice">此目录只显示前 1000 项。</li> : null}
  </ul>;
}

export function WorkspaceFiles({ workspace, expanded, target, onToggle, onOpen }: {
  workspace: string;
  expanded: readonly string[];
  target?: string;
  onToggle: (path: string) => void;
  onOpen: (path: string) => void;
}) {
  const [reload, setReload] = useState(0);
  return <>
    <div className="conversation-result-toolbar conversation-workspace-resource-toolbar">
      <strong title={workspace}>{workspace.split(/[\\/]/).filter(Boolean).pop()}</strong>
      <Refresh label="刷新文件列表" onClick={() => setReload(value => value + 1)} />
    </div>
    <DirectoryBranch workspace={workspace} path="" reload={reload} expanded={expanded} target={target} onToggle={onToggle} onOpen={onOpen} />
  </>;
}

function WorkspaceText({ text, location }: { text: string; location?: ConversationResourceTarget }) {
  const active = useRef<HTMLSpanElement>(null);
  const scroll = useRef<HTMLPreElement>(null);
  const lines = location?.line ? text.split(/\r?\n/) : undefined;
  const line = location?.line ?? 0;
  const found = Boolean(lines && line <= lines.length);
  useLayoutEffect(() => {
    if (active.current && scroll.current) {
      scroll.current.scrollTop += active.current.getBoundingClientRect().top - scroll.current.getBoundingClientRect().top - 18;
    }
  }, [location, text]);
  return <>
    {lines && !found ? <p className="conversation-workspace-notice" role="status">文件没有第 {line} 行。</p> : null}
    <pre ref={scroll} className="conversation-workspace-document" tabIndex={0} aria-label="文件内容">
      {found && lines ? <>
        {line > 1 ? lines.slice(0, line - 1).join('\n') + '\n' : ''}
        <span ref={active} data-source-line={line} className="conversation-workspace-source-line">
          {lines.slice(line - 1, location?.endLine ?? line).join('\n') || '\u00a0'}
        </span>
        {(location?.endLine ?? line) < lines.length ? '\n' + lines.slice(location?.endLine ?? line).join('\n') : ''}
      </> : text}
    </pre>
  </>;
}

export function WorkspaceDocument({ workspace, path, location, onReference }: FileActions & {
  workspace: string; path: string; location?: ConversationResourceTarget;
}) {
  const [reload, setReload] = useState(0);
  const file = useWorkspaceResource<{ text: string } | ManagedArtifactPreview>(
    () => /\.(pdf|png|jpe?g|webp)$/i.test(path)
      ? managedSessions.workspacePreviewMedia(workspace, path) : managedSessions.workspaceRead(workspace, path),
    JSON.stringify([workspace, path]), reload,
  );
  const problem = /NOT_TEXT|PREVIEW_FORMAT/.test(file?.error ?? '') ? '此文件格式暂不能预览，可在文件夹中定位。'
    : file?.error?.includes('TOO_LARGE') ? '此文件超过预览上限，可在文件夹中定位。' : '文件已移动或无法读取。';
  return <>
    <div className="conversation-result-toolbar conversation-workspace-resource-toolbar">
      <strong title={path}>{path}</strong>
      <FileActionButtons key={path} workspace={workspace} path={path} onReference={onReference} />
      <Refresh label="刷新文件内容" onClick={() => setReload(value => value + 1)} />
    </div>
    {file?.value ? 'text' in file.value ? <WorkspaceText text={file.value.text} location={location} />
      : <ConversationMediaPreview preview={file.value} name={path.split('/').pop() || path} />
      : <p className="conversation-workspace-notice" role="status">{file?.error ? problem : '正在读取文件…'}</p>}
  </>;
}

const gitStatusLabels: Record<string, string> = {
  ' ': '无', M: '修改', A: '新增', D: '删除', T: '类型变化', U: '冲突', '?': '未跟踪',
};

function GitChangeContent({ workspace, entry, reload, onOpen, onReference, diffComments }: FileActions & {
  workspace: string;
  entry: WorkspaceGitEntry;
  reload: number;
  diffComments?: Omit<DiffCommentControls, 'source' | 'path'>;
}) {
  const { path, staged, unstaged } = entry;
  const untracked = staged === '?' && unstaged === '?';
  const removed = unstaged === 'D' || (staged === 'D' && unstaged === ' ');
  const content = useWorkspaceResource<WorkspaceGitDiff | { text: string }>(
    () => untracked ? managedSessions.workspaceRead(workspace, path) : managedSessions.workspaceDiff(workspace, path),
    JSON.stringify([workspace, path, untracked]), reload,
  );
  return <>
    <div className="conversation-result-toolbar conversation-workspace-resource-toolbar">
      <strong title={path}>{path}</strong>
      {removed ? null : <FileActionButtons key={path} workspace={workspace} path={path} onOpen={onOpen} onReference={onReference} />}
      {removed ? <button type="button" className="btn btn-icon" aria-label="复制相对路径" title="复制相对路径"
        onClick={async event => {
          const button = event.currentTarget;
          const copied = await copyText(path).catch(() => false);
          button.title = copied ? '已复制相对路径' : '无法复制路径';
        }}><Copy size={14} aria-hidden="true" /></button> : null}
    </div>
    {!content ? <p className="conversation-workspace-notice" role="status">正在读取变更…</p> : null}
    {content?.error ? <p className="conversation-workspace-notice" role="status">该文件当前无法预览。</p> : null}
    {content?.value && 'text' in content.value ? <>
      <p className="conversation-workspace-notice">未跟踪文件</p>
      <pre className="conversation-workspace-document" tabIndex={0} aria-label="未跟踪文件内容">{content.value.text}</pre>
    </> : null}
    {content?.value && 'staged' in content.value ? <div className="conversation-workspace-git-diff">
      {content.value.truncated ? <p className="conversation-workspace-notice" role="status">差异超出预览上限，已截断。</p> : null}
      {(['staged', 'unstaged'] as const).map(scope => {
        const value = (content.value as WorkspaceGitDiff)[scope];
        if (!value) return null;
        const label = scope === 'staged' ? '已暂存' : '未暂存';
        return <section key={scope} aria-label={label}>
          <h4>{label}</h4>
          <pre className="conversation-workspace-document" tabIndex={0}><UnifiedDiff value={value} comments={diffComments && {
            ...diffComments, path, source: { kind: 'workspace', stage: scope },
          }} /></pre>
        </section>;
      })}
      {!content.value.staged && !content.value.unstaged ? <p className="conversation-workspace-notice">此文件当前无可显示的差异。</p> : null}
    </div> : null}
  </>;
}

export function WorkspaceGitReview({ workspace, selectedPath, onSelectPath, onOpen, onReference, diffComments }: FileActions & {
  workspace: string;
  selectedPath: string | undefined;
  onSelectPath: (path: string) => void;
  diffComments?: Omit<DiffCommentControls, 'source' | 'path'>;
}) {
  const [reload, setReload] = useState(0);
  const changes = useWorkspaceResource<WorkspaceGitChanges>(() => managedSessions.workspaceChanges(workspace), workspace, reload);
  const entries = changes?.value?.entries ?? [];
  const entry = entries.find(item => item.path === selectedPath) ?? entries[0];
  const pane = usePanelWidth('himind.conversation.review-files.width', { initial: 158, min: 120, max: 260, contentMin: 310 });
  const label = '工作区变更文件';
  return <>
    <div className="conversation-result-toolbar conversation-workspace-resource-toolbar">
      {changes?.value?.repository ? <span>{entries.length}{changes.value.truncated ? '+' : ''} 个文件</span> : null}
      <Refresh label="刷新工作区变更" onClick={() => setReload(value => value + 1)} />
    </div>
    {!changes ? <p className="conversation-workspace-notice" role="status">正在读取 Git 状态…</p>
      : changes.error ? <p className="conversation-workspace-notice" role="status">无法读取 Git 状态。</p>
        : !changes.value?.repository ? <p className="conversation-workspace-notice">当前工作区没有 Git 仓库。</p>
          : !entry ? <p className="conversation-workspace-notice">工作区没有未提交的变更。</p> : null}
    {entry ? <>
      {entries.length > 1 ? <div className="conversation-result-file-picker"><label>{label}
        <select aria-label={label} value={entry.path} onChange={event => onSelectPath(event.target.value)}>
          {entries.map(item => <option key={item.path} value={item.path}>{item.path}</option>)}
        </select>
      </label></div> : null}
      <div ref={pane.host} className="conversation-result-body" style={{ '--result-files-width': pane.width + 'px' } as CSSProperties}>
        <div className="conversation-result-scroll">
          <GitChangeContent key={entry.path} workspace={workspace} entry={entry} reload={reload} onOpen={onOpen}
            onReference={onReference} diffComments={diffComments} />
        </div>
        {entries.length > 1 ? <>
          <PanelSplitter label="调整变更文件列表宽度" controls="conversation-workspace-git-files" width={pane.width} min={120} max={pane.max}
            defaultWidth={158} side="right" onResize={pane.resize} onSave={pane.save} />
          <nav id="conversation-workspace-git-files" className="conversation-result-files" aria-label={label}>
            {entries.map(item => {
              const status = item.staged === '?' ? '未跟踪'
                : '已暂存 · ' + gitStatusLabels[item.staged] + '，未暂存 · ' + gitStatusLabels[item.unstaged];
              return <button type="button" className="btn" key={item.path} aria-label={item.path} title={item.path + ' · ' + status}
                aria-pressed={item.path === entry.path} onClick={() => onSelectPath(item.path)}>
                <FileCode2 size={14} aria-hidden="true" /><span>{item.path}</span>
                <small aria-label={status}>{(item.staged + item.unstaged).trim()}</small>
              </button>;
            })}
          </nav>
        </> : null}
      </div>
    </> : null}
  </>;
}
