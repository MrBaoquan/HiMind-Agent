import assert from 'node:assert/strict';
import {mkdirSync,writeFileSync} from 'node:fs';
import {dirname,resolve} from 'node:path';
import {fileURLToPath} from 'node:url';
import {createServer} from 'vite';
import react from '@vitejs/plugin-react';
import {chromium} from 'playwright';
import {createRuntime} from './remediation/service-ui-runtime.mjs';
const root=resolve(dirname(fileURLToPath(import.meta.url)),'..');
const runtime=createRuntime('browser');
const evidence=process.env.COLLABORATION_WORKBENCH_EVIDENCE || resolve(root,'../.himind/long-tasks/20261117-sustainable-collaboration-workbench/evidence/desktop-workbench');
mkdirSync(evidence,{recursive:true});
const server=await createServer({root,configFile:false,cacheDir:runtime.cache,plugins:[react()],server:{host:'127.0.0.1',port:0}});
await server.listen();
let browser;
try{browser=await chromium.launch({headless:true});}catch{browser=await chromium.launch({headless:true,channel:'msedge'});}
const errors=[],checks=[];
try{
 const page=await browser.newPage({viewport:{width:1440,height:900}});
 page.on('pageerror',e=>errors.push(e.message));
 const url='http://127.0.0.1:'+server.httpServer.address().port+'/scripts/fixtures/collaboration-workbench.html';
 await page.goto(url); await page.locator('.mission-work-card').first().waitFor();
 await page.locator('.mission-workspace-aside').waitFor();
 const assistantTool=page.getByRole('button',{name:'协调助手',exact:true});
 const detailTool=page.getByRole('button',{name:'任务详情',exact:true});
 assert.equal(await assistantTool.getAttribute('aria-pressed'),'true','active Missions open the coordination workspace by default');
 const input=page.getByRole('textbox',{name:'发给协调助手的消息'});
 const main=page.locator('.mission-workspace-main'),aside=page.locator('.mission-workspace-aside');
 async function inWindow(locator){const box=await locator.boundingBox();assert.ok(box&&box.y>=0&&box.y+box.height<=page.viewportSize().height+1,JSON.stringify(box));}
 async function refreshUI(){const menu=page.locator('.mission-more-actions');if(await menu.getAttribute('open')===null)await menu.locator('summary').click();await menu.getByRole('button',{name:'刷新任务',exact:true}).click();if(await menu.getAttribute('open')!==null)await menu.locator('summary').click();}
 async function noPageOverflow(){assert.equal(await page.evaluate(()=>document.documentElement.scrollWidth<=innerWidth+1),true);assert.equal(await page.locator('.main-content').evaluate(el=>el.scrollHeight<=el.clientHeight+1),true);}
 const pane=await aside.boundingBox(),board=await main.boundingBox();
 assert.ok(pane.x>=board.x+board.width,'desktop context pane must dock to the right');
 await inWindow(input); await noPageOverflow();
 assert.match(await page.locator('.mission-detail-progress').innerText(),/当前执行 2 项/);
 const close=page.getByRole('button',{name:'关闭协调助手',exact:true});
 assert.ok(await close.locator('svg').count(),'panel close control uses an icon');
 assert.equal((await close.innerText()).trim(),'','panel close control must remain icon-only; text belongs in its tooltip and accessible name');
 assert.equal(await close.getAttribute('title'),'关闭协调助手');
 await close.click();
 assert.equal(await aside.count(),0);
 checks.push('icon-only-context-panel-close-control');
 await assistantTool.click();
 checks.push('desktop-dock-fills-window-with-visible-composer');
 await input.fill('待发送的离线需求草稿');
 await page.locator('[data-task-id="ui"]').click();
 assert.equal(await page.locator('.mission-workspace-aside').count(),1);
 assert.equal(await page.locator('.mission-desktop-workspace').getAttribute('data-panel'),'detail');
 assert.equal(await page.locator('[data-mission-task-id]').count(),1,'task card opens its own details');
 await assistantTool.click();
 assert.equal(await input.inputValue(),'待发送的离线需求草稿');
 checks.push('single-context-dock-and-draft-retained');
 await input.fill('为什么测试还没开始');
 const before=await page.evaluate(()=>window.workbenchFixture.revision);
 await page.getByRole('button',{name:'发送',exact:true}).click();
 await page.waitForFunction(()=>window.workbenchFixture.submissions.length===1);
 await page.waitForFunction(()=>!document.querySelector('.mission-coordination textarea').value);
 assert.equal(await page.evaluate(()=>window.workbenchFixture.revision),before);
 assert.match(await page.locator('.mission-conversation').innerText(),/询问未修改计划/);
 checks.push('question-routes-without-plan-change');
 await page.evaluate(()=>window.workbenchFixture.setScene('long-content'));
 await refreshUI();
 for(const [width,height] of [[1440,900],[1024,720],[650,550],[320,680]]){
  await page.setViewportSize({width,height});
  if(await aside.count()&&await aside.evaluate(el=>getComputedStyle(el).position==='absolute'))await aside.locator('.mission-context-close').click();
  await noPageOverflow();
  const geometry=await main.evaluate(el=>({clientWidth:el.clientWidth,scrollWidth:el.scrollWidth,cards:[...el.querySelectorAll('.mission-work-card')].map(card=>{const style=getComputedStyle(card),r=card.getBoundingClientRect();const nodes=['.mission-work-card-head',':scope > strong',':scope > p','.mission-work-activity'].map(selector=>{const e=card.querySelector(selector),b=e.getBoundingClientRect();return {selector,left:b.left,right:b.right,scrollWidth:e.scrollWidth,clientWidth:e.clientWidth};});return {left:r.left,right:r.right,paddingLeft:parseFloat(style.paddingLeft),paddingRight:parseFloat(style.paddingRight),whiteSpace:style.whiteSpace,nodes};})}));
  assert.ok(geometry.scrollWidth<=geometry.clientWidth+1,JSON.stringify(geometry));
  for(const card of geometry.cards){assert.equal(card.whiteSpace,'normal');assert.equal(card.paddingLeft,16);assert.equal(card.paddingRight,16);for(const node of card.nodes){assert.ok(Math.abs(node.left-card.left-17)<=1);assert.ok(Math.abs(card.right-node.right-17)<=1);assert.ok(node.scrollWidth<=node.clientWidth+1);}}
  writeFileSync(resolve(evidence,`long-content-${width}-geometry.json`),JSON.stringify(geometry,null,2));
  await page.screenshot({path:resolve(evidence,`long-content-${width}.png`)});
  const narrowActions=page.locator('.mission-more-actions'),narrowSummary=narrowActions.locator(':scope > summary');
  const trigger=await narrowSummary.boundingBox();await narrowSummary.click();
  assert.deepEqual(await narrowSummary.boundingBox(),trigger);
  const menuBounds=await page.locator('.mission-actions-menu').boundingBox(),headBounds=await page.locator('.mission-detail-head').boundingBox();
  assert.ok(menuBounds.x>=headBounds.x-1&&menuBounds.x+menuBounds.width<=headBounds.x+headBounds.width+1,JSON.stringify({menuBounds,headBounds}));
  assert.ok(await page.locator('.mission-actions-menu').evaluate(el=>el.scrollWidth<=el.clientWidth+1));
  await page.screenshot({path:resolve(evidence,`actions-${width}.png`)});
  await page.keyboard.press('Escape');assert.equal(await narrowActions.getAttribute('open'),null);
 }
 checks.push('long-card-text-wraps-with-aligned-content-insets');
 await page.setViewportSize({width:1440,height:900});
 if(!await aside.count())await assistantTool.click();
 await page.evaluate(()=>window.workbenchFixture.setScene('continuation'));
 await refreshUI();
 const actions=page.locator('.mission-more-actions'),summary=actions.locator(':scope > summary');
 const summaryBefore=await summary.boundingBox();await summary.click();
 const summaryOpen=await summary.boundingBox();assert.deepEqual(summaryOpen,summaryBefore,'menu keeps its trigger anchored');
 await page.keyboard.press('Escape');assert.equal(await actions.getAttribute('open'),null);assert.equal(await summary.evaluate(el=>el===document.activeElement),true);
 await summary.click();await page.locator('.mission-detail-hero h2').click();assert.equal(await actions.getAttribute('open'),null);
 await summary.click();await actions.getByRole('button',{name:'审阅候选续跑授权',exact:true}).click();
 assert.equal(await actions.getAttribute('open'),null);await page.getByText('原候选续跑审批已批准，可以应用授权。',{exact:true}).waitFor();
 await summary.click();await actions.getByRole('button',{name:'应用已批准的候选授权',exact:true}).click();
 await page.getByText('候选续跑授权已生效，任务保持暂停。核对后可恢复未完成工作。',{exact:true}).waitFor();assert.equal(await actions.getAttribute('open'),null);
 await page.getByRole('button',{name:'续跑未完成任务',exact:true}).click();
 await page.getByText('候选续跑授权已生效，任务保持暂停。核对后可恢复未完成工作。',{exact:true}).waitFor({state:'hidden'});
 checks.push('actions-dismiss-on-selection-outside-and-escape-resume-clears-old-notice');
 await page.evaluate(()=>window.workbenchFixture.setScene('continuation-error'));await refreshUI();
 await summary.click();await actions.getByRole('button',{name:'审阅候选续跑授权',exact:true}).click();
 await page.getByRole('alert').filter({hasText:'Fixture continuation contract rejected'}).waitFor();assert.equal(await actions.getAttribute('open'),null);
 await page.screenshot({path:resolve(evidence,'continuation-error.png')});
 await page.evaluate(()=>window.workbenchFixture.setScene('empty'));await refreshUI();
 await page.getByText('计划尚未生成，将按需求推荐专家团队。',{exact:true}).waitFor();await noPageOverflow();
 await page.screenshot({path:resolve(evidence,'empty-work.png')});
 checks.push('empty-work-and-contract-rejection-remain-readable');
 await page.evaluate(()=>{window.workbenchFixture.addMessages(45);window.workbenchFixture.setScene('many')});
 await page.locator('.mission-upcoming-work summary').waitFor();
 assert.equal(await page.locator('.mission-upcoming-work').getAttribute('open'),null);
 await page.locator('.mission-upcoming-work summary').click();
 await page.waitForFunction(()=>document.querySelectorAll('.mission-work-card').length>60);
 await page.getByRole('button',{name:'关闭协调助手',exact:true}).click();
 await assistantTool.click();
 await main.evaluate(el=>{el.scrollTop=600});
 assert.ok(await main.evaluate(el=>el.scrollTop)>500);
 await inWindow(input); await noPageOverflow();
 const position=await page.locator('.mission-conversation').evaluate(el=>{el.scrollTop=320;return el.scrollTop});
 await detailTool.click();
 await assistantTool.click();
 assert.ok(Math.abs(await page.locator('.mission-conversation').evaluate(el=>el.scrollTop)-position)<2);
 await page.screenshot({path:resolve(evidence,'desktop-many-tasks.png')});
 checks.push('independent-scroll-and-transcript-position');
 for(const [width,height] of [[1280,800],[1024,720],[800,640],[650,550]]){
  await page.setViewportSize({width,height}); await inWindow(input); await noPageOverflow();
  await page.screenshot({path:resolve(evidence,`window-${width}x${height}.png`)});
 }
 checks.push('compact-window-overlay-and-composer-visible');
 await page.setViewportSize({width:1440,height:900});
 const heroStatus = page.locator('.mission-detail-hero p');
 const currentAction = page.locator('.mission-current-action');
 const reviewChange = currentAction.getByRole('button', {name:'查看并确认变更', exact:true});
 const headerGeometry = [];
 async function captureMissionHeader(scene, pending) {
  if (await aside.count()) await aside.locator('.mission-context-close').click();
  for (const [width, height] of [[1440,900], [320,680]]) {
   await page.setViewportSize({width, height});
   if (width === 320) await page.waitForFunction(() => document.querySelector('.sidebar').getBoundingClientRect().width <= 65);
   await inWindow(heroStatus);
   const heroText = await heroStatus.innerText();
   assert.match(heroText, /执行中/);
   if (pending) {
    assert.match(heroText, /计划变更待你确认/);
    assert.doesNotMatch(heroText, /无需你操作/);
    assert.equal(await currentAction.locator('strong').innerText(), '计划变更待你确认');
    assert.match(await currentAction.locator('p').first().innerText(), /新增离线运行支持/);
    await inWindow(reviewChange);
    assert.ok(await reviewChange.isEnabled());
    assert.ok(await currentAction.evaluate(element => {
     const bounds = element.getBoundingClientRect();
     const button = element.querySelector('button').getBoundingClientRect();
     return button.left >= bounds.left && button.right <= bounds.right;
    }));
   } else {
    assert.equal(await reviewChange.count(), 0);
   }
   assert.match(await page.locator('.mission-detail-progress').innerText(), /当前执行 2 项/);
   assert.ok(await heroStatus.evaluate(element => element.scrollHeight <= element.clientHeight + 1));
   await noPageOverflow();
   headerGeometry.push({scene, width, height, hero:await heroStatus.boundingBox(), heroText,
    action:pending ? await currentAction.boundingBox() : null, button:pending ? await reviewChange.boundingBox() : null});
   await page.screenshot({path:resolve(evidence, `mission-header-${scene}-${width}x${height}.png`)});
  }
  await page.setViewportSize({width:1440,height:900});
 }
 for(const scene of ['running','waiting','confirmation','verification','failed','completed']){
  await page.evaluate(scene=>window.workbenchFixture.setScene(scene),scene);
  await refreshUI();
  await page.waitForTimeout(150);
  if(scene==='running') await captureMissionHeader(scene, false);
  if(scene==='confirmation'){
   await reviewChange.waitFor();
   await captureMissionHeader(scene, true);
   await page.setViewportSize({width:320,height:680});
   await page.waitForFunction(() => document.querySelector('.sidebar').getBoundingClientRect().width <= 65);
   await reviewChange.click();
   const change = aside.locator('.mission-change-review[data-change-id="change-offline"]');
   await change.getByRole('button', {name:'确认并应用这项变更', exact:true}).waitFor();
   assert.equal(await page.evaluate(() => window.workbenchFixture.revision), 3);
   await aside.locator('.mission-context-close').click();
   await page.setViewportSize({width:1440,height:900});
   for (const context of ['conflict', 'incomplete', 'disconnected', 'canceled', 'unknown', 'current']) {
    await page.evaluate(context => window.workbenchFixture.setConfirmationContext(context), context);
    await refreshUI();
    if (context === 'current') {
     await reviewChange.waitFor();
     continue;
    }
    await reviewChange.waitFor({state:'hidden'});
    if (context === 'conflict') {
     await currentAction.getByRole('button', {name:'查看变更冲突', exact:true}).waitFor();
     assert.match(await heroStatus.innerText(), /计划变更待核对/);
     assert.equal(await currentAction.locator('strong').innerText(), '计划变更待核对');
    } else {
     assert.doesNotMatch(await heroStatus.innerText(), /计划变更/);
     assert.equal(await currentAction.getByRole('button', {name:'查看变更冲突', exact:true}).count(), 0);
    }
    if (context === 'incomplete' || context === 'disconnected') {
     assert.match(await heroStatus.innerText(), /核实/);
    }
    if (context === 'unknown') await currentAction.getByRole('button', {name:'审阅未知执行', exact:true}).waitFor();
   }
   await reviewChange.click();
   assert.match(await page.locator('.mission-change-updates').innerText(),/整合与独立验收/);
   assert.match(await page.locator('.mission-change-updates').innerText(),/实现离线存储和恢复/);
   assert.match(await page.locator('.mission-change-updates').innerText(),/node --test/);
   assert.match(await page.locator('.mission-change-review').innerText(),/断网后仍能读取已保存内容/);
   await inWindow(page.getByRole('button',{name:'确认并应用这项变更',exact:true}));
   await page.getByRole('button',{name:'确认并应用这项变更',exact:true}).click();
   await page.waitForFunction(()=>window.workbenchFixture.revision===4);
   await reviewChange.waitFor({state:'hidden'});
   assert.doesNotMatch(await heroStatus.innerText(), /计划变更待你确认/);
  }
  if(scene==='completed'){
   assert.equal(await page.getByRole('tab',{name:'交付',exact:true}).getAttribute('aria-selected'),'true');
   await page.locator('.mission-workflow-save summary').click();
   await page.getByRole('button',{name:'保存到我的能力',exact:true}).click();
   await page.waitForFunction(()=>window.workbenchFixture.savedWorkflow?.missionId==='fixture-workbench');
   assert.match(await page.locator('.collaboration-export-notice').innerText(),/已保存到“我的能力”/);
  }
  await noPageOverflow();
  await page.screenshot({path:resolve(evidence,`state-${scene}.png`)});
 }
 writeFileSync(resolve(evidence,'mission-header-geometry.json'),JSON.stringify(headerGeometry,null,2));
 checks.push('running-and-plan-change-header-at-desktop-and-320-with-current-snapshot-and-action');
 checks.push('real-component-execution-wait-confirm-verification-failure-completion');
 await page.evaluate(()=>window.workbenchFixture.setScene('disconnected'));
 await refreshUI();
 await page.locator('.mission-connection-status').waitFor();
 assert.match(await page.locator('.mission-detail-head .collaboration-task-status').innerText(),/待核实/);
 assert.match(await page.locator('.mission-detail-progress').innerText(),/待核实/);
 await page.screenshot({path:resolve(evidence,'state-disconnected.png')});
 checks.push('disconnected-does-not-claim-live-concurrency');
 await page.evaluate(()=>{
  window.workbenchFixture.setScene('long-content');
  window.workbenchFixture.addClarification();
 });
 await refreshUI();
 await page.getByRole('tab',{name:'协作',exact:true}).click();
 await main.locator('.mission-work-grid').first().waitFor();
 const contextGeometry=[];
 const clarificationGeometry=[];
 for(const [width,height] of [[1440,900],[1024,720],[800,640],[650,550],[360,780],[360,680],[320,680]]){
  await page.setViewportSize({width,height});
  if(await aside.count())await aside.locator('.mission-context-close').click();
  await assistantTool.click();
  await input.fill('窄窗切换后保留的草稿');
  await inWindow(input);
  await noPageOverflow();
  const coordination=await aside.evaluate(el=>{const box=e=>{const r=e.getBoundingClientRect();return {left:r.left,right:r.right,top:r.top,bottom:r.bottom,width:r.width,height:r.height};};return {pane:box(el),workbench:box(el.closest('.mission-workbench'))};});
  if(coordination.workbench.width<=900)assert.ok(Math.abs(coordination.pane.top-coordination.workbench.top)<=1&&Math.abs(coordination.pane.bottom-coordination.workbench.bottom)<=1,'narrow context drawer must use the whole workbench height');
  if(width===1440 || width===320){
   const actions=aside.locator('.mission-clarification-actions');
   await actions.getByRole('button',{name:'这是明确执行要求',exact:true}).waitFor();
   assert.equal(await actions.getByRole('button').count(),2);
   assert.equal(await actions.getByRole('button',{name:'只是询问',exact:true}).count(),1);
   const geometry=await actions.evaluate(element=>{
    const conversation=element.closest('.mission-conversation');
    conversation.scrollTop+=element.getBoundingClientRect().bottom-conversation.getBoundingClientRect().bottom+16;
    const box=node=>{
     const rect=node.getBoundingClientRect(), style=getComputedStyle(node);
     return {
      left:rect.left,right:rect.right,top:rect.top,bottom:rect.bottom,height:rect.height,
      contentLeft:rect.left+parseFloat(style.borderLeftWidth)+parseFloat(style.paddingLeft),
      contentRight:rect.right-parseFloat(style.borderRightWidth)-parseFloat(style.paddingRight),
      clientWidth:node.clientWidth,scrollWidth:node.scrollWidth,
     };
    };
    const workspace=conversation.closest('.mission-desktop-workspace');
    return {
     documentWidth:document.documentElement.scrollWidth,
     main:box(workspace.querySelector('.mission-workspace-main')),
     grid:box(workspace.querySelector('.mission-work-grid')),
     conversation:box(conversation),actions:box(element),
     buttons:[...element.querySelectorAll('button')].map(box),
    };
   });
   clarificationGeometry.push({width,height,...geometry});
   await page.screenshot({path:resolve(evidence,`clarification-${width}x${height}.png`)});
  }
  await page.screenshot({path:resolve(evidence,`context-coordination-${width}x${height}.png`)});
  await aside.locator('.mission-context-close').click();
  await detailTool.click();
  await page.getByRole('tab',{name:'计划与授权',exact:true}).click();
  const detail=await aside.evaluate(el=>{const box=e=>{const r=e.getBoundingClientRect(),s=getComputedStyle(e);return {left:r.left,right:r.right,top:r.top,bottom:r.bottom,width:r.width,height:r.height,paddingLeft:parseFloat(s.paddingLeft),paddingRight:parseFloat(s.paddingRight),clientWidth:e.clientWidth,scrollWidth:e.scrollWidth};};return {pane:box(el),workbench:box(el.closest('.mission-workbench')),header:box(el.querySelector('.mission-context-head')),body:box(el.querySelector('.mission-secondary-panel'))};});
  if(detail.workbench.width<=900){assert.ok(Math.abs(detail.pane.top-detail.workbench.top)<=1&&Math.abs(detail.pane.bottom-detail.workbench.bottom)<=1);assert.ok(detail.body.height>=detail.workbench.height-60,'narrow details must retain a useful scrollable body');}
  assert.ok(Math.abs(detail.header.left-detail.body.left)<=1&&Math.abs(detail.header.right-detail.body.right)<=1);
  assert.equal(detail.header.paddingLeft,14);assert.equal(detail.header.paddingRight,14);assert.equal(detail.body.paddingLeft,12);assert.equal(detail.body.paddingRight,12);
  assert.ok(detail.body.scrollWidth<=detail.body.clientWidth+1);
  await noPageOverflow();
  await page.screenshot({path:resolve(evidence,`context-details-${width}x${height}.png`)});
  await aside.locator('.mission-context-close').click();
  await assistantTool.click();
  assert.equal(await input.inputValue(),'窄窗切换后保留的草稿');
  contextGeometry.push({width,height,coordination,detail});
 }
 writeFileSync(resolve(evidence,'clarification-geometry.json'),JSON.stringify(clarificationGeometry,null,2));
 for(const {width,documentWidth,main,grid,conversation,actions,buttons} of clarificationGeometry){
  assert.ok(documentWidth<=width+1,JSON.stringify({width,documentWidth}));
  for(const [name,box] of Object.entries({main,grid,conversation,actions})){
   assert.ok(box.scrollWidth<=box.clientWidth+1,JSON.stringify({width,name,box}));
  }
  for(const button of buttons){
   assert.ok(button.left>=actions.contentLeft-1&&button.right<=actions.contentRight+1,JSON.stringify({width,actions,button}));
   assert.ok(button.height>=36&&button.top>=conversation.top-1&&button.bottom<=conversation.bottom+1,JSON.stringify({width,conversation,button}));
  }
  assert.equal(Math.abs(buttons[0].top-buttons[1].top)<=1,width===1440,'clarification buttons reflow only when needed');
 }
 checks.push('narrow-clarification-actions-and-work-grid-fit-with-open-context');
 writeFileSync(resolve(evidence,'narrow-context-height.json'),JSON.stringify({kind:'production_components_in_memory_host_fixture',contextGeometry,model_requests:0},null,2));
 checks.push('narrow-context-drawer-uses-workbench-height-with-draft-and-close-preserved');
 assert.deepEqual(errors,[]);
 writeFileSync(resolve(evidence,'result.json'),JSON.stringify({kind:'production_components_in_memory_host_fixture',passed:true,checks,pageErrors:errors,runtime:runtime.directory},null,2));
 console.log('Desktop collaboration workbench: '+checks.length+' behavior/layout groups passed (fixture, not installed runtime).');
}finally{await browser.close();await server.close();}
