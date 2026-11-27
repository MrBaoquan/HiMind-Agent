import assert from 'node:assert/strict';
import { reviewedNativeAttempt, nativeAbandonReceipt, pendingNativeAbandon, retainNativeAbandon, clearNativeAbandon, nativeDispositionReceipt, nativeTakeoverReceipt, retainNativeDisposition, pendingNativeDisposition, clearNativeDisposition } from '../src/services/missionNativeAttempt.ts';
import type { NativeExecutorEvents, NativeAbandonRequest, NativeTakeoverRequest } from '../src/services/missionNativeAttempt.ts';
import type { MissionEvent, MissionView } from '../src/services/agentApi.ts';

const mission = {mission_id:'mission-1',status:'waiting',plan_revision:1,plan_sha256:'a'.repeat(64),confirmation:{plan_sha256:'a'.repeat(64)},
  workspace:{execution_mode:'native_tools'},effective_wait:{contract_version:'mission.wait.v1',plan_sha256:'a'.repeat(64),reason:'executor_reconciliation_required',can_resume:false},
  tasks:[{status:'running',attempt_run_id:'original-run',verification_run_id:'',verification_passed:null,spec:{id:'work',execution:{executor:'personal.codex'}}}]} as unknown as MissionView;
const read = {schema_version:'mission_executor_events.v1',mission_id:'mission-1',run_id:'original-run',executor_identity:'original-run:work:1',observation_only:true,
  page:{last_sequence:7,after_sequence:0,next_sequence:7,has_more:false,events:[],evidence:{schema_version:'codex_native_evidence.v1',observed_through_sequence:7,native_thread_id:'thread-1',terminal_observation:'not_observed',terminal_event_count:0,unfinished_command_count:1,automatic_retry_allowed:false,native_stop_proven:false,business_completion_proven:false}}} satisfies NativeExecutorEvents;
