import { useId, useState } from 'react';
import { X } from 'lucide-react';
import { agentApi, type MissionView } from '../services/agentApi';
import type { ManagedEvent } from '../services/managedSessions';
import { formatError } from '../types';
import { CollaborationDialog } from './CollaborationDialog';
import { conversationPathKey } from './conversationWorkspaceTarget';
import { messageReferenceToken } from './conversationMessageReferences';
import { criteriaLines, missionSourceKey, oneLine, readLocal, requestsReadOnly, writeLocal } from './missionConversation';

type Props = {
  project: string; projectLabel: string; session: string; root: string;
  rows: ManagedEvent[]; text: string; access?: string;
  close: () => void; created: (mission: MissionView) => void;
  review?: () => void; browse: () => void;
};
type Request = Parameters<typeof agentApi.createMissionIntent>[0];
type Draft = { goal: string; criteria: string; selected: number[]; scope: string; permission: ''|'workspace_write'|'full_access'|'read_only'; confirm: boolean; pending?: Request };

export function ConversationMissionDraft({project, projectLabel, session, root, rows, text, access, close, created, review, browse}: Props) {
  const heading = useId();
  const source = missionSourceKey(project, session);
  const key = 'mission-intent:' + JSON.stringify([source,conversationPathKey(root)]);
  const [messages] = useState(()=>rows.filter(row=>row.session_id===session && row.event.payload.content
    && ['message.assistant','message.user'].includes(row.event.event_type)).slice(-12).reverse());
  const [draft, setDraft] = useState<Draft>(()=>{
    const saved = readLocal<Draft>(key);
    if (saved && typeof saved.goal==='string' && typeof saved.scope==='string'
        && typeof saved.criteria==='string' && Array.isArray(saved.selected)) {
      // A pending payload is immutable. Unsent drafts must not restore full access.
      return !saved.pending && saved.permission==='full_access' ? {...saved,permission:''} : saved;
    }
    const last = messages.find(row=>row.event.event_type==='message.user');
    const goal = text.trim() || last?.event.payload.content || '';
    return {goal, selected: !text.trim() && last ? [last.sequence] : [], scope: '.', confirm: true,
      criteria: goal.split('\n').filter(l=>/^\s*(?:[-*] |验收|完成标准|必须|要求)/.test(l)).join('\n'),
      permission: access==='read_only'||requestsReadOnly(goal) ? 'read_only' : ''};
  });
  const [busy,setBusy]=useState(false);
  const [absent,setAbsent]=useState(false);
  const [error,setError]=useState('');
  const [restored,setRestored]=useState(()=>!!readLocal(key));
  function update(changes: Partial<Draft>) {
    if (!draft.pending && readLocal<Draft>(key)?.pending) {
      setError('请重新打开草稿，核对另一个窗口的请求。');return;
    }
    const next={...draft,...changes};
    setDraft(next); setError(writeLocal(key,next) ? '' : '无法保存协作草稿，请检查本机存储。');
  }
  const selected = messages.filter(m=>draft.selected.includes(m.sequence));
  const missing = selected.length!==draft.selected.length;
  const context=selected.map(row=>(row.event.event_type==='message.user'?'用户':'助手')+' #'+row.sequence+' '+oneLine(row.event.payload.content || '')).join(' / ');
  const goal = oneLine(draft.goal);
  const extra = selected.filter(row=>oneLine(row.event.payload.content||'')!==goal)
    .map(row=> (row.event.event_type==='message.user'?'用户':'助手')+' #'+row.sequence+' '+oneLine(row.event.payload.content||'')).join(' / ');
  const objective = goal+(extra?' 【讨论摘录，仅作参考】'+extra:'');
  const readOnly = draft.permission==='read_only' || access==='read_only' || requestsReadOnly([draft.goal, draft.criteria, context].join('\n'));
  const tooLong = [...objective].length>2000 || [...context].length>2000;
  const paths = draft.scope.split(/[,，\n]/).map(v=>v.trim()).filter(Boolean);
  const invalid = !paths.length || paths.some(p=>/^(?:[a-z]:|[\\/])|(?:^|[\\/])\.\.(?:[\\/]|$)/i.test(p));
  const pending = draft.pending;
  const disabled = !goal || readOnly || !draft.permission || tooLong || invalid || missing;
  function finish(m:MissionView, input:Request) {
    if (m.handoff?.source_client!=='agent-conversation'||m.handoff.source_reference!==source
        || m.handoff.idempotency_key!==input.idempotency_key || conversationPathKey(m.workspace.root)!==conversationPathKey(root)) {
      throw new Error('返回的任务与来源不匹配。');
    }
    if (readLocal<Draft>(key)?.pending?.idempotency_key===input.idempotency_key) writeLocal(key);
    created(m);
  }
  async function submit(checkOnly=false) {
    if (busy || (!pending && disabled)) return;
    if (!pending && readLocal<Draft>(key)?.pending) {
      setError('另一个窗口有请求待核对，请重新打开草稿。');return;
    }
    setBusy(true); setError(''); setAbsent(false);
    try {
      if (pending) {
        const found=(await agentApi.conversationMissions(source)).find(m=>m.handoff?.idempotency_key===pending.idempotency_key);
        if (found) { finish(found,pending); return; }
        if (checkOnly || readOnly) { setAbsent(true); setError('当前未查到原草案。请核对任务列表，重试将沿用原请求编号。'); return; }
        if (pending.workspace.root!==root || pending.source_reference!==source || pending.source_client!=='agent-conversation'
          || pending.workspace.permission_mode!==draft.permission || !pending.idempotency_key) throw new Error('原请求来源已变化。');
      }
      const input: Request = pending ?? {
        source_client:'agent-conversation', source_reference:source, idempotency_key:'conversation:'+crypto.randomUUID(),
        source_message_refs:selected.map(messageReferenceToken), context_summary:context,
        objective,title:Array.from(goal).slice(0,80).join(''),acceptance_criteria:criteriaLines(draft.criteria),
        workspace:{root,read_scope:['.'],write_scope:paths,execution_mode:'native_tools',
          permission_mode:draft.permission || undefined,adjustment_mode:draft.confirm?'confirm_changes':'automatic'},
      };
      if (!writeLocal(key,{...draft,pending:input})) throw new Error('无法保留请求编号，尚未提交。');
      setDraft({...draft,pending:input});
      finish(await agentApi.createMissionIntent(input),input);
    } catch(cause){setError(formatError(cause,'创建结果待核对。'));}
    finally{setBusy(false);}
  }
  return <CollaborationDialog titleId={heading} className="mission-from-thread" onClose={()=>{if(!busy)close();}}>
    <section className="collaboration-create-dialog">
      <header><div><span>{projectLabel} · {restored?'已恢复协作草稿':'团队协作'}</span><h2 id={heading}>从对话发起协作</h2></div>
        <button type="button" className="btn btn-icon" aria-label="关闭协作草稿" disabled={busy} onClick={close}><X size={16}/></button></header>
      <div className="mission-source-path" title={root}>{root}</div>
      <fieldset className="collaboration-create-fields" disabled={busy||!!pending}>
        <label>协作目标<textarea value={draft.goal} rows={3} onChange={e=>update({goal:e.target.value})} placeholder="说明要完成的任务、限制和预期成果"/></label>
        {messages.length>0 && <details><summary>来源消息 · 已选 {selected.length} 条</summary>
          <small>最近 12 条，仅传所选文字。请检查敏感信息。</small>
          {messages.map(row=><label className="mission-pick" key={row.sequence}>
            <input type="checkbox" checked={draft.selected.includes(row.sequence)} onChange={e=>update({selected:e.target.checked ?
              [...draft.selected,row.sequence]:draft.selected.filter(n=>n!==row.sequence)})}/>
            <span>{row.event.event_type==='message.user'?'用户':'助手'} #{row.sequence} · {row.event.payload.content}</span>
          </label>)}
        </details>}
        {missing && <button type="button" className="btn" onClick={()=>update({selected:selected.map(m=>m.sequence)})}>移除已不可用的来源消息</button>}
        <label>完成标准<textarea value={draft.criteria} rows={2} placeholder="每行一条可核验的要求" onChange={e=>update({criteria:e.target.value})}/></label>
        <label>任务权限<select value={draft.permission} onChange={e=>update({permission:e.target.value as Draft['permission']})}>
          <option value="">单独选择任务权限</option><option value="read_only">只读检查</option>
          <option value="workspace_write" disabled={access==='read_only'}>工作区访问</option>
          <option value="full_access" disabled={access==='read_only'}>完全访问</option>
        </select></label>
        {draft.permission==='full_access' && <small>完全访问按当前系统用户权限运行，工作目录不限制访问边界。</small>}
        {!readOnly && <details><summary>修改范围 · {draft.scope||'未指定'}</summary>
          <label>相对路径<textarea value={draft.scope} rows={2} onChange={e=>update({scope:e.target.value})}/></label>
          <small>逗号或换行分隔，点号代表工作区。确认时核对路径。</small>
          <label className="mission-pick"><input type="checkbox" checked={draft.confirm} onChange={e=>update({confirm:e.target.checked})}/>每次调整计划前确认</label>
        </details>}
      </fieldset>
      {readOnly ? <div role="status">当前普通协作任务不支持只读派发。可用独立复核检查最新回复。
        {review&&<button className="btn" type="button" onClick={review}>转到只读复核</button>}</div> :
        tooLong ? <p role="alert">目标及摘录共 {Array.from(objective).length} 字，请缩短至 2000 字内。</p> :
        invalid ? <p role="alert">请填写工作区内的相对路径。</p> : null}
      {error&&<p role="alert" className="error">{error}</p>}
      <footer>
        {pending ? <><small>请先核对原请求。</small><button type="button" className="btn" disabled={busy} onClick={()=>void submit(true)}>核对原草案</button>
          {absent&&<button type="button" className="btn" disabled={busy} onClick={()=>{setAbsent(false);update({pending:undefined});}}>放弃原请求并编辑</button>}
          <button type="button" className="btn" disabled={busy||readOnly} onClick={()=>void submit(false)}>沿用原编号重试</button></> :
          <><button className="btn btn-quiet" type="button" onClick={browse}>引用已有成果</button>
          <small>先推荐分工，确认计划后执行。</small>
          {restored&&<button type="button" className="btn" onClick={()=>{if(!readLocal<Draft>(key)?.pending)writeLocal(key);setRestored(false);close();}}>丢弃协作草稿</button>}
          <button type="button" className="btn btn-primary" disabled={busy||disabled} onClick={()=>void submit()}>创建草案并组队</button></>}
      </footer>
    </section>
  </CollaborationDialog>;
}
