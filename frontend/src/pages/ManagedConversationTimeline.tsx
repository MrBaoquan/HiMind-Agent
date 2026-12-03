import { createContext, isValidElement, memo, useContext, useEffect, useRef, useState, type ReactNode } from 'react';
import { Check, ChevronRight, CircleAlert, Copy, CornerUpLeft, FolderOpen, GitFork, History, Link2, PanelRight, Pencil, Quote, RotateCcw, Wrench } from 'lucide-react';
import Markdown, { type Components } from 'react-markdown';
import remarkGfm from 'remark-gfm';
import { BusyIndicator } from '../components/BusyIndicator';
import { copyText } from '../lib/clipboard';
import { agentApi } from '../services/agentApi';
import { managedProviderNames, managedSessions, type ManagedCommandReview, type ManagedEvent, type ManagedFileReview, type ManagedNativeEditReview, type ManagedNativePatchReview, type ManagedWorkflowArtifact } from '../services/managedSessions';
import { pairManagedActivities } from './managedConversationModel';
import { completedToolReview, workflowArtifactFor, type ManagedConversationResult } from './managedToolReview';
import { managedLocalFilePath, managedLocalResultPath } from './managedLocalResults';
import { UnifiedDiff } from './ConversationDiff';
import type { DiffCommentControls } from './conversationReviewComments';
import { messageReferences, type MessageReference } from './conversationMessageReferences';
import './ManagedConversationTimeline.css';

const markdownPlugins = [remarkGfm];
const RevealResultContext = createContext<((path: string) => Promise<void>) | undefined>(undefined);

