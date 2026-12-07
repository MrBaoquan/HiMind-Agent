import { useMemo } from 'react';
import type { MissionEvent, MissionView } from '../services/agentApi';
import { missionAttemptEvidence } from './MissionEvidence';
import { missionDeliveryLeaves } from './missionView';
import { workbenchTaskEvents, type MissionEvidencePart, type MissionTaskSelection, type MissionWorkbench } from './missionWorkbench';

const columns: { id: MissionEvidencePart; label: string }[] = [
  { id: 'implementation', label: '实现' }, { id: 'checks', label: '必需检查' },
  { id: 'verification', label: '独立验收' }, { id: 'artifacts', label: '产物' },
];

export function MissionDeliveryMatrix({ mission, model, events, hasPublicationSource, onSelect }: {
  mission: MissionView; model: MissionWorkbench; events: MissionEvent[]; hasPublicationSource: boolean;
  onSelect: (selection: MissionTaskSelection) => void;
}) {
  const taskEvents = useMemo(() => workbenchTaskEvents(events, mission.mission_id), [events, mission.mission_id]);
  const rows = model.deliveries.groups;
  if (!rows.length) return null;

  return <div className="mission-matrix-scroll" tabIndex={0} aria-label="交付验收矩阵">
    <table className="mission-matrix">
      <thead><tr><th scope="col">交付任务</th>{columns.map(column => <th key={column.id} scope="col">{column.label}</th>)}</tr></thead>
      <tbody>{rows.map(group => {
        const leaves = missionDeliveryLeaves(group.attempts);
        // Multiple live leaves represent distinct verifiable attempts.
        const statuses = leaves.map(task => {
          const { implementation, checkEvent, checked, checks, boundary, boundaryKnown } = missionAttemptEvidence(task, taskEvents.get(task.spec.id) ?? [], mission.mission_id, mission.plan_sha256, mission.workspace.root);
          const facts = model.facts.get(task.spec.id);
          const checkFailed = (boundaryKnown && boundary?.matches === false)
            || checks?.some(check => (typeof check.exit_code === 'number' && check.exit_code !== 0) || Boolean(check.error));
          const checksPassed = task.spec.required_checks.length > 0 && task.spec.required_checks.every(command =>
            checks?.some(check => check.command === command && check.exit_code === 0 && !check.error));
          return { task,
            implementation: implementation ? '已提交' : task.status === 'awaiting_verification' ? '待验收'
              : task.status === 'running' ? facts?.label || '已派发' : '未见记录',
            checks: checkFailed ? '未通过' : checkEvent && boundaryKnown && checksPassed ? '已通过'
              : checkEvent ? '有检查记录' : task.spec.required_checks.length ? '未见记录' : '无声明',
            verification: checked?.payload.passed === true ? '已通过' : checked?.payload.passed === false ? '未通过'
              : task.verification_passed === true ? '宿主记录通过' : task.verification_passed === false ? '宿主记录未通过'
              : task.status === 'awaiting_verification' ? facts?.label || '待独立验收' : '未见记录',
            artifacts: task.evidence_refs.length ? '查看证据引用' : hasPublicationSource ? '查看发布状态' : '未见产物',
          };
        });
        return <tr key={group.root.spec.id}>
          <th scope="row">{group.root.spec.title}{group.attempts.length > 1 ? <small>{group.attempts.length} 次尝试</small> : null}</th>
          {columns.map(column => <td key={column.id}>{statuses.map(({ task, ...values }, index) =>
            <button type="button" className="btn btn-quiet" key={task.spec.id}
              aria-label={[group.root.spec.title, column.label, values[column.id], leaves.length > 1 ? '尝试 ' + (index + 1) : ''].filter(Boolean).join(' · ')}
              onClick={() => onSelect({ id: task.spec.id, part: column.id })}>{values[column.id]}</button>)}</td>)}
        </tr>;
      })}</tbody>
    </table>
  </div>;
}
