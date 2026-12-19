import { ConversationMissions } from './ConversationMissions';
import { suggestMission } from './missionConversation';
import { ConversationDraftShelf } from './ConversationDraftShelf';
import { ConversationDelegation } from './ConversationDelegation';
import { overviewResults } from './overviewResults';
import { submissionPolicy } from './conversationSubmission';
import { validCatchupPage, watchReceipts } from './receiptRecovery';
import { Fragment, useCallback, useEffect, useId, useLayoutEffect, useMemo, useRef, useState, useSyncExternalStore, type ClipboardEvent, type ComponentPropsWithRef, type CSSProperties, type HTMLAttributes, type KeyboardEvent as ReactKeyboardEvent, type ReactNode, type SyntheticEvent } from 'react';
import { createPortal } from 'react-dom';
import { useConversationSidebar } from '../components/ConversationSidebarContext';
import { useNavigationPreference } from '../components/useNavigationPreference';
import { useConversationIntentPrefetch } from './useConversationIntentPrefetch';
import { Users, Copy, Archive, ArrowDown, ArrowLeft, ArrowRight, ArrowUp, BookOpen, ChartPie, CornerDownRight, Check, ChevronDown, ChevronRight, ChevronUp, CircleAlert, Clock, FileCode2, Folder, GitFork, ImagePlus, Info, List, LoaderCircle, MessageSquarePlus, MoreHorizontal, PanelLeft, PanelRight, Pencil, Pin, Plus, RotateCcw, Search, Shield, SlidersHorizontal, Square, Trash2, X } from 'lucide-react';
import { agentApi, type AcpRuntimeProfile, type WorkspaceRegistryBinding } from '../services/agentApi';
import { managedCreatableProviders, managedProviderNames, managedSessions, type ClaudeExecutionAccess, type CodexExecutionAccess, type NativeExecutionAccess, type ManagedCatalog, type ManagedEvent, type ManagedFileGrant, type ManagedFileReference, type ManagedFirstSubmission, type ManagedImageGrant, type ManagedPreview, type ManagedProvider, type ManagedReceipt, type ManagedSettings, type ManagedSession, type ManagedStatus, type ManagedTurnState, type ManagedInboxItem, type ManagedServiceCatalog, type ManagedServiceRoute } from '../services/managedSessions';
import { applyLivePreview, boundedManagedEvents, hasSubmittedMessageEvent, managedConversation, managedSubmittedMessageEvent, submittedProviderRequest, managedError, pairManagedActivities, visibleManagedPreview, type LivePreviewState } from './managedConversationModel';
import { conversationDraftStorageKey, conversationDraftStorageTarget, keepConversationDraftCopy, readConversationDraftCopy,
  readConversationReadThrough, readManagedConversationUiState, writeConversationDraft, writeConversationReadThrough,
  writeManagedConversationUiState, type ConversationDraftCopy, type ConversationDraftScope,
  type ConversationReadingPosition, type ManagedConversationUiState } from './managedConversationUiState';
import type { ManagedSkill, ManagedSkillReference, SkillCatalogScope } from '../services/managedSessions';
import { WorkspaceFeedback, type WorkspaceIssue } from './WorkspaceFeedback';
import { BusyIndicator } from '../components/BusyIndicator';
import { ModalSurface } from '../components/ModalSurface';
import { PanelSplitter } from '../components/PanelSplitter';
import { ConversationOverview } from './ConversationOverview';
import { ConversationHeaderContext } from './ConversationHeaderContext';
import { ConversationDetailsPopover } from './ConversationDetailsPopover';
import { ConversationModelMenu, isReasoningEffort, type ReasoningEffort } from './ConversationModelMenu';
import { ConversationTools } from './ConversationTools';
import { ConversationCapabilities, type ConversationWorkflowSelection } from './ConversationCapabilities';
import { useConversationCommandMenu } from './ConversationCommandMenu';
import { ConversationPromptSnippets } from './ConversationPromptSnippets';
import { ConversationDelivery } from './ConversationDelivery';
import { isConversationDocument, readConversationDocument } from './conversationDocumentImport';
import { ConversationQuestions } from './ConversationQuestions';
import { ConversationActivity } from './ConversationActivity';
import { conversationTurnTiming, turnTimingKey } from './conversationTiming';
import { ConversationFind } from './ConversationFind';
import { ConversationTurnNavigator, ConversationTurnRail } from './ConversationTurnNavigator';
import { ConversationHistoryDirectory } from './ConversationHistoryDirectory';
import { ProjectMessageSearch } from './ProjectMessageSearch';
import { messageReferenceToken, messageReferences, type MessageReference } from './conversationMessageReferences';
import { locateConversationRequest, type ConversationActionTarget } from '../work/requestLocation';
import { conversationWorkStatus, type ConversationWorkSnapshot } from '../work/conversationActions';
import type { NavigationTarget } from '../types';
import { ConversationPermissionMenu, executionAccessLabel, isConversationAccess } from './ConversationPermissionMenu';
import { executorSettingsField } from './aiConnectionsTabs';
import { executorInstallGuide, executorStateLabel, WorkBuddySetup } from './ExecutorSetup';
import { useExecutorDirectory } from '../services/executorDirectory';
import type { ExecutorSwitchHandoff, ExecutorSwitchPreview, ExecutorSwitchRecovery, ExecutorSwitchSelection } from '../services/managedSessions';
import { ConversationProjectList, type ConversationProjectNavigation, type ConversationSelection } from './ConversationProjectList';
import { ConversationGitWorkspaceButton } from './ConversationGitWorkspaces';
import { useConversationDirectory } from './useConversationDirectory';
import { ConversationToolbarMenu, ExecutorLogo, navigateMenu } from './ConversationToolbarMenu';
import { ManagedConversationPreview, ManagedConversationTimeline, type ConversationResourceAccess } from './ManagedConversationTimeline';
import { activateWorkspaceTab, ConversationWorkspace, emptyConversationWorkspace, type ConversationWorkspaceState, type ManagedPreviewBinding } from './ConversationWorkspace';
import type { WorkspaceBrowserJump } from './WorkspaceBrowser';
import { completedToolReview, conversationResults, workflowArtifactFor } from './managedToolReview';
import { ConversationDiffDraft } from './ConversationDiffDraft';
import { formatReviewMessage, maxDiffComments, parseDiffComments, parseWebComments,
  type DiffComment, type DiffCommentAnchor, type WebComment } from './conversationReviewComments';
import { ManagedConversationSettings } from './ManagedConversationSettings';
import { ConversationUsage } from './ConversationUsage';
import { copyText } from '../lib/clipboard';
import { ManagedConversationHandoff } from './ManagedConversationHandoff';
import { ManagedWorkflowArtifactPicker } from './ManagedWorkflowArtifactPicker';
import { conversationPathKey } from './conversationWorkspaceTarget';
import { conversationDraftKey } from './workItemConversation';
import { failedManagedSubmission, recoveredManagedMessage, retryDraft } from './managedConversationRetry';
import './WorkspaceConversationPanel.css';
import '../components/ProductWorkspace.css';

type SidePane = { session: ManagedSession; bringReply: (sessionId: string, sequence: number) => Promise<void> };
type Props = { active?: boolean; conversationStates?: ConversationWorkSnapshot | null; onAddDirectory?: () => void; projectId: string; includeChildren: boolean; paths: WorkspaceRegistryBinding[]; projectLabels?: ReadonlyMap<string, string>; initialPath?: string; initialSessionId?: string; initialActionTarget?: ConversationActionTarget; initialMessageSequence?: number; initialSelection?: ConversationSelection; initialDraft?: boolean; initialReadingView?: boolean; workItemRequest?: string; projectNavigation?: ConversationProjectNavigation; welcome?: ReactNode; context?: (directory?: ReactNode, showProject?: boolean) => ReactNode; onRevealResult?: (path: string, sessionId: string) => Promise<void>; onOpenWorkflowRun?: (runId: string) => void; onOpenWorkflow?: (workflow: ConversationWorkflowSelection) => void; onOpenMission?: (id: string) => void; onManageSkills?: () => void; onLocationChange?: (target: NavigationTarget) => void; sidePane?: SidePane };
type SessionMenu = ConversationSelection & { trigger: HTMLElement; x: number; y: number;
  scope: 'history' | 'manage' | 'actions'; page?: 'export' | 'tools' | 'side' };
type SessionDialog = ConversationSelection & { kind: 'rename' | 'delete'; trigger: HTMLElement };

const emptyEvents: ManagedEvent[] = [];
const historySize = { min: 184, initial: 244, max: 328 };
const historyDockMin = 640;
const reviewSize = { min: 270, initial: 600, max: 760 };
const conversationMin = 400;
const draftCheckpointMs = 125;

function createConversationPreviewStore() {
  let snapshot: { session: string; current: ManagedPreview } | null = null;
  const listeners = new Set<() => void>();
  return {
    getSnapshot: () => snapshot,
    subscribe(listener: () => void) {
      listeners.add(listener);
      return () => { listeners.delete(listener); };
    },
    publish(next: typeof snapshot) {
      if (snapshot?.session === next?.session && snapshot?.current === next?.current) return;
      snapshot = next;
      for (const listener of listeners) listener();
    },
  };
}

function ConversationLiveTail({ store, session, turn, entries, provider, waiting, onContentChange }: {
  store: ReturnType<typeof createConversationPreviewStore>;
  session: string;
  turn: string;
  entries: ManagedEvent[];
  provider: string;
  waiting: boolean;
  onContentChange: () => void;
}) {
  const snapshot = useSyncExternalStore(store.subscribe, store.getSnapshot);
  const preview = snapshot?.session === session ? snapshot.current : null;
  const content = visibleManagedPreview(preview, turn, entries);
  const layout = useRef(onContentChange);
  useLayoutEffect(() => { layout.current = onContentChange; }, [onContentChange]);
  useLayoutEffect(() => { if (content?.trim()) layout.current(); }, [content, preview?.continuation]);
  if (content?.trim()) return <ManagedConversationPreview provider={provider} content={content} continuation={preview?.continuation} />;
  return waiting ? <div className="conversation-generating" role="status"><BusyIndicator size={14} />{turn ? '生成中' : '等待执行'}</div> : null;
}

function savedPaneWidth(pane: string, size: typeof historySize) {
  try {
    const width = Number(localStorage.getItem(`workspace-conversation-pane:${pane}`));
    if (Number.isInteger(width) && width >= size.min && width <= size.max) return width;
  } catch {
    // The current window can still resize panes when storage is unavailable.
  }
  return undefined;
}

function savePaneWidth(pane: string, width: number) {
  try { localStorage.setItem(`workspace-conversation-pane:${pane}`, String(width)); } catch { /* use window state */ }
}
function managedPreviewStorageKey(projectId: string) {
  return `workspace-conversation-managed-preview.v1:${encodeURIComponent(projectId)}`;
}
function restoreManagedPreviewBindings(projectId: string): Record<string, ConversationWorkspaceState> {
  try {
    const raw = JSON.parse(localStorage.getItem(managedPreviewStorageKey(projectId)) || '{}') as Record<string, ManagedPreviewBinding>;
    return Object.fromEntries(Object.entries(raw).filter(([, item]) => item && typeof item.sessionId === 'string'
      && typeof item.pluginId === 'string' && typeof item.viewId === 'string'
      && typeof item.workspaceRoot === 'string' && typeof item.registeredRoot === 'string').map(([key, binding]) => [key, {
      ...emptyConversationWorkspace, tabs: ['preview'], active: 'preview',
      managedPreview: { ...binding, url: '', browser: { history: [], index: -1 } },
    }]));
  } catch { return {}; }
}
function persistManagedPreviewBinding(projectId: string, workspaceKey: string, binding?: ManagedPreviewBinding) {
  try {
    const key = managedPreviewStorageKey(projectId);
    type SavedBinding = Omit<ManagedPreviewBinding, 'url' | 'browser'>;
    const stored = JSON.parse(localStorage.getItem(key) || '{}') as Record<string, SavedBinding>;
    if (binding) {
      const { url: _url, browser: _browser, ...saved } = binding;
      stored[workspaceKey] = saved;
    }
    else delete stored[workspaceKey];
    if (Object.keys(stored).length) localStorage.setItem(key, JSON.stringify(stored));
    else localStorage.removeItem(key);
  } catch { /* the CLI still owns the live session; UI state can be restored from CLI if storage is unavailable */ }
}
function isSendKey(event: ReactKeyboardEvent<HTMLTextAreaElement>) {
  return event.key === 'Enter' && !event.shiftKey && !event.ctrlKey && !event.altKey && !event.metaKey
    && !event.repeat && !event.nativeEvent.isComposing && event.keyCode !== 229;
}

function ConversationComposerCard({ cardProps, beforeInput, input, attachments, children }: {
  cardProps: HTMLAttributes<HTMLDivElement>;
  beforeInput: ReactNode;
  input: ComponentPropsWithRef<'textarea'>;
  attachments?: ReactNode;
  children: ReactNode;
}) {
  return <div className="workspace-conversation-composer-card" {...cardProps}>
    <div className="conversation-composer-context">{beforeInput}</div>
    <textarea maxLength={32000} rows={1} {...input} />
    {attachments}
    {children}
  </div>;
}
type ComposerSubmission = {
  text: string;
  files: ManagedFileReference[];
  skills: ManagedSkillReference[];
  comments: DiffComment[];
  pages: WebComment[];
  grantId?: string;
  imageGrantIds?: readonly string[];
};
type Pending = { request_id: string; operation: 'create' | 'send' | 'steer' | 'acp-command' | 'side-chat' | 'native-fork' | 'native-revert'; session_id?: string; expected_turn_id?: string; content?: string; catalog_revision?: string; workspace_root?: string; runtime_provider?: ManagedProvider; runtime_instance_id?: string; project_id?: string; execution_access?: CodexExecutionAccess | ClaudeExecutionAccess; model_id?: string; service_route?: ManagedServiceRoute; had_attachments?: boolean; had_references?: boolean; had_diff_comments?: boolean;
  snapshot?: ComposerSubmission;
  hostFirstSend?: boolean;
  switchSubmission?: boolean;
  switchSelection?: string;
  stoppedWaiting?: boolean;
  switchFailure?: 'create_rejected' | 'not_delivered';
  switchTargetActive?: boolean;
  reasoning_effort?: ReasoningEffort;
  consumedDraft?: boolean;
  recovery?: boolean;
};
const isInboxSubmission = (request: Pending) => request.operation === 'send' || request.operation === 'acp-command';
// Scope the grace period to one continuous episode, never to the previous selection.
function useRecoveryDelay(key: string | undefined, delay = 2000) {
  const [elapsed, setElapsed] = useState<string>();
  useEffect(() => {
    setElapsed(undefined);
    if (!key) return;
    const timer = window.setTimeout(() => setElapsed(key), delay);
    return () => window.clearTimeout(timer);
  }, [key, delay]);
  return Boolean(key && elapsed === key);
}

function receiptFromLedger(payload: unknown): ManagedReceipt | undefined {
  if (!payload || typeof payload !== 'object' || !('request_id' in payload) || typeof payload.request_id !== 'string'
    || !('session' in payload) || !payload.session || typeof payload.session !== 'object'
    || !('session_id' in payload.session) || typeof payload.session.session_id !== 'string'
    || !('runtime_provider' in payload.session) || typeof payload.session.runtime_provider !== 'string'
    || !Object.prototype.hasOwnProperty.call(managedProviderNames, payload.session.runtime_provider)) return;
  return payload as ManagedReceipt;
}
const providerName = (provider: ManagedProvider) => managedProviderNames[provider] ?? provider;
const directoryName = (path?: string | null) => path?.split(/[\\/]/).filter(Boolean).pop() || path || '';
function supportsNativeImageInput(provider: ManagedProvider | undefined, reported: boolean | undefined) {
  // The current native grant and request contract is implemented for Codex only.
  return provider === 'personal.codex' && reported === true;
}
const maxComposerImages = 4;
const projectInstructionNames = new Set(['AGENTS.md', 'AGENTS.override.md', 'CLAUDE.md']);
type DraftAccessDefaults = {
  'personal.codex'?: CodexExecutionAccess;
  'personal.claude'?: ClaudeExecutionAccess | 'selected_workspace_files';
  'acp.deepseek-harness'?: NativeExecutionAccess;
  'acp.opencode'?: Exclude<NativeExecutionAccess, 'workspace_write'>;
  'acp.workbuddy'?: Exclude<NativeExecutionAccess, 'workspace_write'>;
  'acp.antigravity'?: 'full_access';
};

function normalizeDraftAccessDefaults(value: unknown): DraftAccessDefaults {
  if (!value || typeof value !== 'object') return {};
  return Object.fromEntries(managedCreatableProviders.flatMap(provider => {
    const access = (value as Record<string, unknown>)[provider];
    return isConversationAccess(provider, access) ? [[provider, access]] : [];
  }));
}
function normalizeReasoningPreferences(value: unknown): Record<string, ReasoningEffort> {
  if (!value || typeof value !== 'object' || Array.isArray(value)) return {};
  return Object.fromEntries(Object.entries(value).filter(([, effort]) => isReasoningEffort(effort)).slice(-400));
}
const pendingKey = (project: string) => `workspace-conversation-pending.v1:${project}`;
function normalizeBookmarks(value: unknown): Record<string, number[]> {
  if (!value || typeof value !== 'object' || Array.isArray(value)) return {};
  return Object.fromEntries(Object.entries(value).slice(-200).flatMap(([session, sequences]) => {
    if (!session.startsWith('managed:') || !Array.isArray(sequences)) return [];
    return [[session, [...new Set(sequences.filter((item): item is number =>
      typeof item === 'number' && Number.isSafeInteger(item) && item > 0))].slice(-100)]];
  }));
}
function readPending(project: string): Pending[] {
  try {
    const value = JSON.parse(localStorage.getItem(pendingKey(project)) || 'null') as (Pending & { additional?: unknown }) | null;
    const additional = Array.isArray(value?.additional) ? value.additional : [];
    return [value, ...additional].flatMap(item => {
      if (!item || typeof item.request_id !== 'string' || !['create', 'send', 'steer', 'acp-command', 'side-chat', 'native-fork', 'native-revert'].includes(item.operation)) return [];
      if (['steer', 'native-fork', 'native-revert'].includes(item.operation) && (typeof item.expected_turn_id !== 'string' || !item.expected_turn_id)) return [];
      const { additional: _additional, ...request } = item;
      return [request as Pending];
    });
  } catch { return []; }
}
function blocks(held: Pending, request: Pending): boolean {
  if (held.recovery) return false;
  if ([held.operation, request.operation].some(operation => ['side-chat', 'native-fork', 'native-revert'].includes(operation))) {
    return held.operation === request.operation && held.session_id === request.session_id;
  }
  if (held.operation === 'create' || request.operation === 'create') return held.operation === request.operation;
  return !held.session_id || !request.session_id || held.session_id === request.session_id;
}
function timeLabel(time?: string) {
  if (!time) return '';
  const date = new Date(/^\d+$/.test(time) ? Number(time) * 1000 : time);
  return Number.isNaN(date.getTime()) ? '' : date.toLocaleString('zh-CN', { month: 'numeric', day: 'numeric', hour: '2-digit', minute: '2-digit' });
}

function appendCatalog(current: ManagedCatalog, page: ManagedCatalog): ManagedCatalog {
  const known = new Set(current.sessions.map(item => item.session_id));
  return {
    ...page,
    sessions: [...current.sessions, ...page.sessions.filter(item => !known.has(item.session_id))],
    summaries: { ...current.summaries, ...page.summaries },
  };
}

type CachedConversation = {
  events: ManagedEvent[];
  cursor: string;
  historyRevision: number;
  turn: ManagedTurnState;
};

type SubmittedMessage = { session: string; request: string; after: number; text: string;
  providerRequest?: string; turn?: string | null; imageCount: number };

function SubmittedMessageBubble({ text, imageCount = 0, request, feedback }: { text: string; imageCount?: number; request?: string; feedback?: ReactNode }) {
  return <article className="user conversation-submitted-message" data-submitted-request={request}>
    <strong className="managed-message-author">你</strong>
    <div className="managed-user-bubble">
      {text ? <p className="managed-message-text">{text}</p> : null}
      {imageCount ? <small className="managed-message-attachment">包含 {imageCount} 张图片</small> : null}
    </div>
    {feedback}
  </article>;
}

export function WorkspaceConversationPanel({ active = true, conversationStates, projectId, includeChildren, paths, projectLabels, initialPath, initialSessionId, initialActionTarget, initialMessageSequence, initialSelection, initialDraft, initialReadingView, workItemRequest, projectNavigation, welcome, context, onRevealResult, onOpenWorkflowRun, onOpenWorkflow, onOpenMission, onManageSkills, onAddDirectory, onLocationChange, sidePane }: Props) {
  const [catalog, setCatalog] = useState<ManagedCatalog | null>(null);
  const [selected, setSelected] = useState<ManagedSession | null>(sidePane?.session ?? initialSelection?.session ?? null);
  const [sideSessions, setSideSessions] = useState<Record<string, ManagedSession>>({});
  const [openedSelection, setOpenedSelection] = useState(initialSelection);
  const [events, setEvents] = useState<ManagedEvent[]>([]);
  const recentWindows = useRef(new Map<string, CachedConversation>());
  const readingWindows = useRef(new Map<string, { revision: number; events: ManagedEvent[] }>());
  const historyInvalidated = useRef<string | undefined>(undefined);
  const displayedRevision = useRef<{ session: string; revision: number } | undefined>(undefined);
  const [previewStore] = useState(createConversationPreviewStore);
  const [findSession, setFindSession] = useState('');
  const [findTarget, setFindTarget] = useState<{ session: string; sequence: number; focus?: boolean }>();
  const findOrigin = useRef<HTMLElement | null>(null);
  const findRequest = useRef(0);
  const [projectSearch, setProjectSearch] = useState(false);
  const [messageJump, setMessageJump] = useState<MessageReference | undefined>(() => initialSelection?.messageSequence
    ? { session_id: initialSelection.session.session_id, sequence: initialSelection.messageSequence }
    : initialSessionId && initialMessageSequence ? { session_id: initialSessionId, sequence: initialMessageSequence } : undefined);
  const [status, setStatus] = useState<ManagedStatus | null>(null);
  const [executorSwitch, setExecutorSwitch] = useState<ExecutorSwitchPreview & { session: string; removeAttachments: boolean }>();
  const [switchAttachments, setSwitchAttachments] = useState<{ session: string; target: ManagedProvider }>();
  const executorMutation = useRef<string | null>(null);
  const executorReadRevision = useRef(0);
  const [executorChoosing, setExecutorChoosing] = useState(false);
  const [executorRevision, setExecutorRevision] = useState(0);
  const [executorIssue, setExecutorIssue] = useState<{ session: string; message: string }>();
  const [initialUiState] = useState(() => readManagedConversationUiState(projectId));
  const [provider, setProvider] = useState<ManagedProvider>(() => {
    const preferred = initialUiState.defaultProvider;
    return managedCreatableProviders.find(id => id === preferred) || 'personal.codex';
  });
  const [path, setPath] = useState(initialPath || paths[0]?.path || '');
  const targetSelectionHandled = useRef(Boolean(sidePane || initialDraft || initialSelection));
  const activeRef = useRef(active);
  activeRef.current = active;
  const intentPrefetch = useConversationIntentPrefetch(projectId, active && !sidePane);
  useEffect(() => {
    if (!active || initialSessionId && !selected && !targetSelectionHandled.current) return;
    const owner = selected?.project_id || projectId;
    onLocationChange?.({ page: 'builtin-ai', projectId: owner, projectName: projectLabels?.get(owner), workspace: selected?.workspace_ref || path, ...(selected ? { sessionId: selected.session_id } : { newConversation: true }) });
  }, [active, selected, projectId, projectLabels, path, initialSessionId, onLocationChange]);
  const defaultAccess = useNavigationPreference(
    `conversation.project-access.v1:${encodeURIComponent(projectId)}`, normalizeDraftAccessDefaults,
  );
  const reasoning = useNavigationPreference(
    `conversation.reasoning.v1:${encodeURIComponent(projectId)}`, normalizeReasoningPreferences,
  );
  const [accessOverrides, setAccessOverrides] = useState<{ path: string; choices: DraftAccessDefaults }>();
  const [opencodeInstance, setOpencodeInstance] = useState(initialUiState.defaultOpenCodeInstance || 'acp.opencode');
  const [profileReload, setProfileReload] = useState(0);
  const executorDirectory = useExecutorDirectory(active);
  const opencodeDirectory = executorDirectory.rows?.find(row => row.provider_id === 'acp.opencode');
  const opencodeInstanceStatus = opencodeDirectory?.instances?.find(row => row.instance_id === opencodeInstance);
  const workBuddy = executorDirectory.rows?.find(row => row.provider_id === 'acp.workbuddy');
  const [opencodeProfiles, setOpencodeProfiles] = useState<{ project: string; state: 'loading' | 'ready' | 'error'; items: AcpRuntimeProfile[] }>({ project: projectId, state: 'loading', items: [] });
  useEffect(() => {
    // The profile editor endpoint is a fallback for older hosts. Current
    // hosts already return the resolved instance inventory in the directory.
    if (!active || provider !== 'acp.opencode' || opencodeDirectory || !executorDirectory.error) return;
    let disposed = false;
    setOpencodeProfiles({ project: projectId, state: 'loading', items: [] });
    void agentApi.acpRuntimeProfiles().then(snapshot => {
      if (disposed) return;
      const items = snapshot.profiles.filter(profile => /^acp\.[A-Za-z0-9._-]{1,64}$/.test(profile.provider_id)
        && profile.provider_id.trim() === profile.provider_id
        && ['opencode', 'opencode.exe', 'opencode-cli', 'opencode-cli.exe'].includes(profile.executable.split(/[\\/]/).pop()?.toLowerCase() || '')
        && profile.args.length === 1 && profile.args[0] === 'acp');
      setOpencodeProfiles({ project: projectId, state: 'ready', items });
    }).catch(() => {
      if (!disposed) setOpencodeProfiles({ project: projectId, state: 'error', items: [] });
    });
    return () => { disposed = true; };
  }, [active, provider, projectId, profileReload, opencodeDirectory, executorDirectory.error]);
  const opencodeProfilesReady = opencodeProfiles.project === projectId && opencodeProfiles.state === 'ready';
  const opencodeProfile = opencodeProfilesReady ? opencodeProfiles.items.find(item => item.provider_id === opencodeInstance) : undefined;
  const opencodeSelectionReady = opencodeDirectory
    ? opencodeInstanceStatus?.state === 'installed'
    : Boolean(opencodeProfile?.enabled);
  // Account observations expire. The native submit path remains authoritative
  // when the last account check is absent or stale.
  const workBuddySelectionReady = workBuddy?.state === 'ready' || workBuddy?.state === 'check_account';
  const providerInstallation = executorDirectory.rows?.find(row => row.provider_id === provider);
  const draftExecutor = providerInstallation?.provider_id === 'acp.opencode' && opencodeInstanceStatus
    ? { ...providerInstallation, ...opencodeInstanceStatus } : providerInstallation;
  const opencodeSelectionIssue = opencodeDirectory
    ? !opencodeInstanceStatus ? '所选配置不存在，请选择一个配置。'
      : opencodeSelectionReady ? '' : executorStateLabel[opencodeInstanceStatus.state]
    : opencodeProfiles.project !== projectId || opencodeProfiles.state === 'loading' ? '正在读取 OpenCode 配置…'
    : opencodeProfiles.state === 'error' ? 'OpenCode 配置读取失败，请在运行配置中重试。'
    : !opencodeProfiles.items.length ? '没有找到 OpenCode，请到「设置 → 执行器」检查。'
    : !opencodeProfile ? '所选配置不存在或不再是 OpenCode 原生配置，请核对后主动选择。'
    : !opencodeProfile.enabled ? '所选配置已停用，请启用或主动选择其他配置。' : '';
  const [drafts, setDrafts] = useState(initialUiState.drafts);
  const [draftFiles, setDraftFiles] = useState(initialUiState.draftFiles ?? {});
  const [draftSkills, setDraftSkills] = useState(initialUiState.draftSkills ?? {});
  const [draftDiffComments, setDraftDiffComments] = useState(initialUiState.draftDiffComments ?? {});
  const [draftWebComments, setDraftWebComments] = useState(initialUiState.draftWebComments ?? {});
  const [diffJump, setDiffJump] = useState<{ scope: string; comment: DiffComment }>();
  const [browserJump, setBrowserJump] = useState<{ scope: string; tab: `browser:${string}` | 'browser'; jump: WorkspaceBrowserJump }>();
  const [firstDrafts, setFirstDrafts] = useState(initialUiState.firstDrafts ?? {});
  const [modelSelections, setModelSelections] = useState(initialUiState.modelSelections ?? {});
  const [workItemDraft, setWorkItemDraft] = useState(workItemRequest);
  const draftRequestFor = (workspace?: string) => workspace && conversationPathKey(workspace) === conversationPathKey(initialPath) ? workItemDraft : undefined;
  const firstDraft = firstDrafts[conversationDraftKey(path, draftRequestFor(path))] ?? '';
  const openAttachmentsAfterCreate = useRef(false);
  const [pending, setPending] = useState<Pending[]>(() => readPending(projectId));
  const [transportRequest, setTransportRequest] = useState<Pending>();
  const [submittedMessages, setSubmittedMessages] = useState<SubmittedMessage[]>([]);
  const [busy, setBusy] = useState('');
  const [missingSteerRequest, setMissingSteerRequest] = useState('');
  const [stopRequestedTurn, setStopRequestedTurn] = useState<{session: string; turn: string} | null>(null);
  const [fileGrant, setFileGrant] = useState<{ session: string; value: ManagedFileGrant } | null>(null);
  const [imageGrants, setImageGrants] = useState<Record<string, ManagedImageGrant[]>>({});
  const imageGrantsRef = useRef(imageGrants);
  const imageRequest = useRef(false);
  const [imageBusy, setImageBusy] = useState(false);
  const [imageDraftRead, setImageDraftRead] = useState<{ session: string; state: 'loading' | 'ready' | 'error' }>();
  const [imageDraftRetry, setImageDraftRetry] = useState(0);
  const imageDraftVersion = useRef(0);
  const [attachmentIssue, setAttachmentIssue] = useState('');
  const [loading, setLoading] = useState(true);
  const [catalogIssue, setCatalogIssue] = useState(false);
  const [issue, setIssue] = useState<WorkspaceIssue | null>(null);
  const [notice, setNotice] = useState('');
  const [unresolvedCreate, setUnresolvedCreate] = useState<string>();
  const reconcilingRequests = useRef(new Set<string>());
  const lastAutomaticRecovery = useRef<string | undefined>(undefined);
  const [contextReadback, setContextReadback] = useState<{ session: string; text: string } | null>(null);
  const [contextFiles, setContextFiles] = useState<{ session: string; workspace: string; files: string[] }>();
  const [contextOpenFor, setContextOpenFor] = useState<string>();
  const [switchHandoff, setSwitchHandoff] = useState<{ session: string; saved?: ExecutorSwitchHandoff; draft?: string; issue?: string; busy?: boolean }>();
  const contextFilesRevision = useRef(0);
  const contextReadSequence = useRef(0);
  const [retryChoice, setRetryChoice] = useState('');
  const [messageDraft, setMessageDraft] = useState<{ session: string; content: string; mode: 'edit' | 'quote'; hadAttachments?: boolean; hadReferences?: boolean; skillReferences?: ManagedSkillReference[]; imageItem?: ManagedInboxItem } | null>(null);
  const [stateWarning, setStateWarning] = useState('');
  const [readbackHealth, setReadbackHealth] = useState<{ session: string; statusFailed: boolean; eventsFailed: boolean }>();
  const [reload, setReload] = useState(0);
  const [refresh, setRefresh] = useState(0);
  const [loadedSession, setLoadedSession] = useState('');
  const [search, setSearch] = useState('');
  const [historyDirectory, setHistoryDirectory] = useState(false);
  const [query, setQuery] = useState('');
  const [inboxEdits, setInboxEdits] = useState<Record<string, string>>({});
  const [editingInboxItem, setEditingInboxItem] = useState<string | null>(null);
  const [collapsedHistorySections, setCollapsedHistorySections] = useState<Set<string>>(() => new Set());
  const [archived, setArchived] = useState(false);
  const [deleted, setDeleted] = useState(false);
  const [rowMenu, setRowMenu] = useState<SessionMenu | null>(null);
  const [rowDialog, setRowDialog] = useState<SessionDialog | null>(null);
  const [deliveryDialog, setDeliveryDialog] = useState<{ session: string; title: string }>();
  const [inlineTitle, setInlineTitle] = useState<{ id: string; initial: string }>();
  const [headerPanel, setHeaderPanel] = useState<{ session: string; kind: 'turns' | 'skills' | 'git'; anchor: HTMLElement }>();
  const [rename, setRename] = useState('');
  const [settingsSession, setSettingsSession] = useState(initialSelection?.details ? initialSelection.session.session_id : '');
  const [handoffSource, setHandoffSource] = useState('');
  const [expandedQueueSession, setExpandedQueueSession] = useState<string>();
  const [showPromptSnippets, setShowPromptSnippets] = useState(false);
  const exportInProgress = useRef(false);
  const [handoffCompaction, setHandoffCompaction] = useState(false);
  const [handoffBoundary, setHandoffBoundary] = useState<{ turn: string; sequence: number }>();
  const [artifactPicker, setArtifactPicker] = useState<{ source: ManagedEvent; trigger: HTMLButtonElement } | null>(null);
  const [turnState, setTurnState] = useState<{ session: string; value: ManagedTurnState } | null>(null);
  const [browsingHistory, setBrowsingHistory] = useState(false);
  const [historyBusy, setHistoryBusy] = useState(false);
  const [createSettings, setCreateSettings] = useState(false);
  const [panelWidth, setPanelWidth] = useState(0);
  const layout = panelWidth > 0 && panelWidth <= 560 ? 'narrow' : panelWidth > 0 && panelWidth < 900 ? 'compact' : 'wide';
  const [historyWidth, setHistoryWidth] = useState(() => savedPaneWidth('history', historySize) ?? historySize.initial);
  const [reviewWidth, setReviewWidth] = useState(() => savedPaneWidth('review', reviewSize));
  const [workspaceStates, setWorkspaceStates] = useState<Record<string, ConversationWorkspaceState>>(() => restoreManagedPreviewBindings(projectId));
  const [reviewExpanded, setReviewExpanded] = useState(false);
  const reviewOrigin = useRef<HTMLElement | null>(null);
  const reviewToggle = useRef<HTMLButtonElement>(null);
  const reviewId = useId();
  const reviewTitleId = useId();
  const [dockedHistoryOpen, setDockedHistoryOpen] = useState(true);
  const [compactHistoryOpen, setCompactHistoryOpen] = useState<boolean | null>(null);
  const [startInHistory] = useState(() => Boolean(projectNavigation?.projects.length && !initialSessionId && !initialSelection && !initialDraft && !initialReadingView));
  const [awaitingStart, setAwaitingStart] = useState<{session: string; after: number; request?: string; turn?: string | null} | null>(null);
  const panel = useRef<HTMLElement>(null);
  const draftInput = useRef<HTMLTextAreaElement>(null);
  const documentPicker = useRef<HTMLInputElement>(null);
  const documentRead = useRef(false);
  const rowMenuElement = useRef<HTMLDivElement>(null);
  const actionOrigin = useRef<HTMLElement>(null);
  const pinFocus = useRef<{ sessionId: string; pinned: boolean; trigger: HTMLElement | null }>(null);
  const listToggle = useRef<HTMLButtonElement>(null);
  const historySearch = useRef<HTMLInputElement>(null);
  const createSettingsPanel = useRef<HTMLDivElement>(null);
  const focusComposerAfterCreate = useRef(false);
  const focusComposerAfterSteer = useRef(false);
  const listId = useId();
  const createSettingsId = useId();
  const createSettingsHeadingId = useId();
  const settingsId = useId();
  const settingsHeadingId = useId();
  const rowDialogHeadingId = useId();
  const composerStatusId = useId();
  useEffect(() => {
    function dismissAttachments(event: PointerEvent) {
      if (!(event.target instanceof Node)) return;
      panel.current?.querySelectorAll<HTMLDetailsElement>('.workspace-conversation-attachments[open]').forEach(details => {
        if (!details.contains(event.target as Node)) details.open = false;
      });
    }
    document.addEventListener('pointerdown', dismissAttachments);
    return () => document.removeEventListener('pointerdown', dismissAttachments);
  }, []);
  const composerShortcutsId = useId();
  const alive = useRef(true);
  const conversationWake = useRef<(() => void) | null>(null);
  const catalogVersion = useRef(0);
  const log = useRef<HTMLDivElement>(null);
  const follow = useRef(true);
  const newTurnAnchor = useRef<SubmittedMessage | undefined>(undefined);
  const [anchoredAboveLatest, setAnchoredAboveLatest] = useState(false);
  const [readingSequence, setReadingSequence] = useState<number>();
  const lastScrollTop = useRef(0);
  const uiState = useRef<ManagedConversationUiState>(initialUiState);
  const draftWrites = useRef(new Map<string, { scope: ConversationDraftScope; id: string; content: string; base: string }>());
  const draftTimer = useRef<number | undefined>(undefined);
  const [draftCopy, setDraftCopy] = useState<ConversationDraftCopy>();
  const hydratedSession = useRef('');
  const readingTimer = useRef<number | null>(null);
  const readingFrame = useRef<number | null>(null);
  const pendingReading = useRef<(ConversationReadingPosition & { sessionId: string }) | null>(null);
  const readingRestore = useRef<ConversationReadingPosition | null>(null);
  const historyVersion = useRef(0);
  const historyMode = useRef({ session: '', past: false });
  const selectedId = selected?.session_id;
  const bookmarks = useNavigationPreference(
    `workspace-conversation-bookmarks.v1:${encodeURIComponent(projectId)}`,
    normalizeBookmarks,
  );
  const selectedBookmarks = selectedId ? bookmarks.value[selectedId] : undefined;
  const currentConversation = useRef(selectedId);
  currentConversation.current = selectedId;
  const executorOptions = status?.session.session_id === selectedId ? status?.executor_switch : undefined;
  const pendingExecutor = executorOptions?.pending?.provider;
  const executorReceipt = executorOptions?.pending?.reconcile_request;
  const firstSwitchRequest = executorOptions?.first_request;
  const switchRequestForView = firstSwitchRequest ?? pending.find(request =>
    request.switchSubmission && !request.recovery && request.session_id === selectedId)?.request_id ?? executorReceipt;
  const [switchRecovery, setSwitchRecovery] = useState<{ session: string; receipt: ExecutorSwitchRecovery }>();
  const [openSwitchRecovery, setOpenSwitchRecovery] = useState<string>();
  const [openSessionRecovery, setOpenSessionRecovery] = useState<string>();
  const [recoveryDeleteError, setRecoveryDeleteError] = useState<{ session: string; code: string }>();
  const [confirmRecoveryDelete, setConfirmRecoveryDelete] = useState<string>();
  const sessionRecoveryId = useId();
  const [switchChecking, setSwitchChecking] = useState<string>();
  const switchReceipt = switchRecovery?.session === selectedId && switchRecovery?.receipt.request_id === switchRequestForView
    ? switchRecovery?.receipt : undefined;
  const composerProvider = pendingExecutor ?? selected?.runtime_provider;
  const [conversationServices, setConversationServices] = useState<{ id: string; value: ManagedServiceCatalog }>();
  const serviceCatalog = conversationServices?.id === selectedId ? conversationServices?.value : undefined;
  const [serviceRefresh, setServiceRefresh] = useState(0);
  const serviceProvider = selected?.runtime_provider;

  useEffect(() => {
    if (!active || !selectedId || !serviceProvider || serviceProvider === 'himind.builtin') return;
    let disposed = false;
    let directoryUnlisten: (() => void) | undefined;
    let version = 0;
    function refreshServices() {
      if (!selectedId || disposed) return;
      const local = ++version;
      void managedSessions.serviceCatalog(selectedId).then(value => {
        if (!disposed && local === version) setConversationServices({ id: selectedId, value });
      }).catch(() => {});
    }
    refreshServices();
    void Promise.resolve().then(() => managedSessions.onServiceDirectoryChange(refreshServices))
      .then(stop => { if (disposed) stop(); else directoryUnlisten = stop; })
      .catch(() => {});
    window.addEventListener('focus', refreshServices);
    return () => {
      disposed = true;
      directoryUnlisten?.();
      window.removeEventListener('focus', refreshServices);
    };
  }, [active, selectedId, serviceProvider, serviceRefresh, status?.service_accepted_request, status?.executor_switch?.pending?.provider]);

  async function chooseConversationService(serviceId?: string, modelId?: string) {
    if (!selectedId) return false;
    try {
      const route = await managedSessions.selectService(selectedId, serviceId, modelId);
      setConversationServices(current => current?.id === selectedId
        ? { id: selectedId, value: { ...current.value, ...route, selection_available: true } } : current);
      setServiceRefresh(current => current + 1);
      return true;
    } catch (error) {
      setIssue(managedError(error));
      return false;
    }
  }

  function openServiceSettings(add: boolean) {
    void agentApi.openSettingsWindow('ai', undefined, undefined, 'services', add ? 'conversation-add-service' : undefined)
      .catch(error => setIssue(managedError(error)));
  }
  const revealResult = useMemo(() => selectedId && onRevealResult ? (path: string) => onRevealResult(path, selectedId) : undefined, [selectedId, onRevealResult]);
  const compact = layout !== 'wide';
  const applicationSidebar = useConversationSidebar();
  const sharedSidebar = projectNavigation && !sidePane ? applicationSidebar : null;
  useEffect(() => {
    if (!active || !sharedSidebar) return;
    const open = () => setHistoryDirectory(true);
    window.addEventListener('himind:conversation-search', open);
    return () => window.removeEventListener('himind:conversation-search', open);
  }, [active, sharedSidebar]);
  const historyCanDock = !sidePane && !sharedSidebar && panelWidth >= historyDockMin;
  const showList = !sidePane && (sharedSidebar ? sharedSidebar.visible : historyCanDock ? dockedHistoryOpen : compactHistoryOpen === true);
  const historyView = !sharedSidebar && !historyCanDock && showList;
  const historyOverlay = historyView && window.innerWidth > 610;
  const historyOnly = historyView && !historyOverlay;
  const directory = useConversationDirectory({ enabled: (active || Boolean(sharedSidebar)) && showList && Boolean(projectNavigation), revision: reload, query, archived, deleted, limit: 24 });
  const scopedQuery = projectNavigation ? '' : query;
  const scopedArchived = !projectNavigation && archived;
  const scopedDeleted = !projectNavigation && deleted;
  const hasProjectScope = !projectNavigation || Boolean(projectId && !welcome);
  useLayoutEffect(() => {
    if ((!initialSelection && !initialDraft) || initialSelection?.details) return;
    const entry = panel.current?.querySelector<HTMLElement>('[data-conversation-entry]');
    (initialDraft ? draftInput.current ?? entry : entry)?.focus({ preventScroll: true });
  }, []);
  useLayoutEffect(() => {
    if (historyView && settingsSession) setCompactHistoryOpen(false);
  }, [historyView, settingsSession]);
  useLayoutEffect(() => {
    const element = panel.current;
    if (!element) return;
    const measure = () => {
      const width = Math.floor(element.clientWidth);
      if (width > 0) {
        setPanelWidth(width);
        setCompactHistoryOpen(current => current ?? (width < historyDockMin && startInHistory));
      }
    };
    measure();
    const observer = new ResizeObserver(measure);
    observer.observe(element);
    return () => observer.disconnect();
  }, [startInHistory]);
  const selectedGrant = fileGrant?.session === selectedId ? fileGrant?.value : undefined;
  const selectedImages = selectedId ? imageGrants[selectedId] ?? [] : [];
  const selectedImage = selectedImages[0];
  const imageDraftState = imageDraftRead?.session === selectedId ? imageDraftRead?.state : undefined;
  const imageDraftFailed = imageDraftState === 'error';
  const imageDraftUnavailable = selectedImages.some(image => image.unavailable);
  const readImageDraft = selected?.runtime_provider === 'personal.codex' || selected?.runtime_provider === 'acp.opencode';
  const imageDraftPending = readImageDraft && (!imageDraftState || imageDraftState === 'loading');
  const imageDraftBlocksSend = imageDraftPending || imageDraftFailed || imageDraftUnavailable;
  const pendingCreate = pending.find(request => request.operation === 'create' && !request.recovery);
  const pendingPath = pendingCreate && paths.find(item => conversationPathKey(item.path) === conversationPathKey(pendingCreate.workspace_root))?.path;
  const currentPath = pendingPath || (paths.some(item => item.path === path) ? path : paths[0]?.path || '');
  const [workBuddyDraft, setWorkBuddyDraft] = useState<{ key: string; value: ManagedServiceCatalog }>();
  const workBuddyDraftKey = JSON.stringify([projectId, conversationPathKey(currentPath)]);
  const workBuddyDraftScope = active && !selectedId && provider === 'acp.workbuddy' && currentPath ? workBuddyDraftKey : '';
  const liveWorkBuddyDraftScope = useRef(workBuddyDraftScope);
  liveWorkBuddyDraftScope.current = workBuddyDraftScope;
  const workBuddyDraftCatalog = workBuddyDraft?.key === workBuddyDraftScope ? workBuddyDraft.value : undefined;
  const draftServiceRoute = workBuddyDraftCatalog?.selected ?? undefined;
  const workBuddyServiceReady = Boolean(draftServiceRoute && workBuddyDraftCatalog?.selection_available
    && workBuddy?.registered_service_available);
  const ownsCurrentPath = Boolean(projectId && paths.find(row => row.path === currentPath)?.project_id === projectId);
  const projectAccess = ownsCurrentPath ? defaultAccess.value : {};
  const accessChoices = accessOverrides?.path === currentPath ? accessOverrides.choices : {};
  const codexAccess = accessChoices['personal.codex'] ?? projectAccess['personal.codex'] ?? 'text_suggestions';
  const claudeAccess = accessChoices['personal.claude'] ?? projectAccess['personal.claude'] ?? 'selected_workspace_files';
  const harnessAccess = accessChoices['acp.deepseek-harness'] ?? projectAccess['acp.deepseek-harness'] ?? 'read_only';
  const opencodeAccess = accessChoices['acp.opencode'] ?? projectAccess['acp.opencode'] ?? 'read_only';
  const workBuddyAccess = accessChoices['acp.workbuddy'] ?? projectAccess['acp.workbuddy'] ?? 'read_only';
  const antigravityAccess = accessChoices['acp.antigravity'] ?? projectAccess['acp.antigravity'];
  const draftExecutorReady = provider === 'acp.opencode' ? opencodeSelectionReady
    : provider === 'acp.workbuddy' ? draftServiceRoute ? workBuddyServiceReady : workBuddySelectionReady
    : provider === 'acp.antigravity' ? draftExecutor?.state === 'installed' && antigravityAccess === 'full_access'
    : draftExecutor?.state !== 'missing';

  useEffect(() => {
    if (!workBuddyDraftScope) return;
    let disposed = false;
    let stop: (() => void) | undefined;
    let version = 0;
    function refresh() {
      if (disposed) return;
      const read = ++version;
      void managedSessions.workBuddyDraftServices().then(value => {
        if (disposed || version !== read) return;
        setWorkBuddyDraft(current => {
          const route = current?.key === workBuddyDraftScope ? current.value.selected : null;
          const available = !route || value.groups.some(group => group.id === route.service_id
            && group.compatible && group.revision === route.revision && group.models.includes(route.model_id));
          return { key: workBuddyDraftScope, value: { ...value, selected: route, selection_available: available } };
        });
      }).catch(() => {});
    }
    refresh();
    void managedSessions.onServiceDirectoryChange(refresh)
      .then(unlisten => { if (disposed) unlisten(); else stop = unlisten; }).catch(() => {});
    window.addEventListener('focus', refresh);
    return () => { disposed = true; stop?.(); window.removeEventListener('focus', refresh); };
  }, [workBuddyDraftScope]);

  async function chooseWorkBuddyDraftService(serviceId?: string, modelId?: string) {
    const scope = workBuddyDraftScope;
    if (!scope) return false;
    try {
      const value = await managedSessions.workBuddyDraftServices(serviceId, modelId);
      if (liveWorkBuddyDraftScope.current !== scope) return false;
      setWorkBuddyDraft({ key: scope, value });
      return true;
    } catch (reason) {
      if (liveWorkBuddyDraftScope.current === scope) setIssue(managedError(reason));
      return false;
    }
  }
  const draftModelKey = provider === 'personal.codex' ? `draft:${conversationPathKey(currentPath)}`
    : `draft:${provider}:${provider === 'acp.opencode' ? opencodeInstance : ''}:${conversationPathKey(currentPath)}`;
  const workspaceKey = selectedId || `draft:${currentPath}`;
  const fileDraftKey = selectedId || `file-draft:${conversationDraftKey(currentPath, draftRequestFor(currentPath))}`;
  const selectedFileReferences = draftFiles[fileDraftKey] ?? [];
  const selectedSkillReferences = draftSkills[fileDraftKey] ?? [];
  const selectedDiffComments = draftDiffComments[fileDraftKey] ?? [];
  const selectedWebComments = draftWebComments[fileDraftKey] ?? [];
  const hasReviewComments = selectedDiffComments.length + selectedWebComments.length > 0;
  const hasDraftReferences = Boolean(selectedFileReferences.length || selectedSkillReferences.length || hasReviewComments);
  const hasSendableContext = Boolean(selectedSkillReferences.length || hasReviewComments);
  const currentFileDraft = useRef(fileDraftKey);
  currentFileDraft.current = fileDraftKey;
  const activeTextDraftKey = selectedId ? conversationDraftStorageKey(projectId, 'drafts', selectedId)
    : conversationDraftStorageKey(projectId, 'firstDrafts', conversationDraftKey(currentPath, draftRequestFor(currentPath)));
  const currentTextDraft = useRef(activeTextDraftKey);
  currentTextDraft.current = activeTextDraftKey;
  const recoverableDraft = pending.find(request => request.recovery && (selectedId
    ? request.session_id === selectedId
    : request.operation === 'create' && `file-draft:${conversationDraftKey(request.workspace_root, request.request_id)}` === fileDraftKey));
  const workspace = workspaceStates[workspaceKey] ?? emptyConversationWorkspace;
  const setWorkspace = (next: ConversationWorkspaceState) => {
    persistManagedPreviewBinding(projectId, workspaceKey, next.managedPreview);
    setWorkspaceStates(current => ({ ...current, [workspaceKey]: next }));
  };
  const pendingDelivery = selectedId
    ? pending.find(request => !request.recovery && ['send', 'steer', 'acp-command'].includes(request.operation) && (!request.session_id || request.session_id === selectedId))
    : undefined;
  const uncheckedDelivery = pendingDelivery?.request_id === transportRequest?.request_id ? undefined : pendingDelivery;
  const pendingSideChat = pending.find(request => request.operation === 'side-chat' && request.session_id === selectedId);
  const pendingFork = pending.find(request => request.operation === 'native-fork' && request.session_id === selectedId);
  const pendingLocalRevert = pending.find(request => request.operation === 'native-revert' && request.session_id === selectedId);
  const [revertTurn, setRevertTurn] = useState('');
  const [revertEdit, setRevertEdit] = useState<string>();
  const revertDialogId = useId();
  useEffect(() => {
    if (!createSettings || compact) return;
    function dismiss(event: PointerEvent) {
      if (event.target instanceof Node && !createSettingsPanel.current?.parentElement?.contains(event.target)) {
        setCreateSettings(false);
      }
    }
    document.addEventListener('pointerdown', dismiss);
    return () => document.removeEventListener('pointerdown', dismiss);
  }, [createSettings, compact]);
  const draft = selectedId ? drafts[selectedId] ?? '' : '';
  const selectedEvents = events[0]?.session_id === selectedId ? events : emptyEvents;
  const turnPrompts = useMemo(() => selectedEvents.filter(row => row.event.event_type === 'message.user'
    && (row.event.payload.content?.trim() || row.event.payload.image_count)), [selectedEvents]);
  const navigationSequence = findTarget && findTarget.session === selectedId ? findTarget.sequence : readingSequence;
  const nextPrompt = navigationSequence === undefined ? -1 : turnPrompts.findIndex(row => row.sequence >= navigationSequence);
  const earlierTurn = navigationSequence === undefined ? undefined : turnPrompts[nextPrompt < 0 ? turnPrompts.length - 1 : nextPrompt - 1];
  const laterTurn = nextPrompt < 0 ? undefined : turnPrompts[turnPrompts[nextPrompt].sequence === navigationSequence ? nextPrompt + 1 : nextPrompt];
  const projection = useMemo(() => managedConversation(selectedEvents), [selectedEvents]);
  const results = useMemo(() => conversationResults(projection.entries), [projection.entries]);
  const changes = results.filter(result => result.kind === 'change');
  const latestChange = changes[changes.length - 1];
  const reviewOpen = !sidePane && active && !historyView && !(selectedId && settingsSession === selectedId) && workspace.open;
  const onToolsOpen = sharedSidebar?.onToolsOpen;
  useEffect(() => {
    onToolsOpen?.(reviewOpen);
    return () => onToolsOpen?.(false);
  }, [onToolsOpen, reviewOpen]);
  const historyDocked = historyCanDock && showList;
  const reviewDocked = reviewOpen && !reviewExpanded && window.innerWidth > 800
    && panelWidth >= conversationMin + reviewSize.min + (historyDocked ? historySize.min : 0);
  const reviewDefault = Math.round(Math.max(330, Math.min(580, window.innerWidth * .38)));
  const maxHistoryWidth = historyDocked
    ? Math.min(historySize.max, panelWidth - conversationMin - (reviewDocked ? reviewSize.min : 0))
    : historySize.max;
  const visibleHistoryWidth = Math.min(historyWidth, maxHistoryWidth);
  const maxReviewWidth = Math.min(reviewSize.max, panelWidth - conversationMin - (historyDocked ? visibleHistoryWidth : 0));
  const visibleReviewWidth = reviewDocked ? Math.min(reviewWidth ?? reviewDefault, maxReviewWidth) : 0;
  const control = turnState && turnState.session === selectedId ? turnState.value : null;
  const turnFailure = control?.outcome === 'turn.failed' ? control.failure : null;
  const view = { ...projection, activeTurn: control?.active_turn ?? projection.activeTurn, outcome: control?.outcome ?? projection.outcome };
  const timing = useMemo(() => conversationTurnTiming(selectedEvents), [selectedEvents]);
  const activeStart = view.activeTurn ? selectedEvents.find(row => row.event.event_type === 'turn.started'
    && row.event.turn_id === view.activeTurn && row.event.runtime_provider === selected?.runtime_provider
    && (!selected?.provider_session_id || row.event.provider_session_id === selected.provider_session_id)) : undefined;
  const activeStartedAt = activeStart ? timing.starts.get(turnTimingKey(activeStart) ?? '') : undefined;
  const activity = useMemo(() => {
    const { pairs } = pairManagedActivities(projection.entries);
    return projection.entries.filter(row => row.event.event_type === 'tool.started'
      && row.event.payload.activity_id && !pairs.has(row.sequence));
  }, [projection.entries]);
  const visibleSequence = selectedEvents[selectedEvents.length - 1]?.sequence ?? 0;
  const replyTurn = view.activeTurn || (control?.outcome === 'turn.completed' && control.as_of_sequence > visibleSequence
    ? control.turn_id ?? '' : '');
  const nativeAuthRequired = view.outcome === 'turn.failed'
    && (control?.outcome_detail === 'authentication_required' || selectedEvents.some(({ event }) => event.turn_id === control?.turn_id && event.event_type === 'turn.failed' && event.payload.outcome === 'authentication_required'));
  const claudeAuthRequired = selected?.runtime_provider === 'personal.claude' && nativeAuthRequired;
  const nativeOutcomeUnknown = view.outcome === 'turn.failed' && (control?.outcome_detail === 'unknown' || selectedEvents.some(({ event }) =>
    event.turn_id === control?.turn_id && event.event_type === 'turn.failed' && event.payload.outcome === 'unknown'));
  const historyReady = Boolean(selectedId && loadedSession === selectedId);
  const [visibleWindow, setVisibleWindow] = useState(() => !document.hidden);
  useEffect(() => {
    const refreshVisibility = () => setVisibleWindow(!document.hidden);
    document.addEventListener('visibilitychange', refreshVisibility);
    return () => document.removeEventListener('visibilitychange', refreshVisibility);
  }, []);
  const [readThrough, setReadThrough] = useState(() => readConversationReadThrough());
  const workBySession = useMemo(() => new Map(
    (conversationStates?.states ?? []).map(row => [row.session.session_id, row]),
  ), [conversationStates]);
  useEffect(() => {
    if (!active || document.hidden) return;
    const next = { ...readConversationReadThrough(), ...readThrough };
    let changed = false;
    for (const row of workBySession.values()) {
      const id = row.session.session_id;
      if (next[id] !== undefined) continue;
      next[id] = row.turn_state.as_of_sequence;
      changed = true;
    }
    if (selectedId && historyReady && !historyView && !browsingHistory && control
      && (next[selectedId] ?? -1) < visibleSequence) {
      delete next[selectedId];
      next[selectedId] = visibleSequence;
      changed = true;
    }
    if (changed) {
      writeConversationReadThrough(next);
      setReadThrough(next);
    }
  }, [active, visibleWindow, browsingHistory, control, historyReady, historyView, readThrough, selectedId, visibleSequence, workBySession]);
  useLayoutEffect(() => {
    const input = draftInput.current;
    if (!input || CSS.supports('field-sizing', 'content')) return;
    input.style.height = 'auto';
    input.style.height = input.scrollHeight + 'px';
  }, [draft, firstDraft, selectedId, compact, showList]);
  useEffect(() => {
    if (historyReady && !busy && (focusComposerAfterCreate.current || focusComposerAfterSteer.current)) {
      if (openAttachmentsAfterCreate.current && status?.session.session_id !== selectedId) return;
      focusComposerAfterCreate.current = false;
      focusComposerAfterSteer.current = false;
      const attachment = openAttachmentsAfterCreate.current
        ? draftInput.current?.form?.querySelector<HTMLDetailsElement>('.workspace-conversation-attachments')
        : null;
      openAttachmentsAfterCreate.current = false;
      if (attachment) {
        attachment.open = true;
        attachment.querySelector('summary')?.focus();
      } else draftInput.current?.focus();
    }
  }, [historyReady, busy, status?.session.session_id, selectedId]);
  const summary = selectedId ? directory.catalog?.summaries[selectedId] ?? catalog?.summaries[selectedId]
    ?? (openedSelection?.session.session_id === selectedId ? openedSelection.summary : undefined) : undefined;
  const selectedDeleted = status?.session.session_id === selectedId && status?.deleted != null
    ? status.deleted : Boolean(summary?.deleted ?? deleted);
  const projectThreads = useMemo(() => {
    const groups = new Map<string, ManagedSession[]>();
    for (const session of catalog?.sessions ?? []) {
      const groupId = session.project_id || projectId;
      const list = groups.get(groupId);
      if (list) list.push(session);
      else groups.set(groupId, [session]);
    }
    return groups;
  }, [catalog, projectId]);
  const inputStatus = status?.session.session_id === selectedId ? status?.pending_input : null;
  const scopedStatus = status?.session.session_id === selectedId ? status : null;
  const settledSubmissions = useMemo(() => submittedMessages.filter(message => message.session === selectedId && (
    hasSubmittedMessageEvent(message, selectedEvents)
    || scopedStatus?.inbox?.items.some(item => item.request_id === message.request
      && ['completed', 'failed', 'canceled', 'delivery_unknown'].includes(item.state))
  )), [submittedMessages, selectedId, selectedEvents, scopedStatus?.inbox?.items]);
  const visibleLocalMessages = submittedMessages.filter(message => message.session === selectedId && !settledSubmissions.includes(message));
  const visibleLocalMessage = visibleLocalMessages.length > 0;
  const creatingForSend = busy === '发送消息' && transportRequest?.operation === 'create';
  // A create still belongs to its draft while the reader visits another conversation.
  const sendingFirst = !selectedId && creatingForSend
    && fileDraftKey === 'file-draft:' + conversationDraftKey(transportRequest.workspace_root, transportRequest.request_id);
  useLayoutEffect(() => {
    const anchor = newTurnAnchor.current;
    if (!anchor || anchor.session !== selectedId) return;
    const known = submittedMessages.find(message => message.session === anchor.session && message.request === anchor.request);
    if (known) newTurnAnchor.current = known;
  }, [selectedId, submittedMessages]);
  useEffect(() => {
    if (settledSubmissions.length) setSubmittedMessages(current => current.filter(message => !settledSubmissions.includes(message)));
  }, [settledSubmissions]);
  const pendingRevertId = pendingLocalRevert?.request_id ?? scopedStatus?.pending_revert;
  const sideChat = scopedStatus?.side_chat;
  const sourceConversation = sideChat?.source_session_id ?? sideChat?.source_branch_id;
  const completedTurns = useMemo(() => new Set(
    selectedEvents.flatMap(({ event }) => event.event_type === 'turn.completed' && event.turn_id ? [event.turn_id] : []),
  ), [selectedEvents]);
  const [attentionVisit, setAttentionVisit] = useState<ConversationSelection | undefined>(initialSelection?.fromAttention ? initialSelection : undefined);
  const visit = attentionVisit?.session.session_id === selectedId ? attentionVisit : undefined;
  const actionTarget = visit?.action ?? (selectedId === initialSessionId ? initialActionTarget : undefined);
  const lastReply = useMemo(() => [...view.messages].reverse().find(row => row.event.event_type === 'message.assistant'
    && row.event.payload.content && row.event.turn_id && completedTurns.has(row.event.turn_id)
    && (!control?.turn_id || row.event.turn_id === control.turn_id)), [view.messages, completedTurns, control?.turn_id]);
  const delivery = useMemo(() => overviewResults(lastReply ? results.filter(result => result.row.event.turn_id === lastReply.event.turn_id
    && result.row.event.provider_session_id === lastReply.event.provider_session_id
    && result.row.event.runtime_provider === lastReply.event.runtime_provider) : []), [lastReply, results]);
  const verification = useMemo(() => {
    const key = lastReply && turnTimingKey(lastReply);
    if (!key) return { failed: false, label: '验证待核对' };
    const commands = selectedEvents.flatMap(row => {
      if (turnTimingKey(row) !== key || row.event.event_type !== 'tool.completed') return [];
      const review = completedToolReview(row.event.payload);
      return review?.kind === 'command_result' ? [review] : [];
    });
    const failed = commands.filter(command => command.exit_code != null && command.exit_code !== 0).length;
    if (failed) return { failed: true, label: `${failed} 条命令失败 · 待核对` };
    const ok = commands.filter(command => command.exit_code === 0).length;
    if (!commands.length) return { failed: false, label: '未见验证记录' };
    return { failed: false, label: `命令成功 ${ok}/${commands.length} · 验证待核对` };
  }, [lastReply, selectedEvents]);
  const actionLocation = locateConversationRequest(scopedStatus?.questions, scopedStatus ? scopedStatus.turn_state?.active_turn ?? view.activeTurn : undefined, actionTarget);
  const activeQuestion = actionLocation.question?.turn_id === view.activeTurn ? actionLocation.question : undefined;
  const actionLocated = useRef('');
  const actionPendingNotice = useRef('');
  const actionEdited = useRef(false);
  useEffect(() => {
    actionEdited.current = false;
    if (!actionTarget) return;
    const root = panel.current;
    const edited = () => { actionEdited.current = true; };
    root?.addEventListener('input', edited);
    return () => root?.removeEventListener('input', edited);
  }, [actionTarget?.requestId, actionTarget?.turnId]);
  useEffect(() => {
    if (!actionTarget || !scopedStatus) return;
    const key = JSON.stringify([actionTarget.requestId, actionTarget.turnId]);
    if (actionLocated.current === key) return;
    const pendingText = '暂时无法确认该行动，仍可查看来源会话。';
    if (actionLocation.state === 'unknown') {
      if (actionPendingNotice.current !== key) { actionPendingNotice.current = key; setNotice(pendingText); }
      return;
    }
    if (actionLocation.state === 'expired') {
      actionLocated.current = key; setNotice('这项行动已处理或不再有效，已打开当前会话。'); return;
    }
    if (actionLocation.state !== 'available' || activeQuestion?.id !== actionTarget.requestId) return;
    actionLocated.current = key;
    setNotice(current => current === pendingText ? '' : current);
    if (!actionEdited.current) requestAnimationFrame(() => {
      const request = panel.current?.querySelector<HTMLElement>(`[data-native-request-id="${CSS.escape(actionTarget.requestId)}"]`);
      request?.focus({ preventScroll: true }); request?.scrollIntoView({ block: 'nearest' });
    });
  }, [actionTarget, scopedStatus, actionLocation.state, activeQuestion?.id]);
  const inputLabels = [
    inputStatus?.includes('approval') ? '审批' : '',
    inputStatus?.includes('question') ? '回答' : '',
    inputStatus?.includes('other') ? '其他操作' : '',
  ].filter(Boolean);
  const waitingForInput = Boolean(activeQuestion) || inputLabels.length > 0;
  const retryCandidate = selectedId && !selectedDeleted && historyReady && !view.activeTurn && !nativeOutcomeUnknown && !waitingForInput && !pendingDelivery
    ? failedManagedSubmission(selectedId, selectedEvents, control, uiState.current?.lastSubmission?.[selectedId]) : null;
  const retryContext = useRef({ selectedId, candidate: retryCandidate });
  retryContext.current = { selectedId, candidate: retryCandidate };

  useEffect(() => {
    const timer = window.setTimeout(() => setQuery(search.trim()), 250);
    return () => window.clearTimeout(timer);
  }, [search]);
  useEffect(() => {
    setRetryChoice('');
    setMessageDraft(null);
    setAttachmentIssue('');
    setRevertTurn('');
    setRevertEdit(undefined);
    setHandoffSource(value => value === selectedId ? value : '');
    setArtifactPicker(value => value?.source.session_id === selectedId ? value : null);
  }, [selectedId]);

  useEffect(() => { alive.current = true; return () => { alive.current = false; }; }, []);
  useEffect(() => {
    if (!selectedId || !readImageDraft || selectedDeleted || !active) return;
    let canceled = false;
    const started = imageDraftVersion.current;
    setImageDraftRead({ session: selectedId, state: 'loading' });
    void managedSessions.listDraftImages(selectedId).then(result => {
      if (canceled) return;
      if (imageDraftVersion.current !== started) {
        setImageDraftRetry(value => value + 1);
        return;
      }
      storeImageGrants(selectedId, result.images);
      setImageDraftRead({ session: selectedId, state: 'ready' });
    }).catch(() => {
      if (!canceled) setImageDraftRead({ session: selectedId, state: 'error' });
    });
    return () => { canceled = true; };
  }, [selectedId, selectedDeleted, readImageDraft, active, imageDraftRetry]);
  useEffect(() => {
    const refresh = () => setReload(value => value + 1);
    window.addEventListener('conversation:archived', refresh);
    return () => window.removeEventListener('conversation:archived', refresh);
  }, []);
  useEffect(() => {
    if (path !== currentPath) setPath(currentPath);
  }, [path, currentPath]);
  useEffect(() => {
    if (active) return;
    setCreateSettings(false);
    setSettingsSession('');
    setRowMenu(null);
    setHeaderPanel(undefined);
    setRowDialog(null);
    setHandoffSource('');
    setArtifactPicker(null);
    setProjectSearch(false);
  }, [active]);
  useEffect(() => {
    const onStorage = (event: StorageEvent) => {
      if (event.key === null || event.key === pendingKey(projectId)) setPending(readPending(projectId));
      const target = event.key && conversationDraftStorageTarget(projectId, event.key);
      if (target && !draftWrites.current.has(event.key!)) applyDraftText(target.scope, target.id, event.newValue ?? '');
    };
    window.addEventListener('storage', onStorage);
    return () => window.removeEventListener('storage', onStorage);
  }, [projectId]);
  useEffect(() => {
    function sync(event: Event) {
      const { project, state } = (event as CustomEvent<{ project: string; state?: ManagedConversationUiState }>).detail;
      if (project !== projectId) return;
      if (!state) { setPending(readPending(projectId)); return; }
      if (state === uiState.current) return;
      uiState.current = { ...state, drafts: uiState.current.drafts, firstDrafts: uiState.current.firstDrafts };
      setDraftFiles(state.draftFiles ?? {});
      setDraftSkills(state.draftSkills ?? {});
      setDraftDiffComments(state.draftDiffComments ?? {});
      setDraftWebComments(state.draftWebComments ?? {});
      setModelSelections(state.modelSelections ?? {});
    }
    window.addEventListener('himind-conversation-local-change', sync);
    return () => window.removeEventListener('himind-conversation-local-change', sync);
  }, [projectId]);
  useEffect(() => {
    function syncDraft(event: Event) {
      const { key, content } = (event as CustomEvent<{ key: string; content: string }>).detail;
      const target = conversationDraftStorageTarget(projectId, key);
      if (target) applyDraftText(target.scope, target.id, content);
    }
    function onVisibility() { if (document.hidden) flushDrafts(); }
    window.addEventListener('himind-conversation-draft-change', syncDraft);
    window.addEventListener('pagehide', flushDrafts);
    document.addEventListener('visibilitychange', onVisibility);
    return () => {
      window.removeEventListener('himind-conversation-draft-change', syncDraft);
      window.removeEventListener('pagehide', flushDrafts);
      document.removeEventListener('visibilitychange', onVisibility);
      flushDrafts();
    };
  }, [projectId]);
  useEffect(() => () => { flushDrafts(); }, [selectedId, fileDraftKey]);
  useEffect(() => {
    const refreshCopy = () => setDraftCopy(readConversationDraftCopy(activeTextDraftKey));
    const onStorage = (event: StorageEvent) => {
      if (event.key === null || event.key?.startsWith(`${activeTextDraftKey}:copy:`)) refreshCopy();
    };
    refreshCopy();
    window.addEventListener('storage', onStorage);
    return () => window.removeEventListener('storage', onStorage);
  }, [activeTextDraftKey]);

  function publishLocalChange(state?: ManagedConversationUiState) {
    window.dispatchEvent(new CustomEvent('himind-conversation-local-change', { detail: { project: projectId, state } }));
  }
  function savePending(value: Pending[]) {
    // Persist before transport. A storage failure prevents a submission whose ID
    // could otherwise be lost when the webview reloads.
    const [first, ...additional] = value;
    // Keep the original single-receipt shape when there is only one request.
    if (first) localStorage.setItem(pendingKey(projectId), JSON.stringify(additional.length ? { ...first, additional } : first));
    else localStorage.removeItem(pendingKey(projectId));
    if (alive.current) setPending(value);
    publishLocalChange();
  }
  function stagePending(request: Pending, replaceRecovery?: string): boolean {
    const current = readPending(projectId);
    if (current.some(held => blocks(held, request))) {
      if (alive.current) setPending(current);
      return false;
    }
    savePending([...current.filter(held => !held.recovery || held.request_id !== replaceRecovery), request]);
    return true;
  }

  function markReadback(session: string, field: 'statusFailed' | 'eventsFailed', failed: boolean) {
    setReadbackHealth(current => {
      const scoped = current?.session === session ? current : { session, statusFailed: false, eventsFailed: false };
      return scoped[field] === failed && current === scoped ? current : { ...scoped, [field]: failed };
    });
  }
  function clearPending(request: Pending): boolean {
    const current = readPending(projectId);
    if (!current.some(item => item.request_id === request.request_id)) return false;
    savePending(current.filter(item => item.request_id !== request.request_id));
    return true;
  }

  function restoreRejectedText(request: Pending) {
    if (!request.session_id || !request.content || (!request.consumedDraft && !request.snapshot)
      || request.had_references || request.had_attachments || request.snapshot?.files.length
      || request.snapshot?.skills.length || request.snapshot?.comments.length || request.snapshot?.pages.length
      || request.snapshot?.grantId || request.snapshot?.imageGrantIds?.length || uiState.current.drafts[request.session_id]) return;
    saveDraft(request.session_id, request.content);
    if (flushDrafts()) clearPending(request);
  }

  function keepForRecovery(request: Pending, restoreEmptyDraft = true) {
    const current = readPending(projectId);
    if (!current.some(item => item.request_id === request.request_id && !item.recovery)) return;
    if (!request.consumedDraft && !request.snapshot) { clearPending(request); return; }
    const recovery = { ...request, recovery: true };
    savePending(current.map(item => item.request_id === request.request_id ? recovery : item));
    if (restoreEmptyDraft) restoreRejectedText(recovery);
  }

  function updateUiState(update: (state: ManagedConversationUiState) => ManagedConversationUiState) {
    const next = update(uiState.current || readManagedConversationUiState(projectId));
    uiState.current = next;
    try {
      writeManagedConversationUiState(projectId, next, localStorage, false);
      publishLocalChange(next);
      if (alive.current) setStateWarning('');
      return true;
    } catch {
      if (alive.current) setStateWarning('会话草稿或阅读位置未能保存到本机。');
      return false;
    }
  }

  function flushReading() {
    if (readingFrame.current !== null) {
      cancelAnimationFrame(readingFrame.current);
      readingFrame.current = null;
      recordReadingPosition(false, true);
    }
    const reading = pendingReading.current;
    if (!reading) return;
    pendingReading.current = null;
    const { sessionId, ...position } = reading;
    const windows = readingWindows.current;
    const saved = windows.get(sessionId);
    windows.delete(sessionId);
    if (!position.follow && position.revision !== undefined && selectedEvents[0]?.session_id === sessionId
      && selectedEvents.some(row => row.sequence === position.anchor)
      && (saved?.events === selectedEvents || JSON.stringify(selectedEvents).length <= 384 * 1024)) {
      windows.set(sessionId, { revision: position.revision, events: selectedEvents });
      if (windows.size > 4) windows.delete(windows.keys().next().value!);
    }
    updateUiState(state => ({
      ...state,
      reading: { ...state.reading, [sessionId]: position },
    }));
  }
  function applyDraftText(scope: ConversationDraftScope, id: string, content: string) {
    const state = uiState.current;
    const current = state[scope] ?? {};
    const retainEmpty = scope === 'firstDrafts' && id.startsWith('work-item:wi-');
    if (current[id] === (content || retainEmpty ? content : undefined)) return;
    const { [id]: _previous, ...next } = current;
    if (content || retainEmpty) Object.defineProperty(next, id, { value: content, enumerable: true, configurable: true });
    uiState.current = { ...state, [scope]: next };
    if (alive.current) (scope === 'drafts' ? setDrafts : setFirstDrafts)(next);
  }
  function flushDrafts() {
    window.clearTimeout(draftTimer.current);
    draftTimer.current = undefined;
    if (!draftWrites.current.size) return true;
    let conflict = false;
    for (const [key, draft] of draftWrites.current) {
      try {
        const stored = localStorage.getItem(key);
        if (stored !== null && stored !== draft.base && stored !== draft.content) {
          if (draft.content) {
            const copy = keepConversationDraftCopy(key, draft.content);
            if (alive.current && key === currentTextDraft.current) setDraftCopy(copy);
          }
          draftWrites.current.delete(key);
          applyDraftText(draft.scope, draft.id, stored);
          conflict = true;
          continue;
        }
        writeConversationDraft(projectId, draft.scope, draft.id, draft.content);
        draftWrites.current.delete(key);
      } catch { /* Keep the value in memory and allow the next flush to retry. */ }
    }
    const saved = draftWrites.current.size === 0;
    if (alive.current) setStateWarning(saved ? '' : '草稿未能保存到本机。请保留窗口并检查存储空间。');
    return saved && !conflict;
  }
  function saveDraftText(scope: ConversationDraftScope, id: string, value: string) {
    const content = value.slice(0, 32_000);
    const previous = uiState.current[scope]?.[id] ?? '';
    if (previous === content) return;
    const key = conversationDraftStorageKey(projectId, scope, id);
    const base = draftWrites.current.get(key)?.base ?? previous;
    applyDraftText(scope, id, content);
    draftWrites.current.set(key, { scope, id, content, base });
    // Coalesce edits without postponing persistence while typing continues.
    draftTimer.current ??= window.setTimeout(flushDrafts, draftCheckpointMs);
    window.dispatchEvent(new CustomEvent('himind-conversation-draft-change', { detail: { key, content } }));
  }
  function saveDraft(sessionId: string, value: string) {
    saveDraftText('drafts', sessionId, value);
  }
  function saveFirstDraft(workspace: string, value: string, requestId = draftRequestFor(workspace)) {
    const key = conversationDraftKey(workspace, requestId);
    if (!key) return;
    saveDraftText('firstDrafts', key, value);
  }

  function consumeComposerText(request: Pending, scope: ConversationDraftScope, id: string) {
    if (!request.consumedDraft) return;
    saveDraftText(scope, id, '');
    if (!flushDrafts()) {
      keepForRecovery(request);
      throw new Error('无法保存草稿，请检查本机存储后再发送。');
    }
  }

  function captureSubmission(key: string, content: string, grantId?: string, imageGrantIds?: readonly string[]): ComposerSubmission {
    const state = uiState.current;
    return {
      text: content,
      files: state?.draftFiles?.[key] ?? [],
      skills: state?.draftSkills?.[key] ?? [],
      comments: state?.draftDiffComments?.[key] ?? [],
      pages: state?.draftWebComments?.[key] ?? [],
      grantId, imageGrantIds,
    };
  }

  function clearSubmissionReferences(key: string, snapshot: ComposerSubmission) {
    if (snapshot.files.length) saveDraftFiles(key, []);
    if (snapshot.skills.length) saveDraftSkills(key, []);
    if (snapshot.comments.length) saveDiffComments(key, []);
    if (snapshot.pages.length) saveWebComments(key, []);
  }

  function restoreSubmission(request: Pending, keepWaiting = false) {
    const pending = readPending(projectId);
    const saved = pending.find(item => item.request_id === request.request_id && item.session_id === request.session_id);
    if (!saved || (keepWaiting ? saved.recovery || saved.stoppedWaiting : !saved.recovery)) return;
    const scope = request.session_id ? 'drafts' : 'firstDrafts';
    const id = request.session_id ?? conversationDraftKey(request.workspace_root, request.request_id);
    const current = uiState.current?.[scope]?.[id] ?? '';
    const text = request.snapshot ? formatReviewMessage(request.snapshot.text, request.snapshot.comments, request.snapshot.pages) : request.content ?? '';
    const next = retryDraft(current, text, true);
    if (next.state !== 'ready') { setNotice('草稿空间不足，请先处理当前草稿。'); return; }
    saveDraftText(scope, id, text ? next.content : current);
    const key = request.session_id ?? `file-draft:${id}`;
    if (request.snapshot && !current && !uiState.current.draftFiles?.[key]?.length && !uiState.current.draftSkills?.[key]?.length) {
      if (request.snapshot.files.length) saveDraftFiles(key, request.snapshot.files);
      if (request.snapshot.skills.length) {
        saveDraftSkills(key, request.snapshot.skills);
      }
    }
    if (!flushDrafts()) return;
    if (keepWaiting) {
      savePending(pending.map(item => item.request_id === request.request_id ? { ...item, stoppedWaiting: true } : item));
    } else {
      clearPending(request);
    }
    if (request.had_attachments || request.had_references || request.snapshot?.files.length || request.snapshot?.skills.length) {
      setNotice('已放入草稿。发送前请检查引用和附件。');
    }
    draftInput.current?.focus();
  }

  function mergeDraftCopy(copy: ConversationDraftCopy) {
    const target = conversationDraftStorageTarget(projectId, currentTextDraft.current);
    if (!target || !copy.key.startsWith(`${currentTextDraft.current}:copy:`)) return;
    const current = uiState.current[target.scope]?.[target.id] ?? '';
    const merged = retryDraft(current, copy.content, true);
    if (merged.state !== 'ready') { setNotice('草稿空间不足，请先处理当前草稿。'); return; }
    saveDraftText(target.scope, target.id, merged.content);
    if (!flushDrafts()) return;
    try { localStorage.removeItem(copy.key); }
    catch { setStateWarning('已保存合并草稿。另一份草稿暂时无法移除。'); }
    setDraftCopy(readConversationDraftCopy(currentTextDraft.current));
  }

  function saveDraftFiles(key: string, files: ManagedFileReference[]) {
    const next = { ...uiState.current?.draftFiles };
    if (files.length) next[key] = files;
    else delete next[key];
    updateUiState(state => ({ ...state, draftFiles: next }));
    if (alive.current) setDraftFiles(next);
  }

  function saveDraftSkills(key: string, skills: ManagedSkillReference[]) {
    const next = { ...uiState.current?.draftSkills };
    if (skills.length) next[key] = skills;
    else delete next[key];
    updateUiState(state => ({ ...state, draftSkills: next }));
    if (alive.current) setDraftSkills(next);
  }
  function saveDiffComments(key: string, items: DiffComment[]) {
    const next = { ...uiState.current?.draftDiffComments };
    if (items.length) next[key] = items;
    else delete next[key];
    updateUiState(state => ({ ...state, draftDiffComments: next }));
    if (alive.current) setDraftDiffComments(next);
  }

  function saveWebComments(key: string, items: WebComment[]) {
    const next = { ...uiState.current?.draftWebComments };
    if (items.length) next[key] = items;
    else delete next[key];
    updateUiState(state => ({ ...state, draftWebComments: next }));
    if (alive.current) setDraftWebComments(next);
  }

  function addWebComment(comment: Omit<WebComment, 'id'>) {
    if (busy || pendingDelivery || selectedDeleted || historyView) return false;
    const previous = uiState.current?.draftWebComments?.[fileDraftKey] ?? [];
    const count = previous.length + (uiState.current?.draftDiffComments?.[fileDraftKey]?.length ?? 0);
    if (count >= maxDiffComments) {
      setNotice('一条消息最多可添加 8 条批注。');
      return false;
    }
    const parsed = parseWebComments([{ ...comment, id: crypto.randomUUID() }]);
    if (!parsed) return false;
    saveWebComments(fileDraftKey, [...previous, ...parsed]);
    return true;
  }

  function addDiffComment(anchor: DiffCommentAnchor, comment: string) {
    if (busy || pendingDelivery || selectedDeleted || historyView) return false;
    const previous = uiState.current?.draftDiffComments?.[fileDraftKey] ?? [];
    if (previous.length + (uiState.current?.draftWebComments?.[fileDraftKey]?.length ?? 0) >= maxDiffComments) {
      setNotice('一条消息最多可添加 8 条批注。');
      return false;
    }
    const parsed = parseDiffComments([{ ...anchor, comment, id: crypto.randomUUID() }]);
    if (!parsed) return false;
    saveDiffComments(fileDraftKey, [...previous, ...parsed]);
    return true;
  }

  async function addDraftSkill(scope: SkillCatalogScope, skill: ManagedSkill, stillCurrent: () => boolean) {
    const key = fileDraftKey;
    try {
      const reference = await managedSessions.referenceSkill(scope, skill.id);
      if (!alive.current || currentFileDraft.current !== key || !stillCurrent()) return false;
      const skills = uiState.current?.draftSkills?.[key] ?? [];
      const next = skills.filter(item => item.id !== reference.id);
      if (next.length >= 8) {
        setNotice('每条消息最多引用 8 个技能。');
        return false;
      }
      saveDraftSkills(key, [...next, reference]);
      return true;
    } catch {
      if (alive.current && currentFileDraft.current === key && stillCurrent()) setNotice('技能已变化或不可用。请刷新技能列表后重选。');
      return false;
    }
  }

  async function addDraftFile(workspace: string, path: string, stillCurrent: () => boolean) {
    const key = fileDraftKey;
    try {
      const reference = await managedSessions.referenceFile(workspace, path);
      if (!alive.current || currentFileDraft.current !== key || !stillCurrent()) return false;
      const files = uiState.current?.draftFiles?.[key] ?? [];
      const next = files.filter(file => file.path !== reference.path);
      if (next.length >= 8) {
        setNotice('每条消息最多引用 8 个文件。');
        return false;
      }
      saveDraftFiles(key, [...next, reference]);
      return true;
    } catch {
      if (alive.current && currentFileDraft.current === key && stillCurrent()) setNotice('无法引用此文件。请检查文件位置后重选。');
      return false;
    }
  }
  function rememberModel(key: string, modelId: string) {
    const next = { ...uiState.current?.modelSelections };
    delete next[key];
    if (modelId) next[key] = modelId;
    updateUiState(state => ({ ...state, modelSelections: next }));
    setModelSelections(next);
  }
  function sessionModel(session: ManagedSession, target: ManagedProvider) {
    const choices = uiState.current?.modelSelections ?? modelSelections;
    const scoped = choices[session.session_id + ':' + target];
    return scoped !== undefined ? scoped || undefined : target === session.runtime_provider
      && !executorOptions?.segments?.length ? choices[session.session_id] : undefined;
  }
  function rememberSessionModel(session: string, target: ManagedProvider, modelId: string) {
    const next = { ...uiState.current?.modelSelections, [session + ':' + target]: modelId };
    updateUiState(state => ({ ...state, modelSelections: next }));
    setModelSelections(next);
  }
  function reasoningChoice(model: string | undefined, sessionId?: string) {
    if (!model || !projectId) return;
    const projectKey = `project:${model}`;
    const key = sessionId ? `session:${sessionId}:${model}` : projectKey;
    return {
      value: reasoning.value[key] ?? '',
      inherit: sessionId ? reasoning.value[projectKey] : undefined,
      projectDefault: !sessionId,
      onChange: (value: string) => reasoning.update(current => {
        const next = { ...current };
        delete next[key];
        if (isReasoningEffort(value)) next[key] = value;
        return next;
      }),
    };
  }
  useEffect(() => {
    if (!active || !hasProjectScope) return;
    let cancelled = false;
    catalogVersion.current += 1;
    setLoading(true);
    setCatalogIssue(false);
    void managedSessions.list({ project_id: projectId, include_children: includeChildren, limit: 100, query: scopedQuery, ...(scopedDeleted ? { deleted: true } : { archived: scopedArchived }) }).then(async result => {
      if (cancelled) return;
      const catalog = { ...result, sessions: result.sessions.filter(item => item.runtime_provider !== 'himind.builtin') };
      const remembered = uiState.current?.selectedSessionId;
      setCatalog(previous => remembered && previous?.summaries[remembered] && !catalog.summaries[remembered]
        ? { ...catalog, summaries: { ...catalog.summaries, [remembered]: previous.summaries[remembered] } }
        : catalog);
      if (targetSelectionHandled.current || scopedQuery || scopedArchived || scopedDeleted) return;
      const explicitPath = initialPath;
      const matchesTarget = (session: ManagedSession) => !explicitPath || conversationPathKey(session.workspace_ref) === conversationPathKey(explicitPath);
      const firstDraftKey = conversationDraftKey(initialPath || paths[0]?.path, workItemDraft);
      if (!initialSessionId && (readPending(projectId).some(item => item.operation === 'create')
        || uiState.current?.firstDrafts?.[firstDraftKey]
        || uiState.current?.draftFiles?.[`file-draft:${firstDraftKey}`]?.length
        || uiState.current?.draftDiffComments?.[`file-draft:${firstDraftKey}`]?.length
        || uiState.current?.draftWebComments?.[`file-draft:${firstDraftKey}`]?.length
        || uiState.current?.draftSkills?.[`file-draft:${firstDraftKey}`]?.length)) {
        targetSelectionHandled.current = true;
        return;
      }
      const targetId = initialSessionId || remembered;
      let matched = catalog.sessions.find(item => item.session_id === targetId && (initialSessionId || matchesTarget(item)));
      if (!matched && targetId && !catalog.summaries[targetId]) {
        const stored = await managedSessions.get(targetId).catch(() => null);
        if (cancelled || targetSelectionHandled.current) return;
        if (stored?.session.session_id === targetId && !stored.deleted && stored.session.project_id === projectId
          && stored.session.runtime_provider !== 'himind.builtin' && (initialSessionId || matchesTarget(stored.session))) matched = stored.session;
      }
      if (cancelled) return;
      targetSelectionHandled.current = true;
      if (initialSessionId) {
        if (matched) selectSession(matched);
        else setNotice('未找到这条对话。请在对话历史中查找。');
        return;
      }
      const next = matched || catalog.sessions.filter(matchesTarget).reduce<ManagedSession | null>((latest, item) => {
        if (!latest) return item;
        return (Number(catalog.summaries[item.session_id]?.updated_at) || 0) > (Number(catalog.summaries[latest.session_id]?.updated_at) || 0) ? item : latest;
      }, null);
      setSelected(next);
      updateUiState(state => ({ ...state, selectedSessionId: next?.session_id ?? null }));
    }).catch(reason => { if (!cancelled) { setIssue(managedError(reason)); setCatalogIssue(true); } }).finally(() => { if (!cancelled) setLoading(false); });
    return () => { cancelled = true; };
  }, [active, hasProjectScope, projectId, includeChildren, initialPath, initialSessionId, reload, scopedQuery, scopedArchived, scopedDeleted]);

  useEffect(() => {
    if (initialSelection) updateUiState(state => ({ ...state, selectedSessionId: initialSelection.session.session_id }));
    else if (initialDraft) updateUiState(state => ({ ...state, selectedSessionId: null }));
  }, []);

  useEffect(() => {
    const waiting = awaitingStart;
    if (waiting && waiting.session === selectedId && ((waiting.turn && control?.turn_id === waiting.turn) || selectedEvents.some(record =>
      (waiting.request && record.event.payload.request_id === waiting.request)
      || (waiting.turn && record.event.turn_id === waiting.turn)
      || (!waiting.request && !waiting.turn && record.sequence > waiting.after && record.event.event_type === 'turn.started')
    ))) setAwaitingStart(null);
  }, [events, awaitingStart, selectedId, control]);

  function observeTurn(session: string, value?: ManagedTurnState) {
    if (!value) return;
    setTurnState(current => current?.session === session && current.value.as_of_sequence > value.as_of_sequence ? current : { session, value });
  }

  useEffect(() => {
    if (!selectedId) return;
    let cancelled = false;
    let timer: ReturnType<typeof setTimeout>;
    let cursor: string | undefined;
    let readCount = 0;
    let statusReading = false;
    let activeTurn = '';
    let initialized = false;
    let historyRevision = 0;
    let observedHistoryRevision = 0;
    let restorationAttempted = false;
    let subscribed = false;
    let readingNow = false;
    let eventFailures = 0;
    let statusFailures = 0;
    let dirty = false;
    let waitingForPreviewTurn = false;
    let unlisten: (() => void) | undefined;
    let stopPreview: (() => void) | undefined;
    let previewTimer: ReturnType<typeof setTimeout> | undefined;
    let previewReading = false;
    let previewDirty = false;
    let previewRevision = 0;
    let livePreview: LivePreviewState | null = null;
    const cache = recentWindows.current;
    const reading = uiState.current?.reading[selectedId];
    const anchor = reading?.follow === false ? reading.anchor : undefined;
    const cached = reading?.follow === false ? undefined : cache.get(selectedId);
    const prefetched = intentPrefetch.take(selectedId, anchor);
    const requireFreshTail = historyInvalidated.current === selectedId;
    historyInvalidated.current = undefined;
    let retained = cached?.events ?? [];
    historyVersion.current += 1;
    historyMode.current = { session: selectedId, past: false };
    if (newTurnAnchor.current?.session !== selectedId) newTurnAnchor.current = undefined;
    setAnchoredAboveLatest(false);
    setReadingSequence(undefined);
    displayedRevision.current = undefined;
    readingRestore.current = null;
    setEvents([]); previewStore.publish(null); setStatus(null); setTurnState(null); setBrowsingHistory(false); setHistoryBusy(false); setLoadedSession(''); hydratedSession.current = ''; follow.current = true;
    if (cached) {
      cursor = cached.cursor;
      historyRevision = cached.historyRevision;
      displayedRevision.current = { session: selectedId, revision: historyRevision };
      activeTurn = cached.turn.active_turn;
      initialized = true;
      setEvents(retained);
      observeTurn(selectedId, cached.turn);
      setLoadedSession(selectedId);
    }
    function remember(turn: ManagedTurnState) {
      if (!cursor) return;
      let budget = 384 * 1024;
      let first = retained.length;
      while (first > Math.max(0, retained.length - 60)) {
        const cost = JSON.stringify(retained[first - 1]).length;
        if (cost > budget) break;
        budget -= cost;
        first -= 1;
      }
      // Retain a recent suffix. The anchored reader can fetch any older page.
      cache.delete(selectedId!);
      if (first !== retained.length) {
        cache.set(selectedId!, { events: retained.slice(first), cursor, historyRevision, turn });
        if (cache.size > 4) cache.delete(cache.keys().next().value!);
      }
    }
    function schedule(delay: number) {
      clearTimeout(timer);
      if (!cancelled) timer = setTimeout(() => void poll(), delay);
    }
    function wake() {
      if (dirty) return;
      dirty = true;
      if (!readingNow && !eventFailures) schedule(activeTurn ? 60 : 16);
    }
    function wakeAfterConnection() {
      if (cancelled || document.hidden || !activeRef.current) return;
      eventFailures = 0;
      statusFailures = 0;
      readCount = 0;
      dirty = true;
      if (!readingNow) schedule(0);
    }
    function wakePreview() {
      if (cancelled || !activeRef.current || document.hidden || historyMode.current.past) return;
      previewDirty = true;
      // The preview can arrive before the persisted turn. Give the cursor
      // read priority even if another read is about to finish.
      if (!activeTurn && !waitingForPreviewTurn && !eventFailures) {
        waitingForPreviewTurn = true;
        if (!readingNow) schedule(0);
      }
      if (!previewReading && previewTimer === undefined) {
        const continuing = activeTurn && livePreview?.value.turn_id === activeTurn;
        previewTimer = setTimeout(readPreview, continuing ? 30 : 0);
      }
    }
    async function readPreview() {
      previewTimer = undefined;
      if (cancelled || !previewDirty || historyMode.current.past) return;
      previewDirty = false;
      previewReading = true;
      previewRevision += 1;
      try {
        const current = await managedSessions.livePreview(selectedId!, livePreview ?? undefined);
        if (!cancelled && !historyMode.current.past) {
          if (current?.delta === '' && livePreview?.id === current.id && livePreview.size === current.size) return;
          livePreview = applyLivePreview(livePreview, current);
          previewStore.publish(livePreview ? { session: selectedId!, current: livePreview.value } : null);
        }
      } catch { /* Periodic persisted-window catch-up also refreshes preview. */ }
      finally {
        previewReading = false;
        if (previewDirty) wakePreview();
      }
    }
    conversationWake.current = wake;
    async function pollStatus() {
      if (statusReading) return;
      statusReading = true;
      readCount = Date.now();
      const executorRevisionAtRead = executorReadRevision.current;
      try {
        const next = await managedSessions.get(selectedId!);
        if (cancelled || next.session.session_id !== selectedId || executorRevisionAtRead !== executorReadRevision.current) return;
        const revision = next.history_revision ?? 0;
        observedHistoryRevision = Math.max(observedHistoryRevision, revision);
        const displayed = displayedRevision.current;
        if (displayed?.session === selectedId && revision < displayed.revision) return;
        if (displayed?.session === selectedId && revision > displayed.revision) {
          cache.delete(selectedId!);
          readingWindows.current.delete(selectedId!);
          historyInvalidated.current = selectedId!;
          setEvents([]);
          setLoadedSession('');
          resetReadingAfterRevert(selectedId!);
          setRefresh(value => value + 1);
          return;
        }
        statusFailures = 0;
        markReadback(selectedId!, 'statusFailed', false);
        setStatus(current => current?.session.session_id === selectedId
          && (current.turn_state?.as_of_sequence ?? 0) > (next.turn_state?.as_of_sequence ?? 0) ? current : next);
        setSelected(current => current?.session_id === next.session.session_id
          && (current.runtime_provider !== next.session.runtime_provider || current.provider_session_id !== next.session.provider_session_id)
          ? next.session : current);
        observeTurn(selectedId!, next.turn_state);
        if (next.turn_state) activeTurn = next.turn_state.active_turn;
      } catch {
        if (!cancelled && executorRevisionAtRead === executorReadRevision.current) {
          statusFailures += 1;
          markReadback(selectedId!, 'statusFailed', true);
        }
      } finally {
        statusReading = false;
      }
    }
    async function poll() {
      if (cancelled || readingNow) return;
      if (!activeRef.current || document.hidden) { timer = setTimeout(() => void poll(), 1000); return; }
      readingNow = true;
      const refreshStatus = dirty;
      const observedPreviewRevision = previewRevision;
      dirty = false;
      waitingForPreviewTurn = false;
      let delay = 5000;
      let statusRetry = false;
      try {
        // Capability reads and event catch-up have separate latency. A slow
        // status snapshot must not prevent the next event page or preview.
        const statusDelay = statusFailures ? Math.min(8000, 250 * 2 ** Math.min(statusFailures, 5))
          : refreshStatus ? 250 : activeTurn || historyMode.current.past ? 1000 : 5000;
        if (Date.now() - readCount >= statusDelay) {
          void pollStatus();
        } else if (refreshStatus && !statusReading && !statusFailures) {
          statusRetry = true;
        }
        let more = false;
        if (!initialized) {
          if (anchor && !restorationAttempted) {
            // Seek before reading the tail. Reuse the saved window only once the
            // host confirms its history revision and the anchor is still visible.
            const historical = await readInitialWindow(anchor);
            if (cancelled) return;
            const revision = historical.history_revision ?? 0;
            if (revision < observedHistoryRevision) { delay = 60; return; }
            restorationAttempted = true;
            if ((reading?.revision === undefined || reading.revision === revision)
              && historical.events.some(row => row.sequence === anchor && row.session_id === selectedId)) {
              const saved = readingWindows.current.get(selectedId!);
              const savedAnchor = saved?.revision === revision && saved.events.some(row => row.sequence === anchor);
              historyMode.current.past = historical.has_more;
              displayedRevision.current = { session: selectedId!, revision };
              setBrowsingHistory(true);
              setEvents(savedAnchor ? saved.events : historical.events);
              setLoadedSession(selectedId!);
              observeTurn(selectedId!, historical.turn_state);
              activeTurn = historical.turn_state.active_turn;
              // The following read keeps live turn state and updates the tail
              // without taking the reader away from the restored window.
              delay = 0;
              return;
            }
            cache.delete(selectedId!);
            readingWindows.current.delete(selectedId!);
            resetReadingAfterRevert(selectedId!);
          }
          const result = await readInitialWindow(undefined, requireFreshTail || Boolean(anchor));
          if (cancelled) return;
          cursor = result.cursor;
          historyRevision = result.history_revision ?? 0;
          if (historyRevision < observedHistoryRevision) { delay = 60; return; }
          const displayed = displayedRevision.current;
          if (displayed && displayed.session === selectedId && displayed.revision !== historyRevision) {
            historyMode.current.past = false;
            readingWindows.current.delete(selectedId!);
            resetReadingAfterRevert(selectedId!);
            hydratedSession.current = '';
          }
          displayedRevision.current = { session: selectedId!, revision: historyRevision };
          const savedReading = uiState.current?.reading[selectedId!];
          setBrowsingHistory(savedReading?.follow === false);
          retained = boundedManagedEvents([], result.events, 'newer');
          if (!historyMode.current.past) {
            if (hydratedSession.current === selectedId && !follow.current) {
              const position = captureReading();
              // An anchored window may end before the tail even when it was
              // the most recent page when we started reading it.
              if (position?.anchor && !retained.some(row => row.sequence === position.anchor)) historyMode.current.past = true;
              else readingRestore.current = position;
            }
            if (!historyMode.current.past) setEvents(retained);
          }
          remember(result.turn_state);
          observeTurn(selectedId!, result.turn_state);
          activeTurn = result.turn_state.active_turn;
          if (observedPreviewRevision === previewRevision && !previewReading) {
            previewStore.publish(!historyMode.current.past && result.preview ? { session: selectedId!, current: result.preview } : null);
          }
          setLoadedSession(selectedId!);
          initialized = true;
        } else for (let page = 0; page < 8; page += 1) {
          const result = await managedSessions.events(selectedId!, cursor);
          if (cancelled) return;
          if ((result.history_revision ?? 0) !== historyRevision) {
            cache.delete(selectedId!);
            readingWindows.current.delete(selectedId!);
            historyInvalidated.current = selectedId!;
            setEvents([]);
            setLoadedSession('');
            resetReadingAfterRevert(selectedId!);
            setRefresh(value => value + 1);
            return;
          }
          if (!validCatchupPage(selectedId!, cursor, result)) throw new Error('SESSION_EVENT_PAGE_INVALID');
          observeTurn(selectedId!, result.turn_state);
          activeTurn = result.turn_state.active_turn;
          cursor = result.cursor;
          if (result.events.length) {
            const next = boundedManagedEvents(retained, result.events, 'newer');
            if (!historyMode.current.past) {
              if (!follow.current) {
                const reading = captureReading();
                if (reading?.anchor && reading.anchor < next[0]?.sequence) historyMode.current.past = true;
                else readingRestore.current = reading;
              }
              if (!historyMode.current.past) setEvents(next);
            }
            retained = next;
          }
          more = result.has_more;
          if (!more) {
            remember(result.turn_state);
            if (!historyMode.current.past && observedPreviewRevision === previewRevision && !previewReading) {
              previewStore.publish(result.preview ? { session: selectedId!, current: result.preview } : null);
            }
            break;
          }
        }
        // Cursor reads are single-flight. Slow catch-up also covers writes by a
        // companion process and lost wakeups during registration or suspension.
        delay = more ? 100 : subscribed ? (activeTurn ? 1000 : 2500) : activeTurn ? 300 : 1000;
        eventFailures = 0;
        markReadback(selectedId!, 'eventsFailed', false);
        if (statusFailures) delay = Math.min(delay, Math.min(8000, 250 * 2 ** Math.min(statusFailures, 5)));
      } catch {
        if (cancelled) return;
        eventFailures += 1;
        markReadback(selectedId!, 'eventsFailed', true);
        delay = Math.min(8000, 250 * 2 ** Math.min(eventFailures, 5));
      } finally {
        readingNow = false;
        if (eventFailures) schedule(delay);
        else if (waitingForPreviewTurn && !activeTurn) schedule(0);
        else if (dirty) schedule(60);
        else if (statusRetry) {
          dirty = true;
          schedule(250);
        } else schedule(delay);
      }
    }
    let usedPrefetch = false;
    async function readInitialWindow(anchorSequence?: number, force = false) {
      if (!force && !usedPrefetch && prefetched && anchor === anchorSequence) {
        usedPrefetch = true;
        const page = await prefetched;
        if (page && !cancelled && page.cursor.startsWith(selectedId! + ':')
          && page.events.every(row => row.session_id === selectedId)) {
          // Check the live ledger before displaying speculative content. An
          // intervening rewind requires a fresh window, even for a recent row.
          const confirmed = await managedSessions.events(selectedId!, page.cursor, 'after', anchorSequence ? 1 : 100);
          if (!cancelled && confirmed.history_revision === page.history_revision
            && confirmed.events.every(row => row.session_id === selectedId)) {
            if (anchorSequence) return { ...page, has_more: confirmed.has_more || confirmed.events.length > 0, turn_state: confirmed.turn_state };
            if (!confirmed.has_more) return { ...confirmed, events: boundedManagedEvents(page.events, confirmed.events, 'newer') };
          }
        }
      }
      return anchorSequence
        ? managedSessions.events(selectedId!, selectedId + ':' + Math.max(0, anchorSequence - 24))
        : managedSessions.events(selectedId!, undefined, 'latest');
    }
    // Reading can start immediately. A successful listener registration
    // triggers catch-up, closing the gap between the initial read and listen.
    void Promise.resolve().then(() => managedSessions.onChange(selectedId, wake)).then(stop => {
      if (cancelled) return stop();
      subscribed = true;
      unlisten = stop;
      wake();
    }).catch(() => {});
    void Promise.resolve().then(() => managedSessions.onPreview(selectedId, wakePreview)).then(stop => {
      if (cancelled) return stop();
      stopPreview = stop;
    }).catch(() => {});
    document.addEventListener('visibilitychange', wakeAfterConnection);
    window.addEventListener('online', wakeAfterConnection);
    void poll();
    return () => {
      cancelled = true;
      conversationWake.current = null;
      historyVersion.current += 1;
      clearTimeout(timer);
      clearTimeout(previewTimer);
      unlisten?.();
      stopPreview?.();
      document.removeEventListener('visibilitychange', wakeAfterConnection);
      window.removeEventListener('online', wakeAfterConnection);
    };
  }, [selectedId, refresh, previewStore]);
  useLayoutEffect(() => {
    const element = log.current;
    if (!selectedId || loadedSession !== selectedId || !element) return;
    if (hydratedSession.current !== selectedId || readingRestore.current) {
      const reading = readingRestore.current || uiState.current?.reading[selectedId];
      readingRestore.current = null;
      follow.current = reading?.follow ?? true;
      const anchor = reading?.anchor ? element.querySelector<HTMLElement>(`[data-sequence="${reading.anchor}"]`) : null;
      if (reading && !reading.follow && anchor && reading.offset !== undefined) {
        revealTranscriptRow(anchor, element);
        element.scrollTop += anchor.getBoundingClientRect().top - element.getBoundingClientRect().top - reading.offset;
      } else element.scrollTop = reading?.follow ? element.scrollHeight : reading?.top ?? element.scrollHeight;
      hydratedSession.current = selectedId;
    }
    if (follow.current) positionFollowingTurn(element);
    lastScrollTop.current = element.scrollTop;
    recordReadingPosition();
  }, [selectedId, loadedSession, events, submittedMessages, draft, compact, showList, reviewDocked, visibleHistoryWidth, visibleReviewWidth]);
  useLayoutEffect(() => {
    const element = log.current, transcript = element?.firstElementChild;
    if (!element || !transcript || loadedSession !== selectedId) return;
    const observer = new ResizeObserver(() => {
      if (follow.current) positionFollowingTurn(element);
      recordReadingPosition();
    });
    observer.observe(element); observer.observe(transcript);
    return () => observer.disconnect();
  }, [selectedId, loadedSession, selectedEvents, control?.as_of_sequence]);

  useEffect(() => {
    window.addEventListener('pagehide', flushReading);
    return () => {
      window.removeEventListener('pagehide', flushReading);
      if (readingTimer.current !== null) window.clearTimeout(readingTimer.current);
      flushReading();
    };
  }, [projectId]);

  function accepted(receipt: ManagedReceipt, request: Pending, firstSendReceipt?: ManagedReceipt) {
    const { operation } = request;
    if (receipt.request_id !== request.request_id
      || (operation !== 'create' && receipt.session.session_id !== request.session_id)
      || (operation === 'steer' && (receipt.operation !== 'steer' || receipt.turn_id !== request.expected_turn_id))
      || (operation === 'acp-command' && receipt.operation !== 'acp_command' && receipt.inbox_item?.native_command !== 'acp')
      || (operation === 'create' && (
        (request.runtime_provider && receipt.session.runtime_provider !== request.runtime_provider)
        || (request.project_id && receipt.session.project_id !== request.project_id)
        || (request.workspace_root && conversationPathKey(receipt.session.workspace_ref) !== conversationPathKey(request.workspace_root))))) return false;
    const firstSubmission = operation === 'create' && request.snapshot && !firstSendReceipt
      && receipt.session.runtime_provider !== 'himind.builtin';
    const current = readPending(projectId);
    if (!current.some(item => item.request_id === request.request_id && !item.recovery)) return false;
    if (firstSubmission) {
      savePending(current.map(item => item.request_id === request.request_id
        ? { ...item, operation: 'send', session_id: receipt.session.session_id, recovery: true } : item));
    } else if (!clearPending(request)) return false;
    const isCurrentSession = currentConversation.current === receipt.session.session_id;
    const draftKey = conversationDraftKey(request.workspace_root, request.request_id);
    const shouldOpenCreated = operation === 'create' && alive.current && !currentConversation.current
      && currentFileDraft.current === `file-draft:${draftKey}`;
    if (operation === 'create' && receipt.session.runtime_provider === 'himind.builtin') {
      setNotice('已核对原请求，可以新建对话。');
      return true;
    }
    if (operation === 'steer') {
      if (!request.consumedDraft && uiState.current?.drafts[receipt.session.session_id] === request.content) saveDraft(receipt.session.session_id, '');
      if (alive.current && isCurrentSession) {
        focusComposerAfterSteer.current = true;
        setNotice('已追加到原轮次。');
        setRefresh(value => value + 1);
      }
      return true;
    }
    if (operation === 'acp-command') {
      commands.clearAcpSelection(receipt.session.session_id);
      if (!request.consumedDraft && uiState.current?.drafts[receipt.session.session_id] === request.content) saveDraft(receipt.session.session_id, '');
      if (alive.current && isCurrentSession) {
        setNotice('指令已提交');
        setRefresh(value => value + 1);
        conversationWake.current?.();
      }
      return true;
    }
    const sent = operation === 'send' ? receipt : firstSendReceipt;
    if (sent) {
      if (request.snapshot?.imageGrantIds?.length) {
        const session = receipt.session.session_id;
        storeImageGrants(session, (imageGrantsRef.current[session] ?? [])
          .filter(image => !request.snapshot?.imageGrantIds?.includes(image.id)));
      }
      updateUiState(state => ({ ...state,
        lastSubmission: { ...state.lastSubmission, [receipt.session.session_id]: {
          requestId: sent.request_id,
          ...(sent.turn_id ? { turnId: sent.turn_id } : {}),
          ...(sent.provider_request_id ? { providerRequestId: sent.provider_request_id } : {}),
          ...(request.model_id ? { modelId: request.model_id } : {}),
          ...(request.had_attachments ? { hadAttachments: true } : {}),
          ...(request.had_references ? { hadReferences: true } : {}),
        } },
      }));
      if (isCurrentSession) setRetryChoice('');
      if (firstSendReceipt && request.snapshot && alive.current) {
        const snapshot = request.snapshot;
        const message = { session: sent.session.session_id, request: sent.request_id, after: 0,
          text: snapshot.text.trim() || formatReviewMessage('', snapshot.comments, snapshot.pages),
          providerRequest: sent.provider_request_id, turn: sent.turn_id, imageCount: snapshot.imageGrantIds?.length ?? 0 };
        if (shouldOpenCreated) newTurnAnchor.current = message;
        setSubmittedMessages(current => [...current.filter(held => held.request !== sent.request_id), message].slice(-16));
      } else {
        setSubmittedMessages(current => current.map(message => message.request === sent.request_id
          && message.session === receipt.session.session_id
          ? { ...message, providerRequest: sent.provider_request_id ?? message.providerRequest, turn: sent.turn_id } : message));
      }
    }
    if (operation === 'create') {
      const latestDraft = request.workspace_root ? uiState.current?.firstDrafts?.[draftKey] : undefined;
      const restoredDraft = latestDraft ?? (request.snapshot ? undefined : request.content);
      if (restoredDraft !== undefined && !uiState.current?.drafts[receipt.session.session_id]) {
        saveDraft(receipt.session.session_id, restoredDraft);
        if (flushDrafts() && request.workspace_root && latestDraft !== undefined) {
          saveFirstDraft(request.workspace_root, '', request.request_id);
          flushDrafts();
        }
      }
      if (request.workspace_root) {
        const key = `file-draft:${draftKey}`;
        const files = uiState.current?.draftFiles?.[key];
        if (files?.length) {
          saveDraftFiles(receipt.session.session_id, files);
          saveDraftFiles(key, []);
        }
        const skills = uiState.current?.draftSkills?.[key];
        if (skills?.length) {
          saveDraftSkills(receipt.session.session_id, skills);
          saveDraftSkills(key, []);
        }
        const comments = uiState.current?.draftDiffComments?.[key];
        if (comments?.length) {
          saveDiffComments(receipt.session.session_id, comments);
          saveDiffComments(key, []);
        }
        const pages = uiState.current?.draftWebComments?.[key];
        if (pages?.length) {
          saveWebComments(receipt.session.session_id, pages);
          saveWebComments(key, []);
        }
      }
      if (request.model_id) {
        rememberSessionModel(receipt.session.session_id, receipt.session.runtime_provider, request.model_id);
      }
      if (shouldOpenCreated) updateUiState(state => ({ ...state, selectedSessionId: receipt.session.session_id }));
    }
    if (!alive.current) return true;
    if (operation === 'create') {
      setReload(value => value + 1);
      if (!shouldOpenCreated) return true;
      setWorkItemDraft(undefined);
      targetSelectionHandled.current = true;
      setAccessOverrides(undefined);
      setSearch(''); setQuery(''); setArchived(false); setDeleted(false);
      setCreateSettings(false);
      focusComposerAfterCreate.current = true;
      if (!historyCanDock) setCompactHistoryOpen(false);
      setSelected(receipt.session);
    }
    else if (receipt.delivery_state !== 'queued' && (isCurrentSession || currentConversation.current === undefined
      && uiState.current?.selectedSessionId === receipt.session.session_id)) {
      setAwaitingStart({ session: receipt.session.session_id,
        after: request.session_id === selectedId ? selectedEvents[selectedEvents.length - 1]?.sequence ?? 0 : 0,
        request: receipt.provider_request_id, turn: receipt.turn_id });
    }
    if (shouldOpenCreated || isCurrentSession) setNotice('');
    if (operation === 'send') {
      if (isCurrentSession) {
        if (request.switchSelection && executorOptions?.pending?.selection_id === request.switchSelection
          && executorOptions.pending.provider === receipt.session.runtime_provider && receipt.delivery_state !== 'queued') {
          executorReadRevision.current += 1;
          setSelected(receipt.session);
          setStatus(current => current?.session.session_id === receipt.session.session_id
            && current.executor_switch && current.executor_switch.pending?.selection_id === request.switchSelection
            ? { ...current, session: receipt.session,
              executor_switch: { ...current.executor_switch, pending: null, first_request: null } } : current);
        }
        conversationWake.current?.();
      }
    } else {
      setRefresh(value => value + 1);
    }
    return true;
  }

  function applyFirstSubmission(result: ManagedFirstSubmission, request: Pending) {
    if (result.request_id !== request.request_id
      || !readPending(projectId).some(item => item.request_id === request.request_id && !item.recovery)) return false;
    if (result.state === 'accepted' && result.creation && result.submission) {
      const { creation, submission } = result;
      if (submission.session.session_id !== creation.session.session_id
        || submission.inbox_item?.request_id !== submission.request_id
        || submission.request_id === request.request_id || submission.delivery_state !== 'queued') return false;
      return accepted(creation, request, submission);
    }
    if (result.state !== 'rejected') return false;
    const scoped = !currentConversation.current && currentFileDraft.current
      === `file-draft:${conversationDraftKey(request.workspace_root, request.request_id)}`;
    if (result.creation) {
      if (!accepted(result.creation, request)) return false;
      const held = readPending(projectId).find(item => item.request_id === request.request_id && item.recovery);
      if (held) restoreRejectedText(held);
    } else {
      keepForRecovery(request);
    }
    if (scoped && alive.current) {
      const reason = result.reason;
      if (reason === 'SESSION_FIRST_MODEL_UNCONFIRMED') {
        setIssue({ message: '未能确认所选模型，原消息已保留。', detail: reason });
      } else if (reason && !['SESSION_FIRST_CREATE_FAILED', 'SESSION_FIRST_SEND_INTERRUPTED'].includes(reason)) {
        setIssue(managedError(reason));
      } else {
        setIssue({ message: '首条消息未提交，原消息已保留。', detail: reason ?? undefined });
      }
    }
    return true;
  }
  async function showRequestFailure(request: Pending, reason: unknown) {
    const issue = managedError(reason);
    const visibleScope = () => request.session_id ? currentConversation.current === request.session_id
      : !currentConversation.current && currentFileDraft.current === `file-draft:${conversationDraftKey(request.workspace_root, request.request_id)}`;
    if (request.switchSubmission) {
      setSubmittedMessages(current => current.filter(message => message.request !== request.request_id));
      if (/^SESSION_SWITCH_(ATTACHMENTS_REQUIRE_RESELECT|SKILL_REVIEW_REQUIRED|HANDOFF_TOO_LONG|HANDOFF_HISTORY_CHANGED|SELECTION_CHANGED)$/.test(issue.detail)) {
        keepForRecovery(request);
        if (alive.current && visibleScope()) setIssue(issue);
      }
      conversationWake.current?.();
      return;
    }
    if (request.operation === 'send' && /CODEX_REASONING_ROUTE_CHANGED|SESSION_SWITCH_(DRAIN_QUEUE|ATTACHMENTS_REQUIRE_RESELECT|CREATE_PENDING|HANDOFF_TOO_LONG|HANDOFF_HISTORY_CHANGED|BINDING_CHANGED|SELECTION_CHANGED)/.test(issue.detail)) {
      setSubmittedMessages(current => current.filter(message => message.request !== request.request_id));
      keepForRecovery(request);
      if (alive.current && visibleScope()) setIssue(issue);
      setRefresh(value => value + 1);
      return;
    }
    if (!readPending(projectId).some(item => item.request_id === request.request_id)) return;
    try {
      const readback = await managedSessions.request(request.request_id);
      const result = request.operation === 'create' && 'request' in readback
        && readback.request.request_id === request.request_id
        && ['accepted', 'external_created'].includes(readback.request.state)
        ? await managedSessions.request(request.request_id, true) : readback;
      if ('session' in result && request.operation === 'create') {
        accepted(result, request);
        return;
      }
      if ('request' in result && result.admission && isInboxSubmission(request) && !['rejected', 'canceled'].includes(result.request.state)) {
        if (accepted(result.admission, request) && alive.current && visibleScope()) setIssue(null);
        return;
      }
      // Only a durable rejection can unblock another submission.
      if ('request' in result && result.request.request_id === request.request_id && ['rejected', 'canceled'].includes(result.request.state)) {
        keepForRecovery(request);
        if (!alive.current || !visibleScope()) return;
        setIssue(issue);
        if (request.operation === 'create') return;
        if (request.operation === 'steer') focusComposerAfterSteer.current = true;
        setNotice(request.operation === 'steer' ? '追加未被接受，草稿已保留。请核对当前轮次。' : '消息未被接受，草稿已保留。编辑后可重新发送。');
      }
    } catch {
      // Keep the pending receipt for manual reconciliation.
    }
    if (alive.current && visibleScope() && !readPending(projectId).some(item => item.request_id === request.request_id)) setIssue(issue);
    setSubmittedMessages(current => current.filter(message => message.request !== request.request_id));
  }
  async function createFromComposer(intent: 'mission' | 'prepare' | 'send' | 'attach' | 'paste', images?: File[]) {
    if (selectedId || busy || pendingCreate || !path || path !== currentPath || !hasProjectScope
      || !managedCreatableProviders.some(id => id === provider)) return;
    if (catalogIssue || (intent !== 'send' && !catalog)) return;
    if (!draftExecutorReady) return;
    if (intent === 'send' && !firstDraft.trim() && !hasSendableContext) return;
    const owner = paths.find(item => item.path === path)?.project_id;
    if (!owner) return;
    flushReading();
    setBusy(intent === 'send' ? '发送消息' : intent === 'prepare' || intent === 'mission' ? '建立会话' : '准备附件');
    setIssue(null); setNotice('');
    const access = provider === 'personal.codex' && codexAccess !== 'text_suggestions' ? codexAccess
      : provider === 'personal.claude' && claudeAccess !== 'selected_workspace_files' ? claudeAccess
      : provider === 'acp.deepseek-harness' ? harnessAccess
      : provider === 'acp.opencode' ? opencodeAccess : provider === 'acp.workbuddy' ? workBuddyAccess
      : provider === 'acp.antigravity' ? antigravityAccess : undefined;
    targetSelectionHandled.current = true;
    const modelId = provider !== 'personal.claude' && !draftServiceRoute ? modelSelections[draftModelKey] : undefined;
    const effort = provider === 'personal.codex' && ownsCurrentPath ? reasoningChoice(modelId)?.value : undefined;
    const request: Pending = {
      operation: 'create', request_id: draftRequestFor(path) || crypto.randomUUID(), workspace_root: path,
      runtime_provider: provider, project_id: owner, ...(access ? { execution_access: access } : {}),
      ...(modelId ? { model_id: modelId } : {}),
      ...(draftServiceRoute ? { service_route: draftServiceRoute } : {}),
      ...(isReasoningEffort(effort) ? { reasoning_effort: effort } : {}),
      ...(provider === 'acp.opencode' ? { runtime_instance_id: opencodeInstance } : {}),
      ...(firstDraft ? { content: firstDraft } : {}),
      ...(intent === 'send' ? { snapshot: captureSubmission(fileDraftKey, firstDraft), consumedDraft: true } : {}),
      ...(intent === 'send' && !sidePane ? { hostFirstSend: true } : {}),
    };
    try {
      if (!flushDrafts()) return;
      if (!stagePending(request)) return;
      if (request.snapshot) {
        const text = formatReviewMessage(request.snapshot.text, request.snapshot.comments, request.snapshot.pages);
        if (!validSubmissionText(text)) { clearPending(request); return; }
        consumeComposerText(request, 'firstDrafts', conversationDraftKey(path, request.request_id));
        clearSubmissionReferences(fileDraftKey, request.snapshot);
      }
      setTransportRequest(request);
      const creation = { workspace_root: path, runtime_provider: provider, project_id: owner, request_id: request.request_id,
        execution_access: access, runtime_instance_id: request.runtime_instance_id, service_route: request.service_route };
      if (request.hostFirstSend && request.snapshot) {
        const snapshot = request.snapshot;
        const result = await managedSessions.sendFirst({ ...creation,
          content: formatReviewMessage(snapshot.text, snapshot.comments, snapshot.pages),
          model_id: request.model_id, reasoning_effort: request.reasoning_effort,
          file_references: snapshot.files, skill_references: snapshot.skills });
        applyFirstSubmission(result, request);
        return;
      }
      const receipt = await managedSessions.create(creation);
      if (receipt.request_id !== request.request_id || receipt.session.runtime_provider !== provider || receipt.session.project_id !== owner
        || conversationPathKey(receipt.session.workspace_ref) !== conversationPathKey(path)) {
        setNotice('新对话身份待核对，草稿已保留。');
        return;
      }
      openAttachmentsAfterCreate.current = intent === 'attach' && !currentConversation.current && currentFileDraft.current === fileDraftKey;
      if (accepted(receipt, request) && alive.current) {
        if (intent === 'mission' && !currentConversation.current && currentFileDraft.current === fileDraftKey) {
          setMissionSource(receipt.session.session_id);
        }
        if (request.model_id && (provider === 'acp.deepseek-harness' || provider === 'acp.opencode' || provider === 'acp.workbuddy' || provider === 'acp.antigravity')) {
          if (!await applyNativeSessionModel(receipt.session, request.model_id)) {
            const held = readPending(projectId).find(item => item.request_id === request.request_id
              && item.recovery && item.session_id === receipt.session.session_id);
            if (held) restoreRejectedText(held);
            return;
          }
        }
        if (request.snapshot) await submitToSession(receipt.session.session_id, request.snapshot,
          request.model_id, provider === 'personal.codex' || provider === 'acp.opencode' ? provider : undefined, request.request_id, request.reasoning_effort);
        if (intent === 'paste' && images?.length) await prepareImages(receipt.session.session_id, images);
      }
    } catch (reason) {
      if (!request.hostFirstSend) await showRequestFailure(request, reason);
      else if (readPending(projectId).some(item => item.request_id === request.request_id && !item.recovery)) {
        try { applyFirstSubmission(await managedSessions.firstSubmission(request.request_id), request); }
        catch { /* The original request stays protected until its receipt can be checked. */ }
        if (alive.current && !currentConversation.current && currentFileDraft.current === fileDraftKey) setIssue(managedError(reason));
      }
    }
    finally { if (alive.current) { setTransportRequest(undefined); setBusy(''); } }
  }
  async function send(content = draft) {
    if (waitingForInput || stoppingCodexTurn || firstSwitchRequest || executorReceipt || pendingDelivery || busy || imageDraftBlocksSend || ordinarySendBlocked || selectedId && executorMutation.current === selectedId) return;
    if (selectedId && !pendingExecutor && !hasReviewComments && content.trim() === '/compact' && status?.session.session_id === selectedId
      && status.native_commands?.includes('compact')) {
      await startCompaction(selectedId);
      return;
    }
    const acpCommand = pendingExecutor ? undefined : commands.resolveAcpCommand(content);
    if (selectedId && acpCommand) {
      if (busy || pendingDelivery || selectedDeleted || !historyReady) return;
      if (selectedGrant || selectedImage || hasDraftReferences) {
        setNotice('执行器指令需单独提交，请先移除引用或附件。');
        return;
      }
      if (inProgress || status?.inbox?.items.some(item => ['queued', 'dispatching', 'accepted', 'running', 'delivery_unknown'].includes(item.state))
        || status?.inbox?.paused_reason) {
        setNotice('等当前轮次和待处理消息结束后，可运行执行器指令。');
        return;
      }
      const request: Pending = { operation: 'acp-command', session_id: selectedId,
        request_id: crypto.randomUUID(), content, catalog_revision: acpCommand.revision,
        model_id: selected ? sessionModel(selected, selected.runtime_provider) : undefined };
      setBusy('提交执行器指令'); setIssue(null); setNotice('');
      try {
        if (!flushDrafts()) return;
        request.consumedDraft = true;
        if (stagePending(request)) {
          consumeComposerText(request, 'drafts', selectedId);
          setTransportRequest(request);
          accepted(await submitAcpCommand(request), request);
        }
      } catch (reason) {
        await showAcpCommandFailure(request, reason);
      } finally { if (alive.current) { setTransportRequest(undefined); setBusy(''); } }
      return;
    }
    if (!selected || selected.runtime_provider === 'himind.builtin' || selectedDeleted || !historyReady || busy || imageRequest.current || pendingDelivery || (!content.trim() && !hasSendableContext)
      || firstSwitchRequest || executorReceipt || content.length > 32000 || (view.activeTurn && capabilities?.supports_message_queue !== true) || waitingForInput || awaitingStart?.session === selectedId) return;
    if (pendingExecutor && switchHasAttachments(pendingExecutor)) {
      const picker = draftInput.current?.form?.querySelector<HTMLDetailsElement>('.conversation-composer-model-menu');
      if (picker) {
        setSwitchAttachments({ session: selected.session_id, target: pendingExecutor });
        picker.open = true;
        picker.querySelector('summary')?.focus({ preventScroll: true });
      }
      return;
    }
    if ((inProgress || showQueuePause) && selectedGrant) {
      setNotice('文件授权需等当前轮次结束后提交，草稿和附件已保留。');
      return;
    }
    setBusy('发送消息'); setIssue(null); setNotice('');
    try {
      await sendWithSelectedModel(selected, content, selectedGrant?.id, selectedImages.map(image => image.id));
    }
    finally { if (alive.current) setBusy(''); }
  }
  function submitAcpCommand(request: Pending) {
    const { session_id, request_id, content, catalog_revision } = request;
    if (!session_id || !content || !catalog_revision) throw new Error('SESSION_COMMAND_INVALID');
    return managedSessions.runAcpCommand(session_id, request_id, content, catalog_revision, request.model_id);
  }
  async function showAcpCommandFailure(request: Pending, reason: unknown) {
    const issue = managedError(reason);
    if (['SESSION_COMMAND_BUSY', 'SESSION_COMMAND_INVALID', 'SESSION_COMMAND_UNSUPPORTED', 'SESSION_INBOX_FULL',
      'SESSION_DELETED', 'SESSION_NOT_FOUND'].includes(issue.detail)) {
      keepForRecovery(request);
      if (alive.current) setIssue(issue);
      return;
    }
    await showRequestFailure(request, reason);
  }
  async function sendWithSelectedModel(session: ManagedSession, content: string, grantId?: string, imageGrantIds?: readonly string[], retry = false) {
    const target = session.session_id === selectedId ? pendingExecutor ?? session.runtime_provider : session.runtime_provider;
    const modelId = target === 'personal.claude' ? undefined : sessionModel(session, target);
    const switching = session.session_id === selectedId ? executorOptions?.pending : undefined;
    const expected = switching || target === 'personal.codex' || target === 'acp.opencode' || target === 'acp.antigravity' ? target : undefined;
    const choice = target === 'personal.codex' && session.project_id === projectId && !serviceCatalog?.selected
      ? reasoningChoice(modelId, session.session_id) : undefined;
    const effort = choice?.value || choice?.inherit;
    const snapshot = retry ? { text: content, files: [], skills: [], comments: [], pages: [] }
      : captureSubmission(session.session_id, content, grantId, imageGrantIds);
    return submitToSession(session.session_id, snapshot, modelId, expected,
      undefined, isReasoningEffort(effort) ? effort : undefined, switching, retry);
  }
  function validSubmissionText(text: string) {
    if (text.length <= 32_000 && new TextEncoder().encode(text).length <= 128 * 1024) return true;
    setNotice('草稿和批注合计过长，请缩短正文或移除部分批注。');
    return false;
  }
  async function submitToSession(sessionId: string, snapshot: ComposerSubmission, modelId?: string,
    expectedProvider?: ManagedProvider, replaceRecovery?: string, effort?: ReasoningEffort, switching?: ExecutorSwitchSelection | null, preserveDraft = false) {
    if (executorMutation.current === sessionId) return;
    const { text: content, files, skills, comments, pages, grantId, imageGrantIds } = snapshot;
    const hasImages = Boolean(imageGrantIds?.length);
    const target = expectedProvider ?? (status?.session.session_id === sessionId ? status.session.runtime_provider : undefined);
    if (skills.some(skill => incompatibleSkill(skill, target))) {
      setNotice('请为目标执行器重选不兼容的技能，或从草稿中移除这些引用。');
      return;
    }
    const submittedText = formatReviewMessage(content, comments, pages);
    if (!validSubmissionText(submittedText) || !flushDrafts()) return;
    const request: Pending = {
      operation: 'send', request_id: crypto.randomUUID(), session_id: sessionId, content,
      snapshot, consumedDraft: !preserveDraft && !replaceRecovery && (uiState.current?.drafts[sessionId] ?? '') === content,
      ...(switching ? { switchSubmission: true, switchSelection: switching.selection_id } : {}),
      ...(modelId ? { model_id: modelId } : {}),
      ...(effort ? { reasoning_effort: effort } : {}),
      ...(grantId || hasImages ? { had_attachments: true } : {}),
      ...(files?.length || skills?.length || comments.length || pages.length ? { had_references: true } : {}),
      ...(comments.length || pages.length ? { had_diff_comments: true } : {}),
    };
    try {
      if (!stagePending(request, replaceRecovery)) return;
      consumeComposerText(request, 'drafts', sessionId);
      if (!preserveDraft && !replaceRecovery) clearSubmissionReferences(sessionId, snapshot);
      setTransportRequest(request);
      let anchor: SubmittedMessage | undefined;
      if ((sessionId !== selectedId || !inProgress) && (submittedText.trim() || hasImages)) {
        const message = { session: sessionId, request: request.request_id,
          after: sessionId === selectedId ? selectedEvents[selectedEvents.length - 1]?.sequence ?? 0 : 0,
          text: content.trim() || submittedText, imageCount: imageGrantIds?.length ?? 0 };
        setSubmittedMessages(current => [...current, message].slice(-16));
        anchor = message;
        if (!pendingExecutor && !(status?.executor_switch?.segments?.length)) {
          // The unswitched ledger derives its transport ID from this session and request.
          // A routed segment supplies its authoritative ID in the receipt instead.
          void submittedProviderRequest(sessionId, request.request_id).then(providerRequest => {
            if (!alive.current) return;
            setSubmittedMessages(current => current.map(held => held.request === message.request && held.session === sessionId
              && !held.providerRequest ? { ...held, providerRequest } : held));
          }).catch(() => {});
        }
      }
      if (currentConversation.current === sessionId && sessionId === selectedId) latestMessages(anchor);
      if (grantId) setFileGrant(null);
      const receipt = await managedSessions.send(sessionId, submittedText, request.request_id, grantId, imageGrantIds, modelId,
        files, skills, expectedProvider, effort, switching?.selection_id);
      if (switching && receipt.delivery_state === 'queued') {
        setSubmittedMessages(current => current.map(message => message.request === receipt.request_id && message.session === sessionId
          ? { ...message, providerRequest: receipt.provider_request_id, turn: receipt.turn_id } : message));
        conversationWake.current?.();
      } else if (accepted(receipt, request)) {
        return true;
      } else {
        setSubmittedMessages(current => current.filter(message => message.request !== request.request_id));
      }
    } catch (reason) {
      const problem = managedError(reason);
      if (hasImages && /\bCODEX_IMAGE_(SELECTION_EXPIRED|INVALID|MESSAGE_TOO_LONG|DESKTOP_REQUIRED|DRAFT_UNAVAILABLE)\b/.test(problem.detail)) {
        setSubmittedMessages(current => current.filter(message => message.request !== request.request_id));
        keepForRecovery(request);
        if (alive.current) setAttachmentIssue(problem.message);
        return;
      }
      await showRequestFailure(request, reason);
    } finally {
      if (alive.current) setTransportRequest(undefined);
    }
  }
  async function saveQueuedItem(item: ManagedInboxItem) {
    const content = inboxEdits[`${item.item_id}:${item.revision}`] ?? item.content;
    if (content === item.content || !content.trim() || busy) return;
    setBusy('保存待处理消息');
    try {
      await managedSessions.updateInbox(item.session_id, item.item_id, item.revision, content, item.model_id ?? undefined);
      setEditingInboxItem(null);
      setRefresh(value => value + 1);
      setNotice('待处理消息已更新');
    } catch (reason) { setIssue(managedError(reason)); setRefresh(value => value + 1); }
    finally { setBusy(''); }
  }
  async function cancelQueuedItem(item: ManagedInboxItem) {
    if (busy) return;
    setBusy('取消待处理消息');
    try {
      const remove = item.state === 'failed' ? managedSessions.dismissFailedInbox : managedSessions.cancelInbox;
      await remove(item.session_id, item.item_id, item.revision);
      setRefresh(value => value + 1);
      setNotice(item.state === 'failed' ? '已移除失败提示' : '待处理消息已取消');
    } catch (reason) { setIssue(managedError(reason)); setRefresh(value => value + 1); }
    finally { setBusy(''); }
  }
  async function moveQueuedItem(item: ManagedInboxItem, neighbor: ManagedInboxItem) {
    if (busy) return;
    setBusy('调整队列顺序');
    try {
      await managedSessions.reorderInbox(item, neighbor);
      setNotice('队列顺序已更新');
    } catch (reason) { setIssue(managedError(reason)); }
    finally {
      setRefresh(value => value + 1);
      setBusy('');
    }
  }
  async function resumeQueuedItems() {
    if (!selected || busy) return;
    setBusy('继续队列');
    try {
      const result = await managedSessions.resumeInbox(selected.session_id);
      setRefresh(value => value + 1);
      setNotice(result.paused_reason ? '队列仍处于暂停状态' : '会话队列已继续');
    } catch (reason) { setIssue(managedError(reason)); }
    finally { if (alive.current) setBusy(''); }
  }
  async function retryUndeliveredItem(item: ManagedInboxItem) {
    if (!selected || selectedId !== item.session_id || !canRetryUndeliveredItem(item)) return;
    setBusy('发送消息');
    setIssue(null);
    setNotice('');
    try {
      if (await sendWithSelectedModel(selected, item.content, undefined, undefined, true)) {
        await managedSessions.dismissFailedInbox(item.session_id, item.item_id, item.revision);
        if (alive.current) setRefresh(value => value + 1);
      }
    } catch (reason) {
      if (alive.current) setIssue(managedError(reason));
    } finally { if (alive.current) setBusy(''); }
  }
  async function promoteQueuedItem(item: ManagedInboxItem, turn: string) {
    if (busy) return;
    setBusy('追加待处理消息');
    setIssue(null);
    try {
      await managedSessions.steerInbox(item, turn);
      setNotice('待处理消息已追加到当前轮次');
    } catch (reason) {
      const problem = managedError(reason);
      const uncertain = /SESSION_STEER_OUTCOME_UNCERTAIN|SESSION_REQUEST_INDETERMINATE|SESSION_REQUEST_STATE_CHANGED/.test(problem.detail);
      setIssue({ ...problem, message: uncertain ? '追加结果待核对。已暂停派发，避免重复发送。' : '追加消息失败。' });
    } finally {
      setRefresh(value => value + 1);
      setBusy('');
    }
  }
  async function reconcileQueuedSteer(requestId: string) {
    if (busy) return;
    setBusy('刷新追加状态');
    setIssue(null);
    try {
      const receipt = await managedSessions.request(requestId, true);
      if ('request' in receipt && !['accepted', 'rejected'].includes(receipt.request.state)) {
        setNotice('执行器尚未更新追加状态');
      }
    } catch (reason) { setIssue(managedError(reason)); }
    finally {
      setRefresh(value => value + 1);
      setBusy('');
    }
  }
  function stageMessage(row: ManagedEvent, mode: 'edit' | 'quote', selectedText?: string) {
    const text = (mode === 'quote' ? selectedText : undefined) ?? row.event.payload.content;
    if (!selectedId || row.session_id !== selectedId || !text || busy || pendingDelivery) return;
    const content = mode === 'quote' ? text.split('\n').map(line => '> ' + line).join('\n') + '\n\n' : text;
    applyMessageDraft({ session: selectedId, content, mode });
  }
  function insertMessageReference(row: ManagedEvent) {
    if (!selectedId || row.session_id !== selectedId || busy || pendingDelivery) return;
    const token = messageReferenceToken(row);
    const current = uiState.current?.drafts[selectedId] ?? '';
    if (current.includes(token)) return;
    const field = draftInput.current;
    const offset = field && field.value === current ? field.selectionStart : current.length;
    const left = current.slice(0, offset), right = current.slice(offset);
    const next = [left, token, right].filter(Boolean).join('\n\n');
    if (next.length > 32_000) { setNotice('草稿超过 32000 字。请缩短内容后再添加引用。'); return; }
    saveDraft(selectedId, next);
    requestAnimationFrame(() => {
      if (!field || field !== draftInput.current) return;
      const cursor = next.indexOf(token) + token.length;
      field.focus(); field.setSelectionRange(cursor, cursor);
    });
  }
  function applyMessageDraft(item: NonNullable<typeof messageDraft>, append = false) {
    if (item.session !== selectedId || busy || pendingDelivery) return;
    const current = uiState.current?.drafts[item.session] ?? '';
    const next = retryDraft(current, item.content || current, append);
    if (next.state === 'choose') { setMessageDraft(item); return; }
    setMessageDraft(null);
    if (next.state === 'too_long') { setNotice('超过 32000 字。请先缩短草稿，或手动复制原文的一部分。'); return; }
    if (item.imageItem) {
      void restoreFailedImage(item.imageItem, current, next.content);
      return;
    }
    saveDraft(item.session, next.content);
    if (item.skillReferences?.length) {
      const existing = uiState.current?.draftSkills?.[item.session] ?? [];
      const saved = new Map([...item.skillReferences, ...existing].map(skill => [skill.id, skill]));
      saveDraftSkills(item.session, Array.from(saved.values()).slice(0, 8));
    }
    setNotice(item.hadReferences
      ? '发送前请重新选择本条消息的引用。'
      : item.hadAttachments
      ? '消息已放回草稿，原附件未保留，请重新添加后发送。'
      : item.mode === 'edit' ? '已放入草稿。修改后可作为新消息发送。' : '引用已加入草稿。');
    requestAnimationFrame(() => draftInput.current?.focus());
  }
  async function restoreFailedImage(item: ManagedInboxItem, expectedDraft: string, nextDraft: string) {
    if (selectedImage || selectedGrant || imageDraftBlocksSend || imageRequest.current || queueNeedsReconciliation) return;
    imageRequest.current = true;
    setImageBusy(true);
    setAttachmentIssue('');
    try {
      const grants = await managedSessions.restoreImage(item);
      const session = item.session_id;
      if (!alive.current || (sidePane?.session.session_id ?? uiState.current?.selectedSessionId) !== session
        || (uiState.current?.drafts[session] ?? '') !== expectedDraft) {
        releaseImageGrants(session, grants);
        return;
      }
      storeImageGrants(session, grants);
      saveDraft(session, nextDraft);
      const needsImageModel = (item.execution_error || item.delivery_error) === 'CODEX_IMAGE_INPUT_UNSUPPORTED';
      setNotice(needsImageModel ? '图文已放回草稿。请选择识图模型，再发送。' : '图文已放回草稿。');
      requestAnimationFrame(() => {
        if (!needsImageModel) {
          draftInput.current?.focus({ preventScroll: true });
          return;
        }
        const menu = draftInput.current?.form?.querySelector<HTMLDetailsElement>('.conversation-composer-model-menu');
        if (menu) menu.open = true;
        menu?.querySelector('summary')?.focus({ preventScroll: true });
      });
    } catch (error) {
      if (alive.current) setAttachmentIssue(managedError(error).message);
    } finally {
      imageRequest.current = false;
      if (alive.current) setImageBusy(false);
    }
  }
  async function steer() {
    if (!selected || selected.runtime_provider !== 'personal.codex' || selectedDeleted || !historyReady || busy || imageDraftBlocksSend || imageRequest.current || pendingDelivery
      || !draft.trim() || !view.activeTurn || waitingForInput || !canSteer || stoppingCodexTurn || selectedGrant || selectedImage || hasDraftReferences) return;
    const request: Pending = { operation: 'steer', request_id: crypto.randomUUID(), session_id: selected.session_id,
      expected_turn_id: view.activeTurn, content: draft, consumedDraft: true };
    setBusy('追加消息'); setIssue(null); setNotice('');
    try {
      if (!flushDrafts() || !stagePending(request)) return;
      consumeComposerText(request, 'drafts', selected.session_id);
      setTransportRequest(request);
      const receipt = await managedSessions.steer(selected.session_id, draft, request.request_id, request.expected_turn_id!);
      accepted(receipt, request);
    } catch (reason) { await showRequestFailure(request, reason); }
    finally { if (alive.current) { setTransportRequest(undefined); setBusy(''); } }
  }
  async function selectFiles(writable: boolean) {
    if (!selected || selected.runtime_provider !== 'personal.claude' || busy || pendingDelivery || view.activeTurn) return;
    setBusy('选择文件'); setIssue(null);
    try {
      const grant = await managedSessions.selectFiles(selected.session_id, writable);
      if (grant && alive.current) setFileGrant({ session: selected.session_id, value: grant });
    } catch (reason) { if (alive.current) setIssue(managedError(reason)); }
    finally { if (alive.current) setBusy(''); }
  }
  async function editFailedMessage(append = false) {
    const held = retryContext.current;
    const candidate = held.candidate;
    if (busy || !held.selectedId || !candidate) return;
    setBusy('读取消息'); setIssue(null); setNotice('');
    try {
      const result = await managedSessions.request(candidate.submission.requestId);
      if (!alive.current || retryContext.current.selectedId !== held.selectedId || retryContext.current.candidate?.key !== candidate.key) return;
      const message = recoveredManagedMessage(result, held.selectedId, candidate);
      if (!message) {
        setNotice('原请求状态未确认。请先核对会话，再编辑消息。'); return;
      }
      const original = 'request' in result ? result.admission?.inbox_item?.content : undefined;
      const content = candidate.submission.hadReferences ? original : message.event.payload.content;
      if (content === undefined) {
        setNotice('原消息的引用待核对。请先核对会话。');
        return;
      }
      const next = retryDraft(uiState.current?.drafts[held.selectedId] || '', content, append);
      if (next.state === 'choose') { setRetryChoice(candidate.key); return; }
      if (next.state === 'too_long') { setNotice('追加后超过 32000 字，请先缩短当前草稿。'); return; }
      saveDraft(held.selectedId, next.content);
      setRetryChoice('');
      setNotice(candidate.submission.hadReferences ? '发送前请重新选择本条消息的引用。'
        : candidate.submission.hadAttachments || message.event.payload.image_count
        ? '已放入草稿。原消息的图片和文件权限需重新选择，确认后再发送。' : '已放入草稿，可修改后作为新消息发送。');
      requestAnimationFrame(() => draftInput.current?.focus());
    } catch (reason) {
      if (alive.current && retryContext.current.selectedId === held.selectedId) setIssue(managedError(reason));
    } finally { if (alive.current) setBusy(''); }
  }
  async function retryTextTurn() {
    const { selectedId: sessionId, candidate } = retryContext.current;
    if (!sessionId || selected?.session_id !== sessionId || !candidate || !canRetryTextTurn || busy) return;
    setBusy('读取消息');
    setIssue(null);
    setNotice('');
    try {
      const receipt = await managedSessions.request(candidate.submission.requestId);
      if (!alive.current || retryContext.current.selectedId !== sessionId
        || retryContext.current.candidate?.key !== candidate.key) return;
      const message = recoveredManagedMessage(receipt, sessionId, candidate);
      const original = message?.event.payload.content;
      if (!original?.trim() || message?.event.payload.image_count) {
        setNotice('原请求状态待确认。请先核对会话。');
        return;
      }
      setBusy('发送消息');
      await sendWithSelectedModel(selected, original, undefined, undefined, true);
    } catch (reason) {
      if (alive.current && retryContext.current.selectedId === sessionId) setIssue(managedError(reason));
    } finally {
      if (alive.current) setBusy('');
    }
  }
  function storeImageGrants(session: string, grants: ManagedImageGrant[]) {
    imageDraftVersion.current += 1;
    const next = { ...imageGrantsRef.current };
    if (grants.length) next[session] = grants;
    else delete next[session];
    imageGrantsRef.current = next;
    if (alive.current) setImageGrants(next);
  }
  function releaseImageGrants(session: string, grants: readonly ManagedImageGrant[]) {
    for (const grant of grants) void managedSessions.releaseImage(session, grant.id).catch(() => {});
  }
  async function prepareImages(sessionId: string, files?: File[]) {
    if (imageRequest.current) return false;
    const existing = imageGrantsRef.current[sessionId] ?? [];
    if (existing.length + (files?.length ?? 1) > maxComposerImages) {
      setAttachmentIssue('一条消息最多添加 4 张图片。');
      return false;
    }
    imageRequest.current = true;
    setImageBusy(true);
    setAttachmentIssue('');
    const grants: ManagedImageGrant[] = [];
    try {
      if (files) {
        for (const file of files) grants.push(await managedSessions.pasteImage(sessionId, file));
      } else {
        const grant = await managedSessions.selectImage(sessionId);
        if (grant) grants.push(grant);
      }
      if (grants.length) {
        const current = imageGrantsRef.current[sessionId] ?? [];
        storeImageGrants(sessionId, [...current, ...grants.filter(grant => !current.some(image => image.id === grant.id))]);
        if (!alive.current || (sidePane?.session.session_id ?? uiState.current?.selectedSessionId) !== sessionId) return true;
        const disclosure = draftInput.current?.form?.querySelector<HTMLDetailsElement>('.workspace-conversation-attachments');
        if (disclosure?.open) {
          disclosure.open = false;
          draftInput.current?.focus({ preventScroll: true });
        }
        return true;
      }
    } catch (reason) {
      if (alive.current && (sidePane?.session.session_id ?? uiState.current?.selectedSessionId) === sessionId) setAttachmentIssue(managedError(reason).message);
    } finally {
      imageRequest.current = false;
      if (alive.current) setImageBusy(false);
    }
    releaseImageGrants(sessionId, grants);
    return false;
  }
  function acceptImages(images: File[], source: 'paste' | 'drop') {
    const recipient = pendingExecutor ?? selected?.runtime_provider ?? provider;
    // Image input is a runtime capability, not an executor name. A fresh
    // session can only be preflighted for providers with a known image path;
    // existing sessions must use the capability reported by the runtime.
    const imageSupported = selected
      ? supportsNativeImageInput(recipient, capabilities?.supports_image_context)
      : supportsNativeImageInput(recipient, recipient === 'personal.codex');
    if (!imageSupported || pendingExecutor) {
      setAttachmentIssue(source === 'paste' ? '此会话不能粘贴图片。' : '此会话不能添加图片。');
      return;
    }
    if (busy || imageRequest.current || pendingDelivery || waitingForInput || (selected && (!historyReady || imageDraftBlocksSend))) {
      setAttachmentIssue('当前无法添加图片，请稍后再试。');
      return;
    }
    if (!images.length || images.some(image => !['image/png', 'image/jpeg'].includes(image.type))) {
      setAttachmentIssue(source === 'paste' ? '请选择 PNG 或 JPEG 图片粘贴。' : '请拖入 PNG 或 JPEG 图片。');
      return;
    }
    if (selectedImages.length + images.length > maxComposerImages) {
      setAttachmentIssue('一条消息最多添加 4 张图片。');
      return;
    }
    if (selected) void prepareImages(selected.session_id, images);
    else if (canCreate) void createFromComposer('paste', images);
  }
  function pasteImage(event: ClipboardEvent<HTMLTextAreaElement>) {
    const files = Array.from(event.clipboardData.files);
    if (files.length === 1 && isConversationDocument(files[0])) {
      event.preventDefault();
      void importDocument(files[0]);
      return;
    }
    const images = files.filter(file => file.type.startsWith('image/'));
    if (!images.length) return;
    event.preventDefault();
    acceptImages(images, 'paste');
  }
  async function importDocument(file: File) {
    if (retired || selectedDeleted || (!selectedId && !currentPath) || documentRead.current) return;
    const scope = currentFileDraft.current;
    const input = draftInput.current;
    const firstDraftId = conversationDraftKey(currentPath, draftRequestFor(currentPath));
    const isCurrent = () => alive.current && currentFileDraft.current === scope && draftInput.current === input;
    documentRead.current = true;
    setAttachmentIssue('');
    try {
      const excerpt = await readConversationDocument(file);
      if (!isCurrent()) return;
      const draft = selectedId ? uiState.current?.drafts[selectedId] : uiState.current?.firstDrafts?.[firstDraftId];
      const combined = retryDraft(draft ?? '', excerpt, true);
      if (combined.state !== 'ready') throw new Error('导入后超过 32000 字，请先缩短草稿。');
      if (selectedId) saveDraft(selectedId, combined.content);
      else saveFirstDraft(currentPath, combined.content);
      if (!flushDrafts()) throw new Error('暂时无法保存草稿。');
      input?.focus({ preventScroll: true });
    } catch (error) {
      if (isCurrent()) setAttachmentIssue(error instanceof Error ? error.message : '无法读取文档。');
    } finally {
      documentRead.current = false;
    }
  }
  const attachmentDrop = {
    onDragOver(event: React.DragEvent<HTMLElement>) {
      if (event.dataTransfer.types.includes('Files')) event.preventDefault();
    },
    onDrop(event: React.DragEvent<HTMLElement>) {
      if (!event.dataTransfer.types.includes('Files')) return;
      event.preventDefault();
      event.stopPropagation();
      const files = Array.from(event.dataTransfer.files);
      if (files.length === 1 && isConversationDocument(files[0])) void importDocument(files[0]);
      else acceptImages(files, 'drop');
    },
  };
  async function clearImage(image: ManagedImageGrant) {
    if (!selectedId || imageRequest.current) return;
    const session = selectedId;
    imageRequest.current = true;
    setImageBusy(true);
    setAttachmentIssue('');
    draftInput.current?.focus({ preventScroll: true });
    try {
      await managedSessions.releaseImage(session, image.id);
      storeImageGrants(session, (imageGrantsRef.current[session] ?? []).filter(other => other.id !== image.id));
    } catch (error) {
      if (alive.current && currentConversation.current === session) setAttachmentIssue(managedError(error).message);
    } finally {
      imageRequest.current = false;
      if (alive.current) setImageBusy(false);
    }
  }
  async function reconcilePending(request: Pending, restoreSteer = false) {
    if (busy || reconcilingRequests.current.has(request.request_id)
      || !readPending(projectId).some(item => item.request_id === request.request_id && !item.recovery)) return;
    reconcilingRequests.current.add(request.request_id);
    setBusy(restoreSteer ? '恢复追加' : '刷新发送状态'); setIssue(null);
    setMissingSteerRequest('');
    try {
      if (request.hostFirstSend) {
        const result = await managedSessions.firstSubmission(request.request_id, true);
        if (!applyFirstSubmission(result, request) && result.request_id === request.request_id
          && result.state === 'unknown' && alive.current) setUnresolvedCreate(request.request_id);
        return;
      }
      const result = await managedSessions.request(request.request_id, true);
      if ('session' in result) accepted(result, request);
      else if (result.admission && isInboxSubmission(request) && !['rejected', 'canceled'].includes(result.request.state)) accepted(result.admission, request);
      else if (result.request.request_id === request.request_id && ['rejected', 'canceled'].includes(result.request.state)) {
        keepForRecovery(request);
        if (alive.current) {
          if (request.operation === 'steer') focusComposerAfterSteer.current = true;
          setNotice(request.operation === 'steer' ? '追加未被接受，草稿已保留。请核对当前轮次。' : '请求未被接受，可以重新发送。');
        }
      } else if (alive.current) {
        if (request.operation === 'create' && result.request.state === 'indeterminate'
          && result.request.request_id === request.request_id) setUnresolvedCreate(request.request_id);
        setNotice(request.operation === 'create' ? '暂未查到原会话，草稿已保留。' : '投递结果仍待确认，消息未重新发送。');
      }
    } catch (reason) {
      const problem = managedError(reason);
      if (request.hostFirstSend && problem.detail === 'SESSION_REQUEST_NOT_FOUND') {
        if (alive.current) setUnresolvedCreate(request.request_id);
        return;
      }
      if (request.operation !== 'steer' || !request.session_id || !request.content?.trim()
        || !request.expected_turn_id || problem.detail !== 'SESSION_REQUEST_NOT_FOUND') {
        if (alive.current) setIssue(problem);
        return;
      }
      if (restoreSteer && readPending(projectId).some(item => item.request_id === request.request_id)) {
        try {
          const receipt = await managedSessions.steer(request.session_id, request.content, request.request_id, request.expected_turn_id);
          accepted(receipt, request);
        } catch (error) { await showRequestFailure(request, error); }
      } else if (alive.current) {
        setMissingSteerRequest(request.request_id);
        setNotice('');
      }
    }
    finally {
      reconcilingRequests.current.delete(request.request_id);
      if (alive.current) setBusy('');
    }
  }
  function applySwitchReceipt(session: string, receipt: ExecutorSwitchRecovery) {
    const saved = readPending(projectId).find(item => item.request_id === receipt.request_id && item.session_id === session && !item.recovery);
    if (saved && (receipt.state === 'queued' || receipt.state === 'checking') && receipt.admission) {
      const admission = receipt.admission;
      setSubmittedMessages(current => current.map(message => message.session === session && message.request === receipt.request_id
        ? { ...message, providerRequest: admission.provider_request_id, turn: admission.turn_id } : message));
    }
    if (saved && receipt.state === 'admitted' && receipt.admission) accepted(receipt.admission, saved);
    if (saved && (receipt.state === 'not_delivered' || receipt.state === 'create_rejected')) {
      setSubmittedMessages(current => current.filter(message => message.request !== saved.request_id));
      if (saved.stoppedWaiting) clearPending(saved);
      else keepForRecovery({ ...saved, switchFailure: receipt.state, switchTargetActive: receipt.target_active }, false);
    }
    if (alive.current && currentConversation.current === session) {
      setSwitchRecovery({ session, receipt });
      if (receipt.state === 'admitted' || receipt.state === 'not_delivered' || receipt.state === 'create_rejected' || receipt.state === 'creation_found') {
        setOpenSwitchRecovery(undefined);
        conversationWake.current?.();
      }
    }
  }

  async function checkSwitchReceipt(session: string, request: string, reconcile: boolean) {
    if (reconcilingRequests.current.has(request)) return;
    reconcilingRequests.current.add(request);
    try {
      const result = await managedSessions.executorSwitchReceipt(session, request, reconcile);
      if (result.request_id === request && alive.current) applySwitchReceipt(session, result);
      return result;
    } finally {
      reconcilingRequests.current.delete(request);
    }
  }

  useEffect(() => {
    if (!selectedId || !switchRequestForView || transportRequest?.request_id === switchRequestForView || !active || busy) return;
    const session = selectedId;
    const request = switchRequestForView;
    let disposed = false;
    let triedRecovery = false;
    const stop = watchReceipts([350, 800, 1500, 2500, 4000, 7000], async () => {
      try {
        let result = await checkSwitchReceipt(session, request, false);
        if (disposed) return true;
        const state = result?.state;
        if (state === 'not_tracked' && !firstSwitchRequest) {
          // A missing receipt after a transport timeout does not settle delivery.
          const durable = await managedSessions.request(request);
          const saved = readPending(projectId).find(item => item.request_id === request && item.session_id === session && !item.recovery);
          if (!disposed && saved && 'request' in durable && durable.request.request_id === request) {
            if (['rejected', 'canceled'].includes(durable.request.state)) {
              keepForRecovery(saved);
              return true;
            }
            if (durable.request.state === 'accepted' && durable.admission && accepted(durable.admission, saved)) return true;
          }
        }
        if (state === 'check_creation' || state === 'create_rejected' || state === 'not_delivered'
          || (!triedRecovery && (state === 'delivery_unknown' || state === 'outcome_unknown'))) {
          triedRecovery = true;
          result = await checkSwitchReceipt(session, request, true);
        }
        if (['admitted', 'not_delivered', 'create_rejected', 'creation_found'].includes(result?.state ?? '')) return true;
      } catch { /* Keep the original request available if reconciliation cannot read its receipt. */ }
    });
    return () => { disposed = true; stop(); };
  }, [selectedId, firstSwitchRequest, switchRequestForView, transportRequest?.request_id, active, busy, projectId]);

  const automaticReceipt = selectedId
    ? uncheckedDelivery && !uncheckedDelivery.switchSubmission && firstSwitchRequest !== uncheckedDelivery.request_id ? uncheckedDelivery : !selectedDeleted ? pendingSideChat : undefined
    : pendingCreate?.request_id !== transportRequest?.request_id ? pendingCreate : undefined;
  useEffect(() => {
    if (!automaticReceipt || !active || busy) return;
    const request = automaticReceipt;
    let disposed = false;
    const stop = watchReceipts([500, 1500, 3500, 7000], async attempt => {
      if (disposed || !readPending(projectId).some(item => item.request_id === request.request_id && !item.recovery)) return true;
      if (reconcilingRequests.current.has(request.request_id)) return false;
      reconcilingRequests.current.add(request.request_id);
      try {
        if (request.operation === 'side-chat') {
          // Only recover the existing receipt. Unlike manual recovery, never submit a missing request.
          const result = await managedSessions.request(request.request_id, true);
          if (disposed || !alive.current) return true;
          if ('session' in result) {
            acceptChildConversation(result, request);
            return true;
          }
          if (result.request.request_id === request.request_id && ['rejected', 'canceled'].includes(result.request.state)) {
            clearPending(request);
            setNotice('侧会话未创建，可以再试。');
            return true;
          }
          return false;
        }
        if (request.hostFirstSend) {
          let result = await managedSessions.firstSubmission(request.request_id);
          if (!disposed && result.state === 'unknown' && attempt >= 3
            && lastAutomaticRecovery.current !== request.request_id) {
            lastAutomaticRecovery.current = request.request_id;
            result = await managedSessions.firstSubmission(request.request_id, true);
          }
          if (!disposed && result.state === 'unknown'
            && lastAutomaticRecovery.current === request.request_id) setUnresolvedCreate(request.request_id);
          if (!disposed && applyFirstSubmission(result, request)) return true;
          return false;
        }
        let result = await managedSessions.request(request.request_id);
        if (disposed) return true;
        if (!('session' in result) && result.request.request_id === request.request_id
          && (request.operation === 'create' || request.operation === 'send')
          && ['external_created', 'indeterminate'].includes(result.request.state) && attempt >= 3
          && lastAutomaticRecovery.current !== request.request_id) {
          lastAutomaticRecovery.current = request.request_id;
          result = await managedSessions.request(request.request_id, true);
        }
        if (disposed) return true;
        if (request.operation === 'create' && !('session' in result) && result.request.state === 'indeterminate'
          && lastAutomaticRecovery.current === request.request_id) setUnresolvedCreate(request.request_id);
        if ('session' in result) { if (accepted(result, request)) return true; }
        else if (result.request.request_id === request.request_id) {
          if (result.admission && isInboxSubmission(request) && !['rejected', 'canceled'].includes(result.request.state)) {
            if (accepted(result.admission, request)) return true;
          } else if (result.request.state === 'accepted' && (request.operation === 'create' || request.operation === 'steer')) {
            const receipt = receiptFromLedger(result.request.payload);
            if (receipt && accepted(receipt, request)) return true;
          } else if (['rejected', 'canceled'].includes(result.request.state)) {
            keepForRecovery(request);
            return true;
          }
        }
      } catch { /* A missing or unreachable receipt provides no evidence of non-delivery. */ }
      finally { reconcilingRequests.current.delete(request.request_id); }
    });
    return () => { disposed = true; stop(); };
  }, [automaticReceipt?.request_id, active, busy, projectId]);
  function stopWaitingForCreate(request: Pending) {
    const legacyCreate = request.operation === 'create' && !request.hostFirstSend;
    if (busy || (unresolvedCreate !== request.request_id && !legacyCreate)) return;
    keepForRecovery(request, false);
    setUnresolvedCreate(undefined);
    setIssue(null);
    setNotice('可以继续编辑草稿。');
    requestAnimationFrame(() => draftInput.current?.focus({ preventScroll: true }));
  }
  async function reconnect() {
    if (!selected || selected.runtime_provider === 'himind.builtin' || busy) return;
    setBusy('重新连接'); setIssue(null); setNotice('');
    flushReading();
    try {
      const { reconciliation } = await managedSessions.reconcile(selected.session_id);
      if (alive.current) {
        setRefresh(value => value + 1);
        setNotice(reconciliation?.native_session_verified && nativeOutcomeUnknown
          ? '原会话可继续。中断轮次的结果仍未知。' : '已刷新会话状态');
      }
    } catch (reason) { if (alive.current) setIssue(managedError(reason)); }
    finally { if (alive.current) setBusy(''); }
  }
  async function deleteUnresolvedConversation(session: string) {
    if (busy || currentConversation.current !== session || !flushDrafts()) return;
    setBusy('移到已删除');
    setRecoveryDeleteError(undefined);
    try {
      await managedSessions.deleteUnresolved(session);
      if (!alive.current) return;
      setReload(value => value + 1);
      setConfirmRecoveryDelete(undefined);
      if (currentConversation.current !== session) return;
      flushReading();
      setSelected(null);
      updateUiState(state => ({ ...state, selectedSessionId: null }));
      setNotice('已移到「已删除」。原请求和草稿仍可恢复。');
    } catch (reason) {
      if (alive.current && currentConversation.current === session) {
        setConfirmRecoveryDelete(undefined);
        setRecoveryDeleteError({ session, code: managedError(reason).detail ?? String(reason) });
        setRefresh(value => value + 1);
      }
    } finally { if (alive.current) setBusy(''); }
  }
  async function locateWorkspaceWriter(session: string) {
    try {
      const owner = await managedSessions.workspaceWriter(session);
      if (!alive.current || currentConversation.current !== session) return;
      switch (owner.state) {
        case 'conversation':
          setIssue(null);
          if (owner.session.session_id === session) setNotice('此对话正在占用工作区。');
          else openHistorySession({ session: owner.session });
          return;
        case 'mission':
          if (onOpenMission) { onOpenMission(owner.mission_id); return; }
          setNotice(`占用任务 · ${owner.title}`);
          return;
        case 'free':
          setIssue(null);
          setNotice('工作区写入占用已解除。');
          return;
        default:
          setNotice('工作区仍被占用，暂时无法定位占用来源。');
      }
    } catch (reason) {
      if (alive.current && currentConversation.current === session) setIssue(managedError(reason));
    }
  }
  async function stop() {
    if (!selected || busy || !view.activeTurn || stoppingCodexTurn) return;
    setBusy('停止会话'); setIssue(null);
    const turn = view.activeTurn;
    try {
      await managedSessions.interrupt(selected.session_id, selected.runtime_provider === 'himind.builtin' ? undefined : turn);
      if (alive.current) {
        setStopRequestedTurn({ session: selected.session_id, turn });
        setNotice('停止请求已接受，正在等待执行器确认。');
      }
    } catch (reason) { if (alive.current) setIssue(managedError(reason)); }
    finally { if (alive.current) setBusy(''); }
  }
  async function moreSessions() {
    if (!catalog?.next_cursor || busy) return;
    setBusy('读取会话');
    const version = catalogVersion.current;
    try {
      const result = await managedSessions.list({ project_id: projectId, include_children: includeChildren, cursor: catalog.next_cursor, query, ...(deleted ? { deleted: true } : { archived }) });
      const page = { ...result, sessions: result.sessions.filter(item => item.runtime_provider !== 'himind.builtin') };
      if (alive.current && version === catalogVersion.current) setCatalog(current => current ? appendCatalog(current, page) : page);
    } catch (reason) { if (alive.current) setIssue(managedError(reason)); }
    finally { if (alive.current) setBusy(''); }
  }
  function selectSession(session: ManagedSession) {
    targetSelectionHandled.current = true;
    flushReading();
    setCreateSettings(false);
    setSettingsSession('');
    currentConversation.current = session.session_id;
    setSelected(session);
    updateUiState(state => ({ ...state, selectedSessionId: session.session_id }));
    setIssue(null);
    setNotice('');
  }
  function openHistorySession(selection: ConversationSelection) {
    sharedSidebar?.activate();
    const { session } = selection;
    if (projectNavigation && (session.project_id || '') !== projectId) {
      flushReading();
      projectNavigation.onSelect(session.project_id || '', selection);
      return false;
    }
    setOpenedSelection(selection);
    selectSession(session);
    setAttentionVisit(selection.fromAttention ? selection : undefined);
    return true;
  }
  function acceptChildConversation(receipt: { session: ManagedSession; request_id: string }, request: Pending) {
    const child = receipt.session;
    if (receipt.request_id !== request.request_id || child.session_id === request.session_id
      || child.project_id !== projectId || child.runtime_provider !== 'personal.codex'
      || conversationPathKey(child.workspace_ref) !== conversationPathKey(request.workspace_root)) {
      throw new Error('SESSION_SIDE_CHAT_INVALID');
    }
    if (!clearPending(request) || !alive.current) return;
    setReload(value => value + 1);
    if (uiState.current?.selectedSessionId !== request.session_id) return;
    if (request.operation === 'side-chat') openSidePane(child);
    else {
      selectSession(child);
      focusComposerAfterCreate.current = true;
    }
    setNotice(request.operation === 'native-fork' ? '已打开新对话。' : '已创建侧会话。');
  }
  async function createOrCheckChildConversation(check?: Pending, branchTurn?: string) {
    if (!selected || busy) return;
    const request: Pending = check ?? {
      request_id: crypto.randomUUID(), operation: branchTurn ? 'native-fork' : 'side-chat', session_id: selected.session_id,
      workspace_root: selected.workspace_ref ?? undefined, ...(branchTurn ? { expected_turn_id: branchTurn } : {}),
    };
    const label = request.operation === 'native-fork' ? '对话分支' : '侧会话';
    const submit = () => request.expected_turn_id
      ? managedSessions.forkConversation(selected.session_id, request.request_id, request.expected_turn_id)
      : managedSessions.createSideChat(selected.session_id, request.request_id);
    setBusy((check ? '核对' : '创建') + label);
    setIssue(null);
    try {
      if (check) {
        const result = await managedSessions.request(request.request_id, true).catch(reason => {
          if (managedError(reason).detail !== 'SESSION_REQUEST_NOT_FOUND') throw reason;
          return submit();
        });
        if ('session' in result) acceptChildConversation(result, request);
        else if (result.request.request_id === request.request_id && result.request.state === 'rejected') {
          clearPending(request);
          setNotice(label + '未创建，可以再试。');
        } else setNotice(label + '创建结果待核对。');
      } else if (stagePending(request)) {
        acceptChildConversation(await submit(), request);
      }
    } catch (reason) {
      if (!alive.current) return;
      const problem = managedError(reason);
      if (['SESSION_SIDE_CHAT_PREFLIGHT', 'SESSION_SIDE_CHAT_UNAVAILABLE', 'SESSION_FORK_TURN_UNAVAILABLE', 'CODEX_AUTH_REQUIRED']
        .includes(problem.detail)) clearPending(request);
      if (!check && request.operation === 'side-chat' && problem.detail.startsWith('SESSION_SIDE_CHAT_UNCERTAIN')) return;
      setIssue(problem);
    } finally { if (alive.current) setBusy(''); }
  }
  const [reviewTarget, setReviewTarget] = useState<ManagedEvent>();
  const [missionSource, setMissionSource] = useState<string>();
  useEffect(() => { if (!active || missionSource && selectedId !== missionSource) setMissionSource(undefined); }, [active, selectedId, missionSource]);
  async function bringReview(id: string, text: string) {
    if (!selected || busy || !selected.workspace_ref || selected.project_id !== projectId) return;
    const source = selected;
    setBusy('读取来源会话');
    try {
      const target = await managedSessions.get(id);
      if (!alive.current || currentConversation.current !== source.session_id) return;
      if (target.deleted || target.session.session_id !== id || target.session.project_id !== projectId
        || conversationPathKey(target.session.workspace_ref) !== conversationPathKey(source.workspace_ref)) throw new Error('来源会话已变化');
      const issue = stageConversationDraft(target.session, text, true);
      if (issue) setNotice(issue);
    } catch { setNotice('无法核对来源会话，未修改草稿。'); }
    finally { if (alive.current) setBusy(''); }
  }
  async function openRelatedConversation(id: string, reply?: ManagedEvent) {
    if (!selected || busy) return;
    const origin = selected.session_id;
    setBusy(reply ? '读取侧会话回复' : '打开会话');
    setIssue(null);
    try {
      const target = await managedSessions.get(id);
      if (!alive.current || uiState.current?.selectedSessionId !== origin) return;
      if (target.deleted || target.session.session_id !== id || target.session.project_id !== projectId
        || conversationPathKey(target.session.workspace_ref) !== conversationPathKey(selected.workspace_ref)) {
        throw new Error('SESSION_SIDE_CHAT_INVALID');
      }
      if (reply) {
        const result = await managedSessions.sideChatResult(origin, reply.sequence);
        if (!alive.current || uiState.current?.selectedSessionId !== origin) return;
        if (result.source_session_id !== id) throw new Error('SESSION_SIDE_CHAT_INVALID');
        const quoted = result.content.split('\n').map(line => '> ' + line).join('\n');
        const error = stageConversationDraft(target.session, '侧会话结果\n' + quoted, true);
        if (error) setIssue({ message: error, detail: '' });
        return;
      }
      if (sideChat?.children.some(child => child.session_id === id) && target.side_chat?.source_session_id === origin) {
        openSidePane(target.session);
        return;
      }
      setOpenedSelection({ session: target.session });
      selectSession(target.session);
      requestAnimationFrame(() => panel.current?.querySelector<HTMLElement>('[data-conversation-entry]')?.focus({ preventScroll: true }));
    } catch (reason) { if (alive.current) setIssue(managedError(reason)); }
    finally { if (alive.current) setBusy(''); }
  }
  function openSidePane(session: ManagedSession) {
    reviewOrigin.current = document.activeElement instanceof HTMLButtonElement ? document.activeElement : reviewToggle.current;
    setSideSessions(known => ({ ...known, [session.session_id]: session }));
    setWorkspace(activateWorkspaceTab({ ...workspace, open: true }, `side-chat:${session.session_id}`));
    requestAnimationFrame(() => document.getElementById(reviewId)?.querySelector<HTMLElement>('[role="tab"][aria-selected="true"]')?.focus());
  }
  async function bringSideReply(sessionId: string, sequence: number) {
    if (!selected || !sideSessions[sessionId]) return;
    const source = selected;
    try {
      const result = await managedSessions.sideChatResult(sessionId, sequence);
      if (!alive.current || uiState.current?.selectedSessionId !== source.session_id) return;
      if (result.source_session_id !== source.session_id) throw new Error('SESSION_SIDE_CHAT_INVALID');
      const quoted = result.content.split('\n').map(line => '> ' + line).join('\n');
      if (reviewOpen && !reviewDocked) closeReview();
      const error = stageConversationDraft(source, '侧会话结果\n' + quoted, true);
      if (error) setIssue({ message: error, detail: '' });
    } catch (reason) { if (alive.current) setIssue(managedError(reason)); }
  }
  function resetReadingAfterRevert(id: string) {
    pendingReading.current = null;
    if (newTurnAnchor.current?.session === id) newTurnAnchor.current = undefined;
    setAnchoredAboveLatest(false);
    updateUiState(state => ({ ...state, reading: { ...state.reading, [id]: { top: 0, follow: true } } }));
  }
  async function applyRevert(checkId?: string) {
    if (!selected || busy || (!checkId && !revertTurn)) return;
    const id = selected.session_id;
    const request: Pending = pendingLocalRevert ?? {
      request_id: checkId ?? crypto.randomUUID(), operation: 'native-revert',
      session_id: id, expected_turn_id: revertTurn, content: revertEdit,
    };
    setRevertTurn('');
    setRevertEdit(undefined);
    setBusy(checkId ? '刷新对话' : '正在撤回消息');
    setIssue(null);
    try {
      if (!checkId && !stagePending(request)) return;
      const receipt = await managedSessions.revertConversation(id, request.request_id, checkId ? undefined : revertTurn);
      if (receipt.session_id !== id || receipt.request_id !== request.request_id) throw new Error('SESSION_REVERT_OUTCOME_UNCERTAIN');
      if (request.content) {
        const current = uiState.current?.drafts[id];
        const next = retryDraft(current ?? '', request.content, true);
        if (next.state === 'ready') saveDraft(id, next.content);
        else if (next.state === 'too_long') {
          setNotice('历史已回滚。草稿过长，请先缩短草稿再核对编辑内容。');
          return;
        }
      }
      clearPending(request);
      if (alive.current && uiState.current?.selectedSessionId === id) {
        resetReadingAfterRevert(id);
        setRefresh(value => value + 1);
        setNotice(request.content ? '已撤回后续消息。编辑后可重新发送。' : '已撤回这一轮及之后的消息。');
        if (request.content) requestAnimationFrame(() => draftInput.current?.focus());
      }
    } catch (reason) {
      const problem = managedError(reason);
      if (['CODEX_AUTH_REQUIRED', 'SESSION_REQUEST_NOT_FOUND', 'SESSION_REVERT_BUSY', 'SESSION_REVERT_BOUNDARY_CHANGED',
        'SESSION_REVERT_PREFLIGHT_FAILED', 'SESSION_REVERT_HISTORY_LIMIT', 'SESSION_REVERT_UNAVAILABLE', 'SESSION_REVERT_REJECTED']
        .includes(problem.detail)) {
        clearPending(request);
        if (alive.current) setRefresh(value => value + 1);
      }
      if (alive.current) setIssue(problem);
    } finally { if (alive.current) setBusy(''); }
  }
  function openRowMenu(selection: ConversationSelection, trigger: HTMLElement, point?: { x: number; y: number }, scope: SessionMenu['scope'] = 'history') {
    if (busy) return;
    if (scope === 'history') sharedSidebar?.activate(true);
    if (rowMenu?.trigger === trigger && !point) { setRowMenu(null); return; }
    setHeaderPanel(undefined);
    const rect = trigger.getBoundingClientRect();
    setRowMenu({ ...selection, trigger, scope, x: point?.x ?? (scope === 'actions' ? rect.right : rect.left), y: point?.y ?? rect.bottom });
  }
  function focusSessionAction(trigger = actionOrigin.current) {
    requestAnimationFrame(() => {
      if (trigger?.isConnected && trigger.getClientRects().length) trigger.focus({ preventScroll: true });
      else listToggle.current?.focus({ preventScroll: true });
    });
  }
  function renameFromSelection(selection: ConversationSelection, trigger: HTMLElement) {
    if (busy) return;
    actionOrigin.current = trigger;
    if (selection.session.session_id === selectedId && !historyView && !sidePane) {
      setInlineTitle({ id: selection.session.session_id, initial: sessionTitle });
    } else {
      setRename(selection.summary?.title || '');
      setRowDialog({ ...selection, kind: 'rename', trigger });
    }
  }
  useLayoutEffect(() => {
    const request = pinFocus.current;
    if (!request || (projectNavigation ? directory.loading : loading)) return;
    const summary = (projectNavigation ? directory.catalog : catalog)?.summaries[request.sessionId];
    if (summary && Boolean(summary.pinned) !== request.pinned) {
      if (catalogIssue || directory.failed) pinFocus.current = null;
      return;
    }
    pinFocus.current = null;
    if (!showList || (document.activeElement !== document.body && document.activeElement !== request.trigger)) return;
    const rows = document.getElementById(listId)?.querySelectorAll<HTMLButtonElement>(`[data-session-row="${CSS.escape(request.sessionId)}"]`);
    const row = [...(rows ?? [])].find(item => item.getClientRects().length) ?? rows?.[0];
    const collapsedSection = row?.closest('details:not([open])');
    const target = collapsedSection ? collapsedSection.querySelector('summary') : row ?? historySearch.current;
    target?.focus({ preventScroll: true });
  }, [catalog, catalogIssue, listId, loading, showList, projectNavigation, directory.catalog, directory.failed, directory.loading]);
  useLayoutEffect(() => {
    if (!rowMenu || !active) return;
    const menu = rowMenuElement.current;
    const body = menu?.parentElement;
    if (!menu || !body) return;
    const metrics = menu.getBoundingClientRect();
    const bounds = sharedSidebar ? { left: 0, top: 0, width: window.innerWidth, height: window.innerHeight } : body.getBoundingClientRect();
    const left = rowMenu.x - bounds.left - (rowMenu.scope === 'actions' ? metrics.width : 0);
    menu.style.left = `${Math.max(8, Math.min(left, bounds.width - metrics.width - 8))}px`;
    menu.style.top = `${Math.max(8, Math.min(rowMenu.y - bounds.top, bounds.height - metrics.height - 8))}px`;
    menu.querySelector<HTMLElement>('button:not(:disabled)')?.focus({ preventScroll: true });
    const dismiss = () => setRowMenu(null);
    const historyRows = rowMenu.trigger.closest('.conversation-history-rows');
    historyRows?.addEventListener('scroll', dismiss);
    const pointer = (event: PointerEvent) => {
      if (event.target instanceof Node && !menu.contains(event.target) && !rowMenu.trigger.contains(event.target)) dismiss();
    };
    document.addEventListener('pointerdown', pointer, true);
    window.addEventListener('resize', dismiss);
    return () => {
      document.removeEventListener('pointerdown', pointer, true);
      window.removeEventListener('resize', dismiss);
      historyRows?.removeEventListener('scroll', dismiss);
    };
  }, [rowMenu, showList, active]);
  function closeHandoff() {
    setHandoffSource('');
    setHandoffCompaction(false);
    setHandoffBoundary(undefined);
    focusSessionAction();
  }
  function handoffAtTurn(turn: string) {
    const completed = selectedEvents.find(row => row.event.turn_id === turn && row.event.event_type === 'turn.completed');
    if (!selectedId || !completed) return;
    setHandoffCompaction(false);
    setHandoffBoundary({ turn, sequence: completed.sequence });
    setHandoffSource(selectedId);
  }
  function stageNewHandoff(text: string, appendExisting: boolean) {
    const workspace = selected?.workspace_ref;
    if (!workspace || !selected || !paths.some(item => conversationPathKey(item.path) === conversationPathKey(workspace))) {
      return '无法确认新对话的工作区。';
    }
    const draftKey = conversationDraftKey(workspace);
    if (busy) return '请等待当前会话操作结束。';
    if (!flushDrafts()) return '暂时无法保存草稿，请检查本机存储后重试。';
    // openDraft clears the incoming work-item request. Stage into its ordinary
    // workspace draft, leaving the original work-item draft with its owner.
    const previous = uiState.current.firstDrafts?.[draftKey] ?? '';
    if (previous && !appendExisting) return '已有新对话草稿。请选择追加摘要。';
    const draft = !previous ? text : previous === text || previous.endsWith(`\n\n${text}`) ? previous : `${previous}\n\n${text}`;
    if (draft.length > 32_000) return '合并后超过 32000 字，请缩短现有新对话草稿。';
    saveDraftText('firstDrafts', draftKey, draft);
    if (!flushDrafts()) return '交接草稿未写入，请检查本机存储后重试。';
    setProvider(selected.runtime_provider);
    closeHandoff();
    openDraft();
  }
  function stageHandoff(target: ManagedSession, text: string): string | undefined {
    if (selected?.project_id !== projectId || target.runtime_provider === 'himind.builtin' || target.project_id !== projectId || handoffSource !== selectedId || target.session_id === selectedId || text.length > 32_000) {
      return '无法把交接草稿放入此对话。';
    }
    if (readPending(projectId).some(request => !request.recovery && request.session_id === target.session_id
      && ['send', 'steer', 'acp-command'].includes(request.operation))) return '目标会话有投递待核对。';
    return stageConversationDraft(target, text, false);
  }
  function stageConversationDraft(target: ManagedSession, text: string, append: boolean): string | undefined {
    if (!flushDrafts()) return '无法保存现有草稿，请检查本机存储后再试。';
    flushReading();
    const current = readManagedConversationUiState(projectId);
    const previous = current.drafts[target.session_id];
    if (previous && !append) return '目标已有草稿，请选择其他会话或先处理该草稿。';
    const content = previous ? previous + '\n\n' + text : text;
    if (content.length > 32_000) return '合并后超过 32000 字，请缩短来源草稿后再试。';
    const next = { ...current, selectedSessionId: target.session_id, drafts: { ...current.drafts, [target.session_id]: content } };
    try { writeManagedConversationUiState(projectId, next); }
    catch { return '无法保存目标草稿，请检查本机存储后再试。'; }
    uiState.current = next;
    publishLocalChange(next);
    setDrafts(next.drafts);
    setDraftFiles(next.draftFiles ?? {});
    setDraftSkills(next.draftSkills ?? {});
    setFileGrant(null);
    setHandoffSource('');
    setIssue(null);
    setOpenedSelection({ session: target });
    setSelected(target);
    if (!historyCanDock) setCompactHistoryOpen(false);
    if (archived || deleted || search || query) { setArchived(false); setDeleted(false); setSearch(''); setQuery(''); }
    setNotice(append ? '已加入来源草稿，确认后可发送。' : '已放入目标草稿，确认后可发送。');
    requestAnimationFrame(() => draftInput.current?.focus());
  }
  async function organize(session: ManagedSession, patch: { title?: string; pinned?: boolean; archived?: boolean; deleted?: boolean }, inline = false) {
    if (busy) return;
    const id = session.session_id;
    setBusy('保存会话'); setIssue(null); setNotice('');
    try {
      if (patch.deleted === true) {
        const latest = await managedSessions.get(id);
        const scope = session.project_id ?? (projectNavigation ? '' : projectId);
        const local = readManagedConversationUiState(scope);
        const hasDraft = [local.drafts, local.draftFiles, local.draftSkills, local.draftDiffComments, local.draftWebComments]
          .some(drafts => Boolean(drafts?.[id]));
        if (latest.session.session_id !== id || latest.turn_state?.active_turn || latest.pending_input?.length
          || latest.turn_state?.outcome_detail === 'unknown' || latest.executor_switch?.pending || hasDraft
          || latest.inbox?.items.some(row => !['failed', 'canceled', 'completed'].includes(row.state))
          || awaitingStart?.session === id || readPending(scope).some(row => row.operation !== 'create' && (!row.session_id || row.session_id === id))) {
          setIssue({ message: '请先处理此对话的运行、待核对消息或草稿。' });
          return;
        }
      }
      await managedSessions.update(id, patch);
      if (!alive.current) return;
      flushReading();
      if (patch.title !== undefined) {
        const updatedTitle = patch.title || null;
        setOpenedSelection(current => current?.session.session_id === id && current.summary
          ? { ...current, summary: { ...current.summary, title: updatedTitle } } : current);
      }
      setRowDialog(null);
      if (patch.archived !== undefined || patch.deleted !== undefined) { setSearch(''); setQuery(''); }
      if (id === selectedId && (patch.deleted === true || patch.archived === true)) {
        setSelected(null);
        updateUiState(state => ({ ...state, selectedSessionId: null }));
      }
      if (patch.deleted === false) {
        setDeleted(false);
        setArchived(false);
        setRefresh(value => value + 1);
      }
      if (!inline) setNotice(patch.deleted === true ? '已删除对话，可在已删除中恢复。' : patch.deleted === false || patch.archived === false ? '会话已恢复'
        : patch.archived === true ? '会话已归档，可在已归档中恢复。' : '会话已保存');
      if (patch.pinned !== undefined) pinFocus.current = { sessionId: id, pinned: patch.pinned, trigger: actionOrigin.current };
      else if (!inline) focusSessionAction();
      setReload(value => value + 1);
    } catch (reason) { if (alive.current) setIssue(managedError(reason)); }
    finally { if (alive.current) setBusy(''); }
  }
  function revealTranscriptRow(row: HTMLElement, container: HTMLElement) {
    for (let ancestor = row.parentElement; ancestor && ancestor !== container; ancestor = ancestor.parentElement) {
      if (ancestor instanceof HTMLDetailsElement) ancestor.open = true;
    }
  }
  function captureReading(): ConversationReadingPosition | null {
    const element = log.current;
    if (!element) return null;
    const revision = displayedRevision.current?.session === selectedId ? displayedRevision.current?.revision : undefined;
    const rect = element.getBoundingClientRect();
    for (const row of element.querySelectorAll<HTMLElement>('[data-sequence]')) {
      const bounds = row.getBoundingClientRect();
      if (bounds.height > 0 && bounds.bottom > rect.top && bounds.top < rect.bottom) {
        return { top: element.scrollTop, follow: follow.current, revision,
          anchor: Number(row.dataset.sequence), offset: bounds.top - rect.top };
      }
    }
    return { top: element.scrollTop, follow: follow.current, revision };
  }
  async function earlierMessages() {
    const first = selectedEvents[0];
    if (!selectedId || !first || first.sequence <= 1 || historyBusy) return;
    const version = historyVersion.current;
    newTurnAnchor.current = undefined;
    setAnchoredAboveLatest(false);
    historyMode.current.past = true; follow.current = false;
    setBrowsingHistory(true); previewStore.publish(null); setHistoryBusy(true); setIssue(null);
    try {
      const result = await managedSessions.events(selectedId, `${selectedId}:${first.sequence}`, 'before');
      if (!alive.current || version !== historyVersion.current) return;
      const reading = captureReading();
      readingRestore.current = reading ? { ...reading, follow: false } : null;
      setEvents(current => boundedManagedEvents(current, result.events, 'older'));
      observeTurn(selectedId, result.turn_state);
    } catch (reason) { if (alive.current && version === historyVersion.current) setIssue(managedError(reason)); }
    finally { if (alive.current && version === historyVersion.current) setHistoryBusy(false); }
  }
  function closeFind() {
    setFindSession('');
    setFindTarget(undefined);
    findRequest.current += 1;
    if (findOrigin.current?.isConnected) findOrigin.current.focus({ preventScroll: true });
  }
  async function locateMessage(sequence: number, eventType?: 'tool.started' | 'host.workflow_artifact', focus = false) {
    if (!selectedId) return;
    const operation = ++findRequest.current;
    const version = historyVersion.current;
    const session = selectedId;
    try {
      const result = await managedSessions.events(session, `${session}:${sequence - 1}`);
      if (!alive.current || version !== historyVersion.current || operation !== findRequest.current) return;
      if (!result.events.some(row => row.sequence === sequence && (eventType === 'host.workflow_artifact'
        ? workflowArtifactFor(row)
        : eventType === 'tool.started' ? row.event.event_type === eventType
          : ['message.user', 'message.assistant'].includes(row.event.event_type)))) {
        setNotice('该消息已不在可见历史中。');
        return;
      }
      if ((result.history_revision ?? 0) !== (scopedStatus?.history_revision ?? 0) || !selectedEvents.some(row => row.sequence === sequence)) {
        historyMode.current.past = true;
        setBrowsingHistory(true);
        previewStore.publish(null);
        setEvents(result.events);
        observeTurn(session, result.turn_state);
      }
      follow.current = false;
      newTurnAnchor.current = undefined;
      setAnchoredAboveLatest(false);
      setBrowsingHistory(true);
      setFindTarget({ session, sequence, focus });
      setReadingSequence(sequence);
    } catch (reason) {
      if (alive.current && version === historyVersion.current && operation === findRequest.current) setIssue(managedError(reason));
    }
  }
  async function downloadConversation(session: ManagedSession, format: 'md' | 'json') {
    if (exportInProgress.current) return;
    exportInProgress.current = true;
    setIssue(null);
    try {
      const initial = await managedSessions.get(session.session_id);
      if (initial.deleted || initial.session.project_id !== session.project_id || initial.session.session_id !== session.session_id) {
        throw new Error('SESSION_NOT_FOUND');
      }
      const head = initial.turn_state?.as_of_sequence;
      if (head === undefined) throw new Error('SESSION_EXPORT_HISTORY_UNAVAILABLE');
      const revision = initial.history_revision ?? 0;
      const messages: Array<{
        sequence: number;
        turn_id: string | undefined;
        runtime_provider: string | undefined;
        role: 'user' | 'assistant';
        content: string;
        observed_at: string;
        image_count?: number;
      }> = [];
      let cursor: string | undefined;
      let size = 0;
      for (;;) {
        const page = await managedSessions.events(session.session_id, cursor);
        if (!alive.current) return;
        if ((page.history_revision ?? 0) !== revision) throw new Error('SESSION_MESSAGE_HISTORY_CHANGED');
        for (const row of page.events) {
          if (row.session_id !== session.session_id) throw new Error('SESSION_NOT_FOUND');
          if (row.sequence > head) break;
          const { event_type, payload } = row.event;
          if (event_type !== 'message.user' && event_type !== 'message.assistant') continue;
          const content = payload.content ?? '';
          size += content.length;
          if (size > 8_000_000 || messages.length >= 10_000) throw new Error('SESSION_EXPORT_TOO_LARGE');
          messages.push({
            sequence: row.sequence,
            turn_id: row.event.turn_id ?? undefined,
            runtime_provider: row.event.runtime_provider,
            role: event_type === 'message.user' ? 'user' : 'assistant',
            content,
            observed_at: row.observed_at,
            ...(payload.image_count ? { image_count: payload.image_count } : {}),
          });
        }
        if (!page.has_more || (page.events[page.events.length - 1]?.sequence ?? 0) >= head) break;
        if (cursor === page.cursor) throw new Error('SESSION_EXPORT_HISTORY_UNAVAILABLE');
        cursor = page.cursor;
      }
      const current = await managedSessions.get(session.session_id);
      if (current.deleted || current.session.session_id !== session.session_id
        || current.session.project_id !== session.project_id || (current.history_revision ?? 0) !== revision) {
        throw new Error('SESSION_MESSAGE_HISTORY_CHANGED');
      }
      if (!alive.current) return;
      const data = format === 'json'
        ? JSON.stringify({ session_id: session.session_id, history_revision: revision, through: head, messages }, null, 2)
        : [`# 对话 ${session.session_id}`, ...messages.map(row => {
          const heading = `## #${row.sequence} · ${row.role === 'user' ? '用户' : '助手'}`;
          const source = [row.observed_at, row.runtime_provider, row.turn_id].filter(Boolean).join(' · ');
          const images = row.image_count ? `\n\n图片附件 · ${row.image_count} 张` : '';
          return `${heading}\n\n${source}\n\n${row.content}${images}`;
        })].join('\n\n');
      const url = URL.createObjectURL(new Blob([data], { type: format === 'json' ? 'application/json' : 'text/markdown;charset=utf-8' }));
      const link = document.createElement('a');
      link.href = url;
      link.download = `conversation-${session.session_id.replace(/[^a-zA-Z0-9_-]/g, '-')}.${format}`;
      link.click();
      window.setTimeout(() => URL.revokeObjectURL(url), 3000);
    } catch (reason) {
      if (alive.current) setIssue(managedError(reason));
    } finally { exportInProgress.current = false; }
  }
  async function openProjectMatch(match: MessageReference, allowOtherProject = false) {
    setProjectSearch(false);
    if (sidePane && match.session_id !== selectedId) return;
    try {
      const target = await managedSessions.get(match.session_id);
      if (!alive.current) return;
      if (target.deleted) { setNotice('该消息的来源对话不可用。'); return; }
      if (target.session.project_id !== projectId) {
        const owner = target.session.project_id;
        if (!allowOtherProject || !projectNavigation?.projects.some(project => project.id === owner) || !owner) {
          setNotice('该消息的来源对话不可用。');
          return;
        }
        openHistorySession({ session: target.session, messageSequence: match.sequence });
        return;
      }
      if (target.session.session_id !== selectedId) selectSession(target.session);
      setCompactHistoryOpen(false);
      setMessageJump(match);
    } catch (reason) { if (alive.current) setIssue(managedError(reason)); }
  }
  useEffect(() => {
    if (!messageJump || !historyReady || messageJump.session_id !== selectedId) return;
    setMessageJump(undefined);
    void locateMessage(messageJump.sequence);
  }, [messageJump, historyReady, selectedId]);
  useLayoutEffect(() => {
    const container = log.current;
    if (!container || !findTarget || findTarget.session !== selectedId) return;
    const target = container.querySelector<HTMLElement>(`[data-sequence="${findTarget.sequence}"]`);
    if (!target) return;
    revealTranscriptRow(target, container);
    target.dataset.findMatch = 'true';
    target.scrollIntoView({ block: 'center', inline: 'nearest' });
    lastScrollTop.current = container.scrollTop;
    if (findTarget.focus) container.focus({ preventScroll: true });
    return () => { delete target.dataset.findMatch; };
  }, [findTarget, selectedId]);
  function positionFollowingTurn(element: HTMLDivElement) {
    const anchor = newTurnAnchor.current;
    const bottom = Math.max(0, element.scrollHeight - element.clientHeight);
    let target = bottom;
    if (!historyMode.current.past && anchor && anchor.session === selectedId) {
      const confirmed = managedSubmittedMessageEvent(anchor, selectedEvents);
      const pending = !confirmed && visibleLocalMessages.some(message => message.request === anchor.request);
      const row = confirmed ? element.querySelector<HTMLElement>(`[data-sequence="${confirmed.sequence}"]`)
        : pending ? element.querySelector<HTMLElement>(`[data-submitted-request="${CSS.escape(anchor.request)}"]`) : null;
      if (row) {
        target = Math.max(0, Math.min(bottom, element.scrollTop + row.getBoundingClientRect().top - element.getBoundingClientRect().top - 20));
      }
    }
    element.scrollTop = target;
    lastScrollTop.current = element.scrollTop;
    setAnchoredAboveLatest(bottom - element.scrollTop >= 64);
  }
  function latestMessages(anchor?: SubmittedMessage) {
    if (!selectedId) return;
    if (readingTimer.current !== null) window.clearTimeout(readingTimer.current);
    if (readingFrame.current !== null) {
      cancelAnimationFrame(readingFrame.current);
      readingFrame.current = null;
    }
    pendingReading.current = null;
    follow.current = true;
    newTurnAnchor.current = anchor;
    setAnchoredAboveLatest(false);
    setReadingSequence(undefined);
    readingRestore.current = null;
    setFindTarget(undefined);
    setBrowsingHistory(false);
    updateUiState(state => ({ ...state, reading: { ...state.reading, [selectedId]: { top: 0, follow: true } } }));
    if (historyMode.current.past) {
      setRefresh(value => value + 1);
    } else if (log.current) {
      log.current.scrollTop = log.current.scrollHeight;
      lastScrollTop.current = log.current.scrollTop;
    }
  }
  function recordReadingPosition(fromScroll = false, flushing = false) {
    const element = log.current;
    if (!element || !selectedId || hydratedSession.current !== selectedId || !element.clientHeight) return;
    const atBottom = element.scrollHeight - element.scrollTop - element.clientHeight < 64;
    if (fromScroll && element.scrollTop !== lastScrollTop.current) {
      setFindTarget(undefined);
      if (atBottom && (!follow.current || newTurnAnchor.current) && !historyMode.current.past) {
        newTurnAnchor.current = undefined;
        setAnchoredAboveLatest(false);
        follow.current = true;
        setBrowsingHistory(false);
        conversationWake.current?.();
      } else if (!atBottom && follow.current && (element.scrollTop < lastScrollTop.current || newTurnAnchor.current)) {
        newTurnAnchor.current = undefined;
        setAnchoredAboveLatest(false);
        follow.current = false;
        setBrowsingHistory(true);
      }
    }
    lastScrollTop.current = element.scrollTop;
    if (fromScroll && !follow.current) {
      if (readingFrame.current === null) {
        readingFrame.current = requestAnimationFrame(() => {
          readingFrame.current = null;
          recordReadingPosition();
        });
      }
      return;
    }
    if (readingFrame.current !== null) {
      cancelAnimationFrame(readingFrame.current);
      readingFrame.current = null;
    }
    const atLatest = follow.current;
    const previous = uiState.current?.reading[selectedId];
    if (atLatest && previous?.follow && !pendingReading.current) return;
    const position = atLatest ? { top: 0, follow: true } : captureReading();
    if (!position) return;
    if (!flushing) setReadingSequence(atLatest ? undefined : position.anchor);
    if (previous?.follow === atLatest && (atLatest || previous.top === position.top
      && previous.anchor === position.anchor && previous.offset === position.offset && previous.revision === position.revision)
      && !pendingReading.current) return;
    pendingReading.current = { sessionId: selectedId, ...position };
    if (readingTimer.current !== null) window.clearTimeout(readingTimer.current);
    if (flushing) return;
    readingTimer.current = window.setTimeout(() => {
      readingTimer.current = null;
      flushReading();
    }, 180);
  }
  const streamState = status?.subscription?.state;
  const capabilities = status?.session.session_id === selectedId ? status?.runtime_capabilities : undefined;
  function incompatibleSkill(skill: ManagedSkillReference, target: ManagedProvider | undefined) {
    return Boolean(target && target !== 'personal.codex' && !(skill.package && target === 'personal.claude'));
  }
  function switchHasAttachments(target: ManagedProvider) {
    return Boolean(selectedGrant || selectedImage || selectedFileReferences.length
      || selectedSkillReferences.some(skill => incompatibleSkill(skill, target)));
  }

  async function loadSwitchHandoff(change?: { handoff: string; selection_id: string }) {
    if (!selectedId || !pendingExecutor || switchHandoff?.busy || executorMutation.current) return;
    if (change && (firstSwitchRequest || pendingDelivery || busy)) return;
    const session = selectedId;
    if (change) {
      executorMutation.current = session;
      setExecutorChoosing(true);
    }
    setSwitchHandoff(current => ({ ...(current?.session === session ? current : { session }), busy: true, issue: undefined }));
    try {
      const saved = await managedSessions.executorHandoff(session, change);
      if (change) executorReadRevision.current += 1;
      if (!alive.current || currentConversation.current !== session) return;
      if (change) setStatus(current => current?.session.session_id === session && current.executor_switch?.pending
        ? { ...current, executor_switch: { ...current.executor_switch, pending: { ...current.executor_switch.pending, selection_id: saved.selection_id } } }
        : current);
      setSwitchHandoff(current => current?.session === session ? { session, saved } : current);
    } catch (reason) {
      if (alive.current && currentConversation.current === session) {
        setSwitchHandoff(current => current?.session === session ? { ...current, busy: false, issue: managedError(reason).message } : current);
      }
    } finally {
      if (change) {
        executorMutation.current = null;
        if (alive.current) { setExecutorChoosing(false); conversationWake.current?.(); }
      }
    }
  }

  async function changeExecutor(target: ManagedProvider, close: () => void, options?: { access?: string; removeAttachments?: boolean }) {
    if (!selectedId || !selected || busy || imageRequest.current || executorMutation.current || executorReason
      || readPending(projectId).some(request => request.session_id === selectedId && ['send', 'steer'].includes(request.operation))) return;
    const session = selectedId;
    const removeAttachments = Boolean(options?.removeAttachments);
    if (target !== selected.runtime_provider && switchHasAttachments(target) && !removeAttachments) {
      setExecutorSwitch(undefined);
      setSwitchAttachments({ session, target });
      return;
    }
    executorMutation.current = session;
    setExecutorChoosing(true);
    setExecutorIssue(undefined);
    try {
      let pending;
      if (target === selected.runtime_provider) {
        if (!pendingExecutor) { close(); return; }
        ({ pending } = await managedSessions.cancelExecutorSwitch(session));
      } else {
        const preview = await managedSessions.previewExecutorSwitch(session, target, options?.access);
        if (!alive.current || currentConversation.current !== session) return;
        if (!preview.access || !preview.preview_token) {
          setSwitchAttachments(undefined);
          setExecutorSwitch({ ...preview, session, removeAttachments });
          return;
        }
        ({ pending } = await managedSessions.selectExecutorSwitch(session, target, preview.handoff, preview.access, preview.preview_token));
        if (removeAttachments && alive.current) {
          const fileIds = new Set(selectedFileReferences.map(file => file.identity));
          const skillIds = new Set(selectedSkillReferences.filter(skill => incompatibleSkill(skill, target)).map(skill => skill.id));
          const imageIds = new Set(selectedImages.map(image => image.id));
          if (selectedGrant) setFileGrant(current => current?.session === session && current.value.id === selectedGrant.id ? null : current);
          if (fileIds.size) saveDraftFiles(session, (uiState.current.draftFiles?.[session] ?? []).filter(file => !fileIds.has(file.identity)));
          if (skillIds.size) {
            saveDraftSkills(session, (uiState.current.draftSkills?.[session] ?? []).filter(skill => !skillIds.has(skill.id)));
          }
          if (imageIds.size) {
            const images = imageGrantsRef.current[session] ?? [];
            storeImageGrants(session, images.filter(image => !imageIds.has(image.id)));
            releaseImageGrants(session, selectedImages);
          }
        }
      }
      executorReadRevision.current += 1;
      if (!alive.current || currentConversation.current !== session) return;
      setStatus(current => current?.session.session_id === session && current.executor_switch
        ? { ...current, executor_switch: { ...current.executor_switch, pending } } : current);
      setExecutorSwitch(undefined);
      setSwitchAttachments(undefined);
      close();
    } catch (reason) {
      if (!alive.current || currentConversation.current !== session) return;
      const failure = managedError(reason);
      setExecutorIssue({ session, message: failure.detail === 'SESSION_SWITCH_UNAVAILABLE' ? '目标执行器暂不可用。' : failure.message });
    } finally {
      executorMutation.current = null;
      if (alive.current) {
        setExecutorChoosing(false);
        conversationWake.current?.();
      }
    }
  }
  async function changeExecutionAccess(value: string) {
    if (!selectedId || executorMutation.current || busy || pendingDelivery || value === capabilities?.execution_access) return;
    const session = selectedId;
    setBusy('更新访问权限');
    setIssue(null);
    try {
      const { execution_access } = await managedSessions.changeExecutionAccess(session, value);
      setStatus(current => current?.session.session_id === session ? {
        ...current, runtime_capabilities: { ...current.runtime_capabilities, execution_access },
      } : current);
      setRefresh(current => current + 1);
    } catch (reason) {
      setIssue(managedError(reason));
    } finally {
      setBusy('');
    }
  }
  async function repairExecutor() {
    if (!selectedId || busy || pendingDelivery) return;
    const session = selectedId;
    setBusy('修复执行器连接');
    try {
      await managedSessions.repairExecutor(session);
      setExecutorRevision(current => current + 1);
      setRefresh(current => current + 1);
    } finally {
      setBusy('');
    }
  }
  const activeCompaction = status?.session.session_id === selectedId && status?.inbox?.items.some(item =>
    item.native_command === 'compact' && item.item_id === status.inbox?.active_item_id);
  const canSteer = selected?.runtime_provider === 'personal.codex' && capabilities?.supports_turn_steer === true && !activeCompaction;
  const stoppingCodexTurn = Boolean(view.activeTurn && stopRequestedTurn?.session === selectedId
    && stopRequestedTurn?.turn === view.activeTurn);
  const stopSettled = stopRequestedTurn && stopRequestedTurn.session === selectedId && (
    control?.turn_id === stopRequestedTurn.turn && !control.active_turn
      && ['turn.completed', 'turn.failed', 'turn.canceled'].includes(control.outcome ?? '')
    || selectedEvents.some(({ event }) => event.turn_id === stopRequestedTurn.turn
      && ['turn.completed', 'turn.failed', 'turn.canceled'].includes(event.event_type)));
  const noticeText = notice === '停止请求已接受，正在等待执行器确认。'
    ? stopSettled ? '停止请求已接受。' : ''
    : notice;
  const commandsPossible = selected?.runtime_provider === 'personal.codex'
    && capabilities?.execution_access !== 'text_suggestions'
    || selected?.runtime_provider === 'personal.claude' && (capabilities?.execution_access === 'full_access' || capabilities?.execution_access === 'approval_required');
  const claudeFilesAvailable = capabilities?.supports_file_context ?? capabilities?.execution_access === 'selected_workspace_files';
  const nativeInterrupt = status?.runtime_capabilities.supports_turn_interrupt;
  const readyClaude = selected?.runtime_provider === 'personal.claude' && !view.activeTurn;
  const readyCodex = selected?.runtime_provider === 'personal.codex' && nativeInterrupt;
  // ACP controllers close after each turn; a stopped idle stream is expected.
  const verifiedHarnessConnection = selected?.runtime_provider === 'acp.deepseek-harness'
    && status?.subscription?.state === 'ready';
  const readyAcp = ['acp.deepseek-harness', 'acp.opencode', 'acp.workbuddy', 'acp.antigravity'].includes(selected?.runtime_provider ?? '')
    && !view.activeTurn && (!nativeOutcomeUnknown || verifiedHarnessConnection)
    && ['stopped', 'not_started', 'ready'].includes(streamState ?? '');
  const disconnected = streamState && ['stale', 'retrying', 'stopped', 'not_started'].includes(streamState)
    && !readyClaude && !readyCodex && !readyAcp;
  const readbackFailed = readbackHealth?.session === selectedId && (readbackHealth?.statusFailed || readbackHealth?.eventsFailed);
  const syncKey = active && (disconnected || readbackFailed) ? selectedId : undefined;
  const syncing = useRecoveryDelay(syncKey);
  const showSyncWarning = useRecoveryDelay(syncKey, 8000);
  const showSideRecovery = useRecoveryDelay(active && busy !== '创建侧会话' ? pendingSideChat?.request_id : undefined, 8000);
  const showCreateRecovery = useRecoveryDelay(active && !selected && pendingCreate?.request_id !== transportRequest?.request_id ? pendingCreate?.request_id : undefined);
  const retired = selected?.runtime_provider === 'himind.builtin';
  const canLinkArtifact = Boolean(onOpenWorkflowRun && selected?.workspace_ref && selected.project_id)
    && !retired && !selectedDeleted && historyReady;
  const openArtifactPicker = useCallback((source: ManagedEvent, trigger: HTMLButtonElement) => {
    setArtifactPicker({ source, trigger });
  }, []);
  function closeArtifactPicker() {
    const trigger = artifactPicker?.trigger;
    setArtifactPicker(null);
    requestAnimationFrame(() => {
      if (trigger?.isConnected) trigger.focus({ preventScroll: true });
    });
  }
  function recordArtifactLink(linked: ManagedEvent) {
    if (linked.session_id !== selectedId) return;
    closeArtifactPicker();
    // Leave the history window and cursor intact. The normal event reader
    // fills any gap before the receipt enters the visible timeline.
    if (!historyMode.current.past) {
      setEvents(current => {
        const tail = current[current.length - 1];
        return tail?.session_id === linked.session_id && linked.sequence === tail.sequence + 1
          ? boundedManagedEvents(current, [linked], 'newer') : current;
      });
    }
    setNotice(historyMode.current.past ? '已关联产物。返回最新消息可查看。' : '已关联工作流产物');
  }
  const canDraftNew = Boolean(currentPath);
  async function readContextUsage(session: string) {
    const sequence = ++contextReadSequence.current;
    setContextReadback({ session, text: '正在读取上下文用量…' });
    let text: string;
    try {
      const { usage } = await managedSessions.contextUsage(session);
      const used = usage?.used_tokens.toLocaleString();
      text = usage
        ? `最近报告的上下文用量 · ${used}${usage.window_tokens ? ` / ${usage.window_tokens.toLocaleString()}` : ''} tokens`
        : 'Codex 尚未报告此对话的上下文用量。';
    } catch {
      text = '无法读取上下文用量，请重试。';
    }
    if (alive.current && sequence === contextReadSequence.current) setContextReadback({ session, text });
  }
  async function startCompaction(session: string) {
    if (busy || pendingDelivery || selectedDeleted || selectedId !== session) return;
    setBusy('提交上下文压缩');
    setIssue(null);
    setNotice('');
    try {
      await managedSessions.compact(session, crypto.randomUUID());
      if (uiState.current?.drafts[session]?.trim() === '/compact') saveDraft(session, '');
      setRefresh(value => value + 1);
      conversationWake.current?.();
    } catch (reason) {
      setIssue(managedError(reason));
      setRefresh(value => value + 1);
    } finally {
      if (alive.current) setBusy('');
    }
  }
  const compactionContextKey = selectedId ? `workspace-conversation-compaction.v1:${encodeURIComponent(selectedId)}` : '';
  function readCompactionContext(): { text: string; revision: number } | undefined {
    if (!compactionContextKey) return;
    try {
      const value = JSON.parse(localStorage.getItem(compactionContextKey) || 'null');
      if (value && typeof value.text === 'string' && value.text.length <= 12_000
        && Number.isSafeInteger(value.revision)) return value;
    } catch { /* An inaccessible snapshot is never applied to a draft. */ }
  }
  async function compactWithHandoff(text: string, revision: number) {
    if (!selectedId || busy || pendingDelivery || selectedDeleted || pendingExecutor || inProgress || !compactionContextKey) return '请先完成当前轮次。';
    const session = selectedId;
    setBusy('提交上下文压缩');
    try {
      if (text.trim()) localStorage.setItem(compactionContextKey, JSON.stringify({ text, revision }));
      else localStorage.removeItem(compactionContextKey);
      await managedSessions.compact(session, crypto.randomUUID(), revision);
      if (alive.current && currentConversation.current === session) {
        closeHandoff();
        conversationWake.current?.();
      }
    } catch (reason) { return managedError(reason).message; }
    finally { if (alive.current) setBusy(''); }
  }
  async function restoreCompactionHandoff() {
    const held = readCompactionContext();
    const session = selectedId;
    if (!session || !held || busy) return;
    try {
      const context = await managedSessions.handoffContext(session);
      if (!alive.current || currentConversation.current !== session) return;
      if (context.history_revision !== held.revision) {
        setNotice('会话历史已更新，请重新生成交接内容。');
        return;
      }
      const current = uiState.current.drafts[session] || '';
      const combined = retryDraft(current, `压缩前的会话交接 · 历史资料\n\n${held.text}`, true);
      if (combined.state !== 'ready') { setNotice('草稿空间不足，请先处理当前草稿。'); return; }
      saveDraft(session, combined.content);
      if (flushDrafts()) localStorage.removeItem(compactionContextKey);
    } catch (reason) { if (alive.current && currentConversation.current === session) setIssue(managedError(reason)); }
  }
  const inProgress = !retired && (Boolean(view.activeTurn) || awaitingStart?.session === selectedId && Boolean(selectedId));
  const executorTargets: ManagedProvider[] = executorOptions?.targets
    ?? (selected?.runtime_provider === 'personal.codex' ? ['acp.opencode']
      : selected?.runtime_provider === 'acp.opencode' ? ['personal.codex'] : []);
  const executorReason = sidePane ? '请在主对话中切换执行器。'
    : inProgress || waitingForInput ? '当前轮次结束后可切换执行器。'
    : uncheckedDelivery ? '发送状态恢复后可切换执行器。'
    : firstSwitchRequest || executorReceipt ? '请先核对切换请求。'
    : !scopedStatus ? '正在读取执行器状态…'
    : !executorOptions?.available || !executorTargets.length ? '此会话暂不支持切换执行器。' : '';
  function openExecutorSettingsFor(target: ManagedProvider | undefined, instance?: string) {
    void agentApi.openSettingsWindow('ai', undefined, undefined, 'acp', executorSettingsField(target, instance))
      .catch(reason => setIssue(managedError(reason)));
  }
  function openExecutorSettings() {
    openExecutorSettingsFor(composerProvider || provider,
      selected ? executorOptions?.pending?.runtime_instance_id ?? executorBinding?.instance.instance_id : opencodeInstance);
  }
  function executorChoices(close: () => void) {
    if (!selected || !composerProvider) return null;
    const picking = executorSwitch?.session === selectedId ? executorSwitch : undefined;
    const choices = [...new Set([selected.runtime_provider, ...executorTargets])];
    const blockedAttachments = switchAttachments?.session === selectedId ? switchAttachments : undefined;
    const disabled = Boolean(busy || imageBusy || pendingDelivery || executorChoosing || executorReason);
    return <>
      {choices.map(target => <button type="button" key={target} aria-pressed={target === composerProvider}
        disabled={disabled} onClick={() => {
          if (target === composerProvider) { setExecutorSwitch(undefined); setSwitchAttachments(undefined); close(); }
          else void changeExecutor(target, close);
        }}>
        <ExecutorLogo provider={target} /><span>{providerName(target)}</span>
        {target === composerProvider ? <Check size={14} aria-hidden="true" /> : null}
      </button>)}
      {!choices.includes('acp.workbuddy') && workBuddy && workBuddy.state !== 'ready' && !sidePane
        ? <button type="button" onClick={() => {
          close();
          openExecutorSettingsFor('acp.workbuddy');
        }}><ExecutorLogo provider="acp.workbuddy" /><span>设置 WorkBuddy Code CLI</span></button> : null}
      {executorReason ? <p role="status">{executorReason}</p> : null}
      {executorIssue && executorIssue.session === selectedId ? <p role="alert">{executorIssue.message}</p> : null}
      {blockedAttachments && !executorReason ? <div className="conversation-executor-edit" role="group" aria-label="处理不兼容的附件">
        <p>{selectedSkillReferences.some(skill => incompatibleSkill(skill, blockedAttachments.target))
          ? '目标执行器无法使用草稿中的 Codex 技能或原有附件授权。' : '原有附件和文件授权无法用于这次切换。'}</p>
        <button type="button" disabled={disabled}
          onClick={() => void changeExecutor(blockedAttachments.target, close, { removeAttachments: true })}>
          <span>移除不兼容项并切换</span>
        </button>
        <button type="button" disabled={disabled} onClick={() => {
          setSwitchAttachments(undefined);
          if (pendingExecutor) void changeExecutor(selected.runtime_provider, close);
          else close();
        }}>
          <span>保留当前执行器</span>
        </button>
      </div> : null}
      {picking && !executorReason ? <div className="conversation-executor-edit" role="group" aria-label="选择访问权限">
        <p>{providerName(picking.provider)} · 访问权限</p>
        {picking.access_options.map(access => <button key={access} type="button" disabled={disabled}
          onClick={() => void changeExecutor(picking.provider, close, { access, removeAttachments: picking.removeAttachments })}>
          <span>{executionAccessLabel(access)}</span>
        </button>)}
        <button type="button" disabled={disabled} onClick={() => setExecutorSwitch(undefined)}><span>取消</span></button>
      </div> : null}
    </>;
  }
  const draftAccess = provider === 'personal.codex' ? codexAccess : provider === 'personal.claude' ? claudeAccess
    : provider === 'acp.deepseek-harness' ? harnessAccess : provider === 'acp.workbuddy' ? workBuddyAccess
    : provider === 'acp.antigravity' ? antigravityAccess : opencodeAccess;
  const skillWorkspace = selected ? selected.workspace_ref : currentPath;
  const composerSkillScope: SkillCatalogScope | undefined = skillWorkspace && !retired && !selectedDeleted ? {
    workspace_root: skillWorkspace,
    runtime_provider: composerProvider ?? provider,
    session_id: selectedId || undefined,
    runtime_instance_id: pendingExecutor ? status?.executor_switch?.pending?.runtime_instance_id ?? undefined
      : selectedId && status?.session.session_id === selectedId
      ? (status.executor?.state === 'bound' ? status.executor.binding.instance.instance_id : undefined) : !selectedId && provider === 'acp.opencode' ? opencodeInstance : undefined,
    execution_access: selectedId
      ? pendingExecutor ? executorOptions?.pending?.access : capabilities?.execution_access : draftAccess,
  } : undefined;
  const combineImageTools = selected && !pendingExecutor && supportsNativeImageInput(selected.runtime_provider, capabilities?.supports_image_context);
  const capabilityEntry = composerSkillScope ? <ConversationCapabilities key={JSON.stringify(composerSkillScope)}
    scope={composerSkillScope} onSkill={addDraftSkill} onWorkflow={onOpenWorkflow} /> : null;
  const commands = useConversationCommandMenu(
    selected ? retired || busy || pendingDelivery ? [] : selected.runtime_provider === 'personal.claude' ? ['permissions'] : ['model', 'permissions']
      : !canDraftNew || pendingCreate ? [] : provider === 'personal.claude' ? ['permissions', 'executor'] : ['model', 'permissions', 'executor'],
    busy || pendingDelivery || retired ? undefined : (selected ? selected.workspace_ref ?? undefined : currentPath),
    composerSkillScope,
    value => selectedId ? saveDraft(selectedId, value) : saveFirstDraft(currentPath, value),
    addDraftFile,
    addDraftSkill,
    selectedId && !pendingExecutor && !selectedDeleted && status?.session.session_id === selectedId && !historyView ? {
      allowed: status.native_commands ?? [],
      run: command => {
        if (command === 'context') void readContextUsage(selectedId);
        if (command === 'compact') void startCompaction(selectedId);
      },
    } : undefined,
    selectedId && !pendingExecutor && !selectedDeleted && !historyView && status?.session.session_id === selectedId
      && status.executor?.state === 'bound' && selected
      && (selected.runtime_provider === 'acp.deepseek-harness' || selected.runtime_provider === 'acp.opencode')
      ? { session: selectedId, providerLabel: providerName(selected.runtime_provider), busy: inProgress || Boolean(pendingDelivery) } : undefined,
    !retired && !selectedDeleted && (selectedId || canDraftNew) ? {
      snippets: () => setShowPromptSnippets(true),
      document: () => documentPicker.current?.click(),
    } : undefined,
  );
  const closeCommands = commands.close;
  useEffect(() => { closeCommands(); setShowPromptSnippets(false); }, [closeCommands, selectedId, currentPath, active]);
  const canSubmitFirst = canDraftNew && hasProjectScope && !busy && !pendingCreate && !catalogIssue && draftExecutorReady;
  const canCreate = canSubmitFirst && Boolean(catalog);
  const toolSettingsOpen = active && Boolean(selectedId) && settingsSession === selectedId && !historyView;
  const [composerModelSettings, setComposerModelSettings] = useState<{ identity: string; value: ManagedSettings }>();
  const [optimisticModel, setOptimisticModel] = useState<{ session: string; id: string }>();
  const executorBinding = scopedStatus?.executor?.state === 'bound' ? scopedStatus.executor.binding : undefined;
  const modelInstanceRevision = executorBinding
    ? JSON.stringify([executorBinding.instance.instance_id, executorBinding.instance.configuration_sha256]) : undefined;
  const draftInstanceRevision = opencodeInstanceStatus ? JSON.stringify(opencodeInstanceStatus)
    : opencodeProfile ? JSON.stringify(opencodeProfile) : undefined;
  const composerModelIdentity = JSON.stringify([selectedId, selected?.runtime_provider, selected?.provider_session_id, modelInstanceRevision]);
  const storeComposerModelSettings = (value: ManagedSettings) => setComposerModelSettings({ identity: composerModelIdentity, value });
  async function applyComposerModel(modelId: string) {
    if (!selected || executorMutation.current || busy || pendingDelivery || inProgress || waitingForInput) return;
    setOptimisticModel({ session: selected.session_id, id: modelId });
    setBusy('切换模型');
    setIssue(null);
    try { await applyNativeSessionModel(selected, modelId); }
    finally { if (alive.current) { setOptimisticModel(undefined); setBusy(''); } }
  }
  async function applyNativeSessionModel(session: ManagedSession, modelId: string) {
    try {
      const settings = await managedSessions.setModel(session.session_id, modelId);
      if (settings.session_id !== session.session_id || settings.runtime_provider !== session.runtime_provider
        || settings.state === 'unavailable' || settings.current_model_id !== modelId) throw new Error('Unconfirmed model change');
      rememberSessionModel(session.session_id, session.runtime_provider, modelId);
      if (alive.current && session.session_id === selectedId) storeComposerModelSettings(settings);
      return true;
    } catch {
      if (alive.current) setIssue({ message: '未能确认所选模型已应用。草稿已保留，请重新打开模型菜单核对。' });
      return false;
    }
  }
  const openConversationResult = useCallback((sequence: number, trigger: HTMLButtonElement) => {
    const result = results.find(item => item.row.sequence === sequence);
    if (!result) return;
    readingRestore.current = captureReading();
    if (!reviewOpen) reviewOrigin.current = trigger;
    setSettingsSession('');
    setWorkspaceStates(current => ({
      ...current,
      [result.row.session_id]: {
        ...activateWorkspaceTab(current[result.row.session_id] ?? emptyConversationWorkspace, result.kind === 'change' ? 'changes' : 'artifact'),
        open: true,
        [result.kind]: result,
        ...(result.kind === 'change' ? { changeSource: 'turn', fileIndex: current[result.row.session_id]?.change?.row.sequence === sequence
          ? current[result.row.session_id].fileIndex : 0 } : {}),
      },
    }));
    requestAnimationFrame(() => document.getElementById(reviewTitleId)?.focus({ preventScroll: true }));
  }, [results, reviewOpen, reviewTitleId]);
  function closeReview() {
    readingRestore.current = captureReading();
    setWorkspace({ ...workspace, open: false });
    setReviewExpanded(false);
    const origin = reviewOrigin.current;
    reviewOrigin.current = null;
    requestAnimationFrame(() => {
      const target = origin?.isConnected && origin.getClientRects().length ? origin : reviewToggle.current;
      target?.focus({ preventScroll: true });
    });
  }
  useEffect(() => {
    setReviewExpanded(false);
    reviewOrigin.current = null;
  }, [workspaceKey]);
  function toggleReview(trigger: HTMLButtonElement) {
    if (reviewOpen) { closeReview(); return; }
    readingRestore.current = captureReading();
    reviewOrigin.current = trigger;
    setSettingsSession('');
    setCreateSettings(false);
    setWorkspace({ ...workspace, open: true });
    requestAnimationFrame(() => document.getElementById(reviewTitleId)?.focus({ preventScroll: true }));
  }
  const toggleReviewExpansion = () => {
    readingRestore.current = captureReading();
    setReviewExpanded(value => !value);
    requestAnimationFrame(() => document.getElementById(reviewTitleId)?.focus({ preventScroll: true }));
  };
  const reviewWorkspace = selectedId ? selected?.workspace_ref ?? undefined : currentPath;
  async function readContextFiles() {
    if (!selectedId || !reviewWorkspace || sidePane) return;
    const revision = ++contextFilesRevision.current;
    const files = await managedSessions.workspaceDirectory(reviewWorkspace, '').then(result => result.entries
      .filter(entry => !entry.directory && projectInstructionNames.has(entry.path)).map(entry => entry.path), () => []);
    if (alive.current && currentConversation.current === selectedId && revision === contextFilesRevision.current) {
      setContextFiles({ session: selectedId, workspace: reviewWorkspace, files });
    }
  }
  const resourceOpenRevision = useRef(0);
  const resources = useMemo<ConversationResourceAccess | undefined>(() => selectedId && reviewWorkspace && !sidePane ? {
    workspace: reviewWorkspace,
    locate: path => managedSessions.locateResult(selectedId, path),
    reveal: revealResult,
    open: async (target, trigger) => {
      const revision = ++resourceOpenRevision.current;
      const located = await managedSessions.locateResult(selectedId, target.path);
      if (!alive.current || currentConversation.current !== selectedId || revision !== resourceOpenRevision.current) return;
      readingRestore.current = captureReading();
      if (!reviewOpen) reviewOrigin.current = trigger;
      setSettingsSession('');
      setWorkspaceStates(current => {
        const state = current[selectedId] ?? emptyConversationWorkspace;
        if (!located.directory) return { ...current, [selectedId]: {
          ...activateWorkspaceTab(state, `file:${located.path}`), open: true,
          documentLocation: { ...target, path: located.path },
        } };
        const directories = located.path ? located.path.split('/').map((_, index, parts) => parts.slice(0, index + 1).join('/')) : [];
        return { ...current, [selectedId]: {
          ...activateWorkspaceTab(state, 'files'), open: true, directoryTarget: located.path,
          expandedDirectories: [...new Set([...(state.expandedDirectories ?? []), ...directories])],
        } };
      });
      requestAnimationFrame(() => document.getElementById(reviewTitleId)?.focus({ preventScroll: true }));
    },
  } : undefined, [selectedId, reviewWorkspace, sidePane, reviewOpen, reviewTitleId, revealResult]);
  function locateDiffComment(comment: DiffComment) {
    const changes = activateWorkspaceTab({ ...workspace, open: true }, 'changes');
    const source = comment.source;
    if (source.kind === 'workspace') {
      setWorkspace({ ...changes, changeSource: 'workspace', gitPath: comment.path });
    } else {
      const result = results.find(item => item.kind === 'change' && item.row.sequence === source.sequence);
      if (!result || result.kind !== 'change') {
        setNotice('当前可见历史中没有这条批注的来源。');
        return;
      }
      const fileIndex = result.review.kind === 'native_patch' ? result.review.changes.findIndex(file => file.path === comment.path) : 0;
      if (fileIndex < 0) {
        setNotice('差异已更新，草稿仍保留原始片段。');
        return;
      }
      setWorkspace({ ...changes, changeSource: 'turn', change: result, fileIndex });
    }
    setDiffJump({ scope: workspaceKey, comment: { ...comment } });
  }
  function locateWebComment(comment: WebComment) {
    if (comment.preview) {
      const preview = workspace.managedPreview;
      if (preview && (!preview.url || new URL(preview.url).origin === new URL(comment.url).origin)) {
        setWorkspace(activateWorkspaceTab({ ...workspace, open: true }, 'preview'));
      }
      return;
    }
    const existing = Object.entries(workspace.browserTabs ?? {}).find(([, page]) => page.history[page.index] === comment.url);
    const tab = (existing?.[0] ?? `browser:${crypto.randomUUID()}`) as `browser:${string}` | 'browser';
    const state = activateWorkspaceTab({ ...workspace, open: true }, tab);
    setWorkspace(existing ? state : { ...state, browserTabs: { ...state.browserTabs, [tab]: { history: [comment.url], index: 0 } } });
    if (comment.position) setBrowserJump({ scope: workspaceKey, tab, jump: { id: crypto.randomUUID(), comment } });
  }
  const reviewPanel = reviewOpen ? <ConversationWorkspace key={workspaceKey} id={reviewId} titleId={reviewTitleId}
    state={workspace} onStateChange={setWorkspace} results={results} expanded={reviewExpanded}
    snapshotSession={!selectedDeleted && !historyView ? selectedId : undefined}
    workspaceRoot={reviewWorkspace} turn={view.activeTurn || control?.turn_id || selectedEvents[selectedEvents.length - 1]?.event.turn_id || undefined}
    onReference={reviewWorkspace && !retired && !selectedDeleted && !busy && !pendingDelivery
      ? path => addDraftFile(reviewWorkspace, path, () => true) : undefined}
    diffComments={reviewWorkspace && !retired && !selectedDeleted && !historyView
      ? { onAdd: addDiffComment, jump: diffJump?.scope === workspaceKey ? diffJump.comment : undefined } : undefined}
    browserJump={browserJump?.scope === workspaceKey ? browserJump : undefined}
    controlledBrowserSession={selected?.runtime_provider === 'personal.codex' && !selectedDeleted ? selectedId : undefined}
    sideChatTitles={new Map(sideChat?.children.map(child => [child.session_id, child.title]))}
    renderSideChat={id => sideSessions[id] ? <WorkspaceConversationPanel key={id} projectId={projectId} includeChildren={false}
      paths={paths} sidePane={{ session: sideSessions[id], bringReply: bringSideReply }} onRevealResult={onRevealResult} /> : null}
    onBrowserComment={reviewWorkspace && !retired && !selectedDeleted && !pendingDelivery ? addWebComment : undefined}
    onBrowserAttach={selectedId && !selectedDeleted && historyReady && !busy && !waitingForInput && !pendingDelivery
      && !pendingExecutor && supportsNativeImageInput(selected?.runtime_provider, capabilities?.supports_image_context)
      ? image => prepareImages(selectedId, [image]) : undefined}
    onExpand={window.innerWidth > 800 ? toggleReviewExpansion : undefined} onClose={closeReview}
    resources={resources} onOpenWorkflowRun={selectedDeleted ? undefined : onOpenWorkflowRun} /> : null;
  const workspaceTrigger = <button ref={reviewToggle} type="button" className="btn btn-icon conversation-result-toggle"
    title={reviewOpen ? '收起右侧栏' : '打开右侧栏'} aria-label="打开右侧栏" aria-expanded={reviewOpen}
    aria-controls={reviewOpen ? reviewId : undefined} onClick={event => toggleReview(event.currentTarget)}>
    <PanelRight size={15} strokeWidth={1.65} aria-hidden="true" />
  </button>;
  function changePaneWidth(pane: 'history' | 'review', width: number, persist = false) {
    readingRestore.current = captureReading();
    if (pane === 'history') setHistoryWidth(width);
    else setReviewWidth(width);
    if (persist) savePaneWidth(pane, width);
  }
  const dockedWorkspace = reviewDocked ? <>
    <PanelSplitter label="调整结果审阅宽度" controls={reviewId} width={visibleReviewWidth}
      min={reviewSize.min} max={maxReviewWidth} defaultWidth={reviewDefault} side="right"
      onResize={width => changePaneWidth('review', width)} onSave={width => changePaneWidth('review', width, true)} />
    {reviewPanel}
  </> : null;
  const workspaceWidth = { '--result-pane-width': `${visibleReviewWidth}px` } as CSSProperties;
  const closeSessionSettings = useCallback(() => {
    setSettingsSession('');
    requestAnimationFrame(() => {
      const trigger = actionOrigin.current;
      if (trigger?.getClientRects().length) trigger.focus({ preventScroll: true });
      else listToggle.current?.focus({ preventScroll: true });
    });
  }, []);
  const failedTurnId = retryCandidate?.turnId;
  const canRetryTextTurn = Boolean(failedTurnId && !claudeAuthRequired && !browsingHistory && !disconnected
    && capabilities?.execution_access === 'text_suggestions'
    && !retryCandidate?.submission.hadAttachments && !retryCandidate?.submission.hadReferences && !retryCandidate?.message?.event.payload.image_count
    && !view.entries.some(row => row.event.turn_id === failedTurnId && row.event.event_type.startsWith('tool.')));
  const regenerate = (() => {
    if (retired || selectedDeleted || !historyReady || inProgress || busy || pendingDelivery || waitingForInput || browsingHistory
      || draft || selectedGrant || selectedImage || capabilities?.execution_access !== 'text_suggestions' || view.outcome !== 'turn.completed') return undefined;
    const answer = projection.messages[projection.messages.length - 1];
    const prompt = projection.messages[projection.messages.length - 2];
    const turn = answer?.event.turn_id;
    const content = prompt?.event.payload.content;
    if (!turn || answer.event.event_type !== 'message.assistant' || prompt?.event.event_type !== 'message.user'
      || prompt.event.turn_id !== turn || !content || prompt.event.payload.image_count
      || projection.entries.some(row => row.event.turn_id === turn && row.event.event_type.startsWith('tool.'))) return undefined;
    return { answerSequence: answer.sequence, run: () => void send(content) };
  })();
  function openDraft() {
    setWorkItemDraft(undefined);
    if (busy) return;
    sharedSidebar?.activate();
    targetSelectionHandled.current = true;
    flushReading();
    const sessionPath = selected?.workspace_ref && paths.find(item => conversationPathKey(item.path) === conversationPathKey(selected.workspace_ref));
    if (sessionPath && !pendingCreate) setPath(sessionPath.path);
    setSelected(null);
    setCreateSettings(false);
    setSettingsSession('');
    setIssue(catalogIssue ? issue : null);
    setNotice('');
    updateUiState(state => ({ ...state, selectedSessionId: null }));
    if (!historyCanDock) setCompactHistoryOpen(false);
    requestAnimationFrame(() => (draftInput.current ?? panel.current?.querySelector<HTMLButtonElement>('.workspace-conversation-welcome button'))?.focus({ preventScroll: true }));
  }
  const projectName = projectLabels?.get(projectId) || (selected?.workspace_ref || currentPath ? '当前项目' : '未选择目录');
  const showDelivery = Boolean(lastReply && !sidePane && !selectedDeleted && !retired && !browsingHistory
    && historyReady && !inProgress && !waitingForInput && selected && selected.project_id === projectId
    && selected.workspace_ref && view.outcome === 'turn.completed');
  const hasDelivery = Boolean(delivery.count || delivery.artifact);
  useEffect(() => {
    setInlineTitle(undefined);
    setHeaderPanel(undefined);
    setReviewTarget(undefined);
  }, [selectedId]);
  const rememberedLabel = uiState.current?.selectedSessionLabel;
  const title = summary ? summary.title : rememberedLabel?.id === selectedId ? rememberedLabel?.title : undefined;
  const sessionTitle = title?.replace(/\s+/g, ' ') || '新对话';
  useEffect(() => {
    if (!projectNavigation || !selectedId || !summary || uiState.current?.selectedSessionId !== selectedId) return;
    const currentTitle = summary.title || '';
    if (rememberedLabel?.id === selectedId && rememberedLabel.title === currentTitle) return;
    updateUiState(state => ({ ...state, selectedSessionLabel: { id: selectedId, title: currentTitle } }));
  }, [projectNavigation, selectedId, summary, rememberedLabel]);
  const draftDirectory = <label className="workspace-conversations-context-select conversation-directory-select"><span className="sr-only">目录</span><select aria-label="对话目录" value={currentPath} title={currentPath} onChange={event => { targetSelectionHandled.current = true; setPath(event.target.value); }} disabled={Boolean(busy) || Boolean(pendingCreate)}>{paths.length ? paths.map(item => <option key={item.id} value={item.path} title={item.path}>{directoryName(item.path)}</option>) : <option value="">请选择目录</option>}</select></label>;
  const sessionDirectory = selected ? <span className="workspace-conversation-directory-label" title={selected.workspace_ref || undefined}>{selected.workspace_ref}</span> : null;
  const workspacePicker = context ? <div className="workspace-conversations-context">
    {context(!historyDocked && !historyView && layout === 'narrow' ? selected ? sessionDirectory : draftDirectory : undefined, !projectNavigation || !historyCanDock)}
  </div> : null;
  const composerText = selectedId ? draft : firstDraft;
  const setComposerText = (text: string) => selectedId ? saveDraft(selectedId, text) : saveFirstDraft(currentPath, text);
  const missionAllowed = !sidePane && !retired && !selectedDeleted && !!projectId
    && (selected ? selected.project_id === projectId && !!selected.workspace_ref : !!currentPath);
  const blockMission = selectedId ? !historyReady || !!busy || !!pendingDelivery || !!pendingExecutor || waitingForInput : !canCreate;
  function startMission() {
    if (!missionAllowed || blockMission || !flushDrafts()) return;
    if (!selectedId) void createFromComposer('mission');
    else setMissionSource(selectedId);
  }
  const missionEntry = missionAllowed && <button className="btn btn-icon conversation-shelf-button" type="button" disabled={blockMission}
    aria-label="发起团队协作" title={selectedId ? '发起团队协作' : '先建立来源会话，再准备协作草案，不发送消息'} onClick={startMission}><Users size={16}/></button>;
  const shelfScope = JSON.stringify([projectId, fileDraftKey, conversationPathKey(skillWorkspace), composerProvider ?? provider, composerSkillScope?.runtime_instance_id]);
  const shelf = !retired && !selectedDeleted && <ConversationDraftShelf key={shelfScope} scope={shelfScope} project={projectId}
    canQuote={!sidePane && (selected?.project_id ?? projectId) === projectId} blocked={Boolean(busy || pendingDelivery || pendingCreate || imageBusy)}
    attachments={Boolean(selectedGrant || selectedImage || imageDraftBlocksSend)}
    current={{ text: composerText, files: selectedFileReferences, skills: selectedSkillReferences, comments: selectedDiffComments, pages: selectedWebComments }}
    apply={item => {
      if (currentFileDraft.current !== fileDraftKey || !flushDrafts()) return false;
      setComposerText(item.text);
      if (!flushDrafts()) return false;
      saveDraftFiles(fileDraftKey, item.files);
      saveDraftSkills(fileDraftKey, item.skills);
      saveDiffComments(fileDraftKey, item.comments);
      saveWebComments(fileDraftKey, item.pages);
      if (!updateUiState(state => state)) return false;
      requestAnimationFrame(() => draftInput.current?.focus());
      return true;
    }} />;
  function openShelf(event: ReactKeyboardEvent<HTMLTextAreaElement>) {
    if (event.nativeEvent.isComposing || event.keyCode === 229 || event.key.toLowerCase() !== 's'
      || !(event.ctrlKey || event.metaKey) || event.altKey || event.shiftKey) return false;
    event.preventDefault();
    event.currentTarget.form?.querySelector<HTMLButtonElement>('.conversation-shelf-button')?.click();
    return true;
  }
  const messageChips = messageReferences(composerText).map(reference => {
    const excerpt = /^\n> 摘录 · [^\n]*/.exec(composerText.slice(reference.end))?.[0] ?? '';
    return <span className="conversation-file-reference" key={reference.start}>
      <button type="button" className="conversation-reference-link" title={excerpt || '定位引用的消息'}
        onClick={() => void openProjectMatch(reference)}>消息 #{reference.sequence}{excerpt && ' · ' + excerpt.slice(8, 36)}</button>
      <button type="button" className="btn btn-icon" aria-label={`移除消息引用 #${reference.sequence}`} disabled={Boolean(busy || pendingDelivery || pendingCreate)}
        onClick={() => setComposerText(composerText.slice(0, reference.start) + composerText.slice(reference.end + excerpt.length))}><X size={13} /></button>
    </span>;
  });
  const skillReferenceChips = selectedSkillReferences.length > 0 ? <div className="conversation-file-references" role="group" aria-label="引用的技能">
    {selectedSkillReferences.map(skill => <span className="conversation-file-reference" key={skill.id} title={skill.name}>
      <button type="button" className="conversation-reference-link" title={`技能 ${skill.name} · 版本标识 ${skill.revision}`}
        onClick={event => {
          if (canInspectSkills && selectedId) setHeaderPanel({ session: selectedId, kind: 'skills', anchor: event.currentTarget });
          else if (onManageSkills) onManageSkills();
          else setNotice(`技能 ${skill.name} · 版本标识 ${skill.revision}`);
        }}>{`$${skill.name}`}{skill.package ? ` · v${skill.package.version} · 本轮指导` : `${skill.native_package ? ` · v${skill.native_package.version}` : ''} · Codex 原生`}
        {incompatibleSkill(skill, composerProvider ?? provider) ? ' · 请重选' : ''}</button>
      <button type="button" className="btn btn-icon" aria-label={`移除技能引用 ${skill.name}`} title="移除技能引用"
        disabled={Boolean(busy || pendingDelivery || pendingCreate)}
        onClick={() => saveDraftSkills(fileDraftKey, selectedSkillReferences.filter(item => item.id !== skill.id))}><X size={13} aria-hidden="true" /></button>
    </span>)}
  </div> : null;
  const settingsPanel = selected && toolSettingsOpen ? <ManagedConversationSettings id={settingsId} headingId={settingsHeadingId} key={selectedId} session={selected}
    capabilities={capabilities} executor={scopedStatus?.executor} dates={scopedStatus?.dates}
    onModelApplied={value => { rememberSessionModel(value.session_id, value.runtime_provider, value.current_model_id ?? ''); storeComposerModelSettings(value); }}
    onClose={closeSessionSettings} /> : null;
  const retryCatalog = () => { setIssue(null); setReload(value => value + 1); };
  const catalogFeedback = catalogIssue && issue ? <WorkspaceFeedback issue={issue} onRetry={retryCatalog} retryLabel="重新读取" disabled={loading} /> : null;
  const catalogFeedbackInComposer = !selected && paths.length > 0 && !historyView;
  function closeHistory() {
    setRowMenu(null);
    setCompactHistoryOpen(false);
    requestAnimationFrame(() => listToggle.current?.focus({ preventScroll: true }));
  }
  function toggleHistory() {
    if (historyView) {
      closeHistory();
      return;
    }
    setRowMenu(null);
    if (historyCanDock) setDockedHistoryOpen(!dockedHistoryOpen);
    else {
      setCompactHistoryOpen(true);
      setSettingsSession('');
      setCreateSettings(false);
      requestAnimationFrame(() => historySearch.current?.focus({ preventScroll: true }));
    }
  }
  function closeCreateSettings() {
    setCreateSettings(false);
    requestAnimationFrame(() =>
      draftInput.current?.form?.querySelector<HTMLElement>('.conversation-toolbar-menu.is-executor > summary')?.focus({ preventScroll: true }));
  }
  const historyToggle = sidePane || sharedSidebar ? null : <button ref={listToggle} type="button" className="btn btn-icon conversation-history-toggle conversation-subtle-action" aria-label={historyView ? '返回对话' : '对话列表'} title={historyView ? '返回对话' : showList ? '收起对话列表' : '展开对话列表'} aria-expanded={showList} aria-controls={listId} onClick={toggleHistory}>{historyView ? <ArrowLeft size={17} aria-hidden="true" /> : <PanelLeft size={17} aria-hidden="true" />}</button>;
  const newConversation = <button type="button" className="btn conversation-new" aria-label="新建对话" title="新建对话" disabled={Boolean(busy)} onClick={welcome ? () => onAddDirectory?.() : openDraft}><Plus size={16} aria-hidden="true" /><span>新建对话</span></button>;
  const fileReferenceChips = selectedFileReferences.length > 0 ? <div className="conversation-file-references" role="group" aria-label="引用的工作区文件">
    {selectedFileReferences.map(file => <span className="conversation-file-reference" key={file.path} title={file.path}>
      <FileCode2 size={13} aria-hidden="true" /><button className="conversation-reference-link" type="button" title={file.path}
        onClick={event => {
          if (resources) void resources.open({ path: file.path }, event.currentTarget).catch(reason => setIssue(managedError(reason)));
          else setWorkspace({ ...activateWorkspaceTab({ ...workspace, open: true }, `file:${file.path}`), documentLocation: { path: file.path } });
        }}>{file.path}</button>
      <button type="button" className="btn btn-icon" aria-label={`移除文件引用 ${file.path}`} title="移除文件引用"
        disabled={Boolean(busy || pendingDelivery || pendingCreate)}
        onClick={() => saveDraftFiles(fileDraftKey, selectedFileReferences.filter(reference => reference.path !== file.path))}><X size={13} aria-hidden="true" /></button>
    </span>)}
  </div> : null;
  const diffCommentCards = <ConversationDiffDraft key={fileDraftKey} comments={selectedDiffComments} pages={selectedWebComments}
    message={selectedId ? draft : firstDraft} disabled={Boolean(busy || pendingDelivery || selectedDeleted)}
    onUpdate={items => saveDiffComments(fileDraftKey, items)} onUpdatePages={items => saveWebComments(fileDraftKey, items)}
    onLocate={locateDiffComment} onLocatePage={locateWebComment} />;
  const headerContext = context ? <ConversationHeaderContext active={active} label={projectLabels?.get(selected?.project_id || projectId) || projectName || '选择项目'} path={selected?.workspace_ref || currentPath}>
    {context(selected ? sessionDirectory : draftDirectory, true)}
  </ConversationHeaderContext> : <div className="conversation-heading-context"><span className="workspace-conversation-directory-label" title={selected?.workspace_ref || currentPath}><Folder size={12} aria-hidden="true" />{projectName || directoryName(selected?.workspace_ref || currentPath)}</span></div>;
  const queueState = status && status.session.session_id === selectedId ? status.inbox : undefined;
  const queueNeedsReconciliation = ['delivery_unknown','outcome_unknown'].includes(queueState?.paused_reason || '');
  const ordinarySendBlocked = queueNeedsReconciliation || nativeOutcomeUnknown && !verifiedHarnessConnection;
  const turnFailureMessage = view.outcome !== 'turn.failed' ? '' : claudeAuthRequired
    ? 'Claude Code 未通过认证，请在原客户端检查登录后重试。'
    : nativeAuthRequired && selected?.runtime_provider === 'acp.deepseek-harness' ? 'Harness 未通过认证，请在官方客户端检查登录后再试。'
    : nativeAuthRequired && selected?.runtime_provider === 'acp.opencode' ? 'OpenCode 未通过认证，请在原客户端检查模型来源后再试。'
    : nativeAuthRequired && selected?.runtime_provider === 'acp.antigravity' ? 'Antigravity CLI 未通过认证。请在终端运行 agy acp --login，完成后重试。'
    : nativeOutcomeUnknown ? '连接中断，结果未知。核对文件和工具结果后再续聊。'
    : turnFailure?.kind === 'image_input_unsupported' ? '当前模型无法读取图片。'
    : turnFailure?.kind === 'route_not_found' ? '找不到所选模型或接口（HTTP 404）。'
    : turnFailure?.kind === 'model_unavailable' ? turnFailure.http_status
      ? `已送达，执行失败。当前服务不支持${turnFailure.model ? `模型 ${turnFailure.model}` : '所选模型'}（HTTP ${turnFailure.http_status}）。请选择可用模型再发送。`
      : '当前服务找不到所选模型。'
    : turnFailure?.kind === 'http_error' ? `已送达，执行服务返回 HTTP ${turnFailure.http_status}。`
    : '回复失败';
  const switchPendingDraft = uncheckedDelivery?.request_id === switchRequestForView ? uncheckedDelivery : undefined;
  const switchFailureDetail = switchRecovery?.session === selectedId && switchRecovery?.receipt.request_id === recoverableDraft?.request_id
    ? switchRecovery?.receipt.detail : undefined;
  const switchUnknown = switchRequestForView && (switchReceipt
    ? ['create_unknown', 'check_creation', 'delivery_unknown', 'outcome_unknown', 'not_tracked'].includes(switchReceipt.state)
    : Boolean(executorReceipt || switchPendingDraft?.stoppedWaiting || queueNeedsReconciliation));
  const switchDetailId = useId();
  const copyRecoveryMessage = (text: string) => void copyText(text).then(copied => {
    if (!copied && alive.current) setNotice('无法复制消息');
  }).catch(() => { if (alive.current) setNotice('无法复制消息'); });
  const uncertainOutcome = nativeOutcomeUnknown || queueState?.paused_reason === 'outcome_unknown' || switchReceipt?.state === 'outcome_unknown';
  const pendingConfirmation = switchUnknown ? switchRequestForView
    : uncheckedDelivery?.request_id ?? (queueNeedsReconciliation ? queueState?.active_item_id || selectedId : undefined);
  const confirmationDelayed = useRecoveryDelay(active && !uncertainOutcome ? pendingConfirmation : undefined);
  const confirming = pendingConfirmation && !uncertainOutcome && !confirmationDelayed;
  const switchRecoveryAction = switchUnknown && !confirming && selectedId && switchRequestForView ? <>
    <span role="status">{switchReceipt?.state === 'create_unknown' || executorReceipt ? '新执行器连接中断，暂时无法发送'
      : switchReceipt?.state === 'outcome_unknown' ? '连接中断，回复暂不可用' : '消息可能已发送'}</span>
      <button type="button" className="btn btn-quiet" disabled={Boolean(busy || switchChecking === switchRequestForView)} onClick={async () => {
        setSwitchChecking(switchRequestForView);
        try { await checkSwitchReceipt(selectedId, switchRequestForView, true); }
        catch (reason) {
          if (alive.current && currentConversation.current === selectedId) {
            setSwitchRecovery({ session: selectedId, receipt: { request_id: switchRequestForView,
              state: switchReceipt?.state ?? 'delivery_unknown', detail: managedError(reason).message } });
          }
        } finally { if (alive.current) setSwitchChecking(current => current === switchRequestForView ? undefined : current); }
      }}>核对发送状态</button>
    {switchPendingDraft?.content ? <button type="button" className="btn btn-icon" aria-label="复制消息" title="复制消息"
      onClick={() => copyRecoveryMessage(switchPendingDraft.content!)}><Copy size={14} aria-hidden="true" /></button> : null}
    <button type="button" className="btn btn-icon" aria-label="更多发送操作"
      title="更多发送操作" aria-expanded={openSwitchRecovery === switchRequestForView}
      aria-controls={switchDetailId} onClick={() => setOpenSwitchRecovery(openSwitchRecovery === switchRequestForView ? undefined : switchRequestForView)}>
      <MoreHorizontal size={15} aria-hidden="true" />
    </button></> : null;
  const ordinaryRecovery = !confirming && selectedId && !retired && !selectedDeleted && !stoppingCodexTurn && !waitingForInput && !nativeAuthRequired
    && (uncheckedDelivery && !switchPendingDraft || queueNeedsReconciliation || nativeOutcomeUnknown || (disconnected && showSyncWarning));
  const unresolvedSession = Boolean(uncheckedDelivery && !switchPendingDraft || queueNeedsReconciliation || nativeOutcomeUnknown);
  const ordinaryRecoveryItem = queueState?.items.find(item => item.item_id === queueState.active_item_id);
  const ordinaryRecoveryRequest = ordinaryRecoveryItem?.request_id;
  const ordinaryDiagnostic = ordinaryRecoveryItem?.delivery_error || ordinaryRecoveryItem?.execution_error;
  const ordinaryRecoveryOpen = ordinaryRecovery && openSessionRecovery === selectedId;
  const recoveryBlock = recoveryDeleteError?.session === selectedId ? recoveryDeleteError?.code : undefined;
  const recoveryTitle = nativeOutcomeUnknown || queueState?.paused_reason === 'outcome_unknown' ? '连接中断，回复暂不可用'
    : unresolvedSession ? '消息可能已发送' : '暂时无法同步回复';
  const recoveryText = switchRecoveryAction ? switchPendingDraft?.content : ordinaryRecoveryItem?.content || uncheckedDelivery?.content
    || (nativeOutcomeUnknown ? view.messages.find(row => row.event.event_type === 'message.user'
      && row.event.turn_id === control?.turn_id)?.event.payload.content : undefined);
  const reconnectsNativeSession = selected?.runtime_provider === 'acp.deepseek-harness' && !queueNeedsReconciliation && !uncheckedDelivery;
  const connectionStatus = activeQuestion ? null : switchRecoveryAction || (ordinaryRecovery ? <>
    <span role="status">{recoveryTitle}</span>
      {!reconnectsNativeSession ? <button type="button" className="btn btn-quiet" disabled={Boolean(busy)} onClick={async () => {
        if (uncheckedDelivery) { await reconcilePending(uncheckedDelivery); return; }
        if (ordinaryRecoveryRequest && queueState?.paused_reason === 'delivery_unknown') {
          setBusy('刷新发送状态');
          try { await managedSessions.request(ordinaryRecoveryRequest, true); }
          catch (reason) { setRecoveryDeleteError({ session: selectedId, code: String(reason) }); }
          finally { if (alive.current) { setRefresh(value => value + 1); setBusy(''); } }
          return;
        }
        await reconnect();
      }}>{unresolvedSession ? '核对发送状态' : '刷新状态'}</button> : null}
    {reconnectsNativeSession ? <button type="button" className="btn btn-quiet" disabled={Boolean(busy)}
      onClick={() => void reconnect()}>重新连接</button>
      : unresolvedSession && recoveryText ? <button type="button" className="btn btn-icon" aria-label="复制消息" title="复制消息"
        onClick={() => copyRecoveryMessage(recoveryText)}><Copy size={14} aria-hidden="true" /></button> : null}
    <button type="button" className="btn btn-icon" aria-label="更多发送操作" title="更多发送操作"
      aria-expanded={Boolean(ordinaryRecoveryOpen)} aria-controls={sessionRecoveryId} onClick={() => {
        setOpenSessionRecovery(ordinaryRecoveryOpen ? undefined : selectedId);
        setConfirmRecoveryDelete(undefined);
      }}><MoreHorizontal size={15} aria-hidden="true" /></button></>
    : stoppingCodexTurn ? <span><BusyIndicator />正在等待执行器确认停止</span>
    : activeQuestion ? null : waitingForInput ? <span><Shield size={14} aria-hidden="true" />此会话等待你处理{inputLabels.join('、')}，请在原客户端继续。</span>
    : nativeAuthRequired ? null
    : confirming ? <span><BusyIndicator />正在确认发送状态…</span>
    : showSyncWarning && readbackFailed
      ? <span>暂时无法同步对话，正在重试。</span>
    : syncing ? <span><BusyIndicator />正在同步对话…</span>
    : null);
  const urgentTurnFailure = nativeAuthRequired || nativeOutcomeUnknown;
  const showTurnFailure = Boolean(turnFailureMessage && !connectionStatus && !activeQuestion
    && (urgentTurnFailure || (!queueNeedsReconciliation && !recoverableDraft
      && !(queueState?.paused_reason && queueState.items.some(item => item.state === 'queued')))));
  const restoreSubmissionButton = recoverableDraft && !busy && !uncheckedDelivery && !activeQuestion && !connectionStatus
    && !queueNeedsReconciliation && !urgentTurnFailure
    ? <div className="conversation-composer-status needs-attention" role="status">
      <span>{recoverableDraft.switchFailure === 'create_rejected' ? '目标会话未创建，原消息未送达'
        : recoverableDraft.switchFailure === 'not_delivered' ? recoverableDraft.switchTargetActive
          ? '执行器已切换，首条消息未送达' : '首条消息未送达' : '消息发送失败'}</span>
      <button className="btn btn-quiet" type="button" onClick={() => restoreSubmission(recoverableDraft)}>编辑消息</button>
    </div> : draftCopy?.key.startsWith(`${activeTextDraftKey}:copy:`) && !busy && !uncheckedDelivery && !activeQuestion && !connectionStatus && !showTurnFailure && !queueNeedsReconciliation
    ? <div className="conversation-composer-status needs-attention" role="status">
      <span>另一窗口的草稿已保留</span>
      <button className="btn btn-quiet" type="button" onClick={() => mergeDraftCopy(draftCopy)}>追加到当前草稿</button>
    </div> : null;
  const turnFailureStatus = showTurnFailure ? <section className="conversation-composer-status needs-attention conversation-turn-recovery" aria-label="本轮失败">
    <span role="status"><CircleAlert size={14} aria-hidden="true" />{retryCandidate && retryChoice === retryCandidate.key
      ? '已有草稿，可以把原消息追加到末尾。' : turnFailureMessage}</span>
    {nativeAuthRequired && !selectedDeleted ? <button type="button" className="btn btn-quiet"
      onClick={openExecutorSettings}>管理执行器</button> : retryCandidate && !selectedDeleted ? <>
      <button type="button" className="btn btn-quiet" disabled={Boolean(busy)} onClick={() => {
        if (retryChoice === retryCandidate.key) void editFailedMessage(true);
        else if (canRetryTextTurn) void retryTextTurn();
        else void editFailedMessage();
      }}>{retryChoice === retryCandidate.key ? '追加到草稿' : canRetryTextTurn ? '重试回复' : '编辑消息'}</button>
      {retryChoice === retryCandidate.key ? <button type="button" className="btn btn-quiet" onClick={() => setRetryChoice('')}>取消</button>
        : canRetryTextTurn ? <details className="conversation-toolbar-menu conversation-recovery-actions">
          <summary className="btn btn-icon" aria-label="恢复选项" title="恢复选项" onKeyDown={event => {
            if (event.key === 'Escape') event.currentTarget.closest('details')?.removeAttribute('open');
          }}><MoreHorizontal size={14} aria-hidden="true" /></summary>
          <div className="conversation-toolbar-options">
            <button type="button" className="btn btn-quiet" disabled={Boolean(busy)} onClick={event => {
              event.currentTarget.closest('details')?.removeAttribute('open');
              void editFailedMessage();
            }}>编辑消息</button>
          </div>
        </details> : null}
    </> : null}
  </section> : null;
  const queuedItems = (queueState?.items ?? []).filter(item => item.request_id !== switchRequestForView
    && ['queued','dispatching','delivery_unknown','failed'].includes(item.state)
    || item.native_command === 'compact' && item.state === 'accepted');
  const expandedQueue = Boolean(selectedId && expandedQueueSession === selectedId);
  const recoveryOwnsQueue = Boolean(queueNeedsReconciliation && connectionStatus);
  const showRecoveryQueue = Boolean(switchRecoveryAction
    ? openSwitchRecovery === switchRequestForView : ordinaryRecoveryOpen);
  const visibleQueueItems = queuedItems.filter(item =>
    item.state === 'queued' || item.state === 'accepted' || Boolean(item.steer_request_id));
  const queueShowsPendingSteer = !historyView && (!recoveryOwnsQueue || showRecoveryQueue)
    && visibleQueueItems.some(item => item.steer_request_id);
  const queuedRows = visibleQueueItems.map((item, index) => ({ item, index }));
  let normalQueueRows = 0;
  const previewQueue = queuedRows.filter(({ item }) => {
    if (item.state !== 'queued' || item.steer_request_id || editingInboxItem === `${item.item_id}:${item.revision}`) return true;
    return normalQueueRows++ < 3;
  });
  const hiddenQueueCount = queuedRows.length - previewQueue.length;
  const canResumeQueue = queuedItems.some(item => item.state === 'queued');
  const showQueuePause = Boolean(queueState?.paused_reason && canResumeQueue);
  const queueSteerTurn = canSteer && historyReady && !waitingForInput && !selectedDeleted && !stoppingCodexTurn
    && !pendingDelivery && !queueState?.paused_reason && !queuedItems.some(item => item.steer_request_id) ? view.activeTurn : '';
  function canRetryUndeliveredItem(item: ManagedInboxItem) {
    return Boolean(!busy && !pendingDelivery && !pendingExecutor && !inProgress && !waitingForInput && !queueNeedsReconciliation
      && item.state === 'failed' && !item.turn_id && item.editable && !item.native_command && !item.had_attachments
      && !item.file_references?.length && !item.skill_references?.length && item.content.trim()
      && !queuedItems.some(row => row.state !== 'failed'));
  }

  const switchDetails = switchRecoveryAction && !activeQuestion && openSwitchRecovery === switchRequestForView && selectedId && switchRequestForView
  ? <section className="conversation-switch-recovery" id={switchDetailId} aria-label="切换请求详情">
    <p>状态恢复前，此对话暂时无法发送。</p>
    {switchReceipt?.detail ? <details><summary>技术详情</summary><code>{switchReceipt.detail}</code></details> : null}
    <div>

      {switchPendingDraft?.switchSubmission && !switchPendingDraft.stoppedWaiting ? <button type="button" className="btn btn-quiet"
        disabled={Boolean(busy)} onClick={() => {
          restoreSubmission(switchPendingDraft, true);
          setOpenSwitchRecovery(undefined);
        }}>放入草稿</button> : null}
    </div>
  </section> : null;
  const ordinaryDetails = !switchRecoveryAction && !activeQuestion && ordinaryRecoveryOpen && selectedId
  ? <section className="conversation-switch-recovery" id={sessionRecoveryId} aria-label="会话恢复">
    {ordinaryDiagnostic ? <details>
      <summary>技术详情</summary><code>{ordinaryDiagnostic}</code>
    </details> : null}
    {confirmRecoveryDelete === selectedId ? <p>原请求、未核实的结果和草稿会一起保留。仍可在「已删除」中恢复。</p> : null}
    {recoveryBlock ? <p role="status">{
      recoveryBlock.includes('SESSION_RECOVERY_BACKGROUND') ? '仍有后台终端运行，请在执行活动里停止后再试。'
      : recoveryBlock.includes('SESSION_RECOVERY_LEASE') ? '此会话仍持有工作区写入权。请先处理占用。'
      : recoveryBlock.includes('SESSION_RECOVERY_QUEUE') ? '请先取消待发送的队列消息，再移到已删除。'
      : recoveryBlock.includes('SESSION_RECOVERY_ACTIVE') ? '请先处理仍在运行或等待审批的轮次。'
      : recoveryBlock.includes('SESSION_RECOVERY_ALREADY_RESOLVED') ? '宿主已更新结果。请查看最新会话状态。'
      : '暂时无法读取后台活动，请刷新状态。'
    }</p> : null}
    <div>

      {uncheckedDelivery && !uncheckedDelivery.stoppedWaiting ? <button type="button" className="btn btn-quiet"
        disabled={Boolean(busy)} onClick={() => restoreSubmission(uncheckedDelivery, true)}>放入草稿</button> : null}
      {!uncheckedDelivery && queueNeedsReconciliation && ordinaryRecoveryItem?.content.trim() ? <button type="button" className="btn btn-quiet"
        disabled={Boolean(busy)} onClick={() => applyMessageDraft({ session: selectedId, content: ordinaryRecoveryItem.content,
          mode: 'edit', hadAttachments: ordinaryRecoveryItem.had_attachments,
          skillReferences: ordinaryRecoveryItem.skill_reference_details ?? undefined,
          hadReferences: Boolean(ordinaryRecoveryItem.file_references?.length || ordinaryRecoveryItem.skill_references?.length) })}>放入草稿</button> : null}
      {uncheckedDelivery?.request_id === missingSteerRequest && !uncheckedDelivery?.stoppedWaiting
        ? <button type="button" className="btn btn-quiet" disabled={Boolean(busy)}
          onClick={() => uncheckedDelivery && void reconcilePending(uncheckedDelivery, true)}>恢复追加</button> : null}
      {unresolvedSession && !view.activeTurn ? <button type="button" className="btn btn-quiet"
        disabled={Boolean(busy)} onClick={() => confirmRecoveryDelete === selectedId
          ? void deleteUnresolvedConversation(selectedId) : setConfirmRecoveryDelete(selectedId)}>
        {confirmRecoveryDelete === selectedId ? '确认移到已删除' : '移到已删除'}
      </button> : null}
      {recoveryBlock?.includes('SESSION_RECOVERY_LEASE') ? <button type="button" className="btn btn-quiet"
        disabled={Boolean(busy)} onClick={() => void locateWorkspaceWriter(selectedId)}>查看占用</button> : null}
    </div>
  </section> : null;
  const recoveryFeedback = !selectedDeleted && !activeQuestion && (switchRecoveryAction || ordinaryRecovery)
    ? <div className="conversation-message-feedback" onKeyDown={event => {
      if (event.key !== 'Escape' || !switchDetails && !ordinaryDetails) return;
      event.stopPropagation();
      setOpenSwitchRecovery(undefined);
      setOpenSessionRecovery(undefined);
      setConfirmRecoveryDelete(undefined);
      event.currentTarget.querySelector<HTMLButtonElement>('button[aria-expanded]')?.focus({ preventScroll: true });
    }}>
      <div className="conversation-composer-status needs-attention">{connectionStatus}</div>
      {switchDetails}
      {ordinaryDetails}
    </div> : null;

  const messageFeedback = new Map<number, ReactNode>();
  const undeliveredMessages: ReactNode[] = [];
  const feedbackRequests = new Set<string>();
  function addMessageFeedback(text: string, imageCount: number, key: string, turn: string | null | undefined, content: ReactNode) {
    const message = turn && view.messages.find(row => row.event.event_type === 'message.user' && row.event.turn_id === turn);
    const feedback = <div className="conversation-inline-feedback" key={key}>{content}</div>;
    if (message) {
      messageFeedback.set(message.sequence, <>{messageFeedback.get(message.sequence)}{feedback}</>);
    } else if (text || imageCount) {
      undeliveredMessages.push(<SubmittedMessageBubble key={key} text={text} imageCount={imageCount} feedback={feedback}
        request={key} />);
    } else {
      return false;
    }
    feedbackRequests.add(key);
    return true;
  }
  const recoveryTurn = ordinaryRecoveryItem?.turn_id || (nativeOutcomeUnknown ? control?.turn_id : undefined);
  const deliveryFeedbackInTranscript = Boolean(recoveryFeedback && addMessageFeedback(
    recoveryText || switchPendingDraft?.content || '', ordinaryRecoveryItem?.image_count ?? 0,
    ordinaryRecoveryRequest || switchRequestForView || uncheckedDelivery?.request_id || 'connection',
    recoveryTurn, recoveryFeedback));
  const restoredFeedbackInTranscript = Boolean(restoreSubmissionButton && recoverableDraft
    && addMessageFeedback(recoverableDraft.content ?? '', recoverableDraft.snapshot?.imageGrantIds?.length ?? 0,
      recoverableDraft.request_id, null, <>{restoreSubmissionButton}
      {switchFailureDetail ? <details className="conversation-switch-recovery">
        <summary>技术详情</summary><code>{switchFailureDetail}</code>
      </details> : null}</>));
  const failedItemForLatestTurn = queuedItems.find(item => item.state === 'failed' && item.turn_id && item.turn_id === control?.turn_id);
  const latestFailureHandledByInbox = Boolean(failedItemForLatestTurn?.image_recoverable && !urgentTurnFailure);
  const failedFeedbackInComposer = Boolean(turnFailureStatus && !latestFailureHandledByInbox && !addMessageFeedback(
    '', 0, 'turn-failed', control?.turn_id, turnFailureStatus));
  for (const item of queuedItems) {
    if (selectedDeleted || item.state !== 'failed' || item.request_id === recoverableDraft?.request_id
      || item === failedItemForLatestTurn && turnFailureStatus && !latestFailureHandledByInbox) continue;
    const code = item.command_error || item.delivery_error || item.execution_error;
    const issueText = code ? managedError(code).message : '';
    const explanation = item.turn_id ? issueText || '回复失败'
      : issueText || (item.had_attachments ? '消息未发送，请重新添加附件' : '消息未发送');
    const recoveryProvider = item.execution?.provider || selected?.runtime_provider;
    const setup = Boolean(recoveryProvider && recoveryProvider !== 'himind.builtin');
    const needsLogin = Boolean(code?.includes('AUTH_REQUIRED'));
    const chooseModel = Boolean(code && /MODEL_UNAVAILABLE|MODEL_UNCONFIRMED/.test(code));
    const retry = !needsLogin && !chooseModel && canRetryUndeliveredItem(item);
    const editable = item.editable || item.had_attachments || item.native_command === 'acp';
    const edit = (image = false) => applyMessageDraft({ session: item.session_id, content: item.content, mode: 'edit',
      ...(image ? { imageItem: item } : { hadAttachments: item.had_attachments,
        skillReferences: item.skill_reference_details ?? undefined,
        hadReferences: Boolean(item.file_references?.length || item.skill_references?.length) }) });
    const details = <div className="conversation-composer-status needs-attention">
      <span role="status"><CircleAlert size={14} aria-hidden="true" />{explanation}</span>
      {item.image_recoverable ? <button type="button" className="btn btn-quiet"
        disabled={Boolean(busy || imageBusy || imageDraftBlocksSend || pendingDelivery || selectedImage || selectedGrant || queueNeedsReconciliation)}
        onClick={() => edit(true)}>{code === 'CODEX_IMAGE_INPUT_UNSUPPORTED' ? '换识图模型' : '编辑图文消息'}</button>
        : needsLogin && setup ? <button type="button" className="btn btn-quiet"
          onClick={() => openExecutorSettingsFor(recoveryProvider, item.execution?.instance ?? undefined)}>管理执行器</button>
        : chooseModel && !busy && !pendingDelivery ? <button type="button" className="btn btn-quiet" onClick={() => {
          const picker = draftInput.current?.form?.querySelector<HTMLDetailsElement>('.conversation-composer-model-menu');
          if (picker) { picker.open = true; picker.querySelector('summary')?.focus({ preventScroll: true }); }
        }}>换模型</button>
        : retry ? <button type="button" className="btn btn-quiet" onClick={() => void retryUndeliveredItem(item)}>重试</button>
        : editable ? <button type="button" className="btn btn-quiet" disabled={Boolean(busy || pendingDelivery)}
          onClick={() => edit()}>编辑消息</button> : null}
      <details className="conversation-toolbar-menu conversation-recovery-actions" onKeyDown={event => {
        if (event.key !== 'Escape' || !event.currentTarget.open) return;
        event.stopPropagation();
        event.currentTarget.open = false;
        event.currentTarget.querySelector('summary')?.focus({ preventScroll: true });
      }}>
        <summary className="btn btn-icon" aria-label="更多失败消息操作" title="更多失败消息操作"><MoreHorizontal size={14} aria-hidden="true" /></summary>
        <div className="conversation-toolbar-options">
          {editable && (retry || chooseModel || needsLogin && setup) ? <button type="button" className="btn btn-quiet" onClick={event => {
            event.currentTarget.closest('details')?.removeAttribute('open'); edit();
          }}>编辑消息</button> : null}
          {!sidePane && code?.includes('_WORKSPACE_WRITE_BUSY') ? <button type="button" className="btn btn-quiet"
            disabled={Boolean(busy)} onClick={() => void locateWorkspaceWriter(item.session_id)}>查看占用</button> : null}
          <button type="button" className="btn btn-quiet" disabled={Boolean(busy)}
            onClick={() => void cancelQueuedItem(item)}>移除失败消息</button>
        </div>
      </details>
    </div>;
    addMessageFeedback(item.content, item.image_count ?? 0, item.request_id, item.turn_id, details);
  }
  function selectDraftAccess(value: string) {
    if (!isConversationAccess(provider, value)) return;
    setAccessOverrides({ path: currentPath, choices: { ...accessChoices, [provider]: value } });
  }
  const creationFields = createSettings ? <>
      {provider === 'acp.opencode' ? <>
        <label>配置实例<select aria-label="OpenCode 配置实例" value={opencodeInstance} onChange={event => { const instance = event.target.value; setOpencodeInstance(instance); updateUiState(state => ({ ...state, defaultOpenCodeInstance: instance })); }} disabled={Boolean(busy) || Boolean(pendingCreate) || (!opencodeDirectory && !opencodeProfilesReady)}>
          {!opencodeProfile && !opencodeInstanceStatus ? <option value={opencodeInstance}>{opencodeInstance}（不可用）</option> : null}
          {opencodeDirectory?.instances
            ? opencodeDirectory.instances.map(item => <option key={item.instance_id} value={item.instance_id} disabled={item.state !== 'installed'}>{item.label}{item.state === 'installed' ? '' : ` · ${executorStateLabel[item.state]}`}</option>)
            : opencodeProfiles.items.map(item => <option key={item.provider_id} value={item.provider_id} disabled={!item.enabled}>{item.display_name} · {item.provider_id}{item.enabled ? '' : '（已停用）'}</option>)}
        </select></label>
        {opencodeSelectionIssue ? <p className="workspace-conversations-access-note" role={opencodeProfiles.state === 'error' ? 'alert' : 'status'}>{opencodeSelectionIssue}</p> : null}
        {opencodeInstanceStatus?.resolved_executable || opencodeProfile ? <p className="workspace-conversations-access-note">
          {opencodeInstanceStatus?.resolved_executable || opencodeProfile?.executable}
        </p> : null}
        <button type="button" className="btn conversation-profile-refresh" disabled={Boolean(busy) || Boolean(pendingCreate) || (!opencodeDirectory && opencodeProfiles.state === 'loading')} onClick={() => { setOpencodeProfiles({ project: projectId, state: 'loading', items: [] }); setProfileReload(value => value + 1); void executorDirectory.refresh(true); }}>刷新 OpenCode 配置</button>
      </> : null}
      <button type="button" className="btn conversation-prepare-session" disabled={!canCreate} onClick={() => void createFromComposer('prepare')}>建立会话</button>
  </> : null;
  const menuSession = rowMenu?.session;
  const menuSummary = rowMenu?.summary;
  const canNavigateTurns = !retired && !selectedDeleted && Boolean(selectedId && historyReady);
  const canInspectSkills = active && !selectedDeleted && selected?.runtime_provider === 'personal.codex' && Boolean(selected.workspace_ref);
  const canInspectGit = active && Boolean(selected?.project_id && selected.workspace_ref);
  const canOpenSideChats = !selectedDeleted && scopedStatus?.runtime_capabilities.supports_side_chat && selected?.project_id === projectId;
  const historyStatus = deleted ? 'deleted' : archived ? 'archived' : 'active';
  const historyStatusLabel = archived ? '已归档' : deleted ? '已删除' : '最近';
  const navigationSections = !query && historyStatus === 'active';
  // A restored, older conversation can be outside the first directory page.
  const directoryCatalog = selected && selectedId && navigationSections && !selectedDeleted && !summary?.archived
    && !directory.catalog?.sessions.some(session => session.session_id === selectedId)
    ? { ...(directory.catalog ?? { total: 0 }), sessions: [...(directory.catalog?.sessions ?? []), selected],
      summaries: { ...directory.catalog?.summaries, [selectedId]: summary ?? {
        title: sessionTitle, created_at: '', updated_at: '',
      } } }
    : directory.catalog;
  const [editingDuringQuestion, setEditingDuringQuestion] = useState('');
  const collapsedDraft = Boolean(activeQuestion && editingDuringQuestion !== activeQuestion.id && (!draftInput.current || draftInput.current !== document.activeElement));
  useLayoutEffect(() => {
    if (!activeQuestion) { setEditingDuringQuestion(''); return; }
    if (draftInput.current === document.activeElement) setEditingDuringQuestion(activeQuestion.id);
  }, [activeQuestion?.id]);
  const submission = submissionPolicy({
    retired, question: activeQuestion ? activeQuestion.approval ? 'approval' : 'question' : waitingForInput ? 'external' : null,
    uncertain: Boolean(ordinarySendBlocked || switchUnknown || uncheckedDelivery),
    pending: Boolean(pendingDelivery || firstSwitchRequest || executorReceipt || awaitingStart?.session === selectedId && selectedId),
    stopping: stoppingCodexTurn, working: inProgress, paused: showQueuePause,
    queue: capabilities?.supports_message_queue === true, steer: canSteer,
    grant: Boolean(selectedGrant), context: Boolean(selectedImage || hasDraftReferences),
    blocked: Boolean(!historyReady || busy || executorChoosing || imageBusy || imageDraftBlocksSend),
    empty: !draft.trim() && !hasSendableContext,
  });
  const [historyFilter, setHistoryFilter] = useState<'attention' | 'working' | 'unread' | ''>('');
  const filter = navigationSections && projectNavigation ? historyFilter : '';
  const filteredCatalog = useMemo(() => {
    const buckets = { attention: [] as ManagedSession[], working: [] as ManagedSession[], unread: [] as ManagedSession[] };
    const summaries = { ...directoryCatalog?.summaries };
    for (const [id, row] of workBySession) {
      if (summaries[id]?.deleted || summaries[id]?.archived) continue;
      const work = conversationWorkStatus(row);
      summaries[id] ??= { title: row.title, updated_at: row.updated_at, created_at: '' };
      if (work.needsUser || work.lifecycle === 'unknown' || work.rawStatus === 'turn.failed') buckets.attention.push(row.session);
      else if (work.lifecycle === 'running' || work.lifecycle === 'queued') buckets.working.push(row.session);
      else if (row.turn_state.outcome === 'turn.completed' && readThrough[id] !== undefined
        && row.turn_state.as_of_sequence > readThrough[id]) buckets.unread.push(row.session);
    }
    return { buckets, summaries };
  }, [workBySession, directoryCatalog, readThrough]);
  const buckets = filteredCatalog.buckets;
  const nextAttention = buckets.attention.find(row => row.session_id !== selectedId);
  function visitWork(session: ManagedSession) {
    const row = workBySession.get(session.session_id);
    const request = row?.requests?.find(item => item.turn_id === row.turn_state.active_turn);
    if (openHistorySession({ session, summary: filteredCatalog.summaries[session.session_id], fromAttention: true,
      action: request && { requestId: request.id, turnId: request.turn_id } }) && !historyCanDock) closeHistory();
  }
  useEffect(() => {
    if (!visit || visit.action || !historyReady || waitingForInput || !active) return;
    const item = panel.current?.querySelector<HTMLElement>('.conversation-inline-feedback, .workspace-conversation-inbox, .conversation-switch-recovery');
    if (item && !draftInput.current?.matches(':focus')) item.scrollIntoView({ block: 'nearest' });
  }, [visit, historyReady, waitingForInput, active]);
  const [away, setAway] = useState<{ id: string; through: number; until: number }>();
  const lastVisit = useRef('');
  useLayoutEffect(() => {
    if (!active || !visibleWindow || !selectedId) { lastVisit.current = ''; setAway(undefined); return; }
    if (lastVisit.current === selectedId || !historyReady || !control) return;
    lastVisit.current = selectedId;
    const through = readThrough[selectedId];
    setAway(through !== undefined && control.as_of_sequence > through ? { id: selectedId, through, until: control.as_of_sequence } : undefined);
  }, [active, visibleWindow, selectedId, historyReady, control, readThrough]);
  const newEvents = away && away.id === selectedId ? selectedEvents.filter(row => row.sequence > away.through && row.sequence <= away.until) : [];
  const newAnswers = newEvents.filter(row => row.event.event_type === 'message.assistant');
  const newChanges = away && away.id === selectedId ? changes.filter(change => change.row.sequence > away.through && change.row.sequence <= away.until) : [];
  const directorySessions = directoryCatalog?.sessions ?? [];
  const globalPinned = navigationSections ? directorySessions.filter(session => directoryCatalog?.summaries[session.session_id]?.pinned) : [];
  const globalHistory = navigationSections ? directorySessions.filter(session => !directoryCatalog?.summaries[session.session_id]?.pinned) : directorySessions;
  const recentLimit = 5;
  const recentSessions = !navigationSections ? globalHistory : globalHistory.slice(0, recentLimit);
  const currentRecent = globalHistory.find(session => session.session_id === selectedId);
  const shownRecent = currentRecent && !recentSessions.includes(currentRecent) ? [currentRecent, ...recentSessions] : recentSessions;
  const revealedSession = useRef('');
  useEffect(() => {
    if (!showList) { revealedSession.current = ''; return; }
    if (!selectedId || revealedSession.current === selectedId) return;
    const frame = requestAnimationFrame(() => {
      const list = document.getElementById(listId);
      const rows = list?.querySelectorAll<HTMLElement>('[data-session-row]');
      const row = [...(rows ?? [])].find(item => item.dataset.sessionRow === selectedId && item.getClientRects().length);
      if (!row) return;
      revealedSession.current = selectedId;
      const bounds = list!.querySelector('.conversation-history-rows')?.getBoundingClientRect();
      const box = row.getBoundingClientRect();
      if (bounds && (box.top < bounds.top || box.bottom > bounds.bottom)) row.scrollIntoView({ block: 'nearest' });
    });
    return () => cancelAnimationFrame(frame);
  }, [selectedId, showList, listId, directory.catalog]);
  const rowTitle = (summary?: ConversationSelection['summary']) => summary?.title?.replace(/\s+/g, ' ') || '新对话';
  function renderSessionRows(sessions: ManagedSession[], source = catalog, placement?: 'global' | 'project') {
    return sessions.map(session => {
      const summary = source?.summaries[session.session_id];
      const selection = { session, summary, fromProject: placement === 'project' };
      const title = rowTitle(summary);
      const project = placement === 'global' && session.project_id ? projectLabels?.get(session.project_id) : undefined;
      const isSelected = selectedId === session.session_id;
      const reading = uiState.current?.reading[session.session_id];
      const prefetchAnchor = reading?.follow === false ? reading.anchor : undefined;
      const canPrefetch = active && !sidePane && !isSelected && !summary?.deleted && !deleted
        && session.runtime_provider !== 'himind.builtin' && session.project_id === projectId
        && paths.some(binding => binding.project_id === projectId
          && conversationPathKey(binding.path) === conversationPathKey(session.workspace_ref));
      const row = workBySession.get(session.session_id);
      const work = row && !summary?.deleted ? conversationWorkStatus(row) : undefined;
      const endedWithUnread = work && row?.turn_state.outcome === 'turn.completed'
        && readThrough[session.session_id] !== undefined && row.turn_state.as_of_sequence > readThrough[session.session_id];
      const rowState = work?.needsUser || work?.lifecycle === 'unknown' ? 'waiting' : work?.lifecycle === 'running' || work?.lifecycle === 'queued' ? 'running'
        : work?.rawStatus === 'turn.failed' ? 'failed' : endedWithUnread ? 'unread' : '';
      const stateLabel = rowState === 'unread' ? '未读结果' : rowState ? work?.statusLabel : undefined;
      return <div key={session.session_id} className="conversation-session-item"
      data-secondary={placement === 'project' && (globalPinned.some(row => row.session_id === session.session_id) || shownRecent.some(row => row.session_id === session.session_id))}
      data-selected={Boolean(isSelected)} data-pinned={Boolean(summary?.pinned)} data-menu-open={menuSession?.session_id === session.session_id}>
      <button type="button" className="conversation-session-link" data-session-row={session.session_id} aria-pressed={Boolean(isSelected)} aria-current={isSelected ? 'page' : undefined}
        disabled={Boolean(busy && busy !== '发送消息')} onClick={() => { setRowMenu(null); if (filter === 'attention') { visitWork(session); return; } if (openHistorySession(selection) && !historyCanDock) closeHistory(); }}
        onPointerEnter={canPrefetch ? event => {
          if (event.pointerType === 'mouse') intentPrefetch.hover(session.session_id, prefetchAnchor);
        } : undefined}
        onPointerLeave={intentPrefetch.cancelHover}
        onPointerDown={canPrefetch ? event => {
          if (event.button === 0) intentPrefetch.press(session.session_id, prefetchAnchor);
        } : undefined}
        onContextMenu={event => { event.preventDefault(); openRowMenu(selection, event.currentTarget, { x: event.clientX, y: event.clientY }); }}
        onKeyDown={event => {
          if (event.nativeEvent.isComposing) return;
          if (event.key === 'ContextMenu' || (event.shiftKey && event.key === 'F10')) {
            event.preventDefault();
            openRowMenu(selection, event.currentTarget);
          }
          if (event.key === 'F2' && !summary?.deleted) {
            event.preventDefault();
            renameFromSelection(selection, event.currentTarget);
          }
        }}>
        <strong><ExecutorLogo provider={session.runtime_provider} /><span className="conversation-session-title" title={project ? `${title} · ${project}` : title}>{title}</span>
          {project && (session.project_id !== projectId || sessions.some(other => other !== session && rowTitle(source?.summaries[other.session_id]) === title)) ? <small className="conversation-project-hint">{project}</small> : null}
          {filter && stateLabel ? <small className="conversation-project-hint">{stateLabel}</small> : null}
          {rowState ? <span className={`conversation-session-state is-${rowState}`} title={stateLabel} aria-hidden="true">
            {rowState === 'running' ? <LoaderCircle size={13} /> : rowState === 'waiting' ? <Clock size={13} /> : rowState === 'failed' ? <CircleAlert size={13} /> : null}
          </span> : null}
        </strong>
        <span className="sr-only">{isSelected ? '当前会话 · ' : ''}{project ? `${project} · ` : ''}{timeLabel(summary?.updated_at)} {providerName(session.runtime_provider)}{summary?.pinned ? ' · 已置顶' : ''}{stateLabel ? ` · ${stateLabel}` : ''}</span>
      </button>
      {!summary?.deleted ? <button type="button" className="conversation-session-pin" disabled={Boolean(busy)}
        aria-label={`${summary?.pinned ? '取消置顶' : '置顶'} · ${title}`} aria-pressed={Boolean(summary?.pinned)}
        title={summary?.pinned ? '取消置顶' : '置顶'} onClick={event => {
          actionOrigin.current = event.currentTarget;
          void organize(session, { pinned: !summary?.pinned });
        }}><Pin size={13} fill={summary?.pinned ? 'currentColor' : 'none'} aria-hidden="true" /></button> : null}
      <button type="button" className="conversation-session-more" aria-label={`对话操作 · ${title}`} title="对话操作"
        aria-haspopup="menu" aria-expanded={menuSession?.session_id === session.session_id} disabled={Boolean(busy)}
        onClick={event => rowMenu?.trigger === event.currentTarget ? setRowMenu(null) : openRowMenu(selection, event.currentTarget)}>
        <MoreHorizontal size={16} aria-hidden="true" />
      </button>
    </div>;
    });
  }
  function historySectionProps(key: string) {
    const id = projectNavigation ? key : `${projectId}:${key}`;
    return {
      open: !collapsedHistorySections.has(id),
      onToggle: (event: SyntheticEvent<HTMLDetailsElement>) => {
        const collapsed = !event.currentTarget.open;
        setCollapsedHistorySections(current => {
          if (current.has(id) === collapsed) return current;
          const next = new Set(current);
          if (collapsed) next.add(id);
          else next.delete(id);
          return next;
        });
      },
    };
  }
  function useRowAction(action: (session: ManagedSession, trigger: HTMLElement) => void) {
    if (!rowMenu) return;
    actionOrigin.current = rowMenu.trigger;
    setRowMenu(null);
    rowMenu.trigger.focus({ preventScroll: true });
    if (rowMenu.scope === 'history') sharedSidebar?.activate();
    action(rowMenu.session, rowMenu.trigger);
  }
  function openHeaderPanel(kind: NonNullable<typeof headerPanel>['kind']) {
    useRowAction((session, anchor) => setHeaderPanel({ session: session.session_id, kind, anchor }));
  }
  function closeHeaderPanel() {
    setHeaderPanel(undefined);
    focusSessionAction(headerPanel?.anchor);
  }
  function showSessionDetails(session: ManagedSession, handoff = false) {
    if (selectedId === session.session_id) readingRestore.current = captureReading();
    else if (!openHistorySession({ session, summary: menuSummary, details: !handoff })) return;
    if (!historyCanDock) setCompactHistoryOpen(false);
    if (handoff) { setHandoffCompaction(false); setHandoffBoundary(undefined); setHandoffSource(session.session_id); }
    else setSettingsSession(session.session_id);
  }
  const renderHistoryMenu = (node: ReactNode) => sharedSidebar?.host ? createPortal(node, sharedSidebar.visible ? sharedSidebar.host : document.body) : node;
  const emptyHistory = query ? '没有匹配的对话。' : deleted ? '没有已删除的对话。' : archived ? '还没有归档的对话。' : '暂无其他对话';
  const historySidebar = (<aside id={listId} hidden={!showList} className="workspace-conversations-list" aria-label="对话列表">
        <div className="conversation-history-controls">
        {historyOverlay ? <div className="conversation-history-overlay-heading">
          <h2 className="conversation-history-heading">对话历史</h2>
          <button type="button" className="btn btn-icon" aria-label="返回对话" title="返回对话" onClick={closeHistory}><X size={15} aria-hidden="true" /></button>
        </div> : null}
        {showList ? <>
          {!historyOnly && !sharedSidebar ? <div className="conversation-new-entry">{newConversation}</div> : null}
          {!projectNavigation ? <div className="workspace-conversations-list-head"><Folder size={15} aria-hidden="true" />{workspacePicker || <strong title={projectName}>{projectName}</strong>}</div> : null}
        </> : null}
        <div className="workspace-conversations-filter" hidden={Boolean(sharedSidebar)}>
          <label className="workspace-conversations-search"><Search size={15} aria-hidden="true" /><input ref={historySearch} type="search" aria-label="搜索对话" placeholder="按标题筛选" value={search} maxLength={200} disabled={Boolean(busy)} onChange={event => setSearch(event.target.value)} /></label>
          {projectId && !sidePane ? <button type="button" className="btn btn-icon" aria-label="搜索项目消息" title="搜索当前项目的消息正文"
            onClick={() => { sharedSidebar?.activate(); setProjectSearch(true); }}><Search size={14} aria-hidden="true" /></button> : null}
          <label className="conversation-history-filter" data-filtered={historyStatus !== 'active'}>
            <SlidersHorizontal size={15} aria-hidden="true" />
            <select aria-label="对话状态" title={`对话状态 · ${historyStatusLabel}`} value={historyStatus} disabled={Boolean(busy)} onChange={event => {
            flushReading();
            setSearch(''); setQuery('');
            setArchived(event.target.value === 'archived'); setDeleted(event.target.value === 'deleted');
            }}><option value="active">最近</option><option value="archived">已归档</option><option value="deleted">已删除</option></select>
          </label>
        </div>
        </div>
        {!sharedSidebar && projectNavigation ? <button type="button" className="conversation-project-more" aria-haspopup="dialog"
          onClick={() => setHistoryDirectory(true)}>查看全部会话</button> : null}
        <div className="conversation-history-rows">
        {projectNavigation ? <>
          {navigationSections && (conversationStates || filter) ? <div className="conversation-state-filter" role="group" aria-label="筛选最近对话">
            {([['attention', '需我处理'], ['working', '执行中'], ['unread', '有新结果']] as const).map(([key, label]) =>
              <button key={key} type="button" aria-pressed={filter === key} title={conversationStates?.complete ? '再次点击清除筛选' : '仅统计已加载的对话，再次点击清除筛选'}
                onClick={() => setHistoryFilter(filter === key ? '' : key)}>{label} {buckets[key].length}</button>)}
          </div> : null}
          {filter ? <>
            {renderSessionRows(buckets[filter], { sessions: buckets[filter], summaries: filteredCatalog.summaries, total: buckets[filter].length }, 'global')}
            {!buckets[filter].length ? <p role="status">暂无匹配的对话</p> : null}
            <button type="button" className="conversation-project-more" onClick={() => setHistoryFilter('')}>显示全部</button>
          </> : <>
          {globalPinned.length ? <details className="workspace-conversations-list-section" {...historySectionProps('pinned')}>
            <summary><span>置顶</span><ChevronDown size={13} aria-hidden="true" /></summary>
            {renderSessionRows(globalPinned, directoryCatalog, 'global')}
          </details> : null}
          {directory.loading && !directory.catalog ? <p role="status"><BusyIndicator />读取对话…</p> : null}
          {directory.failed ? <button type="button" className="conversation-project-more" disabled={directory.loading} onClick={directory.retry}>重试读取对话</button> : null}
          {query ? renderSessionRows(globalHistory, directoryCatalog, 'global') : <details className="workspace-conversations-list-section" {...historySectionProps(historyStatus)}>
            <summary><span>{historyStatusLabel}</span><ChevronDown size={13} aria-hidden="true" /></summary>
            {renderSessionRows(shownRecent, directoryCatalog, 'global')}
            {directory.catalog && !globalHistory.length && !directory.catalog.next_cursor ? <p>{emptyHistory}</p> : null}
            {directory.catalog?.next_cursor && !navigationSections ? <button type="button" className="conversation-project-more" disabled={directory.loading} onClick={directory.more}>更多对话</button> : null}
          </details>}
          {navigationSections ? <ConversationProjectList navigation={{
            ...projectNavigation,
            conversationStates,
            onNewChat: id => {
              sharedSidebar?.activate();
              if (id !== projectId) projectNavigation.onNewChat(id);
              else {
                if (projectNavigation.collapsed.has(id)) projectNavigation.onToggle(id);
                openDraft();
              }
            },
          }} currentProject={projectId} revision={reload} enabled={(active || Boolean(sharedSidebar)) && showList} disabled={Boolean(busy)} section={historySectionProps('projects')}
            render={page => renderSessionRows(page.sessions, page, 'project')} /> : null}
          {query && directory.catalog && !globalHistory.length && !directory.catalog.next_cursor ? <p>{emptyHistory}</p> : null}
          {query && directory.catalog?.next_cursor ? <button type="button" className="conversation-project-more" disabled={directory.loading} onClick={directory.more}>更多对话</button> : null}
          </>}
        </> : <>
        {loading && !catalog ? <p role="status"><BusyIndicator />读取对话…</p> : null}
        {[...projectThreads].map(([id, sessions]) => {
          const pinned = !query && historyStatus === 'active'
            ? sessions.filter(session => catalog?.summaries[session.session_id]?.pinned)
            : [];
          const recent = pinned.length ? sessions.filter(session => !catalog?.summaries[session.session_id]?.pinned) : sessions;
          return <Fragment key={id}>
            {includeChildren ? <h3 className="workspace-conversations-list-group" title={projectLabels?.get(id)}>{projectLabels?.get(id) || projectName}</h3> : null}
            {pinned.length ? <details className="workspace-conversations-list-section" {...historySectionProps(`${id}:pinned`)}>
              <summary><span>置顶</span><ChevronDown size={13} aria-hidden="true" /></summary>
              {renderSessionRows(pinned)}
            </details> : null}
            {query ? renderSessionRows(sessions) : recent.length ? <details className="workspace-conversations-list-section" {...historySectionProps(`${id}:${historyStatus}`)}>
              <summary><span>{historyStatusLabel}</span><ChevronDown size={13} aria-hidden="true" /></summary>
              {renderSessionRows(recent)}
            </details> : null}
          </Fragment>;
        })}
        {!loading && !catalogIssue && !catalog?.sessions.length && !catalog?.next_cursor ? <p>{query ? '没有匹配的对话。' : deleted ? '没有已删除的对话。' : archived ? '还没有归档的对话。' : '还没有对话，发送消息即可新建。'}</p> : null}
        {catalog?.next_cursor ? <button className="btn" type="button" disabled={Boolean(busy)} onClick={() => void moreSessions()}>更多对话</button> : null}
        </>}
        </div>
      </aside>);
  return <section ref={panel} className={`workspace-conversations${sidePane ? ' workspace-conversations-side' : ''}`} aria-label={sidePane ? '侧会话对话' : '项目对话'} onKeyDown={event => {
    if (!event.defaultPrevented && !event.nativeEvent.isComposing && (event.ctrlKey || event.metaKey)
      && !event.shiftKey && !event.altKey && event.key.toLowerCase() === 'f' && selectedId && !historyOnly) {
      event.preventDefault();
      event.stopPropagation();
      if (findSession !== selectedId) findOrigin.current = document.activeElement instanceof HTMLElement ? document.activeElement : null;
      setFindSession(selectedId);
      requestAnimationFrame(() => panel.current?.querySelector<HTMLInputElement>('.conversation-find input')?.focus());
    }
    if (event.key === 'Escape' && !event.defaultPrevented && !event.nativeEvent.isComposing && historyView) {
      event.preventDefault();
      closeHistory();
    }
  }}>
    {historyOnly ? <div className="workspace-conversations-toolbar">
      <div className="conversation-workspace-row">
        {historyToggle}
        <h2 className="conversation-history-heading" tabIndex={-1} data-conversation-entry>对话历史</h2>
        {newConversation}
      </div>
    </div> : null}
    {active && projectSearch ? <ProjectMessageSearch project={projectId} allAvailable={Boolean(projectNavigation)}
      projectLabels={projectLabels} onClose={() => setProjectSearch(false)}
      onOpen={match => void openProjectMatch(match, Boolean(match.project_id))} /> : null}
    {active && deliveryDialog ? <ConversationDelivery key={deliveryDialog.session} {...deliveryDialog}
      onClose={() => { setDeliveryDialog(undefined); focusSessionAction(); }}
      onSaved={() => {
        setDeliveryDialog(undefined);
        setNotice('交付记录已保存。');
        setReload(value => value + 1);
        focusSessionAction();
      }} /> : null}
    <input ref={documentPicker} type="file" hidden accept=".txt,.md,.log,.csv,.pdf" onChange={event => {
      const file = event.currentTarget.files?.[0];
      event.currentTarget.value = '';
      if (file) void importDocument(file);
    }} />
    {active && showPromptSnippets ? <ConversationPromptSnippets key={projectId} project={projectId}
      onClose={() => setShowPromptSnippets(false)} onInsert={text => {
        const current = selectedId ? uiState.current?.drafts[selectedId]
          : uiState.current?.firstDrafts?.[conversationDraftKey(currentPath, draftRequestFor(currentPath))];
        const combined = retryDraft(current ?? '', text, true);
        if (combined.state !== 'ready') return '合并后超过 32000 字，请缩短当前草稿。';
        if (selectedId) saveDraft(selectedId, combined.content);
        else saveFirstDraft(currentPath, combined.content);
        if (!flushDrafts()) return '暂时无法保存草稿。';
      }} /> : null}
    {active && createSettings && compact ? <ModalSurface className="conversation-settings-drawer" titleId={createSettingsHeadingId} onClose={closeCreateSettings} dismissOnBackdrop>
      <section id={createSettingsId} className="workspace-conversation-settings" aria-labelledby={createSettingsHeadingId}>
        <header className="workspace-conversation-settings-toolbar">
          <h3 id={createSettingsHeadingId} tabIndex={-1} data-initial-focus>OpenCode 运行配置</h3>
          <div className="workspace-conversation-settings-actions"><button type="button" className="btn btn-icon" aria-label="关闭 OpenCode 运行配置" onClick={closeCreateSettings}><X size={17} aria-hidden="true" /></button></div>
        </header>
        <div className="workspace-conversation-settings-body conversation-create-fields">{creationFields}</div>
      </section>
    </ModalSurface> : null}
    {active && historyDirectory ? <ConversationHistoryDirectory onClose={() => setHistoryDirectory(false)} onSelect={selection => openHistorySession(selection)}
      fallbackFocus={() => listToggle.current}
      search={projectNavigation && !sidePane ? {
        project: projectId,
        session: !retired && !selectedDeleted && historyReady ? selectedId || undefined : undefined,
        revision: displayedRevision.current?.session === selectedId ? displayedRevision.current?.revision ?? 0 : 0,
        projects: projectNavigation.projects.map(project => ({ id: project.id, label: projectLabels?.get(project.id) || project.name,
          parent: project.parent_id ? projectLabels?.get(project.parent_id) : undefined })),
        onProject: id => projectNavigation.onOpenProject?.(id),
        onMessage: match => { void openProjectMatch(match, Boolean(match.project_id)); },
      } : undefined} /> : null}
    {settingsPanel ? <ConversationDetailsPopover anchor={actionOrigin.current} titleId={settingsHeadingId} onClose={closeSessionSettings}
      onDismiss={() => setSettingsSession('')}>{settingsPanel}</ConversationDetailsPopover> : null}
    {active && !historyOnly && selectedId && headerPanel?.session === selectedId ? <>
      {headerPanel.kind === 'turns' && canNavigateTurns ? <ConversationTurnNavigator key={selectedId} session={selectedId}
        revision={scopedStatus?.history_revision ?? 0} bookmarks={selectedBookmarks} onLocate={(sequence, kind) => void locateMessage(sequence, kind, true)}
        anchor={headerPanel.anchor} onClose={closeHeaderPanel} onDismiss={() => setHeaderPanel(undefined)} /> : null}
      {headerPanel.kind === 'skills' && canInspectSkills ? <ConversationTools key={selectedId} sessionId={selectedId} onManageSkills={onManageSkills}
        anchor={headerPanel.anchor} onClose={closeHeaderPanel} onDismiss={() => setHeaderPanel(undefined)} /> : null}
      {headerPanel.kind === 'git' && selected?.project_id && selected.workspace_ref && canInspectGit ? <ConversationGitWorkspaceButton
        project={selected.project_id} revision={projectNavigation?.registryRevision} workspace={selected.workspace_ref}
        label={projectLabels?.get(selected.project_id) || projectName} snapshot={conversationStates} onSelect={openHistorySession}
        menuPanel={{ anchor: headerPanel.anchor, onClose: closeHeaderPanel, onDismiss: () => setHeaderPanel(undefined) }} /> : null}
    </> : null}
    {!reviewDocked && reviewPanel ? <ModalSurface className={`conversation-settings-drawer conversation-result-drawer conversation-workspace-overlay${reviewExpanded ? ' is-expanded' : ''}`} titleId={reviewTitleId} onClose={closeReview}
      fallbackFocus={() => reviewToggle.current} dismissOnBackdrop>{reviewPanel}</ModalSurface> : null}
    {active && revertTurn ? <ModalSurface className="conversation-folder-dialog conversation-delete-dialog" titleId={revertDialogId}
      onClose={() => { setRevertTurn(''); setRevertEdit(undefined); }}>
      <form onSubmit={event => { event.preventDefault(); void applyRevert(); }}>
        <header className="modal-head"><strong id={revertDialogId}>{revertEdit === undefined ? '回到这一轮前' : '从这里编辑'}</strong></header>
        <div className="conversation-folder-body"><p>仅撤回本轮及之后的对话，文件保留。</p>
          {selectedId && !selectedDeleted && !historyView && <button type="button" className="btn btn-quiet" onClick={() => {
            setRevertTurn(''); setRevertEdit(undefined);
            setWorkspace({ ...activateWorkspaceTab({ ...workspace, open: true }, 'changes'), changeSource: 'session' });
          }}>查看可恢复文件</button>}
          {revertEdit !== undefined ? <><p>{draft ? '原问题将追加到当前草稿。' : '原问题将放入输入框，编辑后可发送。'}</p>
            <p className="conversation-revert-preview">{revertEdit}</p></> : null}</div>
        <footer className="modal-actions">
          <button className="btn" type="button" data-initial-focus onClick={() => { setRevertTurn(''); setRevertEdit(undefined); }}>取消</button>
          <button className="btn btn-primary" type="submit" disabled={revertEdit !== undefined && retryDraft(draft, revertEdit, true).state !== 'ready'}>{revertEdit === undefined ? '撤回消息' : '撤回并编辑'}</button>
        </footer>
      </form>
    </ModalSurface> : null}
    {active && rowDialog ? <ModalSurface className="conversation-folder-dialog conversation-delete-dialog" titleId={rowDialogHeadingId}
      onClose={() => { if (!busy) setRowDialog(null); }} fallbackFocus={() => rowDialog.trigger.isConnected ? rowDialog.trigger : listToggle.current}>
      <form onSubmit={event => {
        event.preventDefault();
        void organize(rowDialog.session, rowDialog.kind === 'rename' ? { title: rename.trim() } : { deleted: true });
      }}>
        <header className="modal-head"><strong id={rowDialogHeadingId}>{rowDialog.kind === 'rename' ? '重命名对话' : '删除对话？'}</strong></header>
        <div className="conversation-folder-body">
          {rowDialog.kind === 'rename' ? <label className="conversation-rename-field">会话标题
            <input data-initial-focus value={rename} maxLength={120} disabled={Boolean(busy)} placeholder="留空恢复默认标题" onChange={event => setRename(event.target.value)} />
          </label> : <p>「{rowTitle(rowDialog.summary)}」将移至「已删除」。可从那里恢复，原生记录保留。</p>}
          {issue ? <WorkspaceFeedback issue={issue} /> : null}
        </div>
        <footer className="modal-actions">
          <button type="button" className="btn" data-initial-focus={rowDialog.kind === 'delete' ? true : undefined} disabled={Boolean(busy)} onClick={() => setRowDialog(null)}>取消</button>
          <button type="submit" className={rowDialog.kind === 'delete' ? 'btn btn-danger' : 'btn btn-primary'} disabled={Boolean(busy)}>{rowDialog.kind === 'rename' ? '保存' : '删除'}</button>
        </footer>
      </form>
    </ModalSurface> : null}
    {catalogIssue ? !catalogFeedbackInComposer && catalogFeedback : issue && !rowDialog
      && !(queueShowsPendingSteer && issue.message === '追加结果待核对。已暂停派发，避免重复发送。')
      && !uncheckedDelivery && !activeQuestion && !recoveryFeedback && !restoredFeedbackInTranscript && !(pendingCreate && !selectedId) ? <WorkspaceFeedback issue={issue}
        onRetry={selectedId && !sidePane && issue.detail?.includes('_WORKSPACE_WRITE_BUSY') ? () => void locateWorkspaceWriter(selectedId) : undefined}
        retryLabel="查看占用" /> : null}
    <div className="workspace-conversations-feedback" role="status">{busy && !['发送消息', '建立会话', '切换模型', '更新对话执行器'].includes(busy) ? <><BusyIndicator />{busy}…</> : stateWarning || (reasoning.error && '推理强度暂未保存到本机。') || noticeText || (!selectedId && provider === 'acp.opencode' ? opencodeSelectionIssue : '')}</div>
    {pendingCreate && showCreateRecovery ? <div className="workspace-conversations-pending">
      <span>{pendingCreate.hostFirstSend ? '连接中断，首条消息可能已发送。' : '连接中断，新对话尚未打开。'}</span>
      <button className="btn" type="button" disabled={Boolean(busy)} onClick={() => void reconcilePending(pendingCreate)}>刷新状态</button>
      {!pendingCreate.hostFirstSend || unresolvedCreate === pendingCreate.request_id ? <button className="btn" type="button" disabled={Boolean(busy)}
        onClick={() => stopWaitingForCreate(pendingCreate)}>结束等待</button> : null}
    </div> : null}
    <div className={`workspace-conversations-body${historyDocked ? '' : ' is-single-pane'}${historyOverlay ? ' has-history-overlay' : ''}`}
      style={{ '--history-pane-width': `${visibleHistoryWidth}px` } as CSSProperties}>
      {historyOverlay ? <div className="conversation-history-scrim" aria-hidden="true" onClick={closeHistory} /> : null}
      {sharedSidebar ? sharedSidebar.host ? createPortal(historySidebar, sharedSidebar.host) : null : historySidebar}
      {rowMenu && menuSession && active ? renderHistoryMenu(<div ref={rowMenuElement} className={`conversation-row-menu${sharedSidebar ? ' in-main-sidebar' : ''}`} role="menu" aria-label={`对话操作 · ${rowTitle(menuSummary)}`}
        onKeyDown={event => {
          if (event.nativeEvent.isComposing) return;
          if (rowMenu.page && event.key === 'ArrowLeft') {
            event.preventDefault();
            setRowMenu({ ...rowMenu, page: undefined });
            return;
          }
          if (event.key === 'Escape' || event.key === 'Tab') {
            if (event.key === 'Escape') { event.preventDefault(); event.stopPropagation(); }
            setRowMenu(null);
            rowMenu.trigger.focus({ preventScroll: true });
          } else navigateMenu(event);
        }}>
        {rowMenu.page ? <>
          <button type="button" role="menuitem" onClick={() => setRowMenu({ ...rowMenu, page: undefined })}>
            <ArrowLeft size={15} aria-hidden="true" />返回
          </button>
          <hr />
          {rowMenu.page === 'export' ? <>
            <button type="button" role="menuitem" disabled={Boolean(busy)} onClick={() => useRowAction(session => void downloadConversation(session, 'md'))}>
              <FileCode2 size={15} aria-hidden="true" />导出 Markdown
            </button>
            <button type="button" role="menuitem" disabled={Boolean(busy)} onClick={() => useRowAction(session => void downloadConversation(session, 'json'))}>
              <FileCode2 size={15} aria-hidden="true" />导出 JSON
            </button>
          </> : rowMenu.page === 'tools' ? <>
            {canInspectSkills ? <button type="button" role="menuitem" onClick={() => openHeaderPanel('skills')}><BookOpen size={15} aria-hidden="true" />技能与工具</button> : null}
            {canInspectGit ? <button type="button" role="menuitem" onClick={() => openHeaderPanel('git')}><GitFork size={15} aria-hidden="true" />当前工作区</button> : null}
          </> : <>
            <button type="button" role="menuitem" disabled={Boolean(busy || pendingSideChat)}
              onClick={() => useRowAction(() => void createOrCheckChildConversation())}><Plus size={15} aria-hidden="true" />新建侧会话</button>
            {sideChat?.children.map(child => <button key={child.session_id} type="button" role="menuitem" title={child.title} disabled={Boolean(busy)}
              onClick={() => useRowAction(() => void openRelatedConversation(child.session_id))}><MessageSquarePlus size={15} aria-hidden="true" /><span className="conversation-menu-title">{child.title}</span></button>)}
          </>}
        </> : rowMenu.scope === 'actions' ? <>
          {canNavigateTurns ? <>
            <button type="button" role="menuitem" onClick={() => useRowAction((session, trigger) => {
              findOrigin.current = trigger;
              setFindSession(session.session_id);
              requestAnimationFrame(() => panel.current?.querySelector<HTMLInputElement>('.conversation-find input')?.focus());
            })}><Search size={15} aria-hidden="true" />查找对话内容</button>
            <button type="button" role="menuitem" onClick={() => openHeaderPanel('turns')}><List size={15} aria-hidden="true" />轮次导航</button>
          </> : null}
          {canOpenSideChats ? sideChat?.children.length ? <button type="button" role="menuitem"
            onClick={() => setRowMenu({ ...rowMenu, page: 'side' })}><MessageSquarePlus size={15} aria-hidden="true" />侧会话<ChevronRight size={14} aria-hidden="true" className="conversation-menu-chevron" /></button>
            : <button type="button" role="menuitem" disabled={Boolean(busy || pendingSideChat)}
              onClick={() => useRowAction(() => void createOrCheckChildConversation())}><MessageSquarePlus size={15} aria-hidden="true" />新建侧会话</button> : null}
          {canInspectSkills || canInspectGit ? <button type="button" role="menuitem" onClick={() => setRowMenu({ ...rowMenu, page: 'tools' })}>
            <SlidersHorizontal size={15} aria-hidden="true" />工具与工作区<ChevronRight size={14} aria-hidden="true" className="conversation-menu-chevron" />
          </button> : null}
          <button type="button" role="menuitem" onClick={() => setRowMenu({ ...rowMenu, page: 'export' })}>
            <FileCode2 size={15} aria-hidden="true" />导出对话…<ChevronRight size={14} aria-hidden="true" className="conversation-menu-chevron" />
          </button>
          <button type="button" role="menuitem" onClick={() => useRowAction(session => showSessionDetails(session))}>
            <Info size={15} aria-hidden="true" />会话详情
          </button>
        </> : menuSummary?.deleted || (rowMenu.scope === 'history' ? deleted : selectedDeleted) ? <button type="button" role="menuitem" onClick={() => useRowAction(session => void organize(session, { deleted: false }))}>
          <RotateCcw size={15} aria-hidden="true" />恢复已删除的对话
        </button> : <>
          <button type="button" role="menuitem" onClick={() => useRowAction((session, trigger) => renameFromSelection({ session, summary: menuSummary }, trigger))}>
            <Pencil size={15} aria-hidden="true" />重命名
          </button>
          <button type="button" role="menuitem" onClick={() => useRowAction(session => void organize(session, { pinned: !menuSummary?.pinned }))}>
            <Pin size={15} aria-hidden="true" />{menuSummary?.pinned ? '取消置顶' : '置顶'}
          </button>
          <button type="button" role="menuitem" onClick={() => useRowAction(session => void organize(session, { archived: !menuSummary?.archived }))}>
            <Archive size={15} aria-hidden="true" />{menuSummary?.archived ? '恢复会话' : '归档'}
          </button>
          <button type="button" role="menuitem" disabled={Boolean(busy)} onClick={() => useRowAction(session => {
            setDeliveryDialog({ session: session.session_id, title: rowTitle(menuSummary) });
          })}><Check size={15} aria-hidden="true" />{menuSummary?.completed ? '交付记录' : '标记任务完成'}</button>
          {menuSummary?.completed ? <button type="button" role="menuitem" disabled={Boolean(busy)}
            onClick={() => useRowAction(async session => {
              setBusy('更新任务状态');
              try {
                await managedSessions.markTaskComplete(session.session_id, false);
                setNotice('任务已重新打开。');
                setReload(value => value + 1);
              } catch (reason) { setIssue(managedError(reason)); }
              finally { setBusy(''); focusSessionAction(); }
            })}><RotateCcw size={15} aria-hidden="true" />重新打开任务</button> : null}
          <button type="button" role="menuitem" disabled={menuSession.project_id !== projectId}
            onClick={() => useRowAction(session => showSessionDetails(session, true))}><ArrowRight size={15} aria-hidden="true" />交接到另一对话</button>
          {menuSession.session_id === selectedId && scopedStatus?.native_commands?.includes('compact') && !pendingExecutor && !inProgress && !pendingDelivery ? <button
            type="button" role="menuitem" disabled={Boolean(busy)} onClick={() => useRowAction(session => {
              setHandoffBoundary(undefined); setHandoffCompaction(true); setHandoffSource(session.session_id);
            })}><FileCode2 size={15} aria-hidden="true" />压缩前保留交接</button> : null}
          {menuSession.session_id === selectedId && readCompactionContext() ? <button type="button" role="menuitem"
            disabled={Boolean(busy)} onClick={() => useRowAction(() => void restoreCompactionHandoff())}>
            <ArrowRight size={15} aria-hidden="true" />取回压缩前的交接</button> : null}
          {rowMenu.scope === 'history' ? <>
            <button type="button" role="menuitem" onClick={() => useRowAction(session => showSessionDetails(session))}>
              <Info size={15} aria-hidden="true" />会话详情
            </button>
            <button type="button" role="menuitem" disabled={Boolean(busy)} onClick={() => setRowMenu({ ...rowMenu, page: 'export' })}>
              <FileCode2 size={15} aria-hidden="true" />导出对话…<ChevronRight size={14} aria-hidden="true" className="conversation-menu-chevron" />
            </button>
          </> : null}
          <hr />
          <button type="button" role="menuitem" className="conversation-row-menu-danger"
            disabled={menuSession.session_id === selectedId && (!historyReady || inProgress || waitingForInput || Boolean(pendingDelivery))}
            onClick={() => useRowAction((session, trigger) => setRowDialog({ kind: 'delete', session, summary: menuSummary, trigger }))}>
            <Trash2 size={15} aria-hidden="true" />删除对话
          </button>
        </>}
      </div>) : null}
      {historyDocked ? <PanelSplitter label="调整对话历史宽度" controls={listId} width={visibleHistoryWidth}
        min={historySize.min} max={maxHistoryWidth} defaultWidth={historySize.initial} side="left"
        onResize={width => changePaneWidth('history', width)} onSave={width => changePaneWidth('history', width, true)} /> : null}
      {selected ? <div className="workspace-conversation-stage" hidden={historyOnly} inert={historyOverlay}>
        <div className={`workspace-conversation-stage-grid${reviewDocked ? ' has-result-panel' : ''}`}
          style={reviewDocked ? workspaceWidth : undefined}
          onKeyDown={event => {
            if (reviewDocked && !event.defaultPrevented && event.key === 'Escape' && !event.nativeEvent.isComposing) {
              event.preventDefault();
              event.stopPropagation();
              closeReview();
            }
          }}>
        <div className="workspace-conversation">
          {!historyOnly ? <div className="conversation-session-row conversation-reading-header">
            <header className="workspace-conversation-head">
              {historyToggle}
                {!sidePane && sourceConversation && !selectedDeleted ? <button type="button" className="btn btn-icon"
                  aria-label="返回来源会话" title="返回来源会话" disabled={Boolean(busy)}
                  onClick={() => void openRelatedConversation(sourceConversation)}>
                  <ArrowLeft size={16} aria-hidden="true" />
                </button> : null}
              <div className="workspace-conversation-heading">
                {inlineTitle && inlineTitle.id === selectedId ? <input className="conversation-inline-title"
                  aria-label="会话标题" autoFocus maxLength={120} defaultValue={inlineTitle.initial}
                  onFocus={event => event.currentTarget.select()} placeholder="留空恢复默认标题"
                  onBlur={event => {
                    const next = event.currentTarget.value.trim();
                    setInlineTitle(undefined);
                    if (event.currentTarget.dataset.cancel !== 'true' && next !== inlineTitle.initial && !busy) {
                      void organize(selected, { title: next }, true);
                    }
                  }} onKeyDown={event => {
                    if (event.nativeEvent.isComposing || event.keyCode === 229 || !['Escape', 'Enter'].includes(event.key)) return;
                    event.preventDefault(); event.stopPropagation();
                    if (event.key === 'Escape') event.currentTarget.dataset.cancel = 'true';
                    const heading = event.currentTarget.parentElement;
                    event.currentTarget.blur();
                    requestAnimationFrame(() => heading?.querySelector('h2')?.focus({ preventScroll: true }));
                  }} /> : <h2 tabIndex={sidePane || selectedDeleted ? -1 : 0} data-conversation-entry title={sessionTitle}
                  onDoubleClick={() => { if (!sidePane && !selectedDeleted && !busy) setInlineTitle({ id: selected.session_id, initial: sessionTitle }); }}
                  onKeyDown={event => {
                    if (event.key === 'F2' && !sidePane && !selectedDeleted && !busy) {
                      event.preventDefault(); setInlineTitle({ id: selected.session_id, initial: sessionTitle });
                    }
                   }}>{sessionTitle}</h2>}
                 {!sidePane && inlineTitle?.id !== selectedId ? <button type="button" className="btn btn-icon conversation-title-menu conversation-manage-trigger"
                   aria-label="管理会话" title="管理会话" aria-haspopup="menu" aria-expanded={rowMenu?.scope === 'manage'}
                   onClick={event => openRowMenu({ session: selected, summary }, event.currentTarget, undefined, 'manage')}>
                   <ChevronDown size={14} aria-hidden="true" />
                 </button> : null}
                 {headerContext}
               </div>
              {!sidePane ? <div className="workspace-conversation-actions" role="group" aria-label="会话快捷操作">
                {!selectedDeleted ? <button type="button" className="btn btn-icon conversation-title-menu" aria-label="会话操作" title="会话操作"
                  aria-haspopup="menu" aria-expanded={rowMenu?.scope === 'actions'}
                  onClick={event => openRowMenu({ session: selected, summary }, event.currentTarget, undefined, 'actions')}>
                  <MoreHorizontal size={16} aria-hidden="true" />
                </button> : null}
                {latestChange ? <button type="button" className="btn btn-icon conversation-change-shortcut" aria-label="查看变更"
                  aria-expanded={reviewOpen && workspace.active === 'changes'} title="查看本轮变更"
                  onClick={event => openConversationResult(latestChange.row.sequence, event.currentTarget)}>
                  <List size={16} strokeWidth={1.65} aria-hidden="true" /><span>变更 {latestChange.review.kind === 'native_patch' ? latestChange.review.changes.length : 1}</span>
                </button> : null}
                {active && !historyView && !selectedDeleted && !retired && historyReady && <ConversationOverview
                  key={selectedId} events={anchoredAboveLatest ? emptyEvents : selectedEvents} workspace={selected?.workspace_ref} related={sideChat} work={workBySession} results={results} busy={Boolean(busy)}
                  attention={waitingForInput || unresolvedSession} queued={queuedRows.length}
                  progress={activeQuestion ? '等待你处理' : waitingForInput ? '请在原客户端处理' : unresolvedSession ? '发送状态待核对' : stoppingCodexTurn ? '正在停止' : inProgress ? '执行中' : showTurnFailure ? '回复失败' : ''}
                  onCurrent={activeQuestion ? () => {
                    const request = panel.current?.querySelector<HTMLElement>(`[data-native-request-id="${CSS.escape(activeQuestion.id)}"]`);
                    request?.focus({ preventScroll: true }); request?.scrollIntoView({ block: 'nearest' });
                  } : inProgress && !waitingForInput && !unresolvedSession ? () => latestMessages() : undefined}
                  onRelated={id => void openRelatedConversation(id)} onResult={openConversationResult} />}
                {workspaceTrigger}
              </div> : null}
            </header>
          </div> : null}

        <div className="workspace-conversation-content">

          {findSession === selectedId && selectedId ? <ConversationFind key={`find:${selectedId}`} session={selectedId}
            revision={scopedStatus?.history_revision ?? 0} onLocate={sequence => void locateMessage(sequence)}
            onSearchProject={projectId && sharedSidebar && !sidePane ? () => setProjectSearch(true) : undefined}
            onClose={closeFind} /> : null}

          {active && handoffSource === selectedId ? <ManagedConversationHandoff key={`handoff:${handoffSource}`} projectId={projectId} source={selected}
            boundary={handoffBoundary} close={closeHandoff} stage={stageHandoff} stageNew={handoffBoundary ? stageNewHandoff : undefined}
            existingNewDraft={Boolean(firstDrafts[conversationDraftKey(selected.workspace_ref ?? undefined)])}
            compact={handoffCompaction ? compactWithHandoff : undefined} /> : null}
          {visit && nextAttention && !waitingForInput && !unresolvedSession && !showQueuePause && <div className="conversation-return-summary">
            <button type="button" className="btn btn-quiet" onClick={() => visitWork(nextAttention)}>下一条待办 · {filteredCatalog.summaries[nextAttention.session_id].title}</button>
          </div>}
          {away?.id === selectedId && (newAnswers.length || newChanges.length || activeQuestion) && away ? <div className="conversation-return-summary">
            <span>离开后 · {newAnswers.length} 条回复 · {newChanges.length} 项变更{activeQuestion ? ' · 需要你处理' : ''}</span>
            <button type="button" className="btn btn-quiet" onClick={() => {
              if (activeQuestion) panel.current?.querySelector<HTMLElement>('[data-native-request-id]')?.focus();
              else if (newAnswers[0]) void locateMessage(newAnswers[0].sequence);
              else latestMessages();
              setAway(undefined);
            }}>查看</button>
            <button type="button" className="btn btn-icon" aria-label="关闭变化摘要" onClick={() => setAway(undefined)}><X size={14} /></button>
          </div> : null}
          {missionAllowed && selected.workspace_ref && <ConversationMissions key={'mission:'+JSON.stringify([projectId,selected.session_id,selected.workspace_ref])}
            active={active} project={projectId} projectLabel={projectLabels?.get(projectId)||directoryName(selected.workspace_ref)}
            session={selected.session_id} root={selected.workspace_ref} rows={view.messages} access={capabilities?.execution_access}
            text={draft} composing={missionSource===selected.session_id} start={startMission} close={()=>setMissionSource(undefined)}
            open={onOpenMission} openRun={onOpenWorkflowRun} suggest={!blockMission && !inProgress}
            review={lastReply && !inProgress && !blockMission ? ()=>{setMissionSource(undefined); setReviewTarget(lastReply);} : undefined}
            insert={blockMission ? undefined : content=>applyMessageDraft({session:selected.session_id,mode:'edit',content},true)}/>}
          {!sidePane && !selectedDeleted && !retired && selected.project_id === projectId && selected.workspace_ref && <ConversationDelegation
            key={'review:' + selected.session_id} session={selected} target={reviewTarget?.session_id === selectedId ? reviewTarget : undefined}
            close={() => setReviewTarget(undefined)} work={workBySession} reply={!busy && historyReady && !inProgress ? lastReply : undefined}
            providers={managedCreatableProviders.filter(id => id !== selected.runtime_provider && isConversationAccess(id, 'read_only')
              && executorDirectory.rows?.find(row => row.provider_id === id)?.state !== 'missing'
              && (id !== 'acp.opencode' || opencodeSelectionReady) && (id !== 'acp.workbuddy' || workBuddySelectionReady))}
            instance={opencodeInstance} refresh={() => setReload(value => value + 1)}
            open={id => void openRelatedConversation(id)} bring={(id, text) => void bringReview(id, text)} />}
          {pendingSideChat && !selectedDeleted && showSideRecovery ? <div className="workspace-conversations-pending">
            <span role="status">暂时无法确认侧会话是否已创建。</span>
            <button className="btn" type="button" disabled={Boolean(busy)} onClick={() => void createOrCheckChildConversation(pendingSideChat)}>核对侧会话</button>
          </div> : null}
          {pendingFork && !selectedDeleted ? <div className="workspace-conversations-pending">
            <span>新对话尚未打开。</span>
            <button className="btn" type="button" disabled={Boolean(busy)} onClick={() => void createOrCheckChildConversation(pendingFork)}>查看新对话</button>
          </div> : null}
          {pendingRevertId && !selectedDeleted ? <div className="workspace-conversations-pending">
            <span>暂时无法确认对话已更新。</span>
            <button className="btn" type="button" disabled={Boolean(busy)} onClick={() => void applyRevert(pendingRevertId)}>刷新对话</button>
          </div> : null}
          {active && canLinkArtifact && artifactPicker && artifactPicker.source.session_id === selectedId ? <ManagedWorkflowArtifactPicker
            key={`${selectedId}:${artifactPicker.source.sequence}`} source={artifactPicker.source}
            onClose={closeArtifactPicker} onLinked={recordArtifactLink} /> : null}
          <div key={selectedId} className="workspace-conversation-reading">
            {!sidePane && !retired && !selectedDeleted && historyReady ? <ConversationTurnRail
              prompts={turnPrompts} events={selectedEvents} reading={navigationSequence} bookmarks={selectedBookmarks}
              onLocate={sequence => void locateMessage(sequence, undefined, true)} /> : null}
          <div className="workspace-conversation-messages" role="log" aria-label="对话消息" ref={log} tabIndex={0} onScroll={() => recordReadingPosition(true)}>
            <div className="workspace-conversation-transcript">
            {(selectedEvents[0]?.sequence ?? 0) > 1 ? <button type="button" className="btn" disabled={historyBusy || !historyReady} onClick={() => void earlierMessages()}>{historyBusy ? '正在读取历史…' : '加载更早的消息'}</button> : null}
            <ManagedConversationTimeline key={selectedId} deliveryReviews={showDelivery ? delivery.reviews : undefined} entries={view.entries} elapsed={timing.elapsed} terminalTurns={timing.terminal} provider={providerName(selected.runtime_provider)} activeTurn={retired ? "" : view.activeTurn}
              resources={resources} onStageMessage={!retired && !selectedDeleted && historyReady && !busy && !pendingDelivery ? stageMessage : undefined} regenerate={regenerate}
              onInsertMessageReference={!retired && !selectedDeleted && historyReady && !busy && !pendingDelivery ? insertMessageReference : undefined}
              onLocateMessageReference={reference => void openProjectMatch(reference)}
              bookmarks={selectedBookmarks} onBookmark={selectedId && !sidePane && !selectedDeleted && historyReady && !retired
                ? sequence => bookmarks.update(current => {
                  const rows = current[selectedId] ?? [];
                  return { ...current, [selectedId]: rows.includes(sequence) ? rows.filter(existing => existing !== sequence) : [...rows, sequence] };
                })
                : undefined}
              onReturnSideReply={!selectedDeleted && historyReady && !busy && sideChat?.source_session_id
                ? row => sidePane ? void sidePane.bringReply(row.session_id, row.sequence)
                  : void openRelatedConversation(sideChat.source_session_id!, row) : undefined}
              messageFeedback={browsingHistory ? undefined : messageFeedback}
              onFork={!selectedDeleted && !busy && !pendingFork && historyReady && !sideChat?.source_session_id
                && scopedStatus?.runtime_capabilities.supports_native_fork ? turn => void createOrCheckChildConversation(undefined, turn) : undefined}
              onHandoff={!sidePane && !retired && !selectedDeleted && !busy && !pendingFork && historyReady && selected.project_id === projectId ? handoffAtTurn : undefined}
              onEditRevert={!sidePane && !selectedDeleted && !busy && !pendingRevertId && !pendingDelivery && !queuedItems.length && !queueState?.paused_reason
                && !inProgress && historyReady && scopedStatus?.runtime_capabilities.supports_native_fork ? row => {
                  setRevertEdit(row.event.payload.content ?? ''); setRevertTurn(row.event.turn_id ?? '');
                } : undefined}
              onRevert={!selectedDeleted && !busy && !pendingRevertId && !pendingDelivery && !queuedItems.length && !queueState?.paused_reason
                && !inProgress && historyReady && scopedStatus?.runtime_capabilities.supports_native_fork ? setRevertTurn : undefined}
              completedTurns={completedTurns}
              onOpenWorkflowRun={selectedDeleted ? undefined : onOpenWorkflowRun} onLinkArtifact={canLinkArtifact ? openArtifactPicker : undefined}
              onOpenResult={openConversationResult} />
            {lastReply && showDelivery ?
              <div className="conversation-delivery-actions" role="group" aria-label="本轮交付" data-results={hasDelivery}>
                {hasDelivery && <div className="conversation-delivery-summary">
                  {delivery.reviews.map(({ sequence, files, truncated }, index) => <button type="button" title={files.join("、")} key={sequence} className="btn btn-quiet"
                    onClick={event => openConversationResult(sequence, event.currentTarget)}>
                    <FileCode2 size={15} aria-hidden="true" />
                    {delivery.reviews.length > 1 ? `变更 ${delivery.reviews.length - index}` : '本轮'} · {files.length} 个文件{truncated ? '（预览）' : ''}
                  </button>)}
                  {delivery.artifact && <button type="button" className="btn btn-quiet" onClick={event => openConversationResult(delivery.artifact!.row.sequence, event.currentTarget)}>打开产物</button>}
                  <span className="conversation-delivery-verification" data-failed={verification.failed}>
                    <CircleAlert size={15} aria-hidden="true" />{verification.label}
                  </span>
                </div>}
                <button type="button" disabled={Boolean(busy || pendingDelivery)} className={hasDelivery ? 'btn' : 'btn btn-quiet'}
                  onClick={() => setReviewTarget(lastReply)}><Shield size={14} aria-hidden="true" />独立复核</button>
                {missionAllowed && <button type="button" className="btn btn-quiet" disabled={blockMission} onClick={startMission}><Users size={14} aria-hidden="true" />团队协作</button>}
                {hasDelivery && <button type="button" className="btn btn-quiet" disabled={Boolean(busy || pendingDelivery)}
                  onClick={() => applyMessageDraft({ session: selected.session_id, mode: 'edit',
                    content: '请核对本轮交付 ' + messageReferenceToken(lastReply) + '\n- 实际变更范围\n- 已执行的验证与结果证据\n- 未验证项及风险' })}>
                  <List size={14} aria-hidden="true" />清单放入草稿</button>}
              </div> : null}
            {!browsingHistory ? undeliveredMessages : null}
            {!browsingHistory ? visibleLocalMessages.filter(message => !feedbackRequests.has(message.request)).map(message =>
              <SubmittedMessageBubble key={message.request} request={message.request} text={message.text} imageCount={message.imageCount} />) : null}
            <ConversationLiveTail store={previewStore} session={selected.session_id} turn={replyTurn}
              entries={view.entries} provider={providerName(selected.runtime_provider)}
              onContentChange={() => {
                const element = log.current;
                if (!element || loadedSession !== selectedId || hydratedSession.current !== selectedId) return;
                if (follow.current) positionFollowingTurn(element);
                recordReadingPosition();
              }}
              waiting={Boolean(!retired && !browsingHistory && !waitingForInput &&
                (visibleLocalMessage || awaitingStart?.session === selectedId || replyTurn && !view.messages.some(({ event }) =>
                  event.turn_id === replyTurn && event.event_type === 'message.assistant' && event.payload.content?.trim())))} />
            {!view.entries.length && !visibleLocalMessage && !inProgress && !view.outcome && !retired ? <div className="workspace-conversation-welcome">
              {historyReady ? <>
                <h3>想在这个工作区做什么？</h3>
              </> : <p role="status"><BusyIndicator />正在读取对话消息…</p>}
            </div> : null}
            {!inProgress && view.outcome === 'turn.canceled' ? <p>{commandsPossible ? '本轮生成已停止；已启动的命令可能继续运行。' : '本轮已停止'}</p> : null}
            </div>
          </div>
          </div>
          {browsingHistory || anchoredAboveLatest ? <div className="workspace-conversation-history">
            {browsingHistory && earlierTurn ? <button type="button" className="btn btn-icon" aria-label="上一轮"
              title={'上一轮 · ' + (earlierTurn.event.payload.content?.trim().slice(0, 80) || '图片')}
              disabled={historyBusy} onClick={() => void locateMessage(earlierTurn.sequence, undefined, true)}><ChevronUp size={15} aria-hidden="true" /></button> : null}
            {browsingHistory && laterTurn ? <button type="button" className="btn btn-icon" aria-label="下一轮"
              title={'下一轮 · ' + (laterTurn.event.payload.content?.trim().slice(0, 80) || '图片')}
              disabled={historyBusy} onClick={() => void locateMessage(laterTurn.sequence, undefined, true)}><ChevronDown size={15} aria-hidden="true" /></button> : null}
            <button type="button" className="btn btn-icon" aria-label="返回最新消息" title="返回最新消息" disabled={historyBusy} onClick={() => latestMessages()}><ArrowDown size={17} aria-hidden="true" /></button>
          </div> : null}
        </div>
        {selectedDeleted ? <>
          {connectionStatus ? <div className="workspace-conversation-scope conversation-session-status" role="status">{connectionStatus}</div> : null}
          {turnFailureStatus}
          <p className="workspace-conversation-retired">此对话已删除。恢复后可继续。</p>
        </> : <form className="workspace-conversation-compose" onSubmit={event => { event.preventDefault(); if (!submission.disabled) void send(); }}>
          {connectionStatus && !recoveryFeedback ? <div className={`conversation-composer-status${!confirming && (pendingDelivery || firstSwitchRequest || waitingForInput || showSyncWarning) ? ' needs-attention' : ''}`} role="status">{connectionStatus}</div> : null}
          {browsingHistory || !deliveryFeedbackInTranscript ? recoveryFeedback : null}
          {(browsingHistory && !latestFailureHandledByInbox || failedFeedbackInComposer) ? turnFailureStatus : null}
          {browsingHistory || !restoredFeedbackInTranscript ? restoreSubmissionButton : null}
          {contextReadback && contextReadback.session === selectedId ? <div className="conversation-composer-status" role="status">
            <span>{contextReadback.text}</span>
            <button type="button" className="btn btn-icon" title="关闭上下文用量" aria-label="关闭上下文用量"
              onClick={() => { ++contextReadSequence.current; setContextReadback(null); }}><X size={14} aria-hidden="true" /></button>
          </div> : null}
          {selectedId ? <ConversationActivity key={'activity:' + selectedId} sessionId={selectedId} nativeSessionId={selected?.provider_session_id}
            observeBackground={active && historyReady && !historyView && !sidePane && !selectedDeleted
              && (Boolean(executorOptions?.segments.length)
                || (selected?.runtime_provider === 'personal.codex' && Boolean(control?.turn_id)))}
            activeTurn={view.activeTurn} startedAt={activeStartedAt} pendingTools={activity} locate={sequence => void locateMessage(sequence, 'tool.started')} /> : null}
          {!retired && view.activeTurn && historyReady ? <div className="conversation-turn-actions">
            <span>{submission.hold || submission.steerHint || (submission.canSteer ? 'Ctrl+Enter 补充' : submission.hint)}</span>
            {submission.canSteer ? <button type="button" className="btn btn-quiet conversation-composer-steer" disabled={submission.steerDisabled}
              aria-label="追加到当前轮次" title={submission.steerHint || 'Ctrl+Enter 补充本轮'} onClick={() => void steer()}>
              <CornerDownRight size={15} aria-hidden="true" />补充本轮</button> : null}
            <button type="button" className="btn btn-quiet" aria-label={stoppingCodexTurn ? '正在停止' : nativeInterrupt ? '停止本轮' : '停止会话'} disabled={Boolean(busy) || stoppingCodexTurn} onClick={() => void stop()} title={commandsPossible ? '停止本轮生成；已启动命令可能继续运行' : nativeInterrupt ? '停止当前轮次' : '停止会话'}><Square size={11} fill="currentColor" aria-hidden="true" />{stoppingCodexTurn ? '正在停止' : nativeInterrupt ? '停止本轮' : '停止会话'}</button>
          </div> : null}
          {activeQuestion && selectedId ? <ConversationQuestions key={activeQuestion.id} sessionId={selectedId}
            provider={providerName(selected.runtime_provider)} request={activeQuestion} disabled={Boolean(busy) || stoppingCodexTurn}
            onSettled={() => conversationWake.current?.()} /> : null}
          {messageDraft?.session === selectedId && messageDraft ? <div className="workspace-conversation-retry" role="group" aria-label="保留当前草稿">
            <p>已有草稿。要将{messageDraft.mode === 'quote' ? '引用' : '原消息'}追加到末尾吗？</p>
            <button type="button" className="btn" autoFocus onClick={() => applyMessageDraft(messageDraft, true)}>追加到草稿</button>
            <button type="button" className="btn" onClick={() => { setMessageDraft(null); draftInput.current?.focus(); }}>取消</button>
          </div> : null}
          {!historyView && (!recoveryOwnsQueue || showRecoveryQueue)
            && (queuedRows.length > 0 || (showQueuePause && !recoveryOwnsQueue)) ? <section className="workspace-conversation-inbox" aria-label="待处理消息">
            <header><span>待处理 · {queuedRows.length}</span>{showQueuePause && queueState?.paused_reason && !connectionStatus && !activeQuestion && (!showTurnFailure || queueNeedsReconciliation) && !restoreSubmissionButton ? <>
              <span role="status">{queueState.paused_reason === 'interrupted' ? '已暂停' : queueState.paused_reason === 'failed' ? canResumeQueue ? '发送失败后，待派发消息已暂停' : '可编辑或重试失败消息' : queueState.paused_reason === 'context_stale' ? '对象已更新' : queueState.paused_reason === 'permission_revoked' ? '插件授权已撤销' : queueState.paused_reason === 'outcome_unknown' ? '执行结果待核对' : '投递待核对'}</span>
              {!queueNeedsReconciliation ? canResumeQueue ? <button type="button" className="btn" disabled={Boolean(busy) || inProgress} onClick={() => void resumeQueuedItems()} aria-label="继续队列">继续队列 · 先发第 1 条</button> : null : <button type="button" className="btn" disabled={Boolean(busy)} onClick={async () => {
                const request = queueState.items.find(item => item.item_id === queueState.active_item_id)?.request_id;
                if (!request) return;
                setBusy('核对投递');
                try { await managedSessions.request(request, true); setRefresh(value => value + 1); }
                catch (reason) { setIssue(managedError(reason)); }
                finally { setBusy(''); }
              }}>核对原请求</button>}
            </> : null}
              {hiddenQueueCount ? <button type="button" className="btn btn-quiet" aria-expanded={expandedQueue}
                onClick={() => setExpandedQueueSession(expandedQueue ? undefined : selectedId)}>
                {expandedQueue ? '收起' : `还有 ${hiddenQueueCount} 条`}
              </button> : null}</header>
            {(expandedQueue ? queuedRows : previewQueue).map(({ item, index }) => {
              const editKey = `${item.item_id}:${item.revision}`;
              const editable = item.state === 'queued' && item.editable;
              const text = item.content;
              const previous = visibleQueueItems[index - 1];
              const next = visibleQueueItems[index + 1];
              const reorderable = item.state === 'queued' && !item.native_command;
              const promote = queueSteerTurn && editable && !item.file_references?.length && !item.skill_references?.length && !item.had_attachments;
              const changed = (inboxEdits[editKey] ?? item.content) !== item.content;
              return <div className="workspace-conversation-inbox-item" key={item.item_id}
                data-quiet={item.state === 'queued' && !item.steer_request_id}>
                <span className="workspace-conversation-inbox-index">{index + 1}</span>
                <span className="workspace-conversation-inbox-content" title={text}>{item.native_command === 'compact' ? '压缩上下文' : text}</span>
                <small>{item.steer_request_id ? item.state === 'dispatching' ? '正在追加' : '追加状态未确认'
                  : item.state === 'accepted' ? '正在压缩' : '排队中'}</small>
                <div className="workspace-conversation-inbox-actions">
                {item.state === 'queued' && !item.native_command && !item.steer_request_id && serviceCatalog?.supported
                  && serviceCatalog.selection_available && !serviceCatalog.pending_executor
                  && (item.service_route?.model_id !== serviceCatalog.selected?.model_id
                    || item.service_route?.service_id !== serviceCatalog.selected?.service_id
                    || item.service_route?.revision !== serviceCatalog.selected?.revision) ? <button type="button" className="btn"
                    disabled={Boolean(busy)} onClick={async () => {
                      try {
                        await managedSessions.applyServiceToQueuedItem(item.session_id, item.item_id, item.revision);
                        setRefresh(current => current + 1);
                      } catch (error) { setIssue(managedError(error)); }
                    }}>应用到这条待发消息</button> : null}
                {promote ? <button type="button" className="btn btn-icon"
                  aria-label={'追加待处理消息 ' + (index + 1) + ' 到当前轮次'} title="使用当前轮次的模型追加"
                  disabled={Boolean(busy) || editingInboxItem === editKey} onClick={() => void promoteQueuedItem(item, queueSteerTurn)}>
                  <CornerDownRight size={14} aria-hidden="true" />
                </button> : null}
                {item.steer_request_id ? <button type="button" className="btn" disabled={Boolean(busy)}
                  onClick={() => void reconcileQueuedSteer(item.steer_request_id!)}>刷新状态</button> : null}
                {reorderable && previous?.state === 'queued' && !previous.native_command ? <button type="button" className="btn btn-icon"
                  aria-label={'上移待处理消息 ' + (index + 1)} title="上移" disabled={Boolean(busy)}
                  onClick={() => void moveQueuedItem(item, previous)}><ArrowUp size={14} aria-hidden="true" /></button> : null}
                {reorderable && next?.state === 'queued' && !next.native_command ? <button type="button" className="btn btn-icon"
                  aria-label={'下移待处理消息 ' + (index + 1)} title="下移" disabled={Boolean(busy)}
                  onClick={() => void moveQueuedItem(item, next)}><ArrowDown size={14} aria-hidden="true" /></button> : null}
                {item.native_command === 'compact' && item.state === 'accepted' ? <button type="button" className="btn"
                  disabled={Boolean(busy)} onClick={async () => {
                    setBusy('核对压缩');
                    try { await managedSessions.request(item.request_id, true); setRefresh(value => value + 1); }
                    catch (reason) { setIssue(managedError(reason)); }
                    finally { setBusy(''); }
                  }}>核对压缩</button> : null}
                {editable ? <button type="button" className="btn btn-icon" aria-label={`编辑待处理消息 ${index + 1}`} title="编辑消息" data-edit-queued-message disabled={Boolean(busy)} onClick={() => setEditingInboxItem(editKey)}><Pencil size={15} aria-hidden="true" /></button> : null}
                {item.state === 'queued' ? <button type="button" className="btn btn-icon" aria-label="取消待处理消息" title="取消待处理消息" disabled={Boolean(busy)} onClick={() => void cancelQueuedItem(item)}><X size={15} aria-hidden="true" /></button> : null}
                </div>
                {(expandedQueue || item.state !== 'queued') && (item.execution || item.service_route || item.model_id) ?
                  <div className="conversation-inbox-file-references">
                    <span title={item.execution?.instance ?? undefined}>{[
                      item.execution && providerName(item.execution.provider),
                      item.service_route && (serviceCatalog?.groups.find(group => group.id === item.service_route?.service_id)?.name ?? item.service_route.service_id),
                      item.service_route?.model_id || item.model_id || item.execution?.native_model?.model,
                      !item.service_route && (!item.model_id || item.model_id === item.execution?.native_model?.model)
                        && item.execution?.native_model?.reasoning_effort,
                      item.execution?.access && executionAccessLabel(item.execution.access),
                    ].filter(Boolean).join(' · ')}</span>
                  </div> : null}
                {item.image_count ? <div className="conversation-inbox-file-references">
                  <ImagePlus size={13} aria-hidden="true" /><span>{item.image_count} 张图片</span>
                </div> : null}
                {item.file_references?.length ? <div className="conversation-inbox-file-references" aria-label="引用的工作区文件">
                  <FileCode2 size={13} aria-hidden="true" /><span title={item.file_references.join('\n')}>{item.file_references.join('、')}</span>
                </div> : null}
                {item.skill_references?.length ? <div className="conversation-inbox-file-references" aria-label="引用的技能">
                  <span>{item.skill_references.map(skill => `$${skill}`).join('、')}</span>
                </div> : null}
                {editable && editingInboxItem === editKey ? <div className="workspace-conversation-inbox-editor">
                  <textarea autoFocus aria-label={`待处理消息 ${index + 1}`} value={inboxEdits[editKey] ?? item.content} maxLength={32000} rows={2} disabled={Boolean(busy)}
                    onChange={event => setInboxEdits(current => ({...current,[editKey]:event.target.value}))}
                    onKeyDown={event => {
                      if (event.nativeEvent.isComposing || event.keyCode === 229) return;
                      if (event.key === 'Escape' && !event.defaultPrevented) {
                        event.preventDefault();
                        event.stopPropagation();
                        event.currentTarget.closest('.workspace-conversation-inbox-item')?.querySelector<HTMLButtonElement>('[data-edit-queued-message]')?.focus({preventScroll: true});
                        setEditingInboxItem(null);
                      } else if (event.key === 'Enter' && (event.ctrlKey || event.metaKey) && !event.repeat && !event.altKey && !event.shiftKey) {
                        event.preventDefault();
                        event.stopPropagation();
                        void saveQueuedItem(item);
                      }
                    }} />
                  <button type="button" className="btn btn-icon" aria-label="保存待处理消息" title="保存" disabled={Boolean(busy) || !changed || !inboxEdits[editKey]?.trim()} onClick={() => void saveQueuedItem(item)}><Check size={15} aria-hidden="true" /></button>
                  <button type="button" className="btn btn-icon" aria-label="取消编辑" title="取消编辑" onClick={() => setEditingInboxItem(null)}><X size={15} aria-hidden="true" /></button>
                </div> : null}
              </div>;
            })}
          </section> : null}
          {pendingExecutor && !activeQuestion && executorOptions?.pending && <div className="conversation-composer-status">
            下条由 {providerName(pendingExecutor)} 接手 · {executionAccessLabel(executorOptions.pending.access ?? '权限待确认')}
            {switchHandoff?.session === selectedId && switchHandoff?.saved ? switchHandoff.saved.handoff ? ' · 携带交接摘要' : ' · 不携带交接' : ' · 在上下文中核对交接'}
            {switchHasAttachments(pendingExecutor) ? ' · 有不兼容的附件或引用，请先处理' : ''}
          </div>}
          {activeQuestion ? <button type="button" className="conversation-draft-disclosure" aria-expanded={!collapsedDraft}
            onClick={() => {
              setEditingDuringQuestion(collapsedDraft ? activeQuestion.id : '');
              if (collapsedDraft) requestAnimationFrame(() => draftInput.current?.focus());
            }}>{collapsedDraft ? draft || hasSendableContext ? '草稿已保留 · 展开编辑' : '展开草稿' : '收起草稿'}</button> : null}
          {submission.hold && !retired && !view.activeTurn ? <div className="conversation-composer-status">{submission.hold}</div> : null}
          <ConversationComposerCard cardProps={{ ...attachmentDrop, hidden: collapsedDraft, onKeyDown: event => {
            if (event.key !== 'Escape') return;
            const disclosure = event.currentTarget.querySelector<HTMLDetailsElement>('details[open]');
            if (disclosure) { event.stopPropagation(); disclosure.open = false; disclosure.querySelector('summary')?.focus(); }
          } }} attachments={<>
          {claudeFilesAvailable && !view.activeTurn && awaitingStart?.session !== selectedId ? <details className="workspace-conversation-attachments" key={`files:${selectedId}`}>
            <summary aria-label="添加附件" title="选择本轮文件"><Plus size={20} aria-hidden="true" /></summary>
            <fieldset className="workspace-conversation-files" disabled={Boolean(busy) || Boolean(pendingDelivery)}>
            <legend>本轮文件权限</legend>
            <div>
              <button type="button" className="btn" onClick={() => void selectFiles(false)}>选择只读文件</button>
              <button type="button" className="btn" onClick={() => void selectFiles(true)}>选择可修改文件</button>
              {selectedGrant ? <button type="button" className="btn" onClick={() => setFileGrant(null)}>清除选择</button> : null}
            </div>
            <p>修改差异与文件回读校验会保存在本会话。</p>
            {selectedGrant ? <p role="status">{selectedGrant.writable ? '允许读取及修改' : '只读'}：{selectedGrant.files.join('、')}</p> : null}
            </fieldset>
          </details> : null}
          {combineImageTools ? <details className="workspace-conversation-attachments" key={`images:${selectedId}`}>
            <summary aria-label="添加附件" title={capabilityEntry ? "添加图片、文档或使用能力" : "选择图片或直接粘贴截图"}><Plus size={20} aria-hidden="true" /></summary>
            <fieldset className="workspace-conversation-files workspace-conversation-images" disabled={Boolean(busy) || imageBusy || imageDraftBlocksSend || Boolean(pendingDelivery) || waitingForInput}>
            <legend>添加到对话</legend>
            {capabilityEntry}
            <div>
              <button type="button" className="btn" disabled={selectedImages.length >= maxComposerImages}
                onClick={() => void prepareImages(selected.session_id)}><ImagePlus size={14} aria-hidden="true" />选择图片</button>
              <button type="button" className="btn" onClick={() => documentPicker.current?.click()}>
                <FileCode2 size={14} aria-hidden="true" />导入文档文本
              </button>
            </div>
            <p>PNG / JPEG · {selectedImages.length}/{maxComposerImages}</p>
            </fieldset>
          </details> : null}
          </>} beforeInput={<>
          {selectedImages.length ? <div className="workspace-conversation-thumbnails" role="group" aria-label="本轮图片">
            {selectedImages.map((image, index) => <div key={image.id} className="workspace-conversation-thumbnail" title={image.name}>
              {image.preview_url?.startsWith('data:image/png;base64,')
                ? <img src={image.preview_url} alt={image.name} width={76} height={68} />
                : <span className="workspace-conversation-thumbnail-fallback">{image.name}</span>}
              <button type="button" aria-label={selectedImages.length === 1 ? '移除图片' : `移除第 ${index + 1} 张图片`}
                title={`移除 ${image.name}`} disabled={imageBusy || Boolean(busy) || Boolean(pendingDelivery)}
                onClick={() => void clearImage(image)}><span><X size={13} aria-hidden="true" /></span></button>
            </div>)}
          </div> : null}
          {fileReferenceChips}
          {diffCommentCards}
          {skillReferenceChips}
          {commands.menu}
          {messageChips.length > 0 && <div className="conversation-file-references">{messageChips}</div>}
          </>} input={{
            ...commands.inputProps, ref: draftInput, 'aria-label': sidePane ? '侧会话消息' : '消息', 'aria-describedby': composerShortcutsId,
            value: draft, disabled: retired, onBlur: () => { flushDrafts(); },
            onChange: event => commands.onChange(event.currentTarget, (event.nativeEvent as InputEvent).inputType),
            placeholder: submission.placeholder,
            onPaste: event => { closeCommands(); pasteImage(event); }, onKeyDown: event => {
              if (openShelf(event) || event.nativeEvent.isComposing || event.keyCode === 229) return;
              if (commands.onKeyDown(event) || event.key !== 'Enter' || event.shiftKey || event.altKey || event.metaKey) return;
              event.preventDefault();
              if (event.repeat) return;
              if (event.ctrlKey) {
                if (!submission.steerDisabled) void steer();
                else setNotice(submission.steerHint || submission.hold || '当前无法补充本轮，草稿已保留。');
              } else if (isSendKey(event) && !submission.disabled) void send();
            },
          }}>
          <div className="conversation-composer-controls">
            {!combineImageTools && capabilityEntry}
            {shelf}{missionEntry}
            {selected.runtime_provider !== 'himind.builtin' ? <ConversationPermissionMenu key={selectedId}
              provider={composerProvider ?? selected.runtime_provider} value={pendingExecutor ? executorOptions?.pending?.access : capabilities?.execution_access}
              nextTurnOptions={capabilities?.editable_execution_access}
              onSelect={capabilities?.editable_execution_access?.length && !sidePane && !inProgress
                && !waitingForInput && !pendingExecutor && !uncheckedDelivery && !busy && !executorChoosing
                ? value => void changeExecutionAccess(value) : undefined}
              /> : null}
            {selectedGrant ? <small>{selectedGrant.writable ? '可修改' : '只读'} · {selectedGrant.files.length} 个文件</small> : null}
            <div className="conversation-composer-models">
            {historyReady && !retired ? <ConversationToolbarMenu key={selectedId} label="上下文" icon={<ChartPie size={14} aria-hidden="true" />}
              kind="context" value="" onOpen={() => { setContextOpenFor(selectedId); void readContextFiles(); }}
              onClose={() => { setContextOpenFor(undefined); setSwitchHandoff(undefined); }}>
              {close => <>
                {contextOpenFor === selectedId && selectedId ? <ConversationUsage
                  key={`${selected.runtime_provider}:${selected.provider_session_id}`} session={selectedId}
                  refresh={JSON.stringify([selected.runtime_provider, scopedStatus?.history_revision,
                    scopedStatus?.turn_state?.turn_id, scopedStatus?.turn_state?.outcome])} /> : null}
                <p className="conversation-toolbar-note" title={selected.workspace_ref || undefined}>{directoryName(selected.workspace_ref) || '会话工作区'}</p>
                {selectedFileReferences.map(file => <p className="conversation-toolbar-note" key={file.identity} title={file.path}>{file.path}</p>)}
                {selectedImages.length ? <p className="conversation-toolbar-note">{selectedImages.length} 张图片</p> : null}
                {contextFiles?.session === selectedId && contextFiles?.workspace === reviewWorkspace && contextFiles?.files.length && resources ? <>
                  <p className="conversation-toolbar-note">工作区指令文件</p>
                  {contextFiles.files.map(path => <button key={path} type="button" className="conversation-toolbar-option"
                    onClick={event => {
                      const trigger = event.currentTarget.closest('details')?.querySelector<HTMLElement>('summary') ?? event.currentTarget;
                      void resources.open({ path }, trigger).then(close, reason => setIssue(managedError(reason)));
                    }}><FileCode2 size={14} aria-hidden="true" /><span>{path}</span></button>)}
                </> : null}
                {pendingExecutor ? switchHandoff && switchHandoff.session === selectedId ? <div className="conversation-executor-edit" role="group" aria-label="切换交接">
                  {switchHandoff.busy ? <p role="status">正在读取交接…</p> : null}
                  {switchHandoff.issue ? <p role="alert">{switchHandoff.issue}</p> : null}
                  {switchHandoff.saved ? <>
                    {switchHandoff.saved.through ? <p>本对话 · 截至事件 #{switchHandoff.saved.through}</p> : null}
                    <textarea aria-label="交接内容" rows={5} maxLength={6000} value={switchHandoff.draft ?? switchHandoff.saved.handoff}
                      readOnly={!switchHandoff.saved.editable || Boolean(firstSwitchRequest || pendingDelivery || switchHandoff.busy)}
                      onChange={event => {
                        const draft = event.target.value;
                        setSwitchHandoff(current => current && { ...current, draft });
                      }} />
                    {switchHandoff.saved.editable && !firstSwitchRequest && !pendingDelivery ? <>
                      <button type="button" className="conversation-toolbar-option" disabled={switchHandoff.busy || switchHandoff.draft === undefined
                        || switchHandoff.draft === switchHandoff.saved.handoff}
                        onClick={() => switchHandoff.saved && switchHandoff.draft !== undefined && void loadSwitchHandoff({
                          handoff: switchHandoff.draft, selection_id: switchHandoff.saved.selection_id,
                        })}>保存交接</button>
                      {switchHandoff.saved.handoff ? <button type="button" className="conversation-toolbar-option" disabled={switchHandoff.busy}
                        onClick={() => switchHandoff.saved && void loadSwitchHandoff({ handoff: '', selection_id: switchHandoff.saved.selection_id })}>不携带交接</button> : null}
                    </> : null}
                  </> : <button type="button" className="conversation-toolbar-option" disabled={switchHandoff.busy}
                    onClick={() => void loadSwitchHandoff()}>重新读取</button>}
                </div> : <button type="button" className="conversation-toolbar-option" onClick={() => void loadSwitchHandoff()}>查看交接</button>
                  : readCompactionContext() ? <button type="button" className="conversation-toolbar-option"
                    onClick={() => { close(); setHandoffCompaction(false); setHandoffBoundary(undefined); setHandoffSource(selected.session_id); }}>查看交接</button> : null}
              </>}
            </ConversationToolbarMenu> : null}
            {composerProvider === 'personal.codex' && selected.workspace_ref
              || (composerProvider === 'acp.opencode' || composerProvider === 'acp.deepseek-harness' || composerProvider === 'acp.workbuddy' || composerProvider === 'acp.antigravity') && pendingExecutor && selected.workspace_ref
              ? <ConversationModelMenu workspace={selected.workspace_ref!} provider={composerProvider}
                runtimeInstanceId={executorOptions?.pending?.runtime_instance_id ?? undefined}
                instanceRevision={draftInstanceRevision} runtimeRevision={executorRevision}
                selectedModelId={sessionModel(selected, composerProvider)}
                onSelect={id => rememberSessionModel(selected.session_id, composerProvider, id)}
                reasoning={composerProvider === 'personal.codex' && selected.project_id === projectId
                  ? reasoningChoice(sessionModel(selected, composerProvider), selected.session_id) : undefined}
                services={composerProvider === 'personal.codex' ? serviceCatalog : undefined}
                onSelectService={chooseConversationService} onOpenServices={openServiceSettings}
                onSetUpExecutor={composerProvider === 'acp.workbuddy' || composerProvider === 'acp.antigravity' ? openExecutorSettings : undefined}
                executorChoices={!retired ? executorChoices : undefined} executorBusy={executorChoosing}
                disabled={Boolean(pendingDelivery || busy || executorChoosing)} />
              : composerProvider === 'acp.deepseek-harness' || composerProvider === 'acp.opencode' || composerProvider === 'acp.workbuddy' || composerProvider === 'acp.antigravity'
              ? <ConversationModelMenu session={selected}
                settings={composerModelSettings?.identity === composerModelIdentity ? composerModelSettings.value : null}
                instanceRevision={modelInstanceRevision}
                favoriteInstanceId={executorBinding?.instance.instance_id}
                optimisticModelId={optimisticModel?.session === selectedId ? optimisticModel?.id : undefined}
                pendingModelId={sessionModel(selected, composerProvider)}
                onSettings={storeComposerModelSettings} onSelect={applyComposerModel}
                runtimeRevision={executorRevision}
                onRepair={composerProvider === 'acp.opencode' && !sidePane && !inProgress ? repairExecutor : undefined}
                onSetUpExecutor={composerProvider === 'acp.workbuddy' || composerProvider === 'acp.antigravity' ? openExecutorSettings : undefined}
                services={composerProvider === 'acp.workbuddy' && !pendingExecutor ? serviceCatalog : undefined}
                onSelectService={chooseConversationService} onOpenServices={openServiceSettings}
                executorChoices={!retired ? executorChoices : undefined} executorBusy={executorChoosing}
                disabled={Boolean(busy || pendingDelivery || executorChoosing)} locked={inProgress || waitingForInput} />
              : !retired && composerProvider
              ? <ConversationToolbarMenu label="切换对话执行器" value={providerName(composerProvider)}
                  kind="executor" executor={composerProvider} icon={<ExecutorLogo provider={composerProvider} />}>{executorChoices}</ConversationToolbarMenu>
              : null}
            </div>

          </div>
          <button type="submit" className={`workspace-conversation-send-action${submission.enqueue ? ' has-send-label' : ''}`}
            aria-label={submission.enqueue && !showQueuePause ? '加入队列' : submission.action}
            title={submission.hint} disabled={submission.disabled}>
            {submission.enqueue ? submission.action : <ArrowUp size={20} aria-hidden="true" />}
          </button>
          </ConversationComposerCard>
          {imageDraftFailed || imageDraftUnavailable ? <div className="workspace-conversation-compose-meta">
            <span role="alert" className="workspace-conversation-attachment-error">{imageDraftFailed ? '暂时无法读取图片草稿。' : '有图片草稿无法读取。请重试或移除该图片。'}</span>
            <button type="button" className="btn btn-quiet" onClick={() => setImageDraftRetry(value => value + 1)}>重试</button>
          </div> : null}
          {attachmentIssue || imageBusy ? <div className="workspace-conversation-compose-meta">
            {attachmentIssue ? <span role="alert" className="workspace-conversation-attachment-error">{attachmentIssue}</span> : <span role="status">正在准备图片…</span>}
          </div> : null}
          <span className="sr-only" id={composerShortcutsId}>{submission.hint} · Shift+Enter 换行</span>
        </form>}
        </div>
        {dockedWorkspace}
        </div>
      </div> : <div className={`workspace-conversation-stage-grid${reviewDocked ? ' has-result-panel' : ''}`} hidden={historyOnly} inert={historyOverlay}
        style={reviewDocked ? workspaceWidth : undefined}>
        <div className="workspace-conversation workspace-conversation-new">
        {!historyOnly ? <div className="conversation-session-row conversation-reading-header">
          <header className="workspace-conversation-head">
            {historyToggle}
            <div className="workspace-conversation-heading">
              <h2 tabIndex={-1} data-conversation-entry={welcome ? undefined : true}>{welcome ? '对话' : '新对话'}</h2>
              {headerContext}
            </div>
            <div className="workspace-conversation-actions">
              {!showList ? newConversation : null}
              {workspaceTrigger}
            </div>
          </header>
        </div> : null}
        {sendingFirst ? <div className="workspace-conversation-messages" role="log" aria-label="对话消息"><div className="workspace-conversation-transcript">
          {transportRequest.snapshot ? <SubmittedMessageBubble
            text={transportRequest.snapshot.text.trim() || formatReviewMessage('', transportRequest.snapshot.comments, transportRequest.snapshot.pages)}
            imageCount={transportRequest.snapshot.imageGrantIds?.length} /> : null}
          <div className="conversation-generating" role="status"><BusyIndicator size={14} />等待执行</div>
        </div></div> : welcome ? welcome : <div className="workspace-conversation-start">
          <div className="workspace-conversation-welcome workspace-conversation-transcript">
            <h2>{paths.length ? '想在这个工作区做什么？' : '为对话选择工作区'}</h2>
            {!paths.length ? <><p>打开文件夹并关联到当前项目。</p>{onAddDirectory ? <button type="button" className="btn" onClick={onAddDirectory}>打开文件夹</button> : null}</> : null}
          </div>
        </div>}
        {paths.length ? <form className="workspace-conversation-compose" onSubmit={event => { event.preventDefault(); void createFromComposer('send'); }}>
          {restoreSubmissionButton}
          {catalogFeedbackInComposer && catalogFeedback ? <div id={composerStatusId} className="conversation-composer-feedback">{catalogFeedback}</div> : null}
          <ConversationComposerCard cardProps={{ ...attachmentDrop, onKeyDown: event => {
            if (event.key === 'Escape' && createSettings && !compact && !event.defaultPrevented && !event.nativeEvent.isComposing) {
              event.preventDefault();
              event.stopPropagation();
              closeCreateSettings();
            }
          } }} beforeInput={<>
            {fileReferenceChips}
            {diffCommentCards}
            {skillReferenceChips}
            {commands.menu}
            {messageChips.length > 0 && <div className="conversation-file-references">{messageChips}</div>}
            </>} input={{
              ...commands.inputProps, ref: draftInput, 'aria-label': '消息',
              'aria-describedby': catalogFeedback ? `${composerShortcutsId} ${composerStatusId}` : composerShortcutsId,
              value: firstDraft, disabled: !canDraftNew, onBlur: () => { flushDrafts(); }, placeholder: '输入消息…',
              onChange: event => { targetSelectionHandled.current = true; commands.onChange(event.currentTarget, (event.nativeEvent as InputEvent).inputType); },
              onPaste: event => { closeCommands(); pasteImage(event); },
              onKeyDown: event => {
                if (!openShelf(event) && !event.nativeEvent.isComposing && event.keyCode !== 229 && !commands.onKeyDown(event) && isSendKey(event)) {
                  event.preventDefault();
                  if (canSubmitFirst) void createFromComposer('send');
                }
              },
            }}>
            {provider === 'personal.codex' || provider === 'personal.claude' && claudeAccess === 'selected_workspace_files' ? <button type="button" className="conversation-first-attachment"
              aria-label="添加附件" title="添加附件" disabled={!canCreate} onClick={() => void createFromComposer('attach')}>
              <Plus size={20} aria-hidden="true" />
            </button> : null}
            {missionAllowed && !blockMission && suggestMission(firstDraft) && <button className="conversation-first-mission btn btn-quiet" type="button"
              title="建立来源会话并准备协作草案" onClick={startMission}>建议团队协作</button>}
            <div className="conversation-composer-controls">
              {capabilityEntry}
              {shelf}{missionEntry}
              <ConversationPermissionMenu key={provider} provider={provider} value={draftAccess}
                disabled={Boolean(busy) || Boolean(pendingCreate)} onSelect={selectDraftAccess}
                onRemember={ownsCurrentPath ? value => {
                  defaultAccess.update(current => ({ ...current, [provider]: value }));
                } : undefined} />
              <div className="conversation-composer-models">
              {provider === 'personal.codex' || provider === 'acp.deepseek-harness' || provider === 'acp.opencode' || provider === 'acp.workbuddy' || provider === 'acp.antigravity'
                ? <ConversationModelMenu key={draftModelKey} workspace={currentPath} provider={provider}
                  runtimeInstanceId={provider === 'acp.opencode' ? opencodeInstance : undefined}
                  instanceRevision={provider === 'acp.opencode' ? draftInstanceRevision : undefined} runtimeRevision={executorRevision}
                  selectedModelId={modelSelections[draftModelKey]} onSelect={id => rememberModel(draftModelKey, id)}
                  onSetUpExecutor={provider === 'acp.workbuddy' || provider === 'acp.antigravity' ? openExecutorSettings : undefined}
                  services={provider === 'acp.workbuddy' ? workBuddyDraftCatalog : undefined}
                  onSelectService={provider === 'acp.workbuddy' ? chooseWorkBuddyDraftService : undefined}
                  onOpenServices={provider === 'acp.workbuddy' ? openServiceSettings : undefined}
                  nativeCatalog={provider !== 'acp.workbuddy' || workBuddySelectionReady}
                  reasoning={provider === 'personal.codex' && ownsCurrentPath ? reasoningChoice(modelSelections[draftModelKey]) : undefined}
                  disabled={provider === 'acp.workbuddy' ? !currentPath || Boolean(busy || pendingCreate) : !canCreate} />
                : null}
              <ConversationToolbarMenu label="对话执行器" value={providerName(provider)} icon={<ExecutorLogo provider={provider} />}
                kind="executor" disabled={Boolean(busy) || Boolean(pendingCreate)} onOpen={() => void executorDirectory.refresh()}>
                {close => <>
                  {managedCreatableProviders.map(id => <button key={id} type="button" className="conversation-toolbar-option"
                    data-executor={id} aria-pressed={id === provider} onClick={() => {
                      if (id !== provider) {
                        setProvider(id);
                        updateUiState(state => ({ ...state, defaultProvider: id }));
                      }
                      close();
                    }}><ExecutorLogo provider={id} /><span>{providerName(id)}</span>
                    {executorDirectory.rows?.find(row => row.provider_id === id)?.state === 'missing' ? <small>未安装</small> : null}
                    {id === provider ? <Check size={14} aria-hidden="true" /> : null}</button>)}
                  {provider === 'acp.opencode' ? <button type="button" className="conversation-toolbar-option conversation-toolbar-secondary"
                    onClick={() => {
                      close();
                      setCreateSettings(true);
                      if (!compact) requestAnimationFrame(() => createSettingsPanel.current?.querySelector<HTMLElement>('select:not(:disabled), button:not(:disabled)')?.focus());
                    }}>
                    OpenCode 运行配置
                  </button> : <button type="button" className="conversation-toolbar-option conversation-toolbar-secondary"
                    disabled={!canCreate} onClick={() => { close(); void createFromComposer('prepare'); }}>建立会话</button>}
                </>}
              </ConversationToolbarMenu>
              </div>
            </div>
            {draftExecutor?.provider_id === 'acp.workbuddy' && draftExecutor.state !== 'ready' && !workBuddyServiceReady ? <div className="conversation-executor-setup">
              <WorkBuddySetup installation={draftExecutor} onChanged={() => {
                void executorDirectory.refresh(true);
                setExecutorRevision(value => value + 1);
              }} onManage={openExecutorSettings} />
            </div> : draftExecutor && !draftExecutorReady && !createSettings && (draftExecutor.state === 'missing' || draftExecutor.state === 'repair' || draftExecutor.state === 'disabled') ? <div className="conversation-executor-setup">
              <button type="button" className="btn" onClick={() => {
                const guide = draftExecutor.state === 'missing' ? executorInstallGuide[draftExecutor.provider_id] : undefined;
                if (guide) void agentApi.openExternalUrl(guide).catch(reason => setIssue(managedError(reason)));
                else openExecutorSettingsFor(draftExecutor.provider_id, opencodeInstance);
              }}>{draftExecutor.state === 'missing' && executorInstallGuide[draftExecutor.provider_id] ? '安装指南' : '管理执行器'}</button>
            </div> : null}
            {createSettings && !compact ? <div ref={createSettingsPanel} className="workspace-conversations-create" id={createSettingsId} role="region" aria-label="OpenCode 运行配置" onBlur={event => {
              if (!event.currentTarget.parentElement?.contains(event.relatedTarget as Node | null)) setCreateSettings(false);
            }}>{creationFields}</div> : null}
            <button type="submit" className="workspace-conversation-send-action" aria-label="发送" title="发送" disabled={!canSubmitFirst || (!firstDraft.trim() && !hasSendableContext)}>
              <ArrowUp size={20} aria-hidden="true" />
            </button>
          </ConversationComposerCard>
          {attachmentIssue ? <div className="workspace-conversation-compose-meta">
            <span role="alert" className="workspace-conversation-attachment-error">{attachmentIssue}</span>
          </div> : null}
          <span className="sr-only" id={composerShortcutsId}>Enter 发送 · Shift+Enter 换行</span>
        </form> : null}
        </div>
        {dockedWorkspace}
      </div>}
    </div>
  </section>;
}
