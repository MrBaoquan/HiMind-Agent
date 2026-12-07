import assert from 'node:assert/strict';
import {projectTasks, executionTodoId, missionTodo, activityNeedsUser, workflowNeedsUser, workflowWaitingNotification, workspaceKey} from '../src/pages/taskCenterModel.ts';
import {missionStage, missionProgress, missionNextAction, missionFlow, missionVerificationExplanation, missionStatusLabel, MISSION_TASK_STATUS_LABELS} from '../src/pages/missionView.ts';
import type {AgentActivityItem, MissionView, WorkflowCenterSnapshot} from '../src/services/agentApi';
import {workflowActivity} from '../src/pages/workflowActivity.ts';
const mission = (status='active', extra={}) => ({mission_id:'m1', title:'修复搜索', objective:'修复中文搜索', status,
 workspace:{root:'F:/project'}, tasks:[], plan_revision:1, plan_sha256:'hash', created_at:'2026-11-11', updated_at:'2026-11-11', ...extra}) as MissionView;
const run = (id:string, extra={}) => ({id, workflow_run_id:id, source:'workflow', title:id,status:'running',progress:null,
 created_at:'2026-11-11',updated_at:'2026-11-11',...extra}) as AgentActivityItem;
const m=mission('active',{tasks:[{attempt_run_id:'bound', status:'running'}]});
const records=[run('bound'),run('verify',{mission_id:'m1',mission_task_id:'t1'}),run('retry',{parent_run_id:'bound',parent_kind:'retry'}),
 run('root'),run('child',{parent_run_id:'root'}),run('grandchild',{parent_run_id:'child'}),
 run('orphan',{parent_run_id:'not-loaded'}),run('unknown',{mission_id:'not-loaded'}),
 run('looks_like_mission_m1'),run('cycle-a',{parent_run_id:'cycle-b'}),run('cycle-b',{parent_run_id:'cycle-a'})];
