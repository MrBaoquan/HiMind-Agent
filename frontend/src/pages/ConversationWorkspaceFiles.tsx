import { FileRows, WorkspaceFileRow } from './WorkspaceFileRows';
import { GitReviewControls, groupReviewFiles, useReviewedFiles } from './GitReviewControls';
import { reviewPaths } from './workspaceNavigation';
import { overviewGit } from './overviewResults';
import { ChevronLeft, ChevronRight, Search, Copy, FileCode2, Folder, FolderOpen, Plus, RotateCw } from 'lucide-react';
import { useEffect, useLayoutEffect, useMemo, useRef, useState, type CSSProperties } from 'react';
import { copyText } from '../lib/clipboard';
import { managedSessions, type ManagedArtifactPreview, type WorkspaceDirectoryEntry, type WorkspaceGitChanges, type WorkspaceGitDiff, type WorkspaceGitEntry, type WorkspaceListing } from '../services/managedSessions';
import { PanelSplitter } from '../components/PanelSplitter';
import { usePanelWidth } from '../components/usePanelWidth';
import { ConversationMediaPreview } from './ManagedConversationReviewPanel';
import type { ConversationResourceTarget } from './managedLocalResults';
import { UnifiedDiff } from './ConversationDiff';
import type { DiffCommentControls } from './conversationReviewComments';
import { ContentMatches } from './WorkspaceContentMatches';
import { WorkspaceBreadcrumb, WorkspaceText, type SourcePositions } from './WorkspaceSource';

function useWorkspaceReload() {
  const [revision, setRevision] = useState(0);
  useEffect(() => {
    let timer: number | undefined;
    function wake() {
      window.clearTimeout(timer);
      if (!document.hidden) timer = window.setTimeout(() => setRevision(n => n + 1), 150);
    }
    window.addEventListener('focus', wake);
    document.addEventListener('visibilitychange', wake);
    return () => {
      window.clearTimeout(timer);
      window.removeEventListener('focus', wake);
      document.removeEventListener('visibilitychange', wake);
    };
  }, []);
  return [revision, setRevision] as const;
}

function useWorkspaceResource<T>(load: () => Promise<T>, key: string, reload: number) {
  const [result, setResult] = useState<{ key: string; value?: T; error?: string }>();
  useEffect(() => {
    let current = true;
    void load().then(
      value => { if (current) setResult({ key, value }); },
      error => { if (current) setResult({ key, error: String(error) }); },
    );
    return () => { current = false; };
    // The key identifies both the workspace and the requested resource.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [key, reload]);
  // Revalidate in place without unmounting open folders, previews or hunks.
  return result?.key === key ? result : undefined;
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
  const loaded = !!directory?.value;
  useLayoutEffect(() => { active.current?.scrollIntoView({ block: 'nearest' }); }, [target, loaded]);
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
      </> : <WorkspaceFileRow path={entry.path} name={entry.name} onOpen={onOpen} />}
    </li>)}
    {directory.value.truncated ? <li className="conversation-workspace-notice">此目录只显示前 1000 项。</li> : null}
  </ul>;
}

function PathFilter({ label, value, onChange }: { label: string; value: string; onChange: (value: string) => void }) {
  return <label className="workspace-path-filter">
    <Search size={14} aria-hidden="true" />
    <input type="search" aria-label={label} placeholder={label} value={value} maxLength={200}
      onChange={event => onChange(event.target.value)} onKeyDown={event => {
        if (event.key !== 'Escape' || !value || event.nativeEvent.isComposing) return;
        event.preventDefault(); event.stopPropagation(); onChange('');
      }} />
  </label>;
}

function FileMatches({ workspace, query, reload, onOpen }: {
  workspace: string; query: string; reload: number; onOpen: (path: string) => void;
}) {
  const [matches, setMatches] = useState<string[] | null>();
  useEffect(() => {
    let current = true;
    const timer = window.setTimeout(() => {
      void managedSessions.searchFiles(workspace, query).then(
        paths => { if (current) setMatches(paths); },
        () => { if (current) setMatches(null); },
      );
    }, 200);
    return () => { current = false; window.clearTimeout(timer); };
  }, [workspace, query, reload]);
  if (!matches?.length) return <p className="conversation-workspace-notice" role="status">
    {matches === undefined ? '正在查找文件…' : matches === null ? '查找失败，请刷新重试。' : '没有找到匹配的文件。'}
  </p>;
  return <ul className="conversation-workspace-file-list" aria-label="文件搜索结果">
    {matches.map(path => <li key={path}><WorkspaceFileRow path={path} name={path} onOpen={onOpen} /></li>)}
  </ul>;
}

