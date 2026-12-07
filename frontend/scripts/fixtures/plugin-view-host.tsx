import React, {useState} from 'react';
import {createRoot} from 'react-dom/client';
import {PluginViewSurface} from '../../src/pages/PluginViewSurface';
import {Shell} from '../../src/components/Shell';
import type {PluginViewState} from '../../src/services/pluginViewHost';
import '../../styles.css';
import '../../src/components/SecondaryWorkspace.css';

const callbacks = new Map(), events = new Map(); let sequence = 0;
const requestedDetached = location.search.includes('detached');
let state: PluginViewState = {plugin_id:'com.himind.work-log',view_id:'work-log.timeline',instance_id:'native-fixture',presentation:requestedDetached?'detached':'embedded',visible:true,dirty:false,closed:false,supported:['embedded','detached']};
let opened = requestedDetached;
const view={plugin_id:state.plugin_id,plugin_name:'工作日志',view_id:state.view_id,title:'工作日志',short_title:'工作日志',icon:'notebook',order:0,presentation:{default:'detached' as const}};
const fullShell=location.search.includes('full-shell');
if(fullShell && !localStorage.getItem('himind.plugin-applications.pins.v1'))localStorage.setItem('himind.plugin-applications.pins.v1',JSON.stringify([view.plugin_id+':'+view.view_id]));
Object.assign(window, {__requests:[],__state:state,__TAURI_EVENT_PLUGIN_INTERNALS__:{unregisterListener(){}},__TAURI_INTERNALS__:{
  transformCallback:fn => {const id=++sequence;callbacks.set(id,fn);return id;},
  invoke:async(command,args) => {
    if(command==='plugin:event|listen'){events.set(args.event,args.handler);return sequence;}
    if(command==='plugin:event|unlisten')return;
    if(command!=='plugin_view_host')throw Error('Unexpected fixture command '+command);
    const request=args.request;window.__requests.push(request);
    if(window.__reject)throw Error('PLUGIN_VIEW_BUSY');
    if(request.action==='open' && !opened){
      opened=true;
      state={...state,instance_id:'native-fixture-'+sequence++,presentation:request.initial_presentation ?? 'detached',visible:false,closed:false};
    }
    if(request.action==='detach')state={...state,presentation:'detached',visible:true};
    if(request.action==='attach')state={...state,presentation:'embedded',visible:false};
    if(request.action==='place')state={...state,visible:!!request.bounds};
    if(request.action==='close'){state={...state,closed:true,visible:false};opened=false;}
    window.__state=state;return {...state};
  },
}});
function Fixture(){
  const [live,setLive]=useState<PluginViewState|null>(state),[active,setActive]=useState(true),[overlay,setOverlay]=useState(false);
  const [page,setPage]=useState('builtin-ai');
  Object.assign(window,{__dirty:()=>setLive({...state,dirty:true}),__setTheme:(dark:boolean)=>document.documentElement.style.colorScheme=dark?'dark':'light'});
  if(fullShell){
    Object.assign(window,{__page:page,__fromPlugin:()=>{state={...state,presentation:'embedded',visible:false};callbacks.get(events.get('plugin-view-host-activate'))?.({payload:state});}});
    const noop=()=>{};
    return <Shell currentPage={page as any} approvalCount={0} workflowApprovalCount={0} identity={null} dashboardEnabled={false} agentVersion="fixture" updateBusy={false} currentTask={null} activeRunCount={0} activeRun={null} quickPluginViews={[view]} onNavigate={target=>setPage(typeof target==='string'?target:target.page)} onPluginViewError={error=>{window.__pluginError=String(error)}} onOpenPluginView={async()=>{throw Error('legacy route used')}} onOpenSettings={()=>setPage('settings')} onOpenDashboard={noop} onOpenBuiltinAi={noop} onCheckUpdate={noop} onOpenAgentDirectory={noop} onQuit={noop}><div /></Shell>;
  }
  return <main style={{position:'fixed',inset:0,display:'flex',flexDirection:'column',background:'var(--bg)'}}>
    <nav style={{height:48,display:'flex',gap:8,flexShrink:0}}><button onClick={()=>setActive(value=>!value)}>切换区域</button><button onClick={()=>setOverlay(true)}>测试弹层</button></nav>
    {live ? <PluginViewSurface state={live} active={active} onState={setLive} onClosed={()=>setLive(null)} /> : null}
    {overlay?<section role="dialog" aria-label="测试弹层" style={{position:'fixed',inset:'25%',background:'var(--surface)',zIndex:10}}><button onClick={()=>setOverlay(false)}>完成</button></section>:null}
  </main>;
}
createRoot(document.getElementById('root')!).render(<Fixture/>);