const projection=projectTasks([m],records);
assert.equal(projection.rows.length,7);
assert.deepEqual(projection.related.get('mission:m1')?.map(i=>i.id),['bound','verify','retry']);
assert.deepEqual(projection.related.get('activity:root')?.map(i=>i.id),['child','grandchild']);
for(const id of ['orphan','unknown','looks_like_mission_m1','cycle-a','cycle-b']) assert.ok(projection.rows.some(row=>row.id==='activity:'+id));
assert.equal(projectTasks([], [run('orphan',{parent_run_id:'missing'})]).rows.length,1);
assert.deepEqual(projectTasks([], [run('same'), run('same', { source: 'dashboard', workflow_run_id: undefined })]).rows.map(row => row.id).sort(), ['activity:same', 'dashboard-task:same'], 'Dashboard and local activities with the same raw ID retain distinct rows');
for(const status of ['completed','failed','canceled']) {
 const row=projectTasks([mission(status)],[]).rows[0];
 assert.equal(row.ended,true);assert.equal(row.needsUser,false);assert.equal(missionTodo(mission(status)),null);
 assert.equal(missionStage(mission(status)),status);
}
for(const status of ['draft','planned','awaiting_assignment','awaiting_confirmation']) {
 assert.ok(missionTodo(mission(status)));assert.equal(projectTasks([mission(status)],[]).rows[0].needsUser,true);
}
assert.notEqual(missionTodo(mission('awaiting_confirmation'))?.id,missionTodo(mission('awaiting_confirmation',{plan_sha256:'changed'}))?.id);
assert.equal(missionTodo(mission('active')),null);
assert.equal(missionTodo(mission('waiting')),null);
assert.equal(missionStage(mission('active',{tasks:[{status:'awaiting_verification'},{status:'running'}]})),'execute');
assert.equal(missionStage(mission('active',{tasks:[{status:'awaiting_verification'},{status:'blocked'}]})),'verify');
assert.equal(missionStage(mission('active',{tasks:[{status:'awaiting_verification'},{status:'completed'}]})),'verify');
assert.deepEqual(missionProgress(mission()),{done:0,total:0,running:0,awaitingVerification:0,startedVerification:0,ready:0,blocked:0,failed:0});
assert.equal(MISSION_TASK_STATUS_LABELS.awaiting_verification,'待另一位专家核验');
const pendingVerification=mission('active',{tasks:[{status:'awaiting_verification',verification_run_id:'',verification_passed:null}]});
assert.equal(missionNextAction(pendingVerification),'1 项结果待核验');
assert.equal(missionStatusLabel(pendingVerification),'待核验');
const preparingEvent=[{event_type:'verification_preparing'} as never];
assert.equal(missionStatusLabel(pendingVerification,preparingEvent),'待核验');
assert.equal(missionNextAction(pendingVerification,preparingEvent),'1 项结果待核验', 'stale preparing event is not a live process');
const supervisorError=[{event_type:'mission_supervisor_error',summary:'文件检查失败'} as never];
assert.equal(missionStatusLabel(pendingVerification,supervisorError),'待核验');
assert.match(missionVerificationExplanation(pendingVerification,supervisorError),/不推断进度/);
assert.equal(missionStatusLabel(pendingVerification,[...supervisorError,...preparingEvent]),'待核验');
assert.match(missionVerificationExplanation(pendingVerification),/系统将运行必需检查/);
assert.match(missionVerificationExplanation(pendingVerification),/另一位专家核对/);
assert.equal(missionFlow(pendingVerification)[3].state,'current');
const activeVerification=mission('active',{tasks:[{status:'awaiting_verification',verification_run_id:'run-verify',verification_passed:null}]});
assert.equal(missionNextAction(activeVerification),'1 项核验任务已派发，等待状态更新');
assert.equal(missionStatusLabel(activeVerification),'核验任务已派发');
assert.match(missionVerificationExplanation(activeVerification),/另一位专家核对/);
assert.equal(missionFlow(mission('waiting',{tasks:[{status:'awaiting_verification',verification_run_id:''}]}))[3].state,'current');
assert.equal(missionStatusLabel(mission('waiting'),[{event_type:'mission_pause'} as never]),'等待原因未确认');
assert.equal(missionStatusLabel(mission('waiting'),[{event_type:'mission_waiting'} as never]),'等待原因未确认');
const budgetExhaustedEvent=[{event_type:'budget_exhausted'} as never];
assert.equal(missionStatusLabel(mission('waiting'),budgetExhaustedEvent),'等待原因未确认');
assert.match(missionNextAction(mission('waiting'),budgetExhaustedEvent),/资格未确认/);
assert.equal(missionFlow(mission('active',{tasks:[{status:'awaiting_verification'},{status:'running'}]}))[2].state,'current');
const stalled=mission('active',{tasks:[{status:'failed',verification_passed:false,spec:{id:'fix',repair_of:''}}, {status:'blocked',spec:{id:'review',repair_of:''}}]});
assert.equal(missionStatusLabel(stalled),'状态待核对');
assert.match(missionNextAction(stalled),/等待系统更新/);
assert.equal(missionFlow(stalled)[2].state,'current');
assert.equal(projectTasks([stalled],[]).rows[0].needsUser,false);
assert.equal(missionTodo(stalled),null, 'coordination gap is not proof that a user action is required');
assert.ok(!missionNextAction(mission('completed')).includes('沉淀'));
for(const kind of ['external','user','','unknown']) assert.equal(activityNeedsUser(run('r',{status:'waiting',pause_kind:kind})),false);
for(const kind of ['approval','feedback','form','evidence']) assert.equal(activityNeedsUser(run('r',{status:'waiting',pause_kind:kind})),true);
const waiting=(kind:string)=>({run:{run_id:'sample-run',current_step_id:'sample-step',status:'waiting'},waiting_kind:kind}) as WorkflowCenterSnapshot['runs'][number];
assert.equal(workflowNeedsUser(waiting('external_wait')),false);
assert.equal(workflowNeedsUser(waiting('')),false);
assert.equal(workflowNeedsUser(waiting('feedback')),true);
assert.equal(workflowNeedsUser({...waiting('feedback'),interaction_request:{kind:'external_wait'}} as WorkflowCenterSnapshot['runs'][number]),false);
for (const kind of ['external_wait', '', 'unknown']) assert.equal(workflowWaitingNotification(waiting(kind)), '');
for (const [kind, action] of Object.entries({ approval: '审批', feedback: '反馈', form: '填写信息', evidence: '提交证据' })) {
  assert.equal(workflowWaitingNotification({ ...waiting(kind), workflow_name: '通知样本' }), `工作流“通知样本”正在等待${action}，请前往“待处理”处理。`);
}
assert.equal(workflowWaitingNotification({ ...waiting('approval'), interaction_request: { kind: 'external_wait' } } as WorkflowCenterSnapshot['runs'][number]), '');
assert.equal(workflowWaitingNotification({ ...waiting('external_wait'), workflow_id: 'sample', interaction_request: { id:'sample-request', run_id:'sample-run', step_id:'sample-step', status:'pending', kind:'form' } } as WorkflowCenterSnapshot['runs'][number]), '工作流“sample”正在等待填写信息，请前往“待处理”处理。');
for (const status of ['running', 'queued', 'succeeded', 'failed', 'canceled']) {
  assert.equal(workflowWaitingNotification({ ...waiting('approval'), run: { status } } as WorkflowCenterSnapshot['runs'][number]), '');
}
const userRun=run('approval',{mission_id:'m1',status:'waiting',pause_kind:'approval'});
assert.equal(projectTasks([mission()], [userRun]).rows[0].needsUser,true);
assert.equal(projectTasks([mission()], [{...userRun,status:'completed'}]).rows[0].needsUser,false);
assert.equal(workspaceKey('F:/Project/'),workspaceKey('f:/project'));
assert.notEqual(workspaceKey('/Case'),workspaceKey('/case'));
console.log('task center model checks passed: ownership, cycles, views, user actions, lifecycle, stages, plan identity');


