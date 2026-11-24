import { Fragment, useEffect, useId, useLayoutEffect, useMemo, useRef, useState, type ReactNode } from 'react';
import { ArrowDown, ArrowRight, ArrowUp, ImagePlus, MessageSquareText, MoreHorizontal, Paperclip, PanelLeft, Pin, Plus, Search, SlidersHorizontal, Square } from 'lucide-react';
import { agentApi, type WorkspaceRegistryBinding } from '../services/agentApi';
import { managedCreatableProviders, managedProviderNames, managedSessions, type CodexExecutionAccess, type ManagedCatalog, type ManagedEvent, type ManagedFileGrant, type ManagedImageGrant, type ManagedPreview, type ManagedProvider, type ManagedReceipt, type ManagedSession, type ManagedStatus, type ManagedTurnState } from '../services/managedSessions';
import { boundedManagedEvents, managedConversation, managedError, visibleManagedPreview } from './managedConversationModel';
import { readManagedConversationUiState, writeManagedConversationUiState, type ConversationReadingPosition, type ManagedConversationUiState } from './managedConversationUiState';
import { WorkspaceFeedback, type WorkspaceIssue } from './WorkspaceFeedback';
import { BusyIndicator } from '../components/BusyIndicator';
import { ManagedConversationPreview, ManagedConversationTimeline } from './ManagedConversationTimeline';
import { codexAccessLabel, ManagedConversationSettings } from './ManagedConversationSettings';
import { ManagedConversationHandoff } from './ManagedConversationHandoff';
import { conversationPathKey } from './conversationWorkspaceTarget';
import { failedManagedSubmission, recoveredManagedMessage, retryDraft } from './managedConversationRetry';
import './WorkspaceConversationPanel.css';

type Props = { onOpenHelp?: () => void; projectId: string; includeChildren: boolean; paths: WorkspaceRegistryBinding[]; projectLabels?: ReadonlyMap<string, string>; initialPath?: string; context?: ReactNode; onRevealResult?: (path: string, sessionId: string) => Promise<void> };
const emptyEvents: ManagedEvent[] = [];
type Pending = { request_id: string; operation: 'create' | 'send' | 'steer'; session_id?: string; expected_turn_id?: string; content?: string; workspace_root?: string; runtime_provider?: ManagedProvider; project_id?: string; execution_access?: CodexExecutionAccess; had_attachments?: boolean };
const providerName = (provider: ManagedProvider) => managedProviderNames[provider] ?? provider;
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

