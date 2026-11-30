import assert from 'node:assert/strict';
import fs from 'node:fs';
import { dirname, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';
import { createRequire } from 'node:module';
import { pathToFileURL } from 'node:url';
const frontend = resolve(dirname(fileURLToPath(import.meta.url)), '..');
const require = createRequire(frontend + '/package.json');
const { createServer } = await import(pathToFileURL(require.resolve('vite')).href);
const react = (await import(pathToFileURL(require.resolve('@vitejs/plugin-react')).href)).default;
const { chromium } = require('playwright');
const evidence = process.env.WORKFLOW_NAV_EVIDENCE;
assert.ok(evidence, 'Set WORKFLOW_NAV_EVIDENCE to an external evidence directory');
fs.mkdirSync(evidence,{recursive:true});
const fixed = true;
const fixture = `
import React, {useState} from 'react';
import {createRoot} from 'react-dom/client';
import {WorkflowsPage} from '/src/pages/WorkflowsPage';
import '/styles.css';
const stamp = '2026-11-24T00:00:00Z';
const makeRun = (id,status='succeeded') => ({run_id:id,interaction_id:'',status,current_step_id:'',runtime_provider:'codex',workspace_ref:id,steps:[],approvals:[],artifacts:[],error:'',created_at:stamp,updated_at:stamp});
const pending=[];
const pendingVerify=[];
const pendingAction=[];
window.fixture = {calls:[],verificationCalls:[],actionCalls:[],resolveVerify(index,fail=false){const p=pendingVerify[index];if(fail)p.reject(new Error('controlled verification failure'));else p.resolve({candidate_id:p.id+'-candidate',commit_sha:'a'.repeat(40),signature_key_id:'',artifacts:[]});},resolveAction(index,fail=false){const p=pendingAction[index];if(fail)p.reject(new Error('controlled action failure'));else p.resolve();},resolve(index,id,status) { const entry=pending[index]; entry.resolve({run:makeRun(id || entry.id,status || 'succeeded'),interaction:null,events:[],projections:[],workflow:null}); },reject(index){pending[index].reject(new Error('controlled read failure'));}};
const onLoadRun = id => {window.fixture.calls.push(id); return new Promise((resolve,reject)=>pending.push({id,resolve,reject}));};
const onVerify = id => {window.fixture.verificationCalls.push(id);return new Promise((resolve,reject)=>pendingVerify.push({id,resolve,reject}));};
const onCancel = id => {window.fixture.actionCalls.push(id);return new Promise((resolve,reject)=>pendingAction.push({id,resolve,reject}));};
const noop = async()=>{};
const scenario = new URLSearchParams(location.search).get('scenario');
function Fixture() {
 const [target,setTarget] = useState(scenario==='explicit'?'requested-run-absent-from-list':'');
 const [listedStatus,setListedStatus] = useState(scenario==='poll'?'waiting':scenario==='terminal'?'running':'succeeded');
 window.fixture.target = setTarget;
 window.fixture.setListedStatus = setListedStatus;
 const ids = scenario==='empty'?[]:['run-a','run-b'];
 return <WorkflowsPage mode='runs' initialRunId={target} snapshot={{workflows:[],runs:ids.map(id=>({run:makeRun(id,listedStatus),workflow_id:'test-workflow',workflow_name:id==='run-a'?'列表 A':'列表 B',waiting_kind:'external_wait',business_stage:'',current_step_title:'',project_root:'',workspace_root:'',app_id:'',projection_count:0,projection_status:''}))}} loading={false} error='' onRefresh={()=>{}} onLoadRun={onLoadRun} onVerify={onVerify} onRevealArtifact={noop} onApprove={noop} onReject={noop} onResume={noop} onCancel={onCancel} onStart={noop} onPreflight={noop} onSaveCredentialFile={noop} onSaveCredentialSecret={noop} onInstallLocal={noop} onSetEnabled={noop} onRemove={noop} onRemoveDevelopment={noop} onPickDirectory={noop} onOpenExtensions={()=>{}} onScheduleWorkflow={()=>{}} onLoadPresets={async()=>({presets:[]})} onSavePreset={noop} onDeletePreset={noop}/>;
}
createRoot(document.getElementById('root')).render(<Fixture/>);
`;
const virtual = (frontend+'/__workflow-navigation-fixture.tsx').replaceAll('\\','/');
let server,browser;
const checks=[],errors=[];
try {
 server=await createServer({root:frontend,configFile:false,cacheDir:resolve(evidence,'vite-cache'),plugins:[react(),{name:'workflow-navigation-fixture',resolveId(id){if(id==='/__workflow-navigation-fixture.tsx'||id===virtual)return virtual;},load(id){if(id===virtual)return fixture;},configureServer(s){s.middlewares.use('/__workflow-navigation',async(req,res)=>{res.setHeader('Content-Type','text/html');res.end(await s.transformIndexHtml('/__workflow-navigation','<!doctype html><html lang="zh"><body><div id="root"></div><script type="module" src="/__workflow-navigation-fixture.tsx"></script></body></html>'));});}}],server:{host:'127.0.0.1',port:0}});
 await server.listen(); browser=await chromium.launch({headless:true,channel:'msedge'});
 const page=await browser.newPage({viewport:{width:1440,height:1000},reducedMotion:'reduce'});page.setDefaultTimeout(5000);page.on('pageerror',e=>errors.push(String(e)));
 const url='http://127.0.0.1:'+server.httpServer.address().port+'/__workflow-navigation/';
 const flush=()=>page.evaluate(()=>new Promise(resolve=>requestAnimationFrame(()=>requestAnimationFrame(resolve))));
 const calls=()=>page.evaluate(()=>window.fixture.calls);
 const settle=async(index,id,status)=>{await page.evaluate(({index,id,status})=>window.fixture.resolve(index,id,status),{index,id,status});await flush();};
 const shown=()=>page.locator('.workflow-run-hero > div:first-child > span').textContent().catch(()=>null);
 const inspect=async()=>({calls:await calls(),selected:await page.locator('.workflow-run-list button.active strong').allTextContents(),shown:await shown(),loading:await page.getByText('正在读取运行详情',{exact:true}).count(),error:await page.locator('.workflow-detail-panel .blocker,.workflow-inline-error').allTextContents()});
 const record=async(name,condition)=>{const detail=await inspect();checks.push({name,passed:condition,detail});fs.writeFileSync(resolve(evidence,'checks.json'),JSON.stringify(checks,null,2));await page.screenshot({path:resolve(evidence,name+'.png')});};
 const open=async(scenario='')=>{await page.goto(url+'?scenario='+scenario);await page.waitForFunction(()=>Boolean(window.fixture));if(scenario!=='explicit')await page.getByRole('tab',{name:/运行记录/}).click();await flush();};
 const select=async(id)=>{await page.locator('.workflow-run-list button').filter({hasText:id==='run-a'?'列表 A':'列表 B'}).click();await flush();};
 const startA=async()=>{await open();assert.deepEqual(await calls(),['run-a']);await settle(0);assert.equal(await shown(),'run-a');};
 await open('explicit'); const initial=await calls(); for(let i=0;i<initial.length;i++)await settle(i);
 await record('explicit-target-priority',initial.length===1&&initial[0]==='requested-run-absent-from-list'&&(await shown())==='requested-run-absent-from-list');
 await startA();await select('run-b');await select('run-a');await settle(2);await settle(1);
 await record('late-success-after-selection',(await shown())==='run-a');
 await startA();await select('run-b');await select('run-a');await settle(2);await page.evaluate(()=>window.fixture.reject(1));await flush();
 await record('late-error-after-selection',(await shown())==='run-a'&&(await page.locator('.workflow-detail-panel .blocker,.workflow-inline-error').count())===0);
 await startA();await select('run-b');await select('run-a');await settle(1);
 await record('stale-completion-keeps-current-loading',(await page.getByText('正在读取运行详情',{exact:true}).count())===1);await settle(2);
 await open('poll');await settle(0,undefined,'waiting');await page.waitForFunction(()=>window.fixture.calls.length>=2,{},{timeout:7000});await select('run-b');await settle(2);await settle(1);
 await record('late-poll-after-selection',(await shown())==='run-b');

 // Selection changes also invalidate asynchronous results for the same run.
 await startA();await select('run-a');await select('run-a');await settle(2,undefined,'succeeded');await settle(1,undefined,'failed');
 await record('same-run-latest-request-wins',(await shown())==='run-a'&&await page.getByRole('button',{name:'验证结果',exact:true}).isVisible());
 await open('empty');
 await record('empty-list-no-request',(await calls()).length===0&&await page.getByText('选择运行任务',{exact:true}).isVisible());
 await open('explicit');await page.evaluate(()=>window.fixture.reject(0));await flush();
 await record('target-error-no-default-fallback',JSON.stringify(await calls())===JSON.stringify(['requested-run-absent-from-list'])&&await page.getByText('运行详情读取失败',{exact:true}).first().isVisible());
 await startA();await page.evaluate(()=>window.fixture.target('requested-run-absent-from-list'));await flush();await settle(1);
 await record('new-target-prop-wins',(await shown())==='requested-run-absent-from-list');
 for(const fail of [false,true]) {
  await startA();await page.getByRole('button',{name:'验证结果',exact:true}).click();await select('run-b');await settle(1);await page.evaluate(f=>window.fixture.resolveVerify(0,f),fail);await flush();
  await record('late-verification-'+(fail?'error':'success'),(await shown())==='run-b'&&await page.locator('.workflow-verification,.workflow-inline-error').count()===0);
 }
 await startA();await page.getByRole('button',{name:'验证结果',exact:true}).click();await page.evaluate(()=>window.fixture.resolveVerify(0));await flush();
 await record('current-verification-still-shown',await page.locator('.workflow-verification').isVisible());
 for(const fail of [false,true]) {
  await open('poll');await settle(0,undefined,'waiting');await page.getByRole('button',{name:'取消运行',exact:true}).click();await select('run-b');await settle(1);await page.evaluate(f=>window.fixture.resolveAction(0,f),fail);await flush();
  await record('late-action-'+(fail?'error':'success'),(await shown())==='run-b'&&JSON.stringify(await calls())===JSON.stringify(['run-a','run-b'])&&await page.locator('.workflow-inline-error').count()===0);
 }
 await open('poll');await settle(0,undefined,'waiting');await page.getByRole('button',{name:'取消运行',exact:true}).click();await page.evaluate(()=>window.fixture.resolveAction(0));await flush();await settle(1,undefined,'canceled');
 await record('current-action-still-reloads',JSON.stringify(await calls())===JSON.stringify(['run-a','run-a'])&&(await shown())==='run-a'&&await page.getByText('运行已取消',{exact:true}).isVisible());
 await open('poll');await settle(0,undefined,'waiting');await page.waitForFunction(()=>window.fixture.calls.length===2,{},{timeout:7000});await select('run-a');await settle(2,undefined,'succeeded');await settle(1,undefined,'waiting');
 await record('late-poll-same-run',(await shown())==='run-a'&&await page.getByRole('button',{name:'验证结果',exact:true}).isVisible());
 await open('poll');await settle(0,undefined,'waiting');await page.waitForFunction(()=>window.fixture.calls.length===2,{},{timeout:7000});await page.evaluate(()=>window.fixture.reject(1));await flush();
 await record('current-poll-failure-keeps-snapshot',(await shown())==='run-a'&&await page.locator('.workflow-inline-error,.blocker').count()===0);
 await open('terminal');await settle(0,undefined,'running');
 assert.equal(await page.getByRole('button',{name:'取消运行',exact:true}).isVisible(),true);
 await page.evaluate(()=>window.fixture.setListedStatus('succeeded'));
 const refreshed = await page.waitForFunction(()=>window.fixture.calls.length===2,{},{timeout:2000}).then(()=>true,()=>false);
 if(refreshed) await settle(1,undefined,'succeeded');
 await record('terminal-list-refreshes-same-detail',refreshed&&(await shown())==='run-a'&&
  await page.locator('.workflow-run-hero').getByText('已完成',{exact:true}).isVisible()&&
  await page.getByRole('button',{name:'取消运行',exact:true}).count()===0);
 await startA();await select('run-b');await page.evaluate(()=>window.fixture.reject(1));await flush();
 await record('current-open-error-is-visible',await page.getByText('运行详情读取失败',{exact:true}).first().isVisible()&&await page.locator('.workflow-run-head').count()===0);

 assert.deepEqual(errors,[]);
 const result={at:new Date().toISOString(),expect_fixed:fixed,checks,errors,requirements_passed:checks.filter(x=>x.passed).length,requirements_failed:checks.filter(x=>!x.passed).length};
 fs.writeFileSync(resolve(evidence,'result.json'),JSON.stringify(result,null,2)+'\n');
 if(fixed)assert.equal(result.requirements_failed,0,JSON.stringify(checks.filter(x=>!x.passed))); else assert.equal(result.requirements_failed,5,'Expected all five original race failures');
 console.log(JSON.stringify({requirements_passed:result.requirements_passed,requirements_failed:result.requirements_failed,expected_original_failures:!fixed}));
} finally {if(browser)await browser.close();if(server)await server.close();}
