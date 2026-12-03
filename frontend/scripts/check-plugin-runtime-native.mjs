// Actual isolated Agent + actual plugin documents and capability gateway.
// CDP is enabled only on the explicitly launched acceptance process.
import {chromium} from 'playwright';
import assert from 'node:assert/strict';
import {mkdir,writeFile} from 'node:fs/promises';
import {resolve} from 'node:path';
const output=resolve(process.env.HIMIND_NATIVE_OUTPUT??'../.himind/long-tasks/20261202-agent-ia-theme/evidence/round50-native-host');
await mkdir(output,{recursive:true});
const browser=await chromium.connectOverCDP('http://127.0.0.1:9433');
const pages=()=>browser.contexts().flatMap(context=>context.pages());
let main;
for(let attempt=0;attempt<100;attempt++){
 main=pages().find(page=>page.url()==='http://tauri.localhost/');
 if(main)break;await new Promise(resolve=>setTimeout(resolve,100));
}
assert(main,'explicit acceptance main document required');
const report={kind:'actual isolated debug Agent and actual plugin binaries; not production installed acceptance',plugins:[],failures:[]};
const invoke=(request)=>main.evaluate(request=>__TAURI_INTERNALS__.invoke('plugin_view_host',{request}),request);
try{
 const registry=await main.evaluate(()=>__TAURI_INTERNALS__.invoke('get_plugin_registry'));
 for(const plugin of registry.items.filter(plugin=>plugin.development)){
  const definition=plugin.views[0];if(!definition)continue;
  const started=performance.now();
  try{
   let state=await invoke({action:'open',plugin_id:plugin.id,view_id:definition.id});
   let page;
   for(let attempt=0;attempt<100;attempt++){
    page=pages().find(page=>page.url().includes('/'+plugin.id+'/'+definition.id+'/'));
    if(page)break;await new Promise(resolve=>setTimeout(resolve,100));
   }
   assert(page,'native plugin document missing');
   await page.waitForFunction(()=>window.HiMindView?.state==='ready',{},{timeout:45000});
   const initial=await page.evaluate(()=>{window.__acceptanceIdentity??=Date.now()+'-'+Math.random();return {identity:window.__acceptanceIdentity,text:document.body.innerText.slice(0,1200),state:HiMindView.state,viewport:{width:innerWidth,height:innerHeight},controls:[...document.querySelector('himind-plugin-shell').shadowRoot.querySelectorAll('.controls button')].map(button=>({text:button.textContent,label:button.getAttribute('aria-label')}))}});
   const firstScreenMs=performance.now()-started;
   state=await invoke({action:'attach',instance_id:state.instance_id});
   state=await invoke({action:'place',instance_id:state.instance_id,bounds:{x:320,y:110,width:650,height:500}});
   await page.waitForFunction(()=>HiMindView.presentation==='embedded');
   const embedded=await page.evaluate(()=>({identity:__acceptanceIdentity,presentation:HiMindView.presentation,visible:HiMindView.visible}));
   state=await invoke({action:'detach',instance_id:state.instance_id});
   await page.waitForFunction(()=>HiMindView.presentation==='detached');
   const detached=await page.evaluate(()=>({identity:__acceptanceIdentity,presentation:HiMindView.presentation}));
   assert.equal(initial.identity,embedded.identity);assert.equal(initial.identity,detached.identity);
   assert(initial.controls.every(button=>!button.text.trim()),'host chrome must be icon-only');
   await page.screenshot({path:resolve(output,plugin.id+'.png')});
   report.plugins.push({id:plugin.id,version:plugin.version,firstScreenMs,initial,embedded,detached,state});
   // Parking keeps the same real document alive for subsequent business checks.
   await invoke({action:'attach',instance_id:state.instance_id});
   await invoke({action:'place',instance_id:state.instance_id,bounds:null});
  }catch(error){report.failures.push({id:plugin.id,error:String(error)});}
 }
 await writeFile(resolve(output,'result.json'),JSON.stringify(report,null,2));
 console.log(JSON.stringify({plugins:report.plugins.map(plugin=>({id:plugin.id,firstScreenMs:plugin.firstScreenMs})),failures:report.failures}));
 assert.equal(report.failures.length,0);
}finally{await browser.close();}
