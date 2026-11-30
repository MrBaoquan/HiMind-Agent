import { Fragment, useCallback, useEffect, useId, useLayoutEffect, useMemo, useRef, useState, type ClipboardEvent, type KeyboardEvent as ReactKeyboardEvent, type ReactNode } from 'react';
import { ArrowDown, ArrowLeft, ArrowUp, ImagePlus, MoreHorizontal, PanelLeft, Pin, Plus, Search, SlidersHorizontal, Square, X } from 'lucide-react';
import { agentApi, type AcpRuntimeProfile, type WorkspaceRegistryBinding } from '../services/agentApi';
import { managedCreatableProviders, managedProviderNames, managedSessions, type ClaudeExecutionAccess, type CodexExecutionAccess, type NativeExecutionAccess, type ManagedCatalog, type ManagedEvent, type ManagedFileGrant, type ManagedImageGrant, type ManagedPreview, type ManagedProvider, type ManagedReceipt, type ManagedSession, type ManagedStatus, type ManagedTurnState } from '../services/managedSessions';
import { boundedManagedEvents, managedConversation, managedError, visibleManagedPreview } from './managedConversationModel';
import { readManagedConversationUiState, writeManagedConversationUiState, type ConversationReadingPosition, type ManagedConversationUiState } from './managedConversationUiState';
import { WorkspaceFeedback, type WorkspaceIssue } from './WorkspaceFeedback';
import { BusyIndicator } from '../components/BusyIndicator';
import { ModalSurface } from '../components/ModalSurface';
import { ManagedConversationPreview, ManagedConversationTimeline } from './ManagedConversationTimeline';
import { claudeAccessLabel, claudeAccessScope, codexAccessLabel, codexAccessScope, harnessAccessLabel, harnessAccessScope, opencodeAccessLabel, opencodeAccessScope, ManagedConversationSettings } from './ManagedConversationSettings';
import { ManagedConversationHandoff } from './ManagedConversationHandoff';
import { ManagedWorkflowArtifactPicker } from './ManagedWorkflowArtifactPicker';
import { conversationPathKey } from './conversationWorkspaceTarget';
import { failedManagedSubmission, recoveredManagedMessage, retryDraft } from './managedConversationRetry';
import './WorkspaceConversationPanel.css';

type Props = { active?: boolean; onAddDirectory?: () => void; onOpenExternalHistory?: () => void; projectId: string; includeChildren: boolean; paths: WorkspaceRegistryBinding[]; projectLabels?: ReadonlyMap<string, string>; initialPath?: string; context?: (directory?: ReactNode) => ReactNode; onRevealResult?: (path: string, sessionId: string) => Promise<void>; onOpenWorkflowRun?: (runId: string) => void };
const emptyEvents: ManagedEvent[] = [];
function isSendKey(event: ReactKeyboardEvent<HTMLTextAreaElement>) {
  return event.key === 'Enter' && !event.shiftKey && !event.ctrlKey && !event.altKey && !event.metaKey
    && !event.repeat && !event.nativeEvent.isComposing && event.keyCode !== 229;
}
type Pending = { request_id: string; operation: 'create' | 'send' | 'steer'; session_id?: string; expected_turn_id?: string; content?: string; workspace_root?: string; runtime_provider?: ManagedProvider; runtime_instance_id?: string; project_id?: string; execution_access?: CodexExecutionAccess; had_attachments?: boolean };
const providerName = (provider: ManagedProvider) => managedProviderNames[provider] ?? provider;
const directoryName = (path?: string | null) => path?.split(/[\\/]/).filter(Boolean).pop() || path || '';
function supportsNativeImageInput(provider: ManagedProvider | undefined, reported: boolean | undefined) {
  // The current native grant and request contract is implemented for Codex only.
  return provider === 'personal.codex' && reported === true;
}
const pendingKey = (project: string) => `workspace-conversation-pending.v1:${project}`;
function readPending(project: string): Pending[] {
  try {
    const value = JSON.parse(localStorage.getItem(pendingKey(project)) || 'null') as (Pending & { additional?: unknown }) | null;
    const additional = Array.isArray(value?.additional) ? value.additional : [];
    return [value, ...additional].flatMap(item => {
      if (!item || typeof item.request_id !== 'string' || !['create', 'send', 'steer'].includes(item.operation)) return [];
      if (item.operation === 'steer' && (typeof item.expected_turn_id !== 'string' || !item.expected_turn_id)) return [];
      const { additional: _additional, ...request } = item;
      return [request as Pending];
    });
  } catch { return []; }
}
const blocks = (held: Pending, request: Pending): boolean => held.operation === 'create' || request.operation === 'create'
  ? held.operation === request.operation
  : !held.session_id || !request.session_id || held.session_id === request.session_id;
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

