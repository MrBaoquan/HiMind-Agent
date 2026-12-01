(() => {
  if (window.top !== window || window.HiMindConversation) return;

  const invoke = (operation, input) => window.__TAURI_INTERNALS__.invoke(
    'invoke_plugin_view_capability',
    {capabilityId: 'host.plugin-conversation.v1', input: {operation, ...input}},
  );
  const settled = new Set(['completed', 'failed', 'canceled', 'rejected', 'unavailable', 'indeterminate']);

  function observationError(error) {
    const message = error?.message || String(error);
    return /INDETERMINATE|OUTCOME_UNCERTAIN|timed? out/i.test(message);
  }

  function delay(signal) {
    return new Promise((resolve, reject) => {
      const finish = () => {
        signal?.removeEventListener('abort', abort);
        resolve();
      };
      const abort = () => {
        clearTimeout(timer);
        reject(signal.reason);
      };
      signal?.throwIfAborted();
      const timer = setTimeout(finish, 1000);
      signal?.addEventListener('abort', abort, {once: true});
    });
  }

  function create({workspace, conversationId} = {}) {
    const conversation = conversationId || crypto.randomUUID();
    const base = {workspace_root: workspace, conversation};
    const status = ({requestId, proposalSchema}) =>
      invoke('status', {conversation, request: requestId, proposal_schema: proposalSchema});

    return Object.freeze({
      id: conversation,
      resolve(target) {
        return invoke('context', {workspace_root: workspace, target});
      },
      send({requestId, target, message}) {
        return invoke('send', {...base, request: requestId, target, message});
      },
      status,
      async observe(turn, {signal, onStatus} = {}) {
        for (let attempt = 0; attempt < 180; attempt++) {
          signal?.throwIfAborted();
          const result = await status(turn);
          signal?.throwIfAborted();
          if (settled.has(result.state)) return result;
          onStatus?.(result);
          await delay(signal);
        }
        return {state: 'observation_timeout'};
      },
      stop(requestId) {
        return invoke('stop', {conversation, request: requestId});
      },
    });
  }

  Object.defineProperty(window, 'HiMindConversation', {
    value: Object.freeze({version: 2, create, observationError}),
    configurable: false,
    writable: false,
  });
})();