assert.equal(projectTasks([mission('canceled')], [userRun]).rows[0].needsUser,false);
assert.equal(projectTasks([], [run('root',{status:'canceled'}),run('child',{parent_run_id:'root',status:'waiting',pause_kind:'approval'})]).rows[0].needsUser,false);
assert.equal(executionTodoId('r1','s1','feedback'),'run:r1:s1:feedback');

// B08: all surfaces consume the same associated reason, actor, eligibility/cursor.
import {missionWait, missionDeliveries, missionResponsibility, eventLabel, legacyVerificationOverrideForTask, legacyBudgetExtensionAction} from '../src/pages/missionView.ts';
import {retainBudgetRequest,clearBudgetRequest,pendingBudgetRequest} from '../src/pages/missionBudgetRequest.ts';
const waitDto = {contract_version:'mission.wait.v1',plan_sha256:'hash',cursor:5,reason:'budget_exhausted',actor:'user',budget_reason:'Token 100/100',environment_blocked:false,can_increase_budget:true,can_resume:false};
const waitingBudget=mission('waiting',{confirmation:{plan_sha256:'hash'},effective_wait:waitDto});
for(const telemetry of [[],[{event_type:'budget_exhausted'},{event_type:'task_progress'}],[{event_type:'mission_feedback_submitted'}]]) {
 assert.equal(missionStatusLabel(waitingBudget,telemetry as never),'预算已用尽');
 assert.equal(missionNextAction(waitingBudget,telemetry as never),'增加预算并继续');
}
assert.equal(missionTodo(waitingBudget)?.cursor,5);
assert.equal(missionTodo(waitingBudget)?.reason,'budget_exhausted');
assert.equal(missionTodo(waitingBudget)?.actor,'user');
assert.equal(projectTasks([waitingBudget],[]).rows[0].needsUser,true);
for(const extra of [{effective_wait:null},{effective_wait:{...waitDto,contract_version:'future'}},{effective_wait:{...waitDto,plan_sha256:'other'}},{confirmation:{plan_sha256:'old'}},{effective_wait:{...waitDto,cursor:-1}}]) {
 const unknown=mission('waiting',{...waitingBudget,...extra});
 assert.equal(missionWait(unknown),null);assert.equal(missionTodo(unknown),null);
 assert.equal(missionStatusLabel(unknown),'等待原因未确认');
}
const paused={...waitingBudget,effective_wait:{...waitDto,reason:'manual_pause',can_resume:true}};
assert.equal(missionStatusLabel(paused),'已暂停');assert.equal(missionTodo(paused),null);
assert.match(missionResponsibility(paused),/由你决定/);assert.equal(missionWait(paused)?.can_increase_budget,true);
const system={...waitingBudget,effective_wait:{...waitDto,reason:'system_verification',actor:'system',can_increase_budget:false}};
assert.equal(missionTodo(system),null);assert.match(missionNextAction(system),/不重复执行实现/);
const rootTask=(id:string,status:string,repair_of='')=>({spec:{id,repair_of},status,attempt_run_id:id+'-run',verification_run_id:id+'-verify',evidence_refs:[]});
const repaired=mission('active',{tasks:[rootTask('a','failed'),rootTask('b','blocked'),rootTask('r1','failed','a'),rootTask('r2','completed','r1')]});
assert.equal(missionProgress(repaired).total,2);assert.equal(missionProgress(repaired).done,1);
assert.equal(missionDeliveries(repaired).groups[0].attempts.length,3);
const malformed=mission('active',{tasks:[rootTask('a','failed','b'),rootTask('b','failed','a'),rootTask('missing','failed','absent')]});
assert.equal(missionProgress(malformed).total,0);assert.equal(missionDeliveries(malformed).unassociated.length,3);
const newRevision=mission('active',{tasks:[...repaired.tasks,rootTask('r3','ready','r2')]});
assert.equal(missionProgress(newRevision).done,0, 'old successes cannot complete a newer repair');
const input={expected_plan_sha256:'hash',additional_rounds:0,additional_minutes:0,additional_repair_attempts:0,additional_tokens:50,unlimited_tokens:false,additional_cost:null};
const original=retainBudgetRequest('m1',input);
assert.deepEqual(retainBudgetRequest('m1',input),original);assert.deepEqual(pendingBudgetRequest('m1','hash'),original);
assert.notEqual(retainBudgetRequest('m1',{...input,additional_tokens:60}).request_id,original.request_id);
clearBudgetRequest('m1','hash');assert.equal(pendingBudgetRequest('m1','hash'),null);
assert.match(eventLabel({event_type:'mission_feedback_submitted'} as never),/审查意见/);
assert.match(eventLabel({event_type:'mission_follow_up_format_retry'} as never),/重试/);
assert.match(eventLabel({event_type:'verification_retry_override_authorized'} as never),/人工恢复授权/);
assert.match(eventLabel({event_type:'budget_extended',payload:{increase:{legacy_verification_override:{expected_pause_event_id:'m1:1227',expected_runtime_failure_event_id:'m1:1228'}}}} as never),/保持等待/);
console.log('B08/B09 regressions passed: DTO association, telemetry, pause/system/unknown, lineage, immutable retry identity');

