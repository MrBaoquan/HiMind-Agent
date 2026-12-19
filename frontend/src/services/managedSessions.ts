import { invoke } from './agentApi';
import { listen } from '@tauri-apps/api/event';
import type { ManagedProvider } from './managedProviders';

export { managedProviderNames, managedCreatableProviders, type ManagedProvider } from './managedProviders';
export type NativeExecutionAccess = 'read_only' | 'workspace_write' | 'full_access';
export type CodexExecutionAccess = 'text_suggestions' | 'workspace_tools' | 'workspace_tools_unelevated' | NativeExecutionAccess;
export type ClaudeExecutionAccess = 'read_only' | 'approval_required' | 'full_access';
export type ManagedSession = {
  session_id: string;
  runtime_provider: ManagedProvider;
  provider_session_id: string;
  history_session_id?: string | null;
  workspace_ref?: string | null;
  project_id?: string | null;
};
export type ManagedWorkspaceObservation = {
  path: string; branch: string | null; main: boolean; external: boolean; locked: boolean;
  target_path: string | null; target_branch: string | null;
  managed_id?: string | null; independent_clone?: boolean;
};
export type ManagedWorkspaceRecovery = {
  id: string; path: string; branch: string; state: 'active' | 'creating' | 'reclaiming' | 'archived' | 'restoring';
};
export type ManagedWorkspaceInventory = {
  workspaces: ManagedWorkspaceObservation[]; incomplete: boolean; recovery?: ManagedWorkspaceRecovery[];
};
export type ManagedWorkspaceStatus = {
  has_local_changes: boolean; has_submodules: boolean | null; ahead: number | null; behind: number | null;
};
export type ManagedSubmoduleStep = {
  path: string; head: string | null; gitlink: string;
  state: 'uninitialized' | 'unchanged' | 'staged' | 'verified' | 'waiting_for_child' | 'dirty' | 'publication_required';
};
export type ManagedWorkspaceIntegration = {
  state: 'preparing' | 'needs_commit' | 'conflict' | 'pending_sync' | 'integrated'
    | 'remote_open' | 'remote_closed' | 'remote_pending_sync' | 'submodules_pending_sync';
  source_head: string; target_head: string; prepared: string | null; checkout: string;
  through_commit?: string;
  pull_request?: { number: number; url: string; repository: string };
};
export type ManagedWorkspaceReview = {
  source_head: string; target_head: string; target_path: string; target_branch: string;
  source_dirty: boolean; target_dirty: boolean; diff: string; truncated: boolean;
  reviewed_commit: string; source_commits: string[];
  pull_requests: boolean;
  integration: ManagedWorkspaceIntegration | null;
};
export type ManagedCatalog = {
  sessions: ManagedSession[];
  summaries: Record<string, { title?: string | null; created_at: string; updated_at: string; pinned?: boolean; archived?: boolean; deleted?: boolean; custom_title?: string | null; completed?: boolean }>;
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
    runtime_provider?: ManagedProvider;
    provider_session_id?: string;
    occurred_at_ms?: number | null;
    payload: { plan?: { step: string; status: 'pending' | 'inProgress' | 'completed' }[]; content?: string; label?: string; outcome?: string; request_id?: string; activity_id?: string; image_count?: number; skills?: ManagedSkillDelivery[]; review?: ManagedToolReview; artifact?: ManagedWorkflowArtifact; message_sequence?: number; from?: ManagedProvider; to?: ManagedProvider; failure?: ManagedTurnFailure; turn_duration_ms?: number };
  };
};
export type ManagedPreview = {
  turn_id: string;
  after_provider_sequence: number | null;
  settled_event_id: string | null;
  content: string;
  continuation?: string | null;
};
export type ManagedLivePreview = {
  id: string; size: number; tail_start: number;
  preview: ManagedPreview | null; delta: string | null;
};
export type ManagedBackgroundActivity = { process_ids: string[]; segment: string; owner: string };
export type ManagedTurnFailure =
  | { kind: 'model_unavailable'; http_status?: number; model?: string }
  | { kind: 'image_input_unsupported'; http_status?: number }
  | { kind: 'route_not_found'; http_status: number }
  | { kind: 'http_error'; http_status: number };