export function WorkspaceFiles({ workspace, expanded, target, onToggle, onOpen, onReview, onReference }: FileActions & {
  onReview: (path: string) => void;
  workspace: string;
  expanded: readonly string[];
  target?: string;
  onToggle: (path: string) => void;
  onOpen: (path: string, line?: number) => void;
}) {
  const [content, setContent] = useState(false);
  const [reload, setReload] = useWorkspaceReload();
  const [query, setQuery] = useState('');
  const git = useWorkspaceResource(() => managedSessions.workspaceChanges(workspace), workspace, reload);
  const term = content ? query.trim() : query.trim().replace(/\\/g, '/');
  return <>
    <div className="conversation-result-toolbar conversation-workspace-resource-toolbar">
      <strong title={workspace}>{workspace.split(/[\\/]/).filter(Boolean).pop()}</strong>
      <PathFilter label={content ? '搜索文件内容' : '查找工作区文件'} value={query} onChange={setQuery} />
      <button className="btn workspace-content-toggle" type="button" aria-pressed={content}
        title="搜索文件内容" onClick={() => setContent(value => !value)}>全文</button>
      <Refresh label="刷新文件列表" onClick={() => setReload(value => value + 1)} />
    </div>
    {git?.value?.truncated && <p className="conversation-workspace-notice">仅部分文件有 Git 状态标注。</p>}
    <FileRows workspace={workspace} changes={git?.value?.entries} onReference={onReference} onReview={onReview} onOpen={onOpen}>
    {term && content ? <ContentMatches key={JSON.stringify([workspace, term])} workspace={workspace} query={term} reload={reload} onOpen={onOpen} />
      : term ? <FileMatches key={JSON.stringify([workspace, term])} workspace={workspace} query={term} reload={reload} onOpen={onOpen} />
      : <DirectoryBranch workspace={workspace} path="" reload={reload} expanded={expanded} target={target} onToggle={onToggle} onOpen={onOpen} />}
    </FileRows>
  </>;
}

export function WorkspaceDocument({ workspace, path, location, onReference, positions }: FileActions & {
  workspace: string; path: string; location?: ConversationResourceTarget; positions: SourcePositions;
}) {
  const fileKey = JSON.stringify([workspace, path]);
  const [reload, setReload] = useWorkspaceReload();
  const file = useWorkspaceResource<{ text: string } | ManagedArtifactPreview>(
    () => /\.(pdf|png|jpe?g|webp)$/i.test(path)
      ? managedSessions.workspacePreviewMedia(workspace, path) : managedSessions.workspaceRead(workspace, path),
    fileKey, reload,
  );
  const problem = /NOT_TEXT|PREVIEW_FORMAT/.test(file?.error ?? '') ? '此文件格式暂不能预览，可在文件夹中定位。'
    : file?.error?.includes('TOO_LARGE') ? '此文件超过预览上限，可在文件夹中定位。' : '文件已移动或无法读取。';
  return <>
    <div className="conversation-result-toolbar conversation-workspace-resource-toolbar">
      <WorkspaceBreadcrumb path={path} />
      <FileActionButtons key={path} workspace={workspace} path={path} onReference={onReference} />
      <Refresh label="刷新文件内容" onClick={() => setReload(value => value + 1)} />
    </div>
    {file?.value ? 'text' in file.value ? <WorkspaceText text={file.value.text} path={path} fileKey={fileKey} positions={positions} location={location} />
      : <ConversationMediaPreview preview={file.value} name={path.split('/').pop() || path} />
      : <p className="conversation-workspace-notice" role="status">{file?.error ? problem : '正在读取文件…'}</p>}
  </>;
}

const gitStatusLabels: Record<string, string> = {
  ' ': '无', M: '修改', A: '新增', D: '删除', T: '类型变化', U: '冲突', '?': '未跟踪',
};

