import { useEffect, useId, useLayoutEffect, useRef, useState } from 'react';
import { managedProviderNames, managedSessions, type ManagedCatalog, type ManagedEventPage, type ManagedSession } from '../services/managedSessions';
import { BusyIndicator } from '../components/BusyIndicator';
import { conversationHandoff, HANDOFF_REQUEST_LIMIT } from './composeConversationHandoff';

type Props = {
  projectId: string;
  source: ManagedSession;
  close: () => void;
  stage: (target: ManagedSession, draft: string) => string | undefined;
};

export function ManagedConversationHandoff({ projectId, source, close, stage }: Props) {
  const dialog = useRef<HTMLDialogElement>(null);
  const title = useId();
  const previewLabel = useId();
  const [loaded, setLoaded] = useState<{ catalog: ManagedCatalog; page: ManagedEventPage }>();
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
      managedSessions.list({ project_id: projectId, include_children: false, archived: false, limit: 100 }),
      managedSessions.events(source.session_id, undefined, 'latest'),
    ]).then(([catalog, page]) => {
      if (!current) return;
      if (source.project_id !== projectId || page.events.some(row => row.session_id !== source.session_id)) {
        setIssue('无法核实来源会话，请回到它所属的项目再试。');
        return;
      }
      setLoaded({ catalog, page });
    }).catch(() => { if (current) setIssue('暂时无法读取来源记录或目标会话。'); });
    return () => { current = false; };
  }, [projectId, source, reload]);

  const targets = loaded?.catalog.sessions.filter(session => session.runtime_provider !== 'himind.builtin' && session.project_id === projectId && session.session_id !== source.session_id
    && !loaded.catalog.summaries[session.session_id]?.archived) ?? [];
  const target = targets.find(session => session.session_id === targetId);
  const generated = loaded ? conversationHandoff(source, loaded.page, request) : null;

  async function apply() {
    if (!target || !generated || !request.trim() || applying) return;
    setIssue(''); setApplying(true);
    try {
      const [live, available, sourceNow] = await Promise.all([
        managedSessions.get(target.session_id),
        managedSessions.list({ project_id: projectId, include_children: false, archived: false, limit: 100 }),
        managedSessions.events(source.session_id, undefined, 'latest'),
      ]);
      if (!dialog.current?.open) return;
      if ((sourceNow.history_revision ?? 0) !== (loaded?.page.history_revision ?? 0)
        || conversationHandoff(source, sourceNow, request).history !== generated.history) {
        setIssue('交接内容有更新。请重新读取来源记录并核对预览。');
        return;
      }
      if (live.session.session_id !== target.session_id || live.session.project_id !== projectId
        || live.session.runtime_provider !== target.runtime_provider || !available.sessions.some(session => session.session_id === targetId && session.project_id === projectId && !available.summaries[target.session_id]?.archived)) {
        setIssue('目标会话已无法核实，请重新选择。');
      } else if (!live.turn_state || live.turn_state.active_turn || live.pending_input?.length || live.pending_revert) {
        setIssue('目标会话仍在运行、等待处理，或尚未报告状态。请选择其他会话。');
      } else {
        const reason = stage(live.session, generated.draft);
        if (reason) setIssue(reason);
      }
    } catch { if (dialog.current?.open) setIssue('暂时无法核实目标会话，未写入草稿。'); }
    finally { if (dialog.current?.open) setApplying(false); }
  }

  return <dialog ref={dialog} className="workspace-handoff" aria-labelledby={title} onCancel={event => { event.preventDefault(); close(); }}>
    <h2 id={title}>交接到另一对话</h2>
    <p>交接文字到同项目的另一份草稿，确认后再发送。</p>
    <p>图片、文件权限、工具状态和审批仍留在原对话。</p>
    {issue ? <p role="alert">{issue}</p> : null}
    {issue ? <button type="button" className="btn" onClick={() => setReload(value => value + 1)}>重新读取</button> : null}
    {!loaded && !issue ? <p role="status"><BusyIndicator />读取可交接的记录…</p> : null}
    {loaded && !targets.length ? <p role="status">没有可接收交接的对话。请先在同一项目新建或恢复一个对话。</p> : null}
    {loaded?.catalog.next_cursor ? <p>目标列表仅显示最近 100 条对话。</p> : null}
    {loaded && generated ? <>
      <label>目标对话<select value={targetId} disabled={applying || !targets.length} onChange={event => { setTargetId(event.target.value); setIssue(''); }}>
        <option value="">请选择同项目对话</option>
        {targets.map(session => <option key={session.session_id} value={session.session_id}>
          {loaded.catalog.summaries[session.session_id]?.title?.replace(/\s+/g, ' ').slice(0, 80) || '新对话'} · {managedProviderNames[session.runtime_provider]} · {session.session_id.slice(-6)}
        </option>)}
      </select></label>
      <label>新请求<textarea rows={2} value={request} disabled={applying} maxLength={HANDOFF_REQUEST_LIMIT} onChange={event => setRequest(event.target.value)} placeholder="写下希望目标执行器接着做的事" /></label>
      <p id={previewLabel}>草稿预览</p>
      <pre tabIndex={0} aria-labelledby={previewLabel}>{generated.draft}</pre>
    </> : null}
    <div className="workspace-handoff-actions">
      <button type="button" className="btn" onClick={close}>取消</button>
      <button type="button" className="btn btn-primary" disabled={!target || !request.trim() || applying} onClick={() => void apply()}>{applying ? '正在核实目标…' : '放入目标草稿'}</button>
    </div>
  </dialog>;
}
