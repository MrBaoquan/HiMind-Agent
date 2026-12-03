import {chromium} from 'playwright';
import assert from 'node:assert/strict';
import {readFile,writeFile,stat} from 'node:fs/promises';
import {execFile} from 'node:child_process';
import {promisify} from 'node:util';
import {join,resolve} from 'node:path';
const exec=promisify(execFile),out=resolve('../.himind/long-tasks/20261202-agent-ia-theme/evidence/round50-studio-native');
const prior=JSON.parse(await readFile(join(out,'result.json'),'utf8')),root=prior.fixture.workspace;
const binary='F:/WebProjects/himind-media-studio/plugins/com.himind.media-workbench/media-workbench/bin/media-workbench.exe';
const report={kind:'actual isolated Agent and real FFmpeg workers',checks:[],jobs:[],approvals:[]};
const browser=await chromium.connectOverCDP('http://127.0.0.1:9433');
const pages=browser.contexts().flatMap(c=>c.pages()),main=pages.find(p=>p.url()==='http://tauri.localhost/'),page=pages.find(p=>p.url().includes('/com.himind.media-workbench/'));
const call=async(id,input)=>{
 let done=false;const pending=page.evaluate(({id,input})=>HiMindView.callCapability(id,input),{id,input}).then(v=>{done=true;return v},e=>{done=true;throw e});
 const allowed=new Set(['media.workbench.render.start','media.workbench.render.cancel','media.workbench.render.resume']);
 while(!done){for(const item of await main.evaluate(()=>__TAURI_INTERNALS__.invoke('get_pending_approvals')))if(allowed.has(id)&&item.request_type===id&&input.workspace_root===root){await main.evaluate(id=>__TAURI_INTERNALS__.invoke('respond_approval',{id,approved:true}),item.id);report.approvals.push({id:item.id,capability:id});}if(!done)await new Promise(r=>setTimeout(r,75));}
 return pending;
};
const status=async job_id=>(await call('media.workbench.render.status',{workspace_root:root,job_id})).job;
const waitState=async(job_id,predicate)=>{for(let i=0;i<100;i++){const value=await status(job_id);if(predicate(value))return value;await new Promise(r=>setTimeout(r,150));}throw Error('job state wait timed out '+job_id)};
const processInfo=async pid=>{assert(Number.isSafeInteger(pid)&&pid>0);const {stdout}=await exec('pwsh',['-NoProfile','-Command',`Get-CimInstance Win32_Process -Filter 'ProcessId=${pid}' | Select-Object ProcessId,ParentProcessId,ExecutablePath,CommandLine | ConvertTo-Json -Compress`]);return stdout.trim()?JSON.parse(stdout):null};
try{
 const completed=await status(prior.render.job_id);assert.equal(completed.status,'completed');
 const seconds=(Date.parse(completed.updated_at)-Date.parse(completed.created_at))/1000;assert(seconds>30,'real render did not cross old 30s boundary');
 const terminal=await call('media.workbench.render.watch',{workspace_root:root,job_id:completed.job_id,cursor:0,wait_seconds:1});assert(terminal.terminal&&terminal.events.length>=2);
 const {stdout:probe}=await exec('ffprobe',['-v','error','-show_entries','format=duration,size','-of','json',completed.artifact_path]);
 report.jobs.push({phase:'completed-over-30s',seconds,job:completed,probe:JSON.parse(probe),event_count:terminal.events.length,cursor:terminal.cursor});
 report.checks.push('actual 36-second export completed after sub-second submit; incremental journal and durable terminal query; FFprobe output');
 const timeline=(await call('media.workbench.timeline.get',{workspace_root:root,project_id:prior.fixture.project_id})).timeline;
 const base={workspace_root:root,project_id:prior.fixture.project_id,timeline,media_paths:{'acceptance-source':join(root,'.himind-media','artifacts','acceptance-source.mp4')},delivery_preset:'master'};
 const request_id='native-pressure-'+Date.now();
 const started=await call('media.workbench.render.start',{...base,request_id});let job=await waitState(started.job.job_id,v=>v.status==='rendering');
 assert.equal((await call('media.workbench.render.start',{...base,request_id})).job.job_id,job.job_id);
 if(process.env.HIMIND_NATIVE_PRESSURE!=='0'){
 await page.evaluate(({root,id})=>{
  const controller=new AbortController();window.__nativePressure={controller,pending:[]};
  for(let i=0;i<8;i++)window.__nativePressure.pending.push(HiMindView.watchJob({capabilityId:'media.workbench.render.watch',input:{workspace_root:root,job_id:id},signal:controller.signal,onChange(){}}).then(()=>({done:true}),error=>({error:error.name,message:error.message})));
 },{root,id:job.job_id});
 const samples=await page.evaluate(async()=>{
  const samples=[];for(let i=0;i<30;i++){const start=performance.now();await HiMindView.callCapability('media.workbench.style.list',{});samples.push(performance.now()-start);}return samples;
 });
 const stop=performance.now();const outcomes=await page.evaluate(async()=>{__nativePressure.controller.abort();const result=await Promise.all(__nativePressure.pending);delete window.__nativePressure;return result});
 assert(outcomes.every(value=>value.error==='AbortError'),JSON.stringify(outcomes));assert(performance.now()-stop<3000,'queued watch cancellation was slow');
 const sorted=[...samples].sort((a,b)=>a-b);assert(sorted[28]<3000,'interactive work starved under watch pressure');
 const cancel=await call('media.workbench.render.cancel',{workspace_root:root,job_id:job.job_id});assert.equal(cancel.job.status,'cancelled');
 report.pressure={watchers:8,interactive_samples_ms:samples,p50_ms:sorted[14],p95_ms:sorted[28],cancelled_watchers:outcomes.length,cancel_ms:performance.now()-stop};
 report.checks.push('8 real SDK watchers, 30 interactive calls, scoped abort and job cancel under plugin quota');
 }else{
  report.pressure={status:'not rerun in this phase; real SDK AbortError fix requires rebuilt Agent'};
  await call('media.workbench.render.cancel',{workspace_root:root,job_id:job.job_id});
 }
 report.jobs.push({phase:process.env.HIMIND_NATIVE_PRESSURE==='0'?'cancelled-without-pressure':'cancelled-under-pressure',job:await status(job.job_id)});report.checks.push('same submit request returns same job; actual job cancel preserves terminal');
 const crash=await call('media.workbench.render.start',{...base,request_id:'native-crash-'+Date.now()});job=await waitState(crash.job.job_id,v=>v.status==='rendering'&&v.worker_pid>0);
 const worker=await processInfo(job.worker_pid);assert(worker&&worker.ExecutablePath.toLowerCase()===binary.replaceAll('/','\\').toLowerCase()&&worker.CommandLine.includes(job.job_id+'.worker.json'),'worker identity mismatch');
 const {stdout:childrenRaw}=await exec('pwsh',['-NoProfile','-Command',`@(Get-CimInstance Win32_Process -Filter 'ParentProcessId=${job.worker_pid}' | Select-Object ProcessId,ExecutablePath) | ConvertTo-Json -Compress`]);
 const childrenValue=childrenRaw.trim()?JSON.parse(childrenRaw):[];
 const children=Array.isArray(childrenValue)?childrenValue:[childrenValue];
 process.kill(job.worker_pid);
 const interrupted=await waitState(job.job_id,v=>v.status==='interrupted');
 for(const child of children){for(let i=0;i<25&&await processInfo(child.ProcessId);i++)await new Promise(r=>setTimeout(r,100));assert.equal(await processInfo(child.ProcessId),null,'renderer leaked after worker crash');}
 const resume_id='native-resume-'+Date.now();const resumed=await call('media.workbench.render.resume',{workspace_root:root,job_id:job.job_id,request_id:resume_id});assert.notEqual(resumed.job.job_id,job.job_id);
 assert.equal((await call('media.workbench.render.resume',{workspace_root:root,job_id:job.job_id,request_id:resume_id})).job.job_id,resumed.job.job_id);
 await waitState(resumed.job.job_id,v=>v.status==='rendering');await call('media.workbench.render.cancel',{workspace_root:root,job_id:resumed.job.job_id});
 assert.equal((await status(job.job_id)).status,'interrupted');
 report.jobs.push({phase:'crash-interrupted',job:interrupted,worker,renderer_children:children},{phase:'explicit-resume-cancelled',job:await status(resumed.job.job_id)});
 report.checks.push('owned worker crash reaps renderer descendants, free lease becomes interrupted, explicit idempotent resume creates new job and preserves old terminal');
 const failure=await call('media.workbench.render.start',{...base,request_id:'native-failure-'+Date.now(),media_paths:{'acceptance-source':'missing-local-video.mp4'}});
 const failed=await waitState(failure.job.job_id,v=>v.status==='failed');report.jobs.push({phase:'real-missing-media-failure',job:failed});
 assert.equal((await call('media.workbench.render.cancel',{workspace_root:root,job_id:failed.job_id})).job.status,'failed');
 report.checks.push('actual missing media fails durably; cancellation cannot replace failed terminal');
 await writeFile(join(out,'jobs-result.json'),JSON.stringify(report,null,2));console.log(JSON.stringify({checks:report.checks,pressure:report.pressure,jobs:report.jobs.map(item=>({phase:item.phase,status:item.job.status,id:item.job.job_id}))}));
}catch(error){report.failure=String(error);await writeFile(join(out,'jobs-failure-'+Date.now()+'.json'),JSON.stringify(report,null,2));throw error;}
finally{await browser.close();}