export type ManagedTurnState = {
  as_of_sequence: number; turn_id?: string | null; active_turn: string; outcome: string;
  outcome_detail?: 'unknown' | 'authentication_required' | null; failure?: ManagedTurnFailure | null;
};
export type ManagedEventPage = { events: ManagedEvent[]; cursor: string; previous_cursor: string; has_more: boolean; has_previous: boolean; head_sequence: number; history_revision?: number; turn_state: ManagedTurnState; preview?: ManagedPreview | null };
export type ManagedMessageMatch = { session_id: string; sequence: number; title: string; snippet: string; project_id?: string | null;
  event_type?: 'message.user' | 'message.assistant' | 'host.workflow_artifact' };
export type ManagedMessageMatches = { matches: ManagedMessageMatch[]; next_before: number | null };
export type ConversationHandoffContext = { session_id: string; history_revision: number; through: number; text: string };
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
export type ManagedQuestionRequest = {
  id: string;
  turn_id: string;
  questions: { id: string; header: string; question: string; secret: boolean; allow_custom: boolean; multiple?: boolean; options: { label: string; description: string }[] }[];
  approval?: { kind?: 'mcp'; detail: string; cwd: string; reason: string };
};
export type ManagedStatus = {
  service_accepted_request?: string | null;
  session: ManagedSession;
  dates?: { created_at: string; last_activity_at: string };
  executor?: ManagedExecutorRecord;
  executor_switch?: { available: boolean; targets?: ManagedProvider[]; pending: ExecutorSwitchSelection | null; first_request?: string | null; segments: {
    number: number; provider: ManagedProvider; native_session_id: string; executor: ManagedExecutorBinding | null;
  }[] };
  deleted?: boolean;
  turn_state?: ManagedTurnState;
  inbox?: { items: ManagedInboxItem[]; paused_reason?: string | null; active_item_id?: string | null; active_turn_id?: string | null };
  pending_input?: Array<'approval' | 'question' | 'other'> | null;
  questions?: ManagedQuestionRequest[];
  native_commands?: ManagedNativeCommand[];
  side_chat?: { source_session_id: string | null; source_branch_id?: string | null; inherited_turn_count: number | null; children: { session_id: string; title: string }[]; branches?: { session_id: string; title: string }[] };
  pending_revert?: string | null;
  history_revision?: number;
  subscription?: { state: string; stale: boolean; last_error?: string } | null;
  runtime_capabilities: { supports_turn_interrupt: boolean; supports_turn_steer?: boolean; supports_side_chat?: boolean; supports_native_fork?: boolean; supports_message_queue?: boolean; supports_image_context?: boolean; supports_file_context?: boolean; execution_access: string; editable_execution_access?: string[] };
};
export type ManagedNativeCommand = 'context' | 'compact';
export type ExecutorSwitchSelection = {
  provider: ManagedProvider;
  access?: string;
  runtime_instance_id?: string | null;
  reconcile_request?: string | null;
  selection_id?: string;
};
export type ExecutorSwitchHandoff = { handoff: string; history_revision: number; through?: number | null;
  selection_id: string; provider: ManagedProvider; editable: boolean };
export type ExecutorSwitchRecovery = { request_id: string;
  state: 'not_tracked' | 'check_creation' | 'create_unknown' | 'creation_found' | 'create_rejected' | 'not_delivered' | 'queued' | 'checking' | 'delivery_unknown' | 'outcome_unknown' | 'admitted';
  detail?: string; target_active?: boolean; admission?: ManagedReceipt | null };
export type ExecutorSwitchPreview = {
  provider: ManagedProvider;
  handoff: string;
  source_access: string;
  access_options: string[];
  access: string | null;
  preview_token: string | null;
};
export type ManagedAcpCommand = { name: string; description: string; argument_hint?: string | null; revision: string };
export type ManagedContextUsage = { used_tokens: number; window_tokens: number | null };
export type ManagedTokenUsage = {
  requests: number; input: number; output: number;
  cache_read: number | null; cache_write: number | null; reasoning: number | null;
};
export type ManagedConversationUsage = {
  context: ManagedContextUsage | null;
  tokens: { source: 'personal.codex'; turn: ManagedTokenUsage | null; session: ManagedTokenUsage | null };
  performance?: {
    latest_first_output: { ms: number; model: string } | null;
    latest_speed: { tps: number; model: string } | null;
    average_speed: { tps: number; samples: number } | null;
  };
};
export type ManagedDelivery = { completed: boolean; completed_at?: string; summary?: string | null };
export type ManagedFileReference = { path: string; identity: string };
export type WorkspaceDirectoryEntry = { name: string; path: string; directory: boolean };
export type WorkspaceListing<T> = { entries: T[]; truncated: boolean };
export type WorkspaceGitEntry = { path: string; staged: string; unstaged: string };
export type WorkspaceGitChanges = WorkspaceListing<WorkspaceGitEntry> & { repository: boolean; lines?: { added: number; deleted: number } };
export type WorkspaceGitDiff = { staged: string; unstaged: string; truncated: boolean };
export type ManagedArtifactPreview = { kind: 'text' | 'markdown'; text: string }
  | { kind: 'image'; url: string } | { kind: 'pdf'; base64: string };
