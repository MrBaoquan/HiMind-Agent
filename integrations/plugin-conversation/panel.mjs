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
  .himind-conversation-panel textarea {
    box-sizing: border-box; width: 100%; height: auto; min-height: 54px; max-height: 160px;
    padding: 8px 10px; resize: vertical; font: inherit; color: inherit;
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
    <form>
      <label></label><textarea rows="2" maxlength="2000" aria-required="true"></textarea>
      <div data-actions>
        <button type="submit" data-send></button><button type="button" data-stop hidden>停止</button>
        <button type="button" data-check hidden>核对状态</button>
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
  let session;
  let active;
  let watcher;
  let sending = false;
  let stopping = false;
  let reviewing = false;
  const supported = typeof sdk?.create === 'function';
  const sameTarget = (current, original) => current?.kind === original.kind && current.id === original.id
    && (current.version == null || String(current.version) === original.version);

  function refreshTarget() {
    const selected = getTarget();
    target.textContent = selected ? (selected.label || selected.id) : '尚未选择对象';
    for (const [button, proposal] of proposals) {
      const current = sameTarget(selected, proposal.target);
      button.disabled = reviewing || sending || Boolean(active) || !current;
      button.nextElementSibling.hidden = current;
    }
  }

  function updateActions() {
    const before = document.activeElement;
    send.hidden = Boolean(active);
    send.disabled = !supported || sending || reviewing;
    stop.hidden = !active || !watcher;
    stop.disabled = stopping || Boolean(active?.stopRequested);
    check.hidden = !active || Boolean(watcher);
    if ([send, stop, check].includes(before) && before.hidden) {
      const visible = [send, stop, check].find((button) => !button.hidden && !button.disabled);
      (visible || input).focus();
    }
    refreshTarget();
  }

  function setError(message = '', invalid = false) {
    error.textContent = message;
    if (invalid) {
      input.setAttribute('aria-invalid', 'true');
      input.setAttribute('aria-describedby', error.id);
    } else {
      input.removeAttribute('aria-invalid');
      input.removeAttribute('aria-describedby');
    }
  }

  function reportError(cause, fallback) {
    const reason = cause?.message || String(cause);
    const text = reason.includes('CONTEXT_STALE') ? '当前对象已更新，请重新生成。'
      : reason.includes('CONTEXT_TOO_LARGE') ? '对象内容过长，请缩小范围后重试。'
        : /MODEL_ROUTE|AUTH_REQUIRED/.test(reason) ? '无法连接模型，请在 Agent 的 AI 连接中检查。'
          : fallback;
    setError(text);
  }

  function addTurn(message, label) {
    const row = document.createElement('article');
    row.innerHTML = '<p data-source></p><p data-user></p>';
    row.firstElementChild.textContent = label;
    row.lastElementChild.textContent = message;
    if (log.childElementCount >= 30) {
      proposals.delete(log.firstElementChild.querySelector('button'));
      log.firstElementChild.remove();
    }
    log.hidden = false;
    log.append(row);
    log.scrollTop = log.scrollHeight;
    return row;
  }

  function showReply(turn, reply) {
    const result = document.createElement('div');
    if (!reply.proposal) {
      result.dataset.reply = '';
      result.textContent = reply.text || '';
      turn.row.append(result);
      return;
    }
    const proposal = Object.freeze({
      ...reply.proposal, target: turn.target, requestId: turn.requestId,
    });
    result.dataset.proposal = '';
    result.innerHTML = '<h3></h3><p data-result></p>';
    result.firstElementChild.textContent = proposalTitle;
    result.lastElementChild.textContent = proposal.text;
    if (onReview) {
      const action = document.createElement('button');
      const disposition = document.createElement('p');
      action.type = 'button';
      action.textContent = reviewLabel;
      disposition.dataset.source = '';
      disposition.textContent = '当前对象已切换，请切回原对象或重新生成。';
      result.append(action, disposition);
      proposals.set(action, proposal);
      action.addEventListener('click', async () => {
        if (action.disabled || !sameTarget(getTarget(), proposal.target)) return;
        reviewing = true;
        setError();
        updateActions();
        try {
          await onReview(proposal);
          if (lifecycle.signal.aborted) return;
          disposition.textContent = '提案已交给插件处理。';
          disposition.hidden = false;
          proposals.delete(action);
          action.remove();
          if (document.activeElement === document.body) input.focus();
        } catch (cause) {
          reportError(cause, cause instanceof Error ? cause.message : '提案处理失败，请重试。');
        } finally {
          reviewing = false;
          updateActions();
        }
      }, {signal: lifecycle.signal});
    }
    turn.row.append(result);
  }

  async function watchTurn() {
    if (!active || watcher) return;
    const turn = active;
    const controller = new AbortController();
    watcher = controller;
    setError();
    status.textContent = '正在核对本轮状态…';
    updateActions();
    try {
      const result = await session.observe(turn, {
        signal: controller.signal,
        onStatus({state}) {
          if (state === 'running' && !stopping && !turn.stopRequested) status.textContent = '正在生成回复…';
        },
      });
      if (lifecycle.signal.aborted) return;
      if (result.state === 'completed') {
        if (input.value.trim() === turn.pendingDraft) input.value = '';
        showReply(turn, result);
        log.scrollTop = log.scrollHeight;
        status.textContent = result.proposal ? '提案已生成。' : '本轮已完成。';
        active = undefined;
      } else if (['canceled', 'failed', 'rejected'].includes(result.state)) {
        status.textContent = result.state === 'canceled' ? '本轮已停止。' : '本轮未完成，可重新发送。';
        active = undefined;
      } else {
        status.textContent = '暂未确认本轮结果，可再次核对状态。';
      }
    } catch (cause) {
      if (!controller.signal.aborted) reportError(cause, '暂时无法核对本轮状态，请重试核对。');
    } finally {
      watcher = undefined;
      if (!lifecycle.signal.aborted) updateActions();
    }
  }

  async function sendTurn() {
    if (!supported || sending || active || reviewing) return;
    const selected = getTarget();
    const message = input.value.trim();
    setError();
    if (!selected) {
      setError(emptyTargetMessage);
      onMissingTarget?.();
      return;
    }
    if (!message) {
      setError('请填写本轮要求。', true);
      input.focus();
      return;
    }
    const {kind, id, version} = selected;
    sending = true;
    status.textContent = '正在读取当前对象…';
    updateActions();
    try {
      if (!session) {
        const directory = workspace ?? (await view.__TAURI_INTERNALS__.invoke('get_plugin_view_context', {})).workspace_root;
        session = sdk.create({workspace: directory});
      }
      const resolved = await session.resolve({kind, id, version});
      if (lifecycle.signal.aborted) return;
      const reference = Object.freeze({...resolved.target});
      const requestId = view.crypto.randomUUID();
      status.textContent = '正在投递…';
      let pendingDraft;
      try {
        await session.send({requestId, target: reference, message});
      } catch (cause) {
        if (!sdk.observationError(cause)) throw cause;
        pendingDraft = message;
      }
      if (lifecycle.signal.aborted) return;
      if (!pendingDraft && input.value.trim() === message) input.value = '';
      const row = addTurn(message, resolved.label);
      active = {requestId, target: reference, proposalSchema: resolved.proposal_schema, row, pendingDraft};
      void watchTurn();
    } catch (cause) {
      if (!lifecycle.signal.aborted) {
        status.textContent = '';
        reportError(cause, '发送失败，请检查当前对象和 Agent 连接。');
      }
    } finally {
      sending = false;
      if (!lifecycle.signal.aborted) updateActions();
    }
  }

  const events = {signal: lifecycle.signal};
  find('form').addEventListener('submit', (event) => { event.preventDefault(); void sendTurn(); }, events);
  input.addEventListener('input', () => {
    if (input.hasAttribute('aria-invalid')) setError();
  }, events);
  input.addEventListener('keydown', (event) => {
    if (event.key !== 'Enter' || event.isComposing || event.keyCode === 229 || event.repeat
      || event.shiftKey || event.altKey || event.ctrlKey || event.metaKey) return;
    event.preventDefault();
    void sendTurn();
  }, events);
  check.addEventListener('click', () => void watchTurn(), events);
  stop.addEventListener('click', async () => {
    if (!active || stopping || active.stopRequested) return;
    const turn = active;
    stopping = true;
    updateActions();
    setError();
    try {
      await session.stop(turn.requestId);
      turn.stopRequested = true;
      if (active === turn) status.textContent = '正在等待停止回执…';
    } catch (cause) {
      reportError(cause, '未能确认停止请求，请核对本轮状态。');
    } finally {
      stopping = false;
      if (!lifecycle.signal.aborted) updateActions();
    }
  }, events);
  close.addEventListener('click', () => onClose?.(), events);
  function dispose() {
    lifecycle.abort();
    watcher?.abort();
    root.remove();
  }
  view.addEventListener('pagehide', (event) => { if (!event.persisted) dispose(); }, events);
  if (!supported) setError('当前 Agent 版本不支持插件对话。');
  updateActions();
  return Object.freeze({refreshTarget, focusInput: () => input.focus(), dispose});
}
