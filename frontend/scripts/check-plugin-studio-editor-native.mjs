import {chromium} from 'playwright';
import assert from 'node:assert/strict';
import {readFile,writeFile} from 'node:fs/promises';
import {join,resolve} from 'node:path';
const output=resolve('../.himind/long-tasks/20261202-agent-ia-theme/evidence/round50-studio-native');
const fixture=JSON.parse(await readFile(join(output,'result.json'),'utf8')).fixture;
const browser=await chromium.connectOverCDP('http://127.0.0.1:9433'),pages=()=>browser.contexts().flatMap(c=>c.pages()),main=pages().find(p=>p.url()==='http://tauri.localhost/'),page=pages().find(p=>p.url().includes('/com.himind.media-workbench/'));
const host=request=>main.evaluate(request=>__TAURI_INTERNALS__.invoke('plugin_view_host',{request}),request);
const report={kind:'real studio React editor, native Agent, real capability edit/save; local fixture',checks:[],approvals:[]};
const perform=async(capability,action)=>{
 let done=false;const pending=action().then(value=>{done=true;return {value}},error=>{done=true;return {error}});
 while(!done){for(const item of await main.evaluate(()=>__TAURI_INTERNALS__.invoke('get_pending_approvals')))if(item.request_type===capability){await main.evaluate(id=>__TAURI_INTERNALS__.invoke('respond_approval',{id,approved:true}),item.id);report.approvals.push({id:item.id,capability});}if(!done)await new Promise(r=>setTimeout(r,50));}const result=await pending;if(result.error)throw result.error;return result.value;
};
try{
 let state=await host({action:'open',plugin_id:'com.himind.media-workbench',view_id:'media-workbench-projects'});await host({action:'detach',instance_id:state.instance_id});await host({action:'reload',instance_id:state.instance_id});
 await page.getByRole('button',{name:'剪辑',exact:true}).waitFor({timeout:15000});await page.getByRole('button',{name:'剪辑',exact:true}).click();
 await page.getByTestId('timeline-save').waitFor({timeout:15000});
 if(await page.getByRole('button',{name:'隐藏轨道',exact:true}).getAttribute('data-active')==='true'){
  await perform('media.workbench.timeline.edit',async()=>{await page.getByRole('button',{name:'隐藏轨道',exact:true}).click();await page.waitForFunction(()=>document.querySelector('button[aria-label="隐藏轨道"]')?.dataset.active==='false'&&!document.querySelector('[data-testid="timeline-save"]')?.disabled);});
  await perform('media.workbench.timeline.save',async()=>{await page.getByTestId('timeline-save').click();await page.waitForFunction(()=>!HiMindView.dirty&&!document.querySelector('[data-testid="timeline-save"]')?.disabled);});
 }
 await page.waitForFunction(()=>document.querySelector('.program-monitor video')?.readyState>=2);
 const before=await page.evaluate(()=>({identity:window.__acceptanceIdentity??=Date.now(),video:document.querySelector('.program-monitor video')?.readyState}));
 const mute=page.getByRole('button',{name:'隐藏轨道',exact:true});
 await perform('media.workbench.timeline.edit',async()=>{await mute.click();await page.waitForFunction(()=>HiMindView.dirty&&document.querySelector('button[aria-label="隐藏轨道"]')?.dataset.active==='true');});
 await page.getByTestId('timeline-undo').click();await page.waitForFunction(()=>!HiMindView.dirty);
 await page.getByTestId('timeline-redo').click();await page.waitForFunction(()=>HiMindView.dirty);
 await host({action:'attach',instance_id:state.instance_id});await host({action:'place',instance_id:state.instance_id,bounds:{x:300,y:110,width:700,height:500}});await host({action:'detach',instance_id:state.instance_id});
 assert.equal(await page.evaluate(()=>__acceptanceIdentity),before.identity);assert.equal(await page.evaluate(()=>HiMindView.dirty),true);
 let rejected;try{await host({action:'reload',instance_id:state.instance_id})}catch(error){rejected=String(error)}assert(rejected?.includes('DIRTY'));
 await perform('media.workbench.timeline.save',async()=>{await page.getByTestId('timeline-save').click();await page.waitForFunction(()=>!HiMindView.dirty);});
 let saved=await page.evaluate(({root,id})=>HiMindView.callCapability('media.workbench.timeline.get',{workspace_root:root,project_id:id}),{root:fixture.workspace,id:fixture.project_id});assert.equal(saved.timeline.tracks[0].muted,true);
 await host({action:'reload',instance_id:state.instance_id});await page.getByRole('button',{name:'剪辑',exact:true}).click();await page.getByTestId('timeline-save').waitFor({timeout:15000});
 await page.waitForFunction(()=>document.querySelector('button[aria-label="隐藏轨道"]')?.dataset.active==='true');
 await perform('media.workbench.timeline.edit',async()=>{await page.getByRole('button',{name:'隐藏轨道',exact:true}).click();await page.waitForFunction(()=>HiMindView.dirty&&document.querySelector('button[aria-label="隐藏轨道"]')?.dataset.active==='false'&&!document.querySelector('[data-testid="timeline-save"]')?.disabled);});
 await perform('media.workbench.timeline.save',async()=>{await page.getByTestId('timeline-save').click();await page.waitForFunction(()=>!HiMindView.dirty);});
 await page.waitForFunction(()=>document.querySelector('.program-monitor video')?.readyState>=2);
 await page.screenshot({path:join(output,'editor-verified.png')});
 report.checks.push('real ProgramMonitor decodes media','actual track command -> undo -> redo preserves dirty state','same document and unsaved edit survive container migration; reload rejects dirty','actual save clears dirty; explicit reload retains saved edit; restore and save unmuted');
 await writeFile(join(output,'editor-result.json'),JSON.stringify(report,null,2));console.log(JSON.stringify(report));
}catch(error){report.failure=String(error);await writeFile(join(output,'editor-failure-'+Date.now()+'.json'),JSON.stringify(report,null,2));throw error}finally{await browser.close()}
