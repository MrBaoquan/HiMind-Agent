// Injected production SDK with a deterministic native adapter. This verifies
// cancellation/stream client logic; it is not a native plugin business receipt.
import assert from 'node:assert/strict';
import {readFile,writeFile,mkdir} from 'node:fs/promises';
import {resolve} from 'node:path';
import {chromium} from 'playwright';
const output=resolve(process.env.HIMIND_RUNTIME_SDK_EVIDENCE || '../.himind/long-tasks/20261202-agent-ia-theme/evidence/round48-runtime-sdk-browser');
await mkdir(output,{recursive:true});
const shell=await readFile('../integrations/plugin-view/shell.js','utf8');
const browser=await chromium.launch({headless:true,channel:'msedge'}),page=await browser.newPage();
const checks=[];
try{
 await page.addInitScript(`(()=>{
 const metadata={title:'SDK',hosted:false,media_base:'http://127.0.0.1:18183'},stylesheet='';
 window.__calls=[];window.__pending=new Map();window.__watchCount=0;window.__unhandled=[];
 window.addEventListener('unhandledrejection',event=>window.__unhandled.push(String(event.reason)));
 window.__TAURI_INTERNALS__={invoke:async(command,args)=>{
  window.__calls.push({command,args});
  if(command==='plugin_view_window_action')return {};
  if(command==='cancel_plugin_view_capability'){window.__pending.get(args.requestId)?.(null);return true;}
  if(args.capabilityId==='test.slow')return new Promise(resolve=>window.__pending.set(args.requestId,resolve));
  if(args.capabilityId==='test.reject-cancel')return new Promise((resolve,reject)=>window.__pending.set(args.requestId,()=>reject('plugin invocation canceled')));
  if(args.capabilityId==='test.held-native-reply')return new Promise((_,reject)=>{window.__rejectHeldReply=reject;});
  if(args.capabilityId==='test.watch'){const sequence=++window.__watchCount;return {schema:'himind.plugin-job.v1',cursor:sequence,events:[{sequence}],terminal:sequence===2,job:{status:sequence===2?'completed':'running'}};}
  return {ok:true};
 }};
 ${shell}
 })();`);
 await page.route('http://sdk.test/**',route=>route.fulfill({contentType:'text/html',body:'<!doctype html><body><main>SDK</main></body>'}));
 await page.goto('http://sdk.test/');
 const result=await page.evaluate(async()=>{
  const first=await HiMindView.callCapability('test.read',{name:'one'});
  const controller=new AbortController();const pending=HiMindView.callCapability('test.slow',{}, {signal:controller.signal}).catch(error=>error.name);
  await new Promise(resolve=>setTimeout(resolve,0));controller.abort();const canceled=await pending;
  const rejectedController=new AbortController();const rejectedPending=HiMindView.callCapability('test.reject-cancel',{}, {signal:rejectedController.signal}).catch(error=>error.name);
  await new Promise(resolve=>setTimeout(resolve,0));rejectedController.abort();const rejectedCancel=await rejectedPending;
  const heldController=new AbortController();
  const held=HiMindView.callCapability('test.held-native-reply',{}, {signal:heldController.signal}).catch(error=>error.name);
  heldController.abort();
  const heldBeforeNativeReply=await Promise.race([held,new Promise(resolve=>setTimeout(()=>resolve('native reply still required'),100))]);
  window.__rejectHeldReply(new Error('late native rejection'));
  await held;
  await new Promise(resolve=>setTimeout(resolve,0));
  const updates=[];const terminal=await HiMindView.watchJob({capabilityId:'test.watch',input:{job_id:'one'},onChange:job=>updates.push(job.status)});
  const before=window.__calls.length;const stopped=new AbortController();stopped.abort();let rejected;
  try{await HiMindView.callCapability('test.never',{}, {signal:stopped.signal});}catch(error){rejected=error.name;}
  const unstarted=window.__calls.length===before;
  const resource=HiMindView.resourceUrl({stream_url:'http://127.0.0.1:18183/plugin-media?ticket=fixture'});
  let badResource=false;try{HiMindView.resourceUrl({stream_url:'http://127.0.0.1:9999/plugin-media?ticket=fixture'});}catch{badResource=true;}
  const blob=HiMindView.resourceUrl({base64:btoa('small fixture'),mime:'text/plain'});const blobText=await (await fetch(blob)).text();HiMindView.releaseResource(blob);
  let missingJobId=false;try{await HiMindView.submitJob('test.submit',{});}catch{missingJobId=true;}
  await HiMindView.submitJob('test.submit',{name:'job'},{requestId:'stable-job-request'});
  return {first,canceled,rejectedCancel,heldBeforeNativeReply,unhandled:window.__unhandled,updates,terminal,rejected,unstarted,resource,badResource,blobText,missingJobId,calls:window.__calls};
 });
 assert.equal(result.first.ok,true);checks.push('call uses correlated request ID');
 const slow=result.calls.find(call=>call.args?.capabilityId==='test.slow');
 const cancel=result.calls.find(call=>call.command==='cancel_plugin_view_capability');
 assert.equal(slow.args.requestId,cancel.args.requestId);assert.equal(result.canceled,'AbortError');checks.push('AbortSignal cancels the same native request');
 assert.equal(result.rejectedCancel,'AbortError');checks.push('native rejection after cancellation becomes AbortError');
 const heldCall=result.calls.find(call=>call.args?.capabilityId==='test.held-native-reply');
 assert.deepEqual(result.calls.filter(call=>call.command==='cancel_plugin_view_capability'&&call.args.requestId===heldCall.args.requestId).length,1);
 assert.equal(result.heldBeforeNativeReply,'AbortError');assert.deepEqual(result.unhandled,[]);checks.push('abort settles before native reply and consumes late native rejection');
 assert.deepEqual(result.updates,['running','completed']);assert.equal(result.terminal.status,'completed');
 const watches=result.calls.filter(call=>call.args?.capabilityId==='test.watch');assert.deepEqual(watches.map(call=>call.args.input.cursor),[0,1]);checks.push('event cursor resumes and terminal stops observation');
 assert.equal(result.rejected,'AbortError');assert.equal(result.unstarted,true);checks.push('pre-aborted call never starts');
 assert(result.resource.startsWith('http://127.0.0.1:18183/plugin-media?'));assert(result.badResource);assert.equal(result.blobText,'small fixture');checks.push('resource helper binds host origin and keeps bounded legacy Blob fallback');
 assert(result.missingJobId);assert.equal(result.calls.find(call=>call.args?.capabilityId==='test.submit').args.input.request_id,'stable-job-request');checks.push('job submission requires stable idempotency ID');
 await writeFile(resolve(output,'result.json'),JSON.stringify({kind:'mock native adapter; actual injected SDK',checks,result},null,2));
 console.log(`PASS ${checks.length} runtime SDK browser scenarios`);
}finally{await browser.close();}