function RevealResult({ path, compact = false }: { path: string; compact?: boolean }) {
  const reveal = useContext(RevealResultContext);
  const [state, setState] = useState('');
  const operation = useRef(0);
  useEffect(() => () => { operation.current += 1; }, [path]);
  const target = managedLocalFilePath(path);
  if (!reveal || !target) return null;
  async function open() {
    const version = ++operation.current;
    setState('opening');
    try {
      await reveal!(target!);
      if (version === operation.current) setState('已打开文件夹。');
    } catch (error) {
      if (version !== operation.current) return;
      const detail = String(error);
      setState(detail.includes('NOT_FOUND') ? '文件或目录已不存在。'
        : detail.includes('OUTSIDE_WORKSPACE') ? '此路径不在当前会话工作区内。'
        : /PATH_INVALID|REPARSE_POINT/.test(detail) ? '此路径无法从对话中打开。' : '未能打开文件夹，请重试。');
    }
  }
  return <span className={`managed-result-action${compact ? ' is-compact' : ''}`}>
    <button type="button" className="btn" aria-label={`在文件夹中查看：${path}`} title={path} disabled={state === 'opening'} aria-busy={state === 'opening'} onClick={() => void open()}>
      {state === 'opening' ? <BusyIndicator size={14} /> : <FolderOpen size={14} aria-hidden="true" />}{compact ? null : '在文件夹中查看'}
    </button>
    <span role="status">{state === 'opening' ? '正在打开文件夹…' : state}</span>
  </span>;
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
  const local = managedLocalResultPath(href);
  if (local) return <span className="managed-local-result">{children}<RevealResult path={local} /></span>;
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
  if (!raw) return <pre>{children}</pre>;
  return <CopyableCode code={code.replace(/\n$/, '')} language={raw.className?.match(/^language-([\w+#.-]+)$/)?.[1]}>{children}</CopyableCode>;
}

function CopyableCode({ code, language, copyLabel = '复制代码', heading, children }: {
  code: string; language?: string; copyLabel?: string; heading?: ReactNode; children?: ReactNode;
}) {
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
    <pre>{children}</pre>
    <span role="status" className="managed-markdown-copy-status">{result === 'copied' ? '已复制' : result === 'failed' ? '复制失败，请选中内容后手动复制。' : ''}</span>
  </div>;
}

const markdownComponents: Components = {
  a: MarkdownLink,
  img: ({ alt }) => alt ? <span>{alt}</span> : null,
  pre: CodeBlock,
  table: ({ children }) => <div className="managed-markdown-table"><table>{children}</table></div>,
};

export const AssistantMarkdown = memo(function AssistantMarkdown({ content }: { content: string }) {
  return <div className="managed-markdown">
    <Markdown remarkPlugins={markdownPlugins} components={markdownComponents} skipHtml urlTransform={value => webLink(value) || (managedLocalResultPath(value) ? value : '')}>{content}</Markdown>
  </div>;
});

function MessageActions({ content, user, onStage, onInsertMessageReference, onRegenerate, onLinkArtifact, onReturnSideReply, onFork, onHandoff, onEditRevert, onRevert }: {
  content: string; user: boolean; onStage?: (mode: 'edit' | 'quote') => void; onRegenerate?: () => void;
  onLinkArtifact?: (button: HTMLButtonElement) => void;
  onReturnSideReply?: () => void;
  onInsertMessageReference?: () => void;
  onFork?: () => void;
  onHandoff?: () => void;
  onEditRevert?: () => void;
  onRevert?: () => void;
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
    <button type="button" className="btn btn-icon" aria-label={copyLabel} title={copyLabel} onClick={() => void copy()}>
      {result === 'copied' ? <Check size={15} aria-hidden="true" /> : <Copy size={15} aria-hidden="true" />}
    </button>
    {onStage ? <button type="button" className="btn btn-icon" aria-label="引用到草稿" title="引用到草稿" onClick={() => onStage('quote')}><Quote size={15} aria-hidden="true" /></button> : null}
    {onInsertMessageReference ? <button type="button" className="btn btn-icon" aria-label="插入消息引用" title="插入可跳转的消息引用" onClick={onInsertMessageReference}><Link2 size={15} aria-hidden="true" /></button> : null}
    {user && onStage ? <button type="button" className="btn btn-icon" aria-label="编辑后重发" title="编辑后重发" onClick={() => onStage('edit')}><Pencil size={15} aria-hidden="true" /></button> : null}
    {onRegenerate ? <button type="button" className="btn btn-icon" aria-label="重新生成回复" title="重新生成回复（添加一轮对话）" onClick={onRegenerate}><RotateCcw size={15} aria-hidden="true" /></button> : null}
    {onLinkArtifact ? <button type="button" className="btn btn-icon" aria-label="关联工作流产物" title="关联工作流产物" onClick={event => onLinkArtifact(event.currentTarget)}><Link2 size={15} aria-hidden="true" /></button> : null}
    {onReturnSideReply ? <button type="button" className="btn btn-icon" aria-label="带回来源草稿" title="带回来源草稿" onClick={onReturnSideReply}><CornerUpLeft size={15} aria-hidden="true" /></button> : null}
    {onFork ? <button type="button" className="btn btn-icon" aria-label="从此轮创建分支" title="从此轮创建分支" onClick={onFork}><GitFork size={15} aria-hidden="true" /></button> : null}
    {onHandoff ? <button type="button" className="btn btn-icon" aria-label="从此轮交接" title="从此轮交接" onClick={onHandoff}><CornerUpLeft size={15} aria-hidden="true" /></button> : null}
    {onEditRevert ? <button type="button" className="btn btn-icon" aria-label="编辑并回滚到此轮" title="编辑并回滚到此轮" onClick={onEditRevert}><History size={15} aria-hidden="true" /></button> : null}
    {onRevert ? <button type="button" className="btn btn-icon" aria-label="回滚到此轮之前" title="回滚到此轮之前" onClick={onRevert}><History size={15} aria-hidden="true" /></button> : null}
    <span role="status">{result === 'copied' ? (user ? '消息已复制' : '回复已复制') : result === 'failed' ? '复制失败，请选中内容后手动复制。' : ''}</span>
  </div>;
}

function WorkflowArtifactReview({ row, artifact, onOpen }: { row: ManagedEvent; artifact: ManagedWorkflowArtifact; onOpen?: (runId: string) => void }) {
  const [checking, setChecking] = useState(false);
  const [issue, setIssue] = useState('');
  const mounted = useRef(false);
  useEffect(() => {
    mounted.current = true;
    return () => { mounted.current = false; };
  }, []);
  async function open() {
    if (!onOpen || checking) return;
    setChecking(true);
    setIssue('');
    try {
      const origin = await managedSessions.artifactSource(row.session_id, row.sequence);
      if (!mounted.current) return;
      if (origin.run_id !== artifact.run_id || origin.artifact_id !== artifact.artifact_id) throw new Error('SESSION_ARTIFACT_SOURCE_CHANGED');
      onOpen(origin.run_id);
    } catch (error) {
      if (mounted.current) setIssue(String(error).includes('VERIFICATION_FAILED')
        ? '源产物未通过验证。它可能已变更或丢失。'
        : '无法打开来源运行，请重试。');
    } finally {
      if (mounted.current) setChecking(false);
    }
  }
  return <section className="managed-file-review" aria-label="工作流产物">
    <ResultHeading title={artifact.name} meta={artifact.workflow_id} />
    <p className="managed-file-review-hashes"><span>产物摘要 <code title={artifact.sha256}>{artifact.sha256.slice(0, 12)}</code></span></p>
    {onOpen ? <button type="button" className="btn" disabled={checking} onClick={() => void open()}>
      {checking ? <><BusyIndicator size={14} />正在验证产物…</> : '查看来源运行'}
    </button> : null}
    {issue ? <p role="alert">{issue}</p> : null}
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

function ResultHeading({ title, meta, path, compact = false }: { title: string; meta: string; path?: string; compact?: boolean }) {
  return <div className="managed-file-review-heading">
    <strong>{title}</strong>
    <span>{meta}</span>
    {path ? <RevealResult path={path} compact={compact} /> : null}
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
          compact={compact} path={operation !== 'delete' ? path : undefined} />;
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

export function ManagedResultContent({ result, fileIndex, onRevealResult, onOpenWorkflowRun, comments }: {
  result: ManagedConversationResult;
  fileIndex?: number;
  onRevealResult?: (path: string) => Promise<void>;
  onOpenWorkflowRun?: (runId: string) => void;
  comments?: TurnCommentControls;
}) {
  return <RevealResultContext.Provider value={onRevealResult}>
    {result.kind === 'artifact' ? <WorkflowArtifactReview row={result.row} artifact={result.artifact} onOpen={onOpenWorkflowRun} />
      : result.review.kind === 'file_change' ? <FileReview review={result.review} sidebar comments={comments} />
      : result.review.kind === 'file_edit' ? <NativeEditReview review={result.review} />
      : <NativeResultReview review={result.review} fileIndex={fileIndex} comments={comments} />}
  </RevealResultContext.Provider>;
}

export function ManagedConversationPreview({ content, continuation, provider }: { content: string; continuation?: string | null; provider: string }) {
  return <article className="assistant managed-conversation-preview" aria-live="off">
    <strong className="managed-message-author">{provider} · 生成中</strong>
    <AssistantMarkdown content={content} />
    {continuation ? <>
      <p className="managed-markdown-notice">中段将在回复完成后显示。</p>
      <AssistantMarkdown content={continuation} />
    </> : null}
  </article>;
}

export const ManagedConversationTimeline = memo(function ManagedConversationTimeline({ entries, provider, activeTurn, onRevealResult, onStageMessage, onInsertMessageReference, onLocateMessageReference, regenerate, onLinkArtifact, onOpenWorkflowRun, onOpenResult, onReturnSideReply, onFork, onHandoff, onEditRevert, onRevert, completedTurns }: {
  entries: ManagedEvent[];
  provider: string;
  activeTurn: string;
  onRevealResult?: (path: string) => Promise<void>;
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
}) {
  const { pairs, consumed } = pairManagedActivities(entries);
  const visibleRows = entries.filter(row => !consumed.has(row.sequence));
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
      const stamp = new Date(/^\d+$/.test(row.observed_at) ? Number(row.observed_at) * 1000 : row.observed_at);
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
        {Number.isNaN(stamp.getTime()) ? null : <time className="managed-prompt-time" dateTime={stamp.toISOString()}>{stamp.toLocaleTimeString('zh-CN', { hour: '2-digit', minute: '2-digit' })}</time>}
        <div className="managed-user-bubble">
          <p className="managed-message-text">{linkedMessage(payload.content ?? '')}</p>
          {payload.image_count ? <small className="managed-message-attachment">包含 {payload.image_count} 张图片</small> : null}
        </div>
        {payload.content ? <MessageActions content={payload.content} user onStage={stage}
          onInsertMessageReference={onInsertMessageReference ? () => onInsertMessageReference(row) : undefined}
          onEditRevert={onEditRevert && turn && completedTurns?.has(turn) && !payload.image_count ? () => onEditRevert(row) : undefined}
          onRevert={onRevert && turn && completedTurns?.has(turn) ? () => onRevert(turn) : undefined} /> : null}
      </article>;
      if (kind === 'message.assistant') return <article key={sequence} data-sequence={sequence} className="assistant">
        <strong className="managed-message-author sr-only">{event.runtime_provider ? managedProviderNames[event.runtime_provider] || event.runtime_provider : provider}</strong>
        <AssistantMarkdown content={payload.content ?? ''} />
        {payload.content ? <MessageActions content={payload.content} user={false} onStage={stage}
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
        const activity = <ToolActivity status="ended" label={artifact.name} state="由你关联" scope="工作流产物" />;
        return <ToolResult key={sequence} sequence={sequence} status="ended" summary={activity}
          openInSidebar={onOpenResult ? button => onOpenResult(sequence, button) : undefined}>
          {() => <WorkflowArtifactReview row={row} artifact={artifact} onOpen={onOpenWorkflowRun} />}
        </ToolResult>;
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
      timeline.push(<details className="managed-turn-process" key={ordinary[0].row.sequence}>
        <summary data-sequence={ordinary[0].row.sequence}><ChevronRight size={13} aria-hidden="true" />执行过程 · {completed.length} 步</summary>
        {ordinary.map(({ row }) => renderRow(row))}
      </details>);
      deliveries.push(...completed.filter(step => step.hasResult));
    } else {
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
    else timeline.push(renderRow(row));
    if (event.event_type === 'message.assistant') flushDeliveries();
  }
  flushCompleted();
  flushDeliveries();
  return <RevealResultContext.Provider value={onRevealResult}>
    {timeline}
  </RevealResultContext.Provider>;
});