// QA-LEGACY-01: authoritative resume admission must agree with the user action.
import {missionResumeAction, missionActionActor} from '../src/pages/missionView.ts';
const legacy = mission('waiting',{confirmation:{plan_sha256:'hash'}, tasks:[rootTask('pending','awaiting_verification')],
 effective_wait:{...waitDto,reason:'system_verification',actor:'system',can_resume:true,can_increase_budget:false}});
assert.equal(missionResumeAction(legacy)?.label,'续跑待核验');
assert.match(missionNextAction(legacy),/续跑待核验；不重复执行已完成的实现/);
assert.match(missionResponsibility(legacy),/需要你手动续跑/);
assert.equal(missionTodo(legacy)?.kind,'verification_resume');
assert.equal(missionTodo(legacy)?.actor,'user'); assert.equal(missionActionActor(legacy),'user');
assert.equal(projectTasks([legacy],[]).rows[0].needsUser,true);
for(const patch of [{can_resume:false},{contract_version:'future'},{plan_sha256:'foreign'},
 {cursor:-1},{actor:'unknown'},{reason:'unknown'},{reason:'budget_exhausted'},{environment_blocked:true}]) {
 const denied={...legacy,effective_wait:{...legacy.effective_wait!,...patch}};
 assert.equal(missionResumeAction(denied),null);
}
const pausedVerification={...legacy,effective_wait:{...legacy.effective_wait!,reason:'manual_pause',actor:'user'}};
assert.equal(missionResumeAction(pausedVerification)?.optional,true);
assert.equal(missionTodo(pausedVerification),null);
assert.match(missionResponsibility(pausedVerification),/由你决定/);
assert.equal(missionResumeAction({...legacy,tasks:[{...legacy.tasks[0],attempt_run_id:''}]}),null);
console.log('QA-LEGACY-01 recovery action and manual-pause restrictions passed');

// A state head beyond an event page is continuation, not a permanently invalid DTO.
import {readMissionSnapshot} from '../src/pages/missionSnapshot.ts';
const pageRequests:number[]=[];
const paged=await readMissionSnapshot(async after=>{pageRequests.push(after);return {mission:{...waitingBudget,effective_wait:{...waitDto,cursor:12}},cursor:after===0?4:12,requires_snapshot:after===0,events:after===0?[{event_id:'e4',sequence:4}]:[{event_id:'e12',sequence:12}] } as never;},0);
assert.deepEqual(pageRequests,[0,4]);assert.equal(paged.snapshot.cursor,12);assert.equal(paged.snapshot.events.length,2);assert.equal(paged.replace,true);
await assert.rejects(readMissionSnapshot(async()=>({mission:{...waitingBudget,effective_wait:{...waitDto,cursor:12}},cursor:4,events:[]} as never),0),/分页未推进/);

// Explicit Waiting retry is separate from Active-only follow-up and never pre-resumes.
import {canRetryWaitingVerification} from '../src/pages/missionView.ts';
const retryTask = {spec:{id:'repair-3',repair_of:'repair-2'},status:'failed',attempt_run_id:'impl-3',verification_run_id:'verify-3',verification_passed:false} as MissionView['tasks'][number];
const retryWait = {...waitDto,cursor:1228,reason:'unknown',actor:'unknown',budget_reason:null,can_resume:false};
const retryMission = mission('waiting',{tasks:[retryTask],confirmation:{plan_sha256:'hash'},effective_wait:retryWait});
const retryEvents = [
 {event_id:'m1:1226',sequence:1226,event_type:'verification_failed',task_id:'repair-3',payload:{implementation_run_id:'impl-3',verification_run_id:'verify-3'}},
 {event_id:'m1:1227',sequence:1227,event_type:'mission_pause',task_id:'',payload:{action:'pause',verification_run_id:'verify-3'}},
 {event_id:'m1:1228',sequence:1228,event_type:'verification_runtime_failed',task_id:'repair-3',payload:{verification_run_id:'verify-3',recovery_action:'mission.verification.retry',automatic_pause:true,implementation_run_id:'impl-3',plan_sha256:'hash'}},
] as Parameters<typeof canRetryWaitingVerification>[1];
assert.equal(canRetryWaitingVerification(retryMission,retryEvents,retryTask),true);
const legacyRetryEvents=retryEvents.map(event=>event.event_type==='mission_pause'
 ? {...event,payload:{action:'pause'}} : event.event_type==='verification_runtime_failed'
 ? {...event,payload:{verification_run_id:'verify-3',recovery_action:'mission.verification.retry'}} : event);
