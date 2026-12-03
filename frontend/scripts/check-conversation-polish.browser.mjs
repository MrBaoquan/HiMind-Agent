import assert from 'node:assert/strict';
import { readFileSync, writeFileSync } from 'node:fs';
import { createHash } from 'node:crypto';
import { dirname, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';
import { createServer } from 'vite';
import react from '@vitejs/plugin-react';
import { chromium } from 'playwright';
import { createRuntime } from './remediation/service-ui-runtime.mjs';

const root=resolve(dirname(fileURLToPath(import.meta.url)),'..'),runtime=createRuntime('conversation-polish',{shortTemporary:true});
const paths=['src/components/Shell.tsx','src/components/ConversationShell.css','src/components/SecondaryWorkspace.css','src/components/ProductWorkspace.css','src/themes/index.css','src/pages/ConversationProjectList.tsx','src/pages/ConversationDetailsPopover.tsx','src/pages/WorkspaceConversationPanel.tsx','src/pages/WorkspaceConversationPanel.css','src/pages/ManagedConversationSettings.tsx','src/pages/ManagedConversationSettings.css','src/pages/useConversationDirectory.ts','src/pages/ConversationGitWorkspaces.tsx','src/pages/ConversationGitWorkspaces.css','src/pages/BuiltinAiProjectConversations.tsx','src/pages/managedConversationUiState.ts','scripts/fixtures/workspace-conversation.tsx','scripts/check-conversation-polish.browser.mjs','styles.css','package-lock.json'];
const hashes=()=>Object.fromEntries(paths.map(path=>[path,createHash('sha256').update(readFileSync(resolve(root,path))).digest('hex')]));
const before=hashes(),checks=[],geometry=[],errors=[],started=Date.now();
const server=await createServer({root,configFile:false,cacheDir:runtime.cache,plugins:[react()],server:{host:'127.0.0.1',port:0,hmr:false}});await server.listen();
const browser=await chromium.launch({headless:true,channel:'msedge'}),context=await browser.newContext({viewport:{width:1440,height:1030},reducedMotion:'reduce'}),page=await context.newPage();
page.setDefaultTimeout(12000);page.on('pageerror',error=>errors.push(error.message));
const url=`http://127.0.0.1:${server.httpServer.address().port}/scripts/fixtures/conversation-entry.html?shell-entry&workspace-preview&reading-polish&craft-projects=24`;
const message=page.getByRole('textbox',{name:'消息',exact:true}),sidebar=page.locator('#shell-sidebar'),log=page.getByRole('log',{name:'对话消息',exact:true}),jump=page.getByRole('button',{name:'返回最新消息',exact:true});
const shot=name=>page.screenshot({path:resolve(runtime.directory,name+'.png'),animations:'disabled'});
const rect=locator=>locator.evaluate(node=>{const r=node.getBoundingClientRect();return{x:r.x,y:r.y,width:r.width,height:r.height,right:r.right,bottom:r.bottom}});
const scroll=async bottom=>{await log.evaluate((node,bottom)=>{node.scrollTop=bottom?node.scrollHeight:Math.max(0,node.scrollHeight-node.clientHeight-350);node.dispatchEvent(new Event('scroll'));},bottom);};
const openDetails=async()=>{await page.getByRole('button',{name:'会话操作',exact:true}).click();await page.getByRole('menuitem',{name:'会话详情',exact:true}).click();await page.getByRole('dialog',{name:'会话详情',exact:true}).waitFor();};
try{
 await page.goto(url,{timeout:120000,waitUntil:'domcontentloaded'});await message.waitFor();await log.locator('[data-sequence]').first().waitFor();
 await page.waitForFunction(()=>Number(document.querySelector('.conversation-projects')?.dataset.projectCapacity)>6);
 assert.equal(await sidebar.locator('.main-new-conversation svg.lucide-square-pen').count(),1);
 assert.equal(await sidebar.locator('.conversation-project-new,.conversation-project-add').count(),0);
 const tall=await sidebar.locator('.conversation-project-toggle').count();assert.ok(tall>6&&tall<=24);
 const listBox=await rect(sidebar.locator('.conversation-history-rows')),footer=await rect(sidebar.locator('.conversation-project-directory-actions'));
 assert.ok(listBox.bottom-footer.bottom>=0 && listBox.bottom-footer.bottom<100,JSON.stringify({listBox,footer}));geometry.push({height:1030,projects:tall,listBox,footer});await shot('sidebar-tall');
 await page.setViewportSize({width:1440,height:680});await page.waitForFunction(count=>document.querySelectorAll('.conversation-project-toggle').length<count,tall);
 const short=await sidebar.locator('.conversation-project-toggle').count();assert.ok(short>=6);geometry.push({height:680,projects:short});
 await message.fill('保留草稿及滚动');await page.setViewportSize({width:1440,height:1030});await page.waitForFunction(count=>document.querySelectorAll('.conversation-project-toggle').length===count,tall);
 assert.equal(await message.inputValue(),'保留草稿及滚动');checks.push('new-compose-icon-no-plus-actions-and-height-aware-bounded-projects');
 const project=sidebar.locator('.conversation-project-toggle').first();await project.press('Shift+F10');await page.getByRole('menuitem',{name:'新建对话',exact:true}).waitFor();await page.keyboard.press('Escape');
 await sidebar.locator('.conversation-projects > details > summary').first().press('Shift+F10');await page.getByRole('menuitem',{name:'打开项目文件夹',exact:true}).waitFor();await page.keyboard.press('Escape');checks.push('removed-plus-actions-retain-project-and-default-context-paths');
 await scroll(true);await jump.waitFor({state:'hidden'});const transcript=await rect(log),composer=await rect(message);await openDetails();
 const panel=page.getByRole('dialog',{name:'会话详情',exact:true});assert.equal(await panel.getAttribute('aria-modal'),null);
 assert.deepEqual(await rect(log),transcript);assert.deepEqual(await rect(message),composer);assert.equal(await message.inputValue(),'保留草稿及滚动');
 const popover=await rect(panel);assert.ok(popover.width<=360&&popover.right<=1440&&popover.bottom<=1030);assert.equal(await page.locator('dialog:modal').count(),0);
 assert.equal(await panel.evaluate(node=>getComputedStyle(node).backgroundColor),'rgb(255, 255, 255)','the floating surface must be opaque');
 await shot('details-floating-light');await page.keyboard.press('Escape');await panel.waitFor({state:'hidden'});assert.equal(await page.getByRole('button',{name:'会话操作',exact:true}).evaluate(node=>node===document.activeElement),true);
 await openDetails();await message.click();await panel.waitFor({state:'hidden'});assert.equal(await message.evaluate(node=>node===document.activeElement),true);checks.push('details-float-without-transcript-resize-and-escape-outside-focus-contract');
 await scroll(false);await jump.waitFor();assert.equal(await page.getByText('正在查看历史消息',{exact:true}).count(),0);assert.equal(await jump.textContent(),'');
 const jumpBox=await rect(jump),contentBox=await rect(page.locator('.workspace-conversation-content'));assert.equal(jumpBox.width,32);assert.equal(jumpBox.height,32);assert.ok(jumpBox.bottom<=contentBox.bottom);await shot('minimal-latest-icon');
 await scroll(true);await jump.waitFor({state:'hidden'});checks.push('manual-scroll-to-actual-latest-clears-icon-without-click');
 await page.setViewportSize({width:1440,height:900});await jump.waitFor({state:'hidden'});await page.setViewportSize({width:1440,height:1030});await jump.waitFor({state:'hidden'});
 await scroll(false);await jump.waitFor();const readingTop=await log.evaluate(node=>node.scrollTop);await page.evaluate(()=>window.dispatchEvent(new Event('fixture-polish-message')));
 await page.waitForTimeout(350);assert.ok(Math.abs(await log.evaluate(node=>node.scrollTop)-readingTop)<=1,'new message does not move historical reading');await jump.click();await jump.waitFor({state:'hidden'});
 await page.getByText('新增消息：验证阅读历史时保持位置，以及回到底部后重新跟随。',{exact:true}).first().waitFor();
 await page.evaluate(()=>window.dispatchEvent(new Event('fixture-polish-message')));await page.getByText('新增消息：验证阅读历史时保持位置，以及回到底部后重新跟随。',{exact:true}).nth(1).waitFor();await page.waitForFunction(()=>{const node=document.querySelector('.workspace-conversation-messages');return node.scrollHeight-node.scrollTop-node.clientHeight<64});checks.push('incoming-message-preserves-history-and-latest-action-resumes-follow');
 await message.focus();await page.keyboard.press('Control+f');
 const input=page.getByRole('searchbox',{name:'查找消息',exact:true});await input.fill('阅读回归 001');await page.getByRole('button',{name:'下一个匹配消息',exact:true}).click();
 await scroll(true);await jump.waitFor();await shot('older-page-bottom-still-offers-latest');await jump.click();await jump.waitFor({state:'hidden'});checks.push('old-page-bottom-is-not-global-latest');
 for(const width of [1024,360,320]){
  await page.setViewportSize({width,height:760});await page.evaluate(async colorMode=> (await import('/src/appearance/store.ts')).updateAppearance({colorMode}),width===1024?'light':'dark');
  await openDetails();await page.waitForFunction(()=>{const node=document.querySelector('.conversation-details-popover');if(!node)return false;const r=node.getBoundingClientRect();return r.x>=0&&r.right<=innerWidth&&r.bottom<=innerHeight;});const bounds=await rect(panel);assert.ok(bounds.x>=0&&bounds.right<=width&&bounds.bottom<=760);assert.equal(await page.evaluate(()=>document.documentElement.scrollWidth>innerWidth),false);
  await shot('details-'+width);await page.keyboard.press('Escape');geometry.push({width,popover:bounds});
 }
 checks.push('floating-details-fit-desktop-and-320-360-dark-windows');
 await page.setViewportSize({width:1440,height:1030});await sidebar.getByRole('button',{name:'全部项目（24）',exact:true}).click();
 const directory=page.getByRole('dialog',{name:'全部项目',exact:true});await directory.getByRole('button',{name:'打开项目文件夹',exact:true}).click();
 await directory.waitFor({state:'hidden'});const folder=page.getByRole('dialog',{name:'关联项目目录',exact:true});await folder.waitFor();
 await folder.getByRole('button',{name:'取消',exact:true}).click();await folder.waitFor({state:'hidden'});assert.equal(await message.inputValue(),'保留草稿及滚动');checks.push('project-directory-opens-folder-and-cancel-preserves-conversation-draft');
 assert.deepEqual(errors,[]);assert.deepEqual(hashes(),before);
 writeFileSync(resolve(runtime.directory,'result.json'),JSON.stringify({checks,geometry,errors,inputs:before,elapsedMs:Date.now()-started},null,2));console.log(JSON.stringify({passed:true,groups:checks.length,evidence:runtime.directory}));
}catch(error){await shot('failure').catch(()=>{});writeFileSync(resolve(runtime.directory,'failure.json'),JSON.stringify({error:String(error),checks,geometry,errors},null,2));throw error;}
finally{await browser.close();await server.close();}
