import { useEffect, useMemo, useRef, useState } from 'react';
import { ArrowUpRight, Clock3 } from 'lucide-react';
import type { AgentActivityItem, MissionEvent } from '../services/agentApi';
import { activityStatusLabel } from './taskCenterModel';
import { MissionNativeRunEvents } from './MissionNativeRunEvents';
import { executionEventLabel } from './MissionExecutionOverview';
import { missionFailureSummary } from './missionView';
import { workbenchTaskEvents, type MissionTaskSelection, type MissionWorkbench } from './missionWorkbench';

const PAGE_SIZE = 40;
const KEY_EVENTS = new Set([
  'plan_proposed', 'plan_confirmed', 'mission_plan_change_proposed', 'mission_plan_change_applied',
  'mission_pause', 'mission_paused', 'mission_resume', 'mission_resumed', 'budget_extended',
  'task_dispatched', 'task_awaiting_verification', 'task_failed', 'task_completed',
  'verification_checks_completed', 'verification_started', 'host_verification_checked',
  'verification_failed', 'verification_retry_requested', 'task_repair_proposed',
  'mission_completed', 'mission_failed', 'mission_canceled',
]);

function runForEvent(event: MissionEvent) {
  const { payload, event_type } = event;
  const kind = event_type.replace(/\./g, '_');
  const implementation = typeof payload.implementation_run_id === 'string' ? payload.implementation_run_id : '';
  const verification = typeof payload.verification_run_id === 'string' ? payload.verification_run_id : '';
  if (['verification_started', 'host_verification_checked', 'verification_failed', 'task_completed'].includes(kind) && verification) return verification;
  if (['verification_preparing', 'verification_checks_completed', 'verification_checks_paused', 'verification_retry_requested'].includes(kind)) return implementation;
  return ['task_dispatched', 'task_awaiting_verification', 'task_failed', 'task_completed'].includes(kind) && typeof payload.run_id === 'string'
    ? payload.run_id : '';
}

function eventPart(event: MissionEvent) {
  const kind = event.event_type.replace(/\./g, '_');
  if (['verification_checks_completed', 'verification_checks_paused', 'verification_preparing', 'host_verification_checked'].includes(kind)) return 'checks' as const;
  if (['verification_started', 'verification_failed'].includes(kind) || kind === 'task_completed' && event.payload.verification_run_id) return 'verification' as const;
  if (kind === 'task_awaiting_verification') return 'implementation' as const;
  return undefined;
}

function RecordedTime({ value }: { value?: string | null }) {
  return value && Number.isFinite(Date.parse(value)) ? <time dateTime={value} title={value}>{new Date(value).toLocaleString()}</time>
    : <span className="muted">未上报</span>;
}

