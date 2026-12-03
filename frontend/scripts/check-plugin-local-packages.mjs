// Use the existing candidate save/test/confirm/activate API; no receipt editing.
import {chromium} from 'playwright';
import assert from 'node:assert/strict';
import {readFile,writeFile} from 'node:fs/promises';
import {resolve} from 'node:path';
const evidence=resolve('../.himind/long-tasks/20261202-agent-ia-theme/evidence');
const packages=JSON.parse(await readFile(resolve(evidence,'round54-plugin-packages.json'),'utf8'));
const endpoint='http://127.0.0.1:18183';const health=await(await fetch(endpoint+'/health')).json();assert.equal(health.profile,'plugin-acceptance');
const browser=await chromium.connectOverCDP('http://127.0.0.1:9433'),main=browser.contexts().flatMap(c=>c.pages()).find(p=>p.url()==='http://tauri.localhost/');
const report={kind:'official local candidate lifecycle in isolated profile, not production activation',packages:[],approvals:[]};
async function call(capability_id,input){
 let done=false;const pending=fetch(endpoint+'/capabilities/invoke',{method:'POST',headers:{'Content-Type':'application/json'},body:JSON.stringify({capability_id,input})}).then(r=>r.json()).then(value=>{done=true;return {value}},error=>{done=true;return {error}});
 while(!done){for(const item of await main.evaluate(()=>__TAURI_INTERNALS__.invoke('get_pending_approvals')))if(item.request_type===capability_id){await main.evaluate(id=>__TAURI_INTERNALS__.invoke('respond_approval',{id,approved:true}),item.id);report.approvals.push({id:item.id,capability_id});}if(!done)await new Promise(r=>setTimeout(r,75));}
 const result=await pending;if(result.error)throw result.error;assert(result.value.ok,JSON.stringify(result.value));return result.value.result;
}
try{
 for(const item of packages){
  const saved=await call('extension.plugin.candidate.save',{package_path:item.package});assert.equal(saved.candidate_sha256.toLowerCase(),item.sha256.toLowerCase());
  const tested=await call('extension.plugin.candidate.test',{id:item.id,version:item.version});assert(tested.tested_at,JSON.stringify(tested));
  const confirmed=await call('extension.plugin.candidate.confirm',{id:item.id,version:item.version});assert(confirmed.confirmed_at);
  const active=await call('extension.plugin.candidate.activate',{id:item.id,version:item.version,candidate_sha256:item.sha256.toLowerCase(),workspace_root:resolve(item.package,'..')});
  report.packages.push({id:item.id,version:item.version,sha256:item.sha256,saved,tested,confirmed,active});
  await writeFile(resolve(evidence,'round54-isolated-plugin-candidates.json'),JSON.stringify(report,null,2));
 }
 console.log(JSON.stringify({packages:report.packages.map(item=>({id:item.id,version:item.version,tested_at:item.tested.tested_at,activation:item.active.activation?.status||item.active.status})),approvals:report.approvals.length}));
}catch(error){report.failure=String(error);await writeFile(resolve(evidence,'round54-isolated-plugin-candidates-failure-'+Date.now()+'.json'),JSON.stringify(report,null,2));throw error}finally{await browser.close()}