const legacyOverride=legacyVerificationOverrideForTask(retryMission,legacyRetryEvents,retryTask);
assert.deepEqual(legacyOverride,{expected_pause_event_id:'m1:1227',expected_runtime_failure_event_id:'m1:1228'});
assert.equal(canRetryWaitingVerification(retryMission,legacyRetryEvents,retryTask),true,
 'an explicit same-delivery UI action can submit the exact legacy event pair');
const legacyBudgetEvent={event_id:'m1:1229',sequence:1229,event_type:'budget_extended',task_id:'',payload:{plan_sha256:'hash',increase:{
 additional_rounds:0,additional_minutes:120,additional_repair_attempts:0,additional_tokens:null,unlimited_tokens:false,additional_cost:null,
 legacy_verification_override:legacyOverride,
}}} as typeof retryEvents[number];
const afterLegacyBudget=mission('waiting',{tasks:[retryTask],confirmation:{plan_sha256:'hash'},effective_wait:{...retryWait,cursor:1229,budget_reason:'repair limit reached'}});
assert.deepEqual(legacyVerificationOverrideForTask(afterLegacyBudget,[...legacyRetryEvents,legacyBudgetEvent],retryTask),legacyOverride);
assert.equal(canRetryWaitingVerification(afterLegacyBudget,[...legacyRetryEvents,legacyBudgetEvent],retryTask),true);
const secondBudgetEvent={...legacyBudgetEvent,event_id:'m1:1231',sequence:1231};
const twiceExtended=mission('waiting',{tasks:[retryTask],confirmation:{plan_sha256:'hash'},effective_wait:{...retryWait,cursor:1231,budget_reason:'repair limit reached'}});
assert.deepEqual(legacyVerificationOverrideForTask(twiceExtended,[...legacyRetryEvents,legacyBudgetEvent,secondBudgetEvent],retryTask),legacyOverride);
assert.equal(canRetryWaitingVerification(twiceExtended,[...legacyRetryEvents,legacyBudgetEvent,secondBudgetEvent],retryTask),true);
assert.equal(legacyVerificationOverrideForTask(twiceExtended,[...legacyRetryEvents,legacyBudgetEvent,
 {event_id:'m1:1230',sequence:1230,event_type:'mission_pause',task_id:'',payload:{}},secondBudgetEvent] as never,retryTask),null);
const nonTimeOnlyLegacyBudget={...legacyBudgetEvent,payload:{increase:{...legacyBudgetEvent.payload.increase,additional_rounds:1}}};
assert.equal(legacyVerificationOverrideForTask(afterLegacyBudget,[...legacyRetryEvents,nonTimeOnlyLegacyBudget],retryTask),null);
const exhaustedLegacy=mission('waiting',{tasks:[retryTask],confirmation:{plan_sha256:'hash'},effective_wait:{...retryWait,budget_reason:'time limit'}});
assert.equal(canRetryWaitingVerification(exhaustedLegacy,legacyRetryEvents,retryTask),false,
 'a same-delivery retry remains unavailable until exhausted resources are addressed');
for (const extra of [
 {sequence:1229,event_type:'mission_pause',task_id:'',payload:{}},
 {sequence:1229,event_type:'budget_exhausted',task_id:'',payload:{}},
 {sequence:1229,event_type:'verification_runtime_failed',task_id:'repair-3',payload:{verification_run_id:'wrong',recovery_action:'mission.verification.retry'}},
]) assert.equal(canRetryWaitingVerification(retryMission,[...retryEvents,extra] as typeof retryEvents,retryTask),false);
assert.equal(canRetryWaitingVerification({...retryMission,status:'active'},retryEvents,retryTask),false);
assert.equal(canRetryWaitingVerification({...retryMission,confirmation:null},retryEvents,retryTask),false);
const unauthorizedLegacyBudget=legacyBudgetExtensionAction(true,false);
assert.equal(unauthorizedLegacyBudget.disabled,true);
assert.match(unauthorizedLegacyBudget.label,/人工授权/);
assert.match(unauthorizedLegacyBudget.description,/不会提交增额/);
const authorizedLegacyBudget=legacyBudgetExtensionAction(true,true);
assert.equal(authorizedLegacyBudget.disabled,false);
assert.match(authorizedLegacyBudget.label,/保持等待/);
assert.match(authorizedLegacyBudget.description,/单独确认重试同一交付核验/);
const ownedEvents = retryEvents;
assert.equal(canRetryWaitingVerification(retryMission,ownedEvents,retryTask),true);
assert.equal(canRetryWaitingVerification(retryMission,ownedEvents.map(event=>event.event_type==='verification_runtime_failed'
 ? {...event,payload:{...event.payload,automatic_pause:false}} : event),retryTask),false);
assert.equal(canRetryWaitingVerification({...retryMission,tasks:[retryTask,{...retryTask,spec:{...retryTask.spec,id:'child',repair_of:'repair-3'}}]},retryEvents,retryTask),false);
console.log('Explicit same-delivery Waiting retry/manual pause guards passed');

