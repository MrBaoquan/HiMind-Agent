import { RetainedRegionPages } from '../../src/components/RetainedRegionPages';
import {settingsRailKey,settingsRailNavigation} from '/src/settingsModel';
import React, {useEffect, useRef, useState} from 'react';
import {createRoot} from 'react-dom/client';
import {ConfirmProvider} from '/src/components/ConfirmDialog';
import {Shell} from '/src/components/Shell';
import {TaskCenterPage} from '/src/pages/TaskCenterPage';
import {InboxPage} from '/src/pages/InboxPage';
import {DashboardPage} from '/src/pages/DashboardPage';
import {AiProvidersPanel} from '/src/pages/AiProvidersPanel';
import {AiConnectionsPage} from '/src/pages/AiConnectionsPage';
import {WorkflowsPage} from '/src/pages/WorkflowsPage';
import {SchedulesPage} from '/src/pages/SchedulesPage';
import {WorkspaceRegistryPage} from '/src/pages/WorkspaceRegistryPage';
import {ExtensionsPage} from '/src/pages/ExtensionsPage';
import {InstalledPage} from '/src/pages/InstalledPage';
import {ExtensionDevelopmentPage} from '/src/pages/ExtensionDevelopmentPage';
import {SettingsWindow} from '/src/components/SettingsWindow';
import {SettingsPage} from '/src/pages/SettingsPage';
import {HelpCenterPage} from '/src/pages/HelpCenterPage';
import {EMPTY_TASK_CONTEXT, missionTodo} from '/src/pages/taskCenterModel';
import {useMissionCatalog} from '/src/pages/useMissionCatalog';
import {useWorkCatalog} from '/src/work/useWorkCatalog';
import {buildActionCatalog} from '/src/work/actionCatalog';
import {WorkPage} from '/src/pages/WorkPage';
import {agentApi} from '/src/services/agentApi';
import {managedSessions} from '/src/services/managedSessions';
import {helpApi} from '/src/services/help';
import '/styles.css';
const noop=()=>{};
const forbidden=async()=>{throw new Error('Read-only desktop UI fixture');};
const stamp='2026-11-17T02:00:00Z';
const productPreview = new URLSearchParams(location.search).has('product-preview');
const workPreview = new URLSearchParams(location.search).has('work-preview');
const emptyWork = new URLSearchParams(location.search).has('empty-work');
const scrollStress = new URLSearchParams(location.search).has('scroll-stress');
const conversationPreview = '/conversation?shell-entry&workspace-preview&product-preview';
const craftToolState = new URLSearchParams(location.search).get('craft-tools');
const craftClients = craftToolState === 'ready' ? [{
  target: 'codex', client_detected: true, state: 'imported', sync_state: 'synced',
  verification_status: 'client_load_verified', restart_required: false,
}] : [];
const craftTargets = craftToolState ? [{ id:'codex', name:'Codex', kind:'cli', detected:true, detection_message:'本机原生账号可用',
 config_path:'C:/fixture/codex.json',config_directory:'C:/fixture',config_format:'json',
 state:craftToolState === 'error' ? 'invalid_config' : 'configured', supported_transports:['stdio'],supports_auto_configure:true,
 supports_skills:false,skill_client_id:'',skill_client_name:'',restart_required:false,manual_snippet:'',config_preview:'',
 error:craftToolState === 'error' ? '配置无法读取' : '' }] : [];

const projects = [
  {id:'desktop',name:'项目看板',aliases:[],description:'项目检索与发布验收'},
  {id:'delivery',name:'交付工具',aliases:[],description:'安装包、回滚与发布记录'},
];
const paths = projects.map(project=>({id:'path:'+project.id,project_id:project.id,path:'C:/fixture/'+project.id,role:'root',source:'fixture',confidence:'verified',created_at:'1'}));
agentApi.workspaceRegistry=async()=>new URLSearchParams(location.search).has('empty-work') ? {projects:[],workspaces:[],tree:[],revision:'1',updated_at:'1'} : emptyWork ? {projects:[],workspaces:[],tree:[],revision:'1',updated_at:'1'}
  : {projects,workspaces:paths,tree:projects.map(project=>({project,paths:paths.filter(path=>path.project_id===project.id),children:[]})),revision:'1',updated_at:'1'};
