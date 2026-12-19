import { lazy, Suspense, useCallback, useEffect, useRef, useState } from 'react';
import { Users, X } from 'lucide-react';
import { agentApi, type AgentActivityItem, type MissionEvent, type MissionView } from '../services/agentApi';
import type { ManagedEvent } from '../services/managedSessions';
import { CollaborationDialog } from './CollaborationDialog';
import { ConversationMissionDraft } from './ConversationMissionDraft';
import { conversationPathKey } from './conversationWorkspaceTarget';
import { readMissionSnapshot } from './missionSnapshot';
import { missionDeliveryUncertain, missionManualTakeoverRequired, missionNextAction, missionProgress, missionStatusLabel } from './missionView';
import { missionPendingPlanChange, missionSourceKey, missionOrigin, oneLine, suggestMission } from './missionConversation';
import { messageReferenceToken } from './conversationMessageReferences';
import './ConversationMissions.css';

const Detail = lazy(()=>import('./MissionTeamPanel').then(module=>({default:module.CollaborationTaskDetail})));
type Props = {
  active: boolean; suggest: boolean; project: string; projectLabel: string; session: string; root: string; rows: ManagedEvent[];
  text: string; access?: string; composing: boolean; start: () => void; close: () => void; review?: () => void;
  open?: (id: string) => void; openRun?: (id: string) => void; insert?: (value: string) => void;
};
type View = {id:string; created?:boolean; tab?:'collaboration'|'delivery'};
function summary(m: MissionView) {
  const p=missionProgress(m);
  const source = missionOrigin(m);
  const reference = source?.conversationSequence ? messageReferenceToken({session_id:source.sessionId,sequence:source.conversationSequence}) : '';
  const lines=m.tasks.filter(t=>t.status!=='canceled').map(t=>'• '+t.spec.title+' · '+
    (t.status==='completed'&&t.verification_passed===true&&t.verification_run_id&&t.attempt_run_id&&t.verification_run_id!==t.attempt_run_id?'验收通过':t.status==='failed'?'失败':'未确认')+
    (t.attempt_run_id?' · 执行 '+t.attempt_run_id:'')+
    (t.verification_run_id?' · 验收运行 '+t.verification_run_id:''));
  return ['协作任务「'+m.title+'」 · '+m.mission_id+' · 计划 r'+m.plan_revision,
    missionStatusLabel(m)+' · 交付进度 '+p.done+'/'+p.total, ...lines,reference].filter(Boolean).join('\n');
}