// P4: Store Running is occupancy, not proof that the current LocalRun is live.
import {missionRunningTasks, missionTaskActivity, missionTaskExecutionLabel, missionSchedulingWait, missionRunningVerifications} from '../src/pages/missionView.ts';
const executing = mission('active', {tasks:[{...rootTask('work','running'),spec:{id:'work',title:'实现任务',depends_on:[],execution:{executor:'personal.codex',role_id:'implementer'}}}]});
const currentRun = run('work-run',{mission_id:'m1',mission_task_id:'work'});
assert.equal(missionProgress(executing).running,1);
assert.equal(missionRunningTasks(executing).length,0);
assert.equal(missionTaskExecutionLabel(executing,executing.tasks[0]),'已派发，等待运行状态');
assert.equal(missionStatusLabel(executing),'已派发，等待运行状态');
assert.match(missionNextAction(executing),/已派发.*等待执行器运行状态/);
assert.match(missionResponsibility(executing),/已派发.*等待执行器运行状态/);
assert.equal(missionRunningTasks(executing,[currentRun]).length,1);
assert.equal(missionStatusLabel(executing,[],[currentRun]),'专家执行中');
for(const patch of [{mission_id:'foreign'},{mission_task_id:'foreign'},{workflow_run_id:'old-attempt'},{mission_id:undefined},{mission_task_id:undefined}]) {
 const stale={...currentRun,...patch};
 assert.equal(missionTaskActivity(executing,executing.tasks[0],[stale]),undefined);
 assert.equal(missionRunningTasks(executing,[stale]).length,0);
}
for(const status of ['queued','waiting','succeeded','failed']) {
 const activity={...currentRun,status};
 assert.equal(missionRunningTasks(executing,[activity]).length,0);
 assert.equal(missionTaskExecutionLabel(executing,executing.tasks[0],[activity]),status==='waiting'?'执行等待中':'已派发，等待运行状态');
 assert.equal(missionStatusLabel(executing,[],[activity]),status==='waiting'?'执行等待中':'已派发，等待运行状态');
}
for(const status of ['completed','failed','canceled','awaiting_confirmation']) assert.equal(missionRunningTasks({...executing,status} as MissionView,[currentRun]).length,0);
for(const status of ['completed','awaiting_verification','ready']) assert.equal(missionRunningTasks({...executing,tasks:[{...executing.tasks[0],status}]} as MissionView,[currentRun]).length,0);
assert.equal(missionRunningTasks({...executing,tasks:[{...executing.tasks[0],attempt_run_id:''}]},[currentRun]).length,0);
assert.equal(missionRunningTasks({...executing,status:'waiting'},[currentRun]).length,1,'An explicitly live in-flight attempt may finish while later dispatch is paused.');
const reviewActivity=run(legacy.tasks[0].verification_run_id,{mission_id:'m1',mission_task_id:'pending'});
assert.equal(missionRunningVerifications(legacy,[reviewActivity]).length,1);
assert.equal(missionRunningVerifications(legacy,[{...reviewActivity,workflow_run_id:legacy.tasks[0].attempt_run_id}]).length,0);
assert.equal(missionRunningVerifications({...legacy,effective_wait:null},[reviewActivity]).length,0,'Independent review keeps its exact wait/plan gate.');

const schedulingEvent=(sequence:number,event_type:string,reason:unknown,extra={})=>({mission_id:'m1',sequence,event_type,
 payload:{plan_sha256:'hash',scheduling:{waiting:reason?[{task_id:'work',reason}]:[]}},...extra}) as Parameters<typeof missionSchedulingWait>[2][number];
const admitted=schedulingEvent(1,'parallel_wave_admitted',{code:'max_active_tasks',limit:3});
const resourceWait=schedulingEvent(2,'parallel_wave_waiting',{code:'resource_busy',holder_task_id:'work',conflict:{name:'build'}});
assert.equal(missionSchedulingWait(executing,'work',[resourceWait,admitted]),'等待 实现任务 释放资源 · build');
assert.equal(eventLabel(resourceWait),'调度等待依赖、名额或资源释放');
assert.equal(missionSchedulingWait(executing,'work',[resourceWait,schedulingEvent(3,'parallel_wave_admitted',null)]),'','A later admission clears older waits.');
assert.equal(missionSchedulingWait(executing,'work',[admitted,{...resourceWait,mission_id:'other'}]),'等待并发名额（上限 3）');
assert.equal(missionSchedulingWait(executing,'work',[admitted,{...resourceWait,payload:{...resourceWait.payload,plan_sha256:'old'}}]),'等待并发名额（上限 3）');
for(const [reason,expected] of [
 [{code:'dependencies_not_verified',task_ids:['work']},'等待依赖通过验收：实现任务'],
 [{code:'executor_capacity',executor:'personal.codex',limit:1},'等待 personal.codex 的执行名额（上限 1）'],
] as const) assert.equal(missionSchedulingWait(executing,'work',[schedulingEvent(1,'parallel_wave_waiting',reason)]),expected);
console.log('P4 runtime-live checks passed: exact ownership/attempt, queued/waiting/missing, occupancy, terminal guards, independent review gate, scheduling waits');

