import { useEffect, useId, useLayoutEffect, useRef, useState } from 'react';
import { managedProviderNames, managedSessions, type ConversationHandoffContext, type ManagedCatalog, type ManagedSession } from '../services/managedSessions';
import { BusyIndicator } from '../components/BusyIndicator';
const HANDOFF_REQUEST_LIMIT = 12_000;

type Props = {
  projectId: string;
  source: ManagedSession;
  boundary?: { sequence: number; turn: string };
  close: () => void;
  stage: (target: ManagedSession, draft: string) => string | undefined;
  stageNew?: (draft: string, appendExisting: boolean) => string | undefined;
  existingNewDraft?: boolean;
  compact?: (draft: string, revision: number) => Promise<string | undefined>;
};

export function ManagedConversationHandoff({ projectId, source, boundary, close, stage, stageNew, existingNewDraft, compact }: Props) {
  const summaryBranch = Boolean(boundary && stageNew);
  const dialog = useRef<HTMLDialogElement>(null);
  const title = useId();
  const previewLabel = useId();
  const [loaded, setLoaded] = useState<{ catalog: ManagedCatalog | null; context: ConversationHandoffContext }>();
  const [editedContext, setEditedContext] = useState('');
  const [editing, setEditing] = useState(false);
  const [targetId, setTargetId] = useState('');
  const [request, setRequest] = useState('');
  const [issue, setIssue] = useState('');
  const [reload, setReload] = useState(0);
  const [applying, setApplying] = useState(false);

  useLayoutEffect(() => {
    const element = dialog.current!;
    element.showModal();
    return () => element.close();
  }, []);

  useEffect(() => {
    let current = true;
    setIssue(''); setLoaded(undefined); setTargetId('');
    void Promise.all([
      compact || summaryBranch ? null : managedSessions.list({ project_id: projectId, include_children: false, archived: false, limit: 100 }),
      managedSessions.handoffContext(source.session_id, boundary),
    ]).then(([catalog, context]) => {
      if (!current) return;
      if (source.project_id !== projectId || context.session_id !== source.session_id) {
        setIssue('无法核实来源会话，请回到它所属的项目再试。');
        return;
      }
      setLoaded({ catalog, context });
      setEditedContext(context.text);
      setEditing(false);
    }).catch(() => { if (current) setIssue('暂时无法读取来源记录或目标会话。'); });
    return () => { current = false; };
  }, [projectId, source, boundary, reload, Boolean(compact), summaryBranch]);

  const targets = loaded?.catalog?.sessions.filter(session => session.runtime_provider !== 'himind.builtin' && session.project_id === projectId && session.session_id !== source.session_id
    && !loaded.catalog?.summaries[session.session_id]?.archived) ?? [];
  const target = targets.find(session => session.session_id === targetId);
  const draft = summaryBranch ? (editedContext.trim() ? '前序对话摘要（供参考）\n\n' + editedContext : '')
    : editedContext.trim() ? `会话交接 · 历史资料\n\n${editedContext}\n\n新请求：\n${request}` : request;

  async function apply() {
    const newSession = summaryBranch || Boolean(stageNew && targetId === 'new');
    if (!loaded || applying || (!compact && !summaryBranch && ((!target && !newSession) || !request.trim()))) return;
    setIssue(''); setApplying(true);
    try {
      const [live, available, sourceNow] = await Promise.all([
        target ? managedSessions.get(target.session_id) : null,
        target ? managedSessions.list({ project_id: projectId, include_children: false, archived: false, limit: 100 }) : null,
        managedSessions.handoffContext(source.session_id, boundary),
      ]);
      if (!dialog.current?.open) return;
      if (sourceNow.session_id !== loaded.context.session_id || sourceNow.history_revision !== loaded.context.history_revision
        || sourceNow.through !== loaded.context.through || sourceNow.text !== loaded.context.text) {
        setIssue(summaryBranch ? '来源对话已更新，请重新读取摘要。' : '交接内容有更新。请重新读取来源记录并核对预览。');
        return;
      }
      if (compact) {
        const reason = await compact(editedContext, sourceNow.history_revision);
        if (reason && dialog.current?.open) setIssue(reason);
      } else if (newSession && stageNew) {
        const reason = stageNew(draft, Boolean(existingNewDraft));
        if (reason) setIssue(reason);
      } else if (!live || !target || !available || live.session.session_id !== target.session_id || live.session.project_id !== projectId
        || live.session.runtime_provider !== target.runtime_provider || !available.sessions.some(session => session.session_id === targetId && session.project_id === projectId && !available.summaries[target.session_id]?.archived)) {
        setIssue('目标会话已无法核实，请重新选择。');
      } else if (!live.turn_state || live.turn_state.active_turn || live.pending_input?.length || live.pending_revert) {
        setIssue('目标会话仍在运行、等待处理，或尚未报告状态。请选择其他会话。');
      } else {
        const reason = stage(live.session, draft);
        if (reason) setIssue(reason);
      }
    } catch { if (dialog.current?.open) setIssue(summaryBranch ? '暂时无法读取来源对话。' : '暂时无法核实目标会话，未写入草稿。'); }
    finally { if (dialog.current?.open) setApplying(false); }
  }

  return <dialog ref={dialog} className="workspace-handoff" aria-labelledby={title} onCancel={event => { event.preventDefault(); close(); }}>
    <h2 id={title}>{compact ? '压缩前保留交接' : summaryBranch ? '从这里新建对话' : boundary ? '从此轮交接' : '交接到另一对话'}</h2>
    <p>{compact ? '将选定摘录保留供续聊，并请求 Codex 压缩原生上下文。' : summaryBranch ? '将截至这条回复的摘要放入新对话草稿。' : '交接文字到同项目的另一份草稿，确认后再发送。'}</p>
    {issue ? <p role="alert">{issue}</p> : null}
    {issue ? <button type="button" className="btn" onClick={() => setReload(value => value + 1)}>重新读取</button> : null}
    {!loaded && !issue ? <p role="status"><BusyIndicator />{summaryBranch ? '正在读取摘要…' : '读取可交接的记录…'}</p> : null}
    {loaded && !targets.length && !stageNew && !compact ? <p role="status">没有可接收交接的对话。请先在同一项目新建或恢复一个对话。</p> : null}
    {loaded?.catalog?.next_cursor ? <p>目标列表仅显示最近 100 条对话。</p> : null}
    {loaded ? <>
      {!compact && !summaryBranch ? <>
      <label>目标对话<select value={targetId} disabled={applying || !targets.length && !stageNew} onChange={event => { setTargetId(event.target.value); setIssue(''); }}>
        <option value="">请选择同项目对话</option>
        {stageNew ? <option value="new">新对话</option> : null}
        {targets.map(session => <option key={session.session_id} value={session.session_id}>
          {loaded.catalog?.summaries[session.session_id]?.title?.replace(/\s+/g, ' ').slice(0, 80) || '新对话'} · {managedProviderNames[session.runtime_provider]} · {session.session_id.slice(-6)}
        </option>)}
      </select></label>
      <label>新请求<textarea rows={2} value={request} disabled={applying} maxLength={HANDOFF_REQUEST_LIMIT} onChange={event => setRequest(event.target.value)} placeholder="写下希望目标执行器接着做的事" /></label>
      </> : null}
      <button type="button" className="btn btn-quiet" disabled={applying} aria-expanded={editing}
        onClick={() => setEditing(value => !value)}>{summaryBranch ? '编辑摘要' : '编辑交接内容'}</button>
      {editing ? <label>{summaryBranch ? '摘要' : '交接内容'}<textarea rows={4} maxLength={6_000} value={editedContext} disabled={applying}
        onChange={event => setEditedContext(event.target.value)} /></label> : null}
      <p id={previewLabel}>草稿预览</p>
      <pre tabIndex={0} aria-labelledby={previewLabel}>{compact ? editedContext : draft}</pre>
    </> : null}
    <div className="workspace-handoff-actions">
      <button type="button" className="btn" onClick={close}>取消</button>
      <button type="button" className="btn btn-primary" disabled={!loaded || applying || (summaryBranch ? !draft : !compact && (!target && targetId !== 'new' || !request.trim()))}
        onClick={() => void apply()}>{applying ? '正在核对…' : compact ? '保留并压缩' : summaryBranch ? existingNewDraft ? '追加并打开草稿' : '打开草稿' : '放入目标草稿'}</button>
    </div>
  </dialog>;
}