export type WorkspaceTerminalPage = { cursor: number; reset: boolean; data: string; exit_code: number | null };
type SkillPackage = { id: string; version: string };
export type ManagedSkillReference = { id: string; name: string; revision: string; package?: SkillPackage; native_package?: SkillPackage };
export type ManagedSkillDelivery = ManagedSkillReference & { delivery: 'native' | 'guidance'; evidence: string };
export type SkillCatalogScope = {
  workspace_root: string;
  runtime_provider: string;
  runtime_instance_id?: string;
  session_id?: string;
  execution_access?: string;
};
export type ManagedModel = { model: string; provider?: string | null; reasoning_effort?: string | null };
export type ManagedModelOption = { id: string; label: string; provider?: string; model?: string; reasoning_efforts?: string[] };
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
  available_models?: ManagedModelOption[];
  current_model_id?: string | null;
  execution_access: string;
  session_policy_verified?: boolean;
  catalog_error?: string;
  observed_at: string;
};
export type ManagedReceipt = { session: ManagedSession; request_id: string; provider_request_id?: string; turn_id?: string | null; operation?: 'steer' | 'compact' | 'acp_command'; delivery_state?: 'queued' | 'accepted'; inbox_item?: ManagedInboxItem };
export type ManagedFirstSubmission = {
  request_id: string;
  state: 'waiting' | 'unknown' | 'accepted' | 'rejected';
  creation: ManagedReceipt | null;
  submission: ManagedReceipt | null;
  reason: string | null;
};
type ManagedCreateInput = {
  project_id?: string; workspace_root: string; runtime_provider: ManagedProvider; runtime_instance_id?: string;
  request_id: string; execution_access?: CodexExecutionAccess | ClaudeExecutionAccess;
  service_route?: ManagedServiceRoute;
};
type ManagedFirstSubmissionInput = ManagedCreateInput & {
  project_id: string; content: string; model_id?: string; reasoning_effort?: string;
  file_references?: ManagedFileReference[]; skill_references?: ManagedSkillReference[];
};
export type ManagedConversationTools = {
  state: 'loaded' | 'unknown' | 'unavailable';
  workspace: string;
  executor?: { instance: string; version?: string | null } | null;
  native_permission?: 'native' | 'restricted';
  skills_observed: boolean;
  mcp_observed: boolean;
  registered_observed: boolean;
  skills: { name: string; scope: string; version?: string | null; source?: string | null;
    discovery: 'discovered' | 'missing' | 'unknown' | 'disabled'; dependencies: string[] }[];
  servers: { name: string; registration: 'reported' | 'configured'; state: string; tools?: number | null;
    authentication_required?: boolean; recent_call?: { tool: string; state: 'completed' | 'failed' } }[];
  downstream: { id: string; name: string; enabled: boolean; permission: 'managed_approval' }[];
};

export type ManagedMcpProbe = {
  id: string; state: 'connected' | 'failed'; tool_count: number; version?: string | null; observed_at: string;
};

export type ManagedServiceRoute = {
  service_id: string;
  model_id: string;
  protocol: string;
  revision: string;
};

export type ManagedServiceCatalog = {
  selected: ManagedServiceRoute | null;
  accepted: ManagedServiceRoute | null;
  pending: boolean;
  supported: boolean;
  pending_executor?: ManagedProvider | null;
  selection_available: boolean;
  groups: Array<{ id: string; name: string; models: string[]; protocol: string; codex_compatible: boolean;
    compatible?: boolean; revision?: string | null }>;
};

