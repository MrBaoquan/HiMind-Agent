import assert from 'node:assert/strict';
import { readFileSync, writeFileSync } from 'node:fs';
import { createHash } from 'node:crypto';
import { dirname, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';
import { createServer } from 'vite';
import react from '@vitejs/plugin-react';
import { chromium } from 'playwright';
import { createRuntime } from './remediation/service-ui-runtime.mjs';
const root=resolve(dirname(fileURLToPath(import.meta.url)),'..'),runtime=createRuntime('navigation-personalization',{shortTemporary:true});
const inputs=['src/components/Shell.tsx','src/components/GlobalNavigationRail.tsx','src/components/ContextMenuSurface.tsx','src/components/useNavigationPreference.ts','src/navigationPreferences.ts','src/components/ConversationShell.css',
 'src/pages/ConversationProjectList.tsx','src/pages/ConversationHeaderContext.tsx','src/pages/ConversationHistoryDirectory.tsx','src/pages/WorkspaceConversationPanel.tsx','src/pages/WorkspaceConversationPanel.css','src/pages/useConversationDirectory.ts','src/pages/BuiltinAiProjectConversations.tsx',
 'scripts/fixtures/workspace-conversation.tsx','scripts/check-navigation-personalization.browser.mjs'];
inputs.push(...["src/components/SecondarySidebarContext.tsx","src/components/SecondaryWorkspace.css","src/components/RetainedRegionPages.tsx","src/components/PluginApplicationIcon.ts","src/components/WorkflowSplitView.tsx","src/pages/PluginApplicationsPage.tsx","src/pluginApplicationPreferences.ts","src/navigation.ts","src/pages/WorkflowsPage.tsx","src/pages/SchedulesPage.tsx","src/pages/ScheduleAuthorizationPanel.tsx","src/work/viewContext.ts"].filter(path => !inputs.includes(path)));
inputs.push('src/components/useModalFocus.ts');
const hashes=()=>Object.fromEntries(inputs.map(p=>[p,createHash('sha256').update(readFileSync(resolve(root,p))).digest('hex')]));
const before=hashes(),checks=[],matrix=[],errors=[];
const server=await createServer({root,configFile:false,cacheDir:runtime.cache,plugins:[react()],server:{host:'127.0.0.1',port:0,hmr:false}});await server.listen();
const browser=await chromium.launch({headless:true,channel:'msedge'}),context=await browser.newContext({viewport:{width:1280,height:820},reducedMotion:'reduce'}),page=await context.newPage();
page.setDefaultTimeout(10000);page.on('pageerror',e=>errors.push(e.message));
const url=`http://127.0.0.1:${server.httpServer.address().port}/scripts/fixtures/conversation-entry.html?shell-entry&workspace-preview&section-preview&craft-projects=50`;
const sidebar=page.locator('#shell-sidebar'),rail=page.getByRole('complementary',{name:'全局导航',exact:true}),message=page.getByRole('textbox',{name:'消息',exact:true});
const shot=name=>page.screenshot({path:resolve(runtime.directory,name+'.png')});
const row=id=>sidebar.locator(`[data-project-id="${id}"]`);
const session=id=>sidebar.locator(`[data-session-row="${id}"]`).first();
const menu=async name=>{await sidebar.getByRole('button',{name,exact:true}).click({button:'right'});};
const searchProjects=async()=>{await sidebar.locator('.conversation-projects > details > summary').first().press('Shift+F10');await page.getByRole('menuitem',{name:'搜索项目',exact:true}).click();};
const sections=()=>page.evaluate(()=>JSON.parse(localStorage.getItem('himind.navigation.project-sections.v1')||'null'));
const saveSection=async name=>{const dialog=page.getByRole('dialog',{name:/新建分区|重命名分区/});await dialog.getByLabel('分区名称',{exact:true}).fill(name);await dialog.getByRole('button',{name:'保存分区',exact:true}).click();};
try{
 await page.goto(url,{timeout:120000,waitUntil:'domcontentloaded'});await message.waitFor();await row('section-child').waitFor();
 assert.equal(await rail.getByRole('button',{name:'工作流',exact:true}).count(),1);assert.equal(await rail.getByRole('button',{name:'能力与工具',exact:true}).count(),1);
 await page.getByRole('button',{name:'更多入口',exact:true}).click();
 await page.getByRole('menuitemcheckbox',{name:'固定协作任务到导航栏',exact:true}).click();await page.keyboard.press('Escape');
 assert.equal(await rail.getByRole('button',{name:'协作任务',exact:true}).count(),1);assert.equal(await rail.getByRole('button',{name:'自动化',exact:true}).count(),0);
 await message.fill('导航个性化不丢草稿');
 await rail.getByRole('button',{name:'协作任务',exact:true}).click();await rail.getByRole('button',{name:'对话',exact:true}).click();assert.equal(await message.inputValue(),'导航个性化不丢草稿');
 await rail.getByRole('button',{name:'协作任务',exact:true}).click({button:'right'});await page.getByRole('menuitem',{name:'从导航栏移除',exact:true}).click();assert.equal(await rail.getByRole('button',{name:'协作任务',exact:true}).count(),0);
 await page.getByRole('button',{name:'更多入口',exact:true}).click();await page.getByRole('menuitem',{name:'协作任务',exact:true}).waitFor();assert.equal(await page.getByRole('menuitem',{name:'工作流',exact:true}).count(),0);await shot('pins-more');await page.keyboard.press('Escape');
 await page.reload({timeout:120000});await message.waitFor();assert.equal(await rail.getByRole('button',{name:'自动化',exact:true}).count(),0);assert.equal(await message.inputValue(),'导航个性化不丢草稿');
 await page.getByRole('button',{name:'更多入口',exact:true}).click();await page.getByRole('menuitemcheckbox',{name:'从导航栏移除能力与工具',exact:true}).click();await page.getByRole('menuitemcheckbox',{name:'从导航栏移除插件应用',exact:true}).click();await page.keyboard.press('Escape');
 await page.reload({timeout:120000});await message.waitFor();assert.equal(await rail.locator('.global-rail-pins > button').count(),0);await rail.getByRole('button',{name:'更多入口',exact:true}).click();await page.getByRole('menuitemcheckbox',{name:'固定能力与工具到导航栏',exact:true}).click();await page.keyboard.press('Escape');

 checks.push('default-pins-custom-pin-unpin-right-click-route-draft-and-reload');
 // Two browser windows share only local presentation preferences.
 const second=await context.newPage();await second.goto(url,{timeout:120000});await second.getByRole('textbox',{name:'消息',exact:true}).waitFor();
 await page.getByRole('button',{name:'更多入口',exact:true}).click();await page.getByRole('menuitemcheckbox',{name:'固定交付物到导航栏',exact:true}).click();await page.keyboard.press('Escape');
 await second.getByRole('complementary',{name:'全局导航',exact:true}).getByRole('button',{name:'交付物',exact:true}).waitFor();await second.close();checks.push('global-pins-cross-window-storage-sync');
 assert.equal(await row('section-child').locator('.conversation-project-parent').innerText(),'项目看板');
 assert.equal(await row('section-child').locator('[data-project-id]').count(),0,'child is not nested under its execution parent');
 const snapshot=await page.evaluate(async()=>{const api=await import('/src/services/agentApi.ts');return api.agentApi.workspaceRegistry()});
 await menu('视频流程');await page.getByRole('menuitem',{name:'分区',exact:true}).click();await page.getByRole('menuitem',{name:'新建分区',exact:true}).click();await saveSection('测试分区');
 let prefs=await sections();const groupId=prefs.assignments['section-child'];assert.ok(groupId);assert.equal(prefs.sections.length,1);
 const group=()=>sidebar.locator(`[data-section-id="${groupId}"]`);await group().waitFor();assert.equal(await group().locator('[data-project-id="section-child"]').count(),1);
 await group().locator(':scope > summary').press('Shift+F10');await page.getByRole('menuitem',{name:'新建分区',exact:true}).click();await saveSection('交付分区');
 await menu('视频流程');await page.getByRole('menuitem',{name:'分区',exact:true}).click();assert.equal(await page.getByRole('menuitemradio',{name:'测试分区',exact:true}).getAttribute('aria-checked'),'true');
 await page.getByRole('menuitemradio',{name:'交付分区',exact:true}).click();prefs=await sections();assert.notEqual(prefs.assignments['section-child'],groupId);assert.equal(Object.keys(prefs.assignments).length,1);
 await menu('视频流程');await page.getByRole('menuitem',{name:'分区',exact:true}).click();await page.getByRole('menuitemradio',{name:'测试分区',exact:true}).click();
 await group().locator(':scope > summary').click({button:'right'});await page.getByRole('menuitem',{name:'重命名分区',exact:true}).click();await saveSection('剪辑分区');
 await group().locator(':scope > summary').click();await page.reload({timeout:120000});await message.waitFor();assert.equal(await group().getAttribute('open'),null);
 await group().locator(':scope > summary').click();await row('section-child').getByRole('button',{name:'视频流程',exact:true}).click();await row('section-child').locator('[data-session-row="managed:section-child"]').waitFor();

 const projectSection=sidebar.locator('.conversation-projects > details').first();await projectSection.locator(':scope > summary').click();assert.equal(await row('section-child').isVisible(),true,'custom section is independent of default project collapse');await projectSection.locator(':scope > summary').click();
 await group().locator(':scope > summary').scrollIntoViewIfNeeded();await shot('section-flat-child');
 await group().locator(':scope > summary').press('Shift+F10');await page.getByRole('menuitem',{name:'搜索分区项目',exact:true}).click();const sectionDirectory=page.getByRole('dialog',{name:'全部项目',exact:true});assert.equal(await sectionDirectory.locator('.project-directory-row').count(),1);assert.equal(await sectionDirectory.getByRole('combobox',{name:'筛选项目分区',exact:true}).inputValue(),groupId);await page.keyboard.press('Escape');
 checks.push('flat-child-one-section-create-reassign-rename-collapse-reload-and-section-directory');
 await menu('视频流程');await page.getByRole('menuitem',{name:'分区',exact:true}).click();await page.getByRole('menuitem',{name:'从分区移除',exact:true}).click();assert.equal((await sections()).assignments['section-child'],undefined);
 await menu('视频流程');await page.getByRole('menuitem',{name:'分区',exact:true}).click();await page.getByRole('menuitemradio',{name:'剪辑分区',exact:true}).click();
 await group().locator(':scope > summary').click({button:'right'});await page.getByRole('menuitem',{name:'移除分区',exact:true}).click();
 const confirmation=page.getByRole('dialog',{name:'移除分区“剪辑分区”？',exact:true});await confirmation.waitFor();await confirmation.getByRole('button',{name:'移除分区',exact:true}).click();
 assert.equal((await sections()).assignments['section-child'],undefined);assert.equal(await row('section-child').count(),1);
 const after=await page.evaluate(async()=>{const api=await import('/src/services/agentApi.ts');return api.agentApi.workspaceRegistry()});assert.deepEqual(after,snapshot);checks.push('remove-membership-and-section-preserve-registry-parent-bindings-and-sessions');
 await searchProjects();const directory=page.getByRole('dialog',{name:'全部项目',exact:true});await directory.waitFor();assert.equal(await directory.locator('.project-directory-row').count(),24);
 await directory.getByRole('button',{name:'下一页',exact:true}).click();assert.equal(await directory.locator('.project-directory-row').count(),24);
 await directory.getByRole('searchbox',{name:'搜索项目目录',exact:true}).fill('视频流程');assert.equal(await directory.locator('.project-directory-row').count(),1);
 await directory.getByRole('button',{name:'视频流程 父项目：项目看板',exact:true}).click();await message.waitFor();assert.ok(await sidebar.locator('.conversation-project-toggle').count()<50);await shot('project-directory-selection');checks.push('searchable-project-directory-24-per-page-selects-child-without-expanding-tree');
 // A project keeps stable references even when a session also appears in Recent.
 await row('section-child').getByRole('button',{name:'视频流程',exact:true}).evaluate(node=>{if(node.getAttribute('aria-expanded')!=='true')node.click()});
 const child=row('section-child').locator('[data-session-row="managed:section-child"]');await child.waitFor();await child.click();await message.fill('同一会话共享草稿');
 const recent=sidebar.locator('.conversation-history-rows > details').filter({has:page.locator(':scope > summary').filter({hasText:'最近'})}).first();
 const quick=recent.locator('[data-session-row="managed:section-child"]');await quick.waitFor();await quick.click();assert.equal(await message.inputValue(),'同一会话共享草稿');assert.equal(await child.getAttribute('aria-pressed'),'true');
 await session('managed:craft-recent-31').click();await child.click();assert.equal(await message.inputValue(),'同一会话共享草稿');checks.push('project-and-recent-reference-same-session-stable-identity-draft-and-selection');

 const stableIds=await row('section-child').locator('[data-session-row]').evaluateAll(nodes=>nodes.map(node=>node.getAttribute('data-session-row')));
 await child.press('Shift+F10');await page.getByRole('menuitem',{name:'置顶',exact:true}).click();
 await page.waitForFunction(()=>document.querySelector('[data-project-id="section-child"] [data-session-row]')?.textContent?.includes('已置顶'));
 assert.deepEqual(await row('section-child').locator('[data-session-row]').evaluateAll(nodes=>nodes.map(node=>node.getAttribute('data-session-row'))),stableIds);
 await row('section-child').locator('[data-session-row="managed:section-child"]').press('Shift+F10');await page.getByRole('menuitem',{name:'取消置顶',exact:true}).click();
 await page.waitForFunction(()=>!document.querySelector('[data-project-id="section-child"] [data-session-row]')?.textContent?.includes('已置顶'));
 assert.deepEqual(await row('section-child').locator('[data-session-row]').evaluateAll(nodes=>nodes.map(node=>node.getAttribute('data-session-row'))),stableIds);
 checks.push('pin-and-unpin-change-shortcut-membership-without-removing-project-rows');
 // Closing and opening the same project keeps its mounted frontend page cache.
 const reads=()=>page.evaluate(()=>JSON.parse(sessionStorage.getItem('fixture-directory-reads')||'[]').filter(x=>x.project_id==='section-child'&&x.limit===24).length);
 const readCount=await reads();await row('section-child').getByRole('button',{name:'视频流程',exact:true}).click();await row('section-child').getByRole('button',{name:'视频流程',exact:true}).click();await child.waitFor();assert.equal(await reads(),readCount);checks.push('project-collapse-preserves-front-end-cache-without-requery');
 // The current project pages in place; its searchable directory also remains available.
 await searchProjects();
 const projectPicker=page.getByRole('dialog',{name:'全部项目',exact:true});await projectPicker.getByRole('searchbox',{name:'搜索项目目录',exact:true}).fill('交付工具');
 await projectPicker.getByRole('button',{name:'交付工具 独立项目',exact:true}).click();
 const release=row('preview-release');
 await release.getByRole('button',{name:'交付工具',exact:true}).evaluate(node=>{if(node.getAttribute('aria-expanded')!=='true')node.click()});
 await release.locator('[data-session-row]').first().waitFor();
 await release.locator('.conversation-project-chat-end').evaluate(node=>node.scrollIntoView({block:'end'}));
 await release.locator('[data-session-row="managed:preview-release-notes"]').waitFor();
 assert.equal(await release.getByRole('button',{name:'查看全部会话',exact:true}).count(),0);
 const scroller=sidebar.locator('.conversation-history-rows');
 assert.equal(await scroller.evaluate(node=>getComputedStyle(node).scrollbarWidth),'thin');
 assert.notEqual(await scroller.evaluate(node=>getComputedStyle(node).scrollbarColor),'auto');
 await shot('inline-project-pagination');
 checks.push('expanded-project-loads-the-next-cursor-in-place-with-a-themed-scrollbar');
 await menu('交付工具');await page.getByRole('menuitem',{name:'查看全部会话',exact:true}).click();const history=page.getByRole('dialog',{name:'交付工具 · 全部会话',exact:true});await history.waitFor();await history.locator('.navigation-directory-item').first().waitFor();assert.equal(await history.locator('.navigation-directory-item').count(),24);
 await history.getByRole('button',{name:'下一页',exact:true}).click();await page.waitForFunction(()=>document.querySelector('.navigation-directory footer')?.textContent?.includes('第 2 页'));assert.ok(await history.locator('.navigation-directory-item').count()<=24);await shot('history-page-two');
 await history.getByRole('searchbox',{name:'搜索完整会话历史',exact:true}).fill('整理安装包发布说明');await page.waitForTimeout(260);await history.getByRole('button',{name:/整理安装包发布说明/}).waitFor();assert.equal(await history.locator('.navigation-directory-item').count(),1);await history.getByRole('button',{name:/整理安装包发布说明/}).click();await message.waitFor();assert.equal(await history.count(),0);
 await shot('history-return');checks.push('full-project-history-page-replacement-search-and-original-session-open');
 for(const width of [1280,760,360]){
  await page.setViewportSize({width,height:760});await rail.getByRole('button',{name:'更多入口',exact:true}).click();
  const names=await page.getByRole('menuitem',{name:'协作任务',exact:true}).boundingBox();assert.ok(names.x>=0&&names.x+names.width<=width);await shot('pins-'+width);await page.keyboard.press('Escape');
  assert.equal(await page.evaluate(()=>document.documentElement.scrollWidth>innerWidth),false);matrix.push({width,overflow:false});
 }
 checks.push('more-menu-and-pin-actions-fit-desktop-and-narrow-windows');
 await page.setViewportSize({width:360,height:760});await page.getByRole('button',{name:'主导航',exact:true}).click();
 await searchProjects();const smallDirectory=page.getByRole('dialog',{name:'全部项目',exact:true});await smallDirectory.waitFor();
 const narrowBox=await smallDirectory.boundingBox();assert.ok(narrowBox.x>=0&&narrowBox.x+narrowBox.width<=360);await shot('project-directory-360');await page.keyboard.press('Escape');await page.keyboard.press('Escape');

 await page.setViewportSize({width:360,height:520});
 await page.getByRole('button',{name:'更多入口',exact:true}).click();
 for(const label of ['最近工作','协作任务','交付物','微信','项目','市场','开发工作区']) {
   const pin=page.getByRole('menuitemcheckbox',{name:'固定'+label+'到导航栏',exact:true});if(await pin.count())await pin.click();
 }
 await page.keyboard.press('Escape');
 const more=await rail.getByRole('button',{name:'更多入口',exact:true}).boundingBox(),settings=await rail.getByRole('button',{name:'设置',exact:true}).boundingBox();
 assert.ok(more.y+more.height<settings.y && settings.y+settings.height<=520);
 await rail.getByRole('button',{name:'更多入口',exact:true}).click();await page.getByRole('menuitem',{name:'协作任务',exact:true}).scrollIntoViewIfNeeded();await shot('all-pins-minimum-height');await page.keyboard.press('Escape');
 checks.push('all-business-pins-scroll-without-hiding-more-settings-or-account');

 const failure=await browser.newContext({viewport:{width:1280,height:820}}),failed=await failure.newPage();await failed.goto(url,{timeout:120000});await failed.getByRole('textbox',{name:'消息',exact:true}).waitFor();
 await failed.evaluate(()=>{Storage.prototype.setItem=()=>{throw Error('fixture storage unavailable')}});await failed.getByRole('button',{name:'更多入口',exact:true}).click();await failed.getByRole('menuitemcheckbox',{name:'从导航栏移除能力与工具',exact:true}).click();await failed.getByRole('status').filter({hasText:'暂时无法保存'}).waitFor();assert.equal(await failed.getByRole('complementary',{name:'全局导航',exact:true}).getByRole('button',{name:'能力与工具',exact:true}).count(),0);await failure.close();checks.push('storage-failure-keeps-current-pins-and-displays-retryable-feedback');
 assert.deepEqual(errors,[]);assert.deepEqual(hashes(),before);writeFileSync(resolve(runtime.directory,'result.json'),JSON.stringify({kind:'real-components-fixture-backend',checks,matrix,inputs:before,errors},null,2));console.log(JSON.stringify({passed:true,groups:checks.length,evidence:runtime.directory}));
}catch(error){await shot('failure').catch(()=>{});writeFileSync(resolve(runtime.directory,'failure.json'),JSON.stringify({message:String(error),checks,errors},null,2));throw error;}
finally{await browser.close();await server.close();}