// R73: an exact unknown-delivery receipt keeps occupancy, but never claims a
// live process or admits an automatic retry, resume, or new dispatch.
import {missionTaskAttemptResolution, missionManualTakeoverRequired} from '../src/pages/missionView.ts';
const takeoverReceipt = {contract_version:'mission.attempt_resolution.v1',state:'manual_takeover_required',
 delivery_state:'unknown',automatic_retry_allowed:false,request_id:'takeover-request',event_id:'m1:1230',
 run_id:'work-run',step_id:'implementation',attempt:2,proposal_binding_sha256:'proposal-sha256',recorded_at:'2026-11-23T02:00:00Z'};
const takeover = mission('active',{...executing,tasks:[{...executing.tasks[0],attempt_resolution:takeoverReceipt}]});
assert.equal(missionTaskAttemptResolution(takeover.tasks[0]),takeover.tasks[0].attempt_resolution);
assert.equal(missionManualTakeoverRequired(takeover),true);
assert.equal(missionProgress(takeover).running,1,'The assigned slot remains occupied until the host resolves it.');
assert.equal(missionTaskActivity(takeover,takeover.tasks[0],[currentRun]),undefined,'An exact receipt overrides stale live telemetry.');
assert.equal(missionRunningTasks(takeover,[currentRun]).length,0);
assert.equal(missionTaskExecutionLabel(takeover,takeover.tasks[0],[currentRun]),'等待接管');
assert.equal(missionStatusLabel(takeover,[],[currentRun]),'等待接管');
assert.equal(missionStage(takeover),'waiting');
assert.equal(missionActionActor(takeover,[currentRun]),'user');
assert.match(missionResponsibility(takeover,[currentRun]),/人工接管.*核对回执.*不自动重试/);
assert.match(missionNextAction(takeover,[],[currentRun]),/核对原轮次回执.*不自动重试或重新派发/);
assert.equal(missionResumeAction(takeover,[currentRun]),null);
const takeoverWait = mission('waiting',{...takeover,status:'waiting',confirmation:{plan_sha256:'hash'},
 effective_wait:{...waitDto,reason:'manual_takeover_required',can_increase_budget:false,can_resume:false}});
assert.equal(missionWait(takeoverWait)?.budget_reason,'Token 100/100','Manual takeover must retain the independent budget reason.');
assert.equal(missionStatusLabel(takeoverWait),'等待接管');
assert.equal(missionTodo(takeoverWait),null,'A takeover receipt does not invent a UI recovery action.');
assert.equal(missionResumeAction(takeoverWait),null);
const reasonOnlyTakeover = mission('waiting',{...legacy,effective_wait:{...legacy.effective_wait!,reason:'manual_takeover_required',can_resume:true}});
assert.equal(missionManualTakeoverRequired(reasonOnlyTakeover),true);
assert.equal(missionResumeAction(reasonOnlyTakeover),null,'Even contradictory legacy can_resume cannot authorize takeover recovery.');
assert.equal(missionTodo(reasonOnlyTakeover),null);
const takeoverRetry = {...retryMission,effective_wait:{...retryWait,reason:'manual_takeover_required'}};
assert.equal(canRetryWaitingVerification(takeoverRetry,retryEvents,retryTask),false);
assert.equal(legacyVerificationOverrideForTask(takeoverRetry,legacyRetryEvents,retryTask),null);
for(const patch of [{run_id:'old-attempt'},{contract_version:'future'},{state:'resolved'},
 {delivery_state:'delivered'},{automatic_retry_allowed:true}]) {
 const unmatched=mission('active',{...executing,tasks:[{...executing.tasks[0],attempt_resolution:{...takeoverReceipt,...patch}}]});
 assert.equal(missionTaskAttemptResolution(unmatched.tasks[0]),null);
 assert.equal(missionManualTakeoverRequired(unmatched),false);
 assert.equal(missionRunningTasks(unmatched,[currentRun]).length,1,'An unmatched receipt cannot contaminate the current live attempt.');
 assert.equal(missionTaskExecutionLabel(unmatched,unmatched.tasks[0],[currentRun]),'执行中');
}
for(const status of ['completed','failed','canceled','awaiting_confirmation']) {
 const ended={...takeover,status} as MissionView;
 assert.equal(missionManualTakeoverRequired(ended),false);
 assert.notEqual(missionStatusLabel(ended),'等待接管','Historical receipts cannot rewrite a Mission terminal or unconfirmed state.');
 assert.notEqual(missionTaskExecutionLabel(ended,ended.tasks[0]),'等待接管');
}
for(const status of ['completed','failed','canceled','ready','awaiting_verification']) {
 const changed=mission('active',{...takeover,tasks:[{...takeover.tasks[0],status}]});
 assert.equal(missionTaskAttemptResolution(changed.tasks[0]),null);
 assert.equal(missionManualTakeoverRequired(changed),false);
 assert.equal(missionTaskExecutionLabel(changed,changed.tasks[0]),MISSION_TASK_STATUS_LABELS[changed.tasks[0].status]);
}
assert.equal(missionTaskAttemptResolution({...takeover.tasks[0],attempt_run_id:''}),null);
assert.equal(missionTaskAttemptResolution({...takeover.tasks[0],attempt_resolution:null}),null);
console.log('R73 takeover receipt checks passed: exact run identity, stale telemetry, retained occupancy/budget, no resume/retry, terminal and legacy guards');