window.desktopFixtureConnectorFailures=new URLSearchParams(location.search).has('connector-read-error')?1:0; agentApi.connectorStates=async()=>{if(window.desktopFixtureConnectorFailures>0){window.desktopFixtureConnectorFailures--;throw new Error('Fixture connector read failed')}return []};
agentApi.notificationChannels=async()=>({channels:(window as Window & { desktopFixtureNotificationChannels?: Array<{ id:string; kind:string; label:string; enabled:boolean; events:string[]; min_risk:string; configured:boolean }> }).desktopFixtureNotificationChannels || []});
agentApi.listWorkspaceCandidates=async()=>({candidates:[]});
helpApi.search=async()=>({items:[],issues:[]});
managedSessions.list=async ({project_id})=>{
  if (workPreview && window.desktopWorkFailure==='conversations') throw new Error('Fixture conversations unavailable');
  const sessions=!emptyWork && (!project_id || project_id==='desktop')?Array.from({length:scrollStress?24:1},(_,index)=>({
    session_id:index?`managed:fixture-${index}`:'managed:workspace-preview',project_id:'desktop',
    runtime_provider:'personal.codex',workspace_ref:paths[0].path,provider_session_id:index?`fixture-${index}`:'workspace-preview',
  })):[];
  const summaries=Object.fromEntries(sessions.map((session,index)=>[session.session_id,{
    title:index?`发布检查记录 ${index}`:'发布前检查',updated_at:String(1796004000-index),created_at:'1796004000',
  }]));
  return {sessions,total:sessions.length,summaries};
};
const registry=agentApi.workspaceRegistry;
agentApi.workConversationsPage=async input=>({...await managedSessions.list(input),schema_version:'work.conversations.v1',snapshot_id:'desktop-fixture',observed_at:stamp,omitted:0});
const releaseId='fixture.release';
const workflow={package:{id:releaseId,name:'发布前检查',version:'1.0.0',description:'构建验证与交付检查',steps:[],supported_runtimes:[],artifacts:[],inputs:[]},enabled:true,source:'local',view:null,metrics:{terminal_runs:0,completion_rate:0,average_duration_seconds:0,rework_runs:0,approval_count:0,feedback_wait_count:0}};
const otherWorkflow={...workflow,package:{...workflow.package,id:'fixture.backup',name:'备份检查'}};
// The demo plan runs at 18:00 UTC+08:00, regardless of the test browser's timezone.
const nextRelease = new Date();
nextRelease.setUTCHours(10, 0, 0, 0);
if (nextRelease.getTime() <= Date.now()) nextRelease.setUTCDate(nextRelease.getUTCDate() + 1);
const previousRun={run_id:'release-001',interaction_id:'',status:'succeeded',current_step_id:'',runtime_provider:'local',workspace_ref:'C:/fixture/desktop',steps:[],approvals:[],artifacts:[],error:'',created_at:'1796003900',updated_at:'1796004000'};
const previewWorkflowSnapshot={
  workflows:[otherWorkflow,workflow],
  runs:[{workflow_id:releaseId,workflow_name:workflow.package.name,run:previousRun}],
  library_issues:[],
};
const loadPreviewRun=async id=>{
  if(id!==previousRun.run_id) throw new Error('Unknown workflow run');
  return {run:previousRun,workflow,events:[],projections:[],interaction:null};
};
const workspace={root:'C:/fixture',enabled:true};
const mcp={servers:[],catalog:{entries:[],sources:[],warnings:[]},probes:{},loading:false,draft:null,busy:'',error:'',notice:'',confirmDelete:''};
agentApi.environmentStatus=async()=>({schema_version:1,root:{path:'C:/fixture/environments',source:'default',exists:true,platform:'windows'},tools:[],missing:[],plugins:[],warnings:[]});
agentApi.extensionDevelopmentReadiness=async()=>({ready:true,executor:'kernel',kernel:{go:{installed:true}},tools:[],warnings:[]});
const base={schema_version:'mission.v1',objective:'核对桌面布局',workspace:{root:'F:/some/long/workspace/desktop-review',read_scope:['.'],write_scope:[]},acceptance_criteria:['布局正确'],plan_revision:1,plan_sha256:'hash1',plan_summary:'计划',required_acceptance:[],proposed_tasks:[],budget:null,usage:null,handoff:{source_client:'codex',context_summary:''},workflow:null,assignment:null,confirmation:null,tasks:[],created_at:stamp,updated_at:stamp};
const missions=Array.from({length:12},(_,i)=>({...base,mission_id:'desktop-'+i,title:'桌面任务 '+i,status:'awaiting_confirmation'}));
missions[0].title+=' · '+ '很长的桌面任务标题'.repeat(12);
if (productPreview) missions[0].workspace.root='C:/fixture/desktop';
if (workPreview) { missions[1].status='active'; missions[1].tasks=[{spec:{id:'task-1'},status:'running',attempt_run_id:'desktop-attempt'}]; missions[2].status='waiting'; missions[3].status='queued'; missions[4].status='completed'; }
agentApi.listMissions=async()=>{if(workPreview&&window.desktopWorkFailure==='missions')throw new Error('Fixture missions unavailable');return emptyWork ? [] : missions};
agentApi.missionSnapshot=async(id)=>({mission:missions.find(m=>m.mission_id===id),events:[],cursor:0});
agentApi.getMediaProviderCatalog=async()=>({providers:[]});
const emptyActivity=async()=>{window.desktopFixtureLocalLoads=(window.desktopFixtureLocalLoads||0)+1;return []};
agentApi.localActivity=async()=>{if(workPreview&&window.desktopWorkFailure==='runs')throw new Error('Fixture runs unavailable');return workPreview&&!emptyWork?[{id:'desktop-attempt',workflow_run_id:'desktop-attempt',source:'workflow',title:'实际执行记录',status:'running',progress:null,mission_id:'desktop-1',mission_task_id:'task-1',created_at:stamp,updated_at:stamp}]:[]};
agentApi.workActionsSnapshot=async()=>{
 if(window.desktopWorkFailure==='conversation-actions')throw new Error('Fixture native actions unavailable');
 const state=window.desktopConversationRequests?[{session:{session_id:'managed:workspace-preview',project_id:'desktop',workspace_ref:'C:/fixture/desktop',provider_session_id:'workspace-preview',runtime_provider:'personal.codex'},title:'发布前检查',updated_at:'1796004000',turn_state:{as_of_sequence:42,active_turn:'native-turn',turn_id:'native-turn',outcome:''},paused_reason:null,active_item_id:null,queued_count:0,queue_revision:'0:0',owner_available:true,input_state:'available',requests:[{id:'native-question-1',turn_id:'native-turn',kind:'question'}]}]:[];
 return {schema_version:'work.actions.v1',states:state,total:state.length,complete:true,unknown_inputs:0};
};
const workflowProps={snapshot:{workflows:[],runs:[],library_issues:[{package_id:'com.himind.workflow.daily-work-log',version:'0.7.8',message:'workflow lock requires unavailable Plugin com.himind.work-log: plugin returned empty response'},{package_id:'com.himind.workflow.changed',version:'1',message:'workflow lock Plugin com.himind.example content changed'},{package_id:'unknown-package',version:'1',message:'invalid manifest: internal diagnostic'}]},mode:'library',loading:false,error:'',onRefresh:noop,onLoadRun:forbidden,onVerify:forbidden,onRevealArtifact:forbidden,onApprove:forbidden,onReject:forbidden,onResume:forbidden,onCancel:forbidden,onStart:forbidden,onPreflight:forbidden,onSaveCredentialFile:forbidden,onSaveCredentialSecret:forbidden,onInstallLocal:forbidden,onSetEnabled:forbidden,onRemove:forbidden,onRemoveDevelopment:forbidden,onPickDirectory:forbidden,onOpenExtensions:noop,onScheduleWorkflow:noop,onLoadPresets:async()=>({presets:[]}),onSavePreset:forbidden,onDeletePreset:forbidden};
function PersistentConversationProbe(){
 useEffect(()=>{window.desktopFixtureMounts=(window.desktopFixtureMounts||0)+1},[]);
 return <div hidden data-persistent-conversation />;
}
if (new URLSearchParams(location.search).has('theme-overlays')) workflowProps.onLoadPresets = async () => ({ presets: [{ id: 'overlay-preset', workflow_id: releaseId, label: '已有启动方案', input: {}, entrypoint: '', exitpoint: '', pinned: true, created_at: '1', updated_at: '1' }] });
function App(){
 const [page,setPage]=useState(productPreview && new URLSearchParams(location.search).get('page') || 'tasks'),[missionId,setMissionId]=useState('');
 const [settingsSection,setSettingsSection]=useState('general'),[settingsTab,setSettingsTab]=useState(null),[installedKind,setInstalledKind]=useState('workflow');
 const [taskView,setTaskView]=useState(),[taskRevision,setTaskRevision]=useState(0),[workflowId,setWorkflowId]=useState('');
 const [workView,setWorkView]=useState();
 const [runId,setRunId]=useState(''),[installedId,setInstalledId]=useState(''),[returnToTasks,setReturnToTasks]=useState(false),[returnToProjectActivity,setReturnToProjectActivity]=useState(false);
 const consumeTaskView=useRef(()=>setTaskView(undefined)).current;
 const activityContexts=useRef(new Map());
 const [aiState,setAiState]=useState('loading'),[workerOnline,setWorkerOnline]=useState(false);
 const [settingsAiTab,setSettingsAiTab]=useState('mcp');
 const saved=useRef(EMPTY_TASK_CONTEXT),save=useRef(c=>{saved.current=c}).current;
 const catalog=useMissionCatalog();
 const workCatalog=useWorkCatalog(catalog,productPreview||workPreview);
 window.desktopFixture={setAiState,setPage,setWorkerOnline};
 const navigate=target=>{
   window.desktopWorkTarget=target;
   if(typeof target!=='string'&&target.page==='builtin-ai'){location.assign(conversationPreview);return;}
   const next=typeof target==='string'?target:target.page;
   if(next==='work'&&typeof target!=='string'&&target.workView)setWorkView(current=>({view:target.workView,revision:(current?.revision||0)+1}));
   setMissionId(typeof target==='string'?'':target.missionId||'');
   if(next==='tasks'){setTaskView(typeof target==='string'?undefined:target.taskView);setTaskRevision(current=>current+1)}
   if(next==='workflows'){
     setWorkflowId(typeof target==='string'?'':target.workflowId||'');
     setRunId(typeof target==='string'?'':target.runId||'');
   }
   setReturnToTasks(false);
   setReturnToProjectActivity(false);
   setPage(next);
 };
 useEffect(()=>{const receive=event=>navigate(event.detail);window.addEventListener('fixture-navigate',receive);return()=>window.removeEventListener('fixture-navigate',receive);},[]);
 const todos=catalog.missions.flatMap(m=>{const t=missionTodo(m);return t?[t]:[]});
 const actions=buildActionCatalog({approvals:[],workflowRuns:[],missionTodos:todos,conversationActions:workCatalog.conversationActions,issues:[catalog.error,catalog.activityError||'',workCatalog.conversationActionsIssue],partial:catalog.loading||!workCatalog.conversationActionsComplete});
 const status={version:'test',mode:'connected',dashboard_enabled:true,dashboard_worker_online:workerOnline,current_task:null,provider:{available:true,enabled_by_user:true},dashboard_worker_error:'',dashboard_worker_reason_code:''};
 const ai=<AiProvidersPanel aiServices={aiState==='empty'||productPreview?{custom:{services:[]},managed:{available:false},clients:{targets:[]}}:null} loadError={aiState==='error'?'AI 服务读取失败，请重试':''} templates={null} onRefresh={()=>setAiState('loading')} onSaveAIService={forbidden} onRemoveAIService={forbidden} onCloneAIService={forbidden} onOpenAccount={noop} onFetchModels={forbidden} onFetchSavedModels={forbidden} onFetchBalance={forbidden}/>;
 const runtimeStatus=embedded=><DashboardPage embedded={embedded} status={status} providerStatus={status.provider} projectionSyncStatus={null} approvals={[]} remoteExecutionSettings={null} mcpTargets={[]} localUsage={null} localUsageRange="today" localUsageBusy={false} inferenceGateway={null} identity={{authorized:true,user_name:'桌面审查账号',state:'authorized'}} authorization={null} identityBusy={false} updateStatus={null} updateBusy={false} projectionRequeueBusy={false} onOpenDashboard={noop} onOpenWorkbenchSettings={noop} onRequeueProjectionDeadLetters={noop} onStartAuthorization={noop} onStartEnrollment={noop} onCancelAuthorization={noop} onOpenAuthorization={noop} onRefreshIdentity={noop} onRevokeAuthorization={noop} onLocalUsageRangeChange={noop} onRefreshLocalUsage={noop} onBindCodexToGateway={noop} bindingModeBusy={false} onCheckUpdate={noop} onDownloadUpdate={noop} onInstallUpdate={noop}/>;
 if (productPreview && page==='settings') return <SettingsWindow activeKey={settingsRailKey(settingsSection==='ai'?'ai':'settings',settingsSection,settingsAiTab)}
   onSelect={(section,field)=>{const next=settingsRailNavigation(section);setSettingsSection(next.panel==='ai'?'ai':next.section);setSettingsTab(field?.tab??next.tab);const tab=field?.aiTab??next.aiTab;if(tab)setSettingsAiTab(tab)}}>
   {settingsSection==='ai'?<AiConnectionsPage separateSections initialTab={settingsAiTab} onTabChange={setSettingsAiTab} identity={null} dashboardEnabled={false} targets={craftTargets} testResult={null} busyAction={null} aiServices={{custom:{services:[]},managed:{available:false},clients:{targets:craftClients}}} aiServiceTemplates={null} gatewayStatus={null} gatewayProfiles={[]} gatewayBusy={false} acpProfiles={null} onOpenAccount={()=>setSettingsSection('accounts')} onRefresh={noop} {...Object.fromEntries(['onSetBindingMode','onSaveGatewayProfile','onRemoveGatewayProfile','onRestartGateway','onStopGateway','onSetGatewayPort','onApplyTarget','onApplyAll','onRemoveAll','onRemoveTarget','onOpenDirectory','onTest','onSaveAIService','onSetCapabilityRoutes','onRemoveAIService','onCloneAIService','onImportAIClient','onRemoveAIClient','onFetchModels','onFetchSavedModels','onFetchBalance','onSaveAcpProfile','onSetAcpProfileEnabled','onRemoveAcpProfile'].map(name=>[name,forbidden]))}/>:<SettingsPage onNavigateSection={(section,tab)=>{setSettingsSection(section);setSettingsTab(tab??null)}} section={settingsSection} tab={settingsTab} runtimeStatus={runtimeStatus(true)} onTabChange={setSettingsTab} independentMode svnConnections={[]} logs={[]} updateBusy={false}
     settings={{rules:{},profile:'balanced',notification_mode:'popup'}} remoteExecutionSettings={{enabled:true,access_mode:'full_access',default_provider:'personal.codex'}}
     loginState={{status:'not_configured'}} remoteClients={{items:[]}} updateStatus={null}
     onOpenAiServices={()=>setSettingsSection('ai')} onOpenExtensions={()=>setPage('extensions')} onCheckUpdate={noop} onAutoStartChange={noop} onUpdatePreferences={noop}/>}
 </SettingsWindow>;
 return <Shell currentPage={page} approvalCount={0} workflowApprovalCount={actions.total} inboxComplete={actions.complete} identity={null} dashboardEnabled agentVersion="test" updateBusy={false} currentTask={null} activeRunCount={0} quickPluginViews={Array.from({length:Number(new URLSearchParams(location.search).get('plugin-app-count') ?? 12)},(_,i)=>{
   const main={plugin_id:'fixture.plugin.'+i,plugin_name:'插件 '+i,view_id:'main',title:['发布工具','交付检查','运行日志'][i]||'工具 '+i,icon:'app-window',order:i,short_title:['发布工具','交付检查','运行日志'][i]||'工具 '+i};
   return i===0 ? [main,{...main,view_id:'reports',title:'归档报告',short_title:'归档报告',primary:true,order:100},{...main,view_id:'details',title:'只读明细',short_title:'只读明细',quick_access:false}] : [main];
 }).flat()} onNavigate={target=>{
   if(productPreview && target==='builtin-ai'){location.assign(conversationPreview);return;}
   navigate(target);
 }} onOpenPluginView={(plugin,view)=>{if(sessionStorage.getItem('fixture-plugin-open-fails'))throw Error('Fixture plugin failed');sessionStorage.setItem('fixture-opened-plugin',JSON.stringify({plugin,view}));}} onOpenSettings={()=>setPage(productPreview?'settings':'ai')} onOpenDashboard={noop} onOpenBuiltinAi={noop} onCheckUpdate={noop} onOpenAgentDirectory={noop} onQuit={noop}>
 <PersistentConversationProbe />
 <div hidden={page!=='work'}><WorkPage catalog={workCatalog} requestedView={workView} onNavigate={navigate}/></div>
 <RetainedRegionPages currentPage={page}>{page==='work'?null:page==='tasks'?<TaskCenterPage currentTask={null} dashboardEnabled={false} missionCatalog={catalog} initialMissionId={missionId} requestedView={taskView} onViewRequestConsumed={consumeTaskView} onReturnToProjectActivity={productPreview&&returnToProjectActivity?()=>{setReturnToProjectActivity(false);navigate('workspaces')}:undefined} missionNavigationRevision={taskRevision} initialContext={saved.current} onOpenRuntimeStatus={()=>{if(!productPreview){setPage('dashboard');return}setSettingsSection('diagnostics');setSettingsTab('status');setPage('settings')}} onContextChange={save} onMissionSelectionChange={setMissionId} onLoadTaskHistory={emptyActivity} onLoadLocalActivity={emptyActivity} onOpenDashboard={noop} onOpenWorkflowLibrary={productPreview?()=>{navigate('workflows');setReturnToTasks(true)}:undefined} onOpenWorkflowRun={noop} onApproveRun={forbidden} onRejectRun={forbidden}/>
 :page==='inbox'?<InboxPage approvals={[]} workflowRuns={[]} missionTodos={todos} catalog={actions} onOpenConversation={navigate} onOpenMission={id=>{setMissionId(id);setPage('tasks')}} onRefresh={()=>{void workCatalog.refresh()}} onRespond={forbidden} onOpenWorkflowRun={noop} onOpenApprovalHistory={noop}/>
 :page==='dashboard'?runtimeStatus(false)
 :page==='workspaces'?<WorkspaceRegistryPage initialProjectId="desktop" missions={productPreview?missions:catalog.missions} activityContexts={activityContexts.current} workflowCenter={productPreview?previewWorkflowSnapshot:null} onOpenConversation={()=>location.assign(conversationPreview)} onOpenMission={productPreview?id=>{navigate({page:'tasks',missionId:id});setReturnToProjectActivity(true)}:undefined} onOpenWorkflowRun={productPreview?runId=>{navigate({page:'workflows',runId});setReturnToProjectActivity(true)}:undefined}/>
 :page==='workflows'?<WorkflowsPage {...workflowProps} mode={productPreview?'runs':'library'} initialWorkflowId={workflowId} initialRunId={runId} snapshot={productPreview?previewWorkflowSnapshot:workflowProps.snapshot} onLoadRun={productPreview?loadPreviewRun:forbidden} onManageInstallation={productPreview?id=>{setInstalledKind('workflow');setInstalledId(id);setPage('installed')}:undefined} onBackToTasks={returnToTasks?()=>{setReturnToTasks(false);setPage('tasks')}:returnToProjectActivity?()=>{setReturnToProjectActivity(false);setPage('workspaces')}:undefined} backLabel={returnToProjectActivity?'返回项目活动':undefined} onInspectPlugins={()=>setPage('installed')}/>
 :page==='schedules'?<SchedulesPage snapshot={previewWorkflowSnapshot} skills={[]} onRefreshWorkflows={noop} onLoadSchedules={async()=>({schedules:[{id:'release',name:'每日发布检查',target_id:releaseId,kind:'workflow',cron:'0 18 * * *',enabled:true,input:{},next_run_at:String(nextRelease.getTime() / 1000),last_run_id:previousRun.run_id,last_run_at:previousRun.updated_at,last_status:'succeeded',last_error:''}],target_kinds:['workflow'],timezone:'+0800'})} onLoadWorkspaceRegistry={registry} onLoadWorkflowPresets={async()=>({presets:[]})} onOpenWorkflow={workflowId=>navigate({page:'workflows',workflowId})} onOpenWorkflowRun={runId=>navigate({page:'workflows',runId})} onOpenExtensions={()=>setPage('extensions')} onLoadSkillRuns={async()=>({runs:[]})} onSaveSchedule={forbidden} onDeleteSchedule={forbidden} onRunTarget={forbidden} onRunSkill={forbidden} onPickDirectory={async()=>null} onPreflightWorkflow={forbidden}/>
 :page==='extensions'?<ExtensionsPage onRefresh={noop} errors={[]} plugins={[]} installedPlugins={[]} skills={[]} installedSkills={[]} workflows={[{workflow_id:releaseId,name:'发布前检查',version:'1.0.0',description:'构建验证与交付检查',source:'local'}]} installedWorkflows={[]} units={[]} instructionPacks={[]} experts={[]} expertCatalog={[]} installTargets={[]} workspace={workspace} extensionSources={{sources:[]}} extensionSourcesLoading={false} extensionSourcesError="" openSourcesRequest={0} openMcpRequest={0} mcp={mcp}/>
 :page==='development'?<ExtensionDevelopmentPage dashboardEnabled={false} workspace={workspace} sources={[]} workspaces={[{...workspace,name:'交付工具',available:true,valid:true,extension_count:0}]} projects={[]} remoteProjects={[]} pluginDrafts={[]} skillDrafts={[]} workflowDrafts={[]} expertDrafts={[]} instructionDrafts={[]} extensionActivations={[]} pluginSubmissions={[]} skillSubmissions={[]} workflowSubmissions={[]} availablePlugins={[]} invitations={[]} accountAuthorized={false} busyAction="" loading={false}/>
 :page==='installed'&&productPreview?<InstalledPage kind={installedKind} counts={{workflow:2}} dashboardEnabled onSelectKind={setInstalledKind}>
   {installedKind==='workflow'?<WorkflowsPage {...workflowProps} initialWorkflowId={installedId} snapshot={previewWorkflowSnapshot} onOpenAutomation={workflowId=>navigate({page:'workflows',workflowId})}/>:<WorkflowsPage {...workflowProps} snapshot={{workflows:[],runs:[],library_issues:[]}}/>}
 </InstalledPage>
 :page==='help'?<HelpCenterPage onClearSource={noop} onOpenConversation={()=>location.assign(conversationPreview)}/>
 :page==='ai'?ai
 :<h1>已装插件</h1>}</RetainedRegionPages>
 </Shell>;
}
createRoot(document.getElementById('root')).render(<ConfirmProvider><App/></ConfirmProvider>);
