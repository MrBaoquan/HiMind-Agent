// Real isolated WebView2, real gateway, real Go plugin, real files/FFmpeg.
import {chromium} from 'playwright';
import assert from 'node:assert/strict';
import {mkdir,readFile,writeFile,copyFile,stat} from 'node:fs/promises';
import {createHash} from 'node:crypto';
import {join,resolve} from 'node:path';
const root='F:/HiMindAgentBuilds/plugin-view-host-v1/native-acceptance/studio-workspace';
const output=resolve('../.himind/long-tasks/20261202-agent-ia-theme/evidence/round50-studio-native');
await mkdir(output,{recursive:true});
const browser=await chromium.connectOverCDP('http://127.0.0.1:9433');
const pages=()=>browser.contexts().flatMap(c=>c.pages());
const main=pages().find(p=>p.url()==='http://tauri.localhost/');
const page=pages().find(p=>p.url().includes('/com.himind.media-workbench/'));
assert(main&&page,'isolated real documents required');
const host=request=>main.evaluate(request=>__TAURI_INTERNALS__.invoke('plugin_view_host',{request}),request);
const report={kind:'actual isolated debug Agent, real plugin and seeded local media fixture; no production/model invocation',checks:[],metrics:{},approvals:[]};
const call=async(id,input)=>{
 const allowed=new Set(['media.workbench.project.create','media.workbench.timeline.save','media.workbench.timeline.edit','media.workbench.render.start','media.workbench.render.cancel','media.workbench.render.resume']);
 let done=false;const baseline=await main.evaluate(()=>__TAURI_INTERNALS__.invoke('get_pending_approvals'));
 const previous=new Set(baseline.map(item=>item.id));
 const pending=page.evaluate(async({id,input})=>HiMindView.callCapability(id,input),{id,input}).then(value=>{done=true;return value;},error=>{done=true;throw error;});
 // The user explicitly authorized these local fixture operations. Resolve
 // only the matching new request in this isolated Agent, never a global rule.
 while(!done){
  const approvals=await main.evaluate(()=>__TAURI_INTERNALS__.invoke('get_pending_approvals'));
  for(const item of approvals)if(allowed.has(id)&&item.request_type===id&&!previous.has(item.id)&&input.workspace_root===root){await main.evaluate(id=>__TAURI_INTERNALS__.invoke('respond_approval',{id,approved:true}),item.id);previous.add(item.id);report.approvals.push({id:item.id,capability:id});}
  if(!done)await new Promise(resolve=>setTimeout(resolve,100));
 }
 return pending;
};
try{
 let state=await host({action:'open',plugin_id:'com.himind.media-workbench',view_id:'media-workbench-projects'});
 await host({action:'detach',instance_id:state.instance_id});
 const catalog=await call('media.workbench.catalog.list',{});
 let project;
 try{project=JSON.parse(await readFile(join(output,'fixture-project.json'),'utf8'));}catch{}
 if(!project){const created=await call('media.workbench.project.create',{workspace_root:root,name:'运行时真实验收',template_id:catalog.templates[0].id,style_id:catalog.styles[0].id});project=created.project;assert(project?.id,JSON.stringify(created));await writeFile(join(output,'fixture-project.json'),JSON.stringify(project));}
 const artifactRoot=join(root,'.himind-media','artifacts');await mkdir(artifactRoot,{recursive:true});
 const mediaPath=join(artifactRoot,'acceptance-source.mp4');await copyFile(join(root,'source.mp4'),mediaPath);
 const source=await readFile(mediaPath);const mediaSha=createHash('sha256').update(source).digest('hex');
 await writeFile(mediaPath+'.json',JSON.stringify({artifact_id:'acceptance-source',project_id:project.id,path:mediaPath,kind:'video/mp4',size:source.length,sha256:mediaSha,ready:true,created_at:new Date().toISOString()}));
 report.fixture={workspace:root,project_id:project.id,media_bytes:source.length,sha256:mediaSha,seed:'actual project.create plus local artifact registration fixture'};
 const doc={schema:'himind.timeline.v1',revision:0,timebase:{num:30,den:1},duration_frames:5400,canvas:{width:1920,height:1080},tracks:[{id:'V1',kind:'video',index:1,muted:false,locked:false,clips:[{id:'clip-source',media_id:'acceptance-source',track_id:'V1',start_frame:0,duration_frames:5400,source_in_frame:0,source_out_frame:5400,speed:1}]}],markers:[{frame:0,note:'x'.repeat(85000)}]};
 const saveInput={workspace_root:root,project_id:project.id,timeline:doc};
 assert(Buffer.byteLength(JSON.stringify(saveInput))>65536);
 let saved=await call('media.workbench.timeline.save',saveInput);assert(saved.ok,JSON.stringify(saved));
 const editBase={workspace_root:root,project_id:project.id,edit_id:'native-editor-'+Date.now()};
 const firstInput={...editBase,request_id:'first',expected_revision:saved.revision,timeline:saved.timeline,commands:[{op:'set_track_state',track_id:'V1',muted:true}]};
 const first=await call('media.workbench.timeline.edit',firstInput);assert(first.ok,JSON.stringify(first));
 const secondInput={...editBase,request_id:'second',expected_revision:first.revision,commands:[{op:'set_track_state',track_id:'V1',muted:false}]};
 const second=await call('media.workbench.timeline.edit',secondInput);assert(second.ok,JSON.stringify(second));
 assert.equal((await call('media.workbench.timeline.edit',secondInput)).revision,second.revision);
 report.checks.push('>64KiB real gateway request, timeline save, seeded edit, commands-only edit and idempotent retry');
 report.metrics.edit={initial_request_bytes:Buffer.byteLength(JSON.stringify(firstInput)),incremental_request_bytes:Buffer.byteLength(JSON.stringify(secondInput)),incremental_response_bytes:Buffer.byteLength(JSON.stringify(second))};
 const resource=await call('media.workbench.artifact.read',{workspace_root:root,artifact_id:'acceptance-source'});
 assert(resource.stream_url&&!resource.content_base64,JSON.stringify(resource).slice(0,200));
 assert(Buffer.byteLength(JSON.stringify(resource))<10000);
 const range=await fetch(resource.stream_url,{headers:{Range:'bytes=0-1023',Origin:'http://plugin-ui.localhost'}});
 assert.equal(range.status,206);assert.equal(range.headers.get('access-control-allow-origin'),'http://plugin-ui.localhost');
 assert.deepEqual(Buffer.from(await range.arrayBuffer()),source.subarray(0,1024));
 const tampered=new URL(resource.stream_url);const ticket=tampered.searchParams.get('ticket');tampered.searchParams.set('ticket',ticket.slice(0,-1)+(ticket.endsWith('A')?'B':'A'));
 const rejected=await fetch(tampered);assert(!rejected.ok,'tampered media ticket accepted');
 const frameSamples=[];
 for(let index=0;index<30;index++)frameSamples.push(await page.evaluate(async url=>{
  const started=performance.now(),video=document.createElement('video');video.muted=true;video.crossOrigin='anonymous';video.preload='auto';video.style.cssText='position:fixed;left:8px;top:100px;width:320px;z-index:10000';document.body.append(video);
  try{return await new Promise((resolve,reject)=>{const timeout=setTimeout(()=>reject(Error('media first frame timeout')),20000);video.onerror=()=>{clearTimeout(timeout);reject(Error('native media decode failed '+video.error?.code))};video.requestVideoFrameCallback(()=>{clearTimeout(timeout);resolve({ms:performance.now()-started,width:video.videoWidth,height:video.videoHeight})});video.src=url;video.play().catch(reject);});}
  finally{video.pause();video.removeAttribute('src');video.load();video.remove();}
 },resource.stream_url));
 const sorted=frameSamples.map(s=>s.ms).sort((a,b)=>a-b);
 report.metrics.media={resource_json_bytes:Buffer.byteLength(JSON.stringify(resource)),range_status:range.status,tampered_status:rejected.status,first_frames:frameSamples,p50_ms:sorted[14],p95_ms:sorted[28],condition:'same signed URL, 30 serial native WebView2 video elements; HTTP cache may be warm'};
 for(const resource_kind of ['thumbnail','filmstrip','waveform']){
  const before=performance.now();const value=await call('media.workbench.artifact.read',{workspace_root:root,artifact_id:'acceptance-source',resource_kind});
  assert(value.stream_url,'derived media not streamed');
  const image=await page.evaluate(url=>new Promise((resolve,reject)=>{const image=new Image();image.crossOrigin='anonymous';image.onload=()=>resolve({width:image.naturalWidth,height:image.naturalHeight});image.onerror=()=>reject(Error('derived image decode failed'));image.src=url;}),value.stream_url);
  report.metrics[resource_kind]={ms:performance.now()-before,size:value.size,...image};
 }
 report.checks.push('48MB media via signed Range, exact 1KiB bytes and CORS, rejected tampered ticket, 30 actual decoded first frames, thumbnail/filmstrip/waveform');
 await page.evaluate(root=>localStorage.setItem('himind.workbench.workspace',root),root);
 await host({action:'reload',instance_id:state.instance_id});
 await page.waitForFunction(()=>HiMindView?.state==='ready');
 if(await page.getByTitle('展开项目栏',{exact:true}).count())await page.getByTitle('展开项目栏',{exact:true}).click();
 await page.getByText('运行时真实验收',{exact:true}).first().waitFor({timeout:20000});
 if(await page.getByTitle('收起项目栏',{exact:true}).count())await page.getByTitle('收起项目栏',{exact:true}).click();
 const editButton=page.getByRole('button',{name:'剪辑',exact:true});
 if(await editButton.count())await editButton.click();else await page.getByText('剪辑',{exact:true}).first().click();
 await page.getByTestId('timeline-save').waitFor({timeout:20000});
 await page.screenshot({path:join(output,'editor.png')});
 report.checks.push('real React project directory and persisted timeline editor first screen');
 // Start a real 1080p x264 export. The returned job is observed separately;
 // this script never inserts artificial sleeps into business execution.
 const started=performance.now();const render=await call('media.workbench.render.start',{workspace_root:root,project_id:project.id,timeline:saved.timeline,media_paths:{'acceptance-source':mediaPath},delivery_preset:'master'});
 assert(render.job?.job_id,JSON.stringify(render));report.render={job_id:render.job.job_id,submitted_ms:performance.now()-started,submitted_at:new Date().toISOString()};
 await writeFile(join(output,'result.json'),JSON.stringify(report,null,2));
 console.log(JSON.stringify({checks:report.checks,metrics:{edit:report.metrics.edit,media:{p50:report.metrics.media.p50_ms,p95:report.metrics.media.p95_ms},thumbnail:report.metrics.thumbnail,filmstrip:report.metrics.filmstrip,waveform:report.metrics.waveform},render:report.render}));
}catch(error){report.failure=String(error);await writeFile(join(output,'failure-'+Date.now()+'.json'),JSON.stringify(report,null,2));throw error;}
finally{await browser.close();}
