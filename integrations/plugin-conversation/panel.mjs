const styles = `
  .himind-conversation-panel {
    display: grid; gap: 12px; padding: 16px; min-width: 0;
    background: var(--himind-chat-surface, #fff);
    color: var(--himind-chat-text, #191921);
    border: 1px solid var(--himind-chat-border, #e7e6ed);
    border-radius: var(--himind-chat-radius, 12px);
    font: inherit; line-height: 1.5; overflow-wrap: anywhere;
  }
  .himind-conversation-panel [hidden] { display: none !important; }
  .himind-conversation-panel :is(h2, h3, p) { margin: 0; }
  .himind-conversation-panel h2 { font-size: 1.125em; line-height: 1.35; }
  .himind-conversation-panel h3 { font-size: 1em; }
  .himind-conversation-panel [data-heading], .himind-conversation-panel [data-actions] {
    display: flex; flex-wrap: wrap; align-items: center; justify-content: space-between; gap: 8px;
  }
  .himind-conversation-panel :is([data-target], [data-status], [data-source]) {
    font-size: .92em; color: var(--himind-chat-muted, #5e5d70);
  }
  .himind-conversation-panel [data-log] {
    display: grid; gap: 12px; max-height: var(--himind-chat-history-height, min(27vh, 260px));
    overflow: auto; overscroll-behavior: contain;
  }
  .himind-conversation-panel article { display: grid; gap: 6px; min-width: 0; }
  .himind-conversation-panel :is([data-user], [data-proposal]) {
    padding: 8px 12px; border-radius: 8px; background: var(--himind-chat-subtle, #f0eff5);
  }
  .himind-conversation-panel [data-user] { justify-self: end; max-width: 90%; }
  .himind-conversation-panel :is([data-user], [data-reply], [data-result]) { white-space: pre-wrap; }
  .himind-conversation-panel form, .himind-conversation-panel [data-proposal] { display: grid; gap: 6px; }
  .himind-conversation-panel label { font-weight: 600; }
  .himind-conversation-panel [data-questions] {
    display: grid; gap: 6px; padding: 8px 10px; border: 1px solid var(--himind-chat-border, #e7e6ed);
    border-radius: 8px; max-height: 34vh; overflow: auto;
  }
  .himind-conversation-panel [data-questions] fieldset {
    min-width: 0; margin: 0; padding: 0; border: 0; display: grid; gap: 4px;
  }
  .himind-conversation-panel [data-questions] label { display: flex; align-items: baseline; gap: 5px; font-weight: inherit; }
  .himind-conversation-panel [data-questions] input[type="text"] {
    min-width: 0; padding: 4px 8px; font: inherit; color: inherit;
    background: var(--himind-chat-surface, #fff); border: 1px solid var(--himind-chat-control-border, #7a7886); border-radius: 6px;
  }
  .himind-conversation-panel textarea {
    box-sizing: border-box; width: 100%; height: auto; min-height: 54px; max-height: 160px;
    padding: 8px 10px; resize: none; font: inherit; color: inherit;
    background: var(--himind-chat-surface, #fff);
    border: 1px solid var(--himind-chat-control-border, #7a7886); border-radius: 8px;
  }
  .himind-conversation-panel button {
    box-sizing: border-box; width: fit-content; min-height: 34px; padding: 4px 12px;
    border-radius: 7px; border: 1px solid var(--himind-chat-control-border, #7a7886);
    background: var(--himind-chat-surface, #fff); color: inherit; font: inherit; cursor: pointer;
  }
  .himind-conversation-panel button:hover { background: var(--himind-chat-subtle, #f0eff5); }
  .himind-conversation-panel button:disabled { opacity: .55; cursor: default; }
  .himind-conversation-panel button[data-send]:not(:disabled) {
    background: var(--himind-chat-accent, #5339e8);
    border-color: var(--himind-chat-accent, #5339e8); color: var(--himind-chat-on-accent, #fff);
  }
  .himind-conversation-panel :focus-visible {
    outline: 2px solid var(--himind-chat-accent, #5339e8); outline-offset: 2px;
  }
  .himind-conversation-panel [data-error] { color: var(--himind-chat-error, #a32838); }
  .himind-conversation-panel :is([data-status], [data-error]):empty { position: absolute; }
`;