export function MissionExecutionTimeline({ model, missionId, events, activities, historyComplete, nativeTools, target, initialLane, initialAllEvents = false, visible, onSelect, onOpenRun }: {
  model: MissionWorkbench; missionId: string; events: MissionEvent[]; activities: AgentActivityItem[];
  historyComplete: boolean; nativeTools: boolean; target?: { id: string; revision: number };
  initialLane?: string; initialAllEvents?: boolean; visible: boolean;
  onSelect: (selection: MissionTaskSelection) => void; onOpenRun?: (id: string, lane: string, allEvents: boolean) => void;
}) {
  const grouped = useMemo(() => workbenchTaskEvents(events, missionId), [events, missionId]);
  const [openLanes, setOpenLanes] = useState<Record<string, boolean>>(() => initialLane === undefined ? {} : { [initialLane]: true });
  const [allEvents, setAllEvents] = useState(initialAllEvents);
  const [limits, setLimits] = useState<Record<string, number>>({});
  const [laneLimit, setLaneLimit] = useState(PAGE_SIZE);
  const laneRefs = useRef(new Map<string, HTMLDetailsElement>());
  const executions = new Map<string, AgentActivityItem[]>();
  for (const activity of activities) {
    if (activity.mission_id !== missionId || !activity.mission_task_id || !activity.workflow_run_id) continue;
    const lane = executions.get(activity.mission_task_id) ?? [];
    lane.push(activity);
    executions.set(activity.mission_task_id, lane);
  }
  const lanes = [...new Set([...grouped.keys(), ...executions.keys(), ...model.byId.keys()])];
  const visibleLanes = lanes.slice(0, laneLimit);
  for (const id of [target?.id, initialLane]) {
    if (id !== undefined && lanes.includes(id) && !visibleLanes.includes(id)) visibleLanes.push(id);
  }

  useEffect(() => {
    if (!target) return;
    const lane = laneRefs.current.get(target.id);
    if (lane) {
      lane.open = true;
      lane.scrollIntoView({ block: 'nearest' });
    }
  }, [target]);

  useEffect(() => {
    if (initialLane === undefined) return;
    const frame = requestAnimationFrame(() => laneRefs.current.get(initialLane)?.querySelector('summary')?.focus({ preventScroll: true }));
    return () => cancelAnimationFrame(frame);
  }, [initialLane]);

  const recent = useMemo(() => events.filter(event => event.mission_id === missionId && KEY_EVENTS.has(event.event_type.replace(/\./g, '_')))
    .sort((a, b) => b.sequence - a.sequence).slice(0, 8), [events, missionId]);

  const hasBoundRuns = model.tasks.some(task => task.attempt_run_id || task.verification_run_id);
  if (!events.length && !executions.size && !hasBoundRuns) return <p className="muted">{historyComplete ? '暂无执行事件。' : '暂无执行事件，历史完整性待确认。'}</p>;
  return <div className="mission-workbench-timeline">
    {!historyComplete ? <p role="status" className="muted">历史尚未完整读取。当前展示已取得的记录。</p> : null}
    <section className="mission-timeline-summary" aria-label="近期关键变化">
      <header><h3>近期关键变化</h3>
        <label><input type="checkbox" checked={allEvents} onChange={event => setAllEvents(event.target.checked)} />显示技术事件</label>
      </header>
      {recent.length ? <ol>{recent.map(event => <li key={event.event_id}>
        <RecordedTime value={event.occurred_at} />
        <div><strong>{executionEventLabel(event)}</strong>
          {event.task_id && model.byId.has(event.task_id) ? <button type="button" className="btn btn-quiet" onClick={() => {
            const lane = laneRefs.current.get(event.task_id);
            if (lane) { lane.open = true; lane.querySelector('summary')?.focus(); }
            else onSelect({ id: event.task_id, event, runId: runForEvent(event), part: eventPart(event) });
          }}>{model.byId.get(event.task_id)?.spec.title}</button> : null}
        </div>
      </li>)}</ol> : <p className="muted">暂无关键变化记录。</p>}
    </section>
    <h3 className="mission-timeline-lanes-heading">按任务追溯</h3>
    {visibleLanes.map(id => {
      const task = model.byId.get(id);
      const taskEvents = grouped.get(id) ?? [];
      const runs = executions.get(id) ?? [];
      const byRun = new Map<string, MissionEvent[]>();
      for (const event of taskEvents) {
        const run = runForEvent(event);
        const group = byRun.get(run) ?? [];
        group.push(event);
        byRun.set(run, group);
      }
      for (const id of [task?.attempt_run_id, task?.verification_run_id, ...runs.map(run => run.workflow_run_id)]) {
        if (id && !byRun.has(id)) byRun.set(id, []);
      }
      return <details key={id} data-timeline-task={id} open={openLanes[id] || undefined} ref={node => { if (node) laneRefs.current.set(id, node); else laneRefs.current.delete(id); }}
        onToggle={event => {
          const open = event.currentTarget.open;
          setOpenLanes(current => current[id] === open ? current : { ...current, [id]: open });
        }}>
        <summary><Clock3 size={14} aria-hidden="true" /><strong>{task?.spec.title || id || 'Mission 记录'}</strong>
          <small>{model.facts.get(id)?.label || ''}</small><small>{taskEvents.length} 条记录</small>
        </summary>
        {openLanes[id] ? <div className="mission-timeline-lane">
          {task ? <button type="button" className="btn btn-quiet" onClick={() => onSelect({ id })}>任务详情</button> : null}
          {!byRun.size ? <p className="muted">暂无该任务的执行事件。</p> : null}
          {[...byRun.entries()].reverse().map(([runId, runEvents]) => {
            const run = runs.find(item => item.workflow_run_id === runId);
            const verification = runId && (runId === task?.verification_run_id || runEvents.some(event => event.payload.verification_run_id === runId));
            const current = Boolean(runId && (runId === task?.attempt_run_id || runId === task?.verification_run_id));
            const visibleEvents = allEvents ? runEvents : runEvents.filter(event => KEY_EVENTS.has(event.event_type.replace(/\./g, '_')));
            const reason = [...runEvents].reverse().find(event => ['task_failed', 'verification_failed'].includes(event.event_type.replace(/\./g, '_')));
            const limitKey = JSON.stringify([id, runId]);
            const limit = limits[limitKey] ?? PAGE_SIZE;
            const nativeStep = !nativeTools || !task || !runId ? ''
              : runId === task.verification_run_id ? 'VERIFY' : runId === task.attempt_run_id ? task.spec.id : '';
            return <section className="mission-timeline-run" key={runId} data-run-id={runId || undefined}>
              <header><strong>{verification ? '独立验收' : runId ? '执行尝试' : '执行与计划记录'}{runId && task ? <small>{current ? '当前' : '此前'}</small> : null}</strong>
                {runId && onOpenRun ? <button type="button" className="btn btn-quiet" onClick={() => onOpenRun(runId, id, allEvents)}>查看来源运行 <ArrowUpRight size={13} /></button> : null}
              </header>
              {reason ? <details className="mission-evidence-technical"><summary>{missionFailureSummary(reason.summary)}</summary><p>{reason.summary}</p></details> : null}
              {runId ? <dl>
                {run ? <div><dt>运行记录</dt><dd>{activityStatusLabel(run) || run.status}</dd></div> : null}
                <div><dt>开始</dt><dd><RecordedTime value={run?.started_at} /></dd></div>
                <div><dt>结束</dt><dd><RecordedTime value={run?.finished_at} /></dd></div>
                {run?.current_step_id || run?.failed_step_id ? <div><dt>步骤记录</dt><dd><code>{run.current_step_id || run.failed_step_id}</code></dd></div> : null}
              </dl> : null}
              {visibleEvents.length ? <ol>{[...visibleEvents].reverse().slice(0, limit).map(event => <li key={event.event_id}>
                <RecordedTime value={event.occurred_at} />
                {task ? <button type="button" className="btn btn-quiet" onClick={() => onSelect({ id, event, runId, part: eventPart(event) })}>{executionEventLabel(event)}</button>
                  : <details><summary>{executionEventLabel(event)}</summary><p>{event.summary}</p><code>{event.event_id}</code><pre>{JSON.stringify(event.payload, null, 2)}</pre></details>}
              </li>)}</ol> : <p className="muted">{runEvents.length ? '该运行仅有技术事件。' : '暂无该运行的事件。'}</p>}
              {nativeStep && visible ? <MissionNativeRunEvents key={nativeStep} missionId={missionId} runId={runId} stepId={nativeStep} /> : null}
              {limit < visibleEvents.length ? <button type="button" className="btn" onClick={() => setLimits(current => ({ ...current, [limitKey]: limit + PAGE_SIZE }))}>显示更早的记录</button> : null}
            </section>;
          })}
        </div> : null}
      </details>;
    })}
    {laneLimit < lanes.length ? <button type="button" className="btn" onClick={() => setLaneLimit(value => value + PAGE_SIZE)}>显示更多任务</button> : null}
  </div>;
}
