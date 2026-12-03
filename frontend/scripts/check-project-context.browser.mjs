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
const runtime = createRuntime('project-context', { shortTemporary: true });
const inputs = ['src/pages/BuiltinAiProjectConversations.tsx','src/pages/BuiltinAiProjectConversations.css',
  'src/pages/WorkspaceConversationPanel.tsx','src/pages/WorkspaceConversationPanel.css','src/pages/ConversationHeaderContext.tsx',
  'src/components/Shell.tsx','src/components/ConversationShell.css','src/pages/WorkspaceRegistryPage.tsx',
  'scripts/fixtures/workspace-conversation.tsx','scripts/check-project-context.browser.mjs'];
inputs.push(...["src/components/SecondarySidebarContext.tsx","src/components/SecondaryWorkspace.css","src/components/RetainedRegionPages.tsx","src/components/PluginApplicationIcon.ts","src/components/WorkflowSplitView.tsx","src/pages/PluginApplicationsPage.tsx","src/pluginApplicationPreferences.ts","src/navigation.ts","src/pages/WorkflowsPage.tsx","src/pages/SchedulesPage.tsx","src/pages/ScheduleAuthorizationPanel.tsx","src/work/viewContext.ts"].filter(path => !inputs.includes(path)));
inputs.push('src/components/useModalFocus.ts');
const hashes = () => Object.fromEntries(inputs.map(path => [path, createHash('sha256').update(readFileSync(resolve(root,path))).digest('hex')]));
const before = hashes(), checks = [], geometry = [], errors = [];
const server = await createServer({root,configFile:false,cacheDir:runtime.cache,plugins:[react()],server:{host:'127.0.0.1',port:0,hmr:false}});
await server.listen();
const browser = await chromium.launch({headless:true,channel:'msedge'});
const context = await browser.newContext({viewport:{width:1280,height:820},reducedMotion:'reduce'});
const page = await context.newPage(); page.setDefaultTimeout(12000); page.on('pageerror', e => errors.push(e.message));
const origin = 'http://127.0.0.1:' + server.httpServer.address().port;
const url = origin + '/scripts/fixtures/conversation-entry.html?shell-entry&workspace-preview&workspace-entry&section-preview&craft-projects=50';
const trigger = () => page.getByRole('button',{name:'项目与目录',exact:true});
const panel = () => page.getByRole('region',{name:'项目与目录',exact:true});
const message = () => page.getByRole('textbox',{name:'消息',exact:true});
const sidebar = page.locator('#shell-sidebar');
const open = async () => { await trigger().click(); await panel().waitFor(); };
const shot = name => page.screenshot({path:resolve(runtime.directory,name + '.png')});
const measure = async label => {
  await page.waitForFunction(() => {
    const n = document.querySelector('.conversation-header-context-panel');
    if (!n) return false;
    const r = n.getBoundingClientRect();
    return r.x >= 0 && r.right <= innerWidth && r.bottom <= innerHeight;
  });
  const result = await panel().evaluate(n => {
    const r = n.getBoundingClientRect(), style = getComputedStyle(n);
    return {x:r.x,y:r.y,width:r.width,height:r.height,right:r.right,bottom:r.bottom,viewport:[innerWidth,innerHeight],
      scrollWidth:n.scrollWidth,clientWidth:n.clientWidth,radius:style.borderRadius,
      actions:[...n.querySelectorAll('.conversation-context-action')].map(button => {
        const r = button.getBoundingClientRect(), s = getComputedStyle(button);
        return {label:button.textContent,height:r.height,left:r.left,right:r.right,border:s.borderWidth};
      })};
  });
  assert.ok(result.x >= 0 && result.right <= result.viewport[0] && result.bottom <= result.viewport[1], JSON.stringify(result));
  assert.equal(result.scrollWidth,result.clientWidth);
  assert.ok(result.actions.every(a => a.border === '0px' && a.height >= 34 && a.left >= result.x && a.right <= result.right));
  assert.equal(await page.evaluate(() => document.documentElement.scrollWidth > innerWidth),false);
  geometry.push({label,...result});
};
try {
  await page.goto(url,{timeout:120000,waitUntil:'domcontentloaded'});
  await page.getByRole('complementary',{name:'全局导航',exact:true}).getByRole('button',{name:'对话',exact:true}).click(); await message().waitFor();
  await sidebar.locator('[data-session-row="managed:workspace-preview"]').first().click();
  await message().fill('项目浮层关闭后保留的草稿');
  assert.equal(await sidebar.getByRole('button',{name:/外部.*历史/}).count(),0);
  assert.equal(await sidebar.locator('.workspace-conversations-list-footer').count(),0);
  assert.equal(await page.evaluate(() => sessionStorage.getItem('fixture-external-history-read')),null);
  await sidebar.screenshot({path:resolve(runtime.directory,'sidebar-without-external-history.png')});
  checks.push('sidebar-has-no-orphan-history-entry-or-empty-footer-and-does-not-read-external-history');

  await trigger().focus(); await page.keyboard.press('Enter'); await panel().waitFor();
  assert.equal(await panel().getByRole('combobox',{name:'项目',exact:true}).evaluate(n => n === document.activeElement),true);
  assert.equal(await panel().getByRole('combobox',{name:'对话目录',exact:true}).count(),0);
  assert.equal(await panel().locator('.workspace-conversation-directory-label').getAttribute('title'),'C:/fixture/dashboard-web');
  await measure('desktop-session'); await shot('project-context-light');
  await page.keyboard.press('Tab');
  assert.equal(await panel().getByRole('button',{name:'打开文件夹',exact:true}).evaluate(n => n === document.activeElement),true);
  await page.keyboard.press('Escape');
  assert.equal(await trigger().evaluate(n => n === document.activeElement),true);
  assert.equal(await message().inputValue(),'项目浮层关闭后保留的草稿');
  checks.push('session-directory-is-readonly-with-full-path-and-keyboard-focus-restores-draft');

  await open(); await panel().getByRole('switch',{name:'包含子项目会话',exact:true}).click();
  await message().waitFor(); await open();
  assert.equal(await panel().getByRole('switch',{name:'包含子项目会话',exact:true}).isChecked(),true);
  const calls = await page.evaluate(() => JSON.parse(sessionStorage.getItem('fixture-directory-reads') || '[]'));
  assert.ok(calls.some(call => call.project_id === 'fixture-project' && call.include_children === true));
  await panel().getByRole('switch',{name:'包含子项目会话',exact:true}).click(); await message().waitFor();
  checks.push('descendant-scope-switch-reaches-existing-catalog-contract');

  await open(); await panel().getByRole('button',{name:'打开文件夹',exact:true}).click();
  const folder = page.getByRole('dialog',{name:'关联项目目录',exact:true}); await folder.waitFor();
  await folder.getByRole('button',{name:'取消',exact:true}).click();
  assert.equal(await page.getByRole('dialog',{name:'关联项目目录',exact:true}).count(),0);
  if (await panel().count()) await page.keyboard.press('Escape');
  await open();
  await panel().getByRole('button',{name:'管理项目',exact:true}).click();
  await page.getByRole('navigation',{name:'项目内容',exact:true}).waitFor();
  assert.equal(await sidebar.isVisible(),false);
  assert.equal(await panel().count(),0);
  await page.getByRole('button',{name:'外部会话历史',exact:true}).click();
  await page.waitForFunction(() => sessionStorage.getItem('fixture-external-history-read') === 'true');
  await page.getByRole('complementary',{name:'全局导航',exact:true}).getByRole('button',{name:'对话',exact:true}).click();
  await message().waitFor();
  checks.push('open-folder-cancel-and-project-management-external-history-remain-reachable');

  for (const styleId of ['himind','graphite','paper']) for (const colorMode of ['light','dark']) {
    await page.evaluate(async value => (await import('/src/appearance/store.ts')).updateAppearance(value),{styleId,colorMode,density:'comfortable'});
    await open(); await measure(styleId + '-' + colorMode); await shot('project-context-' + styleId + '-' + colorMode); await page.keyboard.press('Escape');
  }
  checks.push('all-three-styles-and-both-color-modes-retain-compact-unbordered-actions');

  await page.evaluate(() => localStorage.clear());
  await page.goto(url + '&context-stress',{timeout:120000});
  await page.getByRole('complementary',{name:'全局导航',exact:true}).getByRole('button',{name:'对话',exact:true}).click(); await message().waitFor();
  await sidebar.locator('[data-session-row="managed:workspace-preview"]').first().click();
  for (const width of [1024,760,360,320]) {
    await page.setViewportSize({width,height:760}); await open(); await measure('long-content-' + width);
    const title = await panel().getByRole('combobox',{name:'项目',exact:true}).getAttribute('title');
    assert.ok(title.includes('需要完整保留的长项目名称'));
    await shot('project-context-long-' + width); await page.keyboard.press('Escape');
  }
  checks.push('long-project-and-path-fit-desktop-and-narrow-windows-with-full-title-available');

  await page.setViewportSize({width:1280,height:820});
  await sidebar.getByRole('button',{name:'新对话',exact:true}).click(); await message().waitFor(); await message().fill('选择目录时保留草稿');
  await open(); const directories = panel().getByRole('combobox',{name:'对话目录',exact:true});
  await directories.selectOption('C:/工作区/跨团队交付/另一个工作目录');
  assert.equal(await directories.inputValue(),'C:/工作区/跨团队交付/另一个工作目录');
  await measure('draft-directory'); await shot('project-context-draft'); await page.keyboard.press('Escape');
  await open(); assert.equal(await directories.inputValue(),'C:/工作区/跨团队交付/另一个工作目录'); await page.keyboard.press('Escape');
  await open(); await directories.selectOption('C:/工作区/跨团队交付/版本管理/包含很长名称的子目录/dashboard-web'); await page.keyboard.press('Escape');
  assert.equal(await message().inputValue(),'选择目录时保留草稿');
  checks.push('draft-directory-selection-persists-without-changing-session-workspace');

  await open(); await panel().getByRole('combobox',{name:'项目',exact:true}).selectOption('section-child');
  await message().waitFor(); await open();
  assert.equal(await panel().getByRole('combobox',{name:'项目',exact:true}).inputValue(),'section-child');
  assert.equal(await panel().getByRole('switch',{name:'包含子项目会话',exact:true}).count(),0);
  await page.keyboard.press('Escape');
  checks.push('project-switch-retains-target-and-leaf-project-has-no-irrelevant-scope-control');

  const touchContext = await browser.newContext({viewport:{width:360,height:760},hasTouch:true,isMobile:true});
  const touchPage = await touchContext.newPage(); touchPage.on('pageerror', e => errors.push(e.message));
  await touchPage.goto(url.replace('&workspace-entry',''),{timeout:120000});
  await touchPage.getByRole('textbox',{name:'消息',exact:true}).waitFor();
  await touchPage.getByRole('button',{name:'项目与目录',exact:true}).click();
  const touchActions = touchPage.locator('.conversation-header-context-panel .conversation-context-action');
  assert.ok((await touchActions.evaluateAll(nodes => nodes.map(n => n.getBoundingClientRect().height))).every(height => height >= 44));
  await touchPage.screenshot({path:resolve(runtime.directory,'project-context-touch.png')}); await touchContext.close();
  checks.push('touch-actions-keep-44px-targets');
  assert.deepEqual(errors,[]); assert.deepEqual(hashes(),before);
  writeFileSync(resolve(runtime.directory,'result.json'),JSON.stringify({kind:'real-components-fixture-backend',checks,geometry,errors,inputs:before},null,2));
  console.log(JSON.stringify({passed:true,groups:checks.length,layouts:geometry.length,evidence:runtime.directory}));
} catch (error) {
  await shot('failure').catch(()=>{});
  writeFileSync(resolve(runtime.directory,'failure.json'),JSON.stringify({error:String(error),checks,geometry,errors},null,2)); throw error;
} finally { await browser.close(); await server.close(); }
