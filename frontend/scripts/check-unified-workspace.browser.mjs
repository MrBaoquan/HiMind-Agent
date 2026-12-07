import assert from 'node:assert/strict';
import {readFileSync,writeFileSync} from 'node:fs';
import {createHash} from 'node:crypto';
import {dirname,resolve} from 'node:path';
import {fileURLToPath} from 'node:url';
import {createServer} from 'vite';
import react from '@vitejs/plugin-react';
import {chromium} from 'playwright';
import {createRuntime} from './remediation/service-ui-runtime.mjs';
const root=resolve(dirname(fileURLToPath(import.meta.url)),'..'),runtime=createRuntime('unified-workspace',{shortTemporary:true});
const inputs=['src/components/Shell.tsx','src/components/GlobalNavigationRail.tsx','src/components/SecondarySidebarContext.tsx','src/components/SecondaryWorkspace.css','src/components/WorkflowSplitView.tsx','src/components/RetainedRegionPages.tsx','src/components/PluginApplicationIcon.ts','src/components/useNavigationPreference.ts','src/pages/PluginApplicationsPage.tsx','src/pluginApplicationPreferences.ts','src/pages/WorkflowsPage.tsx','src/pages/SchedulesPage.tsx','src/navigation.ts','src/navigationPreferences.ts','src/main.tsx','scripts/fixtures/desktop-ui.fixture.tsx','scripts/check-unified-workspace.browser.mjs'];
inputs.push(...["src/components/SecondarySidebarContext.tsx","src/components/SecondaryWorkspace.css","src/components/RetainedRegionPages.tsx","src/components/PluginApplicationIcon.ts","src/components/WorkflowSplitView.tsx","src/pages/PluginApplicationsPage.tsx","src/pluginApplicationPreferences.ts","src/navigation.ts","src/pages/WorkflowsPage.tsx","src/pages/SchedulesPage.tsx","src/pages/ScheduleAuthorizationPanel.tsx","src/work/viewContext.ts"].filter(path => !inputs.includes(path)));
inputs.push('src/components/useModalFocus.ts','src/components/PluginApplicationMark.tsx','src/components/PluginApplicationMenu.tsx','src/data/quickAccess.ts');
const hashes=()=>Object.fromEntries(inputs.map(path=>[path,createHash('sha256').update(readFileSync(resolve(root,path))).digest('hex')]));
const before=hashes(),checks=[],geometry=[],errors=[];
const server=await createServer({root,configFile:false,cacheDir:runtime.cache,plugins:[react()],server:{host:'127.0.0.1',port:0,hmr:false}});await server.listen();
const browser=await chromium.launch({headless:true,channel:'msedge'}),context=await browser.newContext({viewport:{width:1280,height:820},reducedMotion:'reduce'}),page=await context.newPage();
page.setDefaultTimeout(12000);page.on('pageerror',e=>errors.push(e.message));
const url='http://127.0.0.1:'+server.httpServer.address().port+'/scripts/fixtures/desktop-ui.html?product-preview&page=workflows&theme-overlays';
const rail=()=>page.getByRole('complementary',{name:'全局导航',exact:true}),sidebar=()=>page.locator('#shell-sidebar');
const goto=async label=>{await rail().getByRole('button',{name:label,exact:true}).click();};
const shot=name=>page.screenshot({path:resolve(runtime.directory,name+'.png')});
const measure=async label=>{
 const box=await page.evaluate(()=>{const rect=s=>{const n=document.querySelector(s);if(!n||!n.getClientRects().length)return null;const r=n.getBoundingClientRect();return{x:r.x,y:r.y,right:r.right,bottom:r.bottom,width:r.width,height:r.height}};return{viewport:[innerWidth,innerHeight],rail:rect('.global-navigation-rail'),sidebar:rect('#shell-sidebar'),content:rect('.main'),workflow:rect('.region-object-content'),doc:document.documentElement.scrollWidth}});
 assert.equal(box.doc,box.viewport[0]);assert.equal(box.rail.width,box.viewport[0]<=610?48:52);
 if(box.sidebar){assert.ok(Math.abs(box.sidebar.x-box.rail.right)<=1);if(box.viewport[0]>=900)assert.ok(Math.abs(box.content.x-box.sidebar.right)<=1);assert.ok(box.sidebar.right<=box.viewport[0]);}
 const divider=await page.locator('.global-navigation-rail').evaluate(n=>({width:getComputedStyle(n).borderRightWidth,color:getComputedStyle(n).borderRightColor}));assert.equal(divider.width,'1px');assert.notEqual(divider.color,'rgba(0, 0, 0, 0)');
 geometry.push({label,...box,divider});
};
try{
 await context.addInitScript(()=>{localStorage.setItem('himind.quick-access.favorites',JSON.stringify(['fixture.plugin.0:main','fixture.plugin.0:reports','fixture.plugin.1:main']));localStorage.setItem('himind.quick-access.hidden',JSON.stringify(['fixture.plugin.1:main']));});
 await page.goto(url,{timeout:120000,waitUntil:'domcontentloaded'});await sidebar().locator('.workflow-list-item').first().waitFor();
 await page.waitForFunction(()=>localStorage.getItem('himind.plugin-applications.pins.v1')==='["fixture.plugin.0"]');
 assert.equal(await page.locator('.quick-access-bar,.quick-access-dialog').count(),0);assert.equal(await page.getByRole('button',{name:'打开全部工具并搜索',exact:true}).count(),0);
 await rail().getByRole('button',{name:'插件 0',exact:true}).click();assert.deepEqual(await page.evaluate(()=>JSON.parse(sessionStorage.getItem('fixture-opened-plugin'))),{plugin:'fixture.plugin.0',view:'reports'});
 checks.push('legacy-favorites-migrate-once-excluding-hidden-and-direct-pin-opens-existing-plugin-destination');
 await measure('workflow-desktop');await shot('workflow-desktop');
 assert.equal(await page.locator('.main .workflow-list-panel').count(),0);
 await page.getByRole('button',{name:'管理方案',exact:true}).click();const manager=page.locator('dialog.workflow-preset-manager');await manager.waitFor();
 await manager.locator('.workflow-preset-manager-pick').filter({hasText:'已有启动方案'}).click();await manager.getByRole('textbox',{name:'方案名称',exact:true}).fill('未保存的工作流方案');
 await page.evaluate(()=>window.dispatchEvent(new CustomEvent('fixture-navigate',{detail:'schedules'})));await sidebar().locator('.schedule-list-item').first().waitFor();assert.equal(await manager.count(),0);
 await goto('工作流');await manager.waitFor();assert.equal(await manager.getByRole('textbox',{name:'方案名称',exact:true}).inputValue(),'未保存的工作流方案');await page.keyboard.press('Escape');
 checks.push('workflow-modal-draft-survives-navigation-without-leaking-native-top-layer');
 await sidebar().getByRole('tab',{name:/运行记录/}).click();await sidebar().locator('.workflow-run-list > button').first().click();await page.locator('.retained-region-host:not([hidden]) .workflow-detail-panel').waitFor();
 await goto('定时任务');await sidebar().locator('.schedule-list-item').first().waitFor();await measure('schedule-desktop');await shot('schedule-desktop');
 await sidebar().getByRole('button',{name:'新建定时计划',exact:true}).click();await page.getByRole('button',{name:'取消',exact:true}).first().waitFor();
 const name=page.getByPlaceholder('例如：自媒体创作日报',{exact:true});
 await name.fill('未保存的定时草稿');await goto('工作流');await sidebar().locator('.workflow-run-list > button').first().waitFor();await goto('定时任务');assert.equal(await name.inputValue(),'未保存的定时草稿');
 checks.push('workflow-and-schedule-lists-use-shell-slot-and-switching-preserves-run-view-and-unsaved-schedule');
 await page.getByRole('button',{name:'主导航',exact:true}).click();assert.equal(await sidebar().isVisible(),false);await goto('工作流');assert.equal(await sidebar().isVisible(),true);await goto('定时任务');assert.equal(await sidebar().isVisible(),false);await page.getByRole('button',{name:'主导航',exact:true}).click();
 checks.push('sidebar-collapse-is-independent-per-region');
 await goto('插件应用');await sidebar().getByRole('searchbox',{name:'搜索插件应用',exact:true}).waitFor();
 assert.equal(await sidebar().locator('[data-plugin-application="fixture.plugin.0"]').count(),1);
 await sidebar().locator('[data-plugin-application="fixture.plugin.0"] > button').first().press('Shift+F10');
 await page.getByRole('menuitem',{name:'默认视图',exact:true}).click();
 await page.getByRole('menuitem',{name:'只读明细',exact:true}).click();
 await rail().getByRole('button',{name:'插件 0',exact:true}).click();
 await page.waitForFunction(()=>JSON.parse(sessionStorage.getItem('fixture-opened-plugin'))?.view==='details');
 checks.push('application-single-row-explicit-default-overrides-declared-primary-including-secondary-view');
 await sidebar().getByRole('searchbox',{name:'搜索插件应用',exact:true}).fill('交付检查');await sidebar().locator('[data-plugin-application="fixture.plugin.1"] > button').first().click();
 await page.getByRole('button',{name:'固定到导航栏',exact:true}).click();await rail().getByRole('button',{name:'插件 1',exact:true}).waitFor();
 await rail().getByRole('button',{name:'插件 1',exact:true}).press('Shift+F10');await page.getByRole('menuitem',{name:'从导航栏移除',exact:true}).click();
 assert.equal(await rail().getByRole('button',{name:'插件 1',exact:true}).count(),0);assert.equal(await sidebar().locator('[data-plugin-application="fixture.plugin.1"]').count(),1);
 await page.getByRole('button',{name:'打开应用',exact:true}).click();await page.waitForFunction(()=>JSON.parse(sessionStorage.getItem('fixture-opened-plugin'))?.plugin==='fixture.plugin.1');assert.deepEqual(await page.evaluate(()=>JSON.parse(sessionStorage.getItem('fixture-opened-plugin'))),{plugin:'fixture.plugin.1',view:'main'});
 const previousUsage=await page.evaluate(()=>localStorage.getItem('himind.quick-access.usage'));await page.evaluate(()=>sessionStorage.setItem('fixture-plugin-open-fails','true'));
 await page.getByRole('button',{name:'打开应用',exact:true}).click();await page.getByRole('status').filter({hasText:'应用未打开，请重试。'}).waitFor();assert.equal(await page.evaluate(()=>localStorage.getItem('himind.quick-access.usage')),previousUsage);await page.evaluate(()=>sessionStorage.removeItem('fixture-plugin-open-fails'));
 checks.push('failed-plugin-open-keeps-retry-and-does-not-record-successful-usage');
 await goto('工作流');await goto('插件应用');assert.equal(await sidebar().getByRole('searchbox',{name:'搜索插件应用',exact:true}).inputValue(),'交付检查');await shot('plugin-applications-desktop');await measure('plugin-desktop');
 checks.push('plugin-search-selection-open-and-pin-removal-keep-application-accessible');
 await sidebar().getByRole('searchbox',{name:'搜索插件应用',exact:true}).fill('no-match');await sidebar().getByText('没有匹配的应用',{exact:true}).waitFor();await sidebar().getByRole('searchbox',{name:'搜索插件应用',exact:true}).fill('');
 await page.reload({timeout:120000});await sidebar().locator('.workflow-list-item').first().waitFor();
 assert.equal(await rail().getByRole('button',{name:'插件 1',exact:true}).count(),0);assert.equal(await rail().getByRole('button',{name:'插件 0',exact:true}).count(),1);
 checks.push('explicit-pin-removal-survives-reload-without-remigrating-legacy-favorites');
 for(const width of [1024,900,760,420,360,320]){
  await page.setViewportSize({width,height:760});
  for(const label of ['工作流','定时任务','插件应用']){
   await goto(label);if(width<900){assert.equal(await sidebar().isVisible(),false);await page.getByRole('button',{name:'主导航',exact:true}).click();await sidebar().waitFor({state:'visible'});}
   await measure(label+'-'+width);if(width===360)await shot(label+'-360');
   if(width===360&&label==='插件应用'){
    const row=sidebar().locator('[data-plugin-application="fixture.plugin.0"] > button').first();await row.press('Shift+F10');await page.getByRole('menuitem',{name:'打开应用',exact:true}).waitFor();await page.keyboard.press('Escape');assert.equal(await sidebar().isVisible(),true);assert.equal(await row.evaluate(n=>n===document.activeElement),true);
   }
   if(width<900){await page.keyboard.press('Escape');assert.equal(await sidebar().isVisible(),false);assert.equal(await page.getByRole('button',{name:'主导航',exact:true}).evaluate(n=>n===document.activeElement),true);if(width===360)await shot(label+'-content-360');}
  }
 }
 checks.push('shared-width-and-drawer-geometry-across-six-window-widths-with-escape-focus-return');
 await page.setViewportSize({width:1280,height:820});
 for(const styleId of ['himind','graphite','paper'])for(const colorMode of ['light','dark']){
  await page.evaluate(async value=>(await import('/src/appearance/store.ts')).updateAppearance(value),{styleId,colorMode});
  await goto('工作流');await sidebar().locator('.workflow-list-item').first().waitFor();await measure(styleId+'-'+colorMode);await shot('workspace-'+styleId+'-'+colorMode);
 }
 checks.push('three-visual-styles-in-both-color-modes-share-layout');
 const other=await context.newPage();await other.goto(url,{timeout:120000});await other.locator('#shell-sidebar .workflow-list-item').first().waitFor();
 await goto('插件应用');await sidebar().locator('[data-plugin-application="fixture.plugin.1"] > button').first().click();await page.getByRole('button',{name:'固定到导航栏',exact:true}).click();await other.getByRole('complementary',{name:'全局导航',exact:true}).getByRole('button',{name:'插件 1',exact:true}).waitFor();await other.close();
 checks.push('plugin-pins-synchronize-across-windows');
 await page.setViewportSize({width:360,height:520});
 await page.evaluate(async()=>{const {PLUGIN_APP_PINS_KEY}=await import('/src/pluginApplicationPreferences.ts');localStorage.setItem(PLUGIN_APP_PINS_KEY,JSON.stringify(Array.from({length:12},(_,i)=>'fixture.plugin.'+i+':main')));window.dispatchEvent(new CustomEvent('himind:navigation-preference',{detail:PLUGIN_APP_PINS_KEY}));});
 await rail().getByRole('button',{name:'插件 11',exact:true}).waitFor();
 const glyphs=await rail().locator('.global-rail-plugin-pins > button').evaluateAll(nodes=>nodes.map(node=>node.firstElementChild.outerHTML));assert.equal(new Set(glyphs).size,12);
 const reserved=await rail().locator('.main-more-menu > button,.main-settings-entry,.sidebar-account').evaluateAll(nodes=>nodes.map(n=>{const r=n.getBoundingClientRect();return{top:r.top,bottom:r.bottom}}));assert.ok(reserved.every(r=>r.top>=0&&r.bottom<=520));
 await rail().getByRole('button',{name:'更多入口',exact:true}).click();await rail().getByRole('group',{name:'固定应用',exact:true}).getByRole('menuitem',{name:'插件 11',exact:true}).click();await page.waitForFunction(()=>JSON.parse(sessionStorage.getItem('fixture-opened-plugin'))?.plugin==='fixture.plugin.11');assert.equal(await page.evaluate(()=>JSON.parse(sessionStorage.getItem('fixture-opened-plugin')).plugin),'fixture.plugin.11');await shot('many-plugin-pins-360');
 checks.push('many-plugin-pins-scroll-and-keep-more-settings-account-visible');
 const empty=await browser.newPage({viewport:{width:1024,height:760}});await empty.goto(url.replace('page=workflows','page=plugin-apps')+'&plugin-app-count=0',{timeout:120000});await empty.getByText('暂无插件应用',{exact:true}).waitFor();assert.equal(await empty.getByRole('button',{name:'打开应用',exact:true}).count(),0);await empty.close();
 checks.push('empty-plugin-catalog-has-no-fake-open-action');
 assert.deepEqual(errors,[]);assert.deepEqual(hashes(),before);writeFileSync(resolve(runtime.directory,'result.json'),JSON.stringify({kind:'real-components-fixture-backend',checks,geometry,errors,inputs:before},null,2));console.log(JSON.stringify({passed:true,groups:checks.length,layouts:geometry.length,evidence:runtime.directory}));
}catch(error){await shot('failure').catch(()=>{});writeFileSync(resolve(runtime.directory,'failure.json'),JSON.stringify({error:String(error),checks,geometry,errors},null,2));throw error;}finally{await browser.close();await server.close();}
