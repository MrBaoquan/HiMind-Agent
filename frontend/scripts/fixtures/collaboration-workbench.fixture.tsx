// In-memory host fixture; renders the production desktop shell and Mission components.
import React, {useState} from 'react';
import {createRoot} from 'react-dom/client';
import {Shell} from '/src/components/Shell';
import {TaskCenterPage} from '/src/pages/TaskCenterPage';
import {agentApi} from '/src/services/agentApi';
import {managedSessions} from '/src/services/managedSessions';
import '/styles.css';
const noop=()=>{}, refresh=async()=>{};
managedSessions.workspaceRead=async(workspace,path)=>{window.workbenchFixture.lastRead={workspace,path};return {text:'Verified readable output'};};
managedSessions.workspaceReveal=async(workspace,path)=>{window.workbenchFixture.lastReveal={workspace,path};return {revealed:true};};
const pin={expert_id:'com.himind.expert.software',expert_version:'1.0.0',expert_digest:'sha256:fixture',skill_pins:[]};
const binding={role_id:'software',expert:pin,executor:'personal.codex',service_id:'',model:''};
const makeTask=(id,title,depends_on=[],executor='personal.codex')=>({spec:{id,title,objective:'完成当前已确认的职责，交付可验证结果。',depends_on,read_paths:['src'],write_paths:['src/'+id],acceptance_criteria:['必需检查与独立验收通过'],required_checks:[],execution:{...binding,executor},repair_of:''},status:'running',attempt_run_id:'run-'+id,verification_run_id:'',verification_passed:null,evidence_refs:[]});
let tasks=[makeTask('ui','界面导航与交互反馈',[],'himind.builtin'),makeTask('data','内容数据适配与存储'),makeTask('qa','整合与独立验收',['ui','data'])];tasks[2].status='blocked';
let mission={schema_version:'mission.v1',mission_id:'fixture-workbench',title:'展项体验升级 · 桌面协作工作台',objective:'优化界面与内容读取，交付实际验证成果。',status:'active',workspace:{root:'F:/fixture/exhibit',read_scope:['.'],write_scope:['src'],permission_mode:'full_access',adjustment_mode:'automatic'},acceptance_criteria:['界面和内容读取通过验收'],plan_revision:3,plan_sha256:'plan3',plan_summary:'两个独立分支并行，依赖满足后整合验收。',required_acceptance:[],proposed_tasks:tasks.map(t=>t.spec),budget:null,usage:null,handoff:{source_client:'codex',context_summary:''},workflow:null,assignment:{roles:[{...binding,label:'软件工程专家'}],task_roles:[],applied_by:'fixture',applied_at:new Date().toISOString(),recommended:false},confirmation:{plan_sha256:'plan3',selected_task_ids:['ui','data','qa'],approved_paths:['src','src/ui'],approved_absolute_read_paths:[],approved_absolute_write_paths:[],confirmed_by:'fixture',confirmed_at:new Date().toISOString()},tasks,created_at:new Date().toISOString(),updated_at:new Date().toISOString()};
let events=[],offline=false,continuationError=false;
let confirmationContext = 'current', holdSnapshot = false, releaseSnapshot;
const event=(type,payload={},summary='Fixture event',task_id=null)=>{const sequence=events.length+1;const e={event_id:'event-'+sequence,mission_id:mission.mission_id,sequence,event_type:type,payload,summary,task_id,occurred_at:new Date().toISOString()};events.push(e);return e};
const proposal={mission_id:mission.mission_id,request_id:'change-offline',instruction_request_id:'request-offline',expected_plan_revision:3,expected_plan_sha256:'plan3',summary:'新增离线运行支持；界面工作继续',rationale:'增加存储与离线验收，只确认新增范围。',added_roles:[],added_tasks:[{...tasks[1].spec,id:'offline',title:'实现离线存储和恢复',depends_on:[]}],updates:[{task_id:'qa',depends_on:['ui','data','offline'],acceptance_criteria:['原界面与离线恢复均通过'],required_checks:['node --test']}],cancel_task_ids:[],required_acceptance:['断网后仍能读取已保存内容']};
let currentScene = 'initial';
const wait=()=>({contract_version:'mission.wait.v1',plan_sha256:mission.plan_sha256,cursor:events.length,reason:confirmationContext==='unknown'?'executor_reconciliation_required':currentScene==='budget'?'budget_exhausted':currentScene==='environment'?'environment_blocked':mission.status==='waiting'?'manual_pause':'not_waiting',actor:mission.status==='waiting'?'user':'none',can_increase_budget:currentScene==='budget',can_resume:mission.status==='waiting'&&!['budget','environment'].includes(currentScene),environment_blocked:currentScene==='environment',budget_reason:currentScene==='budget'?'预算已用尽':null});
const snapshot=()=>({...mission,effective_wait:wait()});
const historyRows = new URLSearchParams(location.search).has('history') ? Array.from({length: 40}, (_, index) => ({
 ...snapshot(), mission_id: 'history-' + index,
 title: `历史协作任务 ${index + 1} · 混合执行器与结构化记录定位验收`,
 status: index % 2 ? 'completed' : 'canceled',
 workspace: {...mission.workspace, root: 'F:/fixture/long-workspace-directory-for-history-' + index},
 handoff: {source_client: 'codex-supervisor', context_summary: ''},
 updated_at: '2026-10-08T06:20:43Z',
})) : [];
const activities=()=>mission.tasks.filter(t=>t.status==='running'||(t.status==='awaiting_verification'&&t.verification_run_id)).map(t=>({id:t.status==='running'?t.attempt_run_id:t.verification_run_id,workflow_run_id:t.status==='running'?t.attempt_run_id:t.verification_run_id,mission_id:mission.mission_id,mission_task_id:t.spec.id,source:'workflow',title:t.spec.title,status:'running',created_at:mission.created_at,updated_at:new Date().toISOString(),workspace_root:mission.workspace.root}));
agentApi.missionSnapshot=async(id,after=0)=>{
 if(offline)throw new Error('Fixture connection disconnected');
 const value=structuredClone({mission:{...snapshot(),mission_id:id,title:id==='other-mission'?'另一项协作任务':mission.title},
  events:events.filter(e=>e.sequence>after).map(e=>({...e,mission_id:id})),cursor:events.length,requires_snapshot:confirmationContext==='incomplete'});
 if(holdSnapshot){holdSnapshot=false;await new Promise(resolve=>{releaseSnapshot=resolve;});}
 return value;
};
agentApi.readMissionExecutorEvents=async input=>{
 const {mission_id,run_id,after_sequence}=input;
 const steps=[
  {event_kind:'turn.started',item_kind:null,exit_code:null},
  {event_kind:'item.completed',item_kind:'command_execution',exit_code:0}
 ];
 const foreign=window.workbenchFixture.foreignNativePage && after_sequence===1;
 return {schema_version:'mission_executor_events.v1',mission_id:foreign?'different-mission':mission_id,run_id,
  executor_identity:run_id+':VERIFY:2',observation_only:true,
  page:{after_sequence,next_sequence:Math.min(after_sequence+1,2),last_sequence:2,has_more:after_sequence===0,
   evidence:{native_thread_id:'fixture-thread'},events:steps.slice(after_sequence,after_sequence+1).map((observation,index)=>(
    {sequence:after_sequence+index+1,observed_at:new Date().toISOString(),observation:{...observation,native_item_id:'observed-'+index}}))}};
};
agentApi.listMissions=async()=>[snapshot()];
agentApi.submitMissionMessage=async(id,input)=>{window.workbenchFixture.submissions.push(input);const question=input.message.includes('为什么');const status=question?'answered':'awaiting_confirmation';event('mission_message_submitted',{request_id:input.request_id,input,status,answer:question?'验收依赖界面和数据实现，尚未交付。本次询问未修改计划。':'已分析影响，等待确认。'});return {request_id:input.request_id,status,answer:question?'已回答':'待确认'};};
agentApi.applyMissionPlanChange=async()=>{mission={...mission,plan_revision:4,plan_sha256:'plan4',confirmation:{...mission.confirmation,plan_sha256:'plan4'}};event('mission_instruction_status_changed',{request_id:'request-offline',status:'applied',answer:'宿主已应用增量变更，界面工作继续。'});return {status:'applied',mission:snapshot()};};
agentApi.retryMissionVerification=async(...args)=>{window.workbenchFixture.recheck=args;return snapshot();};
agentApi.withdrawMissionInstruction=async()=>({status:'not_applied'});
agentApi.getMediaProviderCatalog=async()=>({providers:[]});
agentApi.saveMissionWorkflow=async(id,workflowId,version,name)=>{window.workbenchFixture.savedWorkflow={missionId:id,workflowId,version,name};return {package:{id:workflowId,version,name},package_digest:'saved-fixture-digest'};};
const forbidden=async()=>{throw new Error('Only explicit in-memory fixture mutations permitted')};
for(const method of ['dispatchNextMissionTask','generateMissionPlan','createMissionHandoff','assignMissionRoles'])agentApi[method]=forbidden;
agentApi.controlMission=async(id,action)=>{if(action!=='resume')return forbidden();mission.status='active';event('mission_resumed');return snapshot();};
agentApi.requestScheduledMissionContinuation=async()=>{if(continuationError)throw new Error('Fixture continuation contract rejected');return {id:'fixture-continuation',status:'approved'};};
agentApi.enableScheduledMissionContinuation=async()=>({status:'active'});
function App(){
 window.workbenchFixture=window.workbenchFixture||{submissions:[]};
 const [version,setVersion]=useState(0);
 const [page,setPage]=useState('tasks');
 const primaryMissionId=new URLSearchParams(location.search).has('history')?'fixture-history-workbench':mission.mission_id;
 const [missionId,setMissionId]=useState(primaryMissionId);
 const catalog={missions:[{...snapshot(),mission_id:primaryMissionId},{...snapshot(),mission_id:'other-mission',title:'另一项协作任务'},...historyRows],activities:activities(),loading:false,error:'',refresh,upsert:noop};
 window.workbenchFixture.catalogMissionIds=catalog.missions.map(item=>item.mission_id);
 window.workbenchFixture={...(window.workbenchFixture||{submissions:[]}),setScene(scene){
  currentScene=scene;
  offline=scene==='disconnected';
  if(!['disconnected','incomplete'].includes(scene)) confirmationContext='current';
  if(scene==='incomplete') confirmationContext='incomplete';
  continuationError=scene==='continuation-error';
  mission.handoff.source_client='codex';
  mission.status=scene==='completed'?'completed':'active';
  mission.tasks=tasks.map(t=>({...t,spec:{...t.spec}}));
  if(scene==='long-content')for(const task of mission.tasks){task.spec.title+=' · 长任务标题'.repeat(6);task.spec.objective='保留既有任务及实际检查证据，仅完成当前已批准的剩余工作。'.repeat(12)+' request_'+ 'a'.repeat(180);}
  if(scene==='empty'){mission.status='draft';mission.tasks=[];}
  if(scene==='continuation'||scene==='continuation-error'){mission.status='waiting';mission.handoff.source_client='scheduler-candidate';mission.workspace.execution_mode='native_tools';mission.tasks=mission.tasks.map(t=>({...t,status:'ready'}));}
  if(['budget','environment','failure-waiting'].includes(scene)){mission.status='waiting';mission.budget={max_rounds:4,max_minutes:40,max_repair_attempts:2,max_total_tokens:100,max_cost:null};}
  if(scene==='same-review'){
   mission.tasks=[{...mission.tasks[0],status:'failed',verification_run_id:'same-reviewer',verification_passed:false}];
   event('task_baseline_captured',{run_id:'run-ui'},'原实现基线','ui');
   event('verification_failed',{implementation_run_id:'run-ui',verification_run_id:'same-reviewer'},'独立验收未通过','ui');
  }
  if(scene==='empty'){events=[];}
  if(scene==='waiting')mission.tasks[1].status='ready';
  if(scene==='failed')mission.tasks[1].status='failed';
  if(scene==='failure-waiting'){mission.tasks[1].status='failed';event('task_failed',{run_id:'run-data',reason:'必需检查退出码 1'},'必需检查退出码 1','data');}
  if(scene==='verification'){mission.workspace.execution_mode='native_tools';mission.tasks[0].status='completed';mission.tasks[1].status='completed';mission.tasks[2]={...mission.tasks[2],status:'awaiting_verification',verification_run_id:'verify-qa'};}
  if(scene==='completed')mission.tasks=mission.tasks.map(t=>({...t,status:'completed',attempt_run_id:'implementation-'+t.spec.id,verification_run_id:'review-'+t.spec.id,verification_passed:true}));
  if(scene==='failure-waiting' && currentScene === 'failure-waiting'){}
  if(scene==='confirmation'){event('mission_message_submitted',{request_id:'request-offline',input:{kind:'instruction',message:'增加离线能力，界面工作继续'},status:'awaiting_confirmation'});event('mission_plan_change_proposed',{proposal,status:'awaiting_authorization',write_scope_delta:['offline/'],read_scope_delta:[]});}
  if(scene==='verification')event('verification_started',{implementation_run_id:'run-qa',verification_run_id:'verify-qa'},'记录已开始独立验收','qa');
  if(scene==='invalid-dependencies'){mission.tasks[0].spec.depends_on=['qa'];mission.tasks[1].spec.depends_on=['missing'];}
  if(scene==='repair'){
   mission.tasks[0]={...mission.tasks[0],status:'failed',verification_passed:false};
   mission.tasks.push({...makeTask('repair-ui','修复交付验收问题'),status:'awaiting_verification',spec:{...makeTask('repair-ui','修复交付验收问题').spec,repair_of:'ui'}});
   event('verification_failed',{verification_run_id:'original-review'},'原验收未通过，保留失败记录','ui');
  }
  if(scene==='approval')mission.status='awaiting_confirmation';
  if (scene==='empty'||scene==='approval') { mission.confirmation=null; mission.handoff.source_client='agent-ui'; }
  else if(!mission.confirmation) mission.confirmation={plan_sha256:mission.plan_sha256,selected_task_ids:tasks.map(t=>t.spec.id),approved_paths:['src','src/ui'],approved_absolute_read_paths:[],approved_absolute_write_paths:[],confirmed_by:'fixture',confirmed_at:new Date().toISOString()};
  if(scene==='single')mission.tasks=[mission.tasks[0]];
  if(scene==='many')mission.tasks=[...mission.tasks,...Array.from({length:65},(_,i)=>({...makeTask('queued-'+i,'待派发工作 '+i,['ui']),status:'blocked'}))];
  mission.updated_at=new Date(Date.parse(mission.updated_at)+60000).toISOString();
  setVersion(v=>v+1);
 },get missionUpdatedAt(){return mission.updated_at;},bumpUpdate(){mission.updated_at=new Date(Date.parse(mission.updated_at)+60000).toISOString();setVersion(v=>v+1);},updateTaskStatus(id,status){mission.tasks=mission.tasks.map(task=>task.spec.id===id?{...task,status}:task);setVersion(v=>v+1);},holdNextSnapshot(){holdSnapshot=true;},get snapshotHeld(){return Boolean(releaseSnapshot);},releaseSnapshot(){const release=releaseSnapshot;releaseSnapshot=undefined;release?.();},switchMission(id){setMissionId(id);},setConfirmationContext(context){
  confirmationContext = context;
  offline = context === 'disconnected';
  const planSha = context === 'conflict' ? 'other-plan3' : 'plan3';
  mission = {
   ...mission,
   status: context === 'canceled' ? 'canceled' : context === 'unknown' ? 'waiting' : 'active',
   workspace: {...mission.workspace, execution_mode: context === 'unknown' ? 'native_tools' : undefined},
   plan_sha256: planSha,
   confirmation: {...mission.confirmation, plan_sha256: planSha},
  };
  setVersion(v=>v+1);
 },addMessages(count){for(let i=0;i<count;i++)event('mission_message_submitted',{request_id:'message-'+i,input:{kind:'question',message:'历史进展询问 '+i},status:'answered',answer:'当前仍由两个独立分支并行推进。'});},
 addClarification(){
  event('mission_message_submitted', {
   request_id:'clarify-layout',
   input:{message:'保留当前执行任务与原验收证据。请确认接下来是否需要运行剩余工作检查。'.repeat(3)+' request_'+ 'a'.repeat(180)},
   status:'needs_clarification',
   answer:'请选择这条消息是询问还是执行要求。',
  });
 },
 get revision(){return mission.plan_revision}};
 return <Shell currentPage={page} approvalCount={0} workflowApprovalCount={0} identity={null} dashboardEnabled={false} agentVersion="fixture" updateBusy={false} currentTask={null} activeRunCount={0} quickPluginViews={[]} onNavigate={target=>setPage(typeof target==='string'?target:target.page)} onOpenPluginView={noop} onOpenSettings={noop} onOpenDashboard={noop} onOpenBuiltinAi={noop} onCheckUpdate={noop} onOpenAgentDirectory={noop} onQuit={noop}>
 <TaskCenterPage currentTask={null} dashboardEnabled={false} missionCatalog={catalog} initialMissionId={missionId} onLoadTaskHistory={async()=>[]} onLoadLocalActivity={async()=>activities()} onOpenDashboard={noop} onOpenWorkflowRun={id=>{window.workbenchFixture.openRun=id;}}/>
 </Shell>;
}
createRoot(document.getElementById('root')).render(<App/>);
