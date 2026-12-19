// In-memory counterpart for the conversation entry only. Never dispatches an executor.
import { agentApi } from '../../src/services/agentApi';
const role = {role_id:'builder',label:'工程实现',optional:false,recommended_executor:'personal.codex',recommended_service_id:'',recommended_model:'',availability:'available'};
const executor = {executor:'personal.codex',label:'Codex',available:true,models:[]};
const pin = {workflow_id:'fixture-team',workflow_version:'1.0.0',workflow_sha256:'sha',entrypoint:'start'};
const spec = {id:'build',title:'验证安装包',objective:'确认安装包可运行',depends_on:[],read_paths:['.'],write_paths:['frontend'],
  acceptance_criteria:['完成验证'],required_checks:[],execution:{role_id:'builder',executor:'personal.codex',service_id:'',model:''},repair_of:''};
const key = 'test:conversation-mission';
const read = () => JSON.parse(localStorage.getItem(key)||'null');
const save = m => {localStorage.setItem(key,JSON.stringify(m));return m;};
export function mockConversationMissions(){
  window.teamRequests=[];
  agentApi.conversationMissions=async source=>{ const m=read();return m?.handoff.source_reference===source?[m]:[];};
  agentApi.localActivity=async()=>[];
  agentApi.createMissionIntent=async input=>{
    window.teamRequests.push(input);
    const m=save({schema_version:'mission.v1',mission_id:'mission_fixture',title:input.title,objective:input.objective,workspace:input.workspace,
      status:'awaiting_assignment',acceptance_criteria:input.acceptance_criteria,plan_revision:0,plan_sha256:'',plan_summary:'',required_acceptance:[],
      proposed_tasks:[],budget:null,usage:null,workflow:pin,assignment:null,confirmation:null,tasks:[],created_at:new Date().toISOString(),updated_at:new Date().toISOString(),
      handoff:{...input},plan_mode:'generated'});
    if(window.loseMissionReceipt){window.loseMissionReceipt=false; throw Error('模拟创建回执丢失');}
    return m;
  };
  agentApi.missionAssignmentOptions=async()=>({...pin,source:'workflow',experts:[],roles:[role],executors:[executor]});
  agentApi.assignMissionRoles=async(_id,input)=>save({...read(),assignment:input,status:'planned'});
  const events=[];
  window.proposeChange=()=>{
    const m=read();
    const proposal={mission_id:m.mission_id,request_id:'proposal-1',instruction_request_id:'instruction-1',expected_plan_revision:m.plan_revision,
      expected_plan_sha256:m.plan_sha256,summary:'增加安装验证',added_tasks:[],added_roles:[],updates:[],cancel_task_ids:[],required_acceptance:[]};
    events.push({event_id:'change-1',mission_id:m.mission_id,sequence:1,event_type:'mission_plan_change_proposed',payload:{proposal,status:'awaiting_confirmation'}});
  };
  agentApi.missionSnapshot=async(_id,after=0)=>({mission:read(),cursor:events.length,events:events.filter(e=>e.sequence>after),requires_snapshot:false});
  agentApi.generateMissionPlan=async(_id,revision)=>save({...read(),status:'awaiting_confirmation',plan_revision:revision+1,plan_sha256:'b'.repeat(64),proposed_tasks:[spec],plan_summary:'完成检查及独立验证'});
  agentApi.confirmMissionPlan=async(_id,hash,ids,paths)=>{
    window.teamConfirmation={hash,ids,paths};
    return save({...read(),status:'active',confirmation:{plan_sha256:hash,selected_task_ids:ids,approved_paths:paths,
      approved_absolute_read_paths:[],approved_absolute_write_paths:[],confirmed_by:'fixture',confirmed_at:new Date().toISOString()},
      tasks:[{spec,status:'running',attempt_run_id:'build-1',verification_run_id:'',verification_passed:null,evidence_refs:[]}]});
  };
  window.finishTeam=()=>save({...read(),status:'completed',tasks:[{spec,status:'completed',attempt_run_id:'build-1',verification_run_id:'qa-1',verification_passed:true,evidence_refs:[]}]});
  agentApi.saveMissionWorkflow=async(id,workflow,version,name,entry)=>{
    window.savedMethod={id,workflow,version,name,entry};
    return {package:{name,version}};
  };
  agentApi.listMissions=async()=>{
    const m=read(); if(!m)return [];
    const other=(title,project)=>({...m,title,mission_id:title,handoff:{...m.handoff,source_reference:JSON.stringify([project,'managed:workspace-preview-followup'])}});
    return [m,other('同项目验收','fixture-project'),other('外部项目验收','not-this-project')];
  };
}
