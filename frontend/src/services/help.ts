import { invoke } from './agentApi';

export type HelpParameter = {
  type: 'string'; title?: string; format?: string; default?: string;
  enum?: string[]; minLength?: number; maxLength?: number; pattern?: string;
};
export type HelpSummary = {
  id: string; local_id: string; subject_kind?: string; kind: 'task' | 'topic'; action?: 'read' | 'draft';
  question?: string; scenario?: string; title: string; summary: string;
  keywords: string[]; source_id: string; source_name: string; source_version: string;
  source_kind: string; source_state?: 'builtin' | 'installed' | 'development'; status: 'blocked' | 'needs_check' | 'readable';
  blocked_reasons: string[]; package_sha256?: string; content_sha256: string;
  capability_refs?: string[]; limitations?: string[]; expected_result?: string;
  required_capabilities: string[]; risk_levels: string[];
};
export type HelpDetail = HelpSummary & {
  content: string; prompt_template: string; expected_output: string; prerequisites: string[];
  arguments_schema: { type: 'object'; properties: Record<string, HelpParameter>; required?: string[] };
};
export type HelpSearchResult = {
  schema_version: number; generation: string; items: HelpSummary[]; total: number; next_offset: number | null;
  issues: Array<{ source_id: string; source_name: string; message: string }>;
};
export type HelpRendered = {
  id: string; text: string; status: HelpSummary['status']; blocked_reasons: string[];
  source_id: string; source_version: string; package_sha256?: string; content_sha256: string; executed: false;
};
const call = <T>(operation: string, input: Record<string, unknown>) =>
  invoke<T>('help_request', { operation, input });
export const helpApi = {
  search: (input: { query?: string; kind?: string; source?: string; limit?: number; offset?: number }) => call<HelpSearchResult>('search', input),
  get: (id: string) => call<HelpDetail>('get', { id }),
  render: (id: string, args: Record<string, string>, expected_sha256: string) =>
    call<HelpRendered>('render', { id, arguments: args, expected_sha256 }),
};
