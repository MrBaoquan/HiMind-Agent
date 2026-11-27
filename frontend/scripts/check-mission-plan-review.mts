import assert from 'node:assert/strict';
import { missionWorkspaceReview } from '../src/pages/missionPlanReview.ts';
import type { MissionEvent, MissionView } from '../src/services/agentApi';

const mission = {
  mission_id: 'review-mission', workspace: { root: 'E:/host/candidate' },
  handoff: { source_client: 'scheduler-candidate', source_reference: 'schedule:manual:review' },
} as MissionView;
const event = {
  event_type: 'mission_workspace_prepared', mission_id: mission.mission_id,
  payload: {
    workspace_receipt_sha256: 'a'.repeat(64),
    workspace_receipt: {
      schema_version: 'mission_prepared_workspace.v1', mission_id: mission.mission_id, expected_plan_revision: 0,
      target: {mission_id: mission.mission_id, occurrence_id: 'schedule:manual:review', project_id: 'project-1', workspace_id: 'workspace-1', workspace: {root:'C:/source'}},
      candidate: {occurrence_id:'schedule:manual:review',source_root:'C:/source', candidate_root:'E:/host/candidate', source_head:'b'.repeat(40), baseline_head:'c'.repeat(40)},
    },
  },
} as unknown as MissionEvent;
let passed = 0;
function check(name: string, fn: () => void) { fn(); passed++; console.log('PASS '+name); }
const changed = (change: (value: any) => void) => {const next=structuredClone(event);change(next);return next;};
check('uses exact current host provenance', () => assert.deepEqual(missionWorkspaceReview(mission,[event]),{
  sourceRoot:'C:/source',candidateRoot:'E:/host/candidate',projectId:'project-1',workspaceId:'workspace-1',sourceHead:'b'.repeat(40),baselineHead:'c'.repeat(40),receiptSha256:'a'.repeat(64),
}));
check('no event never guesses source identity',()=>assert.equal(missionWorkspaceReview(mission,[]),null));
check('rejects event belonging to another mission',()=>assert.equal(missionWorkspaceReview(mission,[changed(x=>x.mission_id='other')]),null));
check('rejects receipt belonging to another mission',()=>assert.equal(missionWorkspaceReview(mission,[changed(x=>x.payload.workspace_receipt.mission_id='other')]),null));
check('rejects target belonging to another mission',()=>assert.equal(missionWorkspaceReview(mission,[changed(x=>x.payload.workspace_receipt.target.mission_id='other')]),null));
check('rejects changed workspace candidate',()=>assert.equal(missionWorkspaceReview({...mission,workspace:{...mission.workspace,root:'E:/other'}},[event]),null));
check('rejects another occurrence',()=>assert.equal(missionWorkspaceReview(mission,[changed(x=>x.payload.workspace_receipt.target.occurrence_id='other')]),null));
check('rejects candidate for another occurrence',()=>assert.equal(missionWorkspaceReview(mission,[changed(x=>x.payload.workspace_receipt.candidate.occurrence_id='other')]),null));
check('rejects nonzero preparation revision',()=>assert.equal(missionWorkspaceReview(mission,[changed(x=>x.payload.workspace_receipt.expected_plan_revision=1)]),null));
check('rejects mismatch between source and frozen target',()=>assert.equal(missionWorkspaceReview(mission,[changed(x=>x.payload.workspace_receipt.target.workspace.root='C:/other')]),null));
check('rejects same source and candidate',()=>assert.equal(missionWorkspaceReview(mission,[changed(x=>{x.payload.workspace_receipt.candidate.source_root='E:/host/candidate';x.payload.workspace_receipt.target.workspace.root='E:/host/candidate';})]),null));
check('rejects incomplete receipt fingerprint',()=>assert.equal(missionWorkspaceReview(mission,[changed(x=>x.payload.workspace_receipt_sha256='a'.repeat(16))]),null));
check('rejects missing workspace identity',()=>assert.equal(missionWorkspaceReview(mission,[changed(x=>delete x.payload.workspace_receipt.target.workspace_id)]),null));
check('rejects malformed payload without crashing',()=>assert.equal(missionWorkspaceReview(mission,[changed(x=>x.payload.workspace_receipt=[])]),null));
check('rejects unknown receipt schema',()=>assert.equal(missionWorkspaceReview(mission,[changed(x=>x.payload.workspace_receipt.schema_version='future.v2')]),null));
check('normalizes local Windows path spelling only',()=>assert.ok(missionWorkspaceReview({...mission,workspace:{...mission.workspace,root:'e:\\HOST\\candidate\\'}},[event])));
check('skips unmatched receipt and retains matching host provenance',()=>assert.ok(missionWorkspaceReview(mission,[event,changed(x=>x.payload.workspace_receipt.candidate.candidate_root='E:/other')])));
const scheduled = {
  schema_version:'scheduled_workspace_preparation_review.v1',provenance:'validated_host_snapshot',
  mission_id:mission.mission_id,occurrence_id:mission.handoff!.source_reference,
  project_id:'project-1',workspace_id:'workspace-1',source_root:'C:/source',candidate_root:mission.workspace.root,
  source_head:'b'.repeat(40),baseline_head:'c'.repeat(40),source_manifest_sha256:'d'.repeat(64),receipt_sha256:'a'.repeat(64),
};
check('scheduled snapshot receipt uses the same host provenance presentation',()=>assert.deepEqual(missionWorkspaceReview(mission,[],scheduled),missionWorkspaceReview(mission,[event])));
check('existing matching manual receipt remains authoritative for its own view',()=>assert.deepEqual(missionWorkspaceReview(mission,[event],{...scheduled,source_root:'C:/other'}),missionWorkspaceReview(mission,[event])));
for (const [key,value] of [
  ['schema_version','future.v2'],['provenance','model_report'],['mission_id','other'],['occurrence_id','other'],
  ['candidate_root','E:/other'],['source_root',''],['source_root',mission.workspace.root],['project_id',''],
  ['workspace_id',''],['source_manifest_sha256','bad'],['receipt_sha256','bad'],
] as const) check(`rejects scheduled preparation mismatched ${key}=${value}`,()=>assert.equal(missionWorkspaceReview(mission,[],{...scheduled,[key]:value}),null));
check('scheduled proof cannot display after the open workspace changes',()=>assert.equal(missionWorkspaceReview({...mission,workspace:{...mission.workspace,root:'E:/other'}},[],scheduled),null));
check('scheduled proof cannot display without exact occurrence context',()=>assert.equal(missionWorkspaceReview({...mission,handoff:null},[],scheduled),null));
check('scheduled proof cannot display after its source client changes',()=>assert.equal(missionWorkspaceReview({...mission,handoff:{...mission.handoff!,source_client:'codex'}},[],scheduled),null));
check('scheduled preparation rejects arrays and missing records',()=>{assert.equal(missionWorkspaceReview(mission,[],[]),null);assert.equal(missionWorkspaceReview(mission,[],null),null);});
console.log(JSON.stringify({passed,failed:0}));
