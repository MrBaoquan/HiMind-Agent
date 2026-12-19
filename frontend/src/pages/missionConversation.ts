import type { MissionEvent, MissionPlanChangeProposal, MissionView } from '../services/agentApi';
import { messageReferences } from './conversationMessageReferences';

export const missionSourceKey = (project: string, session: string) => JSON.stringify([project, session]);
export function missionOrigin(mission: MissionView) {
  const h = mission.handoff;
  if (h?.source_client !== 'agent-conversation') return;
  try {
    const ids = JSON.parse(h.source_reference);
    if (!Array.isArray(ids) || ids.length !== 2 || !ids.every(v => typeof v === 'string' && v.trim())) return;
    const [projectId, sessionId]: string[] = ids;
    if (!/^managed:[\w.-]+$/.test(sessionId)) return;
    const sequence = h.source_message_refs?.flatMap(ref => messageReferences(ref)).find(r => r.session_id === sessionId)?.sequence;
    return { page: 'builtin-ai' as const, projectId, sessionId, workspace: mission.workspace.root, conversationSequence: sequence };
  } catch { return; }
}

export function readLocal<T>(key: string): T | undefined {
  try { return JSON.parse(localStorage.getItem(key) || 'null') ?? undefined; } catch { return; }
}
export function writeLocal(key: string, value?: unknown): boolean {
  try {
    if (value === undefined) localStorage.removeItem(key);
    else localStorage.setItem(key, JSON.stringify(value));
    return true;
  } catch { return false; }
}
export const oneLine = (value: string) => value.trim().replace(/\s+/g, ' ');
export const criteriaLines = (value: string) => value.split('\n').map(oneLine).filter(Boolean);
const prohibition = /(?:不(?:要|得|允许|可|用|能)?|禁止|别|勿)\s*/.source;
const noEdits = new RegExp(prohibition +
  /(?:直接|动手|做任何|进行任何)?(?:改|更改|动|写|编辑|修改|变更|删除|执行)/.source);
export const requestsReadOnly = (value: string) =>
  /只读|只[做需]?\s*(?:检查|审查|看|分析|评估|查看|核对|复核)/.test(value) ||
  /仅(?:做|需)?(?:检查|分析|审查|评估|复核)|\bread[- ]only\b|\b(?:do not|don't|no) (?:write|edit|modify|change)/i.test(value) ||
  noEdits.test(value);

export function suggestMission(value: string) {
  if (requestsReadOnly(value)) return '';
  if (/不(?:用|要|必|需)\s*(?:发起|创建|开启)?\s*(?:协作|分工|组队|团队|mission)/i.test(value)) return '';
  if (/团队协作|组建团队|协作任务|分工|组队|并行(?:完成|处理|开发|检查)|\bmission\b/i.test(value)) return '可将这项需求交给团队分工';
  const steps = [/开发|实现|重构|修复/, /设计|架构|分析/,
    /验收|验证|测试|复核/, /部署|交付|发布/];
  return value.length >= 16 && steps.filter(re => re.test(value)).length >= 3 ? '涉及多个步骤，可分工并独立验收' : '';
}

// Suggestions never grant write authority. Ambiguous changes go to the host for clarification.
export function coordinationKind(text: string): 'message' | 'question' | 'instruction' | 'clarify' {
  const q = /[?？]|为什么|能否|是否|可以吗|进度|进展|如何|状态|怎么样|还要多久|\b(?:what|why|how|can we|could you|status)\b/i;
  if (requestsReadOnly(text)) return 'question';
  if (q.test(text) || /卡在哪|哪一步|到哪|完成了吗|要不要|可不可以|可以考虑|能不能/.test(text))
    return /新增|增加|补充|调整|修改|实现|支持|改为|删除|改成|\b(?:add|change|implement)\b/i.test(text) ? 'clarify' : 'question';
  if (/^请?(?:取消这项|将.+改为)/.test(text.trim())) return 'instruction';
  if (/^(?:请)?(?:增加|新增|调整|修改|改为|优先处理|实现|补充|支持|改成)|^(?:add|change|implement|prioritize) /i.test(text.trim())) return 'instruction';
  return 'message';
}

export function canEditMissionDraft(m: MissionView) {
  return !m.confirmation && m.plan_mode !== 'imported' && (!m.handoff || ['agent-ui','agent-conversation'].includes(m.handoff.source_client))
    && ['draft','awaiting_assignment','planned','awaiting_confirmation'].includes(m.status);
}

export function missionPendingPlanChange(mission: MissionView, events: MissionEvent[]) {
  const instructionStatuses = new Map<string, { status: string; sequence: number }>();
  for (const event of events) {
    if (event.mission_id !== mission.mission_id || event.event_type !== 'mission_instruction_status_changed') continue;
    const payload = event.payload as { request_id?: string; status?: string };
    if (payload.request_id && payload.status) {
      instructionStatuses.set(payload.request_id, { status: payload.status, sequence: event.sequence });
    }
  }
  for (const event of [...events].reverse()) {
    if (event.mission_id !== mission.mission_id || event.event_type !== 'mission_plan_change_proposed') continue;
    const { proposal, status } = event.payload as { proposal?: MissionPlanChangeProposal; status?: string };
    if (!proposal || proposal.mission_id !== mission.mission_id) continue;
    const latest = instructionStatuses.get(proposal.instruction_request_id);
    const currentStatus = latest && latest.sequence > event.sequence ? latest.status : status;
    if (currentStatus !== 'awaiting_authorization' && currentStatus !== 'awaiting_confirmation') continue;
    const current = Boolean(mission.plan_sha256) && proposal.expected_plan_revision === mission.plan_revision
      && proposal.expected_plan_sha256 === mission.plan_sha256;
    return {
      id: proposal.request_id,
      title: current ? '计划变更待你确认' : '计划变更待核对',
      summary: proposal.summary.trim().replace(/[。！？；.!?;]+$/, ''),
      description: current ? '。请查看影响和新增授权范围。' : '。计划已变化，此提案需按最新状态重新分析。',
      action: current ? '查看并确认变更' : '查看变更冲突',
    };
  }
}