export type ManagedInboxItem = {
  service_route?: ManagedServiceRoute | null;
  execution?: { provider: ManagedProvider; access?: string | null; instance?: string | null;
    native_model?: { model: string; reasoning_effort?: string | null } | null } | null;
  inbox_id: number; item_id: string; session_id: string; request_id: string; content: string; model_id?: string | null;
  editable: boolean; had_attachments?: boolean; image_count?: number; image_recoverable?: boolean;
  file_references?: string[]; skill_references?: string[]; skill_reference_details?: ManagedSkillReference[] | null; native_command?: 'compact' | 'acp' | null;
  command_error?: string | null; delivery_error?: string | null; execution_error?: string | null;
  state: 'queued' | 'dispatching' | 'accepted' | 'running' | 'completed' | 'failed' | 'canceled' | 'delivery_unknown';
  revision: number; turn_id?: string | null; steer_request_id?: string; created_at: number; updated_at: number;
};
export type ManagedFileGrant = { id: string; files: string[]; writable: boolean };
export type ManagedImageGrant = { id: string; name: string; preview_url?: string; unavailable?: boolean };
export type ConversationCapability = {
  id: string; name: string; description: string; version: string; source: string;
  revision: string; risk: string; approval_required: boolean; allowed: boolean; schema: unknown;
};
export type ConversationCapabilityReceipt = {
  capability_id: string; version: string; source: string; request_id: string; state: 'executed'; result?: unknown; result_truncated?: boolean;
};
export type ManagedSkill = {
  id: string; name: string; display_name: string; description: string; scope: 'user' | 'repo' | 'system' | 'admin';
  delivery?: 'native' | 'guidance'; version?: string; source?: string; blocked_reason?: string | null;
};
export type ManagedRequestState = ManagedReceipt | { request: { request_id: string; operation?: string; state: string; payload: unknown }; admission?: ManagedReceipt | null; delivery?: string; recovery_message?: ManagedEvent | null };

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
  onChange: (sessionId: string | null, refresh: () => void) => listen<string | null>('managed-conversation-changed', event => {
    if (sessionId === null || event.payload === sessionId || event.payload === null) refresh();
  }),
  onPreview: (sessionId: string, refresh: () => void) => listen<string | null>('managed-conversation-preview', event => {
    if (event.payload === sessionId || event.payload === null) refresh();
  }),
  livePreview: (session_id: string, known?: Pick<ManagedLivePreview, 'id' | 'size'>) => call<ManagedLivePreview | null>(
    'preview.live', { session_id, ...(known ? { stream_id: known.id, size: known.size } : {}) },
  ),
  backgroundActivity: (session_id: string) =>
    call<{ groups: ManagedBackgroundActivity[] }>('background.list', { session_id, all_segments: true }),
  stopBackgroundActivity: (session_id: string, process_id: string, { owner, segment }: ManagedBackgroundActivity) =>
    call<{ active: boolean }>('background.stop', { session_id, process_id, owner, segment }),
  list: (input: { project_id?: string; include_children?: boolean; workspace_root?: string; cursor?: string; limit?: number; query?: string; archived?: boolean; deleted?: boolean; completed?: boolean }) => call<ManagedCatalog>('list', input),
  update: (session_id: string, patch: { title?: string; pinned?: boolean; archived?: boolean; deleted?: boolean }) => call<{ session_id: string }>('update', { session_id, ...patch }),
  create: (input: ManagedCreateInput) => call<ManagedReceipt>('create', input),
  sendFirst: (input: ManagedFirstSubmissionInput) => call<ManagedFirstSubmission>('first-send', input),
  firstSubmission: (request_id: string, check = false) =>
    call<ManagedFirstSubmission>(check ? 'first-send.check' : 'first-send.get', { request_id }),
  get: (session_id: string) => call<ManagedStatus>('get', { session_id }),
  conversationTools: (session_id: string) => call<ManagedConversationTools>('tools.inspect', { session_id }),
  probeConversationTool: (session_id: string, server_id: string) =>
    call<ManagedMcpProbe>('tools.probe', { session_id, server_id }),
  serviceCatalog: (session_id: string) => call<ManagedServiceCatalog>('service.catalog', { session_id }),
  workBuddyDraftServices: (service_id?: string, model_id?: string) =>
    call<ManagedServiceCatalog>('service.workbuddy-draft', { service_id, model_id }),
  selectService: (session_id: string, service_id?: string, model_id?: string) =>
    call<Pick<ManagedServiceCatalog, 'selected' | 'accepted' | 'pending'>>('service.select', { session_id, service_id, model_id }),
  applyServiceToQueuedItem: (session_id: string, item_id: string, revision: number) =>
    call('service.apply', { session_id, item_id, revision }),
  onServiceDirectoryChange: (refresh: () => void) => listen('himind:ai-service-directory-changed', refresh),
  contextUsage: (session_id: string) => call<{ usage: ManagedContextUsage | null }>('commands.context', { session_id }),
  conversationUsage: (session_id: string) => call<ManagedConversationUsage>('usage.read', { session_id }),
  compact: (session_id: string, request_id: string, history_revision?: number) =>
    call<ManagedReceipt>('commands.compact', { session_id, request_id, history_revision }),
  acpCommands: (session_id: string) => call<ManagedAcpCommand[]>('commands.acp.list', { session_id }),
  runAcpCommand: (session_id: string, request_id: string, content: string, catalog_revision: string, model_id?: string) =>
    call<ManagedReceipt>('commands.acp.run', { session_id, request_id, content, catalog_revision, model_id }),
  searchFiles: (workspace_root: string, query: string) => call<string[]>('files.search', { workspace_root, query }),
  referenceFile: (workspace_root: string, query: string) => call<ManagedFileReference>('references.file', { workspace_root, query }),
  workspaceDirectory: (workspace_root: string, query: string) => call<WorkspaceListing<WorkspaceDirectoryEntry>>('workspace.directory', { workspace_root, query }),
  workspaceRead: (workspace_root: string, query: string) => call<{ text: string }>('workspace.read', { workspace_root, query }),
  workspacePreviewMedia: (workspace_root: string, query: string) => call<ManagedArtifactPreview>('workspace.preview_media', { workspace_root, query }),
  workspaceReveal: (workspace_root: string, query: string) => call<{ revealed: boolean }>('workspace.reveal', { workspace_root, query }),
  gitWorkspaces: (project_id: string) => call<ManagedWorkspaceInventory>('workspace.git.list', { project_id }),
  previewExecutorSwitch: (session_id: string, provider: ManagedProvider, execution_access?: string) =>
    call<ExecutorSwitchPreview>('executor.preview', { session_id, provider, execution_access }),
  selectExecutorSwitch: (session_id: string, provider: ManagedProvider, handoff: string, execution_access: string, preview_token: string) =>
    call<{ pending: ExecutorSwitchSelection }>('executor.select', { session_id, provider, handoff, execution_access, preview_token }),
  cancelExecutorSwitch: (session_id: string) =>
    call<{ pending: null }>('executor.cancel', { session_id }),
  executorHandoff: (session_id: string, change?: { handoff: string; selection_id: string }) =>
    call<ExecutorSwitchHandoff>('executor.handoff', { session_id, ...change }),
  executorSwitchReceipt: (session_id: string, request_id: string, reconcile = false) =>
    call<ExecutorSwitchRecovery>(reconcile ? 'executor.reconcile' : 'executor.receipt', { session_id, request_id }),
  repairExecutor: (session_id: string) =>
    call<{ migrated: boolean; native_session_verified: boolean }>('executor.repair', { session_id }),
  changeExecutionAccess: (session_id: string, execution_access: string) =>
    call<{ execution_access: string }>('execution-access.select', { session_id, execution_access }),
  taskDelivery: (session_id: string) => call<ManagedDelivery>('organize.delivery', { session_id }),
  markTaskComplete: (session_id: string, completed: boolean, summary?: string) =>
    call<ManagedDelivery>('organize.complete', { session_id, completed, ...(summary === undefined ? {} : { summary }) }),
  archiveCandidates: (days: 7 | 30, after?: string) =>
    call<{ session_ids: string[] }>('organize.archive-candidates', { days, after }),
  archiveCompleted: (session_ids: string[], draft_sessions: string[], apply: boolean, archive_after_days?: 7 | 30) =>
    call<{ eligible: string[]; protected: string[] }>('organize.archive-batch', { session_ids, draft_sessions, apply, archive_after_days }),
  createGitWorkspace: (project_id: string, workspace_root: string, name: string) =>
    call<ManagedWorkspaceRecovery>('workspace.git.create', { project_id, workspace_root, name }),
  manageGitWorkspace: (action: 'reclaim' | 'restore' | 'finish-create', project_id: string, workspace_id: string, draft_sessions?: string[]) =>
    call<ManagedWorkspaceRecovery>('workspace.git.' + action, { project_id, workspace_id, draft_sessions }),
  gitSubmodules: (project_id: string, workspace_root: string) =>
    call<{ steps: ManagedSubmoduleStep[] }>('workspace.git.submodules.list', { project_id, workspace_root }),
  stageGitSubmodule: (project_id: string, workspace_root: string, path: string, expected_head: string) =>
    call<{ steps: ManagedSubmoduleStep[] }>('workspace.git.submodules.stage', { project_id, workspace_root, path, expected_head }),
  gitWorkspaceStatus: (project_id: string, workspace_root: string) =>
    call<ManagedWorkspaceStatus>('workspace.git.status', { project_id, workspace_root }),
  reviewGitWorkspace: (project_id: string, workspace_root: string, through_commit?: string) =>
    call<ManagedWorkspaceReview>('workspace.git.review', { project_id, workspace_root, through_commit }),
  integrateGitWorkspace: (project_id: string, workspace_root: string, source_head: string, target_head: string, method: 'squash' | 'merge', through_commit?: string) =>
    call<ManagedWorkspaceIntegration>('workspace.git.integrate', { project_id, workspace_root, source_head, target_head, method, through_commit }),
  resumeGitWorkspace: (project_id: string, workspace_root: string) =>
    call<ManagedWorkspaceIntegration>('workspace.git.resume', { project_id, workspace_root }),
  reprepareGitWorkspace: (project_id: string, workspace_root: string, source_head: string, target_head: string, method: 'squash' | 'merge', through_commit?: string) =>
    call<ManagedWorkspaceIntegration>('workspace.git.reprepare', { project_id, workspace_root, source_head, target_head, method, through_commit }),
  createWorkspacePullRequest: (project_id: string, workspace_root: string, source_head: string, target_head: string, title: string) =>
    call<ManagedWorkspaceIntegration>('workspace.git.pr.create', { project_id, workspace_root, source_head, target_head, title }),
  refreshWorkspacePullRequest: (project_id: string, workspace_root: string) =>
    call<ManagedWorkspaceIntegration>('workspace.git.pr.refresh', { project_id, workspace_root }),
  synchronizeWorkspacePullRequest: (project_id: string, workspace_root: string) =>
    call<ManagedWorkspaceIntegration>('workspace.git.pr.sync', { project_id, workspace_root }),
  searchContent: (workspace_root: string, query: string) =>
    call<{ matches: { path: string; line: number; column: number; preview: string }[]; truncated: boolean; scanned_files: number }>('workspace.search_text', { workspace_root, query }),
  branchDiff: (workspace_root: string, base: string, path?: string) =>
    call<{ base: string; merge_base: string; files: { path: string; status: string }[]; patch: string; truncated: boolean }>('workspace.branch_diff', { workspace_root, query: JSON.stringify({ base, path }) }),
  snapshots: (workspace_root: string, session_id: string) =>
    call<{ turns: import('../pages/snapshotHistory').Snapshot[] }>('workspace.snapshots', { workspace_root, session_id }),
  restoreSnapshot: (workspace_root: string, session_id: string, turn: string, path?: string) =>
    call<{ restored: boolean }>('workspace.restore', { workspace_root, session_id, turn, path, confirm: path === undefined ? 'turn' : 'file' }),
  workspaceChanges: (workspace_root: string, query: '' | 'summary' = '') => call<WorkspaceGitChanges>('workspace.changes', { workspace_root, query }),
  workspaceDiff: (workspace_root: string, query: string) => call<WorkspaceGitDiff>('workspace.diff', { workspace_root, query }),
  terminalOpen: (terminal_id: string, workspace_root: string, rows: number, cols: number) =>
    call<{ opened: boolean }>('terminal.open', { terminal_id, workspace_root, rows, cols }),
  terminalPoll: (terminal_id: string, cursor: number) => call<WorkspaceTerminalPage>('terminal.poll', { terminal_id, cursor }),
  terminalWrite: (terminal_id: string, data: string) => call<{ accepted: boolean }>('terminal.write', { terminal_id, data }),
  terminalResize: (terminal_id: string, rows: number, cols: number) =>
    call<{ accepted: boolean }>('terminal.resize', { terminal_id, rows, cols }),
  terminalClose: (terminal_id: string) => call<{ closed: boolean }>('terminal.close', { terminal_id }),
  capabilities: ({ workspace_root, session_id }: SkillCatalogScope) =>
    call<ConversationCapability[]>('capabilities.list', { workspace_root, session_id }),
  invokeCapability: ({ workspace_root, session_id }: SkillCatalogScope, capability: ConversationCapability, request_id: string, args: Record<string, unknown>) =>
    call<ConversationCapabilityReceipt>('capabilities.invoke', {
      workspace_root, session_id, request_id, capability_id: capability.id, revision: capability.revision, arguments: args,
    }),
  skills: (scope: SkillCatalogScope, forceReload = false) => call<ManagedSkill[]>(forceReload ? 'skills.refresh' : 'skills.list', scope),
  referenceSkill: (scope: SkillCatalogScope, skill_id: string) => call<ManagedSkillReference>('skills.select', { ...scope, skill_id }),
  answerQuestion: (session_id: string, request: ManagedQuestionRequest, answers: Record<string, string>) =>
    call<{ submitted: boolean }>('question.answer', { session_id, turn_id: request.turn_id, interaction_id: request.id, answers }),
  decideApproval: (session_id: string, request: ManagedQuestionRequest, decision: 'accept' | 'decline') =>
    call<{ submitted: boolean }>('question.answer', { session_id, turn_id: request.turn_id, interaction_id: request.id, decision }),
  settings: (session_id: string, refresh_models?: boolean) =>
    call<ManagedSettings>('settings', { session_id, ...(refresh_models ? { refresh_models } : {}) }),
  codexModels: (workspace_root: string) => call<ManagedModelOption[]>('codex.models', { workspace_root }),
  acpModels: (workspace_root: string, runtime_provider: 'acp.deepseek-harness' | 'acp.opencode' | 'acp.workbuddy' | 'acp.antigravity', runtime_instance_id?: string) =>
    call<ManagedModelOption[]>('acp.models', { workspace_root, runtime_provider, ...(runtime_instance_id ? { runtime_instance_id } : {}) }),
  setModel: (session_id: string, model_id: string) => call<ManagedSettings>('model.set', { session_id, model_id }),
  locateResult: (session_id: string, path: string) =>
    call<{ path: string; absolute_path: string; directory: boolean }>('result.locate', { session_id, path }),
  revealResult: (session_id: string, path: string) => call<{ revealed: boolean }>('result.reveal', { session_id, path }),
  artifacts: (session_id: string) => call<{ items: ManagedWorkflowArtifact[] }>('artifact.list', { session_id }),
  linkArtifact: (session_id: string, message_sequence: number, { run_id, artifact_id, sha256 }: ManagedWorkflowArtifact) =>
    call<ManagedEvent>('artifact.link', { session_id, message_sequence, run_id, artifact_id, sha256 }),
  artifactSource: (session_id: string, sequence: number) =>
    call<{ run_id: string; artifact_id: string }>('artifact.source', { session_id, sequence }),
  artifactPreview: (session_id: string, sequence: number) =>
    call<ManagedArtifactPreview>('artifact.preview', { session_id, sequence }),
  selectFiles: (session_id: string, writable: boolean) => call<ManagedFileGrant | null>('select_files', { session_id, writable }),
  selectImage: (session_id: string) => call<ManagedImageGrant | null>('select_image', { session_id }),
  pasteImage: async (session_id: string, file: File) =>
    call<ManagedImageGrant>('paste_image', { session_id, image_base64: await readClipboardImage(file) }),
  listDraftImages: (session_id: string) =>
    call<{ images: ManagedImageGrant[] }>('list_draft_images', { session_id }),
  restoreImage: ({ session_id, item_id, revision }: ManagedInboxItem) =>
    call<ManagedImageGrant | { images: ManagedImageGrant[] }>('restore_image', { session_id, item_id, revision })
      .then(result => 'images' in result ? result.images : [result]),
  releaseImage: (session_id: string, image_grant_id: string) => call<{ released: boolean }>('release_image', { session_id, image_grant_id }),
  send: (session_id: string, content: string, request_id: string, file_grant_id?: string, imageGrantIds?: readonly string[], model_id?: string, fileReferences?: ManagedFileReference[], skillReferences?: ManagedSkillReference[], expectedProvider?: ManagedProvider, reasoningEffort?: string, switchSelection?: string) => call<ManagedReceipt>('send', {
    session_id, content, request_id, ...(file_grant_id ? { file_grant_id } : {}),
    ...(imageGrantIds?.length === 1 ? { image_grant_id: imageGrantIds[0] }
      : imageGrantIds?.length ? { image_grant_ids: imageGrantIds } : {}),
    ...(model_id ? { model_id } : {}), ...(expectedProvider ? { expected_provider: expectedProvider } : {}), ...(fileReferences?.length ? { file_references: fileReferences } : {}),
    ...(reasoningEffort ? { reasoning_effort: reasoningEffort } : {}),
    ...(switchSelection ? { expected_switch_selection: switchSelection } : {}),
    ...(skillReferences?.length ? { skill_references: skillReferences } : {}),
  }),
  updateInbox: (session_id: string, item_id: string, revision: number, content: string, model_id?: string) => call<{ items: ManagedInboxItem[] }>('inbox.update', { session_id, item_id, revision, content, ...(model_id ? { model_id } : {}) }),
  cancelInbox: (session_id: string, item_id: string, revision: number) => call<{ items: ManagedInboxItem[] }>('inbox.cancel', { session_id, item_id, revision }),
  dismissFailedInbox: (session_id: string, item_id: string, revision: number) =>
    call<{ items: ManagedInboxItem[] }>('inbox.dismiss_failed', { session_id, item_id, revision }),
  reorderInbox: (item: ManagedInboxItem, neighbor: ManagedInboxItem) => call<{ items: ManagedInboxItem[] }>('inbox.reorder', {
    session_id: item.session_id, item_id: item.item_id, revision: item.revision,
    neighbor_id: neighbor.item_id, neighbor_revision: neighbor.revision,
  }),
  steerInbox: (item: ManagedInboxItem, expected_turn_id: string) => call<ManagedReceipt>('inbox.steer', {
    session_id: item.session_id, item_id: item.item_id, revision: item.revision, expected_turn_id,
  }),
  createSideChat: (session_id: string, request_id: string) =>
    call<{ session: ManagedSession; request_id: string }>('side-chat.create', { session_id, request_id }),
  forkConversation: (session_id: string, request_id: string, turn_id: string) =>
    call<{ session: ManagedSession; request_id: string }>('native-fork.create', { session_id, request_id, turn_id }),
  revertConversation: (session_id: string, request_id: string, before_turn_id?: string) =>
    call<{ session_id: string; request_id: string; removed_count: number }>(before_turn_id ? 'native-revert.start' : 'native-revert.check',
      { session_id, request_id, ...(before_turn_id ? { before_turn_id } : {}) }),
  sideChatResult: (session_id: string, sequence: number) =>
    call<{ source_session_id: string; content: string }>('side-chat.result', { session_id, sequence }),
  resumeInbox: (session_id: string) => call<{ items: ManagedInboxItem[]; paused_reason?: string | null }>('inbox.resume', { session_id }),
  steer: (session_id: string, content: string, request_id: string, expected_turn_id: string) => call<ManagedReceipt>('steer', { session_id, content, request_id, expected_turn_id }),
  events: (session_id: string, cursor?: string, direction: 'after' | 'before' | 'latest' = 'after', limit = 100) =>
    call<ManagedEventPage>('events', { session_id, cursor, direction, limit }),
  searchMessages: (project_id: string, query: string, before?: number) => call<ManagedMessageMatches>('messages.search', { project_id, query, before }),
  searchAllMessages: (query: string, before?: number) => call<ManagedMessageMatches>('messages.search', { all_projects: true, query, before }),
  searchSessionMessages: (session_id: string, query: string, history_revision: number, before?: number) =>
    call<ManagedMessageMatches>('messages.search.session', { session_id, query, history_revision, before }),
  conversationTurns: (session_id: string, history_revision: number, before?: number) =>
    call<ManagedMessageMatches>('messages.search.session', { session_id, history_revision, before }),
  handoffContext: (session_id: string, boundary?: { sequence: number; turn: string }) =>
    call<ConversationHandoffContext>('context.handoff', { session_id, before: boundary && [boundary.sequence, boundary.turn] }),
  workspaceWriter: (session_id: string) => call<
    { state: 'free' | 'occupied' } | { state: 'conversation'; session: ManagedSession } | { state: 'mission'; mission_id: string; title: string }
  >('workspace.writer', { session_id }),
  reconcile: (session_id: string) => call<{ reconciliation?: { native_session_verified?: boolean } }>('reconcile', { session_id }),
  deleteUnresolved: (session_id: string) =>
    call<{ session_id: string; deleted: boolean }>('recovery.delete', { session_id }),
  interrupt: (session_id: string, expected_turn_id?: string) => call<unknown>('interrupt', { session_id, expected_turn_id }),
  request: (request_id: string, reconcile = false) => call<ManagedRequestState>(reconcile ? 'request.reconcile' : 'request.get', { request_id }),
};
