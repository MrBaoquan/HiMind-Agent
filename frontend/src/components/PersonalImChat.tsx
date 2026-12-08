import { useEffect, useId, useLayoutEffect, useRef, useState, type FormEvent } from 'react';
import { personalChatApi } from '../services/personalChat';
import { RefreshCw } from 'lucide-react';
import type { ManagedSkill, ManagedSkillDelivery, ManagedSkillReference } from '../services/managedSessions';
import { BusyIndicator } from './BusyIndicator';

type Message = {
  sequence: number;
  event: {
    event_type: 'message.user' | 'message.assistant';
    payload: { content: string; skills?: ManagedSkillDelivery[] | null };
  };
};

type ChatState = {
  session: { session_id: string; execution_mode: 'chat_only' };
  events: Message[];
  cursor: string;
  previous_cursor: string;
  has_more: boolean;
  has_previous: boolean;
  turn_state: {
    active_turn: string;
    outcome: '' | 'turn.completed' | 'turn.canceled' | 'turn.failed';
  };
  live: boolean;
};

type SendReceipt = { session_id: string; request_id: string; accepted: true };
type StopReceipt = { session_id: string; turn_id: string; accepted: true };
type Direction = 'latest' | 'after' | 'before';
type PendingSend = { request_id: string; content: string; skill_references?: ManagedSkillReference[] };
export type CurrentSession = {
  session_id: string;
  session_suffix: string;
  execution_mode: 'chat_only';
  execution_provider_label: string;
  supports_text_skills?: boolean;
  workspace_label: string;
  workspace_access: string;
};

const MAX_TEXT = 32_000;
const PAGE_SIZE = 40;
const POLL_MS = 2000;

function call<T>(action: Record<string, unknown>) {
  return personalChatApi.request<T>(action);
}

export async function readPersonalImSessions(scope: { instanceId?: string; generation?: number } = {}) {
  const result = await call<{ sessions: CurrentSession[] }>({ operation: 'list', ...(scope.instanceId ? { instance_id: scope.instanceId, generation: scope.generation } : {}) });
  if (!Array.isArray(result.sessions) || result.sessions.length > 32 || result.sessions.some(row => !row.session_id || row.execution_mode !== 'chat_only') || new Set(result.sessions.map(row => row.session_id)).size !== result.sessions.length) throw new Error('PERSONAL_CHAT_STATE_MISMATCH');
  return result.sessions;
}

async function readState(sessionId: string, direction: Direction, cursor?: string) {
  const page = await call<ChatState>({
    operation: 'state',
    session_id: sessionId,
    direction,
    limit: PAGE_SIZE,
    ...(cursor === undefined ? {} : { cursor }),
  });
  if (page.session.session_id !== sessionId || page.session.execution_mode !== 'chat_only') {
    throw new Error('PERSONAL_CHAT_STATE_MISMATCH');
  }
  return page;
}

function mergeMessages(current: Message[], page: Message[]) {
  if (!page.length) return current;
  const messages = new Map(current.map(row => [row.sequence, row]));
  for (const row of page) messages.set(row.sequence, row);
  return [...messages.values()].sort((left, right) => left.sequence - right.sequence);
}

function operationError(failure: unknown, fallback: string) {
  switch (failure) {
    case 'PERSONAL_CHAT_SESSION_UNAVAILABLE':
      return '个人会话暂不可用。请刷新会话。';
    case 'PERSONAL_CHAT_RETRY_BUSY':
      return '会话正在处理消息，请稍后重试。';
    case 'PERSONAL_CHAT_CONTENT_INVALID':
      return '消息内容无法发送，请修改后重试。';
    case 'PERSONAL_CHAT_REQUEST_INVALID':
    case 'PERSONAL_CHAT_REQUEST_CONFLICT':
    case 'PERSONAL_CHAT_SEND_REJECTED':
      return '消息未发送，可以重新发送。';
    case 'PERSONAL_CHAT_TURN_NOT_ACTIVE':
      return '当前回复已结束。';
    case 'PERSONAL_CHAT_STOP_UNCONFIRMED':
      return '暂未确认停止，请查看回复状态。';
    default:
      return fallback;
  }
}

