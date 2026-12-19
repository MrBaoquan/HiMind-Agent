import { createContext, isValidElement, memo, useContext, useEffect, useId, useMemo, useRef, useState, type ReactNode } from 'react';
import { createPortal } from 'react-dom';
import { Bookmark, Check, ChevronRight, CircleAlert, Clock, Copy, CornerUpLeft, FolderOpen, GitFork, History, Link2, MoreHorizontal, PanelRight, Pencil, Quote, RotateCcw, Wrench } from 'lucide-react';
import Markdown, { type Components } from 'react-markdown';
import remarkGfm from 'remark-gfm';
import { BusyIndicator } from '../components/BusyIndicator';
import { ContextMenuSurface } from '../components/ContextMenuSurface';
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
import { conversationTimestamp, formatConversationTimestamp, formatMessageClock, formatTurnDuration, turnTimingKey } from './conversationTiming';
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
      <button type="button" className="btn btn-icon managed-code-copy" aria-label={copyLabel} title={copyLabel} onClick={() => void copy()}>
        {result === 'copied' ? <Check size={14} aria-hidden="true" /> : <Copy size={14} aria-hidden="true" />}
      </button>
    </div>
    <pre id={codeId}>{folded ? <code className={codeClass}>{lines.slice(0, 8).join('\n')}</code> : children}</pre>
    {canFold ? <div className="managed-markdown-code-footer">
      <button type="button" className="btn btn-quiet" aria-controls={codeId} aria-expanded={expanded}
        onClick={() => setExpanded(value => !value)}>{expanded ? '收起代码' : '展开代码 · ' + lines.length + ' 行'}</button>
    </div> : null}
    <span role="status" className={result === 'failed' ? 'managed-markdown-copy-status' : 'sr-only'}>{result === 'copied' ? '已复制' : result === 'failed' ? '复制失败，请选中内容后手动复制。' : ''}</span>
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

const messageTimeDetails = new Intl.DateTimeFormat('zh-CN', {
  year: 'numeric', month: '2-digit', day: '2-digit', hour: '2-digit', minute: '2-digit', second: '2-digit', hour12: false,
});

function fullMessageTime(time: Date, recorded: boolean) {
  return (recorded ? '记录时间 ' : '消息时间 ') + messageTimeDetails.format(time);
}

