import assert from 'node:assert/strict';
import {writeFileSync} from 'node:fs';
import {resolve} from 'node:path';
import {createServer} from 'vite';
import react from '@vitejs/plugin-react';
import {chromium} from 'playwright';
import {createRuntime, workspace} from './remediation/service-ui-runtime.mjs';

// Synthetic transport fixture against production React components. This is not
// native execution, actual approval, an installed build, or an old-run decision.
const runtime = createRuntime('native-review', {shortTemporary:true});
const save = (name, value) => writeFileSync(resolve(runtime.directory, name), JSON.stringify(value,null,2));
const stamp='2026-11-25T00:00:00Z',plan='a'.repeat(64);
const assertions=[], requests=[], geometry=[], errors=[], reasonFields=[];
let mode='normal', decision=null, heldResolve, held=false, writes=0;
const task={spec:{id:'work',title:'原生未知尝试夹具',objective:'只验证审阅界面',depends_on:[],read_paths:[],write_paths:[],acceptance_criteria:['不重发'],required_checks:[],execution:{executor:'personal.codex',role_id:'implementer',model:''}},status:'running',attempt_run_id:'original-run',verification_run_id:'',verification_passed:null,evidence_refs:[]};
const original={schema_version:'mission.v1',mission_id:'native-review-fixture',title:'原生未知尝试审阅夹具',objective:'合成传输状态，不执行模型',status:'waiting',workspace:{root:workspace,read_scope:[],write_scope:[],execution_mode:'native_tools',permission_mode:'full_access'},acceptance_criteria:['保留未知'],plan_revision:1,plan_sha256:plan,plan_summary:'合成夹具',required_acceptance:[],proposed_tasks:[],budget:{max_rounds:1,max_minutes:12,max_repair_attempts:0,max_total_tokens:null,max_cost:null},usage:null,confirmation:{plan_sha256:plan,confirmed_at:stamp,confirmed_by:'fixture',approved_paths:[],approved_absolute_read_paths:[],approved_absolute_write_paths:[]},tasks:[task],created_at:stamp,updated_at:stamp,effective_wait:{contract_version:'mission.wait.v1',plan_sha256:plan,cursor:1,reason:'executor_reconciliation_required',actor:'user',budget_reason:null,environment_blocked:false,can_increase_budget:false,can_resume:false}};
let mission=structuredClone(original);
function eventPage(after=0){
 if(mode==='acp-read')return {schema_version:'mission_executor_events.v1',mission_id:mission.mission_id,run_id:'original-run',executor_identity:'original-run:work:1',observation_only:true,page:{schema_version:'acp_native_events.v1',runtime_provider:'acp.deepseek-harness',after_sequence:after,next_sequence:3,last_sequence:3,has_more:false,events:['session.started','prompt.dispatch_started','prompt.failed'].map((event_kind,index)=>({sequence:index+1,observed_at:stamp,observation:{event_kind,item_kind:null,status:null,native_item_id:null,exit_code:null}})).filter(event=>event.sequence>after),evidence:{schema_version:'acp_native_evidence.v1',observed_through_sequence:3,native_thread_id:'acp-thread-1',terminal_observation:'failed',terminal_event_count:1,unfinished_command_count:0,automatic_retry_allowed:false,native_stop_proven:false,business_completion_proven:false}}};
 const all=Array.from({length:7},(_,index)=>({sequence:index+1,observed_at:stamp,observation:{event_kind:index===0?'thread.started':'item.started',item_kind:'command_execution',status:'in_progress',native_item_id:'item-'+index,exit_code:null}}));
 const empty=mode==='empty';
 return {schema_version:'mission_executor_events.v1',mission_id:mission.mission_id,run_id:'original-run',executor_identity:'original-run:work:1',observation_only:true,page:{after_sequence:after,next_sequence:empty?0:7,last_sequence:empty?0:7,has_more:false,events:empty?[]:all.filter(event=>event.sequence>after),evidence:empty?null:{schema_version:'codex_native_evidence.v1',observed_through_sequence:7,native_thread_id:'thread-1',terminal_observation:'not_observed',terminal_event_count:0,unfinished_command_count:1,automatic_retry_allowed:false,native_stop_proven:false,business_completion_proven:false}}};
}
function record(input){
 decision={event_id:'native-decision-1',mission_id:mission.mission_id,sequence:2,event_type:input.schema_version==='mission.attempt.takeover.v2'?'mission_attempt_takeover_recorded':'mission_attempt_abandoned',task_id:'work',summary:input.schema_version==='mission.attempt.takeover.v2'?'合成接管收据':'合成放弃收据',occurred_at:stamp,payload:{request:input,delivery_state:'unknown',native_stop_proven:false,business_completion_proven:false,automatic_retry_allowed:false,workspace_claim_retained:true}};
 if(input.schema_version==='mission.attempt.takeover.v2') mission={...mission,tasks:[{...task,attempt_resolution:{contract_version:'mission.attempt_resolution.v1',state:'manual_takeover_required',delivery_state:'unknown',automatic_retry_allowed:false,request_id:input.request_id,event_id:decision.event_id,run_id:input.run_id,step_id:input.step_id,attempt:input.attempt,proposal_binding_sha256:'',native_thread_id:input.expected_native_thread_id,observed_through_sequence:input.expected_observed_through_sequence,recorded_at:stamp}}],effective_wait:{...mission.effective_wait,cursor:2,reason:'manual_takeover_required',can_resume:false}};
 else mission={...mission,status:'canceled',tasks:[{...task,status:'canceled'}],effective_wait:{...mission.effective_wait,cursor:2,reason:'not_waiting',actor:'none'}};return decision;
}
async function transport(command,args){
 requests.push({command,args});
 if(command==='get_mission_snapshot')return {mission,events:decision?[decision]:[],cursor:decision?2:1};
 if(command==='get_mission_attempt_disposition')return decision;
 if(command==='read_mission_executor_events'){
  if(mode==='read-error')throw Error('合成读取失败');
  if(held){held=false;await new Promise(accept=>{heldResolve=accept;});}
  return eventPage(args.input.after_sequence);
 }
 if(command==='abandon_mission_attempt'||command==='takeover_mission_attempt'){
  writes++;
  if(mode==='reject')return {status:'not_recorded',disposition:null,error:'正式审批已拒绝，未记录放弃决定。'};
  if(mode==='lost'){record(args.input);throw Error('合成传输中断，实际夹具已记录');}
  if(mode==='mismatch'){const result=structuredClone(record(args.input));result.payload.request.expected_observed_through_sequence++;return {status:'recorded',disposition:result};}
  return {status:'recorded',disposition:record(args.input)};
 }
 throw Error('Unexpected command '+command);
}
const entry=`import React from 'react';import {createRoot} from 'react-dom/client';import {CollaborationTaskDetail} from '/src/pages/MissionTeamPanel';import '/styles.css';
window.__TAURI_INTERNALS__={invoke:async(command,args={})=>{const r=await fetch('/native-review-transport',{method:'POST',headers:{'Content-Type':'application/json'},body:JSON.stringify({command,args})});const v=await r.json();if(!v.ok)throw Error(v.error);return v.value;}};
createRoot(document.getElementById('root')).render(<main className="main"><div className="main-content"><CollaborationTaskDetail missionId="native-review-fixture" onBack={()=>{}} onRefresh={async()=>{}}/></div></main>);`;
const virtual=resolve(workspace,'frontend/__native-review-entry.tsx').replaceAll('\\','/');
let browser,server,page;
const checked=name=>{assertions.push(name);console.log('PASS '+name);};
async function until(fn){const deadline=Date.now()+15000;while(Date.now()<deadline){if(fn())return;await new Promise(accept=>setTimeout(accept,30));}throw Error('Fixture condition timed out');}
async function open(){await page.getByRole('button',{name:'审阅未知执行',exact:true}).click();await page.getByRole('dialog').waitFor();}
async function consent(){for(const label of ['执行回执仍为未知。','原生命令是否停止尚未证实。','不自动重试或重发原尝试。','保留原运行、日志和工作区占用。'])await page.getByLabel(label,{exact:true}).check();const reason=page.getByRole('dialog').getByRole('textbox');assert.equal(await reason.count(),1);reasonFields.push(await reason.evaluate(el=>({value:el.value,labels:[...el.labels].map(label=>label.textContent)})));await reason.fill('在保留未知与占用的前提下结束编排。');}
async function capture(name){await page.screenshot({path:resolve(runtime.directory,name+'.png'),fullPage:true});}
try{
 server=await createServer({root:resolve(workspace,'frontend'),cacheDir:runtime.cache,configFile:false,plugins:[react(),{
  name:'native-attempt-review-transport',resolveId(id){if(id==='/__native-review-entry.tsx'||id===virtual)return virtual;},load(id){if(id===virtual)return entry;},configureServer(server){
   server.middlewares.use('/native-review-transport',async(req,res)=>{try{const chunks=[];for await(const chunk of req)chunks.push(chunk);const {command,args}=JSON.parse(Buffer.concat(chunks));const value=await transport(command,args);res.setHeader('Content-Type','application/json');res.end(JSON.stringify({ok:true,value}));}catch(error){res.end(JSON.stringify({ok:false,error:String(error)}));}});
   server.middlewares.use('/native-review',async(req,res,next)=>{if(req.url?.split('?')[0]&&req.url.split('?')[0]!=='/')return next();res.setHeader('Content-Type','text/html');res.end(await server.transformIndexHtml('/native-review','<!doctype html><html lang="zh-CN"><meta name="viewport" content="width=device-width,initial-scale=1"><body><div id="root"></div><script type="module" src="/__native-review-entry.tsx"></script></body></html>'));});
  }
 }],server:{host:'127.0.0.1',port:0}});await server.listen();
 browser=await chromium.launch({headless:true,channel:'msedge'});page=await browser.newPage({viewport:{width:1280,height:900}});page.on('pageerror',error=>errors.push(error.message));
 const url='http://127.0.0.1:'+server.httpServer.address().port+'/native-review';
 await page.goto(url);await page.getByRole('button',{name:'审阅未知执行',exact:true}).waitFor();
 await page.locator('.mission-more-actions summary').click();assert.equal(await page.getByRole('button',{name:'取消任务',exact:true}).count(),0);await page.keyboard.press('Escape');
 held=true;await open();await page.getByRole('status').filter({hasText:'正在读取原生记录'}).waitFor();await until(()=>typeof heldResolve==='function');heldResolve();await page.getByText('原生会话',{exact:true}).waitFor();checked('prominent real Mission action, safe cancellation routing, loading state');
 const submit=()=>page.getByRole('button',{name:'提交正式放弃审批',exact:true});assert.equal(await submit().isDisabled(),true);
 for(const width of [1280,360,320]){await page.setViewportSize({width,height:900});const value=await page.getByRole('dialog').evaluate(el=>{const section=el.querySelector('section');const header=section.querySelector('header');const facts=section.querySelector('dl');const box=x=>{const r=x.getBoundingClientRect();return{left:r.left,right:r.right,width:r.width}};const s=getComputedStyle(section);return{dialog:box(el),section:box(section),header:box(header),facts:box(facts),paddingLeft:parseFloat(s.paddingLeft),paddingRight:parseFloat(s.paddingRight),overflow:document.documentElement.scrollWidth>innerWidth+1};});geometry.push({width,...value});assert.equal(value.overflow,false);assert.ok(Math.abs(value.header.left-value.facts.left)<=1);assert.ok(Math.abs(value.header.right-value.facts.right)<=1);assert.equal(value.paddingLeft,18);assert.equal(value.paddingRight,18);await capture('review-'+width);}
 checked('default/narrow/320 CSS-pixel real DOM geometry and screenshots');await page.setViewportSize({width:1280,height:900});
 for(let index=0;index<14;index++){await page.keyboard.press('Tab');assert.equal(await page.evaluate(()=>document.querySelector('dialog').contains(document.activeElement)),true);}await page.keyboard.press('Escape');await page.getByRole('dialog').waitFor({state:'hidden'});assert.equal(await page.getByRole('button',{name:'审阅未知执行',exact:true}).evaluate(el=>el===document.activeElement),true);checked('native dialog keyboard containment, Escape and trigger focus restoration');
 mode='empty';await open();await page.getByText('尚无原生事件，当前不能提交处置。',{exact:true}).waitFor();assert.equal(await submit().count(),0);await capture('empty-events');await page.getByRole('button',{name:'关闭',exact:true}).click();
 mode='read-error';await open();await page.getByRole('alert').filter({hasText:'合成读取失败'}).waitFor();assert.equal(await submit().count(),0);await capture('read-error');mode='normal';await page.getByRole('button',{name:'重新读取记录',exact:true}).click();await submit().waitFor();checked('empty and read-error states cannot submit, recovery is read-only');
 await consent();assert.equal(await submit().isEnabled(),true);mode='reject';await submit().click();await page.getByRole('alert').filter({hasText:'正式审批已拒绝'}).waitFor();assert.equal(writes,1);assert.equal(mission.status,'waiting');assert.equal(await page.getByRole('checkbox',{checked:true}).count(),0);assert.equal(await page.evaluate(()=>localStorage.length),0);checked('explicit completed rejection clears acknowledgements, retains original Mission and no pending send');
 await consent();mode='lost';await submit().click();await page.getByRole('alert').filter({hasText:'未确认处置结果'}).waitFor();assert.equal(writes,2);assert.equal(await submit().count(),0);assert.equal(await page.evaluate(()=>localStorage.length),1);await capture('lost-ack');
 await page.reload();await page.getByRole('button',{name:'查看放弃收据',exact:true}).waitFor();await page.getByRole('button',{name:'查看放弃收据',exact:true}).click();await page.getByRole('heading',{name:'已放弃后续编排',exact:true}).waitFor();assert.equal(writes,2);assert.equal(await page.evaluate(()=>localStorage.length),0);await capture('reconciled-receipt');checked('lost acknowledgement plus UI reload uses immutable receipt, no write replay');
 await page.getByRole('button',{name:'关闭',exact:true}).click();mission=structuredClone(original);decision=null;mode='normal';await page.reload();await open();await submit().waitFor();
 await consent();await page.getByRole('radio',{name:'人工接管',exact:true}).check();const takeoverSubmit=()=>page.getByRole('button',{name:'提交正式接管审批',exact:true});
 assert.equal(await page.getByRole('checkbox',{checked:true}).count(),0);assert.equal(await takeoverSubmit().isDisabled(),true);checked('switching disposition resets all risk acknowledgements');
 await consent();mode='reject';await takeoverSubmit().click();await page.getByRole('alert').filter({hasText:'正式审批已拒绝'}).waitFor();assert.equal(writes,3);assert.equal(mission.status,'waiting');assert.equal(await page.evaluate(()=>localStorage.length),0);checked('native takeover uses its own completed formal rejection without changing original attempt');
 await consent();mode='mismatch';await takeoverSubmit().evaluate(button=>{button.click();button.click();});await page.getByRole('alert').filter({hasText:'未确认处置结果'}).waitFor();assert.equal(writes,4);assert.equal(await page.evaluate(()=>localStorage.length),1);assert.equal(await takeoverSubmit().count(),0);await capture('takeover-mismatched-response');checked('takeover double activation submits once, mismatched cursor receipt retains pending request');
 mode='normal';await page.reload();await page.getByRole('button',{name:'查看接管收据',exact:true}).waitFor();await page.getByRole('button',{name:'查看接管收据',exact:true}).click();await page.getByRole('heading',{name:'已登记人工接管',exact:true}).waitFor();assert.equal(writes,4);assert.equal(await page.evaluate(()=>localStorage.length),0);assert.equal(mission.status,'waiting');assert.equal(mission.tasks[0].status,'running');assert.equal(mission.effective_wait.can_resume,false);await capture('takeover-reconciled-receipt');checked('reloaded native takeover returns through original Mission entry and exact immutable receipt, no resend');
 await page.getByRole('button',{name:'关闭',exact:true}).click();await page.locator('.mission-more-actions summary').click();assert.equal(await page.getByRole('button',{name:'取消任务',exact:true}).count(),0);await page.keyboard.press('Escape');
 mission=structuredClone(original);mission.tasks[0].spec.execution.executor='acp.deepseek-harness';decision=null;mode='acp-read';const writesBeforeAcp=writes;await page.reload();await open();
 await page.getByText('acp-thread-1',{exact:true}).waitFor();await page.getByText('当前记录不满足精确处置条件；原任务保持。',{exact:true}).waitFor();
 await page.getByRole('dialog').locator('summary').filter({hasText:'原生事件'}).click();await page.getByText('3 · 观察到请求失败',{exact:true}).waitFor();
 assert.equal(await page.getByRole('button',{name:/提交正式.*审批/}).count(),0);assert.equal(writes,writesBeforeAcp);await capture('acp-passive-original-events');
 await page.getByRole('button',{name:'重新读取记录',exact:true}).click();await page.getByText('acp-thread-1',{exact:true}).waitFor();assert.equal(writes,writesBeforeAcp);checked('ACP original journal is readable with provider event labels, without enabling Codex-only dispositions or replay');
 assert.equal(requests.filter(request=>request.command==='control_mission').length,0);assert.deepEqual(errors,[]);
 save('report.json',{status:'passed',semantics:'synthetic transport against production React; no actual approval or executor/old-run mutation',assertions,geometry,reasonFields,requests,pageErrors:errors,writes});console.log(JSON.stringify({status:'passed',assertions:assertions.length,evidence:runtime.directory}));
}catch(error){if(page){save('failure-dom.json',{text:await page.locator('body').innerText(),textboxes:await page.getByRole('textbox').evaluateAll(elements=>elements.map(el=>({value:el.value,labels:[...(el.labels??[])].map(label=>label.textContent)})))});await capture('failure');}save('failure.json',{status:'failed',error:String(error),stack:error.stack,assertions,geometry,reasonFields,requests,pageErrors:errors});throw error;}
finally{if(browser)await browser.close();if(server)await server.close();}