export function WorkspaceConversationPanel({ projectId, includeChildren, paths, projectLabels, initialPath, context, onRevealResult, onOpenHelp }: Props) {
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
  const [codexAccess, setCodexAccess] = useState<CodexExecutionAccess>('text_suggestions');
  const [drafts, setDrafts] = useState(() => readManagedConversationUiState(projectId).drafts);
  const [pending, setPending] = useState<Pending[]>(() => readPending(projectId));
  const [busy, setBusy] = useState('');
  const [missingSteerRequest, setMissingSteerRequest] = useState('');
  const [fileGrant, setFileGrant] = useState<{ session: string; value: ManagedFileGrant } | null>(null);
  const [imageGrant, setImageGrant] = useState<{ session: string; value: ManagedImageGrant } | null>(null);
  const imageGrantRef = useRef<{ session: string; value: ManagedImageGrant } | null>(null);
  const [loading, setLoading] = useState(true);
  const [catalogIssue, setCatalogIssue] = useState(false);
  const [issue, setIssue] = useState<WorkspaceIssue | null>(null);
  const [notice, setNotice] = useState('');
  const [retryChoice, setRetryChoice] = useState('');
  const [stateWarning, setStateWarning] = useState('');
  const [reload, setReload] = useState(0);
  const [refresh, setRefresh] = useState(0);
  const [loadedSession, setLoadedSession] = useState('');
  const [search, setSearch] = useState('');
  const [query, setQuery] = useState('');
  const [archived, setArchived] = useState(false);
  const [rename, setRename] = useState<string | null>(null);
  const [settingsSession, setSettingsSession] = useState('');
  const [handoffSource, setHandoffSource] = useState('');
  const [turnState, setTurnState] = useState<{ session: string; value: ManagedTurnState } | null>(null);
  const [browsingHistory, setBrowsingHistory] = useState(false);
  const [historyBusy, setHistoryBusy] = useState(false);
  const [createSettings, setCreateSettings] = useState(false);
  const [compact, setCompact] = useState(false);
  const [listOverride, setListOverride] = useState<boolean | null>(null);
  const [awaitingStart, setAwaitingStart] = useState<{session: string; after: number; request?: string; turn?: string | null} | null>(null);
  const [stopRequestedTurn, setStopRequestedTurn] = useState<{session: string; turn: string} | null>(null);
  const panel = useRef<HTMLElement>(null);
  const draftInput = useRef<HTMLTextAreaElement>(null);
  const actionsMenu = useRef<HTMLElement>(null);
  const listToggle = useRef<HTMLButtonElement>(null);
  const createSettingsToggle = useRef<HTMLButtonElement>(null);
  const createSettingsPanel = useRef<HTMLDivElement>(null);
  const focusComposerAfterCreate = useRef(false);
  const focusComposerAfterSteer = useRef(false);
  const listId = useId();
  const createSettingsId = useId();
  const settingsId = useId();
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
  const showList = listOverride ?? !compact;
  useLayoutEffect(() => {
    const element = panel.current;
    if (!element) return;
    const measure = () => {
      const width = element.getBoundingClientRect().width;
      if (width > 0) setCompact(width < 900);
    };
    measure();
    const observer = new ResizeObserver(measure);
    observer.observe(element);
    return () => observer.disconnect();
  }, []);
  const selectedGrant = fileGrant?.session === selectedId ? fileGrant?.value : undefined;
  const selectedImage = imageGrant?.session === selectedId ? imageGrant?.value : undefined;
  const pendingCreate = pending.find(request => request.operation === 'create');
  const pendingSend = selectedId
    ? pending.find(request => request.operation !== 'create' && (!request.session_id || request.session_id === selectedId))
    : undefined;
  useEffect(() => {
    if (!createSettings) return;
    function dismiss(event: PointerEvent) {
      if (event.target instanceof Node && !createSettingsPanel.current?.parentElement?.contains(event.target)) {
        setCreateSettings(false);
      }
    }
    document.addEventListener('pointerdown', dismiss);
    return () => document.removeEventListener('pointerdown', dismiss);
  }, [createSettings]);
  const draft = selectedId
    ? (pendingSend?.session_id === selectedId ? pendingSend.content || '' : drafts[selectedId] ?? '')
    : '';
  const selectedEvents = events[0]?.session_id === selectedId ? events : emptyEvents;
  const projection = useMemo(() => managedConversation(selectedEvents), [selectedEvents]);
  const control = turnState && turnState.session === selectedId ? turnState.value : null;
  const view = { ...projection, activeTurn: control?.active_turn ?? projection.activeTurn, outcome: control?.outcome ?? projection.outcome };
  const authenticationRequired = view.outcome === 'turn.failed'
    && (control?.outcome_detail === 'authentication_required' || selectedEvents.some(({ event }) => event.turn_id === control?.turn_id && event.event_type === 'turn.failed' && event.payload.outcome === 'authentication_required'));
  const authNotice = !authenticationRequired ? '' : selected?.runtime_provider === 'personal.claude'
    ? 'Claude Code 未通过认证，请在原客户端检查登录后重试。' : selected?.runtime_provider === 'acp.deepseek-harness'
      ? 'DeepSeek Harness 认证失败，请检查会话模型和官方客户端登录。' : '';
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
  }, [draft, selectedId, compact, showList]);
  useEffect(() => {
    if (historyReady && !busy && (focusComposerAfterCreate.current || focusComposerAfterSteer.current)) {
      focusComposerAfterCreate.current = false;
      focusComposerAfterSteer.current = false;
      draftInput.current?.focus();
    }
  }, [historyReady, busy]);
  const summary = selectedId ? catalog?.summaries[selectedId] : undefined;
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
  const retryCandidate = selectedId && historyReady && !view.activeTurn && !nativeOutcomeUnknown && !waitingForInput && !pendingSend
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
    setHandoffSource(value => value === selectedId ? value : '');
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
  useEffect(() => { if (!paths.some(item => item.path === path)) setPath(paths[0]?.path || ''); }, [paths, path]);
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
  useEffect(() => {
    let cancelled = false;
    catalogVersion.current += 1;
    setLoading(true);
    setCatalogIssue(false);
    void managedSessions.list({ project_id: projectId, include_children: includeChildren, limit: 100, query, archived }).then(catalog => {
      if (cancelled) return;
      const remembered = uiState.current?.selectedSessionId;
      setCatalog(catalog);
      const explicitPath = targetSelectionHandled.current ? undefined : initialPath;
      const matchesTarget = (session: ManagedSession) => !explicitPath || conversationPathKey(session.workspace_ref) === conversationPathKey(explicitPath);
      const next = catalog.sessions.find(item => item.session_id === remembered && matchesTarget(item)) || catalog.sessions.find(matchesTarget) || null;
      targetSelectionHandled.current = true;
      flushReading();
      setSelected(next);
      updateUiState(state => ({ ...state, selectedSessionId: next?.session_id ?? null }));
    }).catch(reason => { if (!cancelled) { setIssue(managedError(reason)); setCatalogIssue(true); } }).finally(() => { if (!cancelled) setLoading(false); });
    return () => { cancelled = true; };
  }, [projectId, includeChildren, reload, query, archived]);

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
      if (document.hidden) { setPreview(null); timer = setTimeout(() => void poll(), 2000); return; }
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
      || !clearPending(request)) return;
    if (operation === 'steer') {
      if (uiState.current?.drafts[receipt.session.session_id] === request.content) saveDraft(receipt.session.session_id, '');
      if (alive.current && receipt.session.session_id === selectedId) {
        focusComposerAfterSteer.current = true;
        setNotice('已追加到原轮次。');
        setRefresh(value => value + 1);
      }
      return;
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
    if (!alive.current) return;
    if (operation === 'create') {
      setCodexAccess('text_suggestions');
      setSearch(''); setQuery(''); setArchived(false);
      setCreateSettings(false);
      focusComposerAfterCreate.current = true;
      if (compact) setListOverride(false);
      setSelected(receipt.session);
      updateUiState(state => ({ ...state, selectedSessionId: receipt.session.session_id }));
      setReload(value => value + 1);
    }
    else if (receipt.session.session_id === selectedId) {
      setAwaitingStart({session:receipt.session.session_id,after:events[events.length - 1]?.sequence || 0,request:receipt.provider_request_id,turn:receipt.turn_id});
    }
    setNotice(operation === 'create' ? '会话已创建' : '消息已接受');
    setRefresh(value => value + 1);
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
  async function create() {
    if (busy || pendingCreate || !path || !managedCreatableProviders.some(id => id === provider)) return;
    setBusy('创建会话'); setIssue(null); setNotice('');
    const owner = paths.find(item => item.path === path)?.project_id;
    const access = provider === 'personal.codex' && codexAccess !== 'text_suggestions' ? codexAccess : undefined;
    const request: Pending = { operation: 'create', request_id: crypto.randomUUID(), workspace_root: path, runtime_provider: provider, project_id: owner, ...(access ? { execution_access: access } : {}) };
    try {
      if (!stagePending(request)) return;
      const receipt = await managedSessions.create({ workspace_root: path, runtime_provider: provider, project_id: owner, request_id: request.request_id, ...(access ? { execution_access: access } : {}) });
      accepted(receipt, request);
    } catch (reason) { await showRequestFailure(request, reason); }
    finally { if (alive.current) setBusy(''); }
  }
  async function send() {
    if (!selected || selected.runtime_provider === 'himind.builtin' || !historyReady || busy || pendingSend || !draft.trim() || view.activeTurn || awaitingStart?.session === selectedId) return;
    setBusy('发送消息'); setIssue(null); setNotice('');
    const request: Pending = { operation: 'send', request_id: crypto.randomUUID(), session_id: selected.session_id, content: draft, ...(selectedGrant || selectedImage ? { had_attachments: true } : {}) };
    try {
      if (!stagePending(request)) return;
      const grantId = selectedGrant?.id;
      const imageGrantId = selectedImage?.id;
      setFileGrant(null);
      imageGrantRef.current = null;
      setImageGrant(null);
      accepted(await managedSessions.send(selected.session_id, draft, request.request_id, grantId, imageGrantId), request);
    } catch (reason) { await showRequestFailure(request, reason); }
    finally { if (alive.current) setBusy(''); }
  }
  async function steer() {
    if (!selected || selected.runtime_provider !== 'personal.codex' || !historyReady || busy || pendingSend
      || !draft.trim() || !view.activeTurn || waitingForInput || !canSteer || stoppingCodexTurn) return;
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
  async function selectImage() {
    if (!selected || selected.runtime_provider !== 'personal.codex' || busy || pendingSend || view.activeTurn) return;
    setBusy('选择图片'); setIssue(null);
    try {
      const grant = await managedSessions.selectImage(selected.session_id);
      if (grant && alive.current) {
        const held = { session: selected.session_id, value: grant };
        imageGrantRef.current = held;
        setImageGrant(held);
      } else if (grant) {
        void managedSessions.releaseImage(selected.session_id, grant.id).catch(() => {});
      }
    } catch (reason) { if (alive.current) setIssue(managedError(reason)); }
    finally { if (alive.current) setBusy(''); }
  }
  async function clearImage() {
    const held = imageGrantRef.current;
    imageGrantRef.current = null;
    setImageGrant(null);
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
        if (selected.runtime_provider === 'personal.codex') setStopRequestedTurn({ session: selected.session_id, turn });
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
      const result = await managedSessions.list({ project_id: projectId, include_children: includeChildren, cursor: catalog.next_cursor, query, archived });
      if (alive.current && version === catalogVersion.current) setCatalog(current => current ? appendCatalog(current, result) : result);
    } catch (reason) { if (alive.current) setIssue(managedError(reason)); }
    finally { if (alive.current) setBusy(''); }
  }
  function selectSession(session: ManagedSession) {
    flushReading();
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
    if (readPending(projectId).some(row => row.operation !== 'create' && (!row.session_id || row.session_id === target.session_id))) {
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
    if (archived || search || query) { setArchived(false); setSearch(''); setQuery(''); }
    setNotice('已放入目标草稿，确认后可发送。');
    requestAnimationFrame(() => draftInput.current?.focus());
  }
  async function organize(patch: { title?: string; pinned?: boolean; archived?: boolean }) {
    if (!selectedId || busy) return;
    setBusy('保存会话'); setIssue(null); setNotice('');
    try {
      await managedSessions.update(selectedId, patch);
      if (!alive.current) return;
      flushReading();
      setRename(null);
      setNotice(patch.archived === true ? '会话已归档，可在已归档中恢复。' : patch.archived === false ? '会话已恢复' : '会话已保存');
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
  const codexCommandsPossible = selected?.runtime_provider === 'personal.codex'
    && capabilities?.execution_access !== 'text_suggestions';
  const claudeFilesAvailable = capabilities?.execution_access === 'selected_workspace_files';
  const nativeInterrupt = status?.runtime_capabilities.supports_turn_interrupt;
  const readyClaude = selected?.runtime_provider === 'personal.claude' && !view.activeTurn;
  const readyCodex = selected?.runtime_provider === 'personal.codex' && nativeInterrupt;
  // Harness connects per turn; no open stream between known turns is normal.
  const idleHarness = selected?.runtime_provider === 'acp.deepseek-harness'
    && !view.activeTurn && !nativeOutcomeUnknown
    && (streamState === 'stopped' || streamState === 'not_started');
  const disconnected = streamState && ['stale', 'retrying', 'stopped', 'not_started'].includes(streamState)
    && !readyClaude && !readyCodex && !idleHarness;
  const sessionContext = selected ? [
    providerName(selected.runtime_provider),
    selected.runtime_provider === 'personal.codex' ? codexAccessLabel(capabilities?.execution_access) : null,
    selected.workspace_ref,
  ].filter(Boolean).join(' · ') : '';
  const retired = selected?.runtime_provider === 'himind.builtin';
  const canCreate = Boolean(path) && !busy && !pendingCreate;
  const inProgress = !retired && (Boolean(view.activeTurn) || awaitingStart?.session === selectedId && Boolean(selectedId));
  const toolSettingsOpen = Boolean(selectedId) && settingsSession === selectedId;
  const isBlank = historyReady && !view.entries.length && !inProgress && !view.outcome && !disconnected && !waitingForInput && !retired;
  const projectName = projectLabels?.get(projectId) || '当前项目';
  const directoryLabel = path.split(/[\\/]/).filter(Boolean).slice(-1)[0] || path;
  const runtimeSettingsLabel = selected?.runtime_provider === 'personal.codex' ? codexAccessLabel(capabilities?.execution_access)
    : selected?.runtime_provider === 'personal.claude' ? (claudeFilesAvailable ? '可选择本轮文件' : '仅文字对话') : '';
  return <section ref={panel} className="workspace-conversations" aria-label="项目对话">
    <div className="workspace-conversations-toolbar" onKeyDown={event => {
      if (event.key === 'Escape' && createSettings) {
        event.stopPropagation();
        setCreateSettings(false);
        createSettingsToggle.current?.focus();
      }
    }}>
      <button ref={listToggle} type="button" className="btn btn-icon" aria-label="对话列表" title={showList ? '收起对话列表' : '展开对话列表'} aria-expanded={showList} aria-controls={listId} onClick={() => setListOverride(!showList)}><PanelLeft size={17} aria-hidden="true" /></button>
      {context ? <div className="workspace-conversations-context">{context}</div> : null}
      <div className="workspace-conversations-toolbar-actions">
        <button ref={createSettingsToggle} type="button" className="btn btn-icon conversation-subtle-action" title="新建设置" aria-label="新建设置" aria-expanded={createSettings} aria-controls={createSettingsId} onClick={() => setCreateSettings(value => !value)}><SlidersHorizontal size={16} aria-hidden="true" /></button>
        <button type="button" className="btn conversation-new" title={`新建 ${providerName(provider)} 对话`} disabled={!canCreate} onClick={() => void create()}><Plus size={16} aria-hidden="true" />新建对话</button>
      </div>
      <div ref={createSettingsPanel} className="workspace-conversations-create" id={createSettingsId} hidden={!createSettings} role="region" aria-label="新对话设置" onBlur={event => {
        if (!event.currentTarget.parentElement?.contains(event.relatedTarget as Node | null)) setCreateSettings(false);
      }}>
      <label>新对话执行器<select aria-label="对话执行器" value={provider} onChange={event => { const value = event.target.value as ManagedProvider; setProvider(value); updateUiState(state => ({ ...state, defaultProvider: value })); }} disabled={Boolean(busy) || Boolean(pendingCreate)}>{managedCreatableProviders.map(id => <option key={id} value={id}>{providerName(id)}</option>)}</select></label>
      <label className="workspace-conversations-directory">目录<select aria-label="对话目录" value={path} onChange={event => setPath(event.target.value)} disabled={Boolean(busy) || Boolean(pendingCreate)}>{paths.length ? paths.map(item => <option key={item.id} value={item.path}>{item.path}</option>) : <option value="">请先关联项目目录</option>}</select></label>
      {provider === 'personal.codex' ? <>
        <label>工具权限<select aria-label="Codex 工具权限" value={codexAccess} onChange={event => setCodexAccess(event.target.value as CodexExecutionAccess)} disabled={Boolean(busy) || Boolean(pendingCreate)}>
          <option value="text_suggestions">仅文字对话</option>
          <option value="workspace_tools">工作区执行 · 系统沙箱</option>
          <option value="workspace_tools_unelevated">工作区执行 · Windows 兼容沙箱</option>
        </select></label>
        <p className="workspace-conversations-access-note">{codexAccess === 'text_suggestions' ? '仅影响新对话，已有对话权限保持不变。' : '可修改工作区及执行命令，禁止联网或提权。'}</p>
        {codexAccess !== 'text_suggestions' ? <p className="workspace-conversations-access-note">{codexAccess === 'workspace_tools_unelevated' ? 'Windows 兼容沙箱隔离较少，需先完成安装。' : '需要已就绪的系统沙箱。'}</p> : null}
      </> : null}
      </div>
    </div>
    {issue ? <WorkspaceFeedback issue={issue} /> : null}
    {catalogIssue ? <button type="button" className="btn" disabled={loading} onClick={() => { setIssue(null); setReload(value => value + 1); }}>重新读取</button> : null}
    <div className={busy || stateWarning || !["会话已创建", "消息已接受"].includes(notice) ? "workspace-conversations-feedback" : "sr-only"} role="status">{busy ? <><BusyIndicator />{busy}…</> : stateWarning || notice}</div>
    {pendingCreate ? <div className="workspace-conversations-pending"><span>新对话创建结果待核对</span><button className="btn" type="button" disabled={Boolean(busy)} onClick={() => void reconcilePending(pendingCreate)}>核对创建</button></div> : null}
    {pendingSend ? <div className="workspace-conversations-pending">
      <span>{missingSteerRequest === pendingSend.request_id ? '未找到这次追加的投递记录' : '有一项投递待核对'}</span>
      {missingSteerRequest === pendingSend.request_id
        ? <button className="btn" type="button" disabled={Boolean(busy)} onClick={() => void reconcilePending(pendingSend, true)}>恢复追加</button>
        : <button className="btn" type="button" disabled={Boolean(busy)} onClick={() => void reconcilePending(pendingSend)}>核对投递</button>}
    </div> : null}
    <div className={`workspace-conversations-body${compact || !showList ? ' is-single-pane' : ''}`}>
      <aside id={listId} hidden={!showList} className="workspace-conversations-list" aria-label="对话列表" onKeyDown={event => {
        if (event.key === "Escape" && compact) { setListOverride(false); listToggle.current?.focus(); }
      }}>
        <div className="workspace-conversations-filter">
          <label className="workspace-conversations-search"><Search size={15} aria-hidden="true" /><input type="search" aria-label="搜索对话" placeholder="搜索标题" value={search} maxLength={200} disabled={Boolean(busy)} onChange={event => setSearch(event.target.value)} /></label>
          <label><select aria-label="对话状态" value={archived ? 'archived' : 'active'} disabled={Boolean(busy)} onChange={event => { flushReading(); setArchived(event.target.value === 'archived'); }}><option value="active">未归档</option><option value="archived">已归档</option></select></label>
        </div>
        {loading ? <p><BusyIndicator />读取对话…</p> : null}
        {[...projectThreads].map(([id, sessions]) => <Fragment key={id}>
          <h3 className="workspace-conversations-list-group" title={projectLabels?.get(id)}>{projectLabels?.get(id) || projectName}</h3>
          {sessions.map(session => <button type="button" key={session.session_id} aria-pressed={selectedId === session.session_id} className={selectedId === session.session_id ? 'active' : ''} disabled={Boolean(busy)} onClick={() => { selectSession(session); if (compact) { setListOverride(false); listToggle.current?.focus(); } }}>
          <strong>{catalog?.summaries[session.session_id]?.pinned ? <Pin size={12} aria-label="已置顶" /> : null}<span>{catalog?.summaries[session.session_id]?.title?.replace(/\s+/g, ' ') || '新对话'}</span></strong>
          <span>{[providerName(session.runtime_provider), timeLabel(catalog?.summaries[session.session_id]?.updated_at)].filter(Boolean).join(' · ')}</span>
          </button>)}
        </Fragment>)}
        {!loading && !catalog?.sessions.length ? <p>{query ? '没有匹配的对话。' : archived ? '还没有归档的对话。' : '还没有对话，选择目录后新建。'}</p> : null}
        {!loading && !catalog?.sessions.length && !query && !archived && onOpenHelp ? <button type="button" className="btn" onClick={onOpenHelp}>查看能做什么</button> : null}
        {catalog?.next_cursor ? <button className="btn" type="button" disabled={Boolean(busy)} onClick={() => void moreSessions()}>更多对话</button> : null}
      </aside>
      {selected ? <div className={isBlank ? "workspace-conversation is-blank" : "workspace-conversation"} hidden={compact && showList}>
        <div className="workspace-conversation-content">
          <header className="workspace-conversation-head">
            <div className="workspace-conversation-heading">
              <h2 title={summary?.title || undefined}>{summary?.title?.replace(/\s+/g, ' ') || '新对话'}</h2>
              <span className="workspace-conversation-directory-label" title={sessionContext}>{selected.workspace_ref?.split(/[\\/]/).filter(Boolean).slice(-1)[0]}</span>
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
              <div>
                <button type="button" className="btn" aria-pressed={Boolean(summary?.pinned)} disabled={Boolean(busy)} onClick={() => void organize({ pinned: !summary?.pinned })}>{summary?.pinned ? '取消置顶' : '置顶'}</button>
                <button type="button" className="btn" disabled={Boolean(busy)} onClick={() => setRename(summary?.title || '')}>重命名</button>
                <button type="button" className="btn" disabled={Boolean(busy)} onClick={() => void organize({ archived: !summary?.archived })}>{summary?.archived ? '恢复会话' : '归档'}</button>
                <button type="button" className="btn" disabled={Boolean(busy) || retired} onClick={() => void reconnect()}>重新连接</button>
                <button type="button" className="btn" disabled={Boolean(busy) || selected.project_id !== projectId} title={selected.project_id !== projectId ? '请从此对话所属项目发起交接' : undefined} onClick={() => setHandoffSource(selected.session_id)}>交接到另一对话</button>
              </div>
            </details>
            <button type="button" className="btn btn-icon conversation-subtle-action" title="会话设置" aria-label="会话设置" aria-controls={settingsId} aria-expanded={toolSettingsOpen} onClick={() => setSettingsSession(value => value === selectedId ? '' : selectedId || '')}><SlidersHorizontal size={16} aria-hidden="true" /></button>
          </div></header>
          {toolSettingsOpen ? <ManagedConversationSettings id={settingsId} key={`settings:${selectedId}`} session={selected} capabilities={capabilities} /> : null}
          {handoffSource === selectedId ? <ManagedConversationHandoff key={`handoff:${handoffSource}`} projectId={projectId} source={selected} close={closeHandoff} stage={stageHandoff} /> : null}
          {rename !== null ? <form className="workspace-conversation-rename" onSubmit={event => { event.preventDefault(); void organize({ title: rename.trim() }); }}>
            <label htmlFor="workspace-conversation-title">会话标题<input id="workspace-conversation-title" autoFocus value={rename} maxLength={120} disabled={Boolean(busy)} placeholder="留空恢复默认标题" onChange={event => setRename(event.target.value)} onKeyDown={event => { if (event.key === 'Escape') setRename(null); }} /></label>
            <button type="submit" className="btn" disabled={Boolean(busy)}>保存标题</button><button type="button" className="btn" disabled={Boolean(busy)} onClick={() => setRename(null)}>取消</button>
          </form> : null}
          <div key={selectedId} className="workspace-conversation-messages" role="log" aria-label="对话消息" ref={log} onScroll={recordReadingPosition}>
            <div className="workspace-conversation-transcript">
            {(selectedEvents[0]?.sequence ?? 0) > 1 ? <button type="button" className="btn" disabled={historyBusy || !historyReady} onClick={() => void earlierMessages()}>{historyBusy ? '正在读取历史…' : '加载更早的消息'}</button> : null}
            <ManagedConversationTimeline key={selectedId} entries={view.entries} provider={providerName(selected.runtime_provider)} activeTurn={retired ? "" : view.activeTurn} onRevealResult={revealResult} />
            {previewText ? <ManagedConversationPreview provider={providerName(selected.runtime_provider)} content={previewText} /> : null}
            {!view.entries.length && !inProgress && !view.outcome && !retired ? <div className="workspace-conversation-welcome">
              {historyReady ? <>
                <span className="workspace-conversation-mark"><MessageSquareText size={21} aria-hidden="true" /></span>
                <h3>你想在这个工作区做什么？</h3>
                <p>发送一条消息开始对话。</p>
              </> : <p role="status"><BusyIndicator />正在读取对话消息…</p>}
            </div> : null}
            {!waitingForInput && inProgress ? <p className="workspace-conversation-running" role="status"><BusyIndicator />{view.activeTurn ? '正在运行' : '消息已接受，等待开始'}</p> : view.outcome === 'turn.canceled' ? <p>{codexCommandsPossible ? '本轮生成已停止；已启动的命令可能继续运行。' : '本轮已停止'}</p> : authNotice ? <p>{authNotice}</p> : nativeOutcomeUnknown ? <p role="status">连接中断，结果未知。核对文件和工具结果后再续聊。</p> : view.outcome === 'turn.failed' ? <p>本轮未完成，可发送新消息继续。</p> : null}
            {retryCandidate ? <div className="workspace-conversation-retry">
              {retryChoice === retryCandidate.key ? <>
                <p>当前已有草稿，可以把原消息追加到末尾。</p>
                <button type="button" className="btn" disabled={Boolean(busy)} onClick={() => void editFailedMessage(true)}>追加到草稿</button>
                <button type="button" className="btn" disabled={Boolean(busy)} onClick={() => setRetryChoice('')}>取消</button>
              </> : <button type="button" className="btn" disabled={Boolean(busy)} onClick={() => void editFailedMessage()}>编辑为新消息</button>}
            </div> : null}
            </div>
          </div>
          {browsingHistory ? <div className="workspace-conversation-history"><span>正在查看历史消息</span><button type="button" className="btn" disabled={historyBusy} onClick={latestMessages}><ArrowDown size={14} aria-hidden="true" />返回最新消息</button></div> : null}
          {disconnected ? <div className="workspace-conversation-scope"><span>连接待恢复，已保存的消息仍可查看。</span><button className="btn" type="button" disabled={Boolean(busy) || retired} onClick={() => void reconnect()}>重新连接</button></div> : null}
          {retired ? <p className="workspace-conversation-retired" role="note">旧版内置会话已退役。可查看历史；请用其他执行器新建对话。</p> : null}
          {waitingForInput ? <p className="workspace-conversation-pending-input" role="status">此会话等待你处理{inputLabels.join('、')}。请在执行器原客户端打开同一会话处理。</p> : null}
        </div>
        <form className="workspace-conversation-compose" onSubmit={event => { event.preventDefault(); void send(); }}>
          <div className="workspace-conversation-composer-card" onKeyDown={event => {
            if (event.key !== 'Escape') return;
            const disclosure = event.currentTarget.querySelector<HTMLDetailsElement>('details[open]');
            if (disclosure) { event.stopPropagation(); disclosure.open = false; disclosure.querySelector('summary')?.focus(); }
          }}>
          {claudeFilesAvailable && !view.activeTurn && awaitingStart?.session !== selectedId ? <details className="workspace-conversation-attachments" key={`files:${selectedId}`}>
            <summary><Paperclip size={15} aria-hidden="true" />{selectedGrant ? `${selectedGrant.writable ? '本轮可修改' : '本轮只读'} ${selectedGrant.files.length} 个文件` : '添加文件权限'}{!selectedGrant ? <span>默认未授权</span> : null}</summary>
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
          {selected.runtime_provider === 'personal.codex' && !view.activeTurn && awaitingStart?.session !== selectedId ? <details className="workspace-conversation-attachments" key={`images:${selectedId}`}>
            <summary><ImagePlus size={15} aria-hidden="true" />{selectedImage ? selectedImage.name : '添加图片'}{selectedImage ? <span>仅随下一条消息发送</span> : null}</summary>
            <fieldset className="workspace-conversation-files workspace-conversation-images" disabled={Boolean(busy) || Boolean(pendingSend)}>
            <legend>本轮图片上下文</legend>
            {status && status.session.session_id === selectedId && status.runtime_capabilities.supports_image_context ? <>
              <div>
                <button type="button" className="btn" onClick={() => void selectImage()}><ImagePlus size={14} aria-hidden="true" />选择图片</button>
                {selectedImage ? <button type="button" className="btn" onClick={() => void clearImage()}>清除图片</button> : null}
              </div>
              {selectedImage ? <p role="status">{selectedImage.name} · 仅随下一条 Codex 消息发送。Codex 原生会话可能保留图片历史。</p>
                : <p>仅 PNG/JPEG；选择范围限当前工作区。Codex 原生会话可能保留图片历史。</p>}
            </> : <p role="status">{status?.session.session_id === selectedId ? '此 Codex 运行时未报告图片输入能力，当前不能附加图片。' : '正在检查 Codex 图片输入能力。'}</p>}
            </fieldset>
          </details> : null}
          <textarea ref={draftInput} aria-label="消息" aria-describedby={composerShortcutsId} value={draft} maxLength={32000} rows={1} disabled={retired || Boolean(busy) || Boolean(pendingSend)} onChange={event => { if (selectedId) saveDraft(selectedId, event.target.value); }} placeholder={retired ? "此会话保留为历史记录" : inProgress ? "写一条草稿…" : "给工作区发消息…"} onKeyDown={event => { if (event.key === 'Enter' && !event.shiftKey && !event.nativeEvent.isComposing && !inProgress) { event.preventDefault(); void send(); } }} />
          {!retired && view.activeTurn && historyReady ? <div className="workspace-conversation-running-actions">
            {canSteer && !stoppingCodexTurn ? <button type="button" className="btn" disabled={Boolean(busy) || Boolean(pendingSend) || !draft.trim() || waitingForInput} onClick={() => void steer()}>追加到当前轮次</button> : null}
            <button type="button" className="btn" disabled={Boolean(busy) || stoppingCodexTurn} onClick={() => void stop()} title={codexCommandsPossible ? '停止本轮生成；已启动命令可能继续运行' : status?.runtime_capabilities.supports_turn_interrupt ? '停止当前轮次' : '此执行器按会话停止'}><Square size={15} aria-hidden="true" />{stoppingCodexTurn ? '正在停止' : status?.runtime_capabilities.supports_turn_interrupt ? '停止本轮' : '停止会话'}</button>
          </div> : <button type="submit" className="btn btn-primary" disabled={retired || !historyReady || Boolean(busy) || Boolean(pendingSend) || !draft.trim() || awaitingStart?.session === selectedId}><ArrowUp size={16} aria-hidden="true" />发送</button>}
          </div>
          <div className="workspace-conversation-compose-meta">
            <span title={sessionContext}>{[providerName(selected.runtime_provider), runtimeSettingsLabel].filter(Boolean).join(' · ')}</span>
            <span className="workspace-conversation-shortcuts" id={composerShortcutsId}>{inProgress ? canSteer && !stoppingCodexTurn ? '运行中可写草稿，点击追加后送入本轮' : '运行中可写草稿，完成后发送' : 'Enter 发送 · Shift+Enter 换行'}</span>
          </div>
        </form>
      </div> : <div className="workspace-conversation-start" hidden={compact && showList}>
          <div className="workspace-conversation-welcome">
            <span className="workspace-conversation-mark"><MessageSquareText size={22} aria-hidden="true" /></span>
            <h2>{paths.length ? '开始一个新对话' : '为对话选择工作区'}</h2>
            <p>{paths.length ? [providerName(provider), directoryLabel].filter(Boolean).join(' · ') : '请在项目目录中关联一个目录。'}</p>
            {paths.length ? <button type="button" className="btn btn-primary" disabled={!canCreate} onClick={() => void create()}>开始对话<ArrowRight size={15} aria-hidden="true" /></button> : null}
          </div>
        </div>}
    </div>
  </section>;
}