export function PersonalImChat({ instanceId, generation, offlineSessionId }: {
  instanceId: string;
  generation: number;
  offlineSessionId?: string;
}) {
  if (offlineSessionId) {
    return <PersonalImChatSession key={offlineSessionId} sessionId={offlineSessionId} />;
  }
  return <CurrentPersonalImChat key={JSON.stringify([instanceId, generation])} instanceId={instanceId} generation={generation} />;
}

function CurrentPersonalImChat({ instanceId, generation }: { instanceId: string; generation: number }) {
  const titleId = useId();
  const [selection, setSelection] = useState<CurrentSession>();
  const [revision, setRevision] = useState(0);
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState(false);

  useEffect(() => {
    let disposed = false;
    call<{ sessions: CurrentSession[] }>({ operation: 'list', instance_id: instanceId, generation })
      .then(({ sessions }) => {
        const current = sessions[0];
        if (sessions.length !== 1 || !current?.session_id || current.execution_mode !== 'chat_only') {
          throw new Error('PERSONAL_CHAT_SESSION_UNAVAILABLE');
        }
        if (!disposed) setSelection(current);
      })
      .catch(() => { if (!disposed) setError(true); })
      .finally(() => { if (!disposed) setLoading(false); });
    return () => { disposed = true; };
  }, [instanceId, generation, revision]);

  function refreshSelection() {
    setLoading(true);
    setError(false);
    setRevision(value => value + 1);
  }

  if (selection) {
    return <PersonalImChatSession key={selection.session_id} sessionId={selection.session_id}
      selection={selection} selectionLoading={loading} selectionError={error} onRefreshSelection={refreshSelection} />;
  }
  return (
    <section className="card settings-section" aria-labelledby={titleId}>
      <div className="card-header"><h3 id={titleId}>个人微信会话</h3></div>
      <div className="card-body">
        {error ? (
          <>
            <p className="workflow-inline-error" role="alert">暂时无法读取当前微信会话。</p>
            <button type="button" className="btn" onClick={refreshSelection}><RefreshCw size={14} aria-hidden="true" />读取当前微信会话</button>
          </>
        ) : <p role="status">正在读取当前微信会话</p>}
      </div>
    </section>
  );
}

