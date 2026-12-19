import { overviewGit, overviewPlan, overviewResults } from './overviewResults';
import { useId, useLayoutEffect, useMemo, useRef, useState } from 'react';
import { createPortal } from 'react-dom';
import { Activity, FileDiff, GitFork, Layers, Package, X } from 'lucide-react';
import { conversationWorkStatus, type ConversationWorkState } from '../work/conversationActions';
import { managedSessions, type ManagedEvent, type ManagedStatus } from '../services/managedSessions';
import type { ManagedConversationResult } from './managedToolReview';
import './ConversationOverview.css';

const preference = 'himind.conversation.overview.pinned.v1';
function readPinned() {
  try { return localStorage.getItem(preference) !== '0'; } catch { return true; }
}

type Props = {
  events: ManagedEvent[]; workspace?: string | null;
  related?: ManagedStatus['side_chat']; work: ReadonlyMap<string, ConversationWorkState>;
  results: ManagedConversationResult[]; progress: string; queued: number; attention: boolean; busy: boolean;
  onCurrent?: () => void; onRelated: (id: string) => void;
  onResult: (sequence: number, trigger: HTMLButtonElement) => void;
};

export function ConversationOverview({ events, workspace, related, work, results, progress, queued, attention, busy, onCurrent, onRelated, onResult }: Props) {
  const trigger = useRef<HTMLButtonElement>(null);
  const card = useRef<HTMLElement>(null);
  const id = useId();
  const [reading, setReading] = useState<HTMLElement | null>(null);
  const [width, setWidth] = useState(0);
  const [pinned, setPinned] = useState(readPinned);
  const [temporary, setTemporary] = useState(false);
  const [all, setAll] = useState(false);
  const sessions = useMemo(() => {
    const rows = new Map<string, { title: string; label: string; urgent: boolean; rank: number }>();
    for (const item of [...(related?.children ?? []), ...(related?.branches ?? [])]) {
      const row = work.get(item.session_id);
      const state = row && conversationWorkStatus(row);
      if (state?.lifecycle === 'ended' || state?.lifecycle === 'ready') continue;
      const urgent = Boolean(state?.needsUser && !row?.retained_requests);
      rows.set(item.session_id, { title: item.title || '未命名对话', urgent,
        label: row?.retained_requests ? '待核对' : state?.statusLabel || '查看',
        rank: urgent ? 0 : state?.lifecycle === 'running' ? 1 : 2 });
    }
    return [...rows].sort((a, b) => a[1].rank - b[1].rank);
  }, [related, work]);
  const { reviews, artifact, count, truncated } = useMemo(() => overviewResults(results), [results]);
  const detail = `${count} 个文件${truncated ? ' · 已截断' : ''}`;
  function openResult(sequence: number) {
    setTemporary(false);
    if (trigger.current) onResult(sequence, trigger.current);
  }
  const plan = useMemo(() => overviewPlan(events), [events]);
  const visible = Boolean(plan || progress || queued || sessions.length || reviews.length || artifact);
  const overlay = width < 1220;
  const open = visible && (overlay ? temporary : pinned);
  const urgent = attention || sessions.some(([, s]) => s.urgent);
  const statusLabel = progress || '有待处理消息';
  useLayoutEffect(() => {
    const target = trigger.current?.closest('.workspace-conversation')?.querySelector<HTMLElement>('.workspace-conversation-reading');
    if (!target) return;
    setReading(target);
    const resize = () => setWidth(target.clientWidth);
    resize();
    const observer = new ResizeObserver(resize);
    observer.observe(target);
    return () => observer.disconnect();
  }, [visible]);
  useLayoutEffect(() => {
    if (!overlay || !visible) setTemporary(false);
    if (!temporary || !overlay || !visible) return;
    const dismiss = (event: Event) => {
      if (!trigger.current?.contains(event.target as Node) && !card.current?.contains(event.target as Node)) setTemporary(false);
    };
    const escape = (event: KeyboardEvent) => {
      if (event.key !== 'Escape' || event.isComposing) return;
      event.preventDefault(); event.stopPropagation(); setTemporary(false); trigger.current?.focus();
    };
    card.current?.focus({ preventScroll: true });
    document.addEventListener('pointerdown', dismiss, true);
    document.addEventListener('focusin', dismiss, true);
    document.addEventListener('keydown', escape, true);
    return () => {
      document.removeEventListener('pointerdown', dismiss, true);
      document.removeEventListener('focusin', dismiss, true);
      document.removeEventListener('keydown', escape, true);
    };
  }, [temporary, overlay, visible]);
  if (!visible) return null;
  function toggle() {
    if (overlay) {
      setTemporary(!temporary);
      if (temporary) trigger.current?.focus({ preventScroll: true });
      return;
    }
    trigger.current?.focus({ preventScroll: true });
    setPinned(!pinned);
    try { localStorage.setItem(preference, pinned ? '0' : '1'); } catch { /* In-memory preference only. */ }
  }
  const label = open ? '隐藏会话速览' : '显示会话速览';
  const status = <><Activity size={15} aria-hidden="true" /><span>{statusLabel}</span>{queued > 0 && <small>{queued} 待处理</small>}</>;
  return <>
    <button ref={trigger} type="button" className="btn btn-icon overview-toggle" aria-expanded={open}
      aria-controls={open ? id : undefined} title={label} aria-label={label} data-urgent={urgent}
      data-has-overview="true" onClick={toggle}>
      <Layers size={16} strokeWidth={1.7} aria-hidden="true" /><span>{plan ? `计划 ${plan.done}/${plan.steps.length}` : '速览'}</span>
    </button>
    {reading && open && createPortal(<aside ref={card} id={id} tabIndex={-1} aria-label="会话速览"
      className="conversation-overview" data-layout={overlay ? 'overlay' : 'gutter'}>
      <div className="overview-head">会话速览<button type="button" aria-label="关闭速览" onClick={toggle}><X size={14} /></button></div>
      {(progress || queued > 0) && (onCurrent ? <button type="button" data-urgent={attention} onClick={() => { setTemporary(false); onCurrent(); }}>{status}</button> : <div data-urgent={attention}>{status}</div>)}
      {plan && <section aria-label="执行计划" className="overview-plan">
        <div>执行计划<small>{plan.done} / {plan.steps.length}</small></div>
        <progress aria-label="已完成步骤" max={plan.steps.length} value={plan.done} />
        <ol>{plan.steps.map(({step, status}, i) => {
          const active = !plan.ended && status === 'inProgress';
          const done = status === 'completed';
          return <li key={i} aria-current={active ? 'step' : undefined}>
            <span role="img" aria-label={done ? '已完成' : active ? '进行中' : plan.ended ? '未完成' : '待执行'}>{done ? '✓' : active ? '●' : '○'}</span>{step}
          </li>;
        })}</ol>
      </section>}
      {sessions.length > 0 && <section aria-label="关联会话">
        <div><GitFork size={14} />关联会话 <small>{sessions.length}</small></div>
        {sessions.slice(0, all ? undefined : 3).map(([key, s]) => <button type="button" key={key} disabled={busy}
          data-urgent={s.urgent} title={s.title} onClick={() => { setTemporary(false); onRelated(key); }}><span>{s.title}</span><small>{s.label}</small></button>)}
        {sessions.length > 3 && <button type="button" aria-expanded={all} onClick={() => setAll(!all)}>{all ? '收起' : `查看其余 ${sessions.length - 3} 项`}</button>}
      </section>}
      {reviews.length === 1 && <button type="button" title={reviews[0].files.join('\n')} onClick={() => openResult(reviews[0].sequence)}>
        <FileDiff size={15} />最近变更<small>{detail}</small>
      </button>}
      {reviews.length > 1 && <details key={reviews[0].sequence}>
        <summary>最近变更 · {detail}</summary>
        {reviews.map(({ sequence, files, truncated }) => <button type="button" key={sequence}
          title={files.join('\n')} onClick={() => openResult(sequence)}>
          <span>{files[0]}{files.length > 1 ? ` 等 ${files.length} 个文件` : ''}</span>
          <small>#{sequence}{truncated ? ' · 已截断' : ''}</small>
        </button>)}
      </details>}
      {artifact && <button type="button" title={artifact.artifact.name} onClick={() => openResult(artifact.row.sequence)}>
        <Package size={15} />最近产物<small>{artifact.artifact.name}</small>
      </button>}
      {workspace && <GitSummary key={workspace} workspace={workspace} />}
    </aside>, reading)}
  </>;
}

function GitSummary({ workspace }: { workspace: string }) {
  const [summary, setSummary] = useState('');
  const [loading, setLoading] = useState(false);
  async function refresh() {
    setLoading(true);
    try { setSummary(overviewGit(await managedSessions.workspaceChanges(workspace, 'summary'))); }
    catch { setSummary('读取失败，点击重试'); }
    finally { setLoading(false); }
  }
  return <button type="button" className="overview-git" disabled={loading} onClick={refresh}
    title="点击刷新整个工作区；增删行仅统计相对 HEAD 的已跟踪文本">
    Git 工作区<span role="status">{loading ? '读取中…' : summary || '查看统计'}</span>
  </button>;
}
