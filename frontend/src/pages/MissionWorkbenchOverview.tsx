import { useMemo, useState } from 'react';
import { ArrowRight, CircleAlert, CircleCheck, Clock3, GitBranch, Play, ShieldCheck } from 'lucide-react';
import type { MissionEvent, MissionView } from '../services/agentApi';
import { missionFailureSummary, missionSchedulingWait, taskFailureReason } from './missionView';
import type { MissionTaskSelection, MissionWorkbench, MissionWorkbenchTab } from './missionWorkbench';

const PAGE_SIZE = 12;

export function MissionWorkbenchOverview({ mission, model, events, fresh, onSelect, onView }: {
  mission: MissionView; model: MissionWorkbench; events: MissionEvent[]; fresh: boolean;
  onSelect: (selection: MissionTaskSelection) => void;
  onView: (view: MissionWorkbenchTab, taskId?: string) => void;
}) {
  const [showCompleted, setShowCompleted] = useState(false);
  const [limit, setLimit] = useState(PAGE_SIZE);
  const rows = useMemo(() => {
    const facts = [...model.facts.values()];
    const order = (item: typeof facts[number]) => {
      if (item.task.status === 'failed' || item.uncertain) return 0;
      if (item.live) return 1;
      if (['awaiting_verification', 'running'].includes(item.task.status)) return 2;
      if (item.task.status === 'blocked') return 3;
      if (['completed', 'canceled'].includes(item.task.status)) return 5;
      return 4;
    };
    return facts.sort((a, b) => order(a) - order(b));
  }, [model]);
  const ended = rows.filter(({ task }) => ['completed', 'canceled'].includes(task.status));
  const open = rows.filter(({ task }) => !['completed', 'canceled'].includes(task.status));
  const visible = showCompleted || !open.length ? rows : open;
  const preview = visible.slice(0, limit);
  const hasExecution = rows.some(({ task }) => task.attempt_run_id || task.verification_run_id);

  return <div className="mission-overview">
    {mission.objective ? <section className="mission-overview-objective" aria-label="任务目标">
      <h3>任务目标</h3><p>{mission.objective}</p>
    </section> : null}
    {rows.length ? <section aria-labelledby="mission-overview-task-heading">
      <header className="mission-overview-list-head">
        <div><h3 id="mission-overview-task-heading">子任务</h3><span>{open.length} 项待完成{ended.length ? ' · ' + ended.length + ' 项已结束' : ''}</span></div>
        <div className="mission-overview-tools">
          {open.length > 0 && ended.length > 0 ? <button type="button" className="btn btn-quiet" aria-pressed={showCompleted} onClick={() => {
            setShowCompleted(value => !value); setLimit(PAGE_SIZE);
          }}>{showCompleted ? '隐藏已结束' : '显示已结束'}</button> : null}
          <button type="button" className="btn btn-quiet" onClick={() => onView('graph')}><GitBranch size={15} aria-hidden="true" />查看依赖</button>
        </div>
      </header>
      <ul className="mission-overview-task-list">
        {preview.map(({ task, role, label, live, verification, upstream, uncertain }) => {
          const id = task.spec.id;
          const failed = task.status === 'failed';
          const complete = task.status === 'completed';
          const Icon = failed || uncertain ? CircleAlert : live ? (verification ? ShieldCheck : Play) : complete ? CircleCheck : Clock3;
          const tone = failed || uncertain ? 'attention' : live ? 'active' : complete ? 'success' : 'neutral';
          const reason = failed ? missionFailureSummary(taskFailureReason(events, id)) : fresh && !upstream.length && ['ready', 'blocked'].includes(task.status)
            ? missionSchedulingWait(mission, id, events) : '';
          return <li key={id} data-overview-task={id} data-tone={tone}>
            <div className="mission-overview-task-head">
              <Icon className="mission-overview-task-icon" size={17} aria-hidden="true" />
              <button type="button" className="btn btn-quiet mission-overview-task-name" onClick={() => onSelect({ id })}>{task.spec.title}</button>
              <span className="mission-overview-task-state">{label}</span>
            </div>
            {role ? <p className="mission-overview-task-role">{role}</p> : null}
            {upstream.length ? <div className="mission-overview-dependencies">
              <span>{task.status === 'proposed' ? '前置任务' : '等待前置验收'}</span>
              {upstream.map(parent => model.byId.has(parent)
                ? <button className="btn btn-quiet" type="button" key={parent} onClick={() => onSelect({ id: parent })}>{model.byId.get(parent)!.spec.title}</button>
                : <span key={parent} className="muted">缺少记录 · {parent}</span>)}
            </div> : null}
            {reason ? <p className="mission-overview-task-reason">{reason}</p> : null}
            {task.attempt_run_id || task.verification_run_id ? <div className="mission-overview-tools mission-overview-task-links">
              <button type="button" className="btn btn-quiet" onClick={() => onView('timeline', id)}>查看该任务的执行记录 <ArrowRight size={13} aria-hidden="true" /></button>
              {task.verification_run_id ? <button type="button" className="btn btn-quiet" onClick={() => onSelect({ id, part: 'verification' })}>查看独立验收</button> : null}
            </div> : null}
          </li>;
        })}
      </ul>
      {preview.length < visible.length ? <button type="button" className="btn" onClick={() => setLimit(value => value + PAGE_SIZE)}>显示更多子任务（还有 {visible.length - preview.length} 项）</button> : null}
    </section> : <p className="mission-overview-empty">生成计划后，这里会显示子任务和前置关系。</p>}
    {hasExecution && !fresh ? <p className="muted">当前执行状态待核实。仍可查看已取得的记录。</p> : null}
  </div>;
}