function GitChangeContent({ workspace, entry, reload, onOpen, onReference, diffComments, review }: FileActions & {
  review: ReturnType<typeof useReviewedFiles>;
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
  const diff = content?.value && 'staged' in content.value ? content.value : undefined;
  const { staged: stagedText, unstaged: unstagedText, truncated } = diff ?? {};
  // Retain hunk navigation when an identical diff comes back in a new response object.
  const preview = useMemo(() => stagedText === undefined || unstagedText === undefined || truncated === undefined
    ? undefined : { staged: stagedText, unstaged: unstagedText, truncated }, [stagedText, unstagedText, truncated]);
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
    {content?.value && <GitReviewControls review={review} path={path} value={preview ?? content.value} />}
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
  const [reload, setReload] = useWorkspaceReload();
  const [query, setQuery] = useState('');
  const changes = useWorkspaceResource<WorkspaceGitChanges>(() => managedSessions.workspaceChanges(workspace, 'summary'), workspace, reload);
  const all = changes?.value?.entries ?? [];
  const [manualReset, setManualReset] = useState(0);
  const review = useReviewedFiles(workspace, manualReset);
  const previousStatus = useRef<WorkspaceGitChanges | undefined>(undefined);
  useLayoutEffect(() => {
    const next = changes?.value;
    if (!next || previousStatus.current === next) return;
    const previous = previousStatus.current;
    previousStatus.current = next;
    if (!previous || !review.markers.size) return;
    const current = new Map(next.entries.map(item => [item.path, item]));
    for (const item of previous.entries) {
      const updated = current.get(item.path);
      if (review.markers.has(item.path) && (updated?.staged !== item.staged || updated.unstaged !== item.unstaged)) {
        review.mark(item.path);
      }
    }
  }, [changes, review]);
  const groups = groupReviewFiles(reviewPaths(all, query, selectedPath).entries);
  const entries = groups.flatMap(([, files]) => files);
  const index = entries.length ? Math.max(0, entries.findIndex(item => item.path === selectedPath)) : -1;
  const entry = entries[index];
  const pane = usePanelWidth('himind.conversation.review-files.width', { initial: 158, min: 120, max: 260, contentMin: 310 });
  const label = '工作区变更文件';
  return <>
    <div className="conversation-result-toolbar conversation-workspace-resource-toolbar">
      {changes?.value?.repository && all.length > 0 ? <span title="整个工作区；增删行仅统计相对 HEAD 的已跟踪文本">{overviewGit(changes.value)}</span> : null}
      <Refresh label="刷新工作区变更" onClick={() => { setManualReset(n => n + 1); setReload(n => n + 1); }} />
    </div>
    {all.length > 1 || query ? <div className="workspace-review-navigation">
      <PathFilter label="筛选变更文件" value={query} onChange={setQuery} />
      <span role="status">{index + 1} / {entries.length}</span>
      <button type="button" className="btn btn-icon" aria-label="上一个变更文件" title="上一个变更文件"
        disabled={index <= 0} onClick={() => onSelectPath(entries[index - 1].path)}><ChevronLeft size={15} aria-hidden="true" /></button>
      <button type="button" className="btn btn-icon" aria-label="下一个变更文件" title="下一个变更文件"
        disabled={index < 0 || index + 1 >= entries.length} onClick={() => onSelectPath(entries[index + 1].path)}><ChevronRight size={15} aria-hidden="true" /></button>
    </div> : null}
    {changes?.value?.truncated ? <p className="conversation-workspace-notice">列表已截断，仅筛选已加载的文件。</p> : null}
    {!changes ? <p className="conversation-workspace-notice" role="status">正在读取 Git 状态…</p>
      : changes.error ? <p className="conversation-workspace-notice" role="status">无法读取 Git 状态。</p>
        : !changes.value?.repository ? <p className="conversation-workspace-notice">当前工作区没有 Git 仓库。</p>
          : !entry ? <p className="conversation-workspace-notice">{all.length || changes.value.truncated ? '已加载的变更中没有匹配的文件。' : '工作区没有未提交的变更。'}</p> : null}
    {entry ? <>
      {entries.length > 1 ? <div className="conversation-result-file-picker"><label>{label}
        <select aria-label={label} value={entry.path} onChange={event => onSelectPath(event.target.value)}>
          {groups.map(([directory, files]) => <optgroup key={directory} label={directory || '根目录'}>
            {files.map(item => <option key={item.path} value={item.path}>{review.markers.has(item.path) ? '✓ ' : ''}{item.path}</option>)}
          </optgroup>)}
        </select>
      </label></div> : null}
      <div ref={pane.host} className="conversation-result-body" style={{ '--result-files-width': pane.width + 'px' } as CSSProperties}>
        <div className="conversation-result-scroll" key={entry.path}>
          <GitChangeContent review={review} key={entry.path} workspace={workspace} entry={entry} reload={reload} onOpen={onOpen}
            onReference={onReference} diffComments={diffComments} />
        </div>
        {entries.length > 1 ? <>
          <PanelSplitter label="调整变更文件列表宽度" controls="conversation-workspace-git-files" width={pane.width} min={120} max={pane.max}
            defaultWidth={158} side="right" onResize={pane.resize} onSave={pane.save} />
          <nav id="conversation-workspace-git-files" className="conversation-result-files" aria-label={label}>
            <strong>已审阅 <span>{review.markers.size} / {all.length}</span></strong>
            {groups.map(([directory, files]) => <details open key={directory}>
              <summary title={directory || '根目录'}><ChevronRight size={12} aria-hidden="true" />
                <Folder size={14} aria-hidden="true" /><span>{directory || '根目录'}</span> {files.length}
              </summary>
              {files.map(item => {
                const status = item.staged === '?' ? '未跟踪'
                  : '已暂存 · ' + gitStatusLabels[item.staged] + '，未暂存 · ' + gitStatusLabels[item.unstaged];
                const reviewed = review.markers.has(item.path);
                return <button type="button" className="btn" key={item.path} aria-label={item.path}
                  aria-description={status + (reviewed ? '，已审阅' : '')} title={item.path + ' · ' + status}
                  aria-pressed={item.path === entry.path} onClick={() => onSelectPath(item.path)}>
                  {reviewed ? '✓' : <FileCode2 size={14} aria-hidden="true" />}<span>{item.path.split('/').pop()}</span>
                  <small aria-label={status}>{(item.staged + item.unstaged).trim()}</small>
                </button>;
              })}
            </details>)}
          </nav>
        </> : null}
      </div>
    </> : null}
  </>;
}
