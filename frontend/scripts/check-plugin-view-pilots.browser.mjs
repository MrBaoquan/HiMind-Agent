import assert from 'node:assert/strict';
import {readFileSync,writeFileSync} from 'node:fs';
import {resolve,dirname,extname,sep} from 'node:path';
import {fileURLToPath} from 'node:url';
import {chromium} from 'playwright';
import {createRuntime} from './remediation/service-ui-runtime.mjs';
const root=resolve(dirname(fileURLToPath(import.meta.url)),'../..');
const pluginRoot=resolve(root,'../../himind-extensions-plugin-view-host/plugins');
const runtime=createRuntime('plugin-pilots',{shortTemporary:true}),checks=[],errors=[];
const shell=readFileSync(resolve(root,'integrations/plugin-view/shell.js'),'utf8'),stylesheet=readFileSync(resolve(root,'integrations/plugin-view/shell.css'),'utf8');
const browser=await chromium.launch({headless:true,channel:'msedge'});
try{
 for(const plugin of ['tech-radar','work-log','media-downloader','media-library']){
  const manifest=JSON.parse(readFileSync(resolve(pluginRoot,plugin,'plugin.json'),'utf8')),definition=manifest.contributes.views[0];
  assert.equal(definition.presentation.default,'embedded');
  const context=await browser.newContext({viewport:{width:1100,height:760},reducedMotion:'reduce'}),page=await context.newPage();
  page.on('pageerror',error=>errors.push({plugin,error:error.message}));
  await context.addInitScript(`(()=>{
    const metadata=${JSON.stringify({title:definition.title,description:manifest.description,hosted:true,icon:'',brand:''})};
    const stylesheet=${JSON.stringify(stylesheet)};
    let state={presentation:'embedded',visible:true,dirty:false,supported:['embedded','detached']};window.__requests=[];
    window.__TAURI_INTERNALS__={invoke:async(command,args)=>{
      window.__requests.push({command,...args});
      if(command==='plugin_view_self'){
        const request=args.request;if(request.action==='detach')state={...state,presentation:'detached'};
        if(request.action==='attach')state={...state,presentation:'embedded'};
        if(request.action==='dirty')state={...state,dirty:request.dirty};return {...state};
      }
      if(command==='plugin_view_window_action')return {maximized:false,focused:true};
      if(command==='invoke_plugin_view_capability'){
        if(args.capabilityId==='work-log.archive.calendar')return {year:2026,month:12,days:[],summary:{}};
        return {projects:[],entries:[],current:[],planned:[],summary:{},attention:[],focus:[]};
      }
      return {};
    }};
    ${shell}
  })();`);
  await context.route('https://plugin-pilot.test/**',route=>{
    const url=new URL(route.request().url()),file=resolve(pluginRoot,'.'+decodeURIComponent(url.pathname));
    if(!file.startsWith(pluginRoot+sep))return route.abort();
    let body;try{body=readFileSync(file);}catch{return route.abort();}
    const extension=extname(file);
    if(extension==='.html'&&plugin!=='work-log')body=body.toString().replace(/<script\b[^>]*>[\s\S]*?<\/script>/gi,'');
    if(extension==='.css')body=body.toString().replace(/\b100d?vh\b/g,token=>`var(--himind-viewport-height, ${token})`);
    return route.fulfill({body,contentType:extension==='.html'?'text/html; charset=utf-8':extension==='.css'?'text/css':extension==='.js'?'text/javascript':extension==='.svg'?'image/svg+xml':'image/png'});
  });
  await page.goto('https://plugin-pilot.test/'+plugin+'/'+definition.entry,{waitUntil:'domcontentloaded'});
  await page.evaluate(()=>{HiMindView.ready();window.__himindHostUpdate({presentation:'embedded',visible:true,dirty:false});});
  await page.waitForFunction(()=>document.querySelector('himind-plugin-shell')?.shadowRoot.querySelector('.startup').hidden);
  assert.equal(await page.evaluate(()=>document.body.getBoundingClientRect().y),0);
  assert.equal(await page.evaluate(()=>getComputedStyle(document.querySelector('himind-plugin-shell').shadowRoot.querySelector('.titlebar')).display),'none');
  await page.evaluate(()=>{window.__identity=crypto.randomUUID();window.__originalIdentity=window.__identity;window.__visibility=[];HiMindView.onVisibilityChange(value=>window.__visibility.push(value));window.__hidden=document.hidden;});
  if(plugin==='work-log'){
    await page.locator('#record').click();await page.locator('#m-title').fill('未保存的跨窗口草稿');
    await page.waitForFunction(()=>HiMindView.dirty===true);
  }
  await page.evaluate(async()=>{await HiMindView.detach();});
  await page.waitForFunction(()=>document.body.getBoundingClientRect().y===48,{},{timeout:3000});
  assert.equal(await page.evaluate(()=>document.body.getBoundingClientRect().y),48);
  const dock=page.locator('himind-plugin-shell').getByRole('button',{name:'收回主窗口',exact:true});
  assert.equal(await dock.textContent(),'');await dock.click();
  await page.waitForFunction(()=>HiMindView.presentation==='embedded');
  await page.waitForFunction(()=>document.body.getBoundingClientRect().y===0,{},{timeout:3000});
  assert.equal(await page.evaluate(()=>document.body.getBoundingClientRect().y),0);
  assert.equal(await page.evaluate(()=>window.__identity===window.__originalIdentity),true);
  if(plugin==='work-log'){
    assert.equal(await page.locator('#m-title').inputValue(),'未保存的跨窗口草稿');
    await page.locator('#m-cancel').click();await page.waitForFunction(()=>!HiMindView.dirty);
  }
  await page.evaluate(async()=>{
    await HiMindView.setDirty(true,'a');await HiMindView.setDirty(true,'b');await HiMindView.setDirty(false,'a');window.__aggregateDirty=HiMindView.dirty;await HiMindView.setDirty(false,'b');
    window.__himindHostUpdate({presentation:'embedded',visible:false,dirty:false});
    window.__himindHostUpdate({presentation:'embedded',visible:true,dirty:false});
  });
  assert.equal(await page.evaluate(()=>window.__aggregateDirty),true);
  assert.equal(await page.evaluate(()=>HiMindView.dirty),false);
  assert.deepEqual(await page.evaluate(()=>window.__visibility),[false,true]);
  assert.equal(await page.evaluate(()=>document.hidden===window.__hidden),true);
  await page.screenshot({path:resolve(runtime.directory,plugin+'-embedded.png')});
  checks.push({plugin,entry:definition.entry,markup:true,businessScript:plugin==='work-log',sdk:'mode,icon,dirty,visibility,document identity'});
  await context.close();
 }
 assert.deepEqual(errors,[]);writeFileSync(resolve(runtime.directory,'result.json'),JSON.stringify({checks,errors,scope:'real plugin HTML/CSS and SDK; work-log controller with mocked capabilities; other business controllers disabled; not native end-to-end'},null,2));
 console.log(JSON.stringify({passed:true,groups:checks.length,evidence:runtime.directory}));
}catch(error){writeFileSync(resolve(runtime.directory,'failure.json'),JSON.stringify({checks,errors,error:String(error)},null,2));throw error;}finally{await browser.close();}
