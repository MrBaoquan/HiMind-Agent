// Source-component browser regression, not installed or executor evidence.
import assert from 'node:assert/strict';
import fs from 'node:fs';
import {resolve,dirname} from 'node:path';
import {fileURLToPath} from 'node:url';
import {createServer} from 'vite';
import react from '@vitejs/plugin-react';
import {chromium} from 'playwright';
const root=resolve(dirname(fileURLToPath(import.meta.url)),'..');
const evidence=process.env.MISSION_REVIEW_EVIDENCE;
assert.ok(evidence,'Set MISSION_REVIEW_EVIDENCE to a fresh external evidence directory.');
fs.mkdirSync(evidence,{recursive:true});
const recorded=process.env.MISSION_REVIEW_RECORDED_SNAPSHOT?JSON.parse(fs.readFileSync(process.env.MISSION_REVIEW_RECORDED_SNAPSHOT,'utf8').replace(/^\uFEFF/,'' )).result:null;
const fixture=`
import React from 'react';import {createRoot} from 'react-dom/client';
import {CollaborationTaskDetail} from '/src/pages/MissionTeamPanel';
import {agentApi} from '/src/services/agentApi';import '/styles.css';
const recorded=${JSON.stringify(recorded)};
const stamp=new Date().toISOString();
const task={id:'implement',title:'限定范围改善构建反馈',objective:'核对实际构建与激活反馈',read_paths:['frontend/src/pages/ExtensionDevelopmentPage.tsx'],write_paths:['frontend/src/pages/ExtensionDevelopmentPage.tsx'],depends_on:[],acceptance_criteria:['激活阶段呈现真实状态'],required_checks:['git diff --check HEAD'],execution:{role_id:'implementer',executor:'personal.codex',service_id:'',model:'cli:codex:fixture'},repair_of:''};
const role={role_id:'implementer',label:'软件实现',executor:'personal.codex',service_id:'',model:'cli:codex:fixture'};
let mission=recorded?.mission||{schema_version:'mission.v1',mission_id:'mission_review_fixture',title:'计划审阅',objective:'验证真实路径与计划身份呈现',status:'awaiting_confirmation',workspace:{root:'E:/host/candidate',permission_mode:'workspace_write',adjustment_mode:'confirm_changes',read_scope:[],write_scope:[]},acceptance_criteria:[],plan_revision:1,plan_sha256:'a'.repeat(64),plan_summary:'仅在确认后执行',required_acceptance:[],proposed_tasks:[task,{...task,id:'review',title:'独立只读审阅',read_paths:['frontend/src/pages/ExtensionDevelopmentPage.tsx'],write_paths:[],depends_on:['implement'],execution:{...task.execution,role_id:'reviewer'}}],budget:null,usage:null,handoff:{source_client:'scheduler',source_reference:'schedule:manual:review'},assignment:{roles:[role,{...role,role_id:'reviewer',label:'独立质量复核'}],task_roles:[]},confirmation:null,tasks:[],created_at:stamp,updated_at:stamp};
let events=recorded?.events||[{event_id:'prepared',event_type:'mission_workspace_prepared',mission_id:mission.mission_id,sequence:1,task_id:'',summary:'已准备独立候选',occurred_at:stamp,payload:{workspace_receipt_sha256:'c'.repeat(64),workspace_receipt:{schema_version:'mission_prepared_workspace.v1',mission_id:mission.mission_id,expected_plan_revision:0,target:{mission_id:mission.mission_id,occurrence_id:'schedule:manual:review',project_id:'project-review',workspace_id:'workspace-review',workspace:{root:'C:/source'}},candidate:{occurrence_id:'schedule:manual:review',source_root:'C:/source',candidate_root:mission.workspace.root,source_head:'d'.repeat(40),baseline_head:'e'.repeat(40)}}}}];
const scenario=new URLSearchParams(location.search).get('scenario');
if(scenario==='no-receipt')events=[];
if(scenario==='mismatched-receipt')events=events.map(e=>e.event_type==='mission_workspace_prepared'?{...e,payload:{...e.payload,workspace_receipt:{...e.payload.workspace_receipt,candidate:{...e.payload.workspace_receipt.candidate,candidate_root:'E:/different'}}}}:e);
if(scenario==='editable')mission={...mission,handoff:{...mission.handoff,source_client:'codex'}};
if(scenario==='scheduler-candidate')mission={...mission,handoff:{...mission.handoff,source_client:'scheduler-candidate'}};
if(scenario?.startsWith('scheduled-')){events=[];mission={...mission,handoff:{...mission.handoff,source_client:'scheduler-candidate'}};}
if(scenario==='confirmed')mission={...mission,status:'active',confirmation:{plan_sha256:mission.plan_sha256,selected_task_ids:[],approved_paths:[],approved_absolute_read_paths:[],approved_absolute_write_paths:[],confirmed_by:'fixture user',confirmed_at:stamp}};
if(scenario?.startsWith('confirm-')){
 const writes=scenario==='confirm-module'?['src']:scenario==='confirm-workspace'?['.']:scenario==='confirm-readonly'?[]:['src/count-lines.mjs','bin/count-lines.mjs'];
 mission={...mission,workspace:{...mission.workspace,permission_mode:'full_access',write_scope:['.']},proposed_tasks:[{...task,write_paths:writes},{...task,id:'unselected',title:'未选择的文档任务',write_paths:['docs']}],handoff:{...mission.handoff,source_client:'codex'}};
}
window.fixtureActions=[];window.fixturePlan=mission.plan_sha256;window.fixtureMission=mission;window.fixtureEvents=events;
agentApi.missionSnapshot=async(_id,after)=>({mission:{...mission},events:after?[]:events,cursor:5,requires_snapshot:false});
agentApi.missionScheduledDelivery=async(_id,includePreparation=false)=>{
 if(!includePreparation)return null;
 window.fixtureActions.push({kind:'preparation-read',id:_id});
 if(scenario==='scheduled-error')throw new Error('候选准备记录读取失败（夹具）');
 return {mission_id:scenario==='scheduled-cross-mission'?'other':mission.mission_id,occurrence_id:mission.handoff.source_reference,result_state:'publication_pending',workspace_preparation:{schema_version:'scheduled_workspace_preparation_review.v1',provenance:'validated_host_snapshot',mission_id:mission.mission_id,occurrence_id:mission.handoff.source_reference,project_id:'project-review',workspace_id:'workspace-review',source_root:'C:/source',candidate_root:scenario==='scheduled-mismatch'?'E:/different':mission.workspace.root,source_head:'d'.repeat(40),baseline_head:'e'.repeat(40),source_manifest_sha256:'a'.repeat(64),receipt_sha256:'c'.repeat(64)}};
};
agentApi.setMissionPermissionMode=async(id,sha,mode)=>{window.fixtureActions.push({kind:'permission',id,sha,mode});mission={...mission,workspace:{...mission.workspace,permission_mode:mode}};return mission};
for(const name of ['confirmMissionPlan','dispatchNextMissionTask','controlMission','generateMissionPlan'])agentApi[name]=async()=>{window.fixtureActions.push({kind:'forbidden:'+name});throw new Error('Forbidden in plan UI fixture');};
if(scenario?.startsWith('confirm-'))agentApi.confirmMissionPlan=async(...args)=>{
 window.fixtureActions.push({kind:'confirm-scope',args});
 if(scenario==='confirm-error')throw new Error('确认范围校验失败（夹具）');
 mission={...mission,status:'active',confirmation:{plan_sha256:args[1],selected_task_ids:args[2],approved_paths:args[3],approved_absolute_read_paths:args[4],approved_absolute_write_paths:args[5],confirmed_by:args[6],confirmed_at:stamp}};return mission;
};
Object.defineProperty(navigator,'clipboard',{configurable:true,value:{writeText:async value=>{if(window.copyFailure)throw new Error('clipboard denied');window.copiedPlan=value}}});
createRoot(document.getElementById('root')).render(<div style={{height:'100%',display:'flex'}}><aside aria-hidden="true" style={{width:64,flex:'0 0 64px'}}/><div className="main"><main className="main-content"><div className="task-center-page is-mission-workspace"><CollaborationTaskDetail missionId={mission.mission_id} onBack={()=>{}} onRefresh={async()=>{}}/></div></main></div></div>);
`;
const virtual=resolve(root,'__mission-review-fixture.tsx').replaceAll('\\','/');
let server,browser;const records=[],errors=[];
try{
 server=await createServer({root,configFile:false,cacheDir:resolve(evidence,'vite-cache'),plugins:[react(),{name:'mission-review-fixture',resolveId(id){if(id==='/__mission-review-fixture.tsx'||id===virtual)return virtual;},load(id){if(id===virtual)return fixture;},configureServer(server){server.middlewares.use('/__mission-review',async(req,res,next)=>{if(req.url&&!['/',''].includes(req.url.split('?')[0]))return next();const html=await server.transformIndexHtml('/__mission-review','<!doctype html><html lang="zh"><body><div id="root"></div><script type="module" src="/__mission-review-fixture.tsx"></script></body></html>');res.setHeader('Content-Type','text/html');res.end(html);});}}],server:{host:'127.0.0.1',port:0}});
 await server.listen();browser=await chromium.launch({headless:true,...(process.env.CHROMIUM_EXECUTABLE?{executablePath:process.env.CHROMIUM_EXECUTABLE}:{channel:'msedge'})});
 const context=await browser.newContext({viewport:{width:1440,height:1000},reducedMotion:'reduce'});const page=await context.newPage();page.on('pageerror',e=>errors.push(e.message));
 const url='http://127.0.0.1:'+server.httpServer.address().port+'/__mission-review/';
 async function open(scenario=''){await page.goto(url+'?scenario='+scenario);await page.getByRole('button',{name:'任务详情',exact:true}).click();await page.getByRole('tab',{name:'计划与授权',exact:true}).click();await page.getByRole('tabpanel',{name:'执行计划'}).waitFor();}
 const panel=page.getByRole('tabpanel',{name:'执行计划'});
 for(const width of [1440,1024,768,360,320]){
  await page.setViewportSize({width,height:1000});await open();
  assert.equal(await panel.getByLabel('完整计划 SHA-256',{exact:true}).textContent(),await page.evaluate(()=>window.fixturePlan));
  assert.equal(await panel.getByLabel('任务访问模式',{exact:true}).count(),0);
  await panel.getByRole('region',{name:'计划工作区身份'}).waitFor();
  await panel.getByRole('region',{name:'计划工作区身份'}).scrollIntoViewIfNeeded();
  await page.screenshot({path:resolve(evidence,'workspace-'+width+'.png'),fullPage:true});
  const reviewed=await panel.getByLabel('任务路径范围',{exact:true}).allTextContents();
  assert.ok(reviewed.some(t=>t.includes('无（只读任务）')),'Reviewer must explicitly show no writes');
  const scopes=await page.evaluate(()=>window.fixtureMission.proposed_tasks.map(t=>({read:t.read_paths,write:t.write_paths})));
  scopes.forEach((s,i)=>s.read.forEach(p=>assert.ok(reviewed[i].includes(p),'Every declared read path must remain visible')));
  const geometry=await panel.evaluate(el=>{const rect=x=>{const r=x.getBoundingClientRect();return {left:r.left,right:r.right,width:r.width,client:x.clientWidth,scroll:x.scrollWidth}};return {panel:rect(el),nodes:[...el.querySelectorAll('.mission-detail-panel,.mission-confirmation,.mission-task-row,.mission-task-scope,.mission-execution-editor,code,.btn,select')].map(x=>({tag:x.tagName,class:x.className,text:x.textContent?.slice(0,120),...rect(x)}))};});
  for(const node of geometry.nodes){assert.ok(node.scroll<=node.client+1,JSON.stringify({width,overflow:node}));assert.ok(node.left>=geometry.panel.left-1&&node.right<=geometry.panel.right+1,JSON.stringify({width,outside:node,panel:geometry.panel}));}
  const confirm=panel.getByRole('button',{name:'确认计划并允许派发',exact:true});await confirm.scrollIntoViewIfNeeded();
  assert.ok(await confirm.isVisible());await confirm.focus();assert.ok(await confirm.evaluate(x=>x===document.activeElement));
  const copy=panel.getByRole('button',{name:'复制完整计划 SHA-256',exact:true});await copy.click();await panel.getByRole('status').filter({hasText:'完整摘要已复制'}).waitFor();assert.equal(await page.evaluate(()=>window.copiedPlan),await page.evaluate(()=>window.fixturePlan));
  await page.screenshot({path:resolve(evidence,'review-'+width+'.png'),fullPage:true});
  await panel.locator('.mission-task-row').last().scrollIntoViewIfNeeded();
  await page.screenshot({path:resolve(evidence,'readonly-reviewer-'+width+'.png'),fullPage:true});
  records.push({width,checks:['full hash','locked scheduler permission','relative read and read-only paths','nested DOM containment','confirmation keyboard reachability','copy success'],geometry});
 }
 // State/confirmation cases use the desktop fixture independently of the
 // preceding five viewport layout checks; do not inherit its final 320px size.
 await page.setViewportSize({width:1440,height:1000});
 await open();await page.evaluate(()=>window.copyFailure=true);await panel.getByRole('button',{name:'复制完整计划 SHA-256'}).click();await panel.getByRole('status').filter({hasText:'复制失败'}).waitFor();records.push({scenario:'copy failure',passed:true});
 for(const scenario of ['no-receipt','mismatched-receipt']){await open(scenario);assert.ok(await panel.getByText('未取得匹配当前目录的独立候选准备收据',{exact:false}).isVisible());assert.equal(await panel.getByText('源目录',{exact:true}).count(),0);records.push({scenario,passed:true});}
 for(const scenario of ['scheduled-valid','scheduled-mismatch','scheduled-cross-mission','scheduled-error']){
  await open(scenario);const workspace=panel.getByRole('region',{name:'计划工作区身份'});
  if(scenario==='scheduled-valid'){await workspace.getByText('源目录',{exact:true}).waitFor();await workspace.getByText('准备收据与基线',{exact:true}).click();assert.ok(await workspace.getByText('c'.repeat(64),{exact:true}).isVisible());}
  else {await workspace.getByText(scenario==='scheduled-mismatch'?'未取得匹配当前目录的独立候选准备收据':scenario==='scheduled-cross-mission'?'准备记录与当前任务不匹配':'候选准备记录读取失败',{exact:false}).waitFor();assert.equal(await workspace.getByText('源目录',{exact:true}).count(),0);}
  assert.equal((await page.evaluate(()=>window.fixtureActions)).filter(x=>x.kind==='preparation-read').length,1);
  await workspace.scrollIntoViewIfNeeded();await page.screenshot({path:resolve(evidence,scenario+'.png'),fullPage:true});records.push({scenario,passed:true,execution_actions:0});
 }
 for(const scenario of ['editable','scheduler-candidate']){await open(scenario);const select=panel.locator('select').filter({has:page.locator('option[value="full_access"]')});await select.selectOption('full_access');await page.waitForFunction(()=>window.fixtureActions.some(x=>x.kind==='permission'));assert.equal((await page.evaluate(()=>window.fixtureActions)).filter(x=>x.kind==='permission').length,1);records.push({scenario,passed:true});}
 await open('confirmed');assert.equal(await panel.getByLabel('完整计划 SHA-256',{exact:true}).textContent(),await page.evaluate(()=>window.fixturePlan));records.push({scenario:'confirmed full hash',passed:true});
 for(const [scenario,expected] of [['confirm-two-files',['src/count-lines.mjs','bin/count-lines.mjs']],['confirm-module',['src']],['confirm-workspace',['.']],['confirm-readonly',[]],['confirm-error',['src/count-lines.mjs','bin/count-lines.mjs']]]){
  await open(scenario);
  await panel.getByRole('checkbox',{name:'选择任务 未选择的文档任务',exact:true}).uncheck();
  await panel.getByRole('button',{name:'确认计划并允许派发',exact:true}).click();
  await page.waitForFunction(()=>window.fixtureActions.some(x=>x.kind==='confirm-scope'));
  const actions=await page.evaluate(()=>window.fixtureActions.filter(x=>x.kind==='confirm-scope'));
  assert.equal(actions.length,1);assert.deepEqual(actions[0].args[2],['implement']);assert.deepEqual(actions[0].args[3],expected);
  assert.deepEqual(actions[0].args[4],[]);assert.deepEqual(actions[0].args[5],[]);
  if(scenario==='confirm-error')await page.getByText('确认范围校验失败（夹具）',{exact:false}).waitFor();
  else {
   // Confirmation enters the active state and opens the coordination panel.
   // Reopen the actual plan entry before asserting its persisted receipt.
   await page.getByRole('button',{name:'任务详情',exact:true}).click();
   await page.getByRole('tab',{name:'计划与授权',exact:true}).click();
   await panel.getByText('已确认',{exact:true}).waitFor();
  }
  records.push({scenario,passed:true,submitted_paths:actions[0].args[3],permission:'full_access',transport:'in-memory fixture only'});
 }
 assert.deepEqual(errors,[]);assert.equal((await page.evaluate(()=>window.fixtureActions)).filter(x=>x.kind.startsWith('forbidden')).length,0);
 fs.writeFileSync(resolve(evidence,'result.json'),JSON.stringify({status:'passed',layer:'source-component browser on external mirror',production_e2e:false,installed_e2e:false,browser:browser.version(),records,errors},null,2));
 console.log(JSON.stringify({status:'passed',widths:5,additional_scenarios:15,functional_viewport:{width:1440,height:1000},evidence}));
}catch(error){fs.writeFileSync(resolve(evidence,'result.json'),JSON.stringify({status:'failed',records,errors,error:String(error),stack:error.stack},null,2));throw error;}
finally{await browser?.close();await server?.close();}
