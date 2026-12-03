(() => {
  if (window.top !== window || window.HiMindConversation) return;

  const invoke = (operation, input) => window.__TAURI_INTERNALS__.invoke(
    'invoke_plugin_view_capability',
    {capabilityId: 'host.plugin-conversation.v1', input: {operation, ...input}},
  );
  const settled = new Set(['completed', 'failed', 'canceled', 'rejected', 'unavailable', 'indeterminate', 'delivery_unknown', 'outcome_unknown']);

  function observationError(error) {
    const message = error?.message || String(error);
    return /INDETERMINATE|OUTCOME_UNCERTAIN|timed? out/i.test(message);
  }

  function waitForChange(signal, change) {
    return new Promise((resolve, reject) => {
      const finish = (changed) => {
        clearTimeout(timer);
        signal?.removeEventListener('abort', abort);
        resolve(changed);
      };
      const abort = () => {
        clearTimeout(timer);
        reject(signal.reason);
      };
      signal?.throwIfAborted();
      const timer = setTimeout(() => finish(false), change ? 3500 : 1000);
      signal?.addEventListener('abort', abort, {once: true});
      change?.then(finish);
    });
  }

  function create({workspace, conversationId} = {}) {
    const conversation = conversationId || crypto.randomUUID();
    const base = {workspace_root: workspace, conversation};
    const status = ({requestId, proposalSchema}) =>
      invoke('status', {conversation, request: requestId, proposal_schema: proposalSchema});
    let pendingChange;
    let listenAfter = 0;
    function listenForChange() {
      if (listenAfter > Date.now()) return;
      pendingChange ??= invoke('wait_change', {conversation})
        .then(result => result?.changed === true)
        .catch(() => {
          listenAfter = Date.now() + 15_000;
          return false;
        })
        .finally(() => { pendingChange = undefined; });
      return pendingChange;
    }

    return Object.freeze({
      id: conversation,
      resolve(target) {
        return invoke('context', {workspace_root: workspace, target});
      },
      send({requestId, target, message}) {
        return invoke('send', {...base, request: requestId, target, message});
      },
      restore({after} = {}) {
        return invoke('restore', {...base, ...(after == null ? {} : {after})});
      },
      resume() { return invoke('resume', {conversation}); },
      reconcile(requestId) { return invoke('reconcile', {conversation, request: requestId}); },
      edit({requestId, revision, message}) { return invoke('edit', {conversation, request:requestId, revision, message}); },
      status,
      answerQuestion({requestId, turnId, interactionId, answers}) {
        return invoke('answer_question', {conversation, request:requestId, turn_id:turnId, interaction_id:interactionId, answers});
      },
      async observe(turn, {signal, onStatus} = {}) {
        const deadline = Date.now() + 180_000;
        let observingActive = true;
        while (Date.now() < deadline) {
          signal?.throwIfAborted();
          const change = observingActive ? listenForChange() : undefined;
          const result = await status(turn);
          signal?.throwIfAborted();
          if (settled.has(result.state)) return result;
          onStatus?.(result);
          observingActive = result.state !== 'queued';
          if (observingActive && await waitForChange(signal, change)) {
            // Coalesce preview deltas before querying the authorised request.
            await new Promise(resolve => setTimeout(resolve, 125));
          } else if (!observingActive) {
            await waitForChange(signal);
          }
        }
        return {state: 'observation_timeout'};
      },
      stop(requestId) {
        return invoke('stop', {conversation, request: requestId});
      },
    });
  }

  Object.defineProperty(window, 'HiMindConversation', {
    value: Object.freeze({version: 3, capabilities: Object.freeze({queue: true, restore: true, resultCursor: true, questions: true}), create, observationError}),
    configurable: false,
    writable: false,
  });
})();