const unresolved = mission('active', {...executing, confirmation:{plan_sha256:'hash'}, effective_wait:{...waitDto,
  reason:'executor_reconciliation_required',actor:'user',can_resume:false,can_increase_budget:false}});
assert.equal(missionStatusLabel(unresolved),'执行回执待核对');
assert.equal(missionStage(unresolved),'waiting');
assert.equal(missionTodo(unresolved)?.kind,'attention');
assert.equal(missionManualTakeoverRequired(unresolved),false,'An observation must not fabricate an approved takeover.');
assert.equal(missionResumeAction(unresolved),null);
assert.match(missionNextAction(unresolved),/核对前不重试/);
const uncertainActivity={...currentRun,status:'waiting',error:'MISSION_EXECUTOR_DELIVERY_UNCERTAIN: inspect first'};
assert.equal(missionTaskExecutionLabel(unresolved,unresolved.tasks[0],[uncertainActivity]),'执行回执待核对');
assert.equal(missionRunningTasks(unresolved,[uncertainActivity]).length,0);
assert.notEqual(missionTaskExecutionLabel(unresolved,unresolved.tasks[0],[{...uncertainActivity,workflow_run_id:'other'}]),'执行回执待核对');
assert.notEqual(missionStatusLabel({...unresolved,status:'completed'}),'执行回执待核对');
const workflowItem = (id:string,status:string,error='') => ({workflow_id:id,workflow_name:id,
  run:{run_id:id,status,error,created_at:'2026-11-24T00:00:00Z'},waiting_kind:'external_wait'}) as WorkflowCenterSnapshot['runs'][number];
const unknownItem=workflowItem('unknown','waiting','MISSION_EXECUTOR_DELIVERY_UNCERTAIN: inspect first');
assert.equal(workflowActivity([unknownItem]).runningCount,0);
assert.equal(workflowActivity([unknownItem]).summary?.stage,'执行回执待核对');
assert.equal(workflowActivity([unknownItem]).summary?.status,'waiting');
assert.equal(workflowActivity([unknownItem,workflowItem('queued','queued'),workflowItem('live','running')]).summary?.runId,'live');
assert.equal(workflowActivity([unknownItem,workflowItem('live','running')]).runningCount,1);
assert.equal(workflowActivity([workflowItem('q','queued')]).summary?.stage,'等待执行');
assert.equal(workflowActivity([workflowItem('done','completed')]).summary,null);
assert.equal(workflowActivity([]).summary,null);
console.log('R122 current delivery uncertainty and queued/running/waiting summary checks passed');

const pageMission = { ...waitingBudget, mission_id: 'pinned', effective_wait: { ...waitDto, cursor: 9 } };
const event = (id: string, sequence: number, mission_id = 'pinned') => ({ event_id: id, sequence, mission_id });
const repeated = await readMissionSnapshot(async after => (after === 0
  ? { mission: pageMission, cursor: 4, requires_snapshot: true, events: [event('four', 4), event('one', 1)] }
  : { mission: pageMission, cursor: 9, events: [event('nine', 9), event('four', 4)] }) as never, 0);
assert.deepEqual(repeated.snapshot.events.map(value => value.event_id), ['one', 'four', 'nine']);
const broken = await readMissionSnapshot(async after => ({
  mission: pageMission, cursor: 9, requires_snapshot: true, events: [event('nine', 9)],
}) as never, 0);
assert.equal(broken.snapshot.requires_snapshot, true);
await assert.rejects(readMissionSnapshot(async () => ({
  mission: pageMission, cursor: 9, events: [event('crossed', 9, 'other')],
}) as never, 0), /归属/);
await assert.rejects(readMissionSnapshot(async () => ({
  mission: pageMission, cursor: 9, events: [event('first', 9), event('duplicate-clock', 9)],
}) as never, 0), /冲突/);
await assert.rejects(readMissionSnapshot(async after => ({
  mission: after ? {...pageMission, mission_id: 'different'} : pageMission, cursor: after ? 9 : 4, events: [],
}) as never, 0), /归属不一致/);
console.log('Mission snapshot pagination verifies unordered pages, duplicate events, incomplete history and distinct Mission ownership');
