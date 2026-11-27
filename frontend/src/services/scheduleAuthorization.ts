import { invoke } from '@tauri-apps/api/core';

export type CandidateBudget = { max_rounds: number; max_minutes: number; max_repair_attempts: 0; max_total_tokens: number | null; max_cost: null };
export type CandidateBudgetRequest = Omit<CandidateBudget, 'max_cost'>;
export type ScheduleAuthorizationRequest = {
  contract_version: 'scheduled_candidate_policy.v2';
  schedule_id: string; template_mission_id: string; read_paths: string[]; write_paths: string[];
  max_tasks: number; budget: CandidateBudgetRequest; expires_at: number; max_occurrences: number;
};
export type ScheduleAuthorization = {
  reference: { id: string; revision: number; policy_sha256: string };
  status: 'awaiting_approval' | 'active' | 'revoked' | 'approval_rejected' | 'expired' | 'needs_attention';
  approval_id: string; used_occurrences: number; created_at: number;
  policy: {
    title: string; objective: string; source_root: string; read_paths: string[]; write_paths: string[];
    roles: Array<{ role_id: string; label: string; executor: string; model: string; expert?: { expert_id: string; expert_version: string } }>;
    budget: CandidateBudget; expires_at: number; max_occurrences: number; max_tasks: number;
    [key: string]: unknown;
  };
};
export type ScheduleAuthorizationActions = {
  onLoadScheduleAuthorization?: (scheduleId: string) => Promise<ScheduleAuthorization | null>;
  onRequestScheduleAuthorization?: (input: ScheduleAuthorizationRequest) => Promise<ScheduleAuthorization>;
  onEnableScheduleAuthorization?: (id: string) => Promise<ScheduleAuthorization>;
  onRevokeScheduleAuthorization?: (id: string) => Promise<unknown>;
  onOpenApprovals?: () => void;
};
export type CandidateOccurrence = {
  candidate?: { phase: string; candidate_root: string; source_manifest_sha256: string; result_path?: string; error: string };
};

const command = <T>(operation: string, input: unknown) => invoke<T>('invoke_mission_schedule_authorization', { operation, input });
export const scheduleAuthorizationApi = {
  load: (scheduleId: string) => command<ScheduleAuthorization | null>('get', { schedule_id: scheduleId }),
  request: (input: ScheduleAuthorizationRequest) => command<ScheduleAuthorization>('request', input),
  enable: (id: string) => command<ScheduleAuthorization>('enable', { id }),
  revoke: (id: string) => command<unknown>('revoke', { id }),
};
