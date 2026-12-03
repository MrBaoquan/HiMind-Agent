// Actual WebView2 + installed local candidates. No mocked capabilities.
import {chromium} from 'playwright';
import assert from 'node:assert/strict';
import {mkdir,readFile,writeFile} from 'node:fs/promises';
import {join,resolve} from 'node:path';
const output=resolve(process.env.HIMIND_NATIVE_OUTPUT??'../.himind/long-tasks/20261202-agent-ia-theme/evidence/round55-content-native');
const count=Number(process.env.HIMIND_NATIVE_SAMPLES??30);
const tracePath=process.env.HIMIND_NATIVE_TRACE??'F:/HiMindAgentBuilds/plugin-view-host-v1/native-acceptance/native-trace-r55.jsonl';
const fixture=JSON.parse(await readFile(resolve('../.himind/long-tasks/20261202-agent-ia-theme/evidence/round50-studio-native/result.json'),'utf8')).fixture;
await mkdir(output,{recursive:true});
const browser=await chromium.connectOverCDP(process.env.HIMIND_NATIVE_CDP??'http://127.0.0.1:9433');
const pages=()=>browser.contexts().flatMap(c=>c.pages());
const main=pages().find(p=>p.url()==='http://tauri.localhost/');
assert(main,'explicitly launched native Agent required');
const host=request=>main.evaluate(request=>__TAURI_INTERNALS__.invoke('plugin_view_host',{request}),request);
const report={kind:'real native WebView2 content reloads, warm filesystem/browser caches; no production speedup claim',samples:[],checks:[]};
if(process.env.HIMIND_NATIVE_PRIOR){
 const prior=JSON.parse(await readFile(process.env.HIMIND_NATIVE_PRIOR,'utf8'));
 assert(prior.samples.every(s=>s.time_origin),'old-document timing samples cannot be reused');
 report.samples=prior.samples;report.checks=prior.checks;report.reused_samples=process.env.HIMIND_NATIVE_PRIOR;
}
const desired=['com.himind.tech-radar','com.himind.work-log','com.himind.media-downloader','com.himind.media-library','com.himind.media-workbench'];
const calls=async page=>{
 const id=new URL(page.url()).pathname.split('/')[1];
 const text=await readFile(tracePath,'utf8');
 return text.split('\n').filter(Boolean).flatMap(line=>{try{return[JSON.parse(line)]}catch{return[]}}).filter(row=>row.scope==='plugin.process'&&row.plugin===id).map(row=>({id:row.capability,started:Number(row.values.rpc_request_id?.split('_')[1]),finished:Number(row.values.rpc_request_id?.split('_')[1])+row.elapsed_us/1000,request_bytes:row.values.request_bytes??0,response_bytes:row.values.response_bytes??0,ok:row.outcome==='ok'}));
};
const pause=ms=>new Promise(r=>setTimeout(r,ms));
const settle=async(page)=>{
 await page.waitForFunction(()=>window.HiMindView?.state==='ready'&&document.body.querySelectorAll('*').length>20,{},{timeout:45000});
 if(page.url().includes('/com.himind.tech-radar/'))await page.waitForFunction(()=>document.getElementById('archive-count')?.textContent!=='—'&&!document.getElementById('refresh')?.disabled,{},{timeout:20000});
 if(page.url().includes('/com.himind.media-workbench/'))await page.getByRole('button',{name:'剪辑',exact:true}).waitFor({timeout:20000});
 await page.evaluate(()=>new Promise(r=>requestAnimationFrame(()=>requestAnimationFrame(r))));
};
try{
 const registry=await main.evaluate(()=>__TAURI_INTERNALS__.invoke('get_plugin_registry'));
 for(const id of desired){
  const reused=report.samples.filter(s=>s.id===id).length===count;
  if(reused&&id!=='com.himind.media-workbench')continue;
  const plugin=registry.items.find(p=>p.id===id);assert(plugin?.enabled,id);
  const state=await host({action:'open',plugin_id:id,view_id:plugin.views[0].id});
  const page=pages().find(p=>p.url().includes('/'+id+'/'));assert(page,id);
  await host({action:'detach',instance_id:state.instance_id});
  const session=await page.context().newCDPSession(page);await session.send('Network.enable');
  let networkBytes=0,networkRequests=0;
  session.on('Network.loadingFinished',e=>networkBytes+=e.encodedDataLength);
  session.on('Network.requestWillBeSent',()=>networkRequests++);
  for(let index=-1;!reused&&index<count;index++){
   networkBytes=0;networkRequests=0;const startCount=(await calls(page)).length;
   const oldOrigin=await page.evaluate(()=>performance.timeOrigin);const started=performance.now();
   await host({action:'reload',instance_id:state.instance_id});
   await page.waitForFunction(origin=>performance.timeOrigin!==origin,oldOrigin,{timeout:15000});
   await settle(page);
   const content=await page.evaluate(()=>({text:document.body.innerText.slice(0,180),elements:document.body.querySelectorAll('*').length,viewport:{width:innerWidth,height:innerHeight},time_origin:performance.timeOrigin}));
   content.calls=(await calls(page)).slice(startCount);
   assert(content.calls.length>0,'no real capability completed in the new document');
   assert(content.elements>20);assert(content.calls.every(c=>c.ok),JSON.stringify(content.calls.filter(c=>!c.ok)));
   if(index>=0)report.samples.push({id,version:plugin.version,index,viewport:content.viewport,time_origin:content.time_origin,ms:performance.now()-started,network_bytes:networkBytes,network_requests:networkRequests,rpc_requests:content.calls.length,rpc_request_bytes:content.calls.reduce((n,c)=>n+c.request_bytes,0),rpc_response_bytes:content.calls.reduce((n,c)=>n+(c.response_bytes??0),0),errors:content.calls.filter(c=>!c.ok).length});
   if(index===count-1){assert(content.text.trim());await page.screenshot({path:join(output,id+'.png')});}
  }
  await session.detach();
  if(id!=='com.himind.media-workbench'){
   await host({action:'attach',instance_id:state.instance_id});await host({action:'place',instance_id:state.instance_id,bounds:null});continue;
  }
  if(!reused)assert(!(await calls(page)).slice(-report.samples.at(-1).rpc_requests).some(c=>c.id.startsWith('media.workbench.timeline.')),'hidden editor initialized');
  if(await page.evaluate(()=>innerWidth<=1100))await page.evaluate(()=>__TAURI_INTERNALS__.invoke('plugin_view_window_action',{action:'toggle_maximize'}));
  if(await page.getByText('资产库 · 视频风格',{exact:true}).count())await page.getByTitle('关闭',{exact:true}).click();
  // Select the existing seeded project, not the first unrelated catalog entry.
  if(await page.getByTitle('展开项目栏',{exact:true}).count())await page.getByTitle('展开项目栏',{exact:true}).click();
  await page.getByText('运行时真实验收',{exact:true}).first().click();
  if(await page.getByTitle('收起项目栏',{exact:true}).count())await page.getByTitle('收起项目栏',{exact:true}).click();
  await page.getByRole('button',{name:'剪辑',exact:true}).click();
  await page.waitForFunction(()=>document.querySelector('.program-monitor video')?.readyState>=2,{},{timeout:20000});
  await host({action:'attach',instance_id:state.instance_id});await host({action:'place',instance_id:state.instance_id,bounds:null});
  await page.waitForFunction(()=>HiMindView.visible===false);await pause(700);
  const hiddenStart=(await calls(page)).length;await pause(4500);
  const hiddenNew=(await calls(page)).slice(hiddenStart);assert.equal(hiddenNew.length,0,JSON.stringify(hiddenNew));
  await host({action:'detach',instance_id:state.instance_id});await page.waitForFunction(()=>HiMindView.visible===true);
  await page.waitForFunction(()=>document.querySelector('.program-monitor video')?.readyState>=2);
  report.checks.push('inactive timeline never initialized; parked real editor starts zero RPCs for 4.5 seconds; media resumes on reveal');
  await page.getByRole('button',{name:'预览',exact:true}).click();
  // Real local asset files exercise the production preview mapper and gateway.
  const thumbnail=await page.evaluate(f=>HiMindView.callCapability('media.workbench.artifact.read',{workspace_root:f.workspace,artifact_id:'acceptance-source',resource_kind:'thumbnail'}),fixture);
  const image=Buffer.from(await (await fetch(thumbnail.stream_url)).arrayBuffer());
  for(let i=0;i<9;i++){
   const dir=join(fixture.workspace,'asset-packs','native-preview-'+i);await mkdir(dir,{recursive:true});
   await writeFile(join(dir,'preview.jpg'),image);
   await writeFile(join(dir,'asset-pack.json'),JSON.stringify({schema:'himind.asset-pack.v1',id:'native-preview-'+i,version:'1.0.0',name:'本地预览 '+i,license:'MIT',resources:[{id:'preview',type:'image',path:'preview.jpg',role:'preview',mime:'image/jpeg'}]}));
  }
  await page.getByRole('button',{name:'风格库',exact:true}).click();
  await page.getByText('资产库 · 视频风格',{exact:true}).waitFor();
  await page.waitForFunction(()=>document.querySelectorAll('img[src*="plugin-media"]').length>=9,{},{timeout:20000});
  const previews=(await calls(page)).filter(c=>c.id==='media.workbench.asset.read');assert(previews.length>=9);
  let peak=0;for(const item of previews)peak=Math.max(peak,previews.filter(c=>c.started<=item.started&&c.finished>item.started).length);
  assert(peak<=3,'preview concurrent RPCs exceeded three: '+peak);
  report.preview={count:previews.length,peak,actual_image_bytes:image.length};
  await host({action:'attach',instance_id:state.instance_id});await host({action:'place',instance_id:state.instance_id,bounds:null});await pause(700);
  const styleHidden=(await calls(page)).length;await pause(4500);assert.equal((await calls(page)).length,styleHidden);
  await host({action:'detach',instance_id:state.instance_id});await pause(700);
  await page.getByTitle('刷新资产库',{exact:true}).click();
  await host({action:'attach',instance_id:state.instance_id});await host({action:'place',instance_id:state.instance_id,bounds:null});
  await page.waitForFunction(()=>HiMindView.visible===false);const hiddenAt=Date.now();await pause(700);
  const cancelledAt=(await calls(page)).length;await pause(1500);
  const late=(await calls(page)).slice(cancelledAt);
  assert.equal(late.filter(c=>c.started>hiddenAt+100).length,0,'hidden preview queue started a new RPC');
  report.preview.late_completions=late.length;report.preview.new_starts_while_hidden=late.filter(c=>c.started>hiddenAt+100).length;
  await host({action:'detach',instance_id:state.instance_id});
  await page.waitForFunction(()=>document.querySelectorAll('img[src*="plugin-media"]').length>=9,{},{timeout:20000});
  await page.getByTitle('关闭',{exact:true}).click();
  report.checks.push('nine real local style previews peak <=3; hiding cancels pending work and starts no new reads; reveal restores previews');
 }
 report.summary=desired.map(id=>{const rows=report.samples.filter(s=>s.id===id),sorted=rows.map(r=>r.ms).sort((a,b)=>a-b);return{id,samples:rows.length,p50_ms:sorted[Math.floor(sorted.length/2)],p95_ms:sorted[Math.ceil(sorted.length*.95)-1],rpc_requests:rows.map(r=>r.rpc_requests),rpc_response_bytes:rows.map(r=>r.rpc_response_bytes),errors:rows.reduce((n,r)=>n+r.errors,0)};});
 await writeFile(join(output,'result.json'),JSON.stringify(report,null,2));console.log(JSON.stringify({summary:report.summary.map(({rpc_requests,rpc_response_bytes,...rest})=>rest),checks:report.checks,preview:report.preview}));
}catch(error){report.failure=String(error);await writeFile(join(output,'failure-'+Date.now()+'.json'),JSON.stringify(report,null,2));throw error;}
finally{await browser.close();}
