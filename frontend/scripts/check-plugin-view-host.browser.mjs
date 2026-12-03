// Real React controls and injected SDK; native migration is covered by the separate probe.
import assert from 'node:assert/strict';
import {readFileSync,writeFileSync} from 'node:fs';
import {resolve,dirname} from 'node:path';
import {fileURLToPath} from 'node:url';
import {createServer} from 'vite';
import react from '@vitejs/plugin-react';
import {chromium} from 'playwright';
import {createRuntime} from './remediation/service-ui-runtime.mjs';
const root=resolve(dirname(fileURLToPath(import.meta.url)),'..'),runtime=createRuntime('plugin-host',{shortTemporary:true});
const server=await createServer({root,configFile:false,cacheDir:runtime.cache,plugins:[react()],server:{host:'127.0.0.1',port:0,hmr:false}});await server.listen();
const browser=await chromium.launch({headless:true,channel:'msedge'}),page=await browser.newPage({viewport:{width:1024,height:760},reducedMotion:'reduce'}),errors=[],checks=[],geometry=[];
page.on('pageerror',error=>errors.push(error.message));
const expectPlace=async visible=>{await page.waitForFunction(value=>window.__requests.some(r=>r.action==='place'&&!!r.bounds===value),visible);};
try{
 await page.goto('http://127.0.0.1:'+server.httpServer.address().port+'/scripts/fixtures/plugin-view-host.html',{waitUntil:'domcontentloaded',timeout:120000});await expectPlace(true);
 const toolbar=page.getByRole('group',{name:'应用视图操作'});
 assert.deepEqual(await toolbar.locator('button').evaluateAll(nodes=>nodes.map(n=>n.textContent)),['','','']);
 assert.equal(await toolbar.getByRole('button',{name:'在独立窗口打开',exact:true}).count(),1);
 await toolbar.getByRole('button',{name:'在独立窗口打开',exact:true}).click();await toolbar.getByRole('button',{name:'收回主窗口',exact:true}).waitFor();
 await toolbar.getByRole('button',{name:'聚焦应用',exact:true}).click();await toolbar.getByRole('button',{name:'收回主窗口',exact:true}).click();await toolbar.getByRole('button',{name:'在独立窗口打开',exact:true}).waitFor();
 const calls=await page.evaluate(()=>window.__requests);assert.equal(calls.filter(r=>r.action==='reload').length,0);assert.equal(new Set(calls.map(r=>r.instance_id)).size,1);
 checks.push('icon-only-detach-attach-focus-reuses-instance-without-reload');
 await page.evaluate(()=>{window.__requests=[];});await page.getByRole('button',{name:'测试弹层'}).click();await expectPlace(false);
 await page.getByRole('button',{name:'完成',exact:true}).click();await expectPlace(true);checks.push('intersecting-main-overlay-hides-native-surface-and-restores');
 await page.evaluate(()=>{window.__requests=[];});await page.getByRole('button',{name:'切换区域'}).click();await expectPlace(false);await page.getByRole('button',{name:'切换区域'}).click();await expectPlace(true);checks.push('region-leave-hides-and-return-restores-without-close');
 for(const dark of [false,true])for(const width of [1024,360]){
  await page.setViewportSize({width,height:760});await page.evaluate(dark=>window.__setTheme(dark),dark);
  const boxes=await toolbar.locator('button').evaluateAll(nodes=>nodes.map(n=>{const r=n.getBoundingClientRect();return {x:r.x,y:r.y,width:r.width,height:r.height,right:r.right}}));
  assert.ok(boxes.every(r=>r.width>=32&&r.height>=32&&r.x>=0&&r.right<=width));
  geometry.push({dark,width,boxes});await page.screenshot({path:resolve(runtime.directory,`host-${dark?'dark':'light'}-${width}.png`)});
 }
 checks.push('light-dark-and-narrow-toolbar-geometry');
 await page.evaluate(()=>window.__dirty());await page.waitForFunction(()=>document.querySelector('[aria-label="刷新应用"]').disabled);checks.push('dirty-blocks-reload');
 await page.evaluate(()=>{window.__reject=true;});await toolbar.getByRole('button',{name:'在独立窗口打开',exact:true}).click();await page.getByRole('status').waitFor();assert.equal(await toolbar.getByRole('button',{name:'在独立窗口打开',exact:true}).isEnabled(),true);checks.push('failed-transition-keeps-source-and-allows-retry');
 await page.goto('http://127.0.0.1:'+server.httpServer.address().port+'/scripts/fixtures/plugin-view-host.html?full-shell&detached',{waitUntil:'domcontentloaded',timeout:120000});
 const rail=page.getByRole('complementary',{name:'全局导航',exact:true});
 await page.evaluate(()=>{window.__reject=true;localStorage.removeItem('himind.quick-access.usage');});
 await rail.getByRole('button',{name:'工作日志 · 工作日志',exact:true}).click();
 await page.waitForFunction(()=>Boolean(window.__pluginError));
 assert.equal(await page.evaluate(()=>window.__page),'builtin-ai');
 assert.equal(await page.evaluate(()=>localStorage.getItem('himind.quick-access.usage')),null);
 await page.evaluate(()=>{window.__reject=false;});
 checks.push('pinned-open-failure-reports-error-preserves-conversation-and-does-not-record-success');
 await rail.getByRole('button',{name:'工作日志 · 工作日志',exact:true}).click();
 await page.waitForFunction(()=>window.__requests.some(request=>request.action==='open'));
 assert.equal(await page.evaluate(()=>window.__page),'builtin-ai');
 await page.evaluate(()=>window.__fromPlugin());await page.waitForFunction(()=>window.__page==='plugin-apps');await expectPlace(true);
 await page.screenshot({path:resolve(runtime.directory,'shell-embedded.png')});
 await page.evaluate(()=>{window.__requests=[];});await rail.getByRole('button',{name:'对话',exact:true}).click();await expectPlace(false);
 assert.equal(await page.evaluate(()=>window.__requests.filter(request=>request.action==='close'||request.action==='reload').length),0);
 checks.push('real-shell-pinned-detached-focus-keeps-conversation-and-plugin-attach-activates-surface');
 assert.deepEqual(errors,[]);
 writeFileSync(resolve(runtime.directory,'result.json'),JSON.stringify({checks,geometry,errors,scope:'real React, mocked native IPC; no native business verification'},null,2));
 console.log(JSON.stringify({passed:true,groups:checks.length,evidence:runtime.directory}));
}catch(error){await page.screenshot({path:resolve(runtime.directory,'failure.png')});throw error;}finally{await browser.close();await server.close();}
