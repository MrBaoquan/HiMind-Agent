import {chromium} from 'playwright';
import assert from 'node:assert/strict';
import {mkdir,readFile,writeFile,copyFile} from 'node:fs/promises';
import {createServer} from 'node:http';
import {createHash} from 'node:crypto';
import {join,resolve} from 'node:path';
const base='F:/HiMindAgentBuilds/plugin-view-host-v1/native-acceptance';
const output=resolve('../.himind/long-tasks/20261202-agent-ia-theme/evidence/round52-pilots-native');await mkdir(output,{recursive:true});
const browser=await chromium.connectOverCDP('http://127.0.0.1:9433'),pages=()=>browser.contexts().flatMap(c=>c.pages()),main=pages().find(p=>p.url()==='http://tauri.localhost/');
const host=request=>main.evaluate(request=>__TAURI_INTERNALS__.invoke('plugin_view_host',{request}),request);
const report={kind:'actual isolated Agent and four real plugin binaries; local fixture data plus MDN CC0 public sample MP4',checks:[],results:{},approvals:[]};
const approvals=async(capability,operation)=>{
 let done=false;const pending=operation().then(value=>{done=true;return {value}},error=>{done=true;return {error}});
 const baseline=new Set();
 while(!done){for(const item of await main.evaluate(()=>__TAURI_INTERNALS__.invoke('get_pending_approvals')))if(item.request_type===capability&&!baseline.has(item.id)){await main.evaluate(id=>__TAURI_INTERNALS__.invoke('respond_approval',{id,approved:true}),item.id);baseline.add(item.id);report.approvals.push({id:item.id,capability});}if(!done)await new Promise(r=>setTimeout(r,75));}const result=await pending;if(result.error)throw result.error;return result.value;
};
const call=(page,id,input={})=>approvals(id,()=>page.evaluate(({id,input})=>HiMindView.callCapability(id,input),{id,input}));
const get=async(id,view)=>{const state=await host({action:'open',plugin_id:id,view_id:view});await host({action:'detach',instance_id:state.instance_id});const page=pages().find(p=>p.url().includes('/'+id+'/'));assert(page);return{page,state}};
let server;
try{
 const {page:log,state}=await get('com.himind.work-log','work-log.timeline');
 await log.getByRole('button',{name:'记录一条',exact:true}).click();
 const title='原生插件容器验收 '+Date.now();
 await log.locator('#m-title').fill(title);await log.locator('#m-summary').fill('同一文档迁移、实际能力保存与重新查询');
 await log.waitForFunction(()=>HiMindView.dirty===true);
 await host({action:'attach',instance_id:state.instance_id});await host({action:'place',instance_id:state.instance_id,bounds:{x:300,y:110,width:700,height:500}});await host({action:'detach',instance_id:state.instance_id});
 assert.equal(await log.locator('#m-title').inputValue(),title);assert.equal(await log.evaluate(()=>HiMindView.dirty),true);
 let refusal;try{await host({action:'reload',instance_id:state.instance_id})}catch(e){refusal=String(e)}assert(refusal?.includes('DIRTY'),'unsaved actual form reload not blocked');
 await approvals('work-log.entry.upsert',async()=>{await log.locator('#m-save').click();await log.waitForFunction(()=>HiMindView.dirty===false,{},{timeout:15000});return true});
 const entries=await call(log,'work-log.entry.list',{query:title,limit:10});assert(JSON.stringify(entries).includes(title));report.results.work_log={title,saved:true,dirty_reload_refused:true};
 await log.screenshot({path:join(output,'work-log-saved.png')});report.checks.push('work-log actual form draft survives migration, dirty blocks reload, approved UI save persists and query returns entry');
 const {page:radar}=await get('com.himind.tech-radar','tech-radar.archive');
 const catalog=await call(radar,'tech-radar.catalog');assert(JSON.stringify(catalog).length>100);const archive=await call(radar,'tech-radar.archive.list');
 report.results.tech_radar={catalog_bytes:JSON.stringify(catalog).length,archive};await radar.screenshot({path:join(output,'tech-radar.png')});report.checks.push('tech-radar actual local catalog/archive reads and real rendered view; no external collection started');
 const mediaRoot=join(base,'pilot-media');await mkdir(mediaRoot,{recursive:true});const path=join(mediaRoot,'native-fixture.mp4');await copyFile(join(base,'studio-workspace/source.mp4'),path);
 const {page:library}=await get('com.himind.media-library','media-library.browse');
 const source=await call(library,'media-library.source.add',{path:mediaRoot,display_name:'原生验收素材',metadata_mode:'both'});assert(source.id,JSON.stringify(source));
 const scan=await call(library,'media-library.source.scan.batch',{source_id:source.id,restart:true,max_entries:100});
 const found=await call(library,'media-library.asset.search',{source_id:source.id,scope:'sources',source_folder:'',limit:20,mode:'exact'});
 const item=(found.items||found.assets||[])[0];assert(item,JSON.stringify(found));const asset_id=item.id||item.asset_id;
 const preview=await call(library,'media-library.asset.preview',{asset_id});assert(preview.stream_url,JSON.stringify(preview));
 const firstFrame=await library.evaluate(url=>new Promise((resolve,reject)=>{const video=document.createElement('video');video.muted=true;video.src=url;video.style.cssText='width:400px;position:fixed;left:320px;top:200px;z-index:10000';document.body.append(video);const timeout=setTimeout(()=>{video.remove();reject(Error('preview timeout'))},15000);video.onerror=()=>reject(Error('preview decode failed'));video.requestVideoFrameCallback(()=>{clearTimeout(timeout);resolve({width:video.videoWidth,height:video.videoHeight});video.pause();video.removeAttribute('src');video.load();video.remove()});video.play().catch(reject)}),preview.stream_url);
 report.results.media_library={source,scan,asset_id,firstFrame};report.checks.push('media-library actual folder registration/index/search/authorized Range and native first decoded frame');
 const bytes=await readFile(path);server=createServer((request,response)=>{let start=0,end=bytes.length-1;const match=/bytes=(\d+)-(\d*)/.exec(request.headers.range||'');if(match){start=Number(match[1]);if(match[2])end=Math.min(end,Number(match[2]));response.statusCode=206;response.setHeader('Content-Range',`bytes ${start}-${end}/${bytes.length}`)}response.setHeader('Content-Type','video/mp4');response.setHeader('Accept-Ranges','bytes');response.setHeader('Content-Length',end-start+1);if(request.method==='HEAD')response.end();else response.end(bytes.subarray(start,end+1));});await new Promise(r=>server.listen(0,'127.0.0.1',r));
 const {page:downloader}=await get('com.himind.media-downloader','media.downloader.main');
 await mkdir(join(base,'pilot-downloads'),{recursive:true});
 let privateRejected=false;try{await call(downloader,'media.downloader.job.start',{workspace_root:join(base,'pilot-downloads'),url:`http://127.0.0.1:${server.address().port}/native-fixture.mp4`,dest_dir:join(base,'pilot-downloads'),max_items:1,max_bytes:60*1024*1024});}catch(error){privateRejected=String(error).includes('私网');}assert(privateRejected,'private URL rejection contract changed');
 const publicFixture='https://interactive-examples.mdn.mozilla.net/media/cc0-videos/flower.mp4';
 const download=await call(downloader,'media.downloader.job.start',{workspace_root:join(base,'pilot-downloads'),url:publicFixture,dest_dir:join(base,'pilot-downloads'),max_items:1,max_bytes:10*1024*1024});
 const jobId=download.job_id||download.job?.job_id||download.job?.id||download.id;assert(jobId,JSON.stringify(download));let final;
 for(let i=0;i<100;i++){const value=await call(downloader,'media.downloader.job.status',{job_id:jobId});const job=value.job||value;final=value;if(['completed','failed','cancelled'].includes(job.status))break;await new Promise(r=>setTimeout(r,200));}
 assert((final.job||final).status==='completed',JSON.stringify(final));report.results.media_downloader={start:download,final,publicFixture,privateRejected};report.checks.push('media-downloader preserves private URL rejection and actual yt-dlp MDN CC0 MP4 download finishes with durable same job ID');
 await writeFile(join(output,'result.json'),JSON.stringify(report,null,2));console.log(JSON.stringify({checks:report.checks,results:report.results}));
}catch(error){report.failure=String(error);await writeFile(join(output,'failure-'+Date.now()+'.json'),JSON.stringify(report,null,2));throw error}
finally{if(server)await new Promise(r=>server.close(r));await browser.close();}