assert.equal(reviewedNativeAttempt(mission,read)?.attempt,1);
let count = 1;
for (const mutate of [
  (m:any,r:any)=>{m.status='canceled'}, (m:any,r:any)=>{m.workspace.execution_mode='sparse_edits'},
  (m:any,r:any)=>{m.confirmation.plan_sha256='other'},(m:any,r:any)=>{m.effective_wait.reason='manual_pause'},
  (m:any,r:any)=>{m.effective_wait.can_resume=true},(m:any,r:any)=>{m.tasks[0].verification_run_id='verify'},
  (m:any,r:any)=>{m.tasks[0].spec.execution.executor='acp.other'},(m:any,r:any)=>{m.tasks.push({...m.tasks[0],spec:{...m.tasks[0].spec,id:'peer'}})},
  (m:any,r:any)=>{r.mission_id='other'},(m:any,r:any)=>{r.run_id='other'},(m:any,r:any)=>{r.executor_identity='original-run:work:0'},
  (m:any,r:any)=>{r.observation_only=false},(m:any,r:any)=>{r.page.evidence.native_thread_id='bad thread'},
  (m:any,r:any)=>{r.page.evidence.observed_through_sequence=8},(m:any,r:any)=>{r.page.evidence.terminal_event_count=1},
  (m:any,r:any)=>{r.page.evidence.terminal_observation='completed'},(m:any,r:any)=>{r.page.evidence.native_stop_proven=true},
  (m:any,r:any)=>{r.page.evidence.automatic_retry_allowed=true},(m:any,r:any)=>{r.page.evidence.business_completion_proven=true},
]) {const m=structuredClone(mission),r=structuredClone(read);mutate(m,r);assert.equal(reviewedNativeAttempt(m,r),null);count++;}
const decision = {mission_id:'mission-1',task_id:'work',event_type:'mission_attempt_abandoned',payload:{delivery_state:'unknown',native_stop_proven:false,business_completion_proven:false,automatic_retry_allowed:false,workspace_claim_retained:true}} as unknown as MissionEvent;
assert.equal(nativeAbandonReceipt(decision,'mission-1'),decision);count++;
assert.equal(nativeAbandonReceipt(decision,'other'),null);count++;
for (const key of ['native_stop_proven','business_completion_proven','automatic_retry_allowed','workspace_claim_retained']) {
  const changed=structuredClone(decision);changed.payload[key]=!changed.payload[key];assert.equal(nativeAbandonReceipt(changed,'mission-1'),null);count++;
}
const values=new Map<string,string>();
Object.defineProperty(globalThis,'localStorage',{value:{getItem:(key:string)=>values.get(key)??null,setItem:(key:string,value:string)=>values.set(key,value),removeItem:(key:string)=>values.delete(key)}});
const request={...reviewedNativeAttempt(mission,read)!,schema_version:'mission.attempt.abandon.v1',request_id:'stable-request',reason:'retain uncertainty',acknowledge_delivery_unknown:true,acknowledge_native_stop_unproven:true,acknowledge_no_automatic_retry:true,acknowledge_workspace_claim_retained:true} satisfies NativeAbandonRequest;
retainNativeAbandon(request);assert.deepEqual(pendingNativeAbandon('mission-1'),request);count++;
assert.equal(pendingNativeAbandon('other'),null);count++;
values.set('himind.native-abandon.v1:mission-1','damaged');assert.throws(()=>pendingNativeAbandon('mission-1'));count++;
clearNativeAbandon('mission-1');assert.equal(pendingNativeAbandon('mission-1'),null);count++;
const takeover = {...request,schema_version:'mission.attempt.takeover.v2',request_id:'takeover-request'} satisfies NativeTakeoverRequest;
retainNativeDisposition(takeover);assert.deepEqual(pendingNativeDisposition('mission-1'),takeover);count++;
assert.throws(()=>retainNativeAbandon(request));assert.deepEqual(pendingNativeDisposition('mission-1'),takeover);count+=2;
const takeoverDecision = {...decision,event_type:'mission_attempt_takeover_recorded',payload:{...decision.payload,request:takeover}};
assert.equal(nativeTakeoverReceipt(takeoverDecision,'mission-1'),takeoverDecision);count++;
assert.equal(nativeDispositionReceipt(takeoverDecision,'mission-1',takeover),takeoverDecision);count++;
assert.equal(nativeDispositionReceipt(takeoverDecision,'mission-1',request),null);count++;
for (const [key,value] of [['request_id','other'],['expected_observed_through_sequence',8],['expected_native_thread_id','other-thread'],['reason','changed reason']]) {
 const wrong=structuredClone(takeoverDecision);(wrong.payload.request as unknown as Record<string,unknown>)[key as string]=value;
 assert.equal(nativeDispositionReceipt(wrong,'mission-1',takeover),null);count++;
}
assert.equal(nativeDispositionReceipt({...takeoverDecision,event_type:'mission_attempt_abandoned'},'mission-1'),null);count++;
assert.equal(nativeDispositionReceipt({...takeoverDecision,task_id:'other'},'mission-1',takeover),null);count++;
clearNativeDisposition('mission-1');retainNativeAbandon(request);assert.throws(()=>retainNativeDisposition(takeover));count++;
assert.equal(nativeDispositionReceipt({...decision,payload:{...decision.payload,request}},'mission-1',request)?.event_type,'mission_attempt_abandoned');count++;
clearNativeDisposition('mission-1');
for (const bad of [{...takeover,acknowledge_no_automatic_retry:false},{...takeover,extra:'forged'},{...takeover,expected_observed_through_sequence:0}]) {
 values.set('himind.native-abandon.v1:mission-1',JSON.stringify(bad));assert.throws(()=>pendingNativeDisposition('mission-1'));assert.throws(()=>retainNativeDisposition(request));count+=2;
}
clearNativeDisposition('mission-1');
console.log('PASS '+count+' native attempt presentation and retained-request assertions; no executor calls');