function MessageActions({ row, content, user, onStage, onInsertMessageReference, onRegenerate, onLinkArtifact, onReturnSideReply, onFork, onHandoff, onEditRevert, onRevert, onBookmark, bookmarked, recoveryOwnsEdit }: {
  row: ManagedEvent;
  content: string; user: boolean; onStage?: (mode: 'edit' | 'quote', selectedText?: string) => void; onRegenerate?: () => void;
  onLinkArtifact?: (button: HTMLButtonElement) => void;
  onReturnSideReply?: () => void;
  onInsertMessageReference?: () => void;
  onFork?: () => void;
  onHandoff?: () => void;
  onEditRevert?: () => void;
  onRevert?: () => void;
  onBookmark?: () => void;
  bookmarked?: boolean;
  recoveryOwnsEdit?: boolean;
}) {
  const [result, setResult] = useState<'copied' | 'failed' | null>(null);
  const timer = useRef<ReturnType<typeof setTimeout> | undefined>(undefined);
  useEffect(() => () => clearTimeout(timer.current), []);
  async function copy(text = content) {
    setResult(await copyText(text).catch(() => false) ? 'copied' : 'failed');
    clearTimeout(timer.current);
    timer.current = setTimeout(() => setResult(null), 2500);
  }
  const [menu, setMenu] = useState<{ x: number; y: number; trigger: HTMLButtonElement; context?: boolean; text?: string }>();
  const [selection, setSelection] = useState<{ x: number; y: number; text: string }>();
  const group = useRef<HTMLDivElement>(null);
  const trigger = useRef<HTMLButtonElement>(null);
  useEffect(() => {
    const article = group.current?.closest('article');
    const body = article?.querySelector(user ? '.managed-message-text' : '.managed-markdown');
    if (!article || !body) return;
    function handle(event: MouseEvent) {
      const target = event.target;
      if (!(target instanceof Element) || event.defaultPrevented || !body?.contains(target)
        || target.closest('a,button,input,textarea,select,summary,img,[contenteditable],[role="button"]')) return;
      const selected = window.getSelection();
      const range = selected?.rangeCount === 1 && !selected.isCollapsed ? selected.getRangeAt(0) : null;
      if (range && !body.contains(range.commonAncestorContainer)) return;
      const text = range ? selected?.toString() : undefined;
      if (event.type === 'contextmenu') {
        const button = trigger.current ?? group.current?.querySelector('button');
        if (!button) return;
        event.preventDefault();
        event.stopPropagation();
        setSelection(undefined);
        setMenu({ trigger: button, x: event.clientX, y: event.clientY, context: true, text: text?.trim() ? text : undefined });
      } else if (event.button === 0 && range && text?.trim()) {
        const box = range.getBoundingClientRect();
        setSelection({ text, x: box.left + box.width / 2, y: box.top > 48 ? box.top - 44 : box.bottom + 6 });
      }
    }
    article.addEventListener('contextmenu', handle);
    article.addEventListener('mouseup', handle);
    return () => {
      article.removeEventListener('contextmenu', handle);
      article.removeEventListener('mouseup', handle);
    };
  }, [user, content]);
  useEffect(() => {
    if (!selection) return;
    const dismiss = () => setSelection(undefined);
    const outside = (event: PointerEvent) => {
      if (!(event.target instanceof Element && event.target.closest('.managed-message-selection'))) dismiss();
    };
    const escape = (event: KeyboardEvent) => { if (event.key === 'Escape') dismiss(); };
    document.addEventListener('pointerdown', outside, true);
    document.addEventListener('keydown', escape);
    const changed = () => { if (window.getSelection()?.toString() !== selection.text) dismiss(); };
    document.addEventListener('selectionchange', changed);
    window.addEventListener('scroll', dismiss, true);
    window.addEventListener('resize', dismiss);
    return () => {
      document.removeEventListener('pointerdown', outside, true);
      document.removeEventListener('keydown', escape);
      document.removeEventListener('selectionchange', changed);
      window.removeEventListener('scroll', dismiss, true);
      window.removeEventListener('resize', dismiss);
    };
  }, [selection]);
  function showMenu(button: HTMLButtonElement) {
    const box = button.getBoundingClientRect();
    setMenu({ trigger: button, x: user ? box.right - 188 : box.left, y: box.bottom + 4 });
  }
  const copyLabel = user ? '复制消息' : '复制回复';
  const draftEdit = user && onStage && !onEditRevert ? () => onStage('edit') : undefined;
  const edit = recoveryOwnsEdit ? undefined : onEditRevert ?? draftEdit;
  const editLabel = onEditRevert ? '从这里编辑' : '编辑消息';
  const overflow = [
    onStage ? { label: '引用为文本', icon: <Quote size={15} />, run: () => onStage('quote') } : null,
    onBookmark ? { label: bookmarked ? '移除书签' : '添加书签', icon: <Bookmark size={15} />, run: onBookmark } : null,
    onRegenerate ? { label: '重新生成', icon: <RotateCcw size={15} />, run: onRegenerate } : null,
    onLinkArtifact ? { label: '关联产物', icon: <Link2 size={15} />, run: () => { if (trigger.current) onLinkArtifact(trigger.current); } } : null,
    onReturnSideReply ? { label: '带回来源草稿', icon: <CornerUpLeft size={15} />, run: onReturnSideReply } : null,
    onFork ? { label: '从这里分支', icon: <GitFork size={15} />, run: onFork } : null,
    onHandoff ? { label: '带摘要新建对话', icon: <CornerUpLeft size={15} />, run: onHandoff } : null,
    onRevert ? { label: '回到这一轮前', icon: <History size={15} />, run: onRevert } : null,
  ];
  const selectedActions = (text: string) => [
    onStage ? { label: '引用选中文本', short: '引用', icon: <Quote size={15} />, run: () => onStage('quote', text) } : null,
    { label: '复制选中文本', short: '复制', icon: <Copy size={15} />, run: () => void copy(text) },
  ];
  const actions = menu?.text ? selectedActions(menu.text) : menu?.context ? [
    content ? { label: copyLabel, icon: <Copy size={15} />, run: () => void copy() } : null,
    onInsertMessageReference ? { label: '插入消息引用', icon: <Link2 size={15} />, run: onInsertMessageReference } : null,
    user && edit ? { label: editLabel, icon: <Pencil size={15} />, run: edit } : null,
    ...overflow,
  ] : overflow;
  const { value, recorded } = conversationTimestamp(row);
  const time = value === undefined ? undefined : new Date(value);
  const timeLabel = time ? fullMessageTime(time, recorded) : undefined;
  const menuLabel = user ? '更多消息操作' : '更多回复操作';
  const hasMore = overflow.some(Boolean);
  if (!content && !time && !hasMore && !onInsertMessageReference && !edit) return null;

  return <div ref={group} className="managed-message-actions" role="group" aria-label={user ? '消息操作' : '回复操作'}>
    {content ? <button type="button" className="btn btn-icon managed-message-quick"
      aria-label={copyLabel} title={copyLabel} onClick={() => void copy()}>
      {result === 'copied' ? <Check size={14} aria-hidden="true" /> : <Copy size={14} aria-hidden="true" />}
    </button> : null}
    {onInsertMessageReference ? <button type="button" className="btn btn-icon managed-message-quick"
      aria-label="引用" title="插入消息引用" onClick={onInsertMessageReference}>
      <Link2 size={14} aria-hidden="true" />
    </button> : null}
    {user && edit ? <button type="button" className="btn btn-icon managed-message-quick"
      aria-label={editLabel} title={editLabel} onClick={edit}>
      <Pencil size={14} aria-hidden="true" />
    </button> : null}
    {hasMore ? <button ref={trigger} type="button" className="btn btn-icon managed-message-more" aria-label={menuLabel} title={menuLabel}
      aria-haspopup="menu" aria-expanded={Boolean(menu)} onClick={event => showMenu(event.currentTarget)}
      onKeyDown={event => {
        if ((event.shiftKey && event.key === 'F10') || event.key === 'ContextMenu') {
          event.preventDefault();
          event.stopPropagation();
          showMenu(event.currentTarget);
        }
      }}><MoreHorizontal size={15} aria-hidden="true" /></button> : null}
    {time ? <time className="managed-message-action-time" dateTime={time.toISOString()} title={timeLabel}
      aria-label={timeLabel}>{formatMessageClock(time)}</time> : null}
    {selection ? createPortal(<div className="managed-message-selection" role="group" aria-label="选中文本操作"
      style={{ left: `clamp(78px, ${selection.x}px, 100vw - 78px)`, top: `clamp(6px, ${selection.y}px, 100dvh - 50px)` }} onMouseDown={event => event.preventDefault()}>
      {selectedActions(selection.text).map(action => action && <button key={action.label} type="button" aria-label={action.label}
        onClick={() => { setSelection(undefined); action.run(); }}>{action.icon}{action.short}</button>)}
    </div>, group.current?.closest('dialog:modal') ?? document.body) : null}
    {menu && actions.some(Boolean) ? <ContextMenuSurface label={menu.text ? '选中文本操作' : menuLabel} anchor={menu} onClose={() => setMenu(undefined)}>{close => <>
      {actions.map(action => action ? <button key={action.label} className="managed-message-menu-item" type="button" role="menuitem"
        onClick={() => { close(); action.run(); }}>{action.icon}<span>{action.label}</span></button> : null)}
      {time && !menu.text ? <div className="managed-message-menu-time" role="presentation">
        <Clock size={13} aria-hidden="true" /><time dateTime={time.toISOString()}>{timeLabel}</time>
      </div> : null}
    </>}</ContextMenuSurface> : null}
    <span className={result === 'failed' ? 'managed-message-copy-error' : 'sr-only'} role="status">
      {result === 'copied' ? (user ? '消息已复制' : '回复已复制') : result === 'failed' ? '复制失败，请选中内容后手动复制。' : ''}
    </span>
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

function ToolResult({ sequence, status, summary, children, openInSidebar, compact }: {
  sequence: number;
  status: ActivityStatus;
  summary: ReactNode;
  children: () => ReactNode;
  openInSidebar?: (button: HTMLButtonElement) => void;
  compact?: boolean;
}) {
  const [open, setOpen] = useState(false);
  const disclosure = <details className={compact ? 'managed-tool-result managed-command-result' : 'managed-tool-result'} data-sequence={sequence} onToggle={event => setOpen(event.currentTarget.open)}>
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

function needsSidebar(review: ManagedFileReview | ManagedNativeEditReview | ManagedNativePatchReview) {
  if (review.truncated) return true;
  if (review.kind === 'file_change') return review.unified_diff.split('\n', 21).length > 20;
  if (review.kind === 'file_edit') return review.fragments.some(fragment =>
    fragment.old_text.split('\n', 21).length > 20 || fragment.new_text.split('\n', 21).length > 20);
  return review.changes.some(change => change.diff.split('\n', 21).length > 20);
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

export const ManagedConversationTimeline = memo(function ManagedConversationTimeline({ deliveryReviews, entries, elapsed, terminalTurns, provider, activeTurn, resources, onStageMessage, onInsertMessageReference, onLocateMessageReference, regenerate, onLinkArtifact, onOpenWorkflowRun, onOpenResult, onReturnSideReply, onFork, onHandoff, onEditRevert, onRevert, completedTurns, onBookmark, bookmarks, messageFeedback }: {
  entries: ManagedEvent[];
  elapsed?: ReadonlyMap<string, number>;
  terminalTurns: ReadonlySet<string>;
  provider: string;
  activeTurn: string;
  resources?: ConversationResourceAccess;
  onStageMessage?: (row: ManagedEvent, mode: 'edit' | 'quote', selectedText?: string) => void;
  onInsertMessageReference?: (row: ManagedEvent) => void;
  onLocateMessageReference?: (reference: MessageReference) => void;
  regenerate?: { answerSequence: number; run: () => void };
  onLinkArtifact?: (row: ManagedEvent, button: HTMLButtonElement) => void;
  onOpenWorkflowRun?: (runId: string) => void;
  deliveryReviews?: readonly { sequence: number }[];
  onOpenResult?: (sequence: number, button: HTMLButtonElement) => void;
  onReturnSideReply?: (row: ManagedEvent) => void;
  onFork?: (turn: string) => void;
  onHandoff?: (turn: string) => void;
  onEditRevert?: (row: ManagedEvent) => void;
  onRevert?: (turn: string) => void;
  completedTurns?: ReadonlySet<string>;
  onBookmark?: (sequence: number) => void;
  bookmarks?: readonly number[];
  messageFeedback?: ReadonlyMap<number, ReactNode>;
}) {
  const { pairs, consumed } = pairManagedActivities(entries);
  const visibleRows = entries.filter(row => !consumed.has(row.sequence));
  const shownTime = new Set<string>();
  const shownDuration = new Set<string>();
  const processes = new Map<string, { steps: ManagedEvent[]; toolCount: number }>();
  const grouped = new Set<number>();
  const pendingService = new Map<string, ManagedEvent>();
  for (const row of visibleRows) {
    const event = row.event;
    const scope = event.runtime_provider && event.provider_session_id
      ? JSON.stringify([event.runtime_provider, event.provider_session_id]) : undefined;
    if (event.event_type === 'host.service.switched') {
      if (scope) pendingService.set(scope, row);
      continue;
    }
    const key = turnTimingKey(row);
    if (!key) continue;
    const service = scope ? pendingService.get(scope) : undefined;
    if (scope && service) pendingService.delete(scope);
    const completion = pairs.get(row.sequence)?.event.payload
      ?? (event.event_type === 'tool.completed' ? event.payload : undefined);
    const review = completion && completedToolReview(completion, event.payload);
    // A complete change may join the process only while its exact entry remains
    // directly accessible in the reply. Partial, failed and older reviews stay visible.
    const delivered = review && review.kind !== 'command_result' && !review.truncated
      && deliveryReviews?.some(item => item.sequence === (pairs.get(row.sequence)?.sequence ?? row.sequence));
    const groupTool = terminalTurns.has(key) && completion?.outcome === 'succeeded'
      && (!review || delivered || (review.kind === 'command_result' && review.exit_code === 0));
    if (!service && !groupTool) continue;
    const process = processes.get(key) ?? { steps: [], toolCount: 0 };
    if (service) process.steps.push(service);
    if (groupTool) {
      process.steps.push(row);
      process.toolCount += 1;
      grouped.add(row.sequence);
    }
    processes.set(key, process);
  }
  const processAt = new Map<string, number>();
  for (const row of visibleRows) {
    const kind = row.event.event_type;
    const key = turnTimingKey(row);
    if (key && !processAt.has(key) && (grouped.has(row.sequence) || kind === 'message.assistant'
      || kind.startsWith('tool.') || kind === 'host.workflow_artifact')) processAt.set(key, row.sequence);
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
      const stage = onStageMessage ? (mode: 'edit' | 'quote', selectedText?: string) => onStageMessage(row, mode, selectedText) : undefined;
      if (kind === 'host.executor.switched' && payload.from && payload.to) {
        return <div key={sequence} data-sequence={sequence} className="workspace-conversations-feedback">
          {managedProviderNames[payload.from] || payload.from} → {managedProviderNames[payload.to] || payload.to}
        </div>;
      }
      if (kind === 'skill.received') return <div key={sequence} className="workspace-conversations-feedback" role="status">
        {payload.skills?.map(skill => <small key={skill.id}>
          {skill.delivery === 'guidance' ? '指导已随消息接收' : '已接收原生技能引用'} · {skill.name}{skill.package ? ` · v${skill.package.version}` : ''}
        </small>)}
      </div>;
      if (kind === 'host.service.switched') return <p key={sequence} className="managed-turn-service">已更新本轮的 AI 服务连接</p>;
      if (kind === 'message.user') return <article key={sequence} data-sequence={sequence} className="user">
        <strong className="managed-message-author">你</strong>
        <div className="managed-user-bubble">
          <p className="managed-message-text">{linkedMessage(payload.content ?? '')}</p>
          {payload.image_count ? <small className="managed-message-attachment">包含 {payload.image_count} 张图片</small> : null}
          {payload.skills?.map(skill => <small key={skill.id} className="managed-message-attachment">
            {skill.delivery === 'guidance' ? '指导已随消息接收' : '已接收原生技能引用'} · {skill.name}{skill.package ? ` · v${skill.package.version}` : ''}
          </small>)}
        </div>
        <MessageActions row={row} content={payload.content ?? ''} user onStage={payload.content ? stage : undefined} recoveryOwnsEdit={messageFeedback?.has(sequence)}
          bookmarked={bookmarks?.includes(sequence)} onBookmark={onBookmark && (() => onBookmark(sequence))}
          onInsertMessageReference={onInsertMessageReference ? () => onInsertMessageReference(row) : undefined}
          onEditRevert={onEditRevert && turn && completedTurns?.has(turn) && !payload.image_count ? () => onEditRevert(row) : undefined}
          onRevert={onRevert && turn && completedTurns?.has(turn) ? () => onRevert(turn) : undefined} />
        {messageFeedback?.get(sequence)}
      </article>;
      if (kind === 'message.assistant') return <article key={sequence} data-sequence={sequence} className="assistant">
        <strong className="managed-message-author sr-only">{event.runtime_provider ? managedProviderNames[event.runtime_provider] || event.runtime_provider : provider}</strong>
        <AssistantMarkdown content={payload.content ?? ''} />
        {payload.content ? <MessageActions row={row} content={payload.content} user={false} onStage={stage}
          bookmarked={bookmarks?.includes(sequence)} onBookmark={onBookmark && (() => onBookmark(sequence))}
          onInsertMessageReference={onInsertMessageReference ? () => onInsertMessageReference(row) : undefined}
          onRegenerate={regenerate?.answerSequence === sequence ? regenerate.run : undefined}
          onReturnSideReply={onReturnSideReply && turn && completedTurns?.has(turn) ? () => onReturnSideReply(row) : undefined}
          onFork={onFork && turn && completedTurns?.has(turn) ? () => onFork(turn) : undefined}
          onHandoff={!onFork && onHandoff && turn && completedTurns?.has(turn) ? () => onHandoff(turn) : undefined}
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
          if (status === 'succeeded') state = '已应用';
          break;
        case 'command_result':
          label = '执行命令';
          break;
      }
      const activity = <ToolActivity status={status} label={label} state={state} scope={scope} />;
      if (review && review.kind !== 'command_result' && onOpenResult && needsSidebar(review)) {
        return <button type="button" key={sequence} data-sequence={sequence} data-outcome={status}
          className="managed-tool-activity managed-tool-open" title="在右侧查看结果"
          onClick={event => onOpenResult(paired?.sequence ?? sequence, event.currentTarget)}>
          {activity}<PanelRight size={14} aria-hidden="true" />
        </button>;
      }
      if (review) return <ToolResult key={`${session_id}:${sequence}`} sequence={sequence} status={status} summary={activity}
        compact={review.kind === 'command_result'}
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
  let previousPrompt: number | undefined;
  for (const row of visibleRows) {
    const kind = row.event.event_type;
    if (kind === 'host.service.switched') continue;

    const key = turnTimingKey(row);
    if (kind === 'message.user' && (!key || !shownTime.has(key))) {
      const { value, recorded } = conversationTimestamp(row);
      if (value !== undefined) {
        if (key) shownTime.add(key);
        const date = new Date(value);
        const nearby = previousPrompt !== undefined && value >= previousPrompt && value - previousPrompt < 10 * 60_000
          && new Date(previousPrompt).toDateString() === date.toDateString();
        if (!nearby) {
          const label = fullMessageTime(date, recorded);
          timeline.push(<div className="managed-turn-time" key={`time:${row.sequence}`}>
            <time dateTime={date.toISOString()} title={label} aria-label={label}>{formatConversationTimestamp(value)}</time>
          </div>);
        }
      }
      previousPrompt = value;
    }

    if (key && processAt.get(key) === row.sequence) {
      const duration = durationLabel(row, true);
      const process = processes.get(key);
      if (process) {
        const tools = process.toolCount;
        timeline.push(<details className="managed-turn-process" key={`process:${key}`}>
          <summary>{tools ? <ChevronRight size={13} aria-hidden="true" /> : null}
            <span className="managed-process-title">{duration ?? (tools ? '执行过程' : '轮次详情')}</span>
            {tools > 0 && <span title={process.steps.map(step => step.event.payload.label).filter(Boolean).join('、')}>
              {' · '}{tools} 步已完成{(() => {
                const labels = [...new Set(process.steps.flatMap(step => step.event.payload.label || []))];
                return labels.length && labels.join('、').length <= 30 ? ' · ' + labels.join('、') : '';
              })()}</span>}{duration && !tools ? <span className="sr-only"> · 轮次详情</span> : null}
          </summary>
          {process.steps.map(step => renderRow(step))}
        </details>);
      } else if (duration) {
        timeline.push(<p className="managed-turn-process managed-turn-duration" key={`duration:${key}`}>{duration}</p>);
      }
    }
    if (!grouped.has(row.sequence)) timeline.push(renderRow(row));
  }
  return <ResourceContext.Provider value={resources}>
    {timeline}
  </ResourceContext.Provider>;
});
