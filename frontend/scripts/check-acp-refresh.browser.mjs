import assert from 'node:assert/strict';
import { mkdirSync, writeFileSync } from 'node:fs';
import { dirname, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';
import { createServer } from 'vite';
import react from '@vitejs/plugin-react';
import { chromium } from 'playwright';
const root=resolve(dirname(fileURLToPath(import.meta.url)),'..');
const evidence=process.env.ACP_REFRESH_EVIDENCE || resolve(root,'../target/acp-refresh-browser');
mkdirSync(evidence,{recursive:true});
const server=await createServer({root,configFile:false,cacheDir:resolve(evidence,'vite-cache'),plugins:[react(),{
  name:'acp-refresh-app-fixture',configureServer(vite){vite.middlewares.use('/__acp_refresh',async(_req,res)=>{
    res.setHeader('Content-Type','text/html');res.end(await vite.transformIndexHtml('/__acp_refresh','<!doctype html><html lang="zh"><body><div id="root"></div><script type="module" src="/scripts/fixtures/acp-refresh.ts"></script></body></html>'));
  });},
}],server:{host:'127.0.0.1',port:0}});
await server.listen();
const browser=await chromium.launch({headless:true,...(process.env.CHROMIUM_EXECUTABLE?{executablePath:process.env.CHROMIUM_EXECUTABLE}:{})});
const cases=[],errors=[];let activePage;
try{
 for(const kind of ['create','edit','disable','enable','remove','failed-old-read','failed-mutation']){
  const page=await browser.newPage({viewport:{width:1280,height:820}});activePage=page;page.setDefaultTimeout(5000);
  page.on('pageerror',e=>errors.push(e.message));
  await page.goto(`http://127.0.0.1:${server.httpServer.address().port}/__acp_refresh?window=settings&panel=ai&aiTab=acp`);
  const row=page.locator('.acp-profile-row').filter({has:page.getByText('刷新示例',{exact:true})});await row.waitFor();
  // Start an ordinary page refresh, but return its pre-mutation snapshot late.
  await page.evaluate(kind=>{const f=window.acpRefreshFixture;f.holdNext=true;f.failMutation=kind==='failed-mutation';},kind);
  await page.keyboard.press('F5');await page.waitForFunction(()=>window.acpRefreshFixture.release!==null);
  const reads=await page.evaluate(()=>window.acpRefreshFixture.reads);
  if(kind==='create'){
    await page.getByRole('button',{name:'自定义客户端',exact:true}).click();
    const form=page.getByRole('region',{name:'客户端配置',exact:true});
    await form.getByRole('textbox',{name:'名称',exact:true}).fill('新增示例');await form.locator('input.acp-command-input').fill('node');
    await form.locator('summary').click();await form.getByRole('textbox',{name:/^客户端 ID/}).fill('created');
    await form.getByRole('button',{name:'保存',exact:true}).click();
  }else if(['edit','failed-old-read','failed-mutation'].includes(kind)){
    await row.getByRole('button',{name:'编辑 刷新示例',exact:true}).click();
    const form=page.getByRole('region',{name:'客户端配置',exact:true});await form.getByRole('textbox',{name:'名称',exact:true}).fill('更新示例');await form.getByRole('button',{name:'保存',exact:true}).click();
  }else if(kind==='remove'){
    await row.getByRole('button',{name:'删除 刷新示例',exact:true}).click();await page.getByRole('dialog').getByRole('button',{name:'删除',exact:true}).click();
  }else{
    if(kind==='enable'){
      // Finish the first stale read and disable normally before testing enable.
      await page.evaluate(()=>window.acpRefreshFixture.release());
      await row.getByRole('button',{name:'停用 刷新示例',exact:true}).click();await row.getByRole('button',{name:'启用 刷新示例',exact:true}).waitFor();
      await page.evaluate(()=>{window.acpRefreshFixture.holdNext=true;});await page.keyboard.press('F5');await page.waitForFunction(()=>window.acpRefreshFixture.release!==null);
    }
    await row.getByRole('button',{name:(kind==='enable'?'启用':'停用')+' 刷新示例',exact:true}).click();
  }
  await page.waitForFunction(kind=>window.acpRefreshFixture.mutations.length===(kind==='enable'?2:1),kind);
  if(kind==='failed-mutation'){
    await page.getByText('Fixture save rejected',{exact:true}).waitFor();
    await page.evaluate(()=>window.acpRefreshFixture.release());
    assert.equal(await page.getByRole('region',{name:'客户端配置',exact:true}).isVisible(),true);
    assert.equal(await row.count(),1);assert.equal(await page.evaluate(()=>window.acpRefreshFixture.reads),reads);
  }else{
    const beforeRelease=await page.evaluate(()=>({reads:window.acpRefreshFixture.reads,pending:window.acpRefreshFixture.release!==null}));assert.equal(beforeRelease.pending,true);
    await page.evaluate(fail=>window.acpRefreshFixture.release(fail),kind==='failed-old-read');
    if(kind==='remove')await page.waitForFunction(()=>document.querySelectorAll('.acp-profile-row').length===0);
    else if(kind==='create')await page.getByText('新增示例',{exact:true}).waitFor();
    else if(kind==='disable'||kind==='enable')await row.getByRole('button',{name:(kind==='disable'?'启用':'停用')+' 刷新示例',exact:true}).waitFor();
    else await page.getByText('更新示例',{exact:true}).waitFor();
    const after=await page.evaluate(()=>({reads:window.acpRefreshFixture.reads,mutations:window.acpRefreshFixture.mutations}));
    assert.equal(after.reads,beforeRelease.reads+1,'mutation must fetch the authoritative list after the stale read settles');
  }
  await page.screenshot({path:resolve(evidence,kind+'.png')});cases.push({kind,status:'passed'});await page.close();
 }
 for (const kind of ['create-pending-save', 'edit-pending-save', 'failed-save-explicit-retry']) {
  const page=await browser.newPage({viewport:{width:980,height:720}});activePage=page;page.setDefaultTimeout(5000);
  page.on('pageerror',e=>errors.push(e.message));
  await page.goto(`http://127.0.0.1:${server.httpServer.address().port}/__acp_refresh?window=settings&panel=ai&aiTab=acp`);
  const row=page.locator('.acp-profile-row').filter({has:page.getByText('刷新示例',{exact:true})});await row.waitFor();
  if(kind==='create-pending-save')await page.getByRole('button',{name:'自定义客户端',exact:true}).click();
  else await row.getByRole('button',{name:'编辑 刷新示例',exact:true}).click();
  const form=page.getByRole('region',{name:'客户端配置',exact:true});await form.getByRole('textbox',{name:'名称',exact:true}).fill('单次保存示例');
  await form.locator('input.acp-command-input').fill('node');
  await page.evaluate(()=>{window.acpRefreshFixture.holdSave=true;});
  // Two activations before React can commit a disabled state must still send once.
  await form.getByRole('button',{name:'保存',exact:true}).evaluate(el=>{el.click();el.click();});
  await page.waitForFunction(()=>window.acpRefreshFixture.releaseSave!==null);
  assert.equal(await page.evaluate(()=>window.acpRefreshFixture.mutations.filter(x=>x==='save').length),1,'An in-flight save must not submit twice');
  assert.equal(await form.getAttribute('aria-busy'),'true');
  assert(await form.getByRole('button',{name:'保存中…',exact:true}).isDisabled());
  assert(await form.getByRole('button',{name:'取消',exact:true}).isDisabled());
  assert(await form.getByRole('button',{name:'关闭编辑器',exact:true}).isDisabled());
  assert(await form.getByRole('textbox',{name:'名称',exact:true}).isDisabled());
  assert(await page.getByRole('button',{name:'自定义客户端',exact:true}).isDisabled());
  await form.getByRole('button',{name:'取消',exact:true}).evaluate(el=>el.click());assert(await form.isVisible());
  await page.screenshot({path:resolve(evidence,kind+'-pending.png')});
  if(kind==='failed-save-explicit-retry') {
   await page.evaluate(()=>window.acpRefreshFixture.releaseSave(true));
   await form.getByText('Fixture delayed save rejected',{exact:true}).waitFor();
   assert.equal(await form.getByRole('textbox',{name:'名称',exact:true}).inputValue(),'单次保存示例');
   assert.equal(await form.getByRole('button',{name:'保存',exact:true}).isEnabled(),true);
   assert.equal(await page.evaluate(()=>window.acpRefreshFixture.mutations.filter(x=>x==='save').length),1,'Failure must not retry automatically');
   await page.evaluate(()=>{window.acpRefreshFixture.holdSave=false;});await form.getByRole('button',{name:'保存',exact:true}).click();
   await form.waitFor({state:'hidden'});assert.equal(await page.evaluate(()=>window.acpRefreshFixture.mutations.filter(x=>x==='save').length),2,'One explicit retry only');
  } else {await page.evaluate(()=>window.acpRefreshFixture.releaseSave());await form.waitFor({state:'hidden'});}
  await page.getByText('单次保存示例',{exact:true}).waitFor();cases.push({kind,status:'passed'});await page.close();
 }
 assert.deepEqual(errors,[]);writeFileSync(resolve(evidence,'result.json'),JSON.stringify({kind:'full-production-App-with-mocked-native-boundary',cases,errors,models:0,installed:false},null,2));console.log(`ACP refresh and save passed: ${cases.length} cases`);
}catch(e){
 const observed=activePage&&!activePage.isClosed()?await activePage.evaluate(()=>({reads:window.acpRefreshFixture.reads,mutations:window.acpRefreshFixture.mutations,profiles:window.acpRefreshFixture.profiles,visibleRows:[...document.querySelectorAll('.acp-profile-row')].map(e=>e.textContent)})):null;
 if(activePage&&!activePage.isClosed())await activePage.screenshot({path:resolve(evidence,'failure.png')});
 writeFileSync(resolve(evidence,'failure.json'),JSON.stringify({cases,errors,observed,error:String(e),stack:e.stack},null,2));throw e;
}
finally{await browser.close();await server.close();}
