import assert from 'node:assert/strict';
import { readFileSync, writeFileSync, copyFileSync } from 'node:fs';
import { createHash } from 'node:crypto';
import { resolve } from 'node:path';
import { createServer } from 'vite';
import react from '@vitejs/plugin-react';
import { chromium } from 'playwright';
import { createRuntime, workspace } from './remediation/service-ui-runtime.mjs';

// Production React components with in-memory transport, never installed/native evidence.
const runtime = createRuntime('executor-facts', { shortTemporary: true });
const root = resolve(workspace, 'frontend'), checks = [], geometry = [], errors = [];
const entry = `import React from 'react';import {createRoot} from 'react-dom/client';
import {WorkflowExecutorFacts} from '/src/components/WorkflowExecutorFacts';
import {MissionExecutionOverview} from '/src/pages/MissionExecutionOverview';
import {WorkflowsPage} from '/src/pages/WorkflowsPage';
import {agentApi} from '/src/services/agentApi';import '/styles.css';
const scenario=new URLSearchParams(location.search).get('scenario')||'bound';
const binding={schema_version:'session_executor.v1',instance:{provider_id:'acp.custom',instance_id:'observed-instance',execution_type:'acp',configuration_source:'原运行配置文件',configuration_sha256:'a'.repeat(64),executable:'C:/执行器/'+ 'long-directory-'.repeat(20)+'/adapter.exe',executable_sha256:'b'.repeat(64),executable_hash_scope:'launcher_file_only'},version:{configured:'manual-label',reported_name:'Synthetic ACP',reported_version:'peer-one',source:'acp_initialize'},observed_at:'2026-11-26T00:00:00Z'};
const snapshot={run:{run_id:'workflow-original',status:'succeeded',steps:[{step_id:'STEP',title:'ACP步骤',runtime_provider:'acp.custom',status:'succeeded',attempt:1}]},events:[],interaction:null,projections:[],workflow:null,step_evidence:{STEP:{step_executors:{STEP:{state:'bound',binding:{...binding,instance:{...binding.instance,instance_id:'EVENT-CLAIM'}}}}}},step_executors:{STEP:{state:'bound',binding,protocol_initialized:true}}};
if(scenario==='resolved'){snapshot.step_executors.STEP.protocol_initialized=false;snapshot.step_executors.STEP.binding.version={configured:'manual-label',reported_name:null,reported_version:null,source:null};}
if(scenario==='unbound'||scenario==='workflow-page-unbound')snapshot.step_executors.STEP={state:'unbound'};
if(scenario==='unavailable')snapshot.step_executors.STEP={state:'unavailable'};
if(scenario==='old')delete snapshot.step_executors;
if(scenario==='wrong-provider')snapshot.step_executors.STEP.binding.instance.provider_id='acp.foreign';
if(scenario==='unknown-version')snapshot.step_executors.STEP.binding.version={configured:'manual-label',reported_name:null,reported_version:null,source:null};
if(scenario==='no-steps')snapshot.run.steps=[];
window.factRequests=[];window.factMode='bound';window.factRelease=null;
agentApi.workflowRun=async(id)=>{window.factRequests.push(id);const mode=window.factMode;if(mode==='error')throw Error('Synthetic read failure');if(mode==='held')await new Promise(accept=>{window.factRelease=accept;});const value=structuredClone(snapshot);value.run.run_id=mode==='mismatch'?'foreign-run':id;return value;};
const task={spec:{id:'work',title:'原运行实例任务',objective:'核对历史实例',depends_on:[],read_paths:[],write_paths:[],acceptance_criteria:[],required_checks:[],execution:{role_id:'developer',executor:'acp.custom',runtime_instance_id:'planned-instance',service_id:'',model:''},repair_of:''},status:'completed',attempt_run_id:'implementation-original',verification_run_id:'verification-original',verification_passed:true,checks:[],artifacts:[],evidence_refs:[]};
const mission={schema_version:'mission.v1',mission_id:'mission-executor-fixture',title:'实例事实',objective:'只读实例事实',status:'completed',workspace:{root:'C:/fixture',read_scope:[],write_scope:[]},acceptance_criteria:[],required_acceptance:[],proposed_tasks:[],plan_revision:1,plan_sha256:'fixture-plan',tasks:[task],assignment:null};
if(scenario==='nested-mission'){task.attempt_run_id='workflow_run_mission_'+ 'original-record-'.repeat(8);task.verification_run_id=task.attempt_run_id+'_verify';}
const noop=async()=>{};
const fullPage=scenario.startsWith('workflow-page-');
if(fullPage){Object.assign(snapshot.run,{interaction_id:'',current_step_id:'',runtime_provider:'acp.custom',workspace_ref:'C:/fixture',approvals:[],artifacts:[],error:'',created_at:'2026-11-26T00:00:00Z',updated_at:'2026-11-26T00:00:00Z'});Object.assign(snapshot.run.steps[0],{started_at:'2026-11-26T00:00:00Z',finished_at:'2026-11-26T00:00:01Z',error:''});}
createRoot(document.getElementById('root')).render(fullPage?<div className="shell-body" style={{height:'100vh'}}><aside style={{width:'clamp(64px,14vw,184px)',flexShrink:0}}/><main className="main"><div className="main-content"><WorkflowsPage mode="runs" initialRunId={snapshot.run.run_id} snapshot={{workflows:[],runs:[]}} loading={false} error="" onRefresh={()=>{}} onLoadRun={async()=>snapshot} onVerify={noop} onRevealArtifact={noop} onApprove={noop} onReject={noop} onResume={noop} onCancel={noop} onStart={noop} onPreflight={noop} onSaveCredentialFile={noop} onSaveCredentialSecret={noop} onInstallLocal={noop} onSetEnabled={noop} onRemove={noop} onRemoveDevelopment={noop} onPickDirectory={noop} onOpenExtensions={()=>{}} onScheduleWorkflow={()=>{}} onLoadPresets={async()=>({presets:[]})} onSavePreset={noop} onDeletePreset={noop}/></div></main></div>:<main style={{padding:16}}><section aria-label="工作流实例夹具"><h2>执行器实例记录</h2><WorkflowExecutorFacts snapshot={snapshot}/></section><section aria-label="Mission实例夹具">{scenario==='nested-mission'?<div className="mission-detail" style={{padding:0,border:0,width:'100%'}}><aside className="mission-workspace-aside" style={{position:'relative',width:'100%',maxHeight:'none'}}><div className="mission-secondary-panel"><MissionExecutionOverview mission={mission} events={[]}/></div></aside></div>:<MissionExecutionOverview mission={mission} events={[]}/>}</section></main>);`;
const virtual = resolve(root, '__executor-facts-fixture.tsx').replaceAll('\\', '/');
let browser, server, page, status = 'failed';
const check = name => { checks.push(name); console.log('PASS ' + name); };
try {
  server = await createServer({ root, cacheDir: runtime.cache, configFile: false, plugins: [react(), {
    name: 'executor-facts-fixture', resolveId(id) { if (id === '/__executor-facts-fixture.tsx' || id === virtual) return virtual; },
    load(id) { if (id === virtual) return entry; },
    configureServer(server) { server.middlewares.use(async (req, res, next) => { if (req.url?.split('?')[0] !== '/__executor-facts-fixture') return next();res.setHeader('Content-Type', 'text/html'); res.end(await server.transformIndexHtml('/__executor-facts-fixture', '<!doctype html><html lang="zh"><body><div id="root"></div><script type="module" src="/__executor-facts-fixture.tsx"></script></body></html>')); }); },
  }], server: { host: '127.0.0.1', port: 0 } });
  await server.listen();
  browser = await chromium.launch({ headless: true, ...(process.env.CHROMIUM_EXECUTABLE ? { executablePath: process.env.CHROMIUM_EXECUTABLE } : {}) });
  page = await browser.newPage({ viewport: { width: 1280, height: 900 } });page.on('pageerror', e => errors.push(e.message));
  const url = `http://127.0.0.1:${server.httpServer.address().port}/__executor-facts-fixture`;
  const moduleResponse = await fetch(`${url}.tsx`);assert.match(moduleResponse.headers.get('content-type') || '', /javascript/);assert(!(await moduleResponse.text()).startsWith('<!doctype'));
  const workflow = page.getByLabel('工作流实例夹具'), mission = page.getByLabel('Mission实例夹具');
  const load = async (scenario = 'bound') => { await page.goto(`${url}?scenario=${scenario}`);await workflow.getByRole('heading').waitFor(); };
  const requests = () => page.evaluate(() => window.factRequests);
  await load();await workflow.locator('summary').click();
  assert.equal(await workflow.getByText('observed-instance', { exact: true }).count(), 1);
  assert.equal(await workflow.getByText('EVENT-CLAIM', { exact: true }).count(), 0);
  assert.equal(await workflow.getByText('manual-label', { exact: true }).count(), 1);assert.equal(await workflow.getByText('peer-one', { exact: true }).count(), 1);
  assert.match(await workflow.innerText(), /协议握手已记录.*不据此推断认证/s);
  assert.deepEqual(await requests(), []);check('ledger binding, configured/reported versions and handshake are separate from event evidence');
  for (const width of [1280, 900, 390, 320]) {
    await page.setViewportSize({ width, height: 900 });
    const sample = await workflow.evaluate(el => ({ viewport: innerWidth, bodyOverflow: document.documentElement.scrollWidth > innerWidth + 1, baselines: [...el.querySelectorAll('.workflow-executor-record')].map(node => {const r=node.getBoundingClientRect(),s=getComputedStyle(node),head=node.querySelector(':scope > summary').getBoundingClientRect(),body=node.querySelector(':scope > dl').getBoundingClientRect();return {left:r.left,right:r.right,paddingLeft:parseFloat(s.paddingLeft),paddingRight:parseFloat(s.paddingRight),headerLeft:head.left,headerRight:head.right,bodyLeft:body.left,bodyRight:body.right,leftDelta:body.left-head.left,rightDelta:body.right-head.right};}), nodes: [...el.querySelectorAll('.workflow-executor-record,dl,dd,code')].map(node => { const r = node.getBoundingClientRect(), parent = node.closest('.workflow-executor-record').getBoundingClientRect();return { tag: node.tagName, left: r.left, right: r.right, parentLeft: parent.left, parentRight: parent.right, client: node.clientWidth, scroll: node.scrollWidth }; }) }));
    geometry.push(sample);assert.equal(sample.bodyOverflow, false);for (const n of sample.nodes) { assert(n.left >= n.parentLeft - 1 && n.right <= n.parentRight + 1, JSON.stringify(n));if (n.client) assert(n.scroll <= n.client + 1, JSON.stringify(n)); }
    for(const row of sample.baselines){assert.equal(row.paddingLeft,0);assert.equal(row.paddingRight,0);assert(Math.abs(row.leftDelta)<=1&&Math.abs(row.rightDelta)<=1,JSON.stringify(row));}
    if ([1280, 390].includes(width)) await workflow.screenshot({ path: resolve(runtime.directory, `bound-${width}.png`) });
  }
  await page.setViewportSize({ width: 1280, height: 900 });check('long program paths and hashes remain contained at 320–1280px');
  for (const [scenario, label, text] of [
    ['resolved', '启动配置已解析', '尚未记录协议握手'], ['unbound', '未记录', '不按当前配置补绑'],
    ['unavailable', '待核对', '记录暂不可用'], ['old', '版本未提供', '此版本未提供'], ['wrong-provider', '待核对', '记录暂不可用'],
  ]) {
    await load(scenario);assert.match(await workflow.locator('summary').innerText(), new RegExp(label));await workflow.locator('summary').click();assert.match(await workflow.innerText(), new RegExp(text));
    if (['unbound', 'unavailable', 'old', 'wrong-provider'].includes(scenario)) assert.equal(await workflow.getByText('observed-instance', { exact: true }).count(), 0);
    if(scenario==='resolved'){assert.equal(await workflow.getByText('peer-one',{exact:true}).count(),0);assert.equal(await workflow.getByText('Synthetic ACP',{exact:true}).count(),0);assert.equal(await workflow.getByText('manual-label',{exact:true}).count(),1);assert.equal(await workflow.getByText('未报告',{exact:true}).count(),2);}
    if(['resolved','unbound','unavailable'].includes(scenario))await workflow.screenshot({path:resolve(runtime.directory,`${scenario}.png`)});
  }
  await load('unknown-version');await workflow.locator('summary').click();assert.equal(await workflow.getByText('peer-one', { exact: true }).count(), 0);assert.equal(await workflow.getByText('未报告', { exact: true }).count(), 2);
  await load('no-steps');await workflow.getByText('此运行未记录执行器步骤。', { exact: true }).waitFor();await workflow.screenshot({path:resolve(runtime.directory,'no-steps.png')});check('resolved, missing, unavailable, old, mismatched and unknown-version records retain distinct meanings');

  await load();assert.equal(await mission.getByText('planned-instance', { exact: true }).count(), 1);assert.deepEqual(await requests(), []);
  await mission.getByText('实现运行实例记录', { exact: true }).click();await mission.getByText('ACP步骤 · 协议握手已记录', { exact: true }).waitFor();
  assert.deepEqual(await requests(), ['implementation-original']);await mission.getByText('ACP步骤 · 协议握手已记录', { exact: true }).click();assert.equal(await mission.getByText('observed-instance', { exact: true }).count(), 1);
  await mission.getByText('核验运行实例记录', { exact: true }).click();await page.waitForFunction(() => window.factRequests.length === 2);assert.deepEqual(await requests(), ['implementation-original', 'verification-original']);
  await mission.screenshot({path:resolve(runtime.directory,'mission-original-runs.png')});
  check('Mission reads exact implementation and independent review runs only on expansion');
  await load();await page.evaluate(() => window.factMode = 'error');await mission.getByText('实现运行实例记录', { exact: true }).click();await mission.getByText('原运行实例记录读取失败，请重新读取后核对。', { exact: true }).waitFor();
  await mission.screenshot({path:resolve(runtime.directory,'mission-read-error.png')});
  assert.equal(await mission.getByText('observed-instance', { exact: true }).count(), 0);await page.evaluate(() => window.factMode = 'mismatch');await mission.getByRole('button', { name: '重新读取实例记录', exact: true }).click();
  await mission.getByText('原运行实例记录读取失败，请重新读取后核对。', { exact: true }).waitFor();assert.equal(await mission.getByText('foreign-run', { exact: true }).count(), 0);
  await page.evaluate(() => window.factMode = 'bound');await mission.getByRole('button', { name: '重新读取实例记录', exact: true }).click();await mission.getByText('ACP步骤 · 协议握手已记录', { exact: true }).waitFor();assert.equal((await requests()).length, 3);
  check('read failure and wrong-run response do not become missing history or substitute facts; explicit retry recovers');
  await load();await page.evaluate(() => window.factMode = 'held');await mission.getByText('实现运行实例记录', { exact: true }).click();await mission.getByText('正在读取实例记录', { exact: true }).waitFor();
  assert.equal(await mission.getByRole('button', { name: '重新读取实例记录', exact: true }).isDisabled(), true);await page.waitForFunction(() => !!window.factRelease);
  await mission.getByText('实现运行实例记录', { exact: true }).click();await page.evaluate(() => window.factRelease());assert.equal(await mission.getByText('observed-instance', { exact: true }).count(), 0);
  assert.equal((await requests()).length, 1);check('in-flight read cannot duplicate through retry or render after collapse');
  await load('nested-mission');
  for(const title of ['实现运行实例记录','核验运行实例记录']){
    const record=mission.locator('details.workflow-executor-record').filter({has:page.getByText(title,{exact:true})});
    await record.locator(':scope > summary').click();await record.getByText('ACP步骤 · 协议握手已记录',{exact:true}).waitFor();await record.locator('.workflow-executor-facts > details > summary').click();
  }
  // Real Mission context-pane widths measured during the failed installed R357 audit.
  for(const [width,paneWidth] of [[1280,380],[900,440],[390,284],[320,214]]){
    await page.setViewportSize({width,height:900});await mission.evaluate((el,w)=>{el.style.width=w+'px';},paneWidth);
    const sample=await mission.evaluate(el=>{
      const box=node=>{const r=node.getBoundingClientRect(),s=getComputedStyle(node);return{left:r.left,right:r.right,width:r.width,paddingLeft:parseFloat(s.paddingLeft),paddingRight:parseFloat(s.paddingRight),borderLeft:parseFloat(s.borderLeftWidth),borderRight:parseFloat(s.borderRightWidth),client:node.clientWidth,scroll:node.scrollWidth};};
      const row=el.querySelector('.mission-task-row'),content=row.children[1];
      return{scenario:'nested-mission',viewport:innerWidth,pane:box(el.querySelector('.mission-workspace-aside')),row:box(row),content:box(content),records:[...el.querySelectorAll('.workflow-executor-facts > details')].map(record=>({record:box(record),header:box(record.querySelector(':scope > summary')),body:box(record.querySelector(':scope > dl')),values:[...record.querySelectorAll('dd')].map(box)}))};
    });geometry.push(sample);
    const contentLeft=sample.row.left+sample.row.borderLeft+sample.row.paddingLeft,contentRight=sample.row.right-sample.row.borderRight-sample.row.paddingRight;
    assert(Math.abs(sample.content.left-contentLeft)<=1&&Math.abs(sample.content.right-contentRight)<=1,JSON.stringify(sample));
    for(const r of sample.records){
      assert(r.record.scroll<=r.record.client+1&&r.record.left>=sample.pane.left-1&&r.record.right<=sample.pane.right+1,JSON.stringify(r));
      assert(Math.abs(r.header.left-r.body.left)<=1&&Math.abs(r.header.right-r.body.right)<=1,JSON.stringify(r));
      for(const value of r.values)assert(value.width>=Math.min(160,r.record.width)-1&&value.scroll<=value.client+1,JSON.stringify({width,paneWidth,...r}));
    }
    await mission.screenshot({path:resolve(runtime.directory,`mission-nested-${width}.png`)});
  }
  check('actual-width nested Mission panes retain full-width task facts and readable original-run values at 320–1280px');
  // Mount the complete production page: a standalone section misses the narrow
  // flex layout in which the original ledger disappeared in installed R362.
  for(const scenario of ['workflow-page-unbound','workflow-page-bound']){
    await page.goto(`${url}?scenario=${scenario}`);
    const record=page.locator('.workflow-detail-panel .workflow-executor-record');
    await record.waitFor({state:'attached'});
    for(const width of [1280,900,390,320]){
      await page.setViewportSize({width,height:900});
      for(const expanded of [false,true,false,true]){
        if(await record.evaluate(el=>el.open)!==expanded)await record.locator(':scope > summary').click();
        await page.evaluate(()=>new Promise(r=>requestAnimationFrame(()=>requestAnimationFrame(r))));
        const sample=await record.evaluate(el=>{const box=n=>{const r=n.getBoundingClientRect();return{width:r.width,height:r.height,left:r.left,right:r.right,client:n.clientWidth,scroll:n.scrollWidth};};return{scenario:'workflow-page',viewport:innerWidth,open:el.open,record:box(el),header:box(el.querySelector(':scope > summary')),body:box(el.querySelector(':scope > dl')),values:[...el.querySelectorAll('dd')].map(box),parent:box(el.closest('.workflow-section')),layout:getComputedStyle(el.closest('.workflow-layout')).display};});
        sample.binding=scenario;geometry.push(sample);
        assert(sample.record.width>0&&sample.record.height>0&&sample.header.width>0&&sample.header.height>0,JSON.stringify(sample));
        assert(sample.record.scroll<=sample.record.client+1,JSON.stringify(sample));
        if(expanded){assert(sample.body.height>0,JSON.stringify(sample));for(const v of sample.values)assert(v.width>=Math.min(140,sample.record.width-108)-1&&v.height>0&&v.scroll<=v.client+1,JSON.stringify(sample));}
      }
      await record.scrollIntoViewIfNeeded();await page.screenshot({path:resolve(runtime.directory,`${scenario}-${width}.png`)});
    }
  }
  check('complete production Workflow page keeps collapsed summaries and expanded ledger values visible at 320–1280px');
  assert.deepEqual(errors, []);status = 'passed';
} finally {
  const result = { status, at: new Date().toISOString(), fixture: 'production React with in-memory transport', installed: false, model_calls: 0, checks, geometry, pageErrors: errors, requests: page ? await page.evaluate(() => window.factRequests).catch(() => []) : [], sourceHashes: Object.fromEntries(['src/components/WorkflowExecutorFacts.tsx', 'src/pages/MissionExecutionOverview.tsx', 'src/pages/WorkflowsPage.tsx', 'src/services/agentApi.ts', 'styles.css', 'scripts/check-workflow-executor-facts.browser.mjs'].map(p => [p, createHash('sha256').update(readFileSync(resolve(root, p))).digest('hex')])) };
  writeFileSync(resolve(runtime.directory, 'result.json'), JSON.stringify(result, null, 2) + '\n');
  if (process.env.WORKFLOW_EXECUTOR_FACTS_RESULT) copyFileSync(resolve(runtime.directory, 'result.json'), process.env.WORKFLOW_EXECUTOR_FACTS_RESULT);
  console.log('WORKFLOW_EXECUTOR_FACTS_RESULT=' + resolve(runtime.directory, 'result.json'));
  await browser?.close();await server?.close();
}
