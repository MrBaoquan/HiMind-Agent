import { createContext, isValidElement, memo, useContext, useEffect, useRef, useState, type ReactNode } from 'react';
import { Check, ChevronRight, CircleAlert, Copy, FolderOpen, Wrench } from 'lucide-react';
import Markdown, { type Components } from 'react-markdown';
import remarkGfm from 'remark-gfm';
import { BusyIndicator } from '../components/BusyIndicator';
import { copyText } from '../lib/clipboard';
import { agentApi } from '../services/agentApi';
import type { ManagedCommandReview, ManagedEvent, ManagedFileReview, ManagedNativeEditReview, ManagedNativePatchReview } from '../services/managedSessions';
import { pairManagedActivities } from './managedConversationModel';
import { readManagedFileReview } from './managedToolReview';
import { managedLocalFilePath, managedLocalResultPath } from './managedLocalResults';
import './ManagedConversationTimeline.css';

const markdownPlugins = [remarkGfm];
const RevealResultContext = createContext<((path: string) => Promise<void>) | undefined>(undefined);

function RevealResult({ path }: { path: string }) {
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
  return <span className="managed-result-action">
    <button type="button" className="btn" aria-label={`在文件夹中查看：${path}`} title={path} disabled={state === 'opening'} aria-busy={state === 'opening'} onClick={() => void open()}>
      {state === 'opening' ? <BusyIndicator size={14} /> : <FolderOpen size={14} aria-hidden="true" />}在文件夹中查看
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

function CopyableCode({ code, language, copyLabel = '复制代码', children }: { code: string; language?: string; copyLabel?: string; children?: ReactNode }) {
  const [result, setResult] = useState<'copied' | 'failed' | null>(null);
  const timer = useRef<ReturnType<typeof setTimeout> | undefined>(undefined);
  useEffect(() => () => clearTimeout(timer.current), []);
  async function copy() {
    const copied = await copyText(code).catch(() => false);
    setResult(copied ? 'copied' : 'failed');
    clearTimeout(timer.current);
    timer.current = setTimeout(() => setResult(null), 2500);
  }
  return <div className="managed-markdown-code">
    <div className="managed-markdown-code-bar">
      <span>{language || '代码'}</span>
      <button type="button" className="btn" onClick={() => void copy()}>
        {result === 'copied' ? <Check size={14} aria-hidden="true" /> : <Copy size={14} aria-hidden="true" />}{copyLabel}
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

const AssistantMarkdown = memo(function AssistantMarkdown({ content }: { content: string }) {
  return <div className="managed-markdown">
    <Markdown remarkPlugins={markdownPlugins} components={markdownComponents} skipHtml urlTransform={value => webLink(value) || (managedLocalResultPath(value) ? value : '')}>{content}</Markdown>
  </div>;
});

function CopyReply({ content }: { content: string }) {
  const [result, setResult] = useState<'copied' | 'failed' | null>(null);
  const timer = useRef<ReturnType<typeof setTimeout> | undefined>(undefined);
  useEffect(() => () => clearTimeout(timer.current), []);
  async function copy() {
    setResult(await copyText(content).catch(() => false) ? 'copied' : 'failed');
    clearTimeout(timer.current);
    timer.current = setTimeout(() => setResult(null), 2500);
  }
  return <div className="managed-message-actions">
    <button type="button" className="btn btn-icon" aria-label="复制回复" title="复制回复" onClick={() => void copy()}>
      {result === 'copied' ? <Check size={15} aria-hidden="true" /> : <Copy size={15} aria-hidden="true" />}
    </button>
    <span role="status">{result === 'copied' ? '回复已复制' : result === 'failed' ? '复制失败，请选中内容后手动复制。' : ''}</span>
  </div>;
}

function FileReview({ review, children, sequence }: { review: ManagedFileReview; children: ReactNode; sequence: number }) {
  const [open, setOpen] = useState(false);
  const lines = open ? review.unified_diff.split('\n') : [];
  return <details className="managed-tool-result" data-sequence={sequence} onToggle={event => setOpen(event.currentTarget.open)}>
    <summary className="managed-tool-activity"><ChevronRight size={14} aria-hidden="true" className="managed-tool-disclosure" />{children}</summary>
    {open ? <section className="managed-file-review" aria-label={`${review.path} 的文件变更`}>
      <div className="managed-file-review-heading">
        <strong>{review.path}</strong>
        <span>−{review.removed_lines} / +{review.added_lines} 行</span>
        <RevealResult path={review.path} />
      </div>
      <p className="managed-file-review-check"><Check size={14} aria-hidden="true" />文件回读校验通过<span>已核对写入内容；未运行语法检查或测试。</span></p>
      <p className="managed-file-review-hashes">
        <span>修改前 <code title={review.before_sha256}>{review.before_sha256.slice(0, 12)}</code></span>
        <span>修改后 <code title={review.after_sha256}>{review.after_sha256.slice(0, 12)}</code></span>
      </p>
      {review.truncated ? <p className="managed-file-review-notice" role="note">差异较长，仅显示部分内容。完整文件请在项目中核对。</p> : null}
      {review.unified_diff ? <CopyableCode code={review.unified_diff} language={review.truncated ? '差异预览' : '文件差异'} copyLabel={review.truncated ? '复制预览' : '复制差异'}>
        <code>{lines.map((line, index) => <span key={index} className={
          line.startsWith('+') && !line.startsWith('+++') ? 'managed-diff-added' : line.startsWith('-') && !line.startsWith('---') ? 'managed-diff-removed' : undefined
        }>{line}{index < lines.length - 1 ? '\n' : ''}</span>)}</code>
      </CopyableCode> : <p className="managed-file-review-notice">文件内容未变化。</p>}
    </section> : null}
  </details>;
}

function NativeEditReview({ review, children, sequence }: { review: ManagedNativeEditReview; children: ReactNode; sequence: number }) {
  const [open, setOpen] = useState(false);
  return <details className="managed-tool-result" data-sequence={sequence} onToggle={event => setOpen(event.currentTarget.open)}>
    <summary className="managed-tool-activity"><ChevronRight size={14} aria-hidden="true" className="managed-tool-disclosure" />{children}</summary>
    {open ? <section className="managed-file-review" aria-label={`${review.path} 的编辑结果`}>
      <div className="managed-file-review-heading"><strong>{review.path}</strong><span>原生编辑结果</span></div>
      <RevealResult path={review.path} />
      <p className="managed-file-review-check"><Check size={14} aria-hidden="true" />编辑已完成<span>以下片段由执行器在编辑后返回；未运行检查或测试。</span></p>
      <p className="managed-file-review-notice">片段已统一换行，不包含原始行号，不能直接用作补丁。</p>
      {review.truncated ? <p className="managed-file-review-notice" role="note">内容较长，仅显示部分片段。完整文件请在项目中核对。</p> : null}
      {review.fragments.map((fragment, index) => <div key={index} className="managed-native-fragment">
        {review.fragments.length > 1 ? <strong>片段 {index + 1}</strong> : null}
        <CopyableCode code={fragment.old_text} language="修改前" copyLabel="复制修改前"><code>{fragment.old_text || '（空内容）'}</code></CopyableCode>
        <CopyableCode code={fragment.new_text} language="修改后" copyLabel="复制修改后"><code>{fragment.new_text || '（空内容）'}</code></CopyableCode>
      </div>)}
    </section> : null}
  </details>;
}

function NativeResultReview({ review, children, sequence, failed }: { review: ManagedCommandReview | ManagedNativePatchReview; children: ReactNode; sequence: number; failed: boolean }) {
  const [open, setOpen] = useState(false);
  const isCommand = review.kind === 'command_result';
  return <details className="managed-tool-result" data-sequence={sequence} onToggle={event => setOpen(event.currentTarget.open)}>
    <summary className="managed-tool-activity" data-outcome={failed ? 'failed' : undefined}><ChevronRight size={14} aria-hidden="true" className="managed-tool-disclosure" />{children}</summary>
    {open ? <section className="managed-file-review" aria-label={isCommand ? '命令结果' : '原生文件变更'}>
      {isCommand ? <>
        <div className="managed-file-review-heading">
          <strong>{review.cwd === '.' ? '工作区根目录' : review.cwd || '工作目录未提供'}</strong>
          <span>{review.exit_code === null ? '退出码未知' : `退出码 ${review.exit_code}`}</span>
        </div>
        <CopyableCode code={review.command} language="命令" copyLabel="复制命令"><code>{review.command}</code></CopyableCode>
        <div className="managed-native-fragment">
          {review.output ? <CopyableCode code={review.output} language="原生输出" copyLabel="复制输出"><code>{review.output}</code></CopyableCode>
            : <p className="managed-file-review-notice">没有输出。</p>}
        </div>
      </> : review.changes.map(({ path, operation, diff }, index) => <div key={index} className="managed-native-fragment">
        <div className="managed-file-review-heading"><strong>{path}</strong><span>{{ add: '新增', update: '修改', delete: '删除' }[operation]}</span>{operation !== 'delete' ? <RevealResult path={path} /> : null}</div>
        {diff ? <CopyableCode code={diff} language="原生差异" copyLabel="复制预览"><code>{diff.split('\n').map((line, index, lines) =>
          <span key={index} className={line.startsWith('+') && !line.startsWith('+++') ? 'managed-diff-added' : line.startsWith('-') && !line.startsWith('---') ? 'managed-diff-removed' : undefined}>{line}{index < lines.length - 1 ? '\n' : ''}</span>
        )}</code></CopyableCode> : <p className="managed-file-review-notice">执行器未返回差异文本。</p>}
      </div>)}
      {review.truncated ? <p className="managed-file-review-notice" role="note">内容较长，仅显示部分内容。</p> : null}
    </section> : null}
  </details>;
}

export function ManagedConversationPreview({ content, provider }: { content: string; provider: string }) {
  return <article className="assistant managed-conversation-preview" aria-live="off">
    <strong className="managed-message-author">{provider} · 生成中</strong>
    <AssistantMarkdown content={content} />
  </article>;
}

export const ManagedConversationTimeline = memo(function ManagedConversationTimeline({ entries, provider, activeTurn, onRevealResult }: {
  entries: ManagedEvent[];
  provider: string;
  activeTurn: string;
  onRevealResult?: (path: string) => Promise<void>;
}) {
  const { pairs, consumed } = pairManagedActivities(entries);
  return <RevealResultContext.Provider value={onRevealResult}>
    {entries.map(({ session_id, sequence, event }) => {
      if (consumed.has(sequence)) return null;
      const { event_type: kind, payload, turn_id: turn } = event;
      if (kind === 'message.user') return <article key={sequence} data-sequence={sequence} className="user">
        <strong className="managed-message-author">你</strong>
        <p className="managed-message-text">{payload.content}</p>
        {payload.image_count ? <small className="managed-message-attachment">包含 {payload.image_count} 张图片</small> : null}
      </article>;
      if (kind === 'message.assistant') return <article key={sequence} data-sequence={sequence} className="assistant">
        <strong className="managed-message-author">{provider}</strong>
        <AssistantMarkdown content={payload.content ?? ''} />
        {payload.content ? <CopyReply content={payload.content} /> : null}
      </article>;
      const completion = pairs.get(sequence)?.event.payload;
      const running = !completion && kind === 'tool.started' && activeTurn === turn && payload.activity_id;
      const outcome = completion?.outcome ?? payload.outcome;
      const failed = outcome === 'failed';
      const unknown = outcome === 'unknown';
      const icon = running ? <BusyIndicator size={14} /> : failed || unknown ? <CircleAlert size={14} aria-hidden="true" /> : <Wrench size={14} aria-hidden="true" />;
      const observedReview = completion || kind === 'tool.completed' ? readManagedFileReview(completion?.review ?? payload.review) : null;
      const review = outcome === 'succeeded' || observedReview?.kind === 'command_result' ? observedReview : null;
      const commandState = review?.kind === 'command_result' && !failed
        ? (review.exit_code === null ? '退出码未知' : `退出码 ${review.exit_code}`) : null;
      const state = !completion && kind === 'tool.started' ? (running ? '进行中' : '已开始')
        : unknown ? '结果待核对' : commandState ?? (failed ? '失败' : outcome === 'succeeded' ? '已完成' : '已结束');
      const activityLabel = review?.kind === 'file_edit' ? `修改文件 · ${review.path}`
        : review?.kind === 'native_patch' ? (review.changes.length === 1 ? `文件变更 · ${review.changes[0].path}` : '文件变更')
        : review?.kind === 'command_result' ? '执行命令' : payload.label || completion?.label || '工具活动';
      const activity = <>{icon}<span>{activityLabel}</span><small>{state}</small></>;
      if (review?.kind === 'file_change') return <FileReview key={`${session_id}:${sequence}`} sequence={sequence} review={review}>{activity}</FileReview>;
      if (review?.kind === 'file_edit') return <NativeEditReview key={`${session_id}:${sequence}`} sequence={sequence} review={review}>{activity}</NativeEditReview>;
      if (review?.kind === 'native_patch' || review?.kind === 'command_result') return <NativeResultReview key={`${session_id}:${sequence}`} sequence={sequence} review={review} failed={failed}>{activity}</NativeResultReview>;
      return <div key={sequence} data-sequence={sequence} className="managed-tool-activity" data-outcome={failed ? 'failed' : undefined}>
        {activity}
      </div>;
    })}
  </RevealResultContext.Provider>;
});
