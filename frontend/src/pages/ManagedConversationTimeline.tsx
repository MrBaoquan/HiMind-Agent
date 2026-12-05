import { createContext, isValidElement, memo, useContext, useEffect, useId, useMemo, useRef, useState, type ReactNode } from 'react';
import { Bookmark, Check, ChevronRight, CircleAlert, Clock, Copy, CornerUpLeft, FolderOpen, GitFork, History, Link2, PanelRight, Pencil, Quote, RotateCcw, Wrench } from 'lucide-react';
import Markdown, { type Components } from 'react-markdown';
import remarkGfm from 'remark-gfm';
import { BusyIndicator } from '../components/BusyIndicator';
import { copyText } from '../lib/clipboard';
import { agentApi } from '../services/agentApi';
import { managedProviderNames, managedSessions, type ManagedCommandReview, type ManagedEvent, type ManagedFileReview, type ManagedNativeEditReview, type ManagedNativePatchReview, type ManagedWorkflowArtifact } from '../services/managedSessions';
import { pairManagedActivities } from './managedConversationModel';
import { completedToolReview, workflowArtifactFor, type ManagedConversationResult } from './managedToolReview';
import { managedLocalFilePath, managedLocalResult, managedLocalResultPath, type ConversationResourceTarget } from './managedLocalResults';
import { ConversationResourceLink, resourceCopyAction, resourceRevealAction } from './ConversationResourceLink';
import { UnifiedDiff } from './ConversationDiff';
import type { DiffCommentControls } from './conversationReviewComments';
import { messageReferences, type MessageReference } from './conversationMessageReferences';
import { splitMarkdownBlocks } from './streamingMarkdownBlocks';
import { formatTurnDuration, nativeTimestamp, recordedTimestamp, turnTimingKey } from './conversationTiming';
import './ManagedConversationTimeline.css';

const markdownPlugins = [remarkGfm];
export type ConversationResourceAccess = {
  workspace: string;
  open: (target: ConversationResourceTarget, trigger: HTMLElement) => Promise<void>;
  locate: (path: string) => ReturnType<typeof managedSessions.locateResult>;
  reveal?: (path: string) => Promise<void>;
};

const ResourceContext = createContext<ConversationResourceAccess | undefined>(undefined);
const StreamingMarkdown = createContext(false);

function LocalResource({ target, children }: { target: ConversationResourceTarget; children: ReactNode }) {
  const access = useContext(ResourceContext);
  if (!access) return <>{children}</>;
  const path = target.path;
  const fullPath = /^(?:[A-Za-z]:)?\//.test(path) ? path : access.workspace.replace(/[\\/]+$/, '') + '/' + path;
  return <ConversationResourceLink path={fullPath} open={trigger => access.open(target, trigger)} actions={[
    ...(access.reveal ? [resourceRevealAction(() => access.reveal!(path))] : []),
    resourceCopyAction('复制相对路径', async () => (await access.locate(path)).path || '.'),
    resourceCopyAction('复制完整路径', async () => (await access.locate(path)).absolute_path),
  ]}>{children}</ConversationResourceLink>;
}

