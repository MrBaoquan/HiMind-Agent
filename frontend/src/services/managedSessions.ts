import { invoke } from './agentApi';
import type { ManagedProvider } from './managedProviders';

export { managedProviderNames, managedCreatableProviders, type ManagedProvider } from './managedProviders';
export type NativeExecutionAccess = 'read_only' | 'workspace_write' | 'full_access';
export type CodexExecutionAccess = 'text_suggestions' | 'workspace_tools' | 'workspace_tools_unelevated' | NativeExecutionAccess;
export type ClaudeExecutionAccess = 'read_only' | 'full_access';
export type ManagedSession = {
  session_id: string;
  runtime_provider: ManagedProvider;
  provider_session_id: string;
  history_session_id?: string | null;
  workspace_ref?: string | null;
  project_id?: string | null;
};
export type ManagedCatalog = {
  sessions: ManagedSession[];
  summaries: Record<string, { title?: string | null; created_at: string; updated_at: string; pinned?: boolean; archived?: boolean; deleted?: boolean; custom_title?: string | null }>;
  total: number;
  next_cursor?: string | null;
};
export type ManagedFileReview = {
  version: 1;
  kind: 'file_change';
  origin: 'host_file_tool';
  path: string;
  before_sha256: string;
  after_sha256: string;
  unified_diff: string;
  truncated: boolean;
  removed_lines: number;
  added_lines: number;
  check: { kind: 'file_readback'; outcome: 'succeeded'; sha256: string };
};
export type ManagedNativeEditReview = {
  version: 1;
  kind: 'file_edit';
  origin: 'native_tool_result';
  path: string;
  fragments: Array<{ old_text: string; new_text: string }>;
  truncated: boolean;
};
export type ManagedNativePatchReview = {
  version: 1;
  kind: 'native_patch';
  origin: 'codex';
  changes: Array<{ path: string; operation: 'add' | 'update' | 'delete'; diff: string }>;
  truncated: boolean;
};
export type ManagedCommandReview = {
  version: 1;
  kind: 'command_result';
  origin: 'codex' | 'dsh' | 'claude';
  cwd: string | null;
  command: string;
  output: string;
  exit_code: number | null;
  truncated: boolean;
};
export type ManagedToolReview = ManagedFileReview | ManagedNativeEditReview | ManagedNativePatchReview | ManagedCommandReview;
export type ManagedWorkflowArtifact = {
  run_id: string;
  workflow_id: string;
  artifact_id: string;
  name: string;
  sha256: string;
  updated_at: string;
};
export type ManagedEvent = {
  session_id: string;
  sequence: number;
  observed_at: string;
  event: {
    provider_event_id: string;
    provider_sequence?: number | null;
    turn_id?: string | null;
    event_type: string;
    payload: { content?: string; label?: string; outcome?: string; request_id?: string; activity_id?: string; image_count?: number; review?: ManagedToolReview; artifact?: ManagedWorkflowArtifact; message_sequence?: number };
  };
};
export type ManagedPreview = {
  turn_id: string;
  after_provider_sequence: number | null;
  settled_event_id: string | null;
  content: string;
};
export type ManagedTurnState = { as_of_sequence: number; turn_id?: string | null; active_turn: string; outcome: string; outcome_detail?: 'unknown' | 'authentication_required' | null };
export type ManagedEventPage = { events: ManagedEvent[]; cursor: string; previous_cursor: string; has_more: boolean; has_previous: boolean; head_sequence: number; turn_state: ManagedTurnState; preview?: ManagedPreview | null };
export type ManagedExecutorBinding = {
  schema_version: 'session_executor.v1';
  instance: {
    provider_id: string; instance_id: string; execution_type: 'cli' | 'acp' | 'app_server';
    configuration_source: string; configuration_sha256: string;
    executable: string; executable_sha256: string; executable_hash_scope: 'launcher_file_only';
  };
  version: {
    configured: string | null; reported_name: string | null; reported_version: string | null;
    source: 'cli_version' | 'acp_initialize' | null;
  };
  observed_at: string;
};
export type ManagedExecutorRecord = { state: 'bound'; binding: ManagedExecutorBinding } | { state: 'unbound' | 'unavailable' };
export type ManagedStatus = {
  session: ManagedSession;
  executor?: ManagedExecutorRecord;
  deleted?: boolean;
  turn_state?: ManagedTurnState;
  pending_input?: Array<'approval' | 'question' | 'other'> | null;
  subscription?: { state: string; stale: boolean; last_error?: string } | null;
  runtime_capabilities: { supports_turn_interrupt: boolean; supports_turn_steer?: boolean; supports_message_queue?: boolean; supports_image_context?: boolean; execution_access: string };
};
export type ManagedModel = { model: string; provider?: string | null; reasoning_effort?: string | null };
export type ManagedSettings = {
  session_id: string;
  runtime_provider: ManagedProvider;
  executor?: ManagedExecutorRecord;
  state: 'ready' | 'partial' | 'unavailable';
  current_model: ManagedModel | null;
  current_source: 'native_configuration' | 'session_selection' | 'executor_default' | 'unknown' | 'retired';
  last_used_model: ManagedModel | null;
  new_conversation_default: ManagedModel | null;
  can_change_model: boolean;
  available_models?: Array<{ id: string; label: string; provider?: string; model?: string }>;
  current_model_id?: string | null;
  execution_access: string;
  session_policy_verified?: boolean;
  observed_at: string;
};
export type ManagedReceipt = { session: ManagedSession; request_id: string; provider_request_id?: string; turn_id?: string | null; operation?: 'steer' };
export type ManagedFileGrant = { id: string; files: string[]; writable: boolean };
export type ManagedImageGrant = { id: string; name: string; preview_url?: string };
export type ManagedRequestState = ManagedReceipt | { request: { request_id: string; operation?: string; state: string; payload: unknown }; delivery?: string; recovery_message?: ManagedEvent | null };