export function ConversationMissions(props: Props) {
  const {session,project,root,active,composing,insert,open,close}=props;
  const source=missionSourceKey(project,session);
  const [items,setItems]=useState<MissionView[]>([]);
  const [activities,setActivities]=useState<AgentActivityItem[]>([]);
  // Reuse the task center's cursor and plan comparisons. Keep only proposal events.
  type ChangeHistory = { cursor: number; events: MissionEvent[] };
  const history=useRef(new Map<string,ChangeHistory>());
  const [changes,setChanges]=useState(new Map<string,ReturnType<typeof missionPendingPlanChange>>());
  const [view,setView]=useState<View>();
  const [stale,setStale]=useState(false);
  const [references,setReferences]=useState<MissionView[]>();
  const [refError,setRefError]=useState('');
  const [filter,setFilter]=useState('');
  const [dismissed,setDismissed]=useState('');
  const load=useRef(0);
  const refresh=useCallback(async()=>{
    const request=++load.current;
    try {
      const list=await agentApi.conversationMissions(source);
      if (request!==load.current) return;
      const matches=list.filter(m=>m.handoff?.source_client==='agent-conversation'&&m.handoff.source_reference===source
        && conversationPathKey(m.workspace.root)===conversationPathKey(root));
      setItems(matches);
      const activeMissions=matches.filter(m=>['active','waiting'].includes(m.status));
      const nextHistory=new Map<string,ChangeHistory>();
      const nextChanges=new Map<string,ReturnType<typeof missionPendingPlanChange>>();
      const running=activeMissions.length ? agentApi.localActivity(200).catch(()=>[]) : [];
      await Promise.all(activeMissions.map(async m=>{
        const id=m.mission_id;
        const last=history.current.get(id);
        const {snapshot,replace}=await readMissionSnapshot(after=>agentApi.missionSnapshot(id,after),last?.cursor||0);
        const current=snapshot.mission;
        if(snapshot.requires_snapshot || current.mission_id!==id || current.handoff?.source_reference!==source ||
          current.plan_revision!==m.plan_revision || current.plan_sha256!==m.plan_sha256 ||
          current.effective_wait && current.effective_wait.cursor!==snapshot.cursor) return;
        const events=[...(!replace&&last ? last.events : []), ...snapshot.events.filter(e=>
          e.event_type==='mission_plan_change_proposed'||e.event_type==='mission_instruction_status_changed')];
        nextHistory.set(id,{cursor:snapshot.cursor,events});
        if(!missionDeliveryUncertain(current)&&!missionManualTakeoverRequired(current)&&['active','waiting'].includes(current.status))
          nextChanges.set(id,missionPendingPlanChange(current,events));
      }));
      const runs=await running;
      if(request!==load.current)return;
      history.current=nextHistory; setChanges(nextChanges); setActivities(runs);setStale(false);
    }catch{if(request===load.current)setStale(true);}
  },[root,source]);
  const monitoring=items.some(m=>!['completed','failed','canceled'].includes(m.status));
  useEffect(()=>{
    if(!active)return;
    void refresh();
    function wake(){if(document.visibilityState!=='hidden') void refresh();}
    const timer=window.setInterval(wake,monitoring?5000:60000);
    window.addEventListener('focus',wake);
    return ()=>{++load.current;window.clearInterval(timer);window.removeEventListener('focus',wake);};
  },[active,refresh,monitoring]);
  const upsert=useCallback((m:MissionView)=>{
    if (m.handoff?.source_reference!==source || m.handoff.source_client!=='agent-conversation'
      || conversationPathKey(m.workspace.root)!==conversationPathKey(root))return;
    setItems(all=>[m,...all.filter(v=>v.mission_id!==m.mission_id)]);
  },[source,root]);
  const exit=()=>{setView(undefined);void refresh();};
  async function browse(){
    setRefError('');setReferences([]);setFilter('');
    try{
      const listed=await agentApi.listMissions(500);
      const scoped=listed.filter(m=>missionOrigin(m)?.projectId===project
        &&conversationPathKey(root)===conversationPathKey(m.workspace.root)&&['completed','failed'].includes(m.status));
      setReferences(old=>old?scoped:undefined);
      if(!scoped.length)setRefError('同项目和目录下暂无可引用的协作结果。');
    }catch{setRefError('读取协作结果失败，请重新打开。');}
  }
  const currentText=oneLine(props.text);
  const existing=items.some(m=>m.objective.split(' 【讨论摘录')[0]===currentText);
  const suggestion=props.access==='read_only'||existing ? '' : suggestMission(props.text);
  if(!active)return null;
  return <>
    {props.suggest && suggestion && dismissed!==suggestion && !composing && <div className="mission-recommend">
      <button type="button" className="btn btn-quiet" onClick={props.start}><Users size={14}/>{suggestion}</button>
      <button type="button" aria-label="忽略协作建议" className="btn btn-icon" onClick={()=>setDismissed(suggestion)}><X size={14}/></button>
    </div>}
    {!!items.length&&<div className="conversation-missions" role="region" aria-label="关联协作任务">
      {items.map(m=>{
        const progress=missionProgress(m);
        const change=!stale&&['active','waiting'].includes(m.status)?changes.get(m.mission_id):undefined;
        const runs=activities.filter(a=>a.mission_id===m.mission_id);
        const done=['completed','failed'].includes(m.status);
        return <details className="mission-stub" key={m.mission_id}>
          <summary><strong>{m.title}</strong><span>{stale?'状态待核实':change?.title||missionStatusLabel(m,[],runs)}</span>
            {progress.total>0&&<span>验收 {progress.done}/{progress.total}</span>}</summary>
          <div className="mission-stub-body">
            <span>{stale?'暂时无法刷新协作状态':change?.summary||missionNextAction(m,[],runs)}</span>
            <div>
              <button className="btn" type="button" onClick={()=>setView({id:m.mission_id,tab:done?'delivery':undefined})}>{done?'查看交付与证据':'查看协作方案'}</button>
              {!done&&m.status!=='canceled'&&<button className="btn btn-quiet" type="button" onClick={()=>setView({id:m.mission_id,tab:'collaboration'})}>
                {change?.action || (m.confirmation?'协调对话':'修订需求')}</button>}
              {done && insert && !stale && <button type="button" className="btn btn-quiet" onClick={()=>insert(summary(m))}>带回结果摘要</button>}
              {open && <button className="btn btn-quiet" type="button" onClick={()=>open(m.mission_id)}>在任务中心打开</button>}
            </div>
          </div>
        </details>;
      })}
    </div>}
    {composing&&!references&&<ConversationMissionDraft {...props} browse={()=>void browse()} created={m=>{
      close();++load.current;upsert(m);setStale(false);setView({id:m.mission_id,created:true});void refresh();
    }}/>}
    {composing&&references&&<CollaborationDialog className="mission-from-thread" titleId="mission-references-title" onClose={()=>setReferences(undefined)}>
      <section className="collaboration-create-dialog"><header><h2 id="mission-references-title">引用已有成果</h2>
        <button className="btn" type="button" onClick={()=>setReferences(undefined)}>返回</button></header>
        <small>最近 500 项中同项目、同目录的协作结果，仅将摘要追加至当前草稿。</small>
        <input type="search" aria-label="搜索协作成果" placeholder="标题或任务编号" value={filter} onChange={e=>setFilter(e.target.value)}/>
        {refError&&<p role="status">{refError}</p>}
        {references.filter(m=>(m.title+m.mission_id).toLowerCase().includes(filter.trim().toLowerCase())).map(m=>
          <details key={m.mission_id}><summary>{m.title} · {missionStatusLabel(m)}</summary>
            <p className="mission-reference-preview">{summary(m)}</p>
            <button type="button" className="btn" disabled={!insert} onClick={()=>{insert?.(summary(m));setReferences(undefined);close();}}>引用到草稿</button>
          </details>)}
      </section>
    </CollaborationDialog>}
    {view&&<CollaborationDialog titleId="conversation-team-heading" className="mission-in-conversation" onClose={exit}>
      <h2 className="sr-only" id="conversation-team-heading">协作任务方案与执行</h2>
      <Suspense fallback={<p role="status">读取协作任务…</p>}>
        <Detail missionId={view.id} newConversationMission={view.created} onBack={exit} backLabel="返回来源对话" onRefresh={refresh} onMissionChanged={upsert}
          relatedActivities={activities.filter(a=>a.mission_id===view.id)} resultTarget={view.tab?{missionView:view.tab}:undefined}
          onOpenWorkflowRun={props.openRun? id=>{exit();props.openRun?.(id);}:undefined}/>
      </Suspense>
    </CollaborationDialog>}
  </>;
}