export function WorkspaceConversationPanel({ active = true, projectId, includeChildren, paths, projectLabels, initialPath, context, onRevealResult, onOpenWorkflowRun, onAddDirectory, onOpenExternalHistory }: Props) {
  const [catalog, setCatalog] = useState<ManagedCatalog | null>(null);
  const [selected, setSelected] = useState<ManagedSession | null>(null);
  const [events, setEvents] = useState<ManagedEvent[]>([]);
  const [preview, setPreview] = useState<{ session: string; current: ManagedPreview } | null>(null);
  const [status, setStatus] = useState<ManagedStatus | null>(null);
  const [provider, setProvider] = useState<ManagedProvider>(() => {
    const preferred = readManagedConversationUiState(projectId).defaultProvider;
    return managedCreatableProviders.find(id => id === preferred) || 'personal.codex';
  });
  const [path, setPath] = useState(initialPath || paths[0]?.path || '');
  const targetSelectionHandled = useRef(false);
  const activeRef = useRef(active);
  activeRef.current = active;
  const [codexAccess, setCodexAccess] = useState<CodexExecutionAccess>('text_suggestions');
  const [claudeAccess, setClaudeAccess] = useState<ClaudeExecutionAccess | 'selected_workspace_files'>('selected_workspace_files');
  const [harnessAccess, setHarnessAccess] = useState<NativeExecutionAccess>('read_only');
  const [opencodeAccess, setOpencodeAccess] = useState<Exclude<NativeExecutionAccess, 'workspace_write'>>('read_only');
  const [opencodeInstance, setOpencodeInstance] = useState(() => readManagedConversationUiState(projectId).defaultOpenCodeInstance || 'acp.opencode');
  const [profileReload, setProfileReload] = useState(0);
  const [opencodeProfiles, setOpencodeProfiles] = useState<{ project: string; state: 'loading' | 'ready' | 'error'; items: AcpRuntimeProfile[] }>({ project: projectId, state: 'loading', items: [] });
  useEffect(() => {
    if (!active || provider !== 'acp.opencode') return;
    let disposed = false;
    setOpencodeProfiles({ project: projectId, state: 'loading', items: [] });
    void agentApi.acpRuntimeProfiles().then(snapshot => {
      if (disposed) return;
      // This is configured launch metadata, never an authentication or runtime probe.
      const items = snapshot.profiles.filter(profile => /^acp\.[A-Za-z0-9._-]{1,64}$/.test(profile.provider_id)
        && profile.provider_id.trim() === profile.provider_id
        && ['opencode', 'opencode.exe', 'opencode-cli', 'opencode-cli.exe'].includes(profile.executable.split(/[\\/]/).pop()?.toLowerCase() || '')
        && profile.args.length === 1 && profile.args[0] === 'acp');
      setOpencodeProfiles({ project: projectId, state: 'ready', items });
    }).catch(() => {
      if (!disposed) setOpencodeProfiles({ project: projectId, state: 'error', items: [] });
    });
    return () => { disposed = true; };
  }, [active, provider, projectId, profileReload]);
  const opencodeProfilesReady = opencodeProfiles.project === projectId && opencodeProfiles.state === 'ready';
  const opencodeProfile = opencodeProfilesReady ? opencodeProfiles.items.find(item => item.provider_id === opencodeInstance) : undefined;
  const opencodeSelectionReady = Boolean(opencodeProfile?.enabled);
  const opencodeSelectionIssue = opencodeProfiles.project !== projectId || opencodeProfiles.state === 'loading' ? '正在读取 OpenCode 配置…'
    : opencodeProfiles.state === 'error' ? 'OpenCode 配置读取失败，请在新建设置中重试。'
    : !opencodeProfiles.items.length ? '没有 OpenCode 原生配置，请到「AI 连接 → 运行环境」添加。'
    : !opencodeProfile ? '所选配置不存在或不再是 OpenCode 原生配置，请核对后主动选择。'
    : !opencodeProfile.enabled ? '所选配置已停用，请启用或主动选择其他配置。' : '';
  const [drafts, setDrafts] = useState(() => readManagedConversationUiState(projectId).drafts);
  const [firstDrafts, setFirstDrafts] = useState(() => readManagedConversationUiState(projectId).firstDrafts ?? {});
  const firstDraft = firstDrafts[conversationPathKey(path)] ?? '';
  const openAttachmentsAfterCreate = useRef(false);
  const [pending, setPending] = useState<Pending[]>(() => readPending(projectId));
  const [busy, setBusy] = useState('');
  const [missingSteerRequest, setMissingSteerRequest] = useState('');
  const [stopRequestedTurn, setStopRequestedTurn] = useState<{session: string; turn: string} | null>(null);
  const [fileGrant, setFileGrant] = useState<{ session: string; value: ManagedFileGrant } | null>(null);
  const [imageGrant, setImageGrant] = useState<{ session: string; value: ManagedImageGrant } | null>(null);
  const imageGrantRef = useRef<{ session: string; value: ManagedImageGrant } | null>(null);
  const imageRequest = useRef(false);
  const [imageBusy, setImageBusy] = useState(false);
  const [attachmentIssue, setAttachmentIssue] = useState('');
  const [loading, setLoading] = useState(true);
  const [catalogIssue, setCatalogIssue] = useState(false);
  const [issue, setIssue] = useState<WorkspaceIssue | null>(null);
  const [notice, setNotice] = useState('');
  const [retryChoice, setRetryChoice] = useState('');
  const [messageDraft, setMessageDraft] = useState<{ session: string; content: string; mode: 'edit' | 'quote' } | null>(null);
  const [stateWarning, setStateWarning] = useState('');
  const [reload, setReload] = useState(0);
  const [refresh, setRefresh] = useState(0);
  const [loadedSession, setLoadedSession] = useState('');
  const [search, setSearch] = useState('');
  const [query, setQuery] = useState('');
  const [archived, setArchived] = useState(false);
  const [deleted, setDeleted] = useState(false);
  const [deletePrompt, setDeletePrompt] = useState(false);
  const [rename, setRename] = useState<string | null>(null);
  const [settingsSession, setSettingsSession] = useState('');
  const [handoffSource, setHandoffSource] = useState('');
  const [artifactPicker, setArtifactPicker] = useState<{ source: ManagedEvent; trigger: HTMLButtonElement } | null>(null);
  const [turnState, setTurnState] = useState<{ session: string; value: ManagedTurnState } | null>(null);
  const [browsingHistory, setBrowsingHistory] = useState(false);
  const [historyBusy, setHistoryBusy] = useState(false);
  const [createSettings, setCreateSettings] = useState(false);
  const [layout, setLayout] = useState<'narrow' | 'compact' | 'wide'>('wide');
  const [listOverride, setListOverride] = useState<boolean | null>(null);
  const [awaitingStart, setAwaitingStart] = useState<{session: string; after: number; request?: string; turn?: string | null} | null>(null);
  const panel = useRef<HTMLElement>(null);
  const draftInput = useRef<HTMLTextAreaElement>(null);
  const actionsMenu = useRef<HTMLElement>(null);
  const listToggle = useRef<HTMLButtonElement>(null);
  const historySearch = useRef<HTMLInputElement>(null);
  const sessionSettingsToggle = useRef<HTMLButtonElement>(null);
  const createSettingsToggle = useRef<HTMLButtonElement>(null);
  const createSettingsPanel = useRef<HTMLDivElement>(null);
  const focusComposerAfterCreate = useRef(false);
  const focusComposerAfterSteer = useRef(false);
  const listId = useId();
  const createSettingsId = useId();
  const createSettingsHeadingId = useId();
  const settingsId = useId();
  const settingsHeadingId = useId();
  const deleteHeadingId = useId();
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
  const catalogVersion = useRef(0);
  const log = useRef<HTMLDivElement>(null);
  const follow = useRef(true);
  const uiState = useRef<ManagedConversationUiState | null>(null);
  if (uiState.current === null) uiState.current = readManagedConversationUiState(projectId);
  const hydratedSession = useRef('');
  const readingTimer = useRef<number | null>(null);
  const pendingReading = useRef<(ConversationReadingPosition & { sessionId: string }) | null>(null);
  const readingRestore = useRef<ConversationReadingPosition | null>(null);
  const historyVersion = useRef(0);
  const historyMode = useRef({ session: '', past: false });
  const selectedId = selected?.session_id;
  const revealResult = useMemo(() => selectedId && onRevealResult ? (path: string) => onRevealResult(path, selectedId) : undefined, [selectedId, onRevealResult]);
  const compact = layout !== 'wide';
  const showList = listOverride ?? !compact;
  const historyView = compact && showList;
  useLayoutEffect(() => {
    const element = panel.current;
    if (!element) return;
    const measure = () => {
      const width = element.getBoundingClientRect().width;
      if (width > 0) setLayout(width <= 560 ? 'narrow' : width < 900 ? 'compact' : 'wide');
    };
    measure();
    const observer = new ResizeObserver(measure);
    observer.observe(element);
    return () => observer.disconnect();
  }, []);
  const selectedGrant = fileGrant?.session === selectedId ? fileGrant?.value : undefined;
  const selectedImage = imageGrant?.session === selectedId ? imageGrant?.value : undefined;
  const pendingCreate = pending.find(request => request.operation === 'create');
  const pendingPath = pendingCreate && paths.find(item => conversationPathKey(item.path) === conversationPathKey(pendingCreate.workspace_root))?.path;
  const currentPath = pendingPath || (paths.some(item => item.path === path) ? path : paths[0]?.path || '');
  const pendingSend = selectedId
    ? pending.find(request => request.operation === 'send' && (!request.session_id || request.session_id === selectedId))
    : undefined;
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
  const draft = selectedId
    ? (pendingSend?.session_id === selectedId ? pendingSend.content || '' : drafts[selectedId] ?? '')
    : '';
  const selectedEvents = events[0]?.session_id === selectedId ? events : emptyEvents;
  const projection = useMemo(() => managedConversation(selectedEvents), [selectedEvents]);
  const control = turnState && turnState.session === selectedId ? turnState.value : null;
  const view = { ...projection, activeTurn: control?.active_turn ?? projection.activeTurn, outcome: control?.outcome ?? projection.outcome };
  const nativeAuthRequired = view.outcome === 'turn.failed'
    && (control?.outcome_detail === 'authentication_required' || selectedEvents.some(({ event }) => event.turn_id === control?.turn_id && event.event_type === 'turn.failed' && event.payload.outcome === 'authentication_required'));
  const claudeAuthRequired = selected?.runtime_provider === 'personal.claude' && nativeAuthRequired;
  const nativeOutcomeUnknown = view.outcome === 'turn.failed' && (control?.outcome_detail === 'unknown' || selectedEvents.some(({ event }) =>
    event.turn_id === control?.turn_id && event.event_type === 'turn.failed' && event.payload.outcome === 'unknown'));
  const previewText = preview && preview.session === selectedId
    ? visibleManagedPreview(preview.current, view.activeTurn, view.entries) : null;
  const historyReady = Boolean(selectedId && loadedSession === selectedId);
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
  const summary = selectedId ? catalog?.summaries[selectedId] : undefined;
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
  const inputLabels = [
    inputStatus?.includes('approval') ? '审批' : '',
    inputStatus?.includes('question') ? '回答' : '',
    inputStatus?.includes('other') ? '其他操作' : '',
  ].filter(Boolean);
  const waitingForInput = inputLabels.length > 0;
  const retryCandidate = selectedId && !selectedDeleted && historyReady && !view.activeTurn && !nativeOutcomeUnknown && !waitingForInput && !pendingSend
    ? failedManagedSubmission(selectedId, selectedEvents, control, uiState.current?.lastSubmission?.[selectedId]) : null;
  const retryContext = useRef({ selectedId, candidate: retryCandidate });
  retryContext.current = { selectedId, candidate: retryCandidate };

  useEffect(() => {
    const timer = window.setTimeout(() => setQuery(search.trim()), 250);
    return () => window.clearTimeout(timer);
  }, [search]);
  useEffect(() => {
    setRename(null);
    setRetryChoice('');
    setMessageDraft(null);
    setDeletePrompt(false);
    setAttachmentIssue('');
    setHandoffSource(value => value === selectedId ? value : '');
    setArtifactPicker(value => value?.source.session_id === selectedId ? value : null);
    const held = imageGrantRef.current;
    if (held && held.session !== selectedId) {
      imageGrantRef.current = null;
      setImageGrant(null);
      void managedSessions.releaseImage(held.session, held.value.id).catch(() => {});
    }
  }, [selectedId]);

  useEffect(() => { alive.current = true; return () => { alive.current = false; }; }, []);
  useEffect(() => () => {
    const held = imageGrantRef.current;
    if (held) void managedSessions.releaseImage(held.session, held.value.id).catch(() => {});
  }, []);
  useEffect(() => {
    if (path !== currentPath) setPath(currentPath);
  }, [path, currentPath]);
  useEffect(() => {
    if (active) return;
    setCreateSettings(false);
    setSettingsSession('');
    setDeletePrompt(false);
    setHandoffSource('');
    setArtifactPicker(null);
  }, [active]);
  useEffect(() => {
    const onStorage = (event: StorageEvent) => {
      if (event.key === null || event.key === pendingKey(projectId)) setPending(readPending(projectId));
    };
    window.addEventListener('storage', onStorage);
    return () => window.removeEventListener('storage', onStorage);
  }, [projectId]);
  function savePending(value: Pending[]) {
    // Persist before transport. A storage failure prevents a submission whose ID
    // could otherwise be lost when the webview reloads.
    const [first, ...additional] = value;
    // Keep the original single-receipt shape when there is only one request.
    if (first) localStorage.setItem(pendingKey(projectId), JSON.stringify(additional.length ? { ...first, additional } : first));
    else localStorage.removeItem(pendingKey(projectId));
    if (alive.current) setPending(value);
  }
  function stagePending(request: Pending): boolean {
    const current = readPending(projectId);
    if (current.some(held => blocks(held, request))) {
      if (alive.current) setPending(current);
      return false;
    }
    savePending([...current, request]);
    return true;
  }
  function clearPending(request: Pending): boolean {
    const current = readPending(projectId);
    if (!current.some(item => item.request_id === request.request_id)) return false;
    savePending(current.filter(item => item.request_id !== request.request_id));
    return true;
  }

  function updateUiState(update: (state: ManagedConversationUiState) => ManagedConversationUiState) {
    const next = update(uiState.current || readManagedConversationUiState(projectId));
    uiState.current = next;
    try {
      writeManagedConversationUiState(projectId, next);
      if (alive.current) setStateWarning('');
    } catch {
      if (alive.current) setStateWarning('会话草稿或阅读位置未能保存到本机。');
    }
  }

  function flushReading() {
    const reading = pendingReading.current;
    if (!reading) return;
    pendingReading.current = null;
    updateUiState(state => ({
      ...state,
      reading: { ...state.reading, [reading.sessionId]: { top: reading.top, follow: reading.follow, anchor: reading.anchor, offset: reading.offset } },
    }));
  }
  function saveDraft(sessionId: string, value: string) {
    const { [sessionId]: previous, ...otherDrafts } = uiState.current?.drafts ?? {};
    if (previous === value) return;
    const next = value ? { ...otherDrafts, [sessionId]: value } : otherDrafts;
    updateUiState(state => ({ ...state, drafts: next }));
    if (alive.current) setDrafts(next);
  }
  function saveFirstDraft(workspace: string, value: string) {
    const key = conversationPathKey(workspace);
    if (!key) return;
    const next = { ...uiState.current?.firstDrafts };
    if (value) next[key] = value;
    else delete next[key];
    updateUiState(state => ({ ...state, firstDrafts: next }));
    if (alive.current) setFirstDrafts(next);
  }
  useEffect(() => {
    if (!active) return;
    let cancelled = false;
    catalogVersion.current += 1;
    setLoading(true);
    setCatalogIssue(false);
    void managedSessions.list({ project_id: projectId, include_children: includeChildren, limit: 100, query, ...(deleted ? { deleted: true } : { archived }) }).then(result => {
      if (cancelled) return;
      const catalog = { ...result, sessions: result.sessions.filter(item => item.runtime_provider !== 'himind.builtin') };
      const remembered = uiState.current?.selectedSessionId;
      setCatalog(previous => remembered && previous?.summaries[remembered] && !catalog.summaries[remembered]
        ? { ...catalog, summaries: { ...catalog.summaries, [remembered]: previous.summaries[remembered] } }
        : catalog);
      if (targetSelectionHandled.current || query || archived || deleted) return;
      targetSelectionHandled.current = true;
      if (readPending(projectId).some(item => item.operation === 'create')
        || uiState.current?.firstDrafts?.[conversationPathKey(initialPath || paths[0]?.path)]) return;
      const explicitPath = initialPath;
      const matchesTarget = (session: ManagedSession) => !explicitPath || conversationPathKey(session.workspace_ref) === conversationPathKey(explicitPath);
      const matched = catalog.sessions.find(item => item.session_id === remembered && matchesTarget(item));
      const next = matched || catalog.sessions.filter(matchesTarget).reduce<ManagedSession | null>((latest, item) => {
        if (!latest) return item;
        return (Number(catalog.summaries[item.session_id]?.updated_at) || 0) > (Number(catalog.summaries[latest.session_id]?.updated_at) || 0) ? item : latest;
      }, null);
      setSelected(next);
      updateUiState(state => ({ ...state, selectedSessionId: next?.session_id ?? null }));
    }).catch(reason => { if (!cancelled) { setIssue(managedError(reason)); setCatalogIssue(true); } }).finally(() => { if (!cancelled) setLoading(false); });
    return () => { cancelled = true; };
  }, [active, projectId, includeChildren, initialPath, reload, query, archived, deleted]);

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
    let activeTurn = '';
    let initialized = false;
    historyVersion.current += 1;
    historyMode.current = { session: selectedId, past: false };
    readingRestore.current = null;
    setEvents([]); setPreview(null); setStatus(null); setTurnState(null); setBrowsingHistory(false); setHistoryBusy(false); setLoadedSession(''); hydratedSession.current = ''; follow.current = true;
    async function poll() {
      if (!activeRef.current || document.hidden) { timer = setTimeout(() => void poll(), 1000); return; }
      try {
        let more = false;
        if (!initialized) {
          let result = await managedSessions.events(selectedId!, undefined, 'latest');
          if (cancelled) return;
          const reading = uiState.current?.reading[selectedId!];
          // Restore a distant sequence with one bounded seek, rather than
          // replaying every preceding page on each mount.
          if (reading && !reading.follow && reading.anchor && !result.events.some(row => row.sequence === reading.anchor)) {
            result = await managedSessions.events(selectedId!, `${selectedId}:${reading.anchor - 1}`);
            if (cancelled) return;
          }
          cursor = result.cursor;
          historyMode.current.past = Boolean(result.has_more || reading?.follow === false);
          setBrowsingHistory(historyMode.current.past);
          setEvents(boundedManagedEvents([], result.events, 'newer'));
          observeTurn(selectedId!, result.turn_state);
          activeTurn = result.turn_state.active_turn;
          setPreview(!historyMode.current.past && result.preview ? { session: selectedId!, current: result.preview } : null);
          setLoadedSession(selectedId!);
          initialized = true;
        } else if (!historyMode.current.past) for (let page = 0; page < 8; page += 1) {
          const result = await managedSessions.events(selectedId!, cursor);
          if (cancelled) return;
          observeTurn(selectedId!, result.turn_state);
          activeTurn = result.turn_state.active_turn;
          if (historyMode.current.past) break;
          cursor = result.cursor;
          setEvents(current => boundedManagedEvents(current, result.events, 'newer'));
          more = result.has_more;
          if (!more) {
            setPreview(result.preview ? { session: selectedId!, current: result.preview } : null);
            break;
          }
        }
        if (Date.now() - readCount >= (activeTurn || historyMode.current.past ? 1000 : 5000)) {
          readCount = Date.now();
          const next = await managedSessions.get(selectedId!);
          if (cancelled) return;
          setStatus(next);
          observeTurn(selectedId!, next.turn_state);
          if (next.turn_state) activeTurn = next.turn_state.active_turn;
        }
        timer = setTimeout(() => void poll(), more ? 100 : activeTurn ? 300 : 1000);
      } catch (reason) {
        if (cancelled) return;
        setPreview(null);
        setStatus(null);
        setIssue(managedError(reason));
        timer = setTimeout(() => void poll(), 5000);
      }
    }
    void poll();
    return () => { cancelled = true; historyVersion.current += 1; clearTimeout(timer); };
  }, [selectedId, refresh]);
  useLayoutEffect(() => {
    const element = log.current;
    if (!selectedId || loadedSession !== selectedId || !element) return;
    if (hydratedSession.current !== selectedId || readingRestore.current) {
      const reading = readingRestore.current || uiState.current?.reading[selectedId];
      readingRestore.current = null;
      follow.current = reading?.follow ?? true;
      const anchor = reading?.anchor ? element.querySelector<HTMLElement>(`[data-sequence="${reading.anchor}"]`) : null;
      if (reading && !reading.follow && anchor && reading.offset !== undefined) {
        element.scrollTop += anchor.getBoundingClientRect().top - element.getBoundingClientRect().top - reading.offset;
      } else element.scrollTop = reading?.follow ? element.scrollHeight : reading?.top ?? element.scrollHeight;
      hydratedSession.current = selectedId;
    } else if (follow.current) {
      element.scrollTop = element.scrollHeight;
    }
  }, [selectedId, loadedSession, events, previewText, draft, compact, showList]);

  useEffect(() => {
    window.addEventListener('pagehide', flushReading);
    return () => {
      window.removeEventListener('pagehide', flushReading);
      if (readingTimer.current !== null) window.clearTimeout(readingTimer.current);
      flushReading();
    };
  }, [projectId]);

  function accepted(receipt: ManagedReceipt, request: Pending) {
    const { operation } = request;
    if (receipt.request_id !== request.request_id
      || (operation !== 'create' && receipt.session.session_id !== request.session_id)
      || (operation === 'steer' && (receipt.operation !== 'steer' || receipt.turn_id !== request.expected_turn_id))
      || (operation === 'create' && (
        (request.runtime_provider && receipt.session.runtime_provider !== request.runtime_provider)
        || (request.workspace_root && conversationPathKey(receipt.session.workspace_ref) !== conversationPathKey(request.workspace_root))))
      || !clearPending(request)) return false;
    if (operation === 'create' && receipt.session.runtime_provider === 'himind.builtin') {
      setNotice('已核对原请求，可以新建对话。');
      return true;
    }
    if (operation === 'steer') {
      if (uiState.current?.drafts[receipt.session.session_id] === request.content) saveDraft(receipt.session.session_id, '');
      if (alive.current && receipt.session.session_id === selectedId) {
        focusComposerAfterSteer.current = true;
        setNotice('已追加到原轮次。');
        setRefresh(value => value + 1);
      }
      return true;
    }
    if (operation === 'send') {
      if (readingTimer.current !== null) window.clearTimeout(readingTimer.current);
      pendingReading.current = null;
      saveDraft(receipt.session.session_id, '');
      updateUiState(state => ({ ...state,
        reading: { ...state.reading, [receipt.session.session_id]: { top: 0, follow: true } },
        lastSubmission: { ...state.lastSubmission, [receipt.session.session_id]: {
          requestId: receipt.request_id,
          ...(receipt.turn_id ? { turnId: receipt.turn_id } : {}),
          ...(receipt.provider_request_id ? { providerRequestId: receipt.provider_request_id } : {}),
          ...(request.had_attachments ? { hadAttachments: true } : {}),
        } },
      }));
      setRetryChoice('');
    }
    if (operation === 'create') {
      const latestDraft = request.workspace_root ? uiState.current?.firstDrafts?.[conversationPathKey(request.workspace_root)] : undefined;
      const restoredDraft = latestDraft ?? request.content;
      if (restoredDraft !== undefined) saveDraft(receipt.session.session_id, restoredDraft);
      if (request.workspace_root && latestDraft !== undefined) saveFirstDraft(request.workspace_root, '');
      updateUiState(state => ({ ...state, selectedSessionId: receipt.session.session_id }));
    }
    if (!alive.current) return true;
    if (operation === 'create') {
      targetSelectionHandled.current = true;
      setCodexAccess('text_suggestions');
      setClaudeAccess('selected_workspace_files');
      setHarnessAccess('read_only');
      setSearch(''); setQuery(''); setArchived(false); setDeleted(false);
      setCreateSettings(false);
      focusComposerAfterCreate.current = true;
      if (compact) setListOverride(false);
      setSelected(receipt.session);
      setReload(value => value + 1);
    }
    else if (receipt.session.session_id === selectedId || uiState.current?.selectedSessionId === receipt.session.session_id) {
      setAwaitingStart({session:receipt.session.session_id,after:events[events.length - 1]?.sequence || 0,request:receipt.provider_request_id,turn:receipt.turn_id});
    }
    setNotice(operation === 'create' ? '会话已创建' : '消息已接受');
    setRefresh(value => value + 1);
    return true;
  }
  async function showRequestFailure(request: Pending, reason: unknown) {
    if (alive.current) setIssue(managedError(reason));
    if (!readPending(projectId).some(item => item.request_id === request.request_id)) return;
    try {
      const result = await managedSessions.request(request.request_id);
      // Only a durable rejection can unblock another submission.
      if ('request' in result && result.request.request_id === request.request_id && result.request.state === 'rejected' && clearPending(request) && request.operation !== 'create' && alive.current) {
        if (request.operation === 'steer') focusComposerAfterSteer.current = true;
        setNotice(request.operation === 'steer' ? '追加未被接受，草稿已保留。请核对当前轮次。' : '消息未被接受，草稿已保留。编辑后可重新发送。');
      }
    } catch {
      // Keep the pending receipt for manual reconciliation.
    }
  }
  async function createFromComposer(intent: 'prepare' | 'send' | 'attach' | 'paste', image?: File) {
    if (selectedId || busy || pendingCreate || catalogIssue || !catalog || !path || path !== currentPath || !managedCreatableProviders.some(id => id === provider)) return;
    if (provider === 'acp.opencode' && !opencodeSelectionReady) return;
    if (intent === 'send' && !firstDraft.trim()) return;
    flushReading();
    setBusy(intent === 'send' ? '发送消息' : intent === 'prepare' ? '建立会话' : '准备附件');
    setIssue(null); setNotice('');
    const owner = paths.find(item => item.path === path)?.project_id;
    const access = provider === 'personal.codex' && codexAccess !== 'text_suggestions' ? codexAccess
      : provider === 'personal.claude' && claudeAccess !== 'selected_workspace_files' ? claudeAccess
      : provider === 'acp.deepseek-harness' ? harnessAccess
      : provider === 'acp.opencode' ? opencodeAccess : undefined;
    const request: Pending = {
      operation: 'create', request_id: crypto.randomUUID(), workspace_root: path,
      runtime_provider: provider, project_id: owner, ...(access ? { execution_access: access } : {}),
      ...(provider === 'acp.opencode' ? { runtime_instance_id: opencodeInstance } : {}),
      ...(firstDraft ? { content: firstDraft } : {}),
    };
    try {
      if (!stagePending(request)) return;
      const receipt = await managedSessions.create({ workspace_root: path, runtime_provider: provider, project_id: owner, request_id: request.request_id, ...(access ? { execution_access: access } : {}), ...(request.runtime_instance_id ? { runtime_instance_id: request.runtime_instance_id } : {}) });
      if (receipt.request_id !== request.request_id || receipt.session.runtime_provider !== provider
        || conversationPathKey(receipt.session.workspace_ref) !== conversationPathKey(path)) {
        setNotice('新对话身份待核对，草稿已保留。');
        return;
      }
      openAttachmentsAfterCreate.current = intent === 'attach';
      if (accepted(receipt, request) && alive.current) {
        if (intent === 'send') await submitToSession(receipt.session.session_id, firstDraft);
        if (intent === 'paste' && image) await prepareImage(receipt.session.session_id, image);
      }
    } catch (reason) { await showRequestFailure(request, reason); }
    finally { if (alive.current) setBusy(''); }
  }
  async function send(content = draft) {
    if (!selected || selected.runtime_provider === 'himind.builtin' || selectedDeleted || !historyReady || busy || imageRequest.current || pendingSend || !content.trim()
      || content.length > 32000 || view.activeTurn || waitingForInput || awaitingStart?.session === selectedId) return;
    setBusy('发送消息'); setIssue(null); setNotice('');
    try {
      await submitToSession(selected.session_id, content, selectedGrant?.id, selectedImage?.id);
    }
    finally { if (alive.current) setBusy(''); }
  }
  async function submitToSession(sessionId: string, content: string, grantId?: string, imageGrantId?: string) {
    const request: Pending = {
      operation: 'send', request_id: crypto.randomUUID(), session_id: sessionId, content,
      ...(grantId || imageGrantId ? { had_attachments: true } : {}),
    };
    try {
      if (!stagePending(request)) return;
      if (grantId) setFileGrant(null);
      if (imageGrantId) {
        imageGrantRef.current = null;
        setImageGrant(null);
      }
      accepted(await managedSessions.send(sessionId, content, request.request_id, grantId, imageGrantId), request);
    } catch (reason) { await showRequestFailure(request, reason); }
  }
  function stageMessage(row: ManagedEvent, mode: 'edit' | 'quote') {
    const raw = row.event.payload.content;
    if (!selectedId || row.session_id !== selectedId || !raw || busy || pendingSend) return;
    const content = mode === 'quote' ? raw.split('\n').map(line => '> ' + line).join('\n') + '\n\n' : raw;
    applyMessageDraft({ session: selectedId, content, mode });
  }
  function applyMessageDraft(item: NonNullable<typeof messageDraft>, append = false) {
    if (item.session !== selectedId || busy || pendingSend) return;
    const next = retryDraft(uiState.current?.drafts[item.session] ?? '', item.content, append);
    if (next.state === 'choose') { setMessageDraft(item); return; }
    setMessageDraft(null);
    if (next.state === 'too_long') { setNotice('超过 32000 字。请先缩短草稿，或手动复制原文的一部分。'); return; }
    saveDraft(item.session, next.content);
    setNotice(item.mode === 'edit' ? '已放入草稿。修改后可作为新消息发送。' : '引用已加入草稿。');
    requestAnimationFrame(() => draftInput.current?.focus());
  }
  async function steer() {
    if (!selected || selected.runtime_provider !== 'personal.codex' || selectedDeleted || !historyReady || busy || imageRequest.current || pendingSend
      || !draft.trim() || !view.activeTurn || waitingForInput || !canSteer || stoppingCodexTurn || selectedGrant || selectedImage) return;
    const request: Pending = { operation: 'steer', request_id: crypto.randomUUID(), session_id: selected.session_id,
      expected_turn_id: view.activeTurn, content: draft };
    setBusy('追加消息'); setIssue(null); setNotice('');
    try {
      if (!stagePending(request)) return;
      const receipt = await managedSessions.steer(selected.session_id, draft, request.request_id, request.expected_turn_id!);
      accepted(receipt, request);
    } catch (reason) { await showRequestFailure(request, reason); }
    finally { if (alive.current) setBusy(''); }
  }
  async function selectFiles(writable: boolean) {
    if (!selected || selected.runtime_provider !== 'personal.claude' || busy || pendingSend || view.activeTurn) return;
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
    setBusy('核对原消息'); setIssue(null); setNotice('');
    try {
      const result = await managedSessions.request(candidate.submission.requestId);
      if (!alive.current || retryContext.current.selectedId !== held.selectedId || retryContext.current.candidate?.key !== candidate.key) return;
      const message = recoveredManagedMessage(result, held.selectedId, candidate);
      if (!message) {
        setNotice('原请求状态未确认。请先核对会话，再编辑消息。'); return;
      }
      const content = message.event.payload.content!;
      const next = retryDraft(uiState.current?.drafts[held.selectedId] || '', content, append);
      if (next.state === 'choose') { setRetryChoice(candidate.key); return; }
      if (next.state === 'too_long') { setNotice('追加后超过 32000 字，请先缩短当前草稿。'); return; }
      saveDraft(held.selectedId, next.content);
      setRetryChoice('');
      setNotice(candidate.submission.hadAttachments || message.event.payload.image_count
        ? '已放入草稿。原消息的图片和文件权限需重新选择，确认后再发送。' : '已放入草稿，可修改后作为新消息发送。');
      requestAnimationFrame(() => draftInput.current?.focus());
    } catch (reason) {
      if (alive.current && retryContext.current.selectedId === held.selectedId) setIssue(managedError(reason));
    } finally { if (alive.current) setBusy(''); }
  }
  async function retryTextTurn() {
    const { selectedId: sessionId, candidate } = retryContext.current;
    if (!sessionId || !candidate || !canRetryTextTurn || busy) return;
    setBusy('核对原消息');
    setIssue(null);
    setNotice('');
    try {
      const receipt = await managedSessions.request(candidate.submission.requestId);
      if (!alive.current || retryContext.current.selectedId !== sessionId
        || retryContext.current.candidate?.key !== candidate.key || uiState.current?.drafts[sessionId]) return;
      const message = recoveredManagedMessage(receipt, sessionId, candidate);
      const original = message?.event.payload.content;
      if (!original?.trim() || message?.event.payload.image_count) {
        setNotice('原请求状态待确认。请先核对会话。');
        return;
      }
      saveDraft(sessionId, original);
      await submitToSession(sessionId, original);
    } catch (reason) {
      if (alive.current && retryContext.current.selectedId === sessionId) setIssue(managedError(reason));
    } finally {
      if (alive.current) setBusy('');
    }
  }
  async function prepareImage(sessionId: string, image?: File) {
    if (imageRequest.current) return;
    imageRequest.current = true;
    setImageBusy(true);
    setAttachmentIssue('');
    try {
      const grant = image ? await managedSessions.pasteImage(sessionId, image) : await managedSessions.selectImage(sessionId);
      if (grant && alive.current && uiState.current?.selectedSessionId === sessionId) {
        const held = { session: sessionId, value: grant };
        imageGrantRef.current = held;
        setImageGrant(held);
        const disclosure = draftInput.current?.form?.querySelector<HTMLDetailsElement>('.workspace-conversation-attachments');
        if (disclosure?.open) {
          disclosure.open = false;
          draftInput.current?.focus({ preventScroll: true });
        }
      } else if (grant) {
        void managedSessions.releaseImage(sessionId, grant.id).catch(() => {});
      }
    } catch (reason) {
      if (alive.current && uiState.current?.selectedSessionId === sessionId) setAttachmentIssue(managedError(reason).message);
    } finally {
      imageRequest.current = false;
      if (alive.current) setImageBusy(false);
    }
  }
  function pasteImage(event: ClipboardEvent<HTMLTextAreaElement>) {
    const images = Array.from(event.clipboardData.files).filter(file => file.type.startsWith('image/'));
    if (!images.length) return;
    event.preventDefault();
    const recipient = selected?.runtime_provider ?? provider;
    // Image input is a runtime capability, not an executor name. A fresh
    // session can only be preflighted for providers with a known image path;
    // existing sessions must use the capability reported by the runtime.
    const imageSupported = selected
      ? supportsNativeImageInput(recipient, capabilities?.supports_image_context)
      : supportsNativeImageInput(recipient, recipient === 'personal.codex');
    if (!imageSupported) {
      setAttachmentIssue('此会话不能粘贴图片。');
      return;
    }
    if (inProgress || busy || imageRequest.current || pendingSend || waitingForInput || (selected && !historyReady)) {
      setAttachmentIssue('当前无法添加图片，请稍后再试。');
      return;
    }
    if (images.length !== 1 || !['image/png', 'image/jpeg'].includes(images[0].type)) {
      setAttachmentIssue('请一次粘贴一张 PNG 或 JPEG 图片。');
      return;
    }
    if (selected) void prepareImage(selected.session_id, images[0]);
    else if (canCreate) void createFromComposer('paste', images[0]);
  }
  async function clearImage() {
    const held = imageGrantRef.current;
    imageGrantRef.current = null;
    setImageGrant(null);
    setAttachmentIssue('');
    draftInput.current?.focus({ preventScroll: true });
    if (held) await managedSessions.releaseImage(held.session, held.value.id).catch(() => {});
  }
  async function reconcilePending(request: Pending, restoreSteer = false) {
    if (busy || !readPending(projectId).some(item => item.request_id === request.request_id)) return;
    setBusy(restoreSteer ? '恢复追加' : '核对投递'); setIssue(null);
    setMissingSteerRequest('');
    try {
      const result = await managedSessions.request(request.request_id, true);
      if ('session' in result) accepted(result, request);
      else if (result.request.request_id === request.request_id && result.request.state === 'rejected' && clearPending(request)) {
        if (request.operation !== 'steer' && request.session_id && request.content) saveDraft(request.session_id, request.content);
        if (alive.current) {
          if (request.operation === 'steer') focusComposerAfterSteer.current = true;
          setNotice(request.operation === 'steer' ? '追加未被接受，草稿已保留。请核对当前轮次。' : '请求未被接受，可以重新发送。');
        }
      } else if (alive.current) setNotice('投递结果仍待确认，消息未重新发送。');
    } catch (reason) {
      const problem = managedError(reason);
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
    finally { if (alive.current) setBusy(''); }
  }
  async function reconnect() {
    if (!selected || selected.runtime_provider === 'himind.builtin' || busy) return;
    setBusy('重新连接'); setIssue(null); setNotice('');
    flushReading();
    try {
      await managedSessions.reconcile(selected.session_id);
      if (alive.current) { setRefresh(value => value + 1); setNotice('会话记录已核对'); }
    } catch (reason) { if (alive.current) setIssue(managedError(reason)); }
    finally { if (alive.current) setBusy(''); }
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
    setSelected(session);
    updateUiState(state => ({ ...state, selectedSessionId: session.session_id }));
    setIssue(null);
    setNotice('');
  }
  function closeHandoff() {
    setHandoffSource('');
    requestAnimationFrame(() => actionsMenu.current?.focus());
  }
  function stageHandoff(target: ManagedSession, text: string): string | undefined {
    if (selected?.project_id !== projectId || target.runtime_provider === 'himind.builtin' || target.project_id !== projectId || handoffSource !== selectedId || target.session_id === selectedId || text.length > 32_000) {
      return '无法把交接草稿放入此对话。';
    }
    if (readPending(projectId).some(row => row.operation === 'send' && (!row.session_id || row.session_id === target.session_id))) {
      return '目标会话有投递待核对，请先处理后再交接。';
    }
    flushReading();
    const current = readManagedConversationUiState(projectId);
    if (current.drafts[target.session_id]) return '目标已有草稿，请选择其他会话或先处理该草稿。';
    if (Object.keys(current.drafts).length >= 200) return '本机已保存 200 份草稿，请先处理一份旧草稿。';
    const next = { ...current, selectedSessionId: target.session_id, drafts: { ...current.drafts, [target.session_id]: text } };
    try { writeManagedConversationUiState(projectId, next); }
    catch { return '无法保存目标草稿，请检查本机存储后再试。'; }
    uiState.current = next;
    setDrafts(next.drafts);
    setFileGrant(null);
    setHandoffSource('');
    setIssue(null);
    setSelected(target);
    if (compact) setListOverride(false);
    if (archived || deleted || search || query) { setArchived(false); setDeleted(false); setSearch(''); setQuery(''); }
    setNotice('已放入目标草稿，确认后可发送。');
    requestAnimationFrame(() => draftInput.current?.focus());
  }
  async function organize(patch: { title?: string; pinned?: boolean; archived?: boolean; deleted?: boolean }) {
    if (!selectedId || busy || (patch.deleted !== undefined && (view.activeTurn || awaitingStart?.session === selectedId || waitingForInput || pendingSend))) return;
    setBusy('保存会话'); setIssue(null); setNotice('');
    try {
      await managedSessions.update(selectedId, patch);
      if (!alive.current) return;
      flushReading();
      setRename(null);
      setDeletePrompt(false);
      if (patch.archived !== undefined || patch.deleted !== undefined) { setSearch(''); setQuery(''); }
      if (patch.deleted === true || patch.archived === true) {
        setSelected(null);
        updateUiState(state => ({ ...state, selectedSessionId: null }));
      }
      if (patch.deleted === false) {
        setDeleted(false);
        setArchived(false);
        setRefresh(value => value + 1);
      }
      setNotice(patch.deleted === true ? '已删除对话，可在已删除中恢复。' : patch.deleted === false || patch.archived === false ? '会话已恢复'
        : patch.archived === true ? '会话已归档，可在已归档中恢复。' : '会话已保存');
      setReload(value => value + 1);
    } catch (reason) { if (alive.current) setIssue(managedError(reason)); }
    finally { if (alive.current) setBusy(''); }
  }
  function captureReading(): ConversationReadingPosition | null {
    const element = log.current;
    if (!element) return null;
    const rect = element.getBoundingClientRect();
    const anchor = [...element.querySelectorAll<HTMLElement>('[data-sequence]')].find(row => row.getBoundingClientRect().bottom > rect.top && row.getBoundingClientRect().top < rect.bottom);
    return { top: element.scrollTop, follow: element.scrollHeight - element.scrollTop - element.clientHeight < 64,
      ...(anchor ? { anchor: Number(anchor.dataset.sequence), offset: anchor.getBoundingClientRect().top - rect.top } : {}) };
  }
  async function earlierMessages() {
    const first = selectedEvents[0];
    if (!selectedId || !first || first.sequence <= 1 || historyBusy) return;
    const version = historyVersion.current;
    historyMode.current.past = true; follow.current = false;
    setBrowsingHistory(true); setPreview(null); setHistoryBusy(true); setIssue(null);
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
  function latestMessages() {
    if (!selectedId) return;
    if (readingTimer.current !== null) window.clearTimeout(readingTimer.current);
    pendingReading.current = null;
    updateUiState(state => ({ ...state, reading: { ...state.reading, [selectedId]: { top: 0, follow: true } } }));
    setRefresh(value => value + 1);
  }
  function recordReadingPosition() {
    const element = log.current;
    if (!element || !selectedId || hydratedSession.current !== selectedId) return;
    const atBottom = element.scrollHeight - element.scrollTop - element.clientHeight < 64;
    follow.current = atBottom;
    if (!atBottom && !historyMode.current.past) {
      historyMode.current.past = true;
      setBrowsingHistory(true); setPreview(null);
    }
    const previous = uiState.current?.reading[selectedId];
    if (previous?.follow === atBottom && (atBottom || previous.top === element.scrollTop) && !pendingReading.current) return;
    pendingReading.current = { sessionId: selectedId, ...(captureReading() || { top: element.scrollTop, follow: atBottom }), follow: atBottom && !historyMode.current.past };
    if (readingTimer.current !== null) window.clearTimeout(readingTimer.current);
    readingTimer.current = window.setTimeout(() => {
      readingTimer.current = null;
      flushReading();
    }, 180);
  }
  const streamState = status?.subscription?.state;
  const capabilities = status?.session.session_id === selectedId ? status?.runtime_capabilities : undefined;
  const canSteer = selected?.runtime_provider === 'personal.codex' && capabilities?.supports_turn_steer === true;
  const stoppingCodexTurn = Boolean(view.activeTurn && stopRequestedTurn?.session === selectedId
    && stopRequestedTurn?.turn === view.activeTurn);
  const stopSettled = stopRequestedTurn && stopRequestedTurn.session === selectedId && (
    control?.turn_id === stopRequestedTurn.turn && !control.active_turn
      && ['turn.completed', 'turn.failed', 'turn.canceled'].includes(control.outcome ?? '')
    || selectedEvents.some(({ event }) => event.turn_id === stopRequestedTurn.turn
      && ['turn.completed', 'turn.failed', 'turn.canceled'].includes(event.event_type)));
  const noticeText = notice === '停止请求已接受，正在等待执行器确认。' && stopSettled ? '停止请求已接受。' : notice;
  const commandsPossible = selected?.runtime_provider === 'personal.codex'
    && capabilities?.execution_access !== 'text_suggestions'
    || selected?.runtime_provider === 'personal.claude' && capabilities?.execution_access === 'full_access';
  const claudeFilesAvailable = capabilities?.execution_access === 'selected_workspace_files';
  const nativeInterrupt = status?.runtime_capabilities.supports_turn_interrupt;
  const readyClaude = selected?.runtime_provider === 'personal.claude' && !view.activeTurn;
  const readyCodex = selected?.runtime_provider === 'personal.codex' && nativeInterrupt;
  // ACP controllers close after each turn; a stopped idle stream is expected.
  const readyAcp = ['acp.deepseek-harness', 'acp.opencode'].includes(selected?.runtime_provider ?? '')
    && !view.activeTurn && !nativeOutcomeUnknown
    && ['stopped', 'not_started'].includes(streamState ?? '');
  const disconnected = streamState && ['stale', 'retrying', 'stopped', 'not_started'].includes(streamState)
    && !readyClaude && !readyCodex && !readyAcp;
  const sessionContext = selected ? [
    providerName(selected.runtime_provider),
    selected.runtime_provider === 'personal.codex' ? codexAccessLabel(capabilities?.execution_access)
      : selected.runtime_provider === 'personal.claude' ? claudeAccessLabel(capabilities?.execution_access)
      : selected.runtime_provider === 'acp.deepseek-harness' ? harnessAccessLabel(capabilities?.execution_access)
      : selected.runtime_provider === 'acp.opencode' ? opencodeAccessLabel(capabilities?.execution_access) : null,
    selected.workspace_ref,
  ].filter(Boolean).join(' · ') : '';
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
  const canDraftNew = Boolean(currentPath) && !busy;
  const canCreate = canDraftNew && !pendingCreate && !catalogIssue && Boolean(catalog) && (provider !== 'acp.opencode' || opencodeSelectionReady);
  const inProgress = !retired && (Boolean(view.activeTurn) || awaitingStart?.session === selectedId && Boolean(selectedId));
  const toolSettingsOpen = active && Boolean(selectedId) && settingsSession === selectedId && !historyView;
  const closeSessionSettings = useCallback(() => {
    setSettingsSession('');
    sessionSettingsToggle.current?.focus({ preventScroll: true });
  }, []);
  useEffect(() => {
    if (!toolSettingsOpen || compact) return;
    const dismissOnClick = (event: MouseEvent) => {
      if (!(event.target instanceof Node)) return;
      if (sessionSettingsToggle.current?.contains(event.target) || document.getElementById(settingsId)?.contains(event.target)) return;
      setSettingsSession('');
    };
    const dismissOnEscape = (event: KeyboardEvent) => {
      if (event.key === 'Escape' && !event.defaultPrevented && !event.isComposing) {
        event.preventDefault();
        closeSessionSettings();
      }
    };
    document.addEventListener('click', dismissOnClick);
    document.addEventListener('keydown', dismissOnEscape);
    return () => {
      document.removeEventListener('click', dismissOnClick);
      document.removeEventListener('keydown', dismissOnEscape);
    };
  }, [toolSettingsOpen, compact, settingsId, closeSessionSettings]);
  const failedTurnId = retryCandidate?.turnId;
  const canRetryTextTurn = Boolean(failedTurnId && !claudeAuthRequired && !draft && !browsingHistory && !disconnected
    && capabilities?.execution_access === 'text_suggestions' && !selectedGrant && !selectedImage
    && !retryCandidate?.submission.hadAttachments && !retryCandidate?.message?.event.payload.image_count
    && !view.entries.some(row => row.event.turn_id === failedTurnId && row.event.event_type.startsWith('tool.')));
  const regenerate = (() => {
    if (retired || selectedDeleted || !historyReady || inProgress || busy || pendingSend || waitingForInput || browsingHistory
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
    if (busy) return;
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
    if (compact) setListOverride(false);
    requestAnimationFrame(() => (draftInput.current ?? panel.current?.querySelector<HTMLButtonElement>('.workspace-conversation-welcome button'))?.focus({ preventScroll: true }));
  }
  const projectName = projectLabels?.get(projectId) || '当前项目';
  const sessionTitle = summary?.title?.replace(/\s+/g, ' ') || '新对话';
  const directoryInMenu = layout === 'narrow' && Boolean(context);
  const directory = selected
    ? <span className="workspace-conversation-directory-label" title={sessionContext}><small>目录</small> {directoryInMenu ? selected.workspace_ref : directoryName(selected.workspace_ref) || '未知目录'}</span>
    : <label className="workspace-conversations-context-select conversation-directory-select"><span>目录</span><select aria-label="对话目录" value={currentPath} title={currentPath} onChange={event => { targetSelectionHandled.current = true; setPath(event.target.value); }} disabled={Boolean(busy) || Boolean(pendingCreate)}>{paths.length ? paths.map(item => <option key={item.id} value={item.path} title={item.path}>{directoryName(item.path)}</option>) : <option value="">请选择目录</option>}</select></label>;
  const settingsPanel = selected && toolSettingsOpen ? <ManagedConversationSettings id={settingsId} headingId={settingsHeadingId} key={selectedId} session={selected}
    capabilities={capabilities} executor={status?.session.session_id === selectedId ? status.executor : undefined} onClose={closeSessionSettings} /> : null;
  const retryCatalog = () => { setIssue(null); setReload(value => value + 1); };
  const catalogFeedback = catalogIssue && issue ? <WorkspaceFeedback issue={issue} onRetry={retryCatalog} retryLabel="重新读取" disabled={loading} /> : null;
  const catalogFeedbackInComposer = !selected && paths.length > 0 && !historyView;
  function closeHistory() {
    setListOverride(false);
    listToggle.current?.focus({ preventScroll: true });
  }
  function toggleHistory() {
    if (historyView) {
      closeHistory();
      return;
    }
    setListOverride(!showList);
    if (compact) {
      setSettingsSession('');
      setCreateSettings(false);
      requestAnimationFrame(() => historySearch.current?.focus({ preventScroll: true }));
    }
  }
  function closeCreateSettings() {
    setCreateSettings(false);
    createSettingsToggle.current?.focus({ preventScroll: true });
  }
  const newConversation = <button type="button" className="btn conversation-new" disabled={Boolean(busy)} onClick={openDraft}><Plus size={16} aria-hidden="true" />新建对话</button>;
  const externalHistory = onOpenExternalHistory ? <button type="button" className="btn conversation-subtle-action" onClick={onOpenExternalHistory}>外部历史</button> : null;
  const connectionStatus = pendingSend ? null : waitingForInput ? <span>此会话等待你处理{inputLabels.join('、')}，请在原客户端继续。</span>
    : disconnected ? <><span>连接待恢复，已保存的消息仍可查看。</span><button className="btn" type="button" disabled={Boolean(busy)} onClick={() => void reconnect()}>重新连接</button></>
    : inProgress ? <span><BusyIndicator />{view.activeTurn ? '正在运行' : '消息已接受，等待开始'}</span> : null;
  const creationFields = createSettings ? <>
      <label>新对话执行器<select aria-label="对话执行器" value={provider} onChange={event => { const value = event.target.value as ManagedProvider; if (value === provider) return; setOpencodeProfiles({ project: projectId, state: 'loading', items: [] }); setProvider(value); updateUiState(state => ({ ...state, defaultProvider: value })); }} disabled={Boolean(busy) || Boolean(pendingCreate)}>{managedCreatableProviders.map(id => <option key={id} value={id}>{providerName(id)}</option>)}</select></label>
      {provider === 'personal.codex' ? <>
        <label>工具权限<select aria-label="Codex 工具权限" value={codexAccess} onChange={event => setCodexAccess(event.target.value as CodexExecutionAccess)} disabled={Boolean(busy) || Boolean(pendingCreate)}>
          <option value="text_suggestions">仅文字对话</option>
          <optgroup label="原生权限">
            <option value="read_only">只读分析 · 原生</option>
            <option value="workspace_write">工作区开发 · 原生</option>
            <option value="full_access">完全访问 · 原生</option>
          </optgroup>
          <optgroup label="兼容模式">
            <option value="workspace_tools">工作区执行 · 系统沙箱</option>
            <option value="workspace_tools_unelevated">工作区执行 · Windows 兼容沙箱</option>
          </optgroup>
        </select></label>
        <p className="workspace-conversations-access-note">仅影响新对话，已有对话权限保持不变。</p>
        {codexAccess !== 'text_suggestions' ? <p className="workspace-conversations-access-note">{codexAccessScope(codexAccess)}</p> : null}
        {codexAccess === 'workspace_tools' || codexAccess === 'workspace_tools_unelevated' ? <p className="workspace-conversations-access-note">{codexAccess === 'workspace_tools_unelevated' ? 'Windows 兼容沙箱隔离较少，需先完成安装。' : '需要已就绪的系统沙箱。'}</p> : null}
      </> : null}
      {provider === 'personal.claude' ? <>
        <label>工具权限<select aria-label="Claude Code 工具权限" value={claudeAccess} onChange={event => setClaudeAccess(event.target.value as ClaudeExecutionAccess | 'selected_workspace_files')} disabled={Boolean(busy) || Boolean(pendingCreate)}>
          <option value="selected_workspace_files">本轮指定文件 · 兼容</option>
          <option value="read_only">只读分析 · 原生</option>
          <option value="workspace_write" disabled>工作区开发 · 暂不支持</option>
          <option value="full_access">完全访问 · 原生</option>
        </select></label>
        <p className="workspace-conversations-access-note">仅影响新对话，已有对话权限保持不变。</p>
        <p className="workspace-conversations-access-note">{claudeAccessScope(claudeAccess)}</p>
        <p className="workspace-conversations-access-note">当前未提供工作区写入沙箱。</p>
      </> : null}
      {provider === 'acp.deepseek-harness' ? <>
        <label>工具权限<select aria-label="Harness 工具权限" value={harnessAccess} onChange={event => setHarnessAccess(event.target.value as NativeExecutionAccess)} disabled={Boolean(busy) || Boolean(pendingCreate)}>
          <option value="read_only">只读分析 · 原生</option>
          <option value="workspace_write">工作区开发 · 原生</option>
          <option value="full_access">完全访问 · 原生</option>
        </select></label>
        <p className="workspace-conversations-access-note">仅影响新对话，已有对话权限保持不变。</p>
        <p className="workspace-conversations-access-note">{harnessAccessScope(harnessAccess)}</p>
      </> : null}
      {provider === 'acp.opencode' ? <>
        <label>配置实例<select aria-label="OpenCode 配置实例" value={opencodeInstance} onChange={event => { const instance = event.target.value; setOpencodeInstance(instance); updateUiState(state => ({ ...state, defaultOpenCodeInstance: instance })); }} disabled={Boolean(busy) || Boolean(pendingCreate) || !opencodeProfilesReady}>
          {!opencodeProfile ? <option value={opencodeInstance}>{opencodeInstance}（不可用）</option> : null}
          {opencodeProfiles.items.map(item => <option key={item.provider_id} value={item.provider_id} disabled={!item.enabled}>{item.display_name} · {item.provider_id}{item.enabled ? '' : '（已停用）'}</option>)}
        </select></label>
        {opencodeSelectionIssue ? <p className="workspace-conversations-access-note" role={opencodeProfiles.state === 'error' ? 'alert' : 'status'}>{opencodeSelectionIssue}</p> : null}
        {opencodeProfile ? <p className="workspace-conversations-access-note">配置中的程序：{opencodeProfile.executable}<br />配置版本：{opencodeProfile.version || '未填写'}。启动时核对程序与协议，实际使用记录见会话设置。</p> : null}
        <button type="button" className="btn conversation-profile-refresh" disabled={Boolean(busy) || Boolean(pendingCreate) || opencodeProfiles.state === 'loading'} onClick={() => { setOpencodeProfiles({ project: projectId, state: 'loading', items: [] }); setProfileReload(value => value + 1); }}>刷新 OpenCode 配置</button>
        <label>工具权限<select aria-label="OpenCode 工具权限" value={opencodeAccess} onChange={event => setOpencodeAccess(event.target.value as Exclude<NativeExecutionAccess, 'workspace_write'>)} disabled={Boolean(busy) || Boolean(pendingCreate)}>
          <option value="read_only">只读分析 · 原生</option>
          <option value="full_access">完全访问 · 原生</option>
        </select></label>
        <p className="workspace-conversations-access-note">仅影响新对话，已有对话权限保持不变。</p>
        <p className="workspace-conversations-access-note">{opencodeAccessScope(opencodeAccess)}</p>
        <p className="workspace-conversations-access-note">此执行器未提供工作区写入沙箱。</p>
      </> : null}
      <button type="button" className="btn conversation-prepare-session" disabled={!canCreate} onClick={() => void createFromComposer('prepare')}>建立会话</button>
  </> : null;
  return <section ref={panel} className="workspace-conversations" aria-label="项目对话" onKeyDown={event => {
    if (event.key === 'Escape' && !event.defaultPrevented && !event.nativeEvent.isComposing && historyView) {
      event.preventDefault();
      closeHistory();
    }
  }}>
    <div className="workspace-conversations-toolbar" onKeyDown={event => {
      if (event.key === 'Escape' && createSettings && !compact && !event.nativeEvent.isComposing) {
        event.preventDefault();
        event.stopPropagation();
        closeCreateSettings();
      }
    }}>
      <div className="conversation-workspace-row">
        <button ref={listToggle} type="button" className="btn btn-icon conversation-history-toggle conversation-subtle-action" aria-label={historyView ? '返回对话' : '对话列表'} title={historyView ? '返回对话' : showList ? '收起对话列表' : '展开对话列表'} aria-expanded={showList} aria-controls={listId} onClick={toggleHistory}>{historyView ? <ArrowLeft size={17} aria-hidden="true" /> : <PanelLeft size={17} aria-hidden="true" />}</button>
        {historyView ? <><h2 className="conversation-history-heading" tabIndex={-1} data-conversation-entry>对话历史</h2>{externalHistory}</> : <>
          {context ? <div className="workspace-conversations-context">{context(directoryInMenu ? directory : undefined)}</div> : null}
          {!directoryInMenu ? directory : null}
        </>}
        {newConversation}
      </div>
      {!historyView ? <div className="conversation-session-row">
          {selected ? <header className="workspace-conversation-head">
            <div className="workspace-conversation-heading">
              <h2 tabIndex={-1} data-conversation-entry title={sessionTitle}>{sessionTitle}</h2>
              <span className="workspace-conversation-executor">{providerName(selected.runtime_provider)}</span>
            </div>
            <div className="workspace-conversation-actions">
            <details className="workspace-conversation-menu" key={`actions:${selectedId}`} onBlur={event => {
              if (!event.currentTarget.contains(event.relatedTarget as Node | null)) event.currentTarget.open = false;
            }} onKeyDown={event => {
              if (event.key === 'Escape') { event.currentTarget.open = false; event.currentTarget.querySelector('summary')?.focus(); }
            }} onClick={event => {
              if (event.target instanceof Element && event.target.closest('button')) event.currentTarget.open = false;
            }}>
              <summary ref={actionsMenu} className="btn btn-icon conversation-subtle-action" aria-label="更多会话操作" title="更多会话操作"><MoreHorizontal size={17} aria-hidden="true" /><span className="sr-only">更多会话操作</span></summary>
              <div><p className="conversation-menu-title">{sessionTitle}</p>{selectedDeleted ? <button type="button" className="btn" disabled={Boolean(busy)} onClick={() => void organize({ deleted: false })}>恢复已删除的对话</button> : <>
                <button type="button" className="btn" aria-pressed={Boolean(summary?.pinned)} disabled={Boolean(busy)} onClick={() => void organize({ pinned: !summary?.pinned })}>{summary?.pinned ? '取消置顶' : '置顶'}</button>
                <button type="button" className="btn" disabled={Boolean(busy)} onClick={() => setRename(summary?.title || '')}>重命名</button>
                <button type="button" className="btn" disabled={Boolean(busy)} onClick={() => void organize({ archived: !summary?.archived })}>{summary?.archived ? '恢复会话' : '归档'}</button>
                <button type="button" className="btn" disabled={Boolean(busy) || selected.project_id !== projectId} title={selected.project_id !== projectId ? '请从此对话所属项目发起交接' : undefined} onClick={() => setHandoffSource(selected.session_id)}>交接到另一对话</button>
                <button type="button" className="btn" disabled={Boolean(busy) || !historyReady || inProgress || waitingForInput || Boolean(pendingSend)} onClick={() => { actionsMenu.current?.focus(); setDeletePrompt(true); }}>删除对话</button>
              </>}</div>
            </details>
            <button ref={sessionSettingsToggle} type="button" className="btn btn-icon conversation-settings-toggle"
              title={toolSettingsOpen ? '关闭会话设置' : '会话设置'} aria-label="会话设置"
              aria-controls={toolSettingsOpen ? settingsId : undefined} aria-expanded={toolSettingsOpen}
              onClick={() => { setCreateSettings(false); setSettingsSession(toolSettingsOpen ? '' : selectedId || ''); }}>
              <SlidersHorizontal size={16} aria-hidden="true" /><span>会话设置</span>
            </button>
          </div></header> : <header className="workspace-conversation-head">
            <div className="workspace-conversation-heading">
              <h2 tabIndex={-1} data-conversation-entry>新对话</h2>
              <span className="workspace-conversation-executor">{providerName(provider)}</span>
            </div>
          </header>}
       {!selected ? <button ref={createSettingsToggle} type="button" className="btn conversation-subtle-action conversation-create-toggle" title="新对话的执行器与权限" aria-label="新建设置" aria-expanded={createSettings} aria-controls={createSettingsId} onClick={() => { setSettingsSession(''); setCreateSettings(value => !value); }}><SlidersHorizontal size={16} aria-hidden="true" />执行设置</button> : null}
      </div> : null}
      {createSettings && !compact ? <div ref={createSettingsPanel} className="workspace-conversations-create" id={createSettingsId} role="region" aria-label="新对话设置" onBlur={event => {
        if (!event.currentTarget.parentElement?.contains(event.relatedTarget as Node | null)) setCreateSettings(false);
      }}>{creationFields}</div> : null}
    </div>
    {active && createSettings && compact ? <ModalSurface className="conversation-settings-drawer" titleId={createSettingsHeadingId} onClose={closeCreateSettings} dismissOnBackdrop>
      <section id={createSettingsId} className="workspace-conversation-settings" aria-labelledby={createSettingsHeadingId}>
        <header className="workspace-conversation-settings-toolbar">
          <h3 id={createSettingsHeadingId} tabIndex={-1} data-initial-focus>新对话设置</h3>
          <div className="workspace-conversation-settings-actions"><button type="button" className="btn btn-icon" aria-label="关闭新对话设置" onClick={closeCreateSettings}><X size={17} aria-hidden="true" /></button></div>
        </header>
        <div className="workspace-conversation-settings-body conversation-create-fields">{creationFields}</div>
      </section>
    </ModalSurface> : null}
    {compact && settingsPanel ? <ModalSurface className="conversation-settings-drawer" titleId={settingsHeadingId} onClose={closeSessionSettings} dismissOnBackdrop>{settingsPanel}</ModalSurface> : null}
    {catalogIssue ? !catalogFeedbackInComposer && catalogFeedback : issue && !deletePrompt ? <WorkspaceFeedback issue={issue} /> : null}
    <div className={busy || stateWarning || !["会话已创建", "消息已接受"].includes(noticeText) ? "workspace-conversations-feedback" : "sr-only"} role="status">{busy ? <><BusyIndicator />{busy}…</> : stateWarning || noticeText || (!selectedId && provider === 'acp.opencode' ? opencodeSelectionIssue : '')}</div>
    {pendingCreate && !selected ? <div className="workspace-conversations-pending"><span>新对话创建结果待核对，请先核对再发送。草稿可继续编辑。{pendingCreate.runtime_instance_id ? ` · ${pendingCreate.runtime_instance_id}` : ''}</span><button className="btn" type="button" disabled={Boolean(busy)} onClick={() => void reconcilePending(pendingCreate)}>核对创建</button></div> : null}
    {pendingSend ? <div className="workspace-conversations-pending">
      <span>{missingSteerRequest === pendingSend.request_id ? '未找到这次追加的投递记录' : '有一项投递待核对'}</span>
      {missingSteerRequest === pendingSend.request_id
        ? <button className="btn" type="button" disabled={Boolean(busy)} onClick={() => void reconcilePending(pendingSend, true)}>恢复追加</button>
        : <button className="btn" type="button" disabled={Boolean(busy)} onClick={() => void reconcilePending(pendingSend)}>核对投递</button>}
    </div> : null}
    {connectionStatus && !historyView ? <div className="workspace-conversation-scope conversation-session-status" role="status">{connectionStatus}</div> : null}
    <div className={`workspace-conversations-body${compact || !showList ? ' is-single-pane' : ''}`}>
      <aside id={listId} hidden={!showList} className="workspace-conversations-list" aria-label="对话列表">
        {!historyView ? <div className="workspace-conversations-list-head"><strong>最近对话</strong>{externalHistory}</div> : null}
        <div className="workspace-conversations-filter">
          <label className="workspace-conversations-search"><Search size={15} aria-hidden="true" /><input ref={historySearch} type="search" aria-label="搜索对话" placeholder="搜索对话" value={search} maxLength={200} disabled={Boolean(busy)} onChange={event => setSearch(event.target.value)} /></label>
          <label><select aria-label="对话状态" value={deleted ? 'deleted' : archived ? 'archived' : 'active'} disabled={Boolean(busy)} onChange={event => {
            flushReading();
            setSearch(''); setQuery('');
            setArchived(event.target.value === 'archived'); setDeleted(event.target.value === 'deleted');
          }}><option value="active">近期</option><option value="archived">已归档</option><option value="deleted">已删除</option></select></label>
        </div>
        {loading && !catalog ? <p role="status"><BusyIndicator />读取对话…</p> : null}
        {[...projectThreads].map(([id, sessions]) => <Fragment key={id}>
          {includeChildren ? <h3 className="workspace-conversations-list-group" title={projectLabels?.get(id)}>{projectLabels?.get(id) || projectName}</h3> : null}
          {sessions.map(session => <button type="button" key={session.session_id} aria-pressed={selectedId === session.session_id} className={selectedId === session.session_id ? 'active' : ''} disabled={Boolean(busy)} onClick={() => { selectSession(session); if (compact) closeHistory(); }}>
          <strong>{catalog?.summaries[session.session_id]?.pinned ? <Pin size={12} aria-label="已置顶" /> : null}<span title={catalog?.summaries[session.session_id]?.title || undefined}>{catalog?.summaries[session.session_id]?.title?.replace(/\s+/g, ' ') || '新对话'}</span></strong>
          <span>{[providerName(session.runtime_provider), timeLabel(catalog?.summaries[session.session_id]?.updated_at)].filter(Boolean).join(' · ')}</span>
          </button>)}
        </Fragment>)}
        {!loading && !catalogIssue && !catalog?.sessions.length && !catalog?.next_cursor ? <p>{query ? '没有匹配的对话。' : deleted ? '没有已删除的对话。' : archived ? '还没有归档的对话。' : '还没有对话，发送消息即可新建。'}</p> : null}
        {catalog?.next_cursor ? <button className="btn" type="button" disabled={Boolean(busy)} onClick={() => void moreSessions()}>更多对话</button> : null}
      </aside>
      {selected ? <div className="workspace-conversation-stage" hidden={historyView}>
        <div className={toolSettingsOpen && !compact ? "workspace-conversation-stage-grid has-session-settings" : "workspace-conversation-stage-grid"}>
        {!compact ? settingsPanel : null}
        <div className="workspace-conversation">
        <div className="workspace-conversation-content">

          {active && deletePrompt && !selectedDeleted && !historyView ? <ModalSurface className="conversation-folder-dialog conversation-delete-dialog" titleId={deleteHeadingId} onClose={() => { if (!busy) setDeletePrompt(false); }} fallbackFocus={() => actionsMenu.current}>
            <header className="modal-head"><strong id={deleteHeadingId}>删除对话确认</strong></header>
            <div className="conversation-folder-body">
              <p>删除「{sessionTitle}」后可从「已删除」恢复。执行器中的原生记录仍保留。</p>
              {issue ? <WorkspaceFeedback issue={issue} /> : null}
            </div>
            <footer className="modal-actions">
              <button type="button" className="btn" data-initial-focus disabled={Boolean(busy)} onClick={() => setDeletePrompt(false)}>取消</button>
              <button type="button" className="btn btn-danger" disabled={Boolean(busy) || inProgress || waitingForInput || Boolean(pendingSend)} onClick={() => void organize({ deleted: true })}>确认删除</button>
            </footer>
          </ModalSurface> : null}
          {active && handoffSource === selectedId ? <ManagedConversationHandoff key={`handoff:${handoffSource}`} projectId={projectId} source={selected} close={closeHandoff} stage={stageHandoff} /> : null}
          {active && canLinkArtifact && artifactPicker && artifactPicker.source.session_id === selectedId ? <ManagedWorkflowArtifactPicker
            key={`${selectedId}:${artifactPicker.source.sequence}`} source={artifactPicker.source}
            onClose={closeArtifactPicker} onLinked={recordArtifactLink} /> : null}
          {rename !== null ? <form className="workspace-conversation-rename" onSubmit={event => { event.preventDefault(); void organize({ title: rename.trim() }); }}>
            <label htmlFor="workspace-conversation-title">会话标题<input id="workspace-conversation-title" autoFocus value={rename} maxLength={120} disabled={Boolean(busy)} placeholder="留空恢复默认标题" onChange={event => setRename(event.target.value)} onKeyDown={event => { if (event.key === 'Escape') setRename(null); }} /></label>
            <button type="submit" className="btn" disabled={Boolean(busy)}>保存标题</button><button type="button" className="btn" disabled={Boolean(busy)} onClick={() => setRename(null)}>取消</button>
          </form> : null}
          <div key={selectedId} className="workspace-conversation-messages" role="log" aria-label="对话消息" ref={log} onScroll={recordReadingPosition}>
            <div className="workspace-conversation-transcript">
            {(selectedEvents[0]?.sequence ?? 0) > 1 ? <button type="button" className="btn" disabled={historyBusy || !historyReady} onClick={() => void earlierMessages()}>{historyBusy ? '正在读取历史…' : '加载更早的消息'}</button> : null}
            <ManagedConversationTimeline key={selectedId} entries={view.entries} provider={providerName(selected.runtime_provider)} activeTurn={retired ? "" : view.activeTurn}
              onRevealResult={revealResult} onStageMessage={!retired && !selectedDeleted && historyReady && !busy && !pendingSend ? stageMessage : undefined} regenerate={regenerate}
              onOpenWorkflowRun={selectedDeleted ? undefined : onOpenWorkflowRun} onLinkArtifact={canLinkArtifact ? openArtifactPicker : undefined} />
            {previewText ? <ManagedConversationPreview provider={providerName(selected.runtime_provider)} content={previewText} /> : null}
            {!view.entries.length && !inProgress && !view.outcome && !retired ? <div className="workspace-conversation-welcome">
              {historyReady ? <>
                <h3>想在这个工作区做什么？</h3>
              </> : <p role="status"><BusyIndicator />正在读取对话消息…</p>}
            </div> : null}
            {!inProgress && view.outcome === 'turn.canceled' ? <p>{commandsPossible ? '本轮生成已停止；已启动的命令可能继续运行。' : '本轮已停止'}</p> : null}
            {view.outcome === 'turn.failed' ? <section className="workspace-conversation-turn-error" aria-label="本轮失败">
              <strong>本轮未完成</strong>
              <p role="status">{claudeAuthRequired ? 'Claude Code 未通过认证，请在原客户端检查登录后重试。'
                : nativeAuthRequired && selected.runtime_provider === 'acp.deepseek-harness' ? 'Harness 未通过认证，请在官方客户端检查登录后再试。'
                : nativeAuthRequired && selected.runtime_provider === 'acp.opencode' ? 'OpenCode 未通过认证，请在原客户端检查模型来源后再试。'
                : nativeOutcomeUnknown ? '连接中断，结果未知。核对文件和工具结果后再续聊。'
                : '可发送新消息继续。'}</p>
              {retryCandidate ? <div className="workspace-conversation-retry">
              {retryChoice === retryCandidate.key ? <>
                <p>当前已有草稿，可以把原消息追加到末尾。</p>
                <button type="button" className="btn" disabled={Boolean(busy)} onClick={() => void editFailedMessage(true)}>追加到草稿</button>
                <button type="button" className="btn" disabled={Boolean(busy)} onClick={() => setRetryChoice('')}>取消</button>
              </> : <>
                {canRetryTextTurn ? <button type="button" className="btn" disabled={Boolean(busy)} onClick={() => void retryTextTurn()}>重试消息</button> : null}
                <button type="button" className="btn" disabled={Boolean(busy)} onClick={() => void editFailedMessage()}>编辑为新消息</button>
              </>}
              </div> : null}
            </section> : null}
            </div>
          </div>
          {browsingHistory ? <div className="workspace-conversation-history"><span>正在查看历史消息</span><button type="button" className="btn" disabled={historyBusy} onClick={latestMessages}><ArrowDown size={14} aria-hidden="true" />返回最新消息</button></div> : null}
        </div>
        {selectedDeleted ? <p className="workspace-conversation-retired">此对话已删除。恢复后可继续。</p> : <form className="workspace-conversation-compose" onSubmit={event => { event.preventDefault(); void send(); }}>
          {messageDraft?.session === selectedId && messageDraft ? <div className="workspace-conversation-retry" role="group" aria-label="保留当前草稿">
            <p>已有草稿。要将{messageDraft.mode === 'quote' ? '引用' : '原消息'}追加到末尾吗？</p>
            <button type="button" className="btn" autoFocus onClick={() => applyMessageDraft(messageDraft, true)}>追加到草稿</button>
            <button type="button" className="btn" onClick={() => { setMessageDraft(null); draftInput.current?.focus(); }}>取消</button>
          </div> : null}
          <div className="workspace-conversation-composer-card" onKeyDown={event => {
            if (event.key !== 'Escape') return;
            const disclosure = event.currentTarget.querySelector<HTMLDetailsElement>('details[open]');
            if (disclosure) { event.stopPropagation(); disclosure.open = false; disclosure.querySelector('summary')?.focus(); }
          }}>
          {claudeFilesAvailable && !view.activeTurn && awaitingStart?.session !== selectedId ? <details className="workspace-conversation-attachments" key={`files:${selectedId}`}>
            <summary aria-label="添加附件" title="选择本轮文件"><Plus size={20} aria-hidden="true" /></summary>
            <fieldset className="workspace-conversation-files" disabled={Boolean(busy) || Boolean(pendingSend)}>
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
          {selected && !inProgress && supportsNativeImageInput(selected.runtime_provider, capabilities?.supports_image_context) ? <details className="workspace-conversation-attachments" key={`images:${selectedId}`}>
            <summary aria-label="添加附件" title="选择图片或直接粘贴截图"><Plus size={20} aria-hidden="true" /></summary>
            <fieldset className="workspace-conversation-files workspace-conversation-images" disabled={Boolean(busy) || imageBusy || Boolean(pendingSend) || waitingForInput}>
            <legend>本轮图片上下文</legend>
            <div>
              <button type="button" className="btn" onClick={() => void prepareImage(selected.session_id)}><ImagePlus size={14} aria-hidden="true" />选择图片</button>
            </div>
            {selectedImage ? <p role="status">{selectedImage.name} · 仅随下一条消息发送；执行器可能保留图片历史。</p>
              : <p>仅 PNG/JPEG；选择范围限当前工作区。也可以直接粘贴截图。</p>}
            </fieldset>
          </details> : null}
          {selectedImage ? <div className="workspace-conversation-thumbnail" title={selectedImage.name}>
            {selectedImage.preview_url?.startsWith('data:image/png;base64,')
              ? <img src={selectedImage.preview_url} alt={selectedImage.name} width={76} height={68} />
              : <span className="workspace-conversation-thumbnail-fallback">{selectedImage.name}</span>}
            <button type="button" aria-label="移除图片" title="移除图片" disabled={imageBusy} onClick={() => void clearImage()}><span><X size={13} aria-hidden="true" /></span></button>
          </div> : null}
          <textarea ref={draftInput} aria-label="消息" aria-describedby={composerShortcutsId} value={draft} maxLength={32000} rows={1} disabled={retired || Boolean(busy) || Boolean(pendingSend)} onChange={event => { if (selectedId) saveDraft(selectedId, event.target.value); }} placeholder={retired ? "此会话保留为历史记录" : inProgress ? canSteer && !stoppingCodexTurn ? "写一条草稿，可追加到当前轮次…" : "写一条草稿，完成后发送…" : "继续这项工作…"} onPaste={pasteImage} onKeyDown={event => { if (isSendKey(event) && !inProgress) { event.preventDefault(); void send(); } }} />
          {selectedGrant ? <small className="workspace-conversation-file-scope">{selectedGrant.writable ? '可修改' : '只读'} · {selectedGrant.files.length} 个文件</small> : null}
          {!retired && view.activeTurn && historyReady && canSteer && !stoppingCodexTurn ? <button type="button" className="btn" disabled={Boolean(busy) || Boolean(pendingSend) || !draft.trim() || waitingForInput || imageBusy || Boolean(selectedGrant) || Boolean(selectedImage)} onClick={() => void steer()}>追加到当前轮次</button> : null}
          {!retired && view.activeTurn && historyReady ? <button type="button" className="workspace-conversation-send-action" aria-label={stoppingCodexTurn ? '正在停止' : nativeInterrupt ? '停止本轮' : '停止会话'} disabled={Boolean(busy) || stoppingCodexTurn} onClick={() => void stop()} title={commandsPossible ? '停止本轮生成；已启动命令可能继续运行' : nativeInterrupt ? '停止当前轮次' : '停止会话'}><Square size={16} fill="currentColor" aria-hidden="true" /></button> : <button type="submit" className="workspace-conversation-send-action" aria-label="发送" title="发送" disabled={retired || !historyReady || Boolean(busy) || imageBusy || Boolean(pendingSend) || !draft.trim() || waitingForInput || awaitingStart?.session === selectedId}><ArrowUp size={20} aria-hidden="true" /></button>}
          </div>
          {attachmentIssue || imageBusy ? <div className="workspace-conversation-compose-meta">
            {attachmentIssue ? <span role="alert" className="workspace-conversation-attachment-error">{attachmentIssue}</span> : <span role="status">正在准备图片…</span>}
          </div> : null}
          <span className="sr-only" id={composerShortcutsId}>{inProgress ? canSteer && !stoppingCodexTurn ? '运行中可写草稿，点击追加后送入本轮' : '运行中可写草稿，完成后发送' : 'Enter 发送 · Shift+Enter 换行'}</span>
        </form>}
        </div>
        </div>
      </div> : <div className="workspace-conversation workspace-conversation-new" hidden={historyView}>
        <div className="workspace-conversation-start">
          <div className="workspace-conversation-welcome workspace-conversation-transcript">
            <h2>{paths.length ? '想在这个工作区做什么？' : '为对话选择工作区'}</h2>
            {!paths.length ? <><p>打开文件夹并关联到当前项目。</p>{onAddDirectory ? <button type="button" className="btn" onClick={onAddDirectory}>打开文件夹</button> : null}</> : null}
          </div>
        </div>
        {paths.length ? <form className="workspace-conversation-compose" onSubmit={event => { event.preventDefault(); void createFromComposer('send'); }}>
          {catalogFeedbackInComposer && catalogFeedback ? <div id={composerStatusId} className="conversation-composer-feedback">{catalogFeedback}</div>
            : !catalog && !catalogIssue && firstDraft ? <div id={composerStatusId} className="workspace-conversation-compose-meta conversation-composer-feedback" role="status">正在核对会话列表，草稿已保存。</div> : null}
          <div className="workspace-conversation-composer-card">
            <textarea ref={draftInput} aria-label="消息" aria-describedby={catalogFeedback || !catalog && firstDraft ? `${composerShortcutsId} ${composerStatusId}` : composerShortcutsId} value={firstDraft} maxLength={32000} rows={1}
              disabled={!canDraftNew} placeholder="输入消息…"
              onChange={event => { targetSelectionHandled.current = true; saveFirstDraft(currentPath, event.target.value); }} onPaste={pasteImage}
              onKeyDown={event => {
                if (isSendKey(event)) {
                  event.preventDefault();
                  void createFromComposer('send');
                }
              }} />
            {provider === 'personal.codex' || provider === 'personal.claude' && claudeAccess === 'selected_workspace_files' ? <button type="button" className="conversation-first-attachment"
              aria-label="添加附件" title="添加附件" disabled={!canCreate} onClick={() => void createFromComposer('attach')}>
              <Plus size={20} aria-hidden="true" />
            </button> : null}
            <button type="submit" className="workspace-conversation-send-action" aria-label="发送" title="发送" disabled={!canCreate || !firstDraft.trim()}>
              <ArrowUp size={20} aria-hidden="true" />
            </button>
          </div>
          {attachmentIssue ? <div className="workspace-conversation-compose-meta">
            <span role="alert" className="workspace-conversation-attachment-error">{attachmentIssue}</span>
          </div> : null}
          <span className="sr-only" id={composerShortcutsId}>Enter 发送 · Shift+Enter 换行</span>
        </form> : null}
      </div>}
    </div>
  </section>;
}