function call<T>(operation: string, input: Record<string, unknown>): Promise<T> {
  return invoke<T>('invoke_managed_session', { operation, input });
}

function readClipboardImage(file: File): Promise<string> {
  // Check the desktop size limit before allocating a transport payload.
  if (!['image/png', 'image/jpeg'].includes(file.type) || !file.size || file.size > 8 * 1024 * 1024) {
    return Promise.reject(new Error('CODEX_IMAGE_INVALID'));
  }
  return new Promise((resolve, reject) => {
    const reader = new FileReader();
    reader.onloadend = () => {
      const data = typeof reader.result === 'string' ? reader.result : '';
      const prefixEnd = data.indexOf(';base64,');
      if (prefixEnd === -1) reject(new Error('CODEX_IMAGE_INVALID'));
      else resolve(data.slice(prefixEnd + ';base64,'.length));
    };
    reader.readAsDataURL(file);
  });
}

export const managedSessions = {
  list: (input: { project_id?: string; include_children?: boolean; workspace_root?: string; cursor?: string; limit?: number; query?: string; archived?: boolean; deleted?: boolean }) => call<ManagedCatalog>('list', input),
  update: (session_id: string, patch: { title?: string; pinned?: boolean; archived?: boolean; deleted?: boolean }) => call<{ session_id: string }>('update', { session_id, ...patch }),
  create: (input: { project_id?: string; workspace_root: string; runtime_provider: ManagedProvider; runtime_instance_id?: string; request_id: string; execution_access?: CodexExecutionAccess }) => call<ManagedReceipt>('create', input),
  get: (session_id: string) => call<ManagedStatus>('get', { session_id }),
  settings: (session_id: string) => call<ManagedSettings>('settings', { session_id }),
  setModel: (session_id: string, model_id: string) => call<ManagedSettings>('model.set', { session_id, model_id }),
  revealResult: (session_id: string, path: string) => call<{ revealed: boolean }>('result.reveal', { session_id, path }),
  artifacts: (session_id: string) => call<{ items: ManagedWorkflowArtifact[] }>('artifact.list', { session_id }),
  linkArtifact: (session_id: string, message_sequence: number, { run_id, artifact_id, sha256 }: ManagedWorkflowArtifact) =>
    call<ManagedEvent>('artifact.link', { session_id, message_sequence, run_id, artifact_id, sha256 }),
  artifactSource: (session_id: string, sequence: number) =>
    call<{ run_id: string; artifact_id: string }>('artifact.source', { session_id, sequence }),
  selectFiles: (session_id: string, writable: boolean) => call<ManagedFileGrant | null>('select_files', { session_id, writable }),
  selectImage: (session_id: string) => call<ManagedImageGrant | null>('select_image', { session_id }),
  pasteImage: async (session_id: string, file: File) =>
    call<ManagedImageGrant>('paste_image', { session_id, image_base64: await readClipboardImage(file) }),
  releaseImage: (session_id: string, image_grant_id: string) => call<{ released: boolean }>('release_image', { session_id, image_grant_id }),
  send: (session_id: string, content: string, request_id: string, file_grant_id?: string, image_grant_id?: string) => call<ManagedReceipt>('send', { session_id, content, request_id, ...(file_grant_id ? { file_grant_id } : {}), ...(image_grant_id ? { image_grant_id } : {}) }),
  steer: (session_id: string, content: string, request_id: string, expected_turn_id: string) => call<ManagedReceipt>('steer', { session_id, content, request_id, expected_turn_id }),
  events: (session_id: string, cursor?: string, direction: 'after' | 'before' | 'latest' = 'after') => call<ManagedEventPage>('events', { session_id, cursor, direction, limit: 100 }),
  reconcile: (session_id: string) => call<unknown>('reconcile', { session_id }),
  interrupt: (session_id: string, expected_turn_id?: string) => call<unknown>('interrupt', { session_id, expected_turn_id }),
  request: (request_id: string, reconcile = false) => call<ManagedRequestState>(reconcile ? 'request.reconcile' : 'request.get', { request_id }),
};