function webLink(value: string): string {
  if (!/^https?:\/\//i.test(value)) return '';
  try {
    const url = new URL(value);
    return url.hostname && !url.username && !url.password ? url.href : '';
  } catch {
    return '';
  }
}

function MarkdownLink({ href, children }: { href?: string; children?: ReactNode }) {
  const [failed, setFailed] = useState(false);
  if (!href) return <span>{children}</span>;
  const local = managedLocalResult(href);
  if (local) return <LocalResource target={local}>{children}</LocalResource>;
  return <>
    <a href={href} title={href} onClick={event => {
      event.preventDefault();
      setFailed(false);
      void agentApi.openExternalUrl(href).catch(() => setFailed(true));
    }} onAuxClick={event => event.preventDefault()}>{children}</a>
    {failed ? <span role="status" className="managed-markdown-notice">链接未能打开。</span> : null}
  </>;
}

function CodeBlock({ children }: { children?: ReactNode }) {
  const raw = isValidElement<{ children?: ReactNode; className?: string }>(children) ? children.props : null;
  const code = typeof raw?.children === 'string' ? raw.children : '';
  const streaming = useContext(StreamingMarkdown);
  if (!raw) return <pre>{children}</pre>;
  return <CopyableCode code={code.replace(/\n$/, '')} language={raw.className?.match(/^language-([\w+#.-]+)$/)?.[1]}
    foldable={!streaming} codeClass={raw.className}>{children}</CopyableCode>;
}

function CopyableCode({ code, language, copyLabel = '复制代码', heading, children, foldable, codeClass }: {
  code: string; language?: string; copyLabel?: string; heading?: ReactNode; children?: ReactNode;
  foldable?: boolean; codeClass?: string;
}) {
  const [expanded, setExpanded] = useState(false);
  const codeId = useId();
  const lines = useMemo(() => foldable ? code.split('\n') : [], [code, foldable]);
  const canFold = lines.length > 20;
  const folded = canFold && !expanded;
  const [result, setResult] = useState<'copied' | 'failed' | null>(null);
  const timer = useRef<ReturnType<typeof setTimeout> | undefined>(undefined);
  useEffect(() => () => clearTimeout(timer.current), []);
  async function copy() {
    const copied = await copyText(code).catch(() => false);
    setResult(copied ? 'copied' : 'failed');
    clearTimeout(timer.current);
    timer.current = setTimeout(() => setResult(null), 2500);
  }
  return <div className={`managed-markdown-code${heading ? ' managed-review-diff' : ''}`}>
    <div className="managed-markdown-code-bar">
      {heading || <span>{language || '代码'}</span>}
      <button type="button" className="btn" aria-label={copyLabel} title={heading ? copyLabel : undefined} onClick={() => void copy()}>
        {result === 'copied' ? <Check size={14} aria-hidden="true" /> : <Copy size={14} aria-hidden="true" />}{heading ? null : copyLabel}
      </button>
    </div>
    <pre id={codeId}>{folded ? <code className={codeClass}>{lines.slice(0, 8).join('\n')}</code> : children}</pre>
    {canFold ? <div className="managed-markdown-code-footer">
      <button type="button" className="btn btn-quiet" aria-controls={codeId} aria-expanded={expanded}
        onClick={() => setExpanded(value => !value)}>{expanded ? '收起代码' : '展开代码 · ' + lines.length + ' 行'}</button>
    </div> : null}
    <span role="status" className="managed-markdown-copy-status">{result === 'copied' ? '已复制' : result === 'failed' ? '复制失败，请选中内容后手动复制。' : ''}</span>
  </div>;
}

const markdownComponents: Components = {
  a: MarkdownLink,
  img: ({ alt }) => alt ? <span>{alt}</span> : null,
  pre: CodeBlock,
  table: ({ children }) => <div className="managed-markdown-table"><table>{children}</table></div>,
};

const MarkdownSource = memo(function MarkdownSource({ content }: { content: string }) {
  return <Markdown remarkPlugins={markdownPlugins} components={markdownComponents} skipHtml
    urlTransform={value => webLink(value) || (managedLocalResultPath(value) ? value : '')}>{content}</Markdown>;
});

export const AssistantMarkdown = memo(function AssistantMarkdown({ content }: { content: string }) {
  const streaming = useContext(StreamingMarkdown);
  const blocks = streaming && content.length > 256 ? splitMarkdownBlocks(content) : null;
  return <div className="managed-markdown">
    {blocks?.map((block, index) => <MarkdownSource key={index} content={block} />)
      ?? <MarkdownSource content={content} />}
  </div>;
});

function MessageTime({row, duration}: {row: ManagedEvent; duration?: string}) {
  const [expanded, setExpanded] = useState(false);
  const source = nativeTimestamp(row.event.occurred_at_ms);
  const ms = source ?? recordedTimestamp(row.observed_at);
  if (ms === undefined && !duration) return null;
  const stamp = ms === undefined ? undefined : new Date(ms);
  const date = stamp?.toLocaleString('zh-CN', { year: 'numeric', month: '2-digit', day: '2-digit', hour: '2-digit', minute: '2-digit', second: '2-digit' });
  const sameDay = stamp?.toDateString() === new Date().toDateString();
  const short = stamp?.toLocaleString('zh-CN', { ...(sameDay ? {} : {month: '2-digit', day: '2-digit'}), hour: '2-digit', minute: '2-digit' });
  const full = [date ? (source !== undefined ? '消息时间 ' : '记录时间 ') + date : '', duration].filter(Boolean).join(' · ');
  return <span className="managed-message-time">
    <button className="btn btn-icon" type="button" title={full} aria-label={full} aria-expanded={expanded}
      onClick={() => setExpanded(value => !value)} onBlur={() => setExpanded(false)} onKeyDown={event => {
        if (event.key === 'Escape' && expanded) {
          event.stopPropagation();
          setExpanded(false);
        }
      }}>
      <Clock size={13} aria-hidden="true" />
      {stamp ? <time dateTime={stamp.toISOString()}>{short}</time> : null}
      {duration ? <span>{duration}</span> : null}
    </button>
    {expanded ? <span className="managed-message-time-detail" role="status">{full}</span> : null}
  </span>;
}

function MessageActions({ row, duration, content, user, onStage, onInsertMessageReference, onRegenerate, onLinkArtifact, onReturnSideReply, onFork, onHandoff, onEditRevert, onRevert, onBookmark, bookmarked }: {
  row: ManagedEvent; duration?: string;
  content: string; user: boolean; onStage?: (mode: 'edit' | 'quote') => void; onRegenerate?: () => void;
  onLinkArtifact?: (button: HTMLButtonElement) => void;
  onReturnSideReply?: () => void;
  onInsertMessageReference?: () => void;
  onFork?: () => void;
  onHandoff?: () => void;
  onEditRevert?: () => void;
  onRevert?: () => void;
  onBookmark?: () => void;
  bookmarked?: boolean;
}) {
  const [result, setResult] = useState<'copied' | 'failed' | null>(null);
  const timer = useRef<ReturnType<typeof setTimeout> | undefined>(undefined);
  useEffect(() => () => clearTimeout(timer.current), []);
  async function copy() {
    setResult(await copyText(content).catch(() => false) ? 'copied' : 'failed');
    clearTimeout(timer.current);
    timer.current = setTimeout(() => setResult(null), 2500);
  }
  const copyLabel = user ? '复制消息' : '复制回复';
  return <div className="managed-message-actions" role="group" aria-label={user ? '消息操作' : '回复操作'}>
    {content ? <button type="button" className="btn btn-icon" aria-label={copyLabel} title={copyLabel} onClick={() => void copy()}>
      {result === 'copied' ? <Check size={15} aria-hidden="true" /> : <Copy size={15} aria-hidden="true" />}
    </button> : null}
    {onStage ? <button type="button" className="btn btn-icon" aria-label="引用到草稿" title="引用到草稿" onClick={() => onStage('quote')}><Quote size={15} aria-hidden="true" /></button> : null}
    {onInsertMessageReference ? <button type="button" className="btn btn-icon" aria-label="插入消息引用" title="插入可跳转的消息引用" onClick={onInsertMessageReference}><Link2 size={15} aria-hidden="true" /></button> : null}
    {onBookmark ? <button type="button" className="btn btn-icon" aria-label={bookmarked ? '移除书签' : '添加书签'} title={bookmarked ? '移除书签' : '添加书签'}
      aria-pressed={Boolean(bookmarked)} onClick={onBookmark}><Bookmark size={15} fill={bookmarked ? 'currentColor' : 'none'} aria-hidden="true" /></button> : null}
    {user && onStage ? <button type="button" className="btn btn-icon" aria-label="编辑后重发" title="编辑后重发" onClick={() => onStage('edit')}><Pencil size={15} aria-hidden="true" /></button> : null}
    {onRegenerate ? <button type="button" className="btn btn-icon" aria-label="重新生成回复" title="重新生成回复（添加一轮对话）" onClick={onRegenerate}><RotateCcw size={15} aria-hidden="true" /></button> : null}
    {onLinkArtifact ? <button type="button" className="btn btn-icon" aria-label="关联工作流产物" title="关联工作流产物" onClick={event => onLinkArtifact(event.currentTarget)}><Link2 size={15} aria-hidden="true" /></button> : null}
    {onReturnSideReply ? <button type="button" className="btn btn-icon" aria-label="带回来源草稿" title="带回来源草稿" onClick={onReturnSideReply}><CornerUpLeft size={15} aria-hidden="true" /></button> : null}
    {onFork ? <button type="button" className="btn btn-icon" aria-label="从此轮创建分支" title="从此轮创建分支" onClick={onFork}><GitFork size={15} aria-hidden="true" /></button> : null}
    {onHandoff ? <button type="button" className="btn btn-icon" aria-label="从此轮交接" title="从此轮交接" onClick={onHandoff}><CornerUpLeft size={15} aria-hidden="true" /></button> : null}
    {onEditRevert ? <button type="button" className="btn btn-icon" aria-label="编辑并回滚到此轮" title="编辑并回滚到此轮" onClick={onEditRevert}><History size={15} aria-hidden="true" /></button> : null}
    {onRevert ? <button type="button" className="btn btn-icon" aria-label="回滚到此轮之前" title="回滚到此轮之前" onClick={onRevert}><History size={15} aria-hidden="true" /></button> : null}
    <MessageTime row={row} duration={duration} />
    <span role="status">{result === 'copied' ? (user ? '消息已复制' : '回复已复制') : result === 'failed' ? '复制失败，请选中内容后手动复制。' : ''}</span>
  </div>;
}

function WorkflowArtifactReference({ row, artifact, onOpen, onPreview }: {
  row: ManagedEvent; artifact: ManagedWorkflowArtifact; onOpen?: (runId: string) => void;
  onPreview?: (trigger: HTMLButtonElement) => void;
}) {
  return <ConversationResourceLink path={artifact.name} open={onPreview} actions={onOpen ? [{
    label: '查看来源运行', icon: <Link2 size={14} />, run: async () => {
      const origin = await managedSessions.artifactSource(row.session_id, row.sequence);
      if (origin.run_id !== artifact.run_id || origin.artifact_id !== artifact.artifact_id) throw new Error('SESSION_ARTIFACT_SOURCE_CHANGED');
      onOpen(origin.run_id);
    },
  }] : []}>{artifact.name}</ConversationResourceLink>;
}

function WorkflowArtifactReview({ row, artifact, onOpen }: { row: ManagedEvent; artifact: ManagedWorkflowArtifact; onOpen?: (runId: string) => void }) {
  return <section className="managed-file-review" aria-label="工作流产物">
    <div className="managed-file-review-heading">
      <strong><WorkflowArtifactReference row={row} artifact={artifact} onOpen={onOpen} /></strong>
      <span>{artifact.workflow_id}</span>
    </div>
    <p className="managed-file-review-hashes"><span>产物摘要 <code title={artifact.sha256}>{artifact.sha256.slice(0, 12)}</code></span></p>
  </section>;
}

type ActivityStatus = 'running' | 'started' | 'succeeded' | 'failed' | 'canceled' | 'unknown' | 'ended';

function ToolActivity({ status, label, state, scope }: { status: ActivityStatus; label: string; state: string; scope?: string }) {
  const icon = status === 'running' ? <BusyIndicator size={14} />
    : status === 'failed' || status === 'unknown' ? <CircleAlert size={14} />
    : <Wrench size={14} />;
  return <>
    <span className="managed-tool-icon" aria-hidden="true">{icon}</span>
    <span className="managed-tool-caption">
      <span className="managed-tool-label">{label}</span>
      {scope ? <span className="managed-tool-scope">{scope}</span> : null}
      <small className="managed-tool-status">{state}</small>
    </span>
  </>;
}

function ToolResult({ sequence, status, summary, children, openInSidebar }: {
  sequence: number;
  status: ActivityStatus;
  summary: ReactNode;
  children: () => ReactNode;
  openInSidebar?: (button: HTMLButtonElement) => void;
}) {
  const [open, setOpen] = useState(false);
  const disclosure = <details className="managed-tool-result" data-sequence={sequence} onToggle={event => setOpen(event.currentTarget.open)}>
    <summary className="managed-tool-activity" data-outcome={status}>
      {summary}<ChevronRight size={14} aria-hidden="true" className="managed-tool-disclosure" />
    </summary>
    {open ? children() : null}
  </details>;
  return openInSidebar ? <div className="managed-tool-with-sidebar">
    {disclosure}
    <button type="button" className="btn btn-icon managed-tool-sidebar" aria-label="在右侧查看结果"
      title="在右侧查看结果" onClick={event => openInSidebar(event.currentTarget)}><PanelRight size={16} aria-hidden="true" /></button>
  </div> : disclosure;
}

function ResultHeading({ title, meta, path }: { title: string; meta: string; path?: string }) {
  const literal = path && managedLocalFilePath(path);
  return <div className="managed-file-review-heading">
    <strong>{literal ? <LocalResource target={{ path: literal }}>{title}</LocalResource> : title}</strong>
    <span>{meta}</span>
  </div>;
}

type TurnCommentControls = Omit<DiffCommentControls, 'path'>;

function FileReview({ review, sidebar = false, comments }: { review: ManagedFileReview; sidebar?: boolean; comments?: TurnCommentControls }) {
  const lines = review.unified_diff.split('\n');
  return <section className="managed-file-review" aria-label={`${review.path} 的文件变更`}>
      <ResultHeading title={review.path} meta={`−${review.removed_lines} / +${review.added_lines} 行`} path={review.path} />
      <p className="managed-file-review-check"><Check size={14} aria-hidden="true" />文件回读校验通过<span>已核对写入内容；未运行语法检查或测试。</span></p>
      <p className="managed-file-review-hashes">
        <span>修改前 <code title={review.before_sha256}>{review.before_sha256.slice(0, 12)}</code></span>
        <span>修改后 <code title={review.after_sha256}>{review.after_sha256.slice(0, 12)}</code></span>
      </p>
      {review.truncated ? <p className="managed-file-review-notice" role="note">差异较长，仅显示部分内容。完整文件请在项目中核对。</p> : null}
      {review.unified_diff ? <CopyableCode code={review.unified_diff} language={review.truncated ? '差异预览' : '文件差异'} copyLabel={review.truncated ? '复制预览' : '复制差异'}>
        {sidebar ? <UnifiedDiff value={review.unified_diff} comments={comments && { ...comments, path: review.path }} /> : <code>{lines.map((line, index) => <span key={index} className={
          line.startsWith('+') && !line.startsWith('+++') ? 'managed-diff-added' : line.startsWith('-') && !line.startsWith('---') ? 'managed-diff-removed' : undefined
        }>{line}{index < lines.length - 1 ? '\n' : ''}</span>)}</code>}
      </CopyableCode> : <p className="managed-file-review-notice">文件内容未变化。</p>}
  </section>;
}

function NativeEditReview({ review }: { review: ManagedNativeEditReview }) {
  return <section className="managed-file-review" aria-label={`${review.path} 的编辑结果`}>
      <ResultHeading title={review.path} meta="原生编辑结果" path={review.path} />
      <p className="managed-file-review-check"><Check size={14} aria-hidden="true" />编辑已完成<span>以下片段由执行器在编辑后返回；未运行检查或测试。</span></p>
      <p className="managed-file-review-notice">片段已统一换行，不包含原始行号，不能直接用作补丁。</p>
      {review.truncated ? <p className="managed-file-review-notice" role="note">内容较长，仅显示部分片段。完整文件请在项目中核对。</p> : null}
      {review.fragments.map((fragment, index) => <div key={index} className="managed-native-fragment">
        {review.fragments.length > 1 ? <strong>片段 {index + 1}</strong> : null}
        <CopyableCode code={fragment.old_text} language="修改前" copyLabel="复制修改前"><code>{fragment.old_text || '（空内容）'}</code></CopyableCode>
        <CopyableCode code={fragment.new_text} language="修改后" copyLabel="复制修改后"><code>{fragment.new_text || '（空内容）'}</code></CopyableCode>
      </div>)}
  </section>;
}

function NativeResultReview({ review, fileIndex, comments }: { review: ManagedCommandReview | ManagedNativePatchReview; fileIndex?: number; comments?: TurnCommentControls }) {
  const isCommand = review.kind === 'command_result';
  return <section className="managed-file-review" aria-label={isCommand ? '命令结果' : '原生文件变更'}>
      {isCommand ? <>
        <ResultHeading title={review.cwd === '.' ? '工作区根目录' : review.cwd || '工作目录未提供'}
          meta={review.exit_code === null ? '退出码未知' : `退出码 ${review.exit_code}`} />
        <CopyableCode code={review.command} language="命令" copyLabel="复制命令"><code>{review.command}</code></CopyableCode>
        <div className="managed-native-fragment">
          {review.output ? <CopyableCode code={review.output} language="原生输出" copyLabel="复制输出"><code>{review.output}</code></CopyableCode>
            : <p className="managed-file-review-notice">没有输出。</p>}
        </div>
      </> : review.changes.map(({ path, operation, diff }, index) => {
        if (fileIndex !== undefined && index !== fileIndex) return null;
        const compact = fileIndex !== undefined;
        const heading = <ResultHeading title={path} meta={{ add: '新增', update: '修改', delete: '删除' }[operation]}
          path={operation !== 'delete' ? path : undefined} />;
        return <div key={index} className="managed-native-fragment">
          {compact && diff ? <CopyableCode code={diff} copyLabel="复制预览" heading={heading}><UnifiedDiff value={diff} comments={comments && { ...comments, path }} /></CopyableCode> : <>
            {heading}
            {diff ? <CopyableCode code={diff} language="原生差异" copyLabel="复制预览"><code>{diff.split('\n').map((line, index, lines) =>
              <span key={index} className={line.startsWith('+') && !line.startsWith('+++') ? 'managed-diff-added' : line.startsWith('-') && !line.startsWith('---') ? 'managed-diff-removed' : undefined}>{line}{index < lines.length - 1 ? '\n' : ''}</span>
            )}</code></CopyableCode> : <p className="managed-file-review-notice">执行器未返回差异文本。</p>}
          </>}
        </div>;
      })}
      {review.truncated ? <p className="managed-file-review-notice" role="note">内容较长，仅显示部分内容。</p> : null}
  </section>;
}

export function ManagedResultContent({ result, fileIndex, resources, onOpenWorkflowRun, comments }: {
  result: ManagedConversationResult;
  fileIndex?: number;
  resources?: ConversationResourceAccess;
  onOpenWorkflowRun?: (runId: string) => void;
  comments?: TurnCommentControls;
}) {
  return <ResourceContext.Provider value={resources}>
    {result.kind === 'artifact' ? <WorkflowArtifactReview row={result.row} artifact={result.artifact} onOpen={onOpenWorkflowRun} />
      : result.review.kind === 'file_change' ? <FileReview review={result.review} sidebar comments={comments} />
      : result.review.kind === 'file_edit' ? <NativeEditReview review={result.review} />
      : <NativeResultReview review={result.review} fileIndex={fileIndex} comments={comments} />}
  </ResourceContext.Provider>;
}

export function ManagedConversationPreview({ content, continuation, provider }: { content: string; continuation?: string | null; provider: string }) {
  return <article className="assistant managed-conversation-preview" aria-live="off">
    <strong className="managed-message-author">{provider} · 生成中</strong>
    <StreamingMarkdown.Provider value={true}>
      <AssistantMarkdown content={content} />
      {continuation ? <>
        <p className="managed-markdown-notice">中段将在回复完成后显示。</p>
        <AssistantMarkdown content={continuation} />
      </> : null}
    </StreamingMarkdown.Provider>
  </article>;
}

export const ManagedConversationTimeline = memo(function ManagedConversationTimeline({ entries, elapsed, provider, activeTurn, resources, onStageMessage, onInsertMessageReference, onLocateMessageReference, regenerate, onLinkArtifact, onOpenWorkflowRun, onOpenResult, onReturnSideReply, onFork, onHandoff, onEditRevert, onRevert, completedTurns, onBookmark, bookmarks }: {
  entries: ManagedEvent[];
  elapsed?: ReadonlyMap<string, number>;
  provider: string;
  activeTurn: string;
  resources?: ConversationResourceAccess;
  onStageMessage?: (row: ManagedEvent, mode: 'edit' | 'quote') => void;
  onInsertMessageReference?: (row: ManagedEvent) => void;
  onLocateMessageReference?: (reference: MessageReference) => void;
  regenerate?: { answerSequence: number; run: () => void };
  onLinkArtifact?: (row: ManagedEvent, button: HTMLButtonElement) => void;
  onOpenWorkflowRun?: (runId: string) => void;
  onOpenResult?: (sequence: number, button: HTMLButtonElement) => void;
  onReturnSideReply?: (row: ManagedEvent) => void;
  onFork?: (turn: string) => void;
  onHandoff?: (turn: string) => void;
  onEditRevert?: (row: ManagedEvent) => void;
  onRevert?: (turn: string) => void;
  completedTurns?: ReadonlySet<string>;
  onBookmark?: (sequence: number) => void;
  bookmarks?: readonly number[];
}) {
  const { pairs, consumed } = pairManagedActivities(entries);
  const visibleRows = entries.filter(row => !consumed.has(row.sequence));
  const firstTool = new Map<string, number>();
  const lastAssistant = new Map<string, number>();
  const shownDuration = new Set<string>();
  for (const row of visibleRows) {
    const key = turnTimingKey(row);
    if (!key || !elapsed?.has(key)) continue;
    if (row.event.event_type === 'message.assistant') lastAssistant.set(key, row.sequence);
    if (row.event.event_type.startsWith('tool.') && !firstTool.has(key)) firstTool.set(key, row.sequence);
  }
  function durationLabel(row: ManagedEvent, display: boolean) {
    const key = turnTimingKey(row);
    const duration = key && elapsed?.get(key);
    if (!display || !key || !duration || shownDuration.has(key)) return undefined;
    shownDuration.add(key);
    return '用时 ' + formatTurnDuration(duration);
  }
  function linkedMessage(content: string) {
    if (!onLocateMessageReference) return content;
    const parts: ReactNode[] = [];
    let offset = 0;
    for (const reference of messageReferences(content)) {
      parts.push(content.slice(offset, reference.start), <button key={reference.start} type="button" className="btn conversation-message-reference"
        onClick={() => onLocateMessageReference(reference)} title="定位引用的消息">消息 #{reference.sequence}</button>);
      offset = reference.end;
    }
    return [...parts, content.slice(offset)];
  }
  function renderRow(row: ManagedEvent) {
      const { session_id, sequence, event } = row;
      const { event_type: kind, payload, turn_id: turn } = event;
      const stage = onStageMessage ? (mode: 'edit' | 'quote') => onStageMessage(row, mode) : undefined;
      if (kind === 'host.executor.switched' && payload.from && payload.to) {
        return <div key={sequence} data-sequence={sequence} className="workspace-conversations-feedback">
          {managedProviderNames[payload.from] || payload.from} → {managedProviderNames[payload.to] || payload.to}
        </div>;
      }
      if (kind === 'host.service.switched') return <div key={sequence} data-sequence={sequence} className="workspace-conversations-feedback">
        已更新本轮的 AI 服务连接
      </div>;
      if (kind === 'message.user') return <article key={sequence} data-sequence={sequence} className="user">
        <strong className="managed-message-author">你</strong>
        <div className="managed-user-bubble">
          <p className="managed-message-text">{linkedMessage(payload.content ?? '')}</p>
          {payload.image_count ? <small className="managed-message-attachment">包含 {payload.image_count} 张图片</small> : null}
        </div>
        <MessageActions row={row} content={payload.content ?? ''} user onStage={payload.content ? stage : undefined}
          bookmarked={bookmarks?.includes(sequence)} onBookmark={onBookmark && (() => onBookmark(sequence))}
          onInsertMessageReference={onInsertMessageReference ? () => onInsertMessageReference(row) : undefined}
          onEditRevert={onEditRevert && turn && completedTurns?.has(turn) && !payload.image_count ? () => onEditRevert(row) : undefined}
          onRevert={onRevert && turn && completedTurns?.has(turn) ? () => onRevert(turn) : undefined} />
      </article>;
      if (kind === 'message.assistant') return <article key={sequence} data-sequence={sequence} className="assistant">
        <strong className="managed-message-author sr-only">{event.runtime_provider ? managedProviderNames[event.runtime_provider] || event.runtime_provider : provider}</strong>
        <AssistantMarkdown content={payload.content ?? ''} />
        {payload.content ? <MessageActions row={row} duration={durationLabel(row, lastAssistant.get(turnTimingKey(row) ?? '') === sequence)} content={payload.content} user={false} onStage={stage}
          bookmarked={bookmarks?.includes(sequence)} onBookmark={onBookmark && (() => onBookmark(sequence))}
          onInsertMessageReference={onInsertMessageReference ? () => onInsertMessageReference(row) : undefined}
          onRegenerate={regenerate?.answerSequence === sequence ? regenerate.run : undefined}
          onReturnSideReply={onReturnSideReply && turn && completedTurns?.has(turn) ? () => onReturnSideReply(row) : undefined}
          onFork={onFork && turn && completedTurns?.has(turn) ? () => onFork(turn) : undefined}
          onHandoff={onHandoff && turn && completedTurns?.has(turn) ? () => onHandoff(turn) : undefined}
          onLinkArtifact={turn && onLinkArtifact ? button => onLinkArtifact(row, button) : undefined} /> : null}
      </article>;
      if (kind === 'host.workflow_artifact') {
        const artifact = workflowArtifactFor(row);
        if (!artifact) return null;
        return <div key={sequence} data-sequence={sequence} className="managed-artifact-reference">
          <WorkflowArtifactReference row={row} artifact={artifact} onOpen={onOpenWorkflowRun}
            onPreview={onOpenResult ? button => onOpenResult(sequence, button) : undefined} />
        </div>;
      }
      if (kind === 'context.compaction.completed') return <div key={sequence} data-sequence={sequence}>
        <ToolActivity status="ended" label="上下文压缩" state="已完成" />
      </div>;
      const paired = pairs.get(sequence);
      const completion = paired?.event.payload;
      const unmatchedStart = !completion && kind === 'tool.started';
      const running = unmatchedStart && activeTurn === turn && Boolean(payload.activity_id);
      const outcome = completion?.outcome ?? payload.outcome;
      const review = completion ? completedToolReview(completion, payload)
        : kind === 'tool.completed' ? completedToolReview(payload) : null;
      const command = review?.kind === 'command_result' ? review : null;
      const commandState = command ? (command.exit_code === null ? '退出码未知' : `退出码 ${command.exit_code}`) : undefined;
      let status: ActivityStatus = 'ended';
      let state = '已结束';
      if (unmatchedStart) {
        status = running ? 'running' : 'started';
        state = running ? '进行中' : '等待结果';
      } else if (outcome === 'canceled' || outcome === 'cancelled' || outcome === 'interrupted') {
        status = 'canceled';
        state = '已中断';
      } else if (outcome === 'failed' || (command?.exit_code != null && command.exit_code !== 0)) {
        status = 'failed';
        state = '失败';
      } else if (outcome === 'unknown' || command?.exit_code === null) {
        status = 'unknown';
        state = commandState ?? '结果待核对';
      } else if (outcome === 'succeeded') {
        status = 'succeeded';
        state = commandState ?? '已完成';
      }
      let label = payload.label || completion?.label || '工具活动';
      let scope = status === 'failed' && commandState && command?.exit_code !== null ? commandState : undefined;
      switch (review?.kind) {
        case 'file_change':
          label = `文件变更 · ${review.path}`;
          scope = `−${review.removed_lines} / +${review.added_lines} 行`;
          break;
        case 'file_edit':
          label = `修改文件 · ${review.path}`;
          scope = `${review.fragments.length} 段${review.truncated ? '预览' : ''}`;
          break;
        case 'native_patch':
          label = review.changes.length === 1 ? `文件变更 · ${review.changes[0].path}` : '文件变更';
          scope = `${review.changes.length} 个文件${review.truncated ? '预览' : ''}`;
          break;
        case 'command_result':
          label = '执行命令';
          break;
      }
      const activity = <ToolActivity status={status} label={label} state={state} scope={scope} />;
      if (review) return <ToolResult key={`${session_id}:${sequence}`} sequence={sequence} status={status} summary={activity}
        openInSidebar={onOpenResult && review.kind !== 'command_result' ? button => onOpenResult(paired?.sequence ?? sequence, button) : undefined}>
        {() => review.kind === 'file_change' ? <FileReview review={review} />
          : review.kind === 'file_edit' ? <NativeEditReview review={review} />
          : <NativeResultReview review={review} />}
      </ToolResult>;
      return <div key={`${session_id}:${sequence}`} data-sequence={sequence} className="managed-tool-activity" data-outcome={status}>
        {activity}
      </div>;
  }
  const timeline: ReactNode[] = [];
  let completed: Array<{ row: ManagedEvent; hasResult: boolean }> = [];
  let deliveries: typeof completed = [];
  function flushDeliveries() {
    timeline.push(...deliveries.map(({ row }) => renderRow(row)));
    deliveries = [];
  }
  function flushCompleted() {
    const ordinary = completed.filter(step => !step.hasResult);
    if (ordinary.length > 1) {
      const row = ordinary[0].row;
      const duration = durationLabel(row, true);
      timeline.push(<details className="managed-turn-process" key={ordinary[0].row.sequence}>
        <summary data-sequence={row.sequence}><ChevronRight size={13} aria-hidden="true" />{duration ?? `执行过程 · ${completed.length} 步`}</summary>
        {ordinary.map(({ row }) => renderRow(row))}
      </details>);
      deliveries.push(...completed.filter(step => step.hasResult));
    } else {
      const first = completed[0]?.row;
      const duration = first && durationLabel(first, true);
      if (duration) timeline.push(<p className="managed-turn-process managed-turn-duration" key={`duration:${first.sequence}`}>{duration}</p>);
      timeline.push(...completed.map(({ row }) => renderRow(row)));
    }
    completed = [];
  }
  for (const row of visibleRows) {
    const { event } = row;
    const completion = pairs.get(row.sequence)?.event.payload ?? (event.event_type === 'tool.completed' ? event.payload : undefined);
    const review = completion && completedToolReview(completion, event.payload);
    const quietStep = Boolean(event.turn_id && event.turn_id !== activeTurn && completion?.outcome === 'succeeded' && review?.kind !== 'command_result');
    if (!quietStep || completed[0]?.row.event.turn_id !== event.turn_id) flushCompleted();
    if (deliveries.length && (event.turn_id !== deliveries[0].row.event.turn_id || event.event_type === 'message.user')) flushDeliveries();
    if (quietStep) completed.push({ row, hasResult: Boolean(review) });
    else {
      const key = turnTimingKey(row);
      const duration = durationLabel(row, Boolean(key && firstTool.get(key) === row.sequence));
      if (duration) timeline.push(<p className="managed-turn-process managed-turn-duration" key={`duration:${row.sequence}`}>{duration}</p>);
      timeline.push(renderRow(row));
    }
    if (event.event_type === 'message.assistant') flushDeliveries();
  }
  flushCompleted();
  flushDeliveries();
  return <ResourceContext.Provider value={resources}>
    {timeline}
  </ResourceContext.Provider>;
});