/** Mount an optional panel into a plugin-owned element. Agent owns turn execution. */
export function mountConversationPanel(container, {
  getTarget,
  workspace,
  title = '对话',
  inputLabel = '你的要求',
  placeholder = '',
  emptyTargetMessage = '请先选择本轮的对象。',
  onMissingTarget,
  proposalTitle = '提案',
  sendLabel = '发送',
  reviewLabel = '审阅提案',
  onReview,
  onClose,
  persistenceKey = title,
  sdk = container.ownerDocument.defaultView.HiMindConversation,
}) {
  const document = container.ownerDocument;
  const view = document.defaultView;
  const root = document.createElement('section');
  const id = 'himind-chat-' + view.crypto.randomUUID();
  root.className = 'himind-conversation-panel';
  root.innerHTML = `<style>${styles}</style>
    <header data-heading><div><h2></h2><p data-target></p></div><button type="button" data-close>收起</button></header>
    <div data-log role="log" aria-label="对话记录" tabindex="0" hidden></div>
    <section data-questions aria-label="执行器追问" hidden></section>
    <form>
      <label></label><textarea rows="2" maxlength="2000" aria-required="true"></textarea>
      <div data-actions>
        <button type="submit" data-send></button><button type="button" data-stop hidden>停止</button>
        <button type="button" data-check hidden>核对状态</button>
        <button type="button" data-resume hidden>继续队列</button>
      </div>
      <p data-status role="status"></p><p data-error role="alert"></p>
    </form>`;
  const find = (selector) => root.querySelector(selector);
  const heading = find('h2');
  const target = find('[data-target]');
  const log = find('[data-log]');
  const input = find('textarea');
  const send = find('[data-send]');
  const stop = find('[data-stop]');
  const check = find('[data-check]');
  const close = find('[data-close]');
  const status = find('[data-status]');
  const error = find('[data-error]');
  const questionPanel = find('[data-questions]');
  heading.id = id + '-title';
  heading.textContent = title;
  root.setAttribute('aria-labelledby', heading.id);
  input.id = id + '-prompt';
  find('label').htmlFor = input.id;
  find('label').textContent = inputLabel;
  input.placeholder = placeholder;
  send.textContent = sendLabel;
  error.id = id + '-error';
  close.hidden = !onClose;
  container.append(root);

  const lifecycle = new AbortController();
  const proposals = new Map();
  const turns = new Map();
  const watchers = new Map();
  const terminal = new Set(['completed', 'canceled', 'failed', 'rejected']);
  const queue = sdk?.capabilities?.queue === true;
  const resume = find('[data-resume]');
  let session;
  let sending = false;
  let restoring = true;
  let reviewing = false;
  let paused;
  let visibleQuestion;
  const answeredQuestions = new Set();
  const supported = typeof sdk?.create === 'function';
  const sameTarget = (current, original) => current?.kind === original.kind && current.id === original.id
    && (current.version == null || String(current.version) === original.version);
  const open = () => [...turns.values()].filter(turn => !terminal.has(turn.state));
  const running = () => open().find(turn => turn.state === 'running' || turn.state === 'stopping');
  const uncertain = () => open().some(turn => ['delivery_unknown', 'outcome_unknown', 'indeterminate', 'unavailable'].includes(turn.state));

  function refreshTarget() {
    const selected = getTarget();
    target.textContent = selected ? (selected.label || selected.id) : '尚未选择对象';
    for (const [button, proposal] of proposals) {
      const current = sameTarget(selected, proposal.target);
      button.disabled = reviewing || sending || !current;
      button.nextElementSibling.hidden = current;
    }
  }

  function updateActions() {
    send.hidden = false;
    send.textContent = queue && open().length ? '加入队列' : sendLabel;
    send.disabled = !supported || sending || restoring || reviewing || uncertain() || (!queue && open().length > 0);
    stop.hidden = !running();
    stop.disabled = running()?.state === 'stopping';
    check.hidden = !open().some(turn => !watchers.has(turn.requestId));
    resume.hidden = !paused || ['delivery_unknown', 'outcome_unknown'].includes(paused);
    resume.disabled = sending || restoring || Boolean(running());
    refreshTarget();
  }

  function setError(message = '', invalid = false) {
    error.textContent = message;
    input.toggleAttribute('aria-invalid', invalid);
    if (invalid) input.setAttribute('aria-describedby', error.id);
    else input.removeAttribute('aria-describedby');
  }

  function reportError(cause, fallback) {
    const reason = cause?.message || String(cause);
    setError(reason.includes('CONTEXT_STALE') ? '当前对象已更新，请取消待处理项并重新生成。'
      : reason.includes('CONTEXT_TOO_LARGE') ? '对象内容过长，请缩小范围后重试。'
        : /MODEL_ROUTE|AUTH_REQUIRED/.test(reason) ? '无法连接模型，请在 Agent 的 AI 连接中检查。'
          : fallback);
  }

  function addTurn(turn, message, label) {
    const row = document.createElement('article');
    row.innerHTML = '<p data-source></p><p data-user></p><p data-turn-status role="status"></p><p data-preview></p><div data-actions><button type="button" data-edit hidden>编辑</button><button type="button" data-cancel hidden>取消排队</button></div><div data-editing hidden><textarea rows="2" maxlength="2000" aria-label="编辑排队消息"></textarea><div data-actions><button type="button" data-save>保存</button><button type="button" data-discard>取消编辑</button></div></div>';
    row.firstElementChild.textContent = label;
    row.querySelector('[data-user]').textContent = message;
    row.querySelector('[data-preview]').style.whiteSpace = 'pre-wrap';
    row.querySelector('[data-cancel]').addEventListener('click', () => void stopTurn(turn), {signal: lifecycle.signal});
    const editing = row.querySelector('[data-editing]');
    const editor = editing.querySelector('textarea');
    const edit = row.querySelector('[data-edit]');
    edit.addEventListener('click', () => {
      turn.editingRevision = turn.revision;
      editor.value = row.querySelector('[data-user]').textContent;
      editing.hidden = false;
      editor.focus();
    }, {signal:lifecycle.signal});
    editing.querySelector('[data-discard]').addEventListener('click', () => {
      editing.hidden = true;
      edit.focus();
    }, {signal:lifecycle.signal});
    editing.querySelector('[data-save]').addEventListener('click', async event => {
      const button = event.currentTarget;
      const message = editor.value.trim();
      if (!message || button.disabled) return;
      button.disabled = true;
      try {
        const reply = await session.edit({requestId:turn.requestId, revision:turn.editingRevision, message});
        if (lifecycle.signal.aborted) return;
        editing.hidden = true;
        if (turn.state === 'queued') applyStatus(turn, {...reply,message});
      } catch (cause) {
        reportError(cause, '消息状态已变化，请核对后重试。');
      } finally { button.disabled = false; }
    }, {signal:lifecycle.signal});
    log.hidden = false;
    log.append(row);
    turn.row = row;
    turns.set(turn.requestId, turn);
    log.scrollTop = log.scrollHeight;
    return turn;
  }

  function showReply(turn, reply) {
    if (turn.rendered) return;
    turn.rendered = true;
    const result = document.createElement('div');
    if (!reply.proposal) {
      result.dataset.reply = '';
      result.textContent = reply.text || '';
      turn.row.append(result);
      return;
    }
    const proposal = Object.freeze({...reply.proposal, target: turn.target, requestId: turn.requestId});
    result.dataset.proposal = '';
    result.innerHTML = '<h3></h3><p data-result></p>';
    result.firstElementChild.textContent = proposalTitle;
    result.lastElementChild.textContent = proposal.text;
    if (onReview) {
      const action = document.createElement('button');
      const disposition = document.createElement('p');
      action.type = 'button'; action.textContent = reviewLabel;
      disposition.dataset.source = '';
      disposition.textContent = '当前对象已切换，请切回原对象或重新生成。';
      result.append(action, disposition); proposals.set(action, proposal);
      action.addEventListener('click', async () => {
        if (action.disabled || !sameTarget(getTarget(), proposal.target)) return;
        reviewing = true; setError(); updateActions();
        try {
          await onReview(proposal);
          if (lifecycle.signal.aborted) return;
          disposition.textContent = '提案已交给插件处理。'; disposition.hidden = false;
          proposals.delete(action); action.remove();
        } catch (cause) { reportError(cause, '提案处理失败，请重试。'); }
        finally { reviewing = false; updateActions(); }
      }, {signal: lifecycle.signal});
    }
    turn.row.append(result);
  }

  function renderQuestion() {
    const turn = running();
    const request = turn?.state === 'running' ? turn.questions?.[0] : null;
    if (visibleQuestion === request?.id) return;
    visibleQuestion = request?.id;
    questionPanel.replaceChildren();
    questionPanel.hidden = !request;
    if (!request) return;

    const title = document.createElement('h3');
    title.textContent = '执行器追问';
    const form = document.createElement('form');
    const submit = document.createElement('button');
    submit.textContent = '提交回答';
    submit.type = 'submit';
    const fields = new Map();
    request.questions.forEach((question, index) => {
      const fieldset = document.createElement('fieldset');
      const legend = document.createElement('legend');
      legend.textContent = question.question;
      fieldset.append(legend);
      const controls = { choices: [], text: null };
      for (const option of question.options) {
        const label = document.createElement('label');
        const choice = document.createElement('input');
        choice.type = 'radio';
        choice.name = `${id}-question-${index}`;
        choice.value = option.label;
        choice.title = option.description;
        choice.addEventListener('change', () => { if (controls.text) controls.text.value = ''; });
        label.append(choice, option.label);
        fieldset.append(label);
        controls.choices.push(choice);
      }
      if (question.allow_custom) {
        const text = document.createElement('input');
        text.type = 'text';
        text.maxLength = 2000;
        text.placeholder = question.options.length ? '其他回答' : '输入回答';
        text.setAttribute('aria-label', `${question.question} · ${text.placeholder}`);
        text.addEventListener('input', () => {
          for (const choice of controls.choices) choice.checked = false;
        });
        controls.text = text;
        fieldset.append(text);
      }
      fields.set(question.id, controls);
      form.append(fieldset);
    });
    const answers = () => Object.fromEntries([...fields].map(([key, controls]) => [key,
      controls.text?.value.trim() || controls.choices.find(choice => choice.checked)?.value || '',
    ]));
    const ready = () => Object.values(answers()).every(Boolean);
    let submitting = false;
    submit.disabled = true;
    form.append(submit);
    form.addEventListener('input', () => { submit.disabled = submitting || !ready(); });
    form.addEventListener('submit', async event => {
      event.preventDefault();
      if (submit.disabled || !ready()) return;
      submitting = true;
      submit.disabled = true;
      setError();
      try {
        await session.answerQuestion({requestId:turn.requestId, turnId:request.turn_id, interactionId:request.id, answers:answers()});
        answeredQuestions.add(request.id);
        turn.questions = turn.questions?.filter(item => item.id !== request.id);
        if (!lifecycle.signal.aborted) renderQuestion();
      } catch (cause) {
        if (lifecycle.signal.aborted) return;
        reportError(cause, '暂时无法确认回答，请核对后再试。');
        if (String(cause?.message || cause).includes('SESSION_INTERACTION_EXPIRED')) {
          answeredQuestions.add(request.id);
          turn.questions = turn.questions?.filter(item => item.id !== request.id);
          renderQuestion();
        } else {
          submitting = false;
          submit.disabled = !ready();
        }
      }
    });
    questionPanel.append(title, form);
  }

  function applyStatus(turn, reply) {
    turn.state = reply.state;
    turn.questions = typeof session.answerQuestion === 'function' && Array.isArray(reply.questions)
      ? reply.questions.filter(request => !answeredQuestions.has(request.id)) : [];
    if (Object.hasOwn(reply, 'paused_reason')) paused = reply.paused_reason;
    const labels = {queued: '排队中', dispatching: '正在提交', running: '正在生成回复…', checking: '正在核对本轮…',
      completed: '已完成', canceled: '已取消', failed: '本轮未完成', rejected: '未被接受', stopping: '正在停止…',
      delivery_unknown: '投递待核对，请核对原请求', outcome_unknown: '执行结果待核对',
      indeterminate: '投递待核对', unavailable: '暂未找到请求记录'};
    turn.row.querySelector('[data-turn-status]').textContent = turn.questions.length ? '等待你回答' : labels[reply.state] || '正在核对本轮…';
    turn.row.querySelector('[data-cancel]').hidden = reply.state !== 'queued';
    if (reply.revision != null && (turn.revision == null || reply.revision >= turn.revision)) {
      turn.revision = reply.revision;
      if (typeof reply.message === 'string') turn.row.querySelector('[data-user]').textContent = reply.message;
    }
    turn.row.querySelector('[data-edit]').hidden = reply.state !== 'queued' || !turn.revision || typeof session.edit !== 'function';
    if (reply.state !== 'queued') turn.row.querySelector('[data-editing]').hidden = true;
    turn.row.querySelector('[data-preview]').textContent = terminal.has(reply.state) ? '' : reply.preview?.content || reply.text || '';
    if (reply.state === 'completed') showReply(turn, reply);
    status.textContent = paused ? '队列已暂停，请确认后继续。' : open().length ? `待完成 ${open().length} 项` : '';
    updateActions();
    renderQuestion();
  }

  async function watchTurn(turn, reconcile = false) {
    if (watchers.has(turn.requestId)) return;
    const controller = new AbortController(); watchers.set(turn.requestId, controller);
    try {
      if (reconcile && typeof session.reconcile === 'function') await session.reconcile(turn.requestId);
      const result = await session.observe(turn, {signal: controller.signal,
        onStatus(reply) { if (!lifecycle.signal.aborted) applyStatus(turn, reply); }});
      if (lifecycle.signal.aborted) return;
      applyStatus(turn, result);
    } catch (cause) {
      if (!controller.signal.aborted) reportError(cause, '暂时无法核对本轮状态，请重试核对。');
    } finally { watchers.delete(turn.requestId); if (!lifecycle.signal.aborted) updateActions(); }
  }

  async function ensureSession() {
    if (session) return;
    const directory = workspace ?? (await view.__TAURI_INTERNALS__.invoke('get_plugin_view_context', {})).workspace_root;
    const key = `himind-plugin-conversation.v3:${view.location.pathname}:${directory}:${persistenceKey}`;
    let conversationId;
    try { conversationId = view.localStorage.getItem(key) || undefined; } catch {}
    session = sdk.create({workspace: directory, conversationId});
    try { view.localStorage.setItem(key, session.id); } catch {}
  }

  async function restore() {
    if (!supported) { restoring = false; updateActions(); return; }
    try {
      await ensureSession();
      if (typeof session.restore === 'function') {
        let after;
        const restored = [];
        do {
          const page = await session.restore({after});
          if (lifecycle.signal.aborted) return;
          restored.push(...page.items); after = page.next_cursor;
          paused = page.paused_reason;
        } while (after != null);
        for (const item of restored.slice(-30)) {
          const turn = addTurn({...item, state: item.result?.state || item.state}, item.message || '', item.label || item.target.id);
          // Completed replies are read through the same request projection so
          // proposal validation stays in the Host, including after remount.
          if (turn.state === 'completed' || !terminal.has(turn.state)) void watchTurn(turn);
          else applyStatus(turn,item.result || {state:turn.state});
        }
      }
    } catch (cause) { reportError(cause, '未能恢复对话，请核对连接后重新打开。'); }
    finally { restoring = false; if (!lifecycle.signal.aborted) updateActions(); }
  }

  async function sendTurn() {
    if (send.disabled) return;
    const selected = getTarget(); const message = input.value.trim(); setError();
    if (!selected) { setError(emptyTargetMessage); onMissingTarget?.(); return; }
    if (!message) { setError('请填写本轮要求。', true); input.focus(); return; }
    sending = true; updateActions();
    try {
      await ensureSession();
      const {kind,id,version} = selected;
      const resolved = await session.resolve({kind,id,version});
      if (lifecycle.signal.aborted) return;
      const reference = Object.freeze({...resolved.target});
      const requestId = view.crypto.randomUUID();
      let receipt;
      try {
        receipt = await session.send({requestId, target:reference, message});
      } catch (cause) {
        if (!sdk.observationError(cause)) throw cause;
        receipt = {state:'delivery_unknown'};
      }
      if (lifecycle.signal.aborted) return;
      if (receipt.state !== 'delivery_unknown' && input.value.trim() === message) input.value = '';
      const turn = addTurn({requestId,target:reference,proposalSchema:resolved.proposal_schema,state:receipt.state},message,resolved.label);
      applyStatus(turn,receipt); void watchTurn(turn);
    } catch (cause) { if (!lifecycle.signal.aborted) reportError(cause, '发送失败，请检查当前对象和 Agent 连接。'); }
    finally { sending = false; if (!lifecycle.signal.aborted) updateActions(); }
  }

  async function stopTurn(turn) {
    try {
      const result = await session.stop(turn.requestId);
      if (!lifecycle.signal.aborted) applyStatus(turn,result);
    } catch (cause) { reportError(cause, '未能确认停止请求，请核对本轮状态。'); }
  }

  const events = {signal:lifecycle.signal};
  find('form').addEventListener('submit', event => { event.preventDefault(); void sendTurn(); }, events);
  input.addEventListener('input', () => { if (input.hasAttribute('aria-invalid')) setError(); }, events);
  input.addEventListener('keydown', event => {
    if (event.key !== 'Enter' || event.isComposing || event.keyCode === 229 || event.repeat
      || event.shiftKey || event.altKey || event.ctrlKey || event.metaKey) return;
    event.preventDefault(); void sendTurn();
  }, events);
  check.addEventListener('click', () => { for (const turn of open()) void watchTurn(turn, true); }, events);
  stop.addEventListener('click', () => { const turn = running(); if (turn) void stopTurn(turn); }, events);
  resume.addEventListener('click', async () => {
    try { await session.resume(); paused = null; status.textContent = '队列已继续'; updateActions(); }
    catch (cause) { reportError(cause, '队列仍无法继续，请核对原请求。'); }
  }, events);
  close.addEventListener('click', () => onClose?.(), events);
  function dispose() {
    lifecycle.abort(); for (const watcher of watchers.values()) watcher.abort(); root.remove();
  }
  view.addEventListener('pagehide', event => { if (!event.persisted) dispose(); }, events);
  if (!supported) setError('当前 Agent 版本不支持插件对话。');
  updateActions(); void restore();
  return Object.freeze({refreshTarget,focusInput:() => input.focus(),dispose});
}
