import assert from 'node:assert/strict';
import { readFileSync, writeFileSync } from 'node:fs';
import { createHash } from 'node:crypto';
import { dirname, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';
import { createServer } from 'vite';
import react from '@vitejs/plugin-react';
import { chromium } from 'playwright';
import { createRuntime } from './remediation/service-ui-runtime.mjs';

const root = resolve(dirname(fileURLToPath(import.meta.url)), '..');
const runtime = createRuntime('ui-craft', { shortTemporary: true });
const inputs = ['src/components/Shell.tsx', 'src/components/GlobalNavigationRail.tsx','src/components/ContextMenuSurface.tsx', 'src/components/useNavigationPreference.ts', 'src/navigationPreferences.ts', 'src/pages/ConversationHeaderContext.tsx','src/pages/ConversationHistoryDirectory.tsx','src/components/ConversationShell.css','src/components/ConversationSidebarContext.tsx','src/components/SettingsWorkspace.css',
  'src/components/AppearancePanel.tsx','src/components/AppearancePanel.css','src/pages/WorkspaceConversationPanel.tsx',
  'src/pages/WorkspaceConversationPanel.css','src/pages/BuiltinAiProjectConversations.tsx','src/pages/ConversationProjectList.tsx',
  'src/pages/ConversationWorkspace.tsx','src/pages/ConversationWorkspace.css','src/pages/ManagedConversationReviewPanel.tsx',
  'src/pages/AiToolsPanel.tsx','src/pages/SettingsPage.tsx','src/themes/index.css','scripts/fixtures/workspace-conversation.tsx',
  'scripts/fixtures/desktop-ui.fixture.tsx','scripts/check-ui-craft.browser.mjs'];
inputs.push(...["src/components/SecondarySidebarContext.tsx","src/components/SecondaryWorkspace.css","src/components/RetainedRegionPages.tsx","src/components/PluginApplicationIcon.ts","src/components/WorkflowSplitView.tsx","src/pages/PluginApplicationsPage.tsx","src/pluginApplicationPreferences.ts","src/navigation.ts","src/pages/WorkflowsPage.tsx","src/pages/SchedulesPage.tsx","src/pages/ScheduleAuthorizationPanel.tsx","src/work/viewContext.ts"].filter(path => !inputs.includes(path)));
inputs.push('src/components/useModalFocus.ts');
const hashes = () => Object.fromEntries(inputs.map(path => [path, createHash('sha256').update(readFileSync(resolve(root,path))).digest('hex')]));
const before = hashes(), checks = [], matrix = [], errors = [];
const server = await createServer({ root, configFile:false, cacheDir:runtime.cache, plugins:[react()], server:{host:'127.0.0.1',port:0,hmr:false} });
await server.listen();
const browser = await chromium.launch({headless:true,channel:'msedge'});
const origin = 'http://127.0.0.1:' + server.httpServer.address().port;
const context = await browser.newContext({viewport:{width:1280,height:820},reducedMotion:'reduce'});
const page = await context.newPage(); page.setDefaultTimeout(15000);page.on('pageerror',e=>errors.push(e.message));
const message = page.getByRole('textbox',{name:'消息',exact:true});
const apply = async value => { await page.evaluate(async value => (await import('/src/appearance/store.ts')).updateAppearance(value),value); await page.evaluate(()=>new Promise(requestAnimationFrame)); };
const box = async selector => page.locator(selector).first().evaluate(node=>{ const r=node.getBoundingClientRect();return {x:r.x,y:r.y,width:r.width,height:r.height,bottom:r.bottom,right:r.right}; });
const noOverflow = async()=>assert.equal(await page.evaluate(()=>document.documentElement.scrollWidth>innerWidth),false);
const screenshot = name => page.screenshot({path:resolve(runtime.directory,name+'.png')});
try {
  for(const count of [24,50]) {
    await page.goto(origin+'/scripts/fixtures/conversation-entry.html?shell-entry&workspace-preview&craft-projects='+count,{timeout:120000,waitUntil:'domcontentloaded'});
    await message.waitFor();await page.locator('#shell-sidebar [data-session-row="managed:workspace-preview"]').first().waitFor();
    const list=page.locator('.conversation-history-rows');
    const sections=await list.locator(':scope > details > summary').allTextContents();assert.match(sections[0],/置顶/);assert.match(sections[1],/最近/);
    const pinnedRow=list.locator('.conversation-session-item[data-pinned="true"]').first();await page.mouse.move(0,0);assert.ok(Number(await pinnedRow.locator('.conversation-session-pin').evaluate(node=>getComputedStyle(node).opacity))<0.05,'pin action stays hidden until row hover');await pinnedRow.hover();await page.waitForTimeout(160);assert.ok(Number(await pinnedRow.locator('.conversation-session-pin').evaluate(node=>getComputedStyle(node).opacity))>0.8,'pin action appears on row hover');
    const projectCapacity = Number(await page.locator('.conversation-projects').getAttribute('data-project-capacity'));
    assert.ok(projectCapacity >= 6 && projectCapacity <= 24);
    const initialProjects=await page.locator('.conversation-project-toggle').count();
    assert.ok(initialProjects>=Math.min(count,projectCapacity)&&initialProjects<count);
    const recent=list.locator(':scope > details').filter({has:page.locator('summary').filter({hasText:'最近'})}).first();
    assert.ok(await recent.locator('[data-session-row]').count()>=5);
    if(count===50) assert.equal(await recent.locator('[data-session-row]').count(),6,'current conversation plus five recent records outside the first page');
    const g=await box('#shell-sidebar [data-session-row="managed:workspace-preview"]');const bounds=await box('.conversation-history-rows');assert.ok(g.y>=bounds.y && g.bottom<=bounds.bottom);
    const near=await recent.locator('[data-session-row]').last().boundingBox();assert.ok(near.y+near.height<=bounds.bottom);
    await page.locator('.conversation-projects > details > summary').first().press('Shift+F10');
    await page.getByRole('menuitem',{name:'搜索项目',exact:true}).click();
    const directory=page.getByRole('dialog',{name:'全部项目',exact:true});await directory.waitFor();
    assert.equal(await directory.locator('.project-directory-row').count(),Math.min(count,24));
    await page.keyboard.press('Escape');
    const visibleBeforeScroll=await page.locator('.conversation-project-toggle').count();
    await list.evaluate(node=>{node.scrollTop=node.scrollHeight;});
    await page.waitForFunction(previous=>document.querySelectorAll('.conversation-project-toggle').length>previous,visibleBeforeScroll);
    await noOverflow();await screenshot('projects-'+count);checks.push('projects-'+count+'-recent-five-current-search-and-progressive-load');
    if(count===24){
      await list.evaluate(node=>node.scrollTop=node.scrollHeight);const top=await list.evaluate(node=>node.scrollTop);
      await message.fill('UI 打磨中的草稿');await page.evaluate(()=>new Promise(requestAnimationFrame));assert.equal(await list.evaluate(node=>node.scrollTop),top);
      checks.push('typing-does-not-reset-manual-navigation-scroll');
    }
  }
  await page.evaluate(() => {
    const key='managed-conversation-browser-backend',data=JSON.parse(localStorage.getItem(key));
    data.organization['managed:workspace-preview']={...data.organization['managed:workspace-preview'],title:'超长会话标题 · '+ '长标题容纳性检查'.repeat(20)};
    localStorage.setItem(key,JSON.stringify(data));
  });
  await page.reload({timeout:120000,waitUntil:'domcontentloaded'});await message.waitFor();
  const longHeader=await box('.conversation-reading-header'),longHeading=await box('.workspace-conversation-heading');
  assert.ok(longHeading.y>=longHeader.y+6&&longHeading.bottom<=longHeader.bottom-6);await noOverflow();await screenshot('long-title');
  await page.evaluate(() => {const key='managed-conversation-browser-backend',data=JSON.parse(localStorage.getItem(key));data.organization['managed:workspace-preview'].title='发布前检查';localStorage.setItem(key,JSON.stringify(data));});
  await page.reload({timeout:120000,waitUntil:'domcontentloaded'});await message.waitFor();
  checks.push('long-title-contained-without-growing-or-overflowing-header');
  const density=[];
  const rail=page.getByRole('complementary',{name:'全局导航',exact:true});
  assert.equal((await box('.global-navigation-rail')).width,52);
  assert.equal(await rail.locator('.global-rail-core > button, .global-rail-pins > button, .main-more-menu > button').count(),6);
  assert.equal(await page.locator('#shell-sidebar .global-rail-actions, #shell-sidebar .sidebar-account, #shell-sidebar .main-settings-entry').count(),0);
  assert.equal(await rail.getByRole('button',{name:'设置',exact:true}).count(),1);
  await rail.getByRole('button',{name:'打开账号菜单',exact:true}).click();
  assert.equal(await page.getByRole('menu',{name:'账号菜单',exact:true}).getByRole('menuitem',{name:'设置',exact:true}).count(),0);
  await page.keyboard.press('Escape');assert.equal(await rail.getByRole('button',{name:'打开账号菜单',exact:true}).evaluate(node=>node===document.activeElement),true);
  await rail.getByRole('button',{name:'更多入口',exact:true}).click();
  for(const label of ['协作任务','交付物','微信']) await page.getByRole('menuitem',{name:label,exact:true}).waitFor();
  await screenshot('global-more');await page.keyboard.press('Escape');
  await page.keyboard.press('Control+Shift+3');assert.equal(await rail.getByRole('button',{name:'工作流',exact:true}).getAttribute('aria-current'),'page');
  await page.keyboard.press('Control+Shift+2');assert.equal(await rail.getByRole('button',{name:'定时任务',exact:true}).getAttribute('aria-current'),'page');
  assert.equal(await page.locator('#shell-sidebar').isVisible(),true);assert.equal(await page.locator('#shell-sidebar .conversation-main-history').isVisible(),false);
  await page.keyboard.press('Control+Shift+1');await message.waitFor();assert.equal(await rail.getByRole('button',{name:'对话',exact:true}).getAttribute('aria-current'),'page');
  checks.push('persistent-global-rail-four-destinations-named-more-single-settings-account-and-shortcuts');
  for(const styleId of ['himind','graphite','paper']) for(const colorMode of ['light','dark']) for(const d of ['compact','comfortable']) {
    await apply({styleId,colorMode,density:d});await message.fill('切换风格和密度后继续写');
    const header=await box('.conversation-reading-header'),heading=await box('.workspace-conversation-heading');
    assert.ok(heading.y-header.y>=6 && header.bottom-heading.bottom>=6,JSON.stringify({header,heading}));
    const geometry={styleId,colorMode,density:d,header,heading,newChat:await box('.main-new-conversation'),project:await box('.conversation-project-toggle'),session:await box('#shell-sidebar [data-session-row="managed:workspace-preview"]')};
    const roles=await page.locator('.conversation-project-row').first().evaluate(node=>({radius:getComputedStyle(node).borderRadius,
      expected:getComputedStyle(document.documentElement).getPropertyValue('--radius-control').trim(),
      session:getComputedStyle(document.querySelector('.conversation-session-title')).fontSize,
      body:getComputedStyle(document.documentElement).getPropertyValue('--fs-body').trim()}));
    assert.equal(roles.radius,roles.expected);assert.equal(roles.session,roles.body);
    const expected=d==='compact'?32:40;
    for(const role of ['newChat','project','session']) assert.equal(geometry[role].height,expected,role+' '+d);
    assert.equal(await page.locator('.quick-access-bar').count(),0);assert.equal(await page.getByRole('button',{name:'全局查找',exact:true}).count(),1);
    const hits=await rail.locator('nav > button, .global-rail-pins > button, .main-more-menu > button, .main-settings-entry, .sidebar-account').evaluateAll(nodes=>nodes.map(node=>{const r=node.getBoundingClientRect();return {width:r.width,height:r.height}}));
    assert.ok(hits.every(hit=>hit.width===40&&hit.height===40));
    assert.equal(header.bottom,96);assert.equal(await message.inputValue(),'切换风格和密度后继续写');await noOverflow();
    await screenshot(styleId+'-'+colorMode+'-'+d);density.push(geometry);matrix.push(geometry);
  }
  checks.push('contained-48px-header-and-real-32-40-density-in-twelve-themes');
  await page.getByRole('button',{name:'主导航',exact:true}).click();await page.getByRole('button',{name:'全局查找',exact:true}).waitFor();
  await page.getByRole('button',{name:'主导航',exact:true}).click();
  await page.locator('#shell-sidebar').getByRole('button',{name:'搜索对话',exact:true}).click();
  const directory=page.getByRole('dialog',{name:'全部会话',exact:true});await directory.waitFor();
  assert.equal(await directory.getByRole('button',{name:'已归档',exact:true}).isVisible(),true);
  await page.keyboard.press('Escape');assert.equal(await directory.count(),0);
  checks.push('session-search-consolidates-query-and-archive-filters-without-sidebar-clutter');
  await rail.getByRole('button',{name:'插件应用',exact:true}).click();
  await page.getByRole('searchbox',{name:'搜索插件应用',exact:true}).waitFor();
  await page.getByRole('button',{name:'固定到导航栏',exact:true}).click();
  assert.equal(await rail.locator('.global-rail-plugin-pins > button').count(),1);
  assert.equal(await page.locator('.quick-access-bar,.quick-access-dialog').count(),0);
  await page.getByRole('button',{name:'固定到导航栏',exact:true,pressed:true}).click();
  assert.equal(await rail.locator('.global-rail-plugin-pins > button').count(),0);
  await rail.getByRole('button',{name:'对话',exact:true}).click();await message.waitFor();
  checks.push('plugin-applications-pin-in-global-navigation-without-a-top-strip');
  for(const width of [1024,900]) {
    await apply({styleId:'paper',colorMode:'light',density:'compact'});await page.setViewportSize({width,height:760});
    await page.getByRole('button',{name:'查看变更',exact:true}).click();await page.getByRole('tab',{name:'变更',exact:true}).waitFor();
    await page.waitForFunction(width => {
      const n = document.querySelector('.conversation-result-panel');
      const modal = document.querySelector('dialog.conversation-workspace-overlay[open]');
      return n && (width === 900 ? Boolean(modal)
        : !modal && document.querySelector('#shell-sidebar')?.hidden && n.getBoundingClientRect().width >= 330);
    }, width);
    const panel=await box('.conversation-result-panel');const dialog=page.locator('dialog.conversation-workspace-overlay');
    if(width===900) {const modal=await box('dialog.conversation-workspace-overlay');assert.equal(modal.x,0);assert.equal(modal.width,900);assert.equal(await dialog.getAttribute('aria-modal'),'true');}
    else {const chat=await box('.builtin-ai-page-host.active .workspace-conversation');assert.ok(chat.width>=400);assert.ok(panel.width>=330);assert.equal(await dialog.count(),0);
      assert.equal(await page.locator('#shell-sidebar').isVisible(),false);assert.equal(await page.locator('.global-navigation-rail').isVisible(),true);}
    const surface=await page.locator('.conversation-workspace-pane').evaluate(node=>{const probe=document.createElement('i');probe.style.background='var(--color-canvas)';node.append(probe);const result=[getComputedStyle(node).backgroundColor,getComputedStyle(probe).backgroundColor];probe.remove();return result});assert.equal(surface[0],surface[1]);
    const source=await box('.conversation-workspace-change-sources');const toolbar=await box('.conversation-result-toolbar');assert.ok(source.y>=toolbar.y && source.bottom<=toolbar.bottom);
    await noOverflow();await screenshot('tools-'+width);matrix.push({width,panel,source,toolbar});
    await page.keyboard.press('Escape');await page.getByRole('button',{name:'查看变更',exact:true}).waitFor();
    if(width===1024) {
      await page.locator('#shell-sidebar').waitFor();
      assert.notEqual(await page.evaluate(()=>localStorage.getItem('himind.main-sidebar.collapsed')),'true');
    }
  }
  checks.push('tools-1024-split-900-modal-theme-and-merged-toolbar');
  await page.setViewportSize({width:1024,height:760});
  await page.getByRole('button',{name:'查看变更',exact:true}).click();
  for(const styleId of ['himind','graphite','paper']) for(const colorMode of ['light','dark']) {
    await apply({styleId,colorMode});
    const surface=await page.locator('.conversation-workspace-pane').evaluate(node=>{const probe=document.createElement('i');probe.style.background='var(--color-canvas)';node.append(probe);const colors=[getComputedStyle(node).backgroundColor,getComputedStyle(probe).backgroundColor];probe.remove();return colors});assert.equal(surface[0],surface[1]);
  }
  const picker=page.getByRole('combobox',{name:'选择变更文件',exact:true});await picker.selectOption('1');
  await page.locator('.conversation-result-scroll').getByRole('button',{name:'复制预览',exact:true}).waitFor();
  assert.equal(await picker.inputValue(),'1');
  await page.keyboard.press('Escape');
  assert.equal(await page.getByRole('button',{name:'查看变更',exact:true}).evaluate(node=>node===document.activeElement),true);
  checks.push('right-pane-six-palettes-file-switch-and-escape-return-focus');
  for(const width of [1280,360,320]){
    await page.setViewportSize({width,height:760});if(width<900)await page.getByRole('button',{name:'主导航',exact:true}).click();
    await page.getByRole('button',{name:'新对话',exact:true}).first().click();await message.waitFor();
    const welcome=await box('.workspace-conversation-welcome'),composer=await box('.workspace-conversation-composer-card');assert.ok(composer.y-welcome.bottom>=24 && composer.y-welcome.bottom<=40,JSON.stringify({width,welcome,composer}));
    const header=await box('.conversation-reading-header'),heading=await box('.workspace-conversation-heading');assert.ok(heading.y>=header.y+6&&heading.bottom<=header.bottom-6);
    assert.equal((await box('.global-navigation-rail')).width,width<611?48:52);
    await noOverflow();await screenshot('new-'+width);matrix.push({width,welcome,composer});
  }
  checks.push('new-conversation-prompt-stays-near-composer-at-desktop-and-320-360');
  await page.goto(origin+'/scripts/fixtures/desktop-ui.html?product-preview&page=settings',{timeout:120000,waitUntil:'domcontentloaded'});
  for(const size of [{width:980,height:720},{width:760,height:520}]) {
    await page.setViewportSize(size);await page.getByRole('button',{name:'外观',exact:true}).click();
    for(const styleId of ['himind','graphite','paper']){
      await apply({styleId,colorMode:'light',density:'compact'});
      const fields={};for(const role of ['theme','density']){const g=await box('[data-setting="'+role+'"]');assert.ok(g.y>=0 && g.bottom<size.height);assert.equal(g.height,64);fields[role]=g;}
      const heading=await box('.settings-page-heading');assert.ok(heading.height<=64);
      if (size.width === 980) {
        const last = page.locator('.settings-rail-nav button').last();
        await last.scrollIntoViewIfNeeded();
        assert.ok(await last.evaluate(button => {
          const box = button.getBoundingClientRect();
          const rail = button.closest('.settings-rail').getBoundingClientRect();
          return box.top >= rail.top && box.bottom <= rail.bottom + 1;
        }));
        await page.locator('.settings-rail').evaluate(rail => { rail.scrollTop = 0; });
      }
      await noOverflow();await screenshot('settings-'+size.width+'-'+styleId);matrix.push({size,styleId,heading,fields});
    }
  }
  checks.push('settings-minimum-window-mode-density-and-first-level-categories');
  await page.setViewportSize({width:980,height:720});await page.getByRole('button',{name:'操作审批',exact:true}).click();
  const options=page.locator('.approval-profile-grid button');
  assert.equal(await options.count(),2);
  assert.equal(await page.getByRole('radio',{name:/标准（默认）/}).getAttribute('aria-checked'),'true');
  const widths=await options.evaluateAll(nodes=>nodes.map(node=>node.getBoundingClientRect().width));assert.ok(Math.max(...widths)-Math.min(...widths)<1);
  assert.ok(await page.getByRole('radio',{name:/完全放行/}).count());
  await page.getByRole('radio',{name:/完全放行/}).click();
  const confirm = page.getByRole('dialog',{name:'启用完全放行'});await confirm.waitFor();
  assert.equal(await confirm.getByRole('combobox',{name:'授权时长'}).locator('option').count(),4);
  await confirm.getByRole('button',{name:'取消',exact:true}).click();
  await confirm.waitFor({state:'hidden'});
  assert.equal(await page.getByRole('radio',{name:/标准（默认）/}).getAttribute('aria-checked'),'true');
  assert.equal(await page.getByRole('radio',{name:/完全放行/}).getAttribute('aria-checked'),'false');
  await screenshot('settings-approval');checks.push('standard-and-full-access-equal-width-keep-full-access-confirmation-and-cancel');
  await page.getByRole('button',{name:'本机工具',exact:true}).click();assert.equal(await page.locator('.unity-editor-footer').isVisible(),false);await screenshot('settings-tooling');checks.push('empty-tooling-feedback-footer-collapses');
  await page.getByRole('button',{name:'工具接入',exact:true}).click();await page.locator('.ai-overview').waitFor();
  assert.ok((await box('.settings-page-heading')).height<=104);
  assert.equal(await page.locator('.ai-overview.empty').count(),1);assert.equal(await page.locator('.ai-overview-stats').count(),0);
  await page.getByRole('button',{name:'重新发现工具',exact:true}).waitFor();assert.equal(await page.locator('.ai-optional-source').count(),1);assert.equal(await page.getByRole('button',{name:'已接入',exact:true}).count(),0);
  assert.ok(await page.locator('.ai-overview time').count());await screenshot('settings-ai-empty');checks.push('neutral-empty-tools-clear-next-action-and-optional-model-source');

  for(const state of ['configured','ready','error']) {
    await page.goto(origin+'/scripts/fixtures/desktop-ui.html?product-preview&page=settings&craft-tools='+state,{timeout:120000,waitUntil:'domcontentloaded'});
    await page.getByRole('button',{name:'工具接入',exact:true}).click();
    const expected = state === 'ready' ? /1 个工具可运行/ : state === 'configured' ? /0 个工具可运行 · 1 个待验证/ : /1 个需行动/;
    await page.locator('.ai-overview-copy').filter({ hasText: expected }).waitFor();
    assert.equal(await page.locator('.ai-optional-source').count(),1);
    if (state !== 'configured') assert.equal(await page.locator('.ai-overview.'+(state==='ready'?'ready':'attention')).count(),1);
    await screenshot('settings-ai-'+state);
  }
  checks.push('configured-verified-and-invalid-tool-states-stay-distinct');
  assert.deepEqual(errors,[]);assert.deepEqual(hashes(),before);
  writeFileSync(resolve(runtime.directory,'result.json'),JSON.stringify({kind:'real-components-fixture-backend',checks,matrix,errors,inputs:before},null,2));
  console.log(JSON.stringify({passed:true,groups:checks.length,layouts:matrix.length,evidence:runtime.directory}));
}catch(error){await screenshot('failure').catch(()=>{});writeFileSync(resolve(runtime.directory,'failure.json'),JSON.stringify({message:String(error),checks,matrix,errors},null,2));throw error;}
finally{await browser.close();await server.close();}
