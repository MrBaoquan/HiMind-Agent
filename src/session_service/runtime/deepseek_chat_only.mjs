// Cordis policy component mounted by the host in a dedicated ACP composition.
import { createHash } from 'node:crypto';
import { readFileSync } from 'node:fs';

export const name = 'himind-dsh-chat-only';
export const inject = ['tools', 'systemPrompt'];

const protocol = 1;
const hex = /^[0-9a-f]{64}$/u;
const denied = 'HIMIND_DSH_CHAT_ONLY_TOOL_DENIED';
const notReady = 'HIMIND_DSH_CHAT_ONLY_POLICY_INVALID';

const executor = Object.freeze({
  describe() {
    return { schemas: [], knownNames: [] };
  },
  async execute(input) {
    if (!Array.isArray(input?.calls) || input.calls.length !== 0) {
      // The official loop fails the turn on an executor rejection.
      throw new Error(denied);
    }
    return { results: [], additionalContexts: [], concluded: false };
  },
});

export function apply(ctx, config) {
  if (
    !config ||
    Object.keys(config).length !== 2 ||
    typeof config.nonce !== 'string' ||
    !hex.test(config.nonce) ||
    typeof config.policySha256 !== 'string' ||
    !hex.test(config.policySha256)
  ) {
    throw new Error(notReady);
  }
  const actualSha256 = createHash('sha256').update(readFileSync(new URL(import.meta.url))).digest('hex');
  if (actualSha256 !== config.policySha256) {
    throw new Error(notReady);
  }

  ctx.tools.setExecutor(executor);
  ctx.tools.guard(() => denied);
  ctx.systemPrompt.suppressRuntimeContext();

  // Confirm this is the root executor and its denial is active before announcing
  // readiness. Cordis owns the registrations for the life of this component.
  if (ctx.tools.selectExecutor() !== executor || ctx.tools.checkGuards({})?.reason !== denied) {
    throw new Error(notReady);
  }
  process.stderr.write(`HIMIND_DSH_CHAT_ONLY_READY ${protocol} ${config.nonce} ${actualSha256}\n`);
}
