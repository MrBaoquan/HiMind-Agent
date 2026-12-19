import { useState } from 'react';
import { agentApi, type MissionView } from '../services/agentApi';
import { formatError } from '../types';
import { CollaborationDialog } from './CollaborationDialog';
import { criteriaLines, oneLine, readLocal, requestsReadOnly, writeLocal } from './missionConversation';

export function MissionDraftEditor({ mission, close, onSaved }: {
  mission: MissionView; close: () => void; onSaved: (mission: MissionView) => void;
}) {
  // Keep the original revision even if the surrounding workbench polls a newer plan.
  const [base] = useState(mission);
  const key = 'mission-revision:' + base.mission_id + ':' + base.plan_revision;
  const [draft, set] = useState(() => readLocal<{goal: string; checks: string}>(key)
    ?? {goal: base.objective, checks: base.acceptance_criteria.join('\n')});
  const [error, setError] = useState('');
  const [busy, setBusy] = useState(false);
  const changed = base.plan_revision !== mission.plan_revision || base.plan_sha256 !== mission.plan_sha256
    || base.status !== mission.status || base.workspace.permission_mode !== mission.workspace.permission_mode;
  const restricted = requestsReadOnly([draft.goal,draft.checks].join('\n')) && base.workspace.permission_mode !== 'read_only';
  function edit(next: typeof draft) { set(next); setError(writeLocal(key, next) ? '' : '无法保存本机草稿'); }
  async function save() {
    if (busy || changed || restricted || !draft.goal.trim()) return;
    setBusy(true);
    try {
      const updated = await agentApi.reviseMissionDraft(base, oneLine(draft.goal), criteriaLines(draft.checks));
      writeLocal(key); onSaved(updated); close();
    } catch (cause) { setError(formatError(cause, '修订未确认，请刷新后核对。')); }
    finally { setBusy(false); }
  }
  return <CollaborationDialog titleId="revise-mission-title" onClose={() => { if (!busy) close(); }}>
    <section className="collaboration-create-dialog">
      <header><h2 id="revise-mission-title">修订协作需求</h2></header>
      <div className="collaboration-create-fields">
        <label>任务目标<textarea value={draft.goal} maxLength={2000} disabled={busy} onChange={e=>edit({...draft,goal:e.target.value})}/></label>
        <label>完成标准<textarea value={draft.checks} disabled={busy} onChange={e=>edit({...draft,checks:e.target.value})}/></label>
        <small>保留目录和指派，原计划作废，需重新生成和确认。</small>
        {restricted && <p role="alert">当前任务有写入权限。请返回对话使用只读复核。</p>}
        {changed && <p role="alert">任务已变化，请核对最新版本。</p>}
        {error && <p role="alert">{error}</p>}
      </div>
      <footer><button className="btn" type="button" disabled={busy} onClick={close}>返回</button>
        <button className="btn btn-primary" type="button" disabled={busy || changed || restricted || !draft.goal.trim()
          || (oneLine(draft.goal) === base.objective && JSON.stringify(criteriaLines(draft.checks)) === JSON.stringify(base.acceptance_criteria))}
          onClick={()=>void save()}>保存修订</button></footer>
    </section>
  </CollaborationDialog>;
}