export function PersonalImChatSession({ sessionId, selection, selectionLoading, selectionError, onRefreshSelection, visible = true }: {
  sessionId: string;
  selection?: CurrentSession;
  selectionLoading?: boolean;
  selectionError?: boolean;
  onRefreshSelection?: () => void;
  visible?: boolean;
}) {
  const titleId = useId();
  const inputId = useId();
  const [messages, setMessages] = useState<Message[]>([]);
  const [previousCursor, setPreviousCursor] = useState<string>();
  const [turn, setTurn] = useState<ChatState['turn_state'] | null>(null);
  const [live, setLive] = useState(false);
  const [readError, setReadError] = useState('');
  const [historyError, setHistoryError] = useState('');
  const [actionError, setActionError] = useState('');
  const [pollRevision, setPollRevision] = useState(0);
  const [refreshing, setRefreshing] = useState(true);
  const [loadingHistory, setLoadingHistory] = useState(false);
  const [draft, setDraft] = useState('');
  const [skills, setSkills] = useState<ManagedSkillReference[]>([]);
  const [skillMenu, setSkillMenu] = useState<ManagedSkill[] | null>();
  const [skillLoading, setSkillLoading] = useState(false);
  const [pendingSend, setPendingSend] = useState<PendingSend>();
  const [action, setAction] = useState<'send' | 'stop' | null>(null);

  const mounted = useRef(false);
  const latestCursor = useRef<string | undefined>(undefined);
  const actionLock = useRef(false);
  const historyLock = useRef(false);
  const transcript = useRef<HTMLOListElement>(null);
  const scrollIntent = useRef<'recent' | { height: number; top: number } | null>(null);

  useLayoutEffect(() => {
    const element = transcript.current;
    const intent = scrollIntent.current;
    scrollIntent.current = null;
    if (!element || !intent) return;
    element.scrollTop = intent === 'recent' ? element.scrollHeight : intent.top + element.scrollHeight - intent.height;
  }, [messages]);

  useEffect(() => {
    mounted.current = true;
    return () => { mounted.current = false; };
  }, []);

  useEffect(() => {
    if (!visible) return;
    let disposed = false;
    let timer: ReturnType<typeof setTimeout>;

    async function poll() {
      const cursor = latestCursor.current;
      try {
        const page = await readState(sessionId, cursor === undefined ? 'latest' : 'after', cursor);
        if (disposed) return;
        latestCursor.current = page.cursor;
        if (cursor === undefined) {
          setPreviousCursor(page.has_previous ? page.previous_cursor : undefined);
        }
        const element = transcript.current;
        if (page.events.length && !scrollIntent.current && (!element
          || element.scrollHeight - element.clientHeight - element.scrollTop <= 24)) {
          scrollIntent.current = 'recent';
        }
        setMessages(current => mergeMessages(current, page.events));
        setTurn(page.turn_state);
        setLive(page.live);
        setReadError('');
        setRefreshing(false);
        // Catch up from the cursor before sleeping if a full page arrived.
        timer = setTimeout(poll, page.has_more && page.cursor !== cursor ? 0 : POLL_MS);
      } catch (failure) {
        if (disposed) return;
        setReadError(operationError(failure, '暂时无法读取会话。请刷新会话。'));
        setRefreshing(false);
      }
    }

    void poll();
    return () => {
      disposed = true;
      clearTimeout(timer);
    };
  }, [pollRevision, sessionId, visible]);

  function refresh() {
    setRefreshing(true);
    setReadError('');
    setPollRevision(current => current + 1);
  }

  async function loadPrevious() {
    if (previousCursor === undefined || historyLock.current) return;
    historyLock.current = true;
    setLoadingHistory(true);
    setHistoryError('');
    try {
      const page = await readState(sessionId, 'before', previousCursor);
      if (!mounted.current) return;
      const element = transcript.current;
      if (page.events.length && element) {
        scrollIntent.current = { height: element.scrollHeight, top: element.scrollTop };
      }
      setMessages(current => mergeMessages(current, page.events));
      setPreviousCursor(page.has_previous ? page.previous_cursor : undefined);
    } catch (failure) {
      if (mounted.current) setHistoryError(operationError(failure, '未能加载更早消息，请重试。'));
    } finally {
      historyLock.current = false;
      if (mounted.current) setLoadingHistory(false);
    }
  }

  async function listSkills() {
    if (skillLoading || actionLock.current) return;
    setSkillLoading(true);
    setSkillMenu(null);
    try {
      const catalog = await call<ManagedSkill[]>({ operation: 'skills_list', session_id: sessionId });
      if (mounted.current) setSkillMenu(catalog);
    } catch {
      if (mounted.current) { setSkillMenu(undefined); setActionError('无法读取个人聊天技能。'); }
    } finally {
      if (mounted.current) setSkillLoading(false);
    }
  }

  async function selectSkill(id: string) {
    if (skillLoading || actionLock.current) return;
    setSkillLoading(true);
    try {
      const item = await call<ManagedSkillReference>({ operation: 'skill_select', session_id: sessionId, skill_id: id });
      if (mounted.current) {
        setSkills(current => [...current.filter(skill => skill.id !== item.id), item]);
        setSkillMenu(undefined);
      }
    } catch {
      if (mounted.current) setActionError('技能已变化，请刷新列表后重选。');
    } finally {
      if (mounted.current) setSkillLoading(false);
    }
  }

  async function send(event: FormEvent<HTMLFormElement>) {
    event.preventDefault();
    const content = pendingSend?.content ?? draft;
    if (!visible || skillLoading || actionLock.current || selectionLoading || selectionError || refreshing || readError || !turn || turn.active_turn
      || !content.trim() || content.length > MAX_TEXT) return;
    const request = pendingSend ?? { content, request_id: crypto.randomUUID(), ...(skills.length ? { skill_references: skills } : {}) };
    actionLock.current = true;
    setAction('send');
    setActionError('');
    try {
      const receipt = await call<SendReceipt>({ operation: 'text_send', session_id: sessionId, ...request });
      if (!mounted.current) return;
      if (receipt.session_id !== sessionId || receipt.request_id !== request.request_id || receipt.accepted !== true) {
        throw new Error('PERSONAL_CHAT_SEND_UNCONFIRMED');
      }
      setPendingSend(undefined);
      setDraft('');
      setSkills([]);
    } catch (failure) {
      if (mounted.current) {
        switch (failure) {
          case 'PERSONAL_CHAT_RETRY_BUSY':
          case 'PERSONAL_CHAT_SESSION_UNAVAILABLE':
            setActionError(operationError(failure, '发送前请刷新会话。'));
            break;
          case 'PERSONAL_CHAT_SKILL_UNAVAILABLE':
            setPendingSend(undefined);
            setActionError('技能已变化或不可用。请重选技能后发送。');
            break;
          case 'PERSONAL_CHAT_CONTENT_INVALID':
          case 'PERSONAL_CHAT_REQUEST_INVALID':
          case 'PERSONAL_CHAT_REQUEST_CONFLICT':
          case 'PERSONAL_CHAT_SEND_REJECTED':
            setPendingSend(undefined);
            setActionError(operationError(failure, '请重新发送消息。'));
            break;
          default:
            // Recover an ambiguous result using the same request ID and text.
            setPendingSend(request);
            setActionError('发送状态待确认，可再次检查。');
        }
      }
    } finally {
      actionLock.current = false;
      if (mounted.current) {
        setAction(null);
        refresh();
      }
    }
  }

  async function stop() {
    const expectedTurn = turn?.active_turn;
    if (!visible || actionLock.current || !expectedTurn || !live || refreshing || readError) return;
    actionLock.current = true;
    setAction('stop');
    setActionError('');
    try {
      const receipt = await call<StopReceipt>({
        operation: 'interrupt', session_id: sessionId, expected_turn_id: expectedTurn,
      });
      if (receipt.session_id !== sessionId || receipt.turn_id !== expectedTurn || receipt.accepted !== true) {
        throw new Error('PERSONAL_CHAT_STOP_UNCONFIRMED');
      }
    } catch (failure) {
      if (mounted.current) setActionError(operationError(failure, '暂未确认停止，请查看回复状态。'));
    } finally {
      actionLock.current = false;
      if (mounted.current) {
        setAction(null);
        refresh();
      }
    }
  }

  const activeTurn = turn?.active_turn;
  const stateUnavailable = refreshing || Boolean(readError) || !turn;
  const sendDisabled = !visible || selectionLoading || selectionError || stateUnavailable || Boolean(action || activeTurn) || !draft.trim();
  const status = action === 'stop' ? '正在停止回复'
    : action === 'send' ? '正在发送消息'
    : activeTurn ? (live ? '正在回复' : '等待恢复回复')
    : refreshing ? '正在读取会话'
    : turn?.outcome === 'turn.failed' ? '回复失败，可发送新消息'
    : turn?.outcome === 'turn.canceled' ? '已停止回复' : '';

  return (
    <section className="card settings-section personal-im-chat" aria-labelledby={titleId}>
      <div className="card-header">
        <h3 id={titleId}>个人微信会话</h3>
        {onRefreshSelection ? (
          <button className="btn" type="button" onClick={onRefreshSelection}
            disabled={Boolean(selectionLoading || action || pendingSend || draft.trim())}
            title="读取当前微信会话">
            {selectionLoading ? <BusyIndicator size={14} /> : <RefreshCw size={14} aria-hidden="true" />}
            读取当前微信会话
          </button>
        ) : null}
        {readError ? <button className="btn" type="button" onClick={refresh}>刷新会话</button> : null}
      </div>
      <div className="card-body setting-list">
        {selection ? <p className="muted" style={{ overflowWrap: 'anywhere' }}>
          {selection.execution_provider_label} · {selection.session_suffix} · {selection.workspace_label} · {selection.workspace_access}
        </p> : null}
        {selectionError ? <p className="workflow-inline-error" role="alert">暂时无法读取当前微信会话。</p> : null}
        {readError ? <p className="workflow-inline-error" role="alert">{readError}</p> : null}
        {historyError ? <p className="workflow-inline-error" role="alert">{historyError}</p> : null}
        {previousCursor !== undefined ? (
          <button className="btn" type="button" disabled={loadingHistory} onClick={() => void loadPrevious()}>
            {loadingHistory ? <BusyIndicator size={14} /> : null}加载更早消息
          </button>
        ) : null}
        {!stateUnavailable && messages.length === 0 ? <p className="muted">还没有消息。</p> : null}
        {messages.length > 0 ? (
          <ol ref={transcript} className="personal-im-transcript" aria-label="会话消息" style={{ paddingInlineStart: 0, listStyle: 'none', maxHeight: 'var(--personal-chat-history-height, 380px)', overflowY: 'auto', overflowAnchor: 'none' }} tabIndex={0}>
            {messages.map(({ sequence, event }) => (
              <li key={sequence} data-speaker={event.event_type === 'message.user' ? 'user' : 'assistant'} style={{ marginBlockEnd: 'var(--space-3)' }}>
                <strong>{event.event_type === 'message.user' ? '你' : 'HiMind'}</strong>
                <p style={{ marginBlock: 'var(--space-1)', whiteSpace: 'pre-wrap', overflowWrap: 'anywhere' }}>
                  {event.payload.content}
                </p>
                {event.payload.skills?.map(skill => <small key={skill.id}>已随消息接收 · {`$${skill.name}`} · v{skill.package?.version}</small>)}
              </li>
            ))}
          </ol>
        ) : null}
        {status ? <p role="status">{status}</p> : null}
        {actionError ? <p className="workflow-inline-error" role="alert">{actionError}</p> : null}
        <form onSubmit={event => void send(event)}>
          <div className="field-group">
            <label className="field-label" htmlFor={inputId}>消息</label>
            <textarea
              id={inputId}
              value={draft}
              maxLength={MAX_TEXT}
              rows={3}
              disabled={Boolean(selectionLoading || selectionError || action || pendingSend)}
              onChange={event => setDraft(event.target.value)}
              onKeyDown={event => {
                if (event.key === '$' && !event.nativeEvent.isComposing && selection?.supports_text_skills && !pendingSend) {
                  event.preventDefault(); void listSkills();
                }
                if (event.key === 'Escape') setSkillMenu(undefined);
              }}
              style={{
                boxSizing: 'border-box', width: '100%', resize: 'vertical', font: 'inherit',
                border: '1px solid var(--control-border)', borderRadius: 'var(--radius)',
                padding: 'var(--space-2)', background: 'var(--surface)', color: 'var(--text)',
              }}
            />
          </div>
          {skills.map(skill => <button key={skill.id} className="btn" type="button" disabled={Boolean(action || pendingSend)}
            onClick={() => setSkills(current => current.filter(item => item.id !== skill.id))}>移除 {`$${skill.name}`} · v{skill.package?.version}</button>)}
          {skillMenu !== undefined ? <div role="group" aria-label="个人聊天技能">
            {skillLoading ? <p role="status">正在读取技能…</p> : skillMenu?.length ? skillMenu.map(item =>
              <button key={item.id} className="btn" type="button" disabled={Boolean(item.blocked_reason || action || pendingSend || skills.length >= 8)}
                onClick={() => void selectSkill(item.id)}>{item.display_name} · v{item.version}</button>)
              : <p role="status">没有可用的纯文字技能</p>}
          </div> : null}
          <div className="actions-row">
            {selection?.supports_text_skills ? <button className="btn" type="button" disabled={Boolean(action || pendingSend || skillLoading)}
              onClick={() => { if (skillMenu !== undefined) setSkillMenu(undefined); else void listSkills(); }}>使用技能</button> : null}
            <button className="btn btn-primary" type="submit" disabled={sendDisabled || skillLoading}>
              {pendingSend ? '检查发送结果' : '发送消息'}
            </button>
            {activeTurn && live ? (
              <button className="btn" type="button" disabled={!visible || Boolean(action) || stateUnavailable} onClick={() => void stop()}>
                停止回复
              </button>
            ) : null}
          </div>
        </form>
      </div>
    </section>
  );
}
